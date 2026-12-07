//! Host-memory admission for speculative texture work and reusable upload storage.
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};

const MIB: u64 = 1 << 20;
const GIB: u64 = 1 << 30;
static PRESSURED: AtomicBool = AtomicBool::new(false);
static HEADROOM: AtomicU64 = AtomicU64::new(u64::MAX);

fn memory_status() -> Option<MEMORYSTATUSEX> {
    // SAFETY: the API initializes the fields of a correctly sized structure.
    let mut status: MEMORYSTATUSEX = unsafe { std::mem::zeroed() };
    status.dwLength = std::mem::size_of::<MEMORYSTATUSEX>() as u32;
    (unsafe { GlobalMemoryStatusEx(&mut status) } != 0).then_some(status)
}

/// Current Windows commit and physical headroom, excluding possible future
/// pagefile growth. Used only by speculative PSO workers and maintenance.
pub(crate) fn pipeline_stock_headroom() -> Option<(u64, u64)> {
    memory_status().map(|s| (s.ullAvailPageFile, s.ullAvailPhys))
}

/// What is left to commit, as the layer's decisions count it: what is left
/// under the system's commit limit now, plus what its pagefiles may still
/// grow by ([`commit_growth`]).
fn available_commit(status: &MEMORYSTATUSEX) -> u64 {
    commit_left(status.ullAvailPageFile, commit_growth(status))
}

/// The growth is not counted in the last 512 MiB under the limit of the
/// moment: those are for the title's own allocations until Windows has grown
/// a pagefile.
fn commit_left(now: u64, growth: u64) -> u64 {
    if now < 512 * MIB { now } else { now.saturating_add(growth) }
}

/// How much more the system's commit limit can grow: Windows grows a
/// system-managed pagefile (the default) when commit nears the limit, up to
/// three times the RAM (at least 4 GB) and an eighth of its volume, and a
/// custom one up to its maximum. Counting only the limit of the moment, the
/// layer declared "host memory pressure" with 0.9 GB left to commit while 23
/// GB of RAM was free (RTX 5070 Ti PC, 61.6 GB RAM, a 7.9 GB system-managed
/// pagefile that Windows grew to 13 GB in the same run), and then held
/// texture prefetch to 16 MB a frame (textures late). What a pagefile can
/// still grow by is also held to the free space of its volume, less 8 GB.
/// The pagefiles in use and their sizes are the system's word, their largest
/// sizes the registry's (`HKLM\SYSTEM\CurrentControlSet\Control\Session
/// Manager\Memory Management\PagingFiles`); all but the latter is looked at
/// again every 5 s.
/// `VICTORY_COMMIT_GROWTH=0`: the limit of the moment alone, as before.
fn commit_growth(status: &MEMORYSTATUSEX) -> u64 {
    static OFF: OnceLock<bool> = OnceLock::new();
    if *OFF.get_or_init(|| std::env::var_os("VICTORY_COMMIT_GROWTH").is_some_and(|v| v == "0")) {
        return 0;
    }
    static NEXT: AtomicU64 = AtomicU64::new(0);
    static GROWTH: AtomicU64 = AtomicU64::new(0);
    let now = crate::host::coarse_ms();
    let next = NEXT.load(Ordering::Relaxed);
    if now >= next && NEXT.compare_exchange(next, now.saturating_add(5000), Ordering::Relaxed, Ordering::Relaxed).is_ok() {
        static SET: OnceLock<Vec<String>> = OnceLock::new();
        let set = SET.get_or_init(|| memory_management("PagingFiles"));
        let files: Vec<(String, u64, u64)> = pagefiles_in_use()
            .into_iter()
            .filter_map(|(path, size)| {
                let root = format!(r"{}\", path.get(..2)?);
                let (total, free) = volume_space(&root)?;
                let managed = (3 * status.ullTotalPhys).max(4 * GIB).min(total / 8);
                let most = match set.iter().find_map(|entry| largest(entry, &path)) {
                    Some(Largest::Managed) => managed,
                    Some(Largest::Bytes(bytes)) => bytes,
                    // In use, but set up no more: it goes with the next start.
                    None => 0,
                };
                Some((root, most.saturating_sub(size), free))
            })
            .collect();
        static SAID: OnceLock<()> = OnceLock::new();
        SAID.get_or_init(|| {
            tracing::info!(
                volumes_growth_free = ?files,
                commit_limit_mib = status.ullTotalPageFile >> 20,
                "pagefiles: commit can grow beyond the limit of the moment (VICTORY_COMMIT_GROWTH=0: not counted)"
            );
        });
        GROWTH.store(room_to_grow(&files), Ordering::Relaxed);
    }
    GROWTH.load(Ordering::Relaxed)
}

/// What pagefiles can grow by together, from each one's volume, what it alone
/// could grow by and the volume's free space: on each volume no more than
/// that space less 8 GB.
fn room_to_grow(files: &[(String, u64, u64)]) -> u64 {
    let mut volumes: Vec<(&str, u64, u64)> = Vec::new();
    for (root, more, free) in files {
        match volumes.iter_mut().find(|v| v.0.eq_ignore_ascii_case(root)) {
            Some(v) => v.1 = v.1.saturating_add(*more),
            None => volumes.push((root, *more, *free)),
        }
    }
    volumes.iter().fold(0, |sum, v| sum.saturating_add(v.1.min(v.2.saturating_sub(8 * GIB))))
}

/// The pagefiles in use now: path (`D:\pagefile.sys`) and size in bytes (none
/// if the system does not say).
fn pagefiles_in_use() -> Vec<(String, u64)> {
    use windows_sys::Win32::System::ProcessStatus::{ENUM_PAGE_FILE_INFORMATION, K32EnumPageFilesW};
    const PAGE: u64 = 4096;
    unsafe extern "system" fn note(out: *mut std::ffi::c_void, file: *mut ENUM_PAGE_FILE_INFORMATION, path: *const u16) -> i32 {
        // SAFETY: the list given with the call, which waits for the last of
        // these, and what the system describes one file with.
        unsafe {
            let len = (0..).take_while(|&i| *path.add(i) != 0).count();
            let path = String::from_utf16_lossy(std::slice::from_raw_parts(path, len));
            (*out.cast::<Vec<(String, u64)>>()).push((path, (*file).TotalSize as u64 * PAGE));
        }
        1
    }
    let mut files: Vec<(String, u64)> = Vec::new();
    // SAFETY: a function of the kind asked for, and the list it fills.
    unsafe { K32EnumPageFilesW(Some(note), (&raw mut files).cast()) };
    files
}

/// The strings of a value of the memory manager's registry key (none if it
/// cannot be read).
fn memory_management(value: &str) -> Vec<String> {
    use windows_sys::Win32::System::Registry::{HKEY_LOCAL_MACHINE, RRF_RT_REG_MULTI_SZ, RegGetValueW};
    let wide = |s: &str| s.encode_utf16().chain([0]).collect::<Vec<u16>>();
    let key = wide(r"SYSTEM\CurrentControlSet\Control\Session Manager\Memory Management");
    let value = wide(value);
    let mut bytes = 0u32;
    // SAFETY: a size query, then the read into a buffer of that size.
    let sized = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            key.as_ptr(),
            value.as_ptr(),
            RRF_RT_REG_MULTI_SZ,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            &mut bytes,
        )
    };
    if sized != 0 || bytes == 0 {
        return Vec::new();
    }
    let mut buffer = vec![0u16; (bytes as usize).div_ceil(2)];
    // SAFETY: as above; the buffer holds `bytes` bytes.
    let read = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            key.as_ptr(),
            value.as_ptr(),
            RRF_RT_REG_MULTI_SZ,
            std::ptr::null_mut(),
            buffer.as_mut_ptr().cast(),
            &mut bytes,
        )
    };
    if read != 0 {
        return Vec::new();
    }
    let len = (bytes as usize / 2).min(buffer.len());
    String::from_utf16_lossy(&buffer[..len]).split('\0').map(str::to_string).collect()
}

/// How large a pagefile may become.
#[derive(Debug, PartialEq)]
enum Largest {
    Managed,
    Bytes(u64),
}

/// What a `PagingFiles` entry, `<path> [<initial MB> <max MB>]`, says of the
/// pagefile at `path` (`None`: it is of another). No sizes, or zeros:
/// system-managed; `?:\pagefile.sys`: on the drive Windows chose.
fn largest(entry: &str, path: &str) -> Option<Largest> {
    let mut parts = entry.split_whitespace();
    let named = parts.next()?;
    let same = match named.strip_prefix('?') {
        Some(tail) => path.get(1..).is_some_and(|p| p.eq_ignore_ascii_case(tail)),
        None => path.eq_ignore_ascii_case(named),
    };
    let sizes: Vec<Option<u64>> = parts.map(|p| p.parse().ok()).collect();
    same.then(|| match sizes.as_slice() {
        [] | [Some(0), Some(0)] => Largest::Managed,
        [_, Some(max)] => Largest::Bytes(max.saturating_mul(MIB)),
        _ => Largest::Bytes(0),
    })
}

/// A volume's size and its free space, in bytes.
fn volume_space(root: &str) -> Option<(u64, u64)> {
    use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
    let wide: Vec<u16> = root.encode_utf16().chain([0]).collect();
    let (mut free, mut total, mut total_free) = (0u64, 0u64, 0u64);
    // SAFETY: a path and three out-values of ours.
    let ok = unsafe { GetDiskFreeSpaceExW(wide.as_ptr(), &mut free, &mut total, &mut total_free) } != 0;
    ok.then_some((total, free))
}

/// The PC's memory in bytes: physical memory in all and free, what all programs may commit
/// (physical memory and page file) and what of that is left.
pub(crate) fn system_memory() -> Option<[u64; 4]> {
    let m = memory_status()?;
    Some([m.ullTotalPhys, m.ullAvailPhys, m.ullTotalPageFile, m.ullAvailPageFile])
}

/// With `VICTORY_MEMORY_MAP=1`: what the process has committed by kind, from a walk of its
/// address space on a thread of its own, logged with every line of the PC's memory (once a
/// minute). The kinds tell the title's own memory from the host's: the title's heaps and
/// page views lie at console addresses (below 1 TiB), everything the host allocates lies far
/// above, and what the driver shares with the card is write-combined. Off unless asked for: a
/// query of a mapping of gigabytes holds up other threads' memory calls for its length (89 ms
/// was measured for the title's page pool), which is a long frame.
pub(crate) fn memory_map_line() {
    static ASKED: OnceLock<bool> = OnceLock::new();
    if !*ASKED.get_or_init(|| crate::switch::on("VICTORY_MEMORY_MAP")) {
        return;
    }
    let spawned = std::thread::Builder::new().name("victory-memory-map".into()).spawn(|| {
        let started = std::time::Instant::now();
        let (regions, committed, sizes) = memory_map();
        let text: Vec<String> = MAP_KINDS.iter().zip(committed).map(|(kind, bytes)| format!("{kind} {} MB", bytes / MIB)).collect();
        tracing::info!(
            "memory map ({regions} regions, {} ms; VICTORY_MEMORY_MAP=1): committed: {}",
            started.elapsed().as_millis(),
            text.join("; ")
        );
        // Whose the host's private memory is: allocations of one size are one maker's.
        for (kind, tally) in sizes {
            let text: Vec<String> =
                tally.iter().map(|&(size, count, bytes)| format!("{count} of {} KB = {} MB", size >> 10, bytes / MIB)).collect();
            tracing::info!("memory map, {} by allocation size, the largest sums: {}", MAP_KINDS[kind], text.join("; "));
        }
    });
    if let Err(e) = spawned {
        tracing::warn!(error = %e, "no thread for the memory map");
    }
}

/// The kinds [`memory_map`] sums.
const MAP_KINDS: [&str; 7] = [
    "the title's heaps (private, console addresses)",
    "views of the title's pages (mapped, console addresses)",
    "write-combined (shared with the card: command lists, uploads)",
    "private allocations of 64 MB and more",
    "other private allocations",
    "files and other mappings at host addresses",
    "programs and libraries",
];

/// A kind's allocations by size: the size, how many, the bytes committed in them.
type Sizes = Vec<(usize, u64, u64)>;

/// Regions walked, the committed bytes of each of [`MAP_KINDS`], and for the host's private
/// kinds (write-combined, large, other) their allocations by size ([`largest_sums`]).
fn memory_map() -> (usize, [u64; 7], Vec<(usize, Sizes)>) {
    use windows_sys::Win32::System::Memory::{
        MEM_COMMIT, MEM_FREE, MEM_IMAGE, MEM_MAPPED, MEMORY_BASIC_INFORMATION, PAGE_WRITECOMBINE, VirtualQuery,
    };
    let mut committed = [0u64; 7];
    // Of the host's private kinds: each allocation's kind, whole size and committed bytes.
    let mut allocations: std::collections::HashMap<usize, (usize, usize, u64)> = std::collections::HashMap::new();
    let mut regions = 0usize;
    let mut at = 0usize;
    loop {
        // SAFETY: plain data filled in by the query.
        let mut m: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
        // SAFETY: a valid out pointer of the right size.
        if unsafe { VirtualQuery(at as *const _, &mut m, size_of_val(&m)) } == 0 {
            break;
        }
        if m.State != MEM_FREE {
            regions += 1;
            // (Reserved parts count to an allocation's size: it is what its maker asked for.)
            if m.State != MEM_COMMIT
                && let Some(a) = allocations.get_mut(&(m.AllocationBase as usize))
            {
                a.1 += m.RegionSize;
            }
        }
        if m.State == MEM_COMMIT {
            let kind = map_kind(m.AllocationBase as usize, m.RegionSize, m.Type == MEM_IMAGE, m.Type == MEM_MAPPED, m.Protect & PAGE_WRITECOMBINE != 0);
            committed[kind] += m.RegionSize as u64;
            if (2..=4).contains(&kind) {
                let a = allocations.entry(m.AllocationBase as usize).or_insert((kind, 0, 0));
                a.1 += m.RegionSize;
                a.2 += m.RegionSize as u64;
            }
        }
        let next = (m.BaseAddress as usize).saturating_add(m.RegionSize);
        if next <= at {
            break;
        }
        at = next;
    }
    let sizes = (2..=4).map(|kind| (kind, largest_sums(allocations.values().filter(|a| a.0 == kind).map(|a| (a.1, a.2))))).collect();
    (regions, committed, sizes)
}

/// Allocations (whole size, committed bytes) summed by size: the eight sizes that hold the most.
fn largest_sums(allocations: impl Iterator<Item = (usize, u64)>) -> Sizes {
    let mut by_size: std::collections::HashMap<usize, (u64, u64)> = std::collections::HashMap::new();
    for (size, committed) in allocations {
        let sum = by_size.entry(size).or_default();
        sum.0 += 1;
        sum.1 += committed;
    }
    let mut all: Sizes = by_size.into_iter().map(|(size, (count, bytes))| (size, count, bytes)).collect();
    all.sort_by_key(|&(size, _, bytes)| (std::cmp::Reverse(bytes), size));
    all.truncate(8);
    all
}

/// Which of [`MAP_KINDS`] a committed region of `size` bytes is, by where its allocation lies
/// and what it is. (A region's own size stands for its allocation's here: one walk, no table.)
fn map_kind(allocation: usize, size: usize, image: bool, mapped: bool, write_combined: bool) -> usize {
    /// Console addresses lie below this.
    const HOST: usize = 1 << 40;
    let console = allocation < HOST;
    if image {
        6
    } else if mapped {
        if console { 1 } else { 5 }
    } else if console {
        0
    } else if write_combined {
        2
    } else if size >= 64 << 20 {
        3
    } else {
        4
    }
}

// The texture sweep may run for seconds inside a single submitted frame.
static NEXT_COMMIT_SAMPLE: AtomicU64 = AtomicU64::new(0);
static AVAILABLE_COMMIT: AtomicU64 = AtomicU64::new(u64::MAX);
static AVAILABLE_PHYSICAL: AtomicU64 = AtomicU64::new(u64::MAX);
static STOCK_PAUSED: AtomicBool = AtomicBool::new(false);

pub(crate) fn physical_growth_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("VICTORY_GROWTH_PHYSICAL"))
}

fn note_physical(free: u64) {
    if !physical_growth_on() { return; }
    AVAILABLE_PHYSICAL.store(free, Ordering::Relaxed);
    let _ = STOCK_PAUSED.fetch_update(Ordering::Relaxed, Ordering::Relaxed, |was|
        Some(crate::memory_admission::physical_stock_pause(was, free)));
}

/// Only controls unused speculation. The regular commit floor remains active.
pub(crate) fn physical_stock_paused() -> bool {
    if !physical_growth_on() { return false; }
    sample_commit(crate::host::coarse_ms());
    STOCK_PAUSED.load(Ordering::Relaxed)
}

pub(crate) fn physical_critical() -> bool {
    if !physical_growth_on() { return false; }
    sample_commit(crate::host::coarse_ms());
    AVAILABLE_PHYSICAL.load(Ordering::Relaxed) < 256 << 20
}

/// What is left under the commit limit of the moment (`ullAvailPageFile`),
/// and what the pagefiles may still grow by, at the last sample.
static REAL_COMMIT: AtomicU64 = AtomicU64::new(u64::MAX);
static COMMIT_GROWTH: AtomicU64 = AtomicU64::new(0);
static RETRY_UPLOAD_AT: AtomicU64 = AtomicU64::new(0);

/// The commit safeguards' floors are divided by this ([`floors_divisor`])
/// while the pagefiles may still grow by 2 GiB or more.
const GROWTH_GRADES: u64 = 2 * GIB;

/// The commit safeguards ([`has_upload_reserve`], [`has_growth_reserve`],
/// [`critical_commit`]) judge what is left under the commit limit of the
/// moment, as in 0.8.2; what the pagefiles may still grow by only grades
/// them: with 2 GiB of growth or more their floors are halved. In 0.8.3 the
/// growth was added to what is left once 512 MiB or more was, so every floor
/// acted only in the last 512 MiB and all tripped and cleared together
/// (pressure entered at 343-509 MiB in six logs and cleared a second later,
/// when Windows grew the pagefile). Counting no growth at all held texture
/// prefetch to 16 MB a frame on a PC with 23 GB of RAM free (PR #277): the
/// halved floors leave that PC its uploads above 768 MiB.
fn floors_divisor(growth: u64) -> u64 {
    if growth >= GROWTH_GRADES { 2 } else { 1 }
}

pub(crate) fn allocation_error(error: &windows::core::Error) {
    if error.code() == windows::Win32::Foundation::E_OUTOFMEMORY {
        RETRY_UPLOAD_AT.fetch_max(crate::host::coarse_ms().saturating_add(500), Ordering::Relaxed);
    }
}

thread_local! {
    static STAGING_DEFERRED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

pub(crate) fn note_staging_deferred() {
    STAGING_DEFERRED.set(true);
}

pub(crate) fn take_staging_deferred() -> bool {
    STAGING_DEFERRED.replace(false)
}

pub(crate) fn upload_refused() -> bool {
    crate::host::coarse_ms() < RETRY_UPLOAD_AT.load(Ordering::Relaxed)
}

/// What is left to commit with the growth ([`available_commit`], for the
/// pressure and the caches), what is left under the limit of the moment, and
/// the growth: sampled at most every 32 ms.
fn sample_commit(now: u64) -> (u64, u64, u64) {
    let next = NEXT_COMMIT_SAMPLE.load(Ordering::Relaxed);
    if now >= next
        && NEXT_COMMIT_SAMPLE
            .compare_exchange(next, now.saturating_add(32), Ordering::Relaxed, Ordering::Relaxed)
            .is_ok()
        && let Some(status) = memory_status()
    {
        AVAILABLE_COMMIT.store(available_commit(&status), Ordering::Relaxed);
        REAL_COMMIT.store(status.ullAvailPageFile, Ordering::Relaxed);
        COMMIT_GROWTH.store(commit_growth(&status), Ordering::Relaxed);
        note_physical(status.ullAvailPhys);
    }
    (
        AVAILABLE_COMMIT.load(Ordering::Relaxed),
        REAL_COMMIT.load(Ordering::Relaxed),
        COMMIT_GROWTH.load(Ordering::Relaxed),
    )
}

/// `real`: what is left under the commit limit of the moment; `growth`: what
/// the pagefiles may still grow by ([`floors_divisor`]).
fn has_upload_reserve(real: u64, growth: u64, bake: bool) -> bool {
    // Keep a protective floor against Rust/game OOM aborts without starving
    // bindless world textures or one-shot character decoration bakes when steady-state
    // commit headroom sits in the 1-4 GiB range on 32 GiB hosts.
    real >= if bake { 256 * MIB } else { 512 * MIB } / floors_divisor(growth)
}

fn has_growth_reserve(real: u64, growth: u64, bake: bool) -> bool {
    // Growing a fresh 64 MiB upload block for speculative bindless prefetch
    // requires more headroom than reusing slices already committed inside the
    // staging pool.
    real >= if bake { 256 * MIB } else { 1024 * MIB } / floors_divisor(growth)
}

/// Leave commit for game allocations and submissions already in flight while
/// still letting bindless textures and one-shot material bakes upload.
pub(crate) fn admit_texture_pass(bake: bool) -> bool {
    let now = crate::host::coarse_ms();
    if now < RETRY_UPLOAD_AT.load(Ordering::Relaxed) {
        return false;
    }
    let (_, real, growth) = sample_commit(now);
    has_upload_reserve(real, growth, bake)
}

/// Whether the staging allocator may commit a brand-new OS upload buffer
/// (reusing existing free ranges in already-committed pool blocks stays open
/// whenever `admit_texture_pass` is true).
pub(crate) fn allow_staging_growth(bake: bool) -> bool {
    let now = crate::host::coarse_ms();
    if now < RETRY_UPLOAD_AT.load(Ordering::Relaxed) {
        return false;
    }
    let (_, real, growth) = sample_commit(now);
    has_growth_reserve(real, growth, bake)
}

/// The budgets of a smaller PC: with 32 GiB of RAM or less, or forced with
/// `VICTORY_RESIDENCY_LIMITED=1` (`=0` forces them off). On a 48 GiB PC with
/// a 12 GB RDNA2 card the driver still lost the device as the world streamed
/// in until these were forced on (Belobug fix loop, iterations 17-18).
pub(crate) fn limited_host_ram() -> bool {
    static LIMITED: OnceLock<bool> = OnceLock::new();
    *LIMITED.get_or_init(|| {
        let forced = std::env::var("VICTORY_RESIDENCY_LIMITED").ok();
        let limited = match forced.as_deref() {
            Some("1") => true,
            Some("0") => false,
            _ => memory_status().is_some_and(|s| s.ullTotalPhys <= 32 * GIB),
        };
        if forced.is_some() {
            tracing::info!(limited, "host-memory budgets of a smaller PC (VICTORY_RESIDENCY_LIMITED)");
        }
        limited
    })
}

/// `VICTORY_PRESSURE_RELATIVE=1` (off): host memory pressure by the PC's own
/// sizes ([`next_pressure_relative`]) instead of the fixed 3/4 GB to enter and
/// 5/6 GB to leave, which a 32 GB PC is under for all of play and a 16 GB
/// one would never leave; and under it the texture budget halves instead of
/// a flat 64 MB ([`prefetch_limit`]). Read once.
pub(crate) fn pressure_relative() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_PRESSURE_RELATIVE").is_some_and(|v| v == "1"))
}

/// [`pressure_relative`]'s rule. Commit first (what fails: uploads refused at
/// the commit limit): entered at a headroom of max(3 GB, 8 % of the commit
/// limit) or less, left at 1.5 times that. Physical memory second, by the
/// PC's RAM (the page file takes the rest): entered at 6 % of it free or
/// less, never under 1.5 GiB, left at 10 %, never under 2.5 GiB (it was
/// measured on a 32 GB PC only, where the floors do not bind: without them
/// a 20 GB PC entered at 1.2 GB free). Either enters; both must clear to
/// leave.
fn next_pressure_relative(was: bool, physical: u64, commit: u64, total_physical: u64, commit_limit: u64) -> bool {
    let commit_line = (3 * GIB).max(commit_limit / 100 * 8);
    let (physical_in, physical_out) = ((total_physical / 100 * 6).max(1536 * MIB), (total_physical / 10).max(2560 * MIB));
    if was {
        commit < commit_line / 2 * 3 || physical < physical_out
    } else {
        commit <= commit_line || physical <= physical_in
    }
}

fn next_pressure(was: bool, physical: u64, commit: u64) -> bool {
    if was {
        physical < 5 * GIB || commit < 6 * GIB
    } else {
        physical <= 3 * GIB || commit <= 4 * GIB
    }
}

/// Called by the once-per-second submission sweep. A failed sample keeps the last good state.
pub(crate) fn refresh() {
    let Some(status) = memory_status() else { return };
    let (physical, commit) = (status.ullAvailPhys, available_commit(&status));
    HEADROOM.store(physical.min(commit), Ordering::Relaxed);
    note_physical(physical);
    // Opt-in release telemetry, at most once per five seconds. No GPU waits,
    // timestamp queries, or per-draw instrumentation.
    static LOG: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    static LAST_LOG: AtomicU64 = AtomicU64::new(0);
    if *LOG.get_or_init(|| crate::switch::on("VICTORY_MEMORY_POLICY_LOG")) {
        let now = crate::host::now_ms();
        if now.saturating_sub(LAST_LOG.load(Ordering::Relaxed)) >= 5_000 {
            LAST_LOG.store(now, Ordering::Relaxed);
            log_growth();
            if let Some([budget, local, shared_budget, shared]) = crate::host::host().and_then(|h| h.video_memory()) {
                let [windows_local, combined, mapped, refused] = crate::shadow::window_placement_stats();
                let [refused_budget, refused_allowance, refused_driver] = crate::shadow::window_refusal_stats();
                let [snapshot_reserved, snapshot_committed, snapshot_made, snapshot_peak] = crate::shadow::sparse_snapshot_stats();
                tracing::info!(frame = crate::frame::current(),
                    sparse_snapshot_reserved_mib = snapshot_reserved >> 20,
                    sparse_snapshot_committed_mib = snapshot_committed >> 20,
                    sparse_snapshot_made = snapshot_made,
                    sparse_snapshot_peak_mib = snapshot_peak >> 20,
                    local_budget_mib = budget >> 20, local_used_mib = local >> 20,
                    shared_budget_mib = shared_budget >> 20, shared_used_mib = shared >> 20,
                    physical_free_mib = physical >> 20, commit_free_mib = commit >> 20,
                    loose_default_mib = windows_local >> 20, combined_two_sided_mib = combined >> 20,
                    loose_mapped_mib = mapped >> 20, loose_refused_cumulative_mib = refused >> 20,
                    loose_reserved_mib = crate::shadow::window_room_kept() >> 20,
                    loose_refused_budget_mib = refused_budget >> 20,
                    loose_refused_allowance_mib = refused_allowance >> 20,
                    loose_refused_driver_mib = refused_driver >> 20,
                    "stage5 memory policy sample");
            }
        }
    }
    let was = pressured();
    // (Entered in the last 512 MiB, where the growth is not counted, it is not over right above them.)
    let next = if pressure_relative() {
        next_pressure_relative(was, physical, commit, status.ullTotalPhys, status.ullTotalPageFile)
    } else {
        next_pressure(was, physical, commit)
    };
    let pressure = next || was && status.ullAvailPageFile < 768 * MIB;
    // Time under pressure, by the clock (calls come at most once a second, and
    // further apart in stalls), said about once a minute: [window start ms,
    // last call ms, ms under pressure in the window].
    {
        static WINDOW: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];
        let now = crate::host::coarse_ms();
        if WINDOW[0].load(Ordering::Relaxed) == 0 {
            WINDOW[0].store(now, Ordering::Relaxed);
            WINDOW[1].store(now, Ordering::Relaxed);
        }
        let since_last = now.saturating_sub(WINDOW[1].swap(now, Ordering::Relaxed));
        if was {
            WINDOW[2].fetch_add(since_last, Ordering::Relaxed);
        }
        let seen = now.saturating_sub(WINDOW[0].load(Ordering::Relaxed));
        if seen >= 60_000 {
            let under = WINDOW[2].swap(0, Ordering::Relaxed);
            WINDOW[0].store(now, Ordering::Relaxed);
            let (seen, under) = (seen / 1000, under / 1000);
            tracing::info!(
                "host memory pressure in the last {seen} s: {under} s (physical free {} MB of {} MB, commit left {} MB under the \
                 limit of {} MB, which the pagefiles may grow by {} MB more; VICTORY_PRESSURE_RELATIVE={})",
                physical >> 20,
                status.ullTotalPhys >> 20,
                status.ullAvailPageFile >> 20,
                status.ullTotalPageFile >> 20,
                commit_growth(&status) >> 20,
                u8::from(pressure_relative()),
            );
        }
    }
    if pressure != was {
        PRESSURED.store(pressure, Ordering::Relaxed);
        if pressure {
            tracing::warn!(
                pid = std::process::id(),
                frame = crate::frame::current(),
                physical_free_mib = physical >> 20,
                available_commit_mib = commit >> 20,
                under_commit_limit_mib = status.ullAvailPageFile >> 20,
                pagefile_growth_mib = commit_growth(&status) >> 20,
                buffer_mirror_span_mib = crate::shadow::live_span_bytes() >> 20,
                texture_staging_mib = crate::texture::live_staging_bytes() >> 20,
                spare_scratch_mib = crate::host::ALIVE[4].load(Ordering::Relaxed) >> 20,
                read_back_pool_mib = crate::texback::pool_bytes() >> 20,
                game_filled_gpu_texture_mib = crate::resource::KINDS[1].load(Ordering::Relaxed) >> 20,
                "host memory pressure: limiting texture prefetch and idle upload storage"
            );
        } else {
            tracing::info!(physical_free_mib = physical >> 20, available_commit_mib = commit >> 20, "host memory pressure cleared");
        }
    }
}

pub(crate) fn headroom() -> Option<u64> {
    let bytes = HEADROOM.load(Ordering::Relaxed);
    (bytes != u64::MAX).then_some(bytes)
}

pub(crate) fn pressured() -> bool {
    PRESSURED.load(Ordering::Relaxed)
}

/// Opt-in policy: reclaim unused speculative buffers and idle exact views
/// when pressure is confirmed. Required allocations are never refused here.
pub(crate) fn trim_speculative() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("VICTORY_PRESSURE_TRIM"))
}

pub(crate) fn commit_headroom() -> u64 {
    sample_commit(crate::host::coarse_ms()).1
}

/// True when commit is close to running out: 4 GiB or less of it left, or
/// [`critical_commit`]. Not "host memory pressure" ([`pressured`]), which a
/// PC of 32 GB is under for all of play; for caches whose absence costs
/// time on every frame (`shadow::snapshot_pool_cap`, `ahead`).
pub(crate) fn commit_close() -> bool {
    sample_commit(crate::host::coarse_ms()).0 <= 4 * GIB || critical_commit()
}

/// True when OS commit headroom is critically low (under 1.5 GiB left under
/// the limit of the moment, 768 MiB while the pagefiles may grow:
/// [`floors_divisor`]) or an allocation just failed with `E_OUTOFMEMORY`,
/// requiring emergency throttling.
pub(crate) fn critical_commit() -> bool {
    let now = crate::host::coarse_ms();
    let (_, real, growth) = sample_commit(now);
    now < RETRY_UPLOAD_AT.load(Ordering::Relaxed) || real < 1536 * MIB / floors_divisor(growth)
}

/// A soft per-frame admission limit. A single texture can cross it. The
/// queue retains unserved slots so they can be retried on later frames.
pub(crate) fn prefetch_limit(bytes: u64, pressure: bool, critical: bool, limited: bool, staging: u64) -> u64 {
    if critical {
        bytes.min(16 << 20)
    } else if pressure && pressure_relative() && !(limited && staging >= GIB) {
        // (Graded: half the budget, not a cliff.)
        bytes / 2
    } else if pressure || (limited && staging >= GIB) {
        bytes.min(64 << 20)
    } else {
        bytes
    }
}

#[cfg(test)]
mod tests {
    /// Allocations are summed by their size, the sizes that hold the most first.
    #[test]
    fn allocations_are_summed_by_size_largest_first() {
        let sums = super::largest_sums([(4 << 20, 4 << 20), (64 << 10, 64 << 10), (4 << 20, 1 << 20), (64 << 10, 64 << 10)].into_iter());
        assert_eq!(sums, vec![(4 << 20, 2, 5 << 20), (64 << 10, 2, 128 << 10)]);
        // No more than eight sizes.
        assert_eq!(super::largest_sums((1..=20usize).map(|n| (n << 12, 4096))).len(), 8);
    }

    /// A committed region is told by where it lies and what it is.
    #[test]
    fn a_region_is_the_titles_or_the_hosts_by_its_address() {
        use super::map_kind;
        let (console, host) = (0x4_0000_0000usize, 0x200_0000_0000usize);
        assert_eq!(map_kind(console, 1 << 20, false, false, false), 0);
        assert_eq!(map_kind(console, 1 << 30, false, true, false), 1);
        assert_eq!(map_kind(host, 4 << 20, false, false, true), 2);
        assert_eq!(map_kind(host, 64 << 20, false, false, false), 3);
        assert_eq!(map_kind(host, 4 << 20, false, false, false), 4);
        assert_eq!(map_kind(host, 1 << 30, false, true, false), 5);
        assert_eq!(map_kind(host, 1 << 20, true, false, false), 6);
        // Write-combined at a console address is still the title's.
        assert_eq!(map_kind(console, 1 << 20, false, false, true), 0);
    }

    use super::*;

    #[test]
    fn pagefile_entries_say_how_large_their_file_may_become() {
        let of = |entry, path| largest(entry, path);
        assert_eq!(of(r"?:\pagefile.sys", r"D:\pagefile.sys"), Some(Largest::Managed));
        assert_eq!(of(r"d:\pagefile.sys 0 0", r"D:\pagefile.sys"), Some(Largest::Managed));
        assert_eq!(of(r"C:\pagefile.sys", r"C:\pagefile.sys"), Some(Largest::Managed));
        assert_eq!(of(r"C:\pagefile.sys 16384 49152", r"C:\pagefile.sys"), Some(Largest::Bytes(48 * GIB)));
        // Another's, and entries that say nothing to grow by.
        assert_eq!(of(r"C:\pagefile.sys 16384 49152", r"D:\pagefile.sys"), None);
        assert_eq!(of(r"?:\pagefile.sys", r"C:\swapfile.sys"), None);
        assert_eq!(of("", r"C:\pagefile.sys"), None);
        assert_eq!(of(r"C:\pagefile.sys 16384", r"C:\pagefile.sys"), Some(Largest::Bytes(0)));
        assert_eq!(of(r"C:\pagefile.sys much more", r"C:\pagefile.sys"), Some(Largest::Bytes(0)));
    }

    #[test]
    fn pagefiles_grow_no_further_than_their_volumes_let_them() {
        let room = |files: &[(&str, u64, u64)]| room_to_grow(&files.iter().map(|f| (f.0.to_string(), f.1 * GIB, f.2 * GIB)).collect::<Vec<_>>()) / GIB;
        assert_eq!(room(&[("C:\\", 24, 100)]), 24);
        assert_eq!(room(&[("C:\\", 24, 18)]), 10);
        assert_eq!(room(&[("C:\\", 24, 5)]), 0);
        // Two on one volume share its space.
        assert_eq!(room(&[("C:\\", 24, 40), ("c:\\", 24, 40)]), 32);
        // A full file or a full volume is not made up for by another's.
        assert_eq!(room(&[("C:\\", 0, 500), ("D:\\", 91, 8)]), 0);
        assert_eq!(room(&[("C:\\", 92, 8), ("D:\\", 4, 500)]), 4);
        assert_eq!(room(&[]), 0);
    }

    /// (A PC without a pagefile lists none.)
    #[test]
    fn pagefiles_in_use_are_listed_with_their_sizes() {
        let files = pagefiles_in_use();
        assert!(files.iter().all(|(path, size)| !path.is_empty() && *size > 0), "{files:?}");
    }

    #[test]
    fn growth_is_counted_but_not_at_the_very_limit() {
        assert_eq!(commit_left(GIB, 20 * GIB), 21 * GIB);
        assert_eq!(commit_left(GIB, 0), GIB);
        assert_eq!(commit_left(511 * MIB, 20 * GIB), 511 * MIB);
        assert_eq!(commit_left(u64::MAX, GIB), u64::MAX);
    }

    #[test]
    fn bake_and_lookahead_leave_room_for_live_game_allocations() {
        for (commit, bake, lookahead, growth) in [
            (128 * MIB, false, false, false),
            (256 * MIB, true, false, false),
            (512 * MIB, true, true, false),
            (768 * MIB, true, true, false),
            (1024 * MIB, true, true, true),
        ] {
            assert_eq!(has_upload_reserve(commit, 0, true), bake);
            assert_eq!(has_upload_reserve(commit, 0, false), lookahead);
            assert_eq!(has_growth_reserve(commit, 0, false), growth);
        }
    }

    /// The floors judge what is left under the limit of the moment; a
    /// pagefile that may grow by 2 GiB or more halves them, and no growth
    /// lifts what is left over them.
    #[test]
    fn growth_grades_the_floors_and_is_not_counted_as_room() {
        assert!(!has_upload_reserve(200 * MIB, 64 * GIB, false), "200 MiB left: under the halved floor, 256");
        assert!(has_upload_reserve(300 * MIB, 64 * GIB, false), "300 MiB left: over 256");
        assert!(!has_upload_reserve(400 * MIB, GIB, false), "little growth: the whole floor of 512");
        assert!(has_growth_reserve(600 * MIB, 2 * GIB, false));
        assert!(!has_growth_reserve(600 * MIB, 2 * GIB - 1, false));
    }

    /// The relative rule: this PC's street (32 GB, 2.5 GB free, 26 GB of commit left of 64 GB) is
    /// not pressured; a 16 GB PC is pressured when its commit or its physical memory runs short
    /// by its own sizes, and leaves only when both clear.
    #[test]
    fn relative_pressure_goes_by_the_pcs_own_sizes() {
        let r = next_pressure_relative;
        // 32 GB RAM, 64 GB commit limit: commit line max(3, 5.1) = 5.1 GB; physical 1.9 / 3.2 GB.
        assert!(!r(false, 2560 * MIB, 26 * GIB, 32 * GIB, 64 * GIB), "the w5b street is not pressure");
        assert!(r(false, 1800 * MIB, 26 * GIB, 32 * GIB, 64 * GIB), "under 6 % of RAM free");
        assert!(r(false, 8 * GIB, 5 * GIB, 32 * GIB, 64 * GIB), "commit at its line");
        assert!(r(true, 3 * GIB, 26 * GIB, 32 * GIB, 64 * GIB), "physical not yet back to 10 %");
        assert!(!r(true, 4 * GIB, 26 * GIB, 32 * GIB, 64 * GIB), "both clear");
        assert!(r(true, 8 * GIB, 7 * GIB, 32 * GIB, 64 * GIB), "commit not yet 1.5 times its line");
        // 16 GB RAM, 32 GB commit limit: commit line 3 GB; physical 0.96 / 1.6 GB, held to the
        // floors of 1.5 / 2.5 GB.
        assert!(!r(false, 1600 * MIB, 10 * GIB, 16 * GIB, 32 * GIB), "a 16 GB PC with 1.6 GB free and commit to spare");
        assert!(r(false, 1200 * MIB, 10 * GIB, 16 * GIB, 32 * GIB), "under the floor of 1.5 GB");
        assert!(r(true, 2 * GIB, 10 * GIB, 16 * GIB, 32 * GIB), "not yet back to 2.5 GB");
        assert!(r(false, 900 * MIB, 10 * GIB, 16 * GIB, 32 * GIB));
        assert!(r(false, 4 * GIB, 3 * GIB, 16 * GIB, 32 * GIB));
        // Graded cut (with the switch read as it is in this process: off unless set).
        if pressure_relative() {
            assert_eq!(prefetch_limit(192 << 20, true, false, false, 0), 96 << 20);
        }
    }

    #[test]
    fn either_constraint_enters_pressure_and_both_must_recover() {
        assert!(next_pressure(false, 12 * GIB, 4 * GIB));
        assert!(next_pressure(false, 3 * GIB, 16 * GIB));
        assert!(next_pressure(true, 4 * GIB, 7 * GIB));
        assert!(next_pressure(true, 6 * GIB, 5 * GIB));
        assert!(!next_pressure(true, 5 * GIB, 6 * GIB));
        assert!(!next_pressure(false, 4 * GIB, 5 * GIB));
    }

    #[test]
    fn prefetch_respects_existing_budgets_and_resumes_after_recovery() {
        assert_eq!(prefetch_limit(512 << 20, false, false, true, GIB), 64 << 20);
        assert_eq!(prefetch_limit(512 << 20, false, false, true, GIB - 1), 512 << 20);
        assert_eq!(prefetch_limit(512 << 20, false, false, false, 2 * GIB), 512 << 20);
        assert_eq!(prefetch_limit(0, true, true, false, 0), 0);
        assert_eq!(prefetch_limit(8 << 20, true, true, false, 0), 8 << 20);
        assert_eq!(prefetch_limit(512 << 20, true, false, false, 0), 64 << 20);
        assert_eq!(prefetch_limit(512 << 20, true, true, false, 0), 16 << 20);
        assert_eq!(prefetch_limit(192 << 20, false, false, false, 0), 192 << 20);
    }
}


use crate::memory_admission::{GrowthKind, growth_fits};

pub(crate) fn unified_growth() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("VICTORY_GROWTH_COORDINATED"))
}

/// One snapshot and reservation ledger for optional *new* allocations. No
/// resource-pool locks are acquired here. Never hold this mutex over driver
/// creation or residency calls. Completed permits remain charged until the
/// next snapshot; outstanding ones survive a snapshot conservatively.
struct GrowthLedger {
    sampled: Option<u64>,
    video: Option<[u64; 4]>,
    commit: u64,
    physical: Option<u64>,
    physical_denied: u64,
    pending: [u64; 2],
    recent: [u64; 2],
    allowed: [u64; 2],
    denied: [u64; 2],
    made: [u64; 2],
    refunded: [u64; 2],
}
static GROWTH: std::sync::Mutex<GrowthLedger> = std::sync::Mutex::new(GrowthLedger {
    sampled: None, video: None, commit: 0, physical: None, physical_denied: 0, pending: [0; 2], recent: [0; 2],
    allowed: [0; 2], denied: [0; 2], made: [0; 2], refunded: [0; 2],
});

pub(crate) struct GrowthPermit(Option<(usize, u64)>, bool);
impl GrowthPermit {
    pub(crate) fn finish(mut self, made: bool) { self.1 = made; }
    pub(crate) fn make<T>(self, create: impl FnOnce() -> Option<T>) -> Option<T> {
        let result = create();
        self.finish(result.is_some());
        result
    }
}
impl Drop for GrowthPermit {
    fn drop(&mut self) {
        if let Some((i, bytes)) = self.0.take() {
            let mut state = GROWTH.lock().unwrap_or_else(|e| e.into_inner());
            state.pending[i] -= bytes;
            if self.1 {
                // Do not rely on driver accounting immediately reflecting
                // a successful creation. Failed and unused permits refund.
                state.recent[i] = state.recent[i].saturating_add(bytes);
                state.made[i] = state.made[i].saturating_add(bytes);
            } else {
                state.refunded[i] = state.refunded[i].saturating_add(bytes);
            }
        }
    }
}

pub(crate) fn reserve_growth(kind: GrowthKind, size: u64, optional: bool) -> Option<GrowthPermit> {
    if !optional || !unified_growth() { return Some(GrowthPermit(None, false)); }
    let bytes = size.max(1).checked_add(65535)? & !65535;
    let now = crate::host::coarse_ms();
    let mut state = GROWTH.lock().unwrap_or_else(|e| e.into_inner());
    if state.sampled.is_none_or(|t| now.saturating_sub(t) >= 32) {
        state.video = crate::host::host_made().and_then(|h| h.video_memory());
        let status = memory_status();
        state.commit = status.as_ref().map_or(0, |m| m.ullAvailPageFile);
        state.physical = status.as_ref().map(|m| m.ullAvailPhys);
        if let Some(free) = state.physical { note_physical(free); }
        state.sampled = Some(now);
        state.recent = [0; 2];
    }
    let i = kind as usize;
    let charged = [0,1].map(|i| state.pending[i].saturating_add(state.recent[i]));
    // Unknown budgets do not justify a new hard refusal on unsupported hosts;
    // the callers' original admission and allocation paths remain in force.
    let allowed = state.video.is_none_or(|v| growth_fits(kind, bytes, v, state.commit, charged));
    let physical_ok = !physical_growth_on() || kind != GrowthKind::Nonlocal
        || crate::memory_admission::physical_growth_fits(bytes, state.physical, charged[i]);
    if !physical_ok { state.physical_denied += 1; }
    if !allowed || !physical_ok || state.pending[i].checked_add(bytes).is_none() {
        state.denied[i] += 1;
        return None;
    }
    state.allowed[i] += 1;
    state.pending[i] += bytes;
    Some(GrowthPermit(Some((i, bytes)), false))
}

fn log_growth() {
    if !unified_growth() { return; }
    let (allowed, denied, pending, recent, made, refunded, physical_denied) = {
        let mut s = GROWTH.lock().unwrap_or_else(|e| e.into_inner());
        (std::mem::take(&mut s.allowed), std::mem::take(&mut s.denied), s.pending, s.recent,
            std::mem::take(&mut s.made), std::mem::take(&mut s.refunded), std::mem::take(&mut s.physical_denied))
    };
    tracing::info!(local_allowed = allowed[0], local_denied = denied[0],
        nonlocal_allowed = allowed[1], nonlocal_denied = denied[1],
        pending_local_kib = pending[0] >> 10, pending_nonlocal_kib = pending[1] >> 10,
        recent_local_kib = recent[0] >> 10, recent_nonlocal_kib = recent[1] >> 10,
        made_local_kib = made[0] >> 10, made_nonlocal_kib = made[1] >> 10,
        refunded_local_kib = refunded[0] >> 10, refunded_nonlocal_kib = refunded[1] >> 10,
        "stage12 coordinated growth");
    if physical_growth_on() {
        tracing::info!(physical_denied, physical_free_mib = AVAILABLE_PHYSICAL.load(Ordering::Relaxed) >> 20,
            stock_paused = STOCK_PAUSED.load(Ordering::Relaxed), "stage13 physical admission");
    }
}
