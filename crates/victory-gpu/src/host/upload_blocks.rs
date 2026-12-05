//! Stage 42: amortize residency admission of CPU-visible read-only GPU
//! buffers. Each placed buffer has its own resource, state and mapping.
//! Never reuse an offset in a heap: no new aliasing or fence assumptions.
//! The placed resource retains its heap through private data, even after
//! the active block has been replaced or trimmed.

use super::*;
use std::ffi::c_void;
use windows::core::{GUID, HRESULT, IUnknown};

const ALIGN: u64 = 64 << 10;
const SMALL: u64 = 1 << 20;
const MAX: u64 = 4 << 20;
const SMALL_BLOCK: u64 = 4 << 20;
const LARGE_BLOCK: u64 = 16 << 20;
const HEAP_KEY: GUID = GUID::from_u128(0x9c2a3a2b_5d45_4d72_ba01_8ec27e94a348);
const CHARGE_KEY: GUID = GUID::from_u128(0x5a8e6d34_0aa3_4e2d_b05c_42a950da414a);
const NORMAL_LIMIT: u64 = 128 << 20;
const PRESSURED_LIMIT: u64 = 32 << 20;
static LIVE: AtomicU64 = AtomicU64::new(0);
static PEAK: AtomicU64 = AtomicU64::new(0);

// The cap charges all heaps, not just the four active bump cursors. A
// D3D12 private-data interface releases the charge when the heap dies.
struct Charge(u64, &'static AtomicU64);
impl Charge {
    fn take(bytes: u64, limit: u64) -> Option<Self> {
        let charge = Self::take_from(&LIVE, bytes, limit)?;
        PEAK.fetch_max(LIVE.load(Ordering::Relaxed), Ordering::Relaxed);
        Some(charge)
    }
    fn take_from(live: &'static AtomicU64, bytes: u64, limit: u64) -> Option<Self> {
        live.fetch_update(Ordering::AcqRel, Ordering::Relaxed, |old| {
            old.checked_add(bytes).filter(|&n| n <= limit)
        }).ok()?;
        Some(Self(bytes, live))
    }
}
impl Drop for Charge {
    fn drop(&mut self) { self.1.fetch_sub(self.0, Ordering::AcqRel); }
}

#[repr(C)]
struct HeapCharge {
    methods: &'static [*const (); 3],
    references: AtomicU32,
    _charge: Charge,
}
struct ChargeMethods([*const (); 3]);
// SAFETY: immutable function pointers.
unsafe impl Sync for ChargeMethods {}
static METHODS: ChargeMethods = ChargeMethods([
    charge_query as *const (), charge_add as *const (), charge_release as *const (),
]);
unsafe extern "system" fn charge_query(this: *mut c_void, iid: *const GUID, out: *mut *mut c_void) -> HRESULT {
    unsafe {
        if out.is_null() { return HRESULT(0x8000_4003_u32 as i32); }
        if iid.as_ref().is_some_and(|id| *id == IUnknown::IID) {
            charge_add(this);
            *out = this;
            return HRESULT(0);
        }
        *out = std::ptr::null_mut();
    }
    HRESULT(0x8000_4002_u32 as i32)
}
unsafe extern "system" fn charge_add(this: *mut c_void) -> u32 {
    unsafe { (*this.cast::<HeapCharge>()).references.fetch_add(1, Ordering::Relaxed) + 1 }
}
unsafe extern "system" fn charge_release(this: *mut c_void) -> u32 {
    unsafe {
        let left = (*this.cast::<HeapCharge>()).references.fetch_sub(1, Ordering::AcqRel) - 1;
        if left == 0 { drop(Box::from_raw(this.cast::<HeapCharge>())); }
        left
    }
}
fn attach_charge(heap: &ID3D12Heap, charge: Charge) -> windows::core::Result<()> {
    let raw = Box::into_raw(Box::new(HeapCharge { methods: &METHODS.0, references: AtomicU32::new(1), _charge: charge }));
    // SAFETY: a valid IUnknown; on success the heap keeps its reference.
    // On failure our reference releases the charge, and the heap is dropped.
    unsafe {
        let keep = IUnknown::from_raw(raw.cast());
        heap.SetPrivateDataInterface(&CHARGE_KEY, &keep)
    }
}

struct Block {
    heap: ID3D12Heap,
    cursor: u64,
    capacity: u64,
    used_ms: u64,
}

// SAFETY: D3D12 heaps are free-threaded. The cursor is modified only under
// the class mutex. The cloned heap keeps a reservation alive outside it.
unsafe impl Send for Block {}

impl Block {
    fn take(&mut self, bytes: u64, now: u64) -> Option<(ID3D12Heap, u64)> {
        let (at, end) = reserve(self.cursor, self.capacity, bytes)?;
        self.cursor = end;
        self.used_ms = now;
        Some((self.heap.clone(), at))
    }
}

fn reserve(cursor: u64, capacity: u64, bytes: u64) -> Option<(u64, u64)> {
    if bytes == 0 || bytes > MAX || cursor % ALIGN != 0 { return None; }
    let rounded = bytes.div_ceil(ALIGN).checked_mul(ALIGN)?;
    let end = cursor.checked_add(rounded)?;
    (end <= capacity).then_some((cursor, end))
}

// Standard vs write-back, small vs large. At most one active block in
// each class. Live placed buffers may retain older blocks; all of those
// remain charged against LIVE until their heaps are destroyed.
static ACTIVE: [Mutex<Option<Block>>; 4] = [const { Mutex::new(None) }; 4];
static COUNTS: [AtomicU64; 6] = [const { AtomicU64::new(0) }; 6];
// heaps, placements, reused heap, fallback, heap bytes, placed bytes

fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("VICTORY_STAGE42_UPLOAD_BLOCKS"))
}

fn class(size: u64, writeback: bool) -> Option<(usize, u64)> {
    if size == 0 || size > MAX { return None; }
    let large = size > SMALL;
    Some((usize::from(writeback) * 2 + usize::from(large), if large { LARGE_BLOCK } else { SMALL_BLOCK }))
}

pub(super) fn alloc(host: &Host, size: u64, writeback: bool) -> Option<(ID3D12Resource, *mut u8)> {
    if !enabled() { return None; }
    #[cfg(feature = "diagnostics")]
    if crate::replay::record::on() { return None; }
    let (class, capacity) = class(size, writeback)?;
    let now = coarse_ms();
    let existing = ACTIVE[class].lock().unwrap_or_else(|e| e.into_inner())
        .as_mut().and_then(|block| block.take(size, now));
    let reused = existing.is_some();
    let props = if writeback {
        D3D12_HEAP_PROPERTIES {
            Type: D3D12_HEAP_TYPE_CUSTOM,
            CPUPageProperty: D3D12_CPU_PAGE_PROPERTY_WRITE_BACK,
            MemoryPoolPreference: D3D12_MEMORY_POOL_L0,
            ..Default::default()
        }
    } else {
        D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_UPLOAD, ..Default::default() }
    };
    let make = || -> Option<(ID3D12Resource, *mut u8)> {
        let (heap, offset) = if let Some(found) = existing {
            found
        } else {
            // Do not expand a speculative heap during critical pressure.
            // The original exact-sized committed path remains available.
            if crate::residency::critical_commit() || crate::residency::physical_critical()
                || (size > SMALL && crate::residency::pressured()) { return None; }
            let limit = if crate::residency::pressured() { PRESSURED_LIMIT } else { NORMAL_LIMIT };
            let charge = Charge::take(capacity, limit)?;
            let desc = D3D12_HEAP_DESC {
                SizeInBytes: capacity,
                Properties: props,
                Alignment: ALIGN,
                Flags: D3D12_HEAP_FLAG_ALLOW_ONLY_BUFFERS | not_resident(),
            };
            let mut heap: Option<ID3D12Heap> = None;
            // SAFETY: a normal CPU-visible buffer heap, made resident by the
            // same helper as the old committed upload path, before use.
            unsafe { host.device.CreateHeap(&desc, &mut heap) }.ok()?;
            let heap = heap?;
            resident_upload(&host.device, &heap).ok()?;
            attach_charge(&heap, charge).ok()?;
            COUNTS[0].fetch_add(1, Ordering::Relaxed);
            COUNTS[4].fetch_add(capacity, Ordering::Relaxed);
            let mut block = Block { heap, cursor: 0, capacity, used_ms: now };
            let reserved = block.take(size, now)?;
            // Another creator may have installed a block meanwhile. Both
            // reservations remain valid; do not hold a mutex over admission.
            let old = ACTIVE[class].lock().unwrap_or_else(|e| e.into_inner()).replace(block);
            drop(old);
            reserved
        };
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Width: size,
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            ..Default::default()
        };
        let state = if writeback { D3D12_RESOURCE_STATE_COMMON } else { D3D12_RESOURCE_STATE_GENERIC_READ };
        let mut buffer: Option<ID3D12Resource> = None;
        let mut data = std::ptr::null_mut();
        // SAFETY: the reservation is exclusive, aligned and never reused;
        // the heap is resident and held locally until attached to the resource.
        unsafe { host.device.CreatePlacedResource(&heap, offset, &desc, state, None, &mut buffer) }.ok()?;
        let buffer = buffer?;
        let keep = heap.cast::<IUnknown>().ok()?;
        unsafe { buffer.SetPrivateDataInterface(&HEAP_KEY, &keep) }.ok()?;
        unsafe { buffer.Map(0, None, Some(&mut data)) }.ok()?;
        if data.is_null() { return None; }
        COUNTS[1].fetch_add(1, Ordering::Relaxed);
        COUNTS[2].fetch_add(u64::from(reused), Ordering::Relaxed);
        COUNTS[5].fetch_add(size, Ordering::Relaxed);
        Some((buffer, data.cast()))
    };
    let out = make();
    if out.is_none() { COUNTS[3].fetch_add(1, Ordering::Relaxed); }
    out
}

pub(super) fn trim() {
    if !enabled() { return; }
    let now = coarse_ms();
    let critical = crate::residency::critical_commit() || crate::residency::physical_critical();
    let pressure = crate::residency::pressured();
    for class in &ACTIVE {
        let old = {
            let mut block = class.lock().unwrap_or_else(|e| e.into_inner());
            if critical || block.as_ref().is_some_and(|b| now.saturating_sub(b.used_ms) >= if pressure { 2_000 } else { 30_000 }) {
                block.take()
            } else { None }
        };
        drop(old);
    }
}

pub(super) fn counts() -> [u64; 6] { COUNTS.each_ref().map(|n| n.load(Ordering::Relaxed)) }

pub(super) fn log() {
    if !enabled() { return; }
    let [heaps, placed, reused, fallback, heap_bytes, placed_bytes] = counts();
    tracing::info!(heaps, placed, reused, fallback, heap_bytes, placed_bytes,
        live_heap_bytes = LIVE.load(Ordering::Relaxed), peak_heap_bytes = PEAK.load(Ordering::Relaxed),
        "stage42 upload heap blocks (cumulative)");
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn stage42_upload_heap_charge_is_bounded() {
        static TEST_LIVE: AtomicU64 = AtomicU64::new(0);
        let a = Charge::take_from(&TEST_LIVE, ALIGN, 2 * ALIGN).unwrap();
        let b = Charge::take_from(&TEST_LIVE, ALIGN, 2 * ALIGN).unwrap();
        assert!(Charge::take_from(&TEST_LIVE, 1, 2 * ALIGN).is_none());
        drop(a);
        let c = Charge::take_from(&TEST_LIVE, ALIGN, 2 * ALIGN).unwrap();
        drop((b,c));
        assert_eq!(TEST_LIVE.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn stage42_upload_block_reservations_never_overlap() {
        for capacity in [SMALL_BLOCK, LARGE_BLOCK] {
            let mut cursor = 0;
            for bytes in [1, 65536, 65537, 13, 1 << 20, 2 << 20, 4 << 20].into_iter().cycle().take(100) {
                if let Some((at, end)) = reserve(cursor, capacity, bytes) {
                    assert_eq!(at, cursor);
                    assert_eq!(end % ALIGN, 0);
                    assert!(end - at >= bytes && end <= capacity);
                    cursor = end;
                }
            }
            assert_eq!(reserve(capacity, capacity, 1), None);
        }
        assert_eq!(reserve(1, SMALL_BLOCK, 32), None);
        assert_eq!(reserve(0, SMALL_BLOCK, 0), None);
        assert_eq!(reserve(0, LARGE_BLOCK, MAX + 1), None);
        assert_ne!(class(65536, false), class(65536, true));
        assert_ne!(class(65536, false), class(MAX, false));
    }

    fn adapter(host: &Host) {
        assert!(!host.software, "hardware D3D12 required for this measurement");
        let desc = unsafe {
            CreateDXGIFactory2::<IDXGIFactory4>(DXGI_CREATE_FACTORY_FLAGS(0))
                .and_then(|f| f.EnumAdapterByLuid::<IDXGIAdapter1>(host.device.GetAdapterLuid()))
                .and_then(|a| a.GetDesc1()).expect("adapter identity")
        };
        println!("STAGE42_ADAPTER,{}", String::from_utf16_lossy(&desc.Description).trim_end_matches('\0'));
    }

    fn allocate(host: &Host, bytes: u64, wb: bool) -> (ID3D12Resource, *mut u8) {
        (if wb { host.writeback_upload_buffer(bytes) } else { host.upload_buffer(bytes) })
            .expect("upload allocation")
    }

    // Must be run in a separate process, like the existing D3D12 tests.
    // Exercise real pooled resources and their heap references, rather than
    // just the bump arithmetic. No game or title assets are used.
    #[test]
    #[ignore = "hardware D3D12; VICTORY_STAGE42_UPLOAD_BLOCKS=1"]
    fn stage42_upload_blocks_gpu_copy() {
        let host = host().expect("D3D12 host");
        adapter(host);
        assert!(enabled(), "enable VICTORY_STAGE42_UPLOAD_BLOCKS");
        let before = counts();
        const N: usize = 16;
        const CHUNK: u64 = 256;
        let mut buffers = Vec::new();
        for wb in [false,true] {
            for i in 0..N {
                let size = [64 << 10, 256 << 10, 1 << 20, 65537][i % 4];
                let (buffer, data) = allocate(host, size, wb);
                let byte = (buffers.len() + 1) as u8;
                unsafe { std::ptr::write_bytes(data, byte, CHUNK as usize); }
                buffers.push((buffer, byte));
            }
        }
        let after = counts();
        println!("STAGE42_UPLOAD_COPY,placed={},heaps={},fallback={}",
            after[1]-before[1],after[0]-before[0],after[3]-before[3]);
        if after[1] == before[1] {
            println!("STAGE42_INCONCLUSIVE,no placed allocations (pressure or driver refusal)");
            return;
        }
        // Drop pool-owned heap references while all placed resources are
        // still live. Each resource must independently retain its heap.
        for class in &ACTIVE {
            let old = class.lock().unwrap_or_else(|e| e.into_inner()).take();
            drop(old);
        }
        assert!(LIVE.load(Ordering::Relaxed) != 0);
        let bytes = buffers.len() as u64 * CHUNK;
        let back = host.read_back_buffer(bytes).expect("readback buffer");
        let (allocator, list) = host.make_prelude().expect("test command list");
        // SAFETY: isolated test process; all source ranges and destination
        // slots are disjoint and live until the fence completes. Upload
        // resources use GENERIC_READ; custom WB buffers promote from COMMON.
        unsafe {
            allocator.Reset().unwrap();
            list.Reset(&allocator, None).unwrap();
            for (i,(buffer,_)) in buffers.iter().enumerate() {
                list.CopyBufferRegion(&back, i as u64 * CHUNK, buffer, 0, CHUNK);
            }
            list.Close().unwrap();
            let mut submitted = host.submitted.lock().unwrap_or_else(|e| e.into_inner());
            wait_sent();
            *submitted += 1;
            host.queue.ExecuteCommandLists(&[Some(list.cast().unwrap())]);
            host.queue.Signal(&host.fence, *submitted).unwrap();
            host.fence.SetEventOnCompletion(*submitted, host.event).unwrap();
            assert_eq!(WaitForSingleObject(host.event, INFINITE), windows::Win32::Foundation::WAIT_OBJECT_0);
            let mut ptr = std::ptr::null_mut();
            back.Map(0, Some(&D3D12_RANGE { Begin: 0, End: bytes as usize }), Some(&mut ptr)).unwrap();
            let out = std::slice::from_raw_parts(ptr.cast::<u8>(), bytes as usize);
            for (i,(_,byte)) in buffers.iter().enumerate() {
                assert!(out[i*CHUNK as usize..(i+1)*CHUNK as usize].iter().all(|v| v == byte), "buffer {i}");
            }
            back.Unmap(0, Some(&D3D12_RANGE { Begin: 0, End: 0 }));
        }
        drop(buffers);
        println!("STAGE42_UPLOAD_COPY,verified_bytes={bytes},remaining_heap_bytes={}", LIVE.load(Ordering::Relaxed));
    }

    #[test]
    #[ignore = "hardware D3D12 allocation benchmark; no game"]
    fn stage42_upload_allocation_costs() {
        let host = host().expect("D3D12 host");
        adapter(host);
        println!("STAGE42_ALLOC_HEADER,kind,size,batch,successful,p50_us,p95_us,max_us,total_us,residency_calls,residency_us,heaps,placed,fallback,heap_bytes,placed_bytes,live_heap_bytes");
        for kind in ["upload","writeback","shared","local"] {
            for (size,n) in [(64u64<<10,128usize),(256<<10,64),(1<<20,32),(4<<20,8)] {
                for batch in 0..3 {
                    let before = counts();
                    let r_before = [RESIDENT[0].load(Ordering::Relaxed),RESIDENT[1].load(Ordering::Relaxed)];
                    let mut timings = Vec::with_capacity(n);
                    let mut held = Vec::with_capacity(n);
                    for _ in 0..n {
                        let began = std::time::Instant::now();
                        let made = match kind {
                            "upload" => host.upload_buffer(size).map(|(b,_)|b),
                            "writeback" => host.writeback_upload_buffer(size).map(|(b,_)|b),
                            "shared" => host.shared_buffer(size).map(|(b,_)|b),
                            _ => host.uav_buffer(size),
                        };
                        let elapsed = began.elapsed().as_secs_f64()*1e6;
                        if let Some(buffer) = made { held.push(buffer); timings.push(elapsed); }
                    }
                    let total: f64 = timings.iter().sum();
                    timings.sort_by(f64::total_cmp);
                    let q = |p: usize| timings.get((timings.len().saturating_sub(1))*p/100).copied().unwrap_or(0.0);
                    let after = counts();
                    let r_after = [RESIDENT[0].load(Ordering::Relaxed),RESIDENT[1].load(Ordering::Relaxed)];
                    println!("STAGE42_ALLOC,{kind},{size},{batch},{},{:.3},{:.3},{:.3},{total:.3},{},{},{},{},{},{},{},{}",
                        held.len(),q(50),q(95),q(100),r_after[0]-r_before[0],r_after[1]-r_before[1],
                        after[0]-before[0],after[1]-before[1],after[3]-before[3],after[4]-before[4],after[5]-before[5],LIVE.load(Ordering::Relaxed));
                    if held.len() != n { println!("STAGE42_INCOMPLETE,kind={kind},requested={n},successful={}",held.len()); }
                    drop(held);
                }
            }
        }
    }

    #[cfg(feature = "diagnostics")]
    #[test]
    #[ignore = "standalone hardware driver command-allocator memory measurement"]
    fn stage42_command_allocator_memory() {
        let host = host().expect("D3D12 host");
        adapter(host);
        let n = std::env::var("VICTORY_STAGE42_BENCH_LISTS").ok().and_then(|s| s.parse::<usize>().ok()).unwrap_or(64).clamp(8,128);
        let commands = 2048;
        let report = |phase: &str, began: std::time::Instant, base: u64| {
            let private = private_bytes();
            println!("STAGE42_LISTS,{phase},{n},{commands},{:.3},{private},{}",began.elapsed().as_secs_f64()*1000.0,private as i128-base as i128);
        };
        // No commands are submitted. This isolates driver recording and
        // high-water allocator retention from GPU execution and game activity.
        let (src,_) = host.upload_buffer(65536).expect("upload");
        let dst = host.read_back_buffer(65536).expect("readback");
        let base = private_bytes();
        println!("STAGE42_LISTS_HEADER,phase,lists,commands_per_list,ms,private_bytes,delta_from_base");
        let began = std::time::Instant::now();
        let mut lists = Vec::with_capacity(n);
        unsafe {
            for _ in 0..n {
                let allocator: ID3D12CommandAllocator = host.device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT).unwrap();
                let list: ID3D12GraphicsCommandList = host.device.CreateCommandList(0,D3D12_COMMAND_LIST_TYPE_DIRECT,&allocator,None).unwrap();
                list.Close().unwrap();
                lists.push((allocator,list));
            }
            report("created",began,base);
            let began = std::time::Instant::now();
            for (allocator,list) in &lists {
                allocator.Reset().unwrap();
                list.Reset(allocator,None).unwrap();
                for i in 0..commands { list.CopyBufferRegion(&dst,(i % 256)*256,&src,(i % 256)*256,256); }
                list.Close().unwrap();
            }
            report("recorded",began,base);
            let began = std::time::Instant::now();
            for (allocator,list) in &lists {
                allocator.Reset().unwrap();
                list.Reset(allocator,None).unwrap();
                list.Close().unwrap();
            }
            report("reset",began,base);
            let began = std::time::Instant::now();
            for (allocator,list) in &mut lists {
                let fresh: ID3D12CommandAllocator = host.device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT).unwrap();
                list.Reset(&fresh,None).unwrap();
                list.Close().unwrap();
                *allocator = fresh;
            }
            report("allocator_replaced",began,base);
        }
        let began = std::time::Instant::now();
        drop(lists);
        report("all_released",began,base);
    }
}
