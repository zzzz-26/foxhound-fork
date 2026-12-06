//! Renderer port #1: the title's 32-bit graphics heap as the card's own
//! memory (`VICTORY_PORT_CONSTANTS`, off by default).
//!
//! The pattern of API calls this is for, at a title's start: one
//! `XMemVirtualAlloc` of several sizes together (kind 0x42000: a
//! reservation of 64 KiB pages, flags 7: graphics memory below 4 GiB),
//! split into placeholders (`VirtualFree` with `MEM_PRESERVE_PLACEHOLDER`),
//! each turned into graphics memory of its own protection
//! (`XMemVirtualAlloc`, kind 0x20406000, flags 0x27); then ONE
//! `XMemAllocatePhysicalPages` for all their pages and one
//! `XMemMapPhysicalPages` each, in order, each from the next page of that
//! one array. `xmem` makes one section of all the pages, so the whole
//! reservation is one stretch of one section: views that follow one
//! another in memory and in the section alike. Large buffers placed in it
//! (constant rings, buffers shaders write through one view) are never
//! tile-mapped (`CopyPageMappings` maps the GPU heap's pages, not these).
//!
//! What the layer did with it: a host copy in the card's memory, the title's
//! writes found and sent up (17 MB a frame in ~600 pieces), what shaders
//! wrote fetched back and merged, and every constant buffer read out of it
//! (~6,000 fills a frame) either waited for flights or done on the card
//! from the copy.
//!
//! What is done here instead: the stretch is mapped once more, at an
//! address of ours (a view of the same section: the same physical pages),
//! and opened as a host heap there (`OpenExistingHeapFromAddress1`); title
//! buffers and windows of title memory in it are buffers placed in that
//! heap ([`crate::shadow::Shadow`]'s in-place form): the card reads and
//! writes the title's bytes where the title wrote them. Nothing is tracked,
//! sent up, fetched back or compared for it, and no compare or hash pass
//! of ours ever runs over it (they are for copies in the card's memory:
//! one such pass over memory shared with the PC removed the device on
//! another tree). No tile mapping is ever made into this heap (that removes
//! the device).
//!
//! Why our own view: a heap opened from an address holds the pages it was
//! opened on: the title could not unmap, decommit or protect them while it
//! stands. Opened on our view, the title's own views stay free to change.
//! When the title maps other pages at such an address, what is in place
//! there is let go (`crate::inplace::title_memory_freeing`) and the region
//! forgotten; the view of ours stays (shortcut: it is never unmapped, a
//! few hundred MB of address space at most).
//!
//! What it assumes: the CPU steps of ours that read this memory at
//! submission (fills of constant buffers, the title's buffer copies done on
//! the CPU) read what the title's CPU wrote, not what a submission still in
//! the air writes there: in place nothing tells the flights' writes, so
//! nothing waits for them. The title's constants are its CPU's; how many
//! such steps there are is on the frame-rate line ([`log`]).

use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

use windows::Win32::Graphics::Direct3D12::*;
use windows_sys::Win32::System::Memory as mem;

use crate::inplace::{Placed, cover, stretch};

const K64: u64 = 64 << 10;

/// The ported memory lies below this: the title's graphics memory for
/// 32-bit addresses, which only that heap is.
const LOW: u64 = 1 << 32;

/// The most bytes of one region: its pages are locked into the PC's memory
/// while the heap stands.
const MOST: u64 = 512 << 20;
// The measured hot registered graphics allocation. Do not port arbitrary
// low-address windows in this experiment. Its base varies by launch.
const HOT_HEAP: u64 = 174 << 20;
pub(crate) fn stage52_canonical() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    on() && *ON.get_or_init(|| crate::switch::on("VICTORY_STAGE52_CANONICAL_PORT"))
}
static STAGE52: [AtomicU64;4] = [const {AtomicU64::new(0)};4];
fn stage52_initial(start:u64,len:u64,window:bool)->bool {
    !window && len==HOT_HEAP && start.is_multiple_of(K64)
        && start.checked_add(len).is_some_and(|end|end<=LOW)
}
// Check before creating the first owner; the registered table lock is held
// by lookup. Use a nonblocking loose-table check there to avoid inversion.
pub(crate) fn stage52_needs_admission(start:u64,len:u64)->bool {
    stage52_canonical() && stage52_initial(start,len,false) && !touches(start as usize,len as usize)
}


/// `VICTORY_PORT_CONSTANTS`: `1` turns renderer port #1 on (title buffers
/// and windows of title memory in the title's 32-bit graphics memory, view
/// memory that is one stretch of a section, used in place); unset or
/// anything else: off, everything as before.
pub(crate) fn on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    // Read once, here: the switch of renderer port #1.
    *ON.get_or_init(|| std::env::var("VICTORY_PORT_CONSTANTS").is_ok_and(|v| v.trim() == "1"))
}

/// A stretch of title memory opened as a heap through a view of ours.
struct Region {
    start: u64,
    end: u64,
    heap: ID3D12Heap,
    // One resource over the entire opened span, rather than independently
    // placed alias resources. Old port mode retains its original behavior.
    canonical: Option<ID3D12Resource>,
}

// SAFETY: D3D12 heaps are free-threaded.
unsafe impl Send for Region {}

static REGIONS: Mutex<Vec<Region>> = Mutex::new(Vec::new());

/// The lowest start and highest end of every region (both 0: none), for a
/// quick look on the paths that run thousands of times a frame.
static BOUNDS: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// Since the start: regions opened, their bytes; title buffers and windows
/// placed; refused because the memory is not one stretch of a section,
/// not committed, refused by the host; regions forgotten because the title
/// mapped other pages there. Then, since the last line: fills read out of
/// ported memory on the CPU, their bytes, buffer copies on the CPU that
/// touch it, their bytes.
static STATS: [AtomicU64; 13] = [const { AtomicU64::new(0) }; 13];

/// Whether `[at, at + len)` may be ported: in the title's 32-bit graphics
/// memory.
pub(crate) fn wanted(at: u64, len: u64) -> bool {
    on() && at.checked_add(len).is_some_and(|end| end <= LOW && len > 0)
}

/// Title memory `[start, start + len)` in place, if [`wanted`] and the
/// memory is one stretch of a section: a buffer placed in the region's
/// heap. `None` leaves the caller to do what it did before.
pub(crate) fn place_for(start: u64, len: u64, window: bool) -> Option<Placed> {
    if !wanted(start, len) {
        return None;
    }
    let canonical=stage52_canonical();
    if canonical && !stage52_initial(start,len,window) && !touches(start as usize,len as usize) {
        return None;
    }
    let host = crate::host::host()?;
    match place_in_mode(&host.device, start, len, canonical, !canonical || stage52_initial(start,len,window)) {
        Ok(placed) => {
            crate::inplace::counted(window, len);
            let n = STATS[2].fetch_add(1, Ordering::Relaxed) + 1;
            if n <= 32 || n.is_power_of_two() {
                tracing::info!(
                    start = format_args!("{start:#x}"),
                    len,
                    window,
                    "renderer port 1: title memory in place, read and written by the card where the title has it"
                );
            }
            Some(placed)
        }
        Err((at, why)) => {
            let n = STATS[at].fetch_add(1, Ordering::Relaxed) + 1;
            if n <= 8 || n.is_power_of_two() {
                tracing::warn!(start = format_args!("{start:#x}"), len, window, why, "renderer port 1: title memory not in place, a copy as before");
            }
            None
        }
    }
}

/// [`place_for`]'s work: the region holding the pages of `[start, start +
/// len)`, opened if none does, and a buffer placed in it. `Err` with the
/// statistic to count and why.
fn place_in_mode(device: &ID3D12Device, start: u64, len: u64, canonical:bool, allow_new:bool) -> Result<Placed, (usize, String)> {
    let at = start & !(K64 - 1);
    let end = start.checked_add(len.max(1)).and_then(|v|v.checked_next_multiple_of(K64))
        .ok_or_else(||(3,"invalid region end".to_owned()))?;
    let mut regions = REGIONS.lock().unwrap_or_else(|e| e.into_inner());
    let i = match regions.iter().position(|r| r.start <= at && end <= r.end) {
        Some(i) => i,
        None => {
            if canonical && regions.iter().any(|r| r.start<end && at<r.end) {
                // A live region has GPU addresses already embedded in
                // descriptors. Never construct a second overlapping owner.
                drop(regions);
                panic!("stage52 canonical port: a request crosses a live region; disable VICTORY_STAGE52_CANONICAL_PORT");
            }
            if !allow_new { return Err((3,"outside canonical graphics region".to_owned())); }
            let region = open_region(device, at, end, canonical)?;
            regions.push(region);
            let n = regions.len() - 1;
            let r = &regions[n];
            STATS[0].fetch_add(1, Ordering::Relaxed);
            STATS[1].fetch_add(r.end - r.start, Ordering::Relaxed);
            bounds(&regions);
            n
        }
    };
    let region = &regions[i];
    let (buffer,bias) = if let Some(buffer)=&region.canonical {
        STAGE52[1].fetch_add(1,Ordering::Relaxed);
        STAGE52[2].fetch_add(len,Ordering::Relaxed);
        (buffer.clone(),start-region.start)
    } else {
        let buffer=crate::inplace::place(device,&region.heap,at-region.start,end-at)
            .map_err(|e|(6,format!("no buffer placed in the region: {e}")))?;
        (buffer,start-at)
    };
    // The logical end stays that of the old placed resource even though
    // descriptors use absolute offsets in the canonical buffer.
    let logical_width=bias.checked_add(len.max(1)).and_then(|v|v.checked_next_multiple_of(K64))
        .ok_or_else(||(6,"invalid logical extent".to_owned()))?;
    let gpu=unsafe{buffer.GetGPUVirtualAddress()}+bias;
    Ok(Placed {buffer,heap:region.heap.clone(),gpu,bias,logical_width})
}

/// Opens the stretch around `[at, end)` (64 KiB aligned) as a heap through
/// a view of ours of the same pages.
fn open_region(device: &ID3D12Device, at: u64, end: u64, canonical:bool) -> Result<Region, (usize, String)> {
    let Some((first, bytes, section, offset)) = stretch(at as usize, (end - at) as usize) else {
        return Err((3, format!("not one stretch of a section: {:?}", cover(at as usize, (end - at) as usize))));
    };
    // The whole stretch, kept to what may be ported: the next buffer in it
    // finds the region made.
    let (mut first, mut bytes, mut offset) = (first as u64, bytes as u64, offset);
    if first < LOW && first + bytes > LOW {
        bytes = LOW.saturating_sub(first);
    }
    if bytes > MOST || canonical {
        // Only what was asked for. Canonical mode never pins adjacent
        // allocations just because they share a section.
        if first>at || first.checked_add(bytes).is_none_or(|last|last<end) {
            return Err((3,"section does not cover requested span".to_owned()));
        }
        offset += at - first;
        (first, bytes) = (at, end - at);
    }
    if bytes > MOST {
        return Err((3, format!("{bytes:#x} bytes, over the most of a region")));
    }
    if first > at || first + bytes < end || offset % K64 != 0 {
        return Err((3, format!("the stretch {first:#x}+{bytes:#x} does not hold it")));
    }
    // SAFETY: the section of a view the title has; the runtime keeps its
    // handle open while a view of it is there, and the range is inside it.
    let view = unsafe { mem::MapViewOfFile(section as _, mem::FILE_MAP_WRITE, (offset >> 32) as u32, offset as u32, bytes as usize) }.Value as usize;
    if view == 0 {
        return Err((5, format!("no view of the stretch: {}", std::io::Error::last_os_error())));
    }
    let unmap = || {
        // SAFETY: our own view, nothing opened on it.
        unsafe { mem::UnmapViewOfFile(mem::MEMORY_MAPPED_VIEW_ADDRESS { Value: view as *mut _ }) };
    };
    if !committed(view, bytes as usize) {
        unmap();
        return Err((4, "pages of the stretch are not committed".to_owned()));
    }
    match crate::inplace::open(device, crate::inplace::From::Part(view, bytes as usize)) {
        Ok(heap) => {
            tracing::info!(
                start = format_args!("{first:#x}"),
                bytes,
                section = format_args!("{section:#x}"),
                offset = format_args!("{offset:#x}"),
                view = format_args!("{view:#x}"),
                "renderer port 1: a stretch of the title's graphics memory opened as a host heap through a view of ours"
            );
            let shared=if canonical {
                match crate::inplace::place(device,&heap,0,bytes) {
                    Ok(buffer)=> {
                        STAGE52[0].fetch_add(1,Ordering::Relaxed);
                        STAGE52[3].fetch_add(bytes,Ordering::Relaxed);
                        tracing::info!(start=format_args!("{first:#x}"),bytes,"stage52 canonical section-backed GPU resource opened (experimental zero-copy)");
                        Some(buffer)
                    }
                    Err(e)=> { drop(heap);unmap();return Err((6,format!("canonical buffer refused: {e}"))); }
                }
            } else {None};
            // As in the original port, the private section view stays
            // mapped for the run. Do not unmap while a descriptor or list
            // can still name the opened heap.
            Ok(Region {start:first,end:first+bytes,heap,canonical:shared})
        }
        Err(e) => {
            unmap();
            Err((5, format!("refused by the host: {e}")))
        }
    }
}

/// Whether every page of `[at, at + len)` is committed.
fn committed(at: usize, len: usize) -> bool {
    let mut here = at;
    while here < at + len {
        // SAFETY: plain data filled in by the query.
        let mut info: mem::MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
        // SAFETY: a valid out pointer of the right size.
        if unsafe { mem::VirtualQuery(here as *const _, &mut info, size_of_val(&info)) } == 0 || info.State != mem::MEM_COMMIT {
            return false;
        }
        here = (info.BaseAddress as usize).saturating_add(info.RegionSize);
    }
    true
}

fn bounds(regions: &[Region]) {
    let lo = regions.iter().map(|r| r.start).min().unwrap_or(0);
    let hi = regions.iter().map(|r| r.end).max().unwrap_or(0);
    BOUNDS[0].store(lo, Ordering::Relaxed);
    BOUNDS[1].store(hi, Ordering::Relaxed);
}

/// The title maps other pages at `[at, at + len)`: the regions over it are
/// forgotten (what is placed in them is let go by the caller).
pub(crate) fn forget(at: usize, len: usize) {
    let (at, end) = (at as u64, (at as u64).saturating_add(len as u64));
    if BOUNDS[1].load(Ordering::Relaxed) <= at || BOUNDS[0].load(Ordering::Relaxed) >= end {
        return;
    }
    let mut regions = REGIONS.lock().unwrap_or_else(|e| e.into_inner());
    if stage52_canonical() && regions.iter().any(|r|r.canonical.is_some() && r.start<end && at<r.end) {
        // The experiment has no generation-safe descriptor remap path yet.
        // Fail closed rather than keep stale GPU virtual addresses live.
        drop(regions);
        panic!("stage52 canonical port: live graphics region remapped; disable VICTORY_STAGE52_CANONICAL_PORT");
    }
    let before = regions.len();
    regions.retain(|r| r.end <= at || r.start >= end);
    STATS[7].fetch_add((before - regions.len()) as u64, Ordering::Relaxed);
    bounds(&regions);
}

/// Whether `[at, at + len)` touches ported memory (a quick look).
fn touches(at: usize, len: usize) -> bool {
    let hi = BOUNDS[1].load(Ordering::Relaxed);
    hi != 0 && (at as u64) < hi && (at as u64).saturating_add(len as u64) > BOUNDS[0].load(Ordering::Relaxed)
}

pub(crate) fn stage52_overlaps(address:u64,len:u64)->bool {
    stage52_canonical() && touches(address as usize,len as usize)
        && REGIONS.lock().unwrap().iter().any(|r|r.canonical.is_some()
            && r.start<address.saturating_add(len) && address<r.end)
}

/// A fill of upload memory read `len` bytes at `src` on the CPU.
pub(crate) fn filled(src: usize, len: usize) {
    if touches(src, len) {
        STATS[9].fetch_add(1, Ordering::Relaxed);
        STATS[10].fetch_add(len as u64, Ordering::Relaxed);
    }
}

/// A title buffer copy was done on the CPU.
pub(crate) fn copied(dst: usize, src: usize, len: usize) {
    if touches(dst, len) || touches(src, len) {
        STATS[11].fetch_add(1, Ordering::Relaxed);
        STATS[12].fetch_add(len as u64, Ordering::Relaxed);
    }
}

/// For the frame-rate line: what is in place, and what of ours read or
/// wrote it on the CPU per frame.
pub(crate) fn log(frames: f64) {
    if !on() {
        return;
    }
    if stage52_canonical() {
        let [owners,bindings,logical_bytes,section_bytes]=STAGE52.each_ref().map(|s|s.load(Ordering::Relaxed));
        tracing::info!(owners,bindings,logical_bytes,section_bytes,"stage52 canonical port (cumulative, section-backed; not physical savings)");
    }
    let s: Vec<u64> = STATS.iter().map(|s| s.load(Ordering::Relaxed)).collect();
    let per: Vec<f64> = STATS[9..].iter().map(|s| s.swap(0, Ordering::Relaxed) as f64 / frames).collect();
    tracing::info!(
        "renderer port 1 (VICTORY_PORT_CONSTANTS=1): {} regions of the title's graphics memory in place ({} MB), {} title buffers and windows placed in them \
         (no host copy, nothing sent up or fetched back for them); per frame on the CPU: {:.0} fills read out of them ({:.1} KB), {:.1} buffer copies \
         touching them ({:.1} KB); since the start refused: {} not one stretch of a section, {} not committed, {} by the host, {} no buffer; {} regions \
         forgotten (other pages mapped there)",
        s[0],
        s[1] >> 20,
        s[2],
        per[0],
        per[1] / 1024.0,
        per[2],
        per[3] / 1024.0,
        s[3],
        s[4],
        s[5],
        s[6],
        s[7],
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Only the title's 32-bit memory is asked for.
    #[test]
    fn only_memory_below_4_gib_is_wanted_with_the_switch() {
        // The switch is read once from the environment; tests do not set
        // it, so nothing is wanted.
        if !on() {
            assert!(!wanted(0x3431_0000, 0x1000));
        }
        let low = |at: u64, len: u64| at.checked_add(len).is_some_and(|end| end <= LOW && len > 0);
        assert!(low(0x34e1_0000, 0xae0_0000));
        assert!(!low(0xffff_0000, 0x2_0000));
        assert!(!low(0x0000_000E_1C80_0000, 0x1000));
        assert!(!low(u64::MAX, 2));
    }

    /// A stretch of a reserved section, mapped as `xmem` maps physical
    /// pages (views of consecutive pages in turn, committed), is opened
    /// through a view of ours: the card reads the bytes the title's views
    /// show, at the buffer's offset, and its writes show in them; a second
    /// buffer in the stretch is placed in the same region.
    #[test]
    fn warp_a_stretch_of_a_reserved_section_is_used_in_place_through_a_view_of_ours() {
        test_section(false);
    }
    #[test]
    fn stage52_canonical_section_reuses_one_resource() {
        test_section(true);
    }
    #[test]
    fn stage52_canonical_port_scope() {
        assert!(stage52_initial(0x18000000,HOT_HEAP,false));
        assert!(!stage52_initial(0x18000000,HOT_HEAP,true));
        assert!(!stage52_initial(0x18000001,HOT_HEAP,false));
        assert!(!stage52_initial(0x18000000,4<<20,false));
        assert!(!stage52_initial(LOW-K64,HOT_HEAP,false));
    }
    fn test_section(canonical:bool) {
        let _turn = crate::indirect::tests::warp_turn();
        let device=if canonical && std::env::var_os("VICTORY_STAGE52_NATIVE_PORT_TEST").is_some_and(|v|v=="1") {
            crate::host::host().map(|h|h.device.clone())
        } else {crate::inplace::tests::warp()};
        let Some(device)=device else { if canonical {println!("STAGE52_INCONCLUSIVE: no device");}return; };
        if windows::core::Interface::cast::<ID3D12Device13>(&device).is_err() {
            if canonical {println!("STAGE52_INCONCLUSIVE: Device13 unavailable");}
            return;
        }
        const K: usize = 64 << 10;
        // SAFETY (the whole test): the section, placeholder and views made
        // here.
        unsafe {
            let process = windows_sys::Win32::System::Threading::GetCurrentProcess();
            let section = mem::CreateFileMappingW(
                windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE,
                std::ptr::null(),
                mem::PAGE_READWRITE | mem::SEC_RESERVE,
                0,
                8 * K as u32,
                std::ptr::null(),
            );
            assert!(!section.is_null());
            let hole = mem::VirtualAlloc2(process, std::ptr::null(), 8 * K, mem::MEM_RESERVE | mem::MEM_RESERVE_PLACEHOLDER, mem::PAGE_NOACCESS, std::ptr::null_mut(), 0)
                .cast::<u8>();
            assert!(!hole.is_null());
            // Two views, pages 0..3 and 3..8 of the section, in turn.
            mem::VirtualFree(hole.cast(), 3 * K, mem::MEM_RELEASE | mem::MEM_PRESERVE_PLACEHOLDER);
            let mut views = Vec::new();
            for (page, n) in [(0usize, 3usize), (3, 5)] {
                let view = mem::MapViewOfFile3(section, process, hole.add(page * K).cast(), (page * K) as u64, n * K, mem::MEM_REPLACE_PLACEHOLDER, mem::PAGE_READWRITE, std::ptr::null_mut(), 0);
                assert!(!view.Value.is_null(), "{}", std::io::Error::last_os_error());
                assert!(!mem::VirtualAlloc(view.Value, n * K, mem::MEM_COMMIT, mem::PAGE_READWRITE).is_null());
                crate::inplace::title_memory_view(view.Value as usize, n * K, section as usize, (page * K) as u64);
                views.push(view);
            }
            let base = hole as u64;
            let (start, len) = (base + K as u64 + 0x40, 5 * K as u64);
            let whole=if canonical {Some(place_in_mode(&device,base,(8*K) as u64,true,true).unwrap_or_else(|e|panic!("canonical region: {e:?}")))} else {None};
            let placed=place_in_mode(&device,start,len,canonical,!canonical).unwrap_or_else(|e|panic!("not placed: {e:?}"));
            assert_eq!(placed.bias,if canonical {K as u64+0x40}else{0x40});
            assert_eq!(placed.logical_width,if canonical {7*K as u64}else{6*K as u64});
            let mut rig = crate::inplace::Rig::new(&device).unwrap();
            for (i, b) in std::slice::from_raw_parts_mut(start as *mut u8, len as usize).iter_mut().enumerate() {
                *b = (i * 7 + 3) as u8;
            }
            let got = rig.fetch(&placed.buffer, placed.bias, len as usize).unwrap();
            assert!(got == std::slice::from_raw_parts(start as *const u8, len as usize), "the card reads the title's bytes, across both views");
            rig.store(&placed.buffer, placed.bias + 3 * K as u64, &[0x5a; 256]).unwrap();
            assert!(std::slice::from_raw_parts((start + 3 * K as u64) as *const u8, 256).iter().all(|&b| b == 0x5a), "the card's write shows in the title's view");
            // Another buffer in the same stretch: the same region.
            let regions = REGIONS.lock().unwrap().len();
            let second=place_in_mode(&device,base+6*K as u64,100,canonical,!canonical).unwrap_or_else(|e|panic!("not placed: {e:?}"));
            assert_eq!(REGIONS.lock().unwrap().len(),regions,"one region for the stretch");
            assert_eq!(second.bias,if canonical {6*K as u64}else{0});
            if let Some(whole)=whole {
                use windows::core::Interface;
                assert_eq!(whole.buffer.as_raw(),placed.buffer.as_raw());
                assert_eq!(whole.buffer.as_raw(),second.buffer.as_raw());
                rig.store(&second.buffer,second.bias,&[0xa5;100]).unwrap();
                assert_eq!(rig.fetch(&whole.buffer,6*K as u64,100).unwrap(),vec![0xa5;100]);
                assert!(std::slice::from_raw_parts((base+6*K as u64) as *const u8,100).iter().all(|&b|b==0xa5));
                println!("STAGE52_CANONICAL,resource_count=1,logical_bindings=3,verified_bytes={}",len+100);
            }
            // The title's views may change under the heap.
            drop((placed, second));
            forget(base as usize, 8 * K);
            for view in views {
                assert!(mem::UnmapViewOfFile2(process, view, mem::MEM_PRESERVE_PLACEHOLDER) != 0, "the title's own view can be unmapped");
            }
            crate::inplace::views_gone(base as usize, 8 * K);
            mem::VirtualFree(hole.cast(), 0, mem::MEM_RELEASE);
            mem::VirtualFree(hole.add(3 * K).cast(), 0, mem::MEM_RELEASE);
            windows_sys::Win32::Foundation::CloseHandle(section);
        }
    }
}
