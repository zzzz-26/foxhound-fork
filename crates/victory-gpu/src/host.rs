//! The host GPU: one D3D12 device and direct queue (decision 0007), and a
//! window to present on.
//!
//! shortcut: every submission is waited for, so CPU and GPU never overlap
//! (unless `VICTORY_LATE_WAIT=1`, see [`late`]);
//! overlap them with per-submission fences once more than clears run.

use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};

use windows::Win32::Foundation::{HANDLE, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_12_0;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Dxgi::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::{CreateEventW, INFINITE, WaitForSingleObject};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{Interface, PCWSTR, w};

/// Resource states without the console's own bits (compression hints from
/// bit 25 up), which the host rejects.
pub(crate) fn pc_state(state: u32) -> u32 {
    state & 0x01ff_ffff
}

/// A console state as a host texture state: PC bits only, and none of the
/// buffer-only ones the console allows on textures (vertex, constant and
/// index buffer, stream out, indirect arguments, as in "generic read").
pub(crate) fn texture_state(state: u32) -> u32 {
    const BUFFER_ONLY: u32 = 0x1 | 0x2 | 0x100 | 0x200;
    pc_state(state) & !BUFFER_ONLY
}

/// Render target views live only until their command is recorded, so a
/// ring of host descriptors is enough.
const RTV_RING: u32 = 1024;

pub(crate) struct Host {
    pub(crate) device: ID3D12Device,
    queue: ID3D12CommandQueue,
    fence: ID3D12Fence,
    /// The last value signalled on `fence`, behind the submission lock.
    submitted: Mutex<u64>,
    event: HANDLE,
    rtvs: ID3D12DescriptorHeap,
    rtv_size: u32,
    /// A ring of depth views, used as `rtvs`.
    dsvs: ID3D12DescriptorHeap,
    dsv_size: u32,
    next_dsv: AtomicU32,
    /// With `VICTORY_D3D12_DEBUG` set (diagnostics builds): the debug
    /// layer's messages.
    messages: Option<ID3D12InfoQueue>,
    next_rtv: AtomicU32,
    presenter: Mutex<Option<Presenter>>,
    /// The adapter the device is on, for its memory budget
    /// ([`Host::video_memory`]); `None` if the system does not name it.
    adapter: Option<IDXGIAdapter3>,
    /// Whether that adapter is a software one (WARP or the basic render
    /// driver), which may advertise a feature it does not enforce.
    pub(crate) software: bool,
    /// 1-descriptor shader-visible fallback heaps bound when a command list
    /// omits a view or sampler heap while using directly-indexed root signatures.
    fallback_view: OnceLock<Option<ID3D12DescriptorHeap>>,
    fallback_sampler: OnceLock<Option<ID3D12DescriptorHeap>>,
    /// With [`relay_copy`]: the card's copy queue and the list for it, made
    /// once ([`Host::relay_copying`]); `None` inside if they could not be.
    relay_copying: OnceLock<Option<(Prelude, ID3D12CommandQueue)>>,
}

// SAFETY: D3D12 devices, queues, fences and descriptor heaps are
// free-threaded; the event handle is only waited on under `submitted`.
unsafe impl Send for Host {}
// SAFETY: as above.
unsafe impl Sync for Host {}

/// Host objects the title let go of while a submission may still use them
/// (a texture its descriptors name, a descriptor slot's old resource), by
/// the submission count they wait for. The title's descriptor writes and
/// releases reach the host at once, from its own threads, while the host
/// runs a submission: freeing there is a GPU page fault on the freed
/// texture (a device hang).
static RETIRED: Mutex<std::collections::VecDeque<(u64, Retired)>> =
    Mutex::new(std::collections::VecDeque::new());
/// Submissions started and finished (waited for).
static STARTED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static FINISHED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// A retired object, dropped on whatever thread finishes the submission.
#[allow(dead_code)]
enum Retired {
    Any(Box<dyn std::any::Any>),
    /// What a descriptor slot showed: 20,000 a frame, without a box each.
    Resource(ID3D12Resource),
    // One queue node for a descriptor retirement batch, same fence and order.
    Resources(Vec<ID3D12Resource>),
}
impl Retired {
    fn count(&self) -> u64 {
        match self { Self::Resources(resources) => resources.len() as u64, _ => 1 }
    }
}
fn stage41_bulk_retire() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("VICTORY_STAGE41_BULK_RETIRE"))
}
// SAFETY: what is retired is D3D12 objects (free-threaded) and the
// reference-counted wrappers holding them, dropped once.
unsafe impl Send for Retired {}

/// Milliseconds since the first call.
pub(crate) fn now_ms() -> u64 {
    static EPOCH: OnceLock<std::time::Instant> = OnceLock::new();
    EPOCH
        .get_or_init(std::time::Instant::now)
        .elapsed()
        .as_millis() as u64
}

/// [`now_ms`] to the system's tick (16 ms): a few nanoseconds, where the
/// performance counter's are 25. For what is noted tens of thousands of
/// times a frame and read in tenths of a second.
pub(crate) fn coarse_ms() -> u64 {
    use windows_sys::Win32::System::SystemInformation::GetTickCount64;
    // The same beginning as `now_ms`.
    static BEGAN: OnceLock<u64> = OnceLock::new();
    // SAFETY: a plain query.
    let now = unsafe { GetTickCount64() };
    now.saturating_sub(*BEGAN.get_or_init(|| now.saturating_sub(now_ms())))
}

/// This moment, for telling later how long ago it was ([`long_ago`]): the
/// frames begun so far (high half, `crate::frame::current`) and tenths of a
/// second since the start. Host copies of title memory, staging buffers and
/// host textures note when they were last used with it.
pub(crate) fn moment() -> u64 {
    (crate::frame::current() << 32) | ((coarse_ms() / 100) & 0xffff_ffff)
}

/// Whether `moment` lies at least `ms` milliseconds and `frames` frames
/// back. Both: at seconds per frame, what every frame uses is not touched
/// for seconds, and at many frames per second not for many frames. (A title
/// that never waits for frames has no frame count: nothing is then idle.)
pub(crate) fn long_ago(moment: u64, ms: u64, frames: u64) -> bool {
    let now = self::moment();
    let tenths = (now & 0xffff_ffff).saturating_sub(moment & 0xffff_ffff);
    (now >> 32).saturating_sub(moment >> 32) >= frames && tenths * 100 >= ms
}

/// Available physical RAM on the host in bytes, from `GlobalMemoryStatusEx`.
pub(crate) fn available_physical_ram() -> Option<u64> {
    use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    // SAFETY: plain data the call fills in.
    let mut m: MEMORYSTATUSEX = unsafe { std::mem::zeroed() };
    m.dwLength = std::mem::size_of::<MEMORYSTATUSEX>() as u32;
    // SAFETY: a sized structure.
    let ok = unsafe { GlobalMemoryStatusEx(&mut m) } != 0;
    ok.then_some(m.ullAvailPhys)
}

/// How long host copies of textures the title fills must have been idle to
/// be let go, in milliseconds, and how many bytes of them go at most (the
/// longest idle first): none but those of ten minutes while what is in use
/// of the card (`used`: without what our own blocks have free, with what is
/// kept free for others) is under 88 % of its budget, else enough to come
/// down to 85 %. `VICTORY_TEXTURE_KEEP=0`: [`vram_idle_ms`]' older rule,
/// all that are idle; `=1`: that rule with its two longer times.
///
/// (By those times everything idle for 2.5 s went from 75 % of the budget
/// on: 61,000 of them in the first 300 s of session play-1125-0203, at 78 to
/// 80 %, of which 13,000 were made and uploaded again.)
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn vram_keep(budget: u64, used: u64) -> (u64, u64) {
    vram_keep_below(budget, used, budget / 100 * 90)
}

/// [`vram_keep`] around the texture queue's line `line` (`crate::resource::room_line`)
/// instead of 90 % of the budget: none go while `used` is 2 % of the budget
/// under it or more, those idle 5 s go down to 5 % under it while it is
/// under 5 % over it, those idle 1.5 s above that. (At a line of 90 %: 88,
/// 85 and 95 %, as [`vram_keep`] was.)
pub(crate) fn vram_keep_below(budget: u64, used: u64, line: u64) -> (u64, u64) {
    const KEPT_MS: u64 = 600_000;
    const IDLE_MS: u64 = 5_000;
    const SHORT_MS: u64 = 1_500;
    if budget == 0 {
        return (IDLE_MS, u64::MAX);
    }
    let step = budget / 100;
    let aim = line.saturating_sub(5 * step);
    if used < line.saturating_sub(2 * step) {
        (KEPT_MS, u64::MAX)
    } else if used < line + 5 * step {
        (IDLE_MS, used.saturating_sub(aim))
    } else {
        (SHORT_MS, used.saturating_sub(aim))
    }
}

/// Effective idle timeout (in milliseconds) for VRAM-backed host textures,
/// scaled down under VRAM pressure. Never returns less than 1,000 ms so
/// handles not yet recorded into a list or slot remain protected.
///
/// With room on the card nothing has to go: in session play-1125-0127 88,000
/// of them (31 GB) went after 5 s with 7 GB of the card free, and 24,700
/// (12 GB) had to be made and uploaded again.
/// `VICTORY_TEXTURE_KEEP=0`: 5 s there too, as before.
pub(crate) fn vram_idle_ms(video_memory: Option<[u64; 4]>) -> u64 {
    static KEEP: OnceLock<bool> = OnceLock::new();
    let keep =
        *KEEP.get_or_init(|| std::env::var_os("VICTORY_TEXTURE_KEEP").is_none_or(|v| v != "0"));
    vram_idle_for(video_memory, keep)
}

fn vram_idle_for(video_memory: Option<[u64; 4]>, keep: bool) -> u64 {
    const KEPT_MS: u64 = 600_000;
    const LONG_MS: u64 = 30_000;
    const NORMAL_MS: u64 = 5_000;
    const MODERATE_MS: u64 = 2_500;
    const HIGH_MS: u64 = 1_000;
    let Some([budget, used, ..]) = video_memory else {
        return NORMAL_MS;
    };
    if budget == 0 {
        return NORMAL_MS;
    }
    let used_pct = (u128::from(used) * 100) / u128::from(budget);
    if used_pct >= 85 {
        HIGH_MS
    } else if used_pct >= 75 {
        MODERATE_MS
    } else if !keep {
        NORMAL_MS
    } else if used_pct >= 68 {
        LONG_MS
    } else {
        KEPT_MS
    }
}

/// Whether new memory is made resident, and waited for, before anything can
/// name it (on by default; `VICTORY_WAIT_RESIDENT=0`: as before). A heap or
/// resource of the default kind is resident once it is made, but its
/// mapping into the card's address space is work of the system's that runs
/// later: only lists sent after it wait for it. Lists sent before run on,
/// and read our descriptor heaps as they are: a slot that shows a texture
/// in a new block is a page fault for them until the block is mapped. The
/// device losses of the night of 2026-11-25 were that (run n08: the fault
/// lay in a texture made in the same tenth of a second, in a new block).
fn wait_resident() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_WAIT_RESIDENT").is_none_or(|v| v != "0"))
}

/// The flag memory is made with that [`resident`] waits for.
pub(crate) fn not_resident() -> D3D12_HEAP_FLAGS {
    if wait_resident() {
        D3D12_HEAP_FLAG_CREATE_NOT_RESIDENT
    } else {
        D3D12_HEAP_FLAG_NONE
    }
}

/// A queue of its own that new memory is waited for with ([`mapped`]).
struct Aside {
    queue: ID3D12CommandQueue,
    list: ID3D12CommandList,
    fence: ID3D12Fence,
    event: windows::Win32::Foundation::HANDLE,
    value: u64,
    _keep: (ID3D12CommandAllocator, [ID3D12Resource; 2]),
}
// SAFETY: D3D12 objects are free-threaded, the event is waited on by one
// thread at a time (the lock).
unsafe impl Send for Aside {}

/// New memory of the card is mapped into its address space when this
/// returns: a copy of a few bytes is sent to a queue of ours after the
/// memory was made, which the system starts only when all mappings asked
/// for so far are done, and waited for. (`MakeResident` came back before
/// that: run n11 was lost as n08 was with it alone.) Best done off a hot
/// path: a tenth of a millisecond to some.
pub(crate) fn mapped(device: &ID3D12Device) -> windows::core::Result<()> {
    if wait_resident() && residency_batch::mapped_on() {
        return residency_batch::mapped(device);
    }
    mapped_now(device)
}

fn mapped_now(device: &ID3D12Device) -> windows::core::Result<()> {
    static ASIDE: Mutex<Option<Aside>> = Mutex::new(None);
    if !wait_resident() {
        return Ok(());
    }
    let started = std::time::Instant::now();
    let mut aside = ASIDE.lock().unwrap_or_else(|e| e.into_inner());
    // SAFETY: plain object creation; the objects the list names are kept.
    unsafe {
        if aside.is_none() {
            let buffer = |kind: D3D12_HEAP_TYPE,
                          state: D3D12_RESOURCE_STATES|
             -> windows::core::Result<ID3D12Resource> {
                let mut made: Option<ID3D12Resource> = None;
                device.CreateCommittedResource(
                    &D3D12_HEAP_PROPERTIES {
                        Type: kind,
                        ..Default::default()
                    },
                    D3D12_HEAP_FLAG_NONE,
                    &D3D12_RESOURCE_DESC {
                        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                        Width: 256,
                        Height: 1,
                        DepthOrArraySize: 1,
                        MipLevels: 1,
                        SampleDesc: DXGI_SAMPLE_DESC {
                            Count: 1,
                            Quality: 0,
                        },
                        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
                        ..Default::default()
                    },
                    state,
                    None,
                    &mut made,
                )?;
                made.ok_or_else(windows::core::Error::empty)
            };
            let from = buffer(D3D12_HEAP_TYPE_UPLOAD, D3D12_RESOURCE_STATE_GENERIC_READ)?;
            let to = buffer(D3D12_HEAP_TYPE_READBACK, D3D12_RESOURCE_STATE_COPY_DEST)?;
            let queue: ID3D12CommandQueue =
                device.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC {
                    Type: D3D12_COMMAND_LIST_TYPE_COPY,
                    ..Default::default()
                })?;
            let allocator: ID3D12CommandAllocator =
                device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_COPY)?;
            let list: ID3D12GraphicsCommandList =
                device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_COPY, &allocator, None)?;
            list.CopyBufferRegion(&to, 0, &from, 0, 16);
            list.Close()?;
            *aside = Some(Aside {
                queue,
                list: list.cast()?,
                fence: device.CreateFence(0, D3D12_FENCE_FLAG_NONE)?,
                event: CreateEventW(None, false, false, None)?,
                value: 0,
                _keep: (allocator, [from, to]),
            });
        }
        let Some(a) = aside.as_mut() else {
            return Ok(());
        };
        a.queue.ExecuteCommandLists(&[Some(a.list.clone())]);
        a.value += 1;
        a.queue.Signal(&a.fence, a.value)?;
        if a.fence.GetCompletedValue() < a.value {
            a.fence.SetEventOnCompletion(a.value, a.event)?;
            let waited = WaitForSingleObject(a.event, INFINITE);
            if waited != windows::Win32::Foundation::WAIT_OBJECT_0 {
                return Err(windows::core::Error::from_hresult(windows::Win32::Foundation::E_FAIL));
            }
        }
        let completed = a.fence.GetCompletedValue();
        if completed == u64::MAX {
            device.GetDeviceRemovedReason()?;
            return Err(windows::core::Error::from_hresult(windows::Win32::Foundation::E_FAIL));
        }
        if completed < a.value {
            return Err(windows::core::Error::from_hresult(windows::Win32::Foundation::E_FAIL));
        }
    }
    let us = started.elapsed().as_micros() as u64;
    MAPPED[0].fetch_add(1, Ordering::Relaxed);
    MAPPED[1].fetch_add(us, Ordering::Relaxed);
    MAPPED[2].fetch_max(us, Ordering::Relaxed);
    let n = MAPPED[0].load(Ordering::Relaxed);
    if n == 1 || n.is_multiple_of(200) {
        tracing::info!(
            "new card memory waited for until it is mapped (VICTORY_WAIT_RESIDENT=0: not), since the start: {n} times, {:.1} ms, the longest {:.1} ms",
            MAPPED[1].load(Ordering::Relaxed) as f64 / 1000.0,
            MAPPED[2].load(Ordering::Relaxed) as f64 / 1000.0
        );
    }
    Ok(())
}

/// Spans of a refresh flush one thread takes at a time: 32, as in 0.8.2.
/// 0.8.3 took 128, which leaves fewer pieces to share between the threads
/// when a flush has a few hundred spans; it was not measured on its own.
const SPANS_A_CHUNK: usize = 32;

/// Times, microseconds and the longest of [`mapped`].
static MAPPED: [std::sync::atomic::AtomicU64; 3] =
    [const { std::sync::atomic::AtomicU64::new(0) }; 3];

/// Whether memory of ours the card reads or writes every frame (the title's
/// render targets, depth and unordered access textures; buffers in the card's
/// memory) is marked high priority for residency
/// (`VICTORY_RESIDENCY_PRIORITY=1`; off unless set, and only on a PC with at
/// least `VICTORY_RESIDENCY_PRIORITY_MIN_GB` of memory, 24 unless set): when the
/// process goes over its video memory budget the system then moves textures
/// the title fills (normal priority) to the PC's memory before them. Nothing
/// is made or kept that would not be. After victory-tapin `keep_high` and
/// another port of this layer, where an 8 GB card went from 3.4 to 14.9 fps
/// and a 16 GB laptop lost the device with it on: hence the gate.
pub(crate) fn residency_priority() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        if !std::env::var_os("VICTORY_RESIDENCY_PRIORITY").is_some_and(|v| v == "1") {
            return false;
        }
        use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
        // SAFETY: plain data the call fills in.
        let mut m: MEMORYSTATUSEX = unsafe { std::mem::zeroed() };
        m.dwLength = std::mem::size_of::<MEMORYSTATUSEX>() as u32;
        // SAFETY: a sized structure.
        let total = if unsafe { GlobalMemoryStatusEx(&mut m) } != 0 { m.ullTotalPhys } else { 0 };
        let min_gb = std::env::var("VICTORY_RESIDENCY_PRIORITY_MIN_GB").ok().and_then(|v| v.trim().parse::<u64>().ok()).unwrap_or(24);
        let on = total >= min_gb << 30;
        tracing::info!(
            on,
            pc_memory_mb = total >> 20,
            min_gb,
            "memory the card uses every frame marked high priority for residency (VICTORY_RESIDENCY_PRIORITY=1)"
        );
        on
    })
}

/// Objects marked by [`keep_high`], and the marks the system refused.
pub(crate) static PRIORITY_HIGH: [std::sync::atomic::AtomicU64; 2] = [const { std::sync::atomic::AtomicU64::new(0) }; 2];

/// Marks `object` (a heap or committed resource) high priority for
/// residency, with [`residency_priority`]. A placed resource cannot be
/// marked (its heap is): the system refuses it, counted.
pub(crate) fn keep_high(device: &ID3D12Device, object: &impl Interface) {
    if !residency_priority() {
        return;
    }
    let (Ok(device), Ok(object)) = (device.cast::<ID3D12Device1>(), object.cast::<ID3D12Pageable>()) else {
        PRIORITY_HIGH[1].fetch_add(1, Ordering::Relaxed);
        return;
    };
    let objects = [Some(object)];
    let priorities = [D3D12_RESIDENCY_PRIORITY_HIGH];
    // SAFETY: one live object of the device's and its priority.
    let done = unsafe { device.SetResidencyPriority(1, objects.as_ptr(), priorities.as_ptr()) };
    PRIORITY_HIGH[usize::from(done.is_err())].fetch_add(1, Ordering::Relaxed);
    let n = PRIORITY_HIGH[0].load(Ordering::Relaxed) + PRIORITY_HIGH[1].load(Ordering::Relaxed);
    if n == 1 || n.is_power_of_two() && n >= 1024 {
        tracing::info!(
            marked = PRIORITY_HIGH[0].load(Ordering::Relaxed),
            refused = PRIORITY_HIGH[1].load(Ordering::Relaxed),
            "memory of ours marked high priority for residency (VICTORY_RESIDENCY_PRIORITY=1)"
        );
    }
}

/// Rare slow-path reporting, independent of the six-frame timeline.
fn stage39_stall_log() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("VICTORY_STAGE39_STALL_LOG"))
}

/// New memory (made with [`not_resident`]) is resident when this returns.
/// Counted by the place that asked ([`RESIDENT_BY`]): the calls ran at about
/// three times 0.8.2's rate on one PC, and single waits reached 1.6 s under
/// memory pressure (#462), with nothing to tell which kind of memory waited.
#[track_caller]
pub(crate) fn resident(device: &ID3D12Device, object: &impl Interface) -> windows::core::Result<()> {
    resident_impl(device, object, false)
}

/// Only the two CPU upload allocation paths opt into grouped MakeResident.
/// Other heaps/resources retain their original independent admission.
#[track_caller]
fn resident_upload(device: &ID3D12Device, object: &impl Interface) -> windows::core::Result<()> {
    resident_impl(device, object, true)
}

#[track_caller]
fn resident_impl(device: &ID3D12Device, object: &impl Interface, upload: bool) -> windows::core::Result<()> {
    if !wait_resident() {
        return Ok(());
    }
    let caller = std::panic::Location::caller();
    let started = std::time::Instant::now();
    let object: ID3D12Pageable = object.cast()?;
    // SAFETY: a live heap or resource of the device's.
    let made = if upload && residency_batch::resident_on() {
        residency_batch::resident(device, object)
    } else {
        unsafe { device.MakeResident(&[Some(object)]) }
    };
    let us = started.elapsed().as_micros() as u64;
    if us >= 50_000 && stage39_stall_log() {
        tracing::warn!(frame = crate::frame::current(), elapsed_ms = us as f64 / 1000.0,
            runtime_ms = now_ms(), file = caller.file(), line = caller.line(), upload,
            success = made.is_ok(), "stage39 slow residency admission");
    }
    crate::list::thin::waited(us);
    RESIDENT[0].fetch_add(1, Ordering::Relaxed);
    RESIDENT[1].fetch_add(us, Ordering::Relaxed);
    RESIDENT[2].fetch_max(us, Ordering::Relaxed);
    {
        // (A handful of places; a kernel call costs far more than the lock.)
        let mut by = RESIDENT_BY.lock().unwrap_or_else(|e| e.into_inner());
        match by.iter_mut().find(|(at, ..)| std::ptr::eq(*at, caller)) {
            Some((_, n, all, most)) => {
                *n += 1;
                *all += us;
                *most = (*most).max(us);
            }
            None => by.push((caller, 1, us, us)),
        }
    }
    static SAID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = RESIDENT[0].load(Ordering::Relaxed);
    if n >= 1000 * (SAID.load(Ordering::Relaxed) + 1) {
        SAID.store(n / 1000, Ordering::Relaxed);
        let by = {
            let mut by = RESIDENT_BY.lock().unwrap_or_else(|e| e.into_inner()).clone();
            by.sort_unstable_by_key(|&(_, _, all, _)| std::cmp::Reverse(all));
            by.iter()
                .take(6)
                .map(|(at, n, all, most)| {
                    let file = at.file().rsplit(['/', '\\']).next().unwrap_or(at.file());
                    format!("{file}:{} {n} times {:.1} ms (longest {:.1})", at.line(), *all as f64 / 1e3, *most as f64 / 1e3)
                })
                .collect::<Vec<_>>()
                .join("; ")
        };
        tracing::info!(
            "new memory waited for (VICTORY_WAIT_RESIDENT=0: not), since the start: {n} times, {:.1} ms, the longest {:.1} ms; by the place that asked, the longest in all first: {by}",
            RESIDENT[1].load(Ordering::Relaxed) as f64 / 1000.0,
            RESIDENT[2].load(Ordering::Relaxed) as f64 / 1000.0
        );
    }
    made
}

/// [`resident`]'s calls by the place that made them: calls, microseconds,
/// the longest.
static RESIDENT_BY: Mutex<Vec<(&'static std::panic::Location<'static>, u64, u64, u64)>> = Mutex::new(Vec::new());

/// Times, microseconds and the longest of [`resident`].
static RESIDENT: [std::sync::atomic::AtomicU64; 3] =
    [const { std::sync::atomic::AtomicU64::new(0) }; 3];

/// Whether memory the card was given stays with it while there is room (on
/// by default; `VICTORY_KEEP_FREED=0`: it is given back as before). A shader
/// that reads past a view (a raw load through a typed, structured or
/// constant buffer view has no end on AMD: `indirect::tests::raw_loads_past_views`)
/// or through a slot that shows wrong data reads whatever lies there, and
/// nothing happens; where memory was given back it is a page fault, and the
/// device is lost. Both losses of 2026-11-25 were reads in memory given back
/// seconds before (a block of textures; a list's scratch and a window of
/// title memory). Kept are: empty blocks of textures ([`crate::pool`]) below
/// 85 % of the card's budget, windows of title memory and staging buffers
/// for five minutes with 12 GiB of the PC's memory free, and 1 GiB of
/// scratch chunks.
pub(crate) fn keep_freed() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_KEEP_FREED").is_none_or(|v| v != "0"))
}

/// Effective idle timeout (in milliseconds) for system-RAM caches (staging
/// buffers, loose shadows, and the mapped pipeline library), scaled down
/// when free physical RAM is low. Never returns less than 2,000 ms.
/// With plenty of it five minutes ([`keep_freed`]).
pub(crate) fn ram_idle_ms(avail_phys: Option<u64>) -> u64 {
    let effective = match (avail_phys, crate::residency::headroom()) {
        (Some(a), Some(b)) => Some(a.min(b)),
        (a, b) => a.or(b),
    };
    ram_idle_for(
        effective,
        keep_freed() && !crate::residency::limited_host_ram(),
    )
}

fn ram_idle_for(avail_phys: Option<u64>, keep: bool) -> u64 {
    const GIB: u64 = 1024 * 1024 * 1024;
    const KEPT_MS: u64 = 300_000;
    if keep && avail_phys.is_some_and(|avail| avail >= 12 * GIB) {
        return KEPT_MS;
    }
    const NORMAL_MS: u64 = 10_000;
    const MODERATE_MS: u64 = 5_000;
    const HIGH_MS: u64 = 2_000;
    let Some(avail) = avail_phys else {
        return NORMAL_MS;
    };
    if avail < 2 * GIB {
        HIGH_MS
    } else if avail < 4 * GIB {
        MODERATE_MS
    } else {
        NORMAL_MS
    }
}

/// How many references are held on a host object (its COM count): ours
/// all, since the host's views and commands hold none. A buffer or texture
/// with one is held by its owner alone: no descriptor slot keeps it
/// (`HostHeap::kept`) and no list (`HostList::keep`).
pub(crate) fn references(object: &impl Interface) -> u32 {
    type Method = unsafe extern "system" fn(*mut std::ffi::c_void) -> u32;
    let raw = object.as_raw();
    // SAFETY: a live COM object, whose first three methods are those of
    // `IUnknown` (query, add a reference, release one); the pair leaves the
    // count as it was, and the release returns it. The first is not called.
    unsafe {
        let methods = *raw.cast::<*const [Method; 3]>();
        ((*methods)[1])(raw);
        ((*methods)[2])(raw)
    }
}

/// Once a second, before a submission starts: lets go of what nothing
/// names any more (copies of windows of title memory, staging buffers,
/// host copies of textures the title fills).
/// `VICTORY_SWEEP=0` keeps everything, as before.
fn sweep() {
    // The in-place probe and census, if asked for (`VICTORY_INPLACE_PROBE`).
    crate::inplace::tick();
    // The tiled windows probe, once, if asked for (`VICTORY_TILED_PROBE`).
    crate::tilepool::probe_once();
    static ON: OnceLock<bool> = OnceLock::new();
    if !*ON.get_or_init(|| std::env::var_os("VICTORY_SWEEP").is_none_or(|v| v != "0")) {
        return;
    }
    let now = now_ms();
    static STAGGER: OnceLock<bool> = OnceLock::new();
    let phases = if *STAGGER.get_or_init(|| crate::switch::on("VICTORY_STAGE33_SWEEP_STAGGER")) {
        static SCHEDULE: Mutex<Option<[u64; 4]>> = Mutex::new(None);
        let mut schedule = SCHEDULE.lock().unwrap_or_else(|e| e.into_inner());
        let next = schedule.get_or_insert_with(|| [now, now.saturating_add(250), now.saturating_add(500), now.saturating_add(750)]);
        if !next.iter().any(|&at| now >= at) { return; }
        sweep_due(next, now, crate::residency::critical_commit())
    } else {
        static LAST: AtomicU64 = AtomicU64::new(0);
        let last = LAST.load(Ordering::Relaxed);
        if now < last + 1000
            || LAST.compare_exchange(last, now, Ordering::Relaxed, Ordering::Relaxed).is_err()
        { return; }
        [true; 4]
    };
    // The existing submission lock and quiescence requirement still cover
    // every phase. No maintenance runs concurrently with active submissions.
    if phases[0] {
        let mut phase = crate::timeline::span("sweep: refresh memory policy");
        #[cfg(feature = "diagnostics")]
        crate::book::check();
        crate::residency::refresh();
        phase.next("sweep: idle snapshots");
        crate::shadow::trim_idle_snapshots();
        phase.next("sweep: adaptive send cache");
        send::trim_adaptive();
        phase.next("sweep: upload heap blocks");
        upload_blocks::trim();
        phase.next("sweep: pooled heap cursors");
        crate::pooled::stage43_trim();
        phase.next("sweep: shared indirect arguments");
        stage45_trim_args();
        if crate::residency::pressured() {
            phase.next("sweep: spare scratch chunks");
            trim_spare_chunks(if crate::residency::critical_commit() { 0 } else { spare_warm() });
            phase.next("sweep: readback pool");
            crate::texback::trim_pool();
            phase.next("sweep: snapshot capacity");
            crate::shadow::trim_snapshot_pool();
            phase.next("sweep: native arenas");
            place::trim_native();
            if crate::residency::trim_speculative() {
                phase.next("sweep: speculative send cache");
                send::trim_spare();
                phase.next("sweep: idle card steps");
                card_steps::trim_idle();
                phase.next("sweep: list uploads");
                if place::ordered_on() { trim_list_uploads(); }
            }
        }
        phase.next("sweep: texture room and pipeline library");
        crate::pool::room(host().and_then(|h| h.video_memory()));
        crate::pipeline::trim_library();
    }
    if phases[1] {
        let _phase = crate::timeline::span("sweep: idle shadow scan");
        crate::shadow::let_go_idle();
    }
    if phases[2] {
        let _phase = crate::timeline::span("sweep: idle staging scan");
        crate::texture::let_go_idle();
    }
    if phases[3] {
        let _phase = crate::timeline::span("sweep: idle texture scan");
        crate::resource::let_go_idle();
    }
}

// Each phase is eligible once per second, initially offset to avoid
// coincident work. If critical commitment pressure exists, service all due
// work together at the next existing quiescent opportunity. No new settles.
fn sweep_due(next: &mut [u64; 4], now: u64, critical: bool) -> [bool; 4] {
    let mut due = (*next).map(|at| now >= at);
    if critical && due.iter().any(|v| *v) { due = [true; 4]; }
    for i in 0..4 {
        if due[i] {
            next[i] = now.saturating_add(1000 + if critical { 250 * i as u64 } else { 0 });
        }
    }
    due
}

#[cfg(test)]
#[test]
fn stage33_sweep_deadlines_and_pressure() {
    let mut next = [1000, 1250, 1500, 1750];
    assert_eq!(sweep_due(&mut next, 1000, false), [true, false, false, false]);
    assert_eq!(sweep_due(&mut next, 1250, false), [false, true, false, false]);
    assert_eq!(sweep_due(&mut next, 1500, true), [true; 4]);
    assert_eq!(sweep_due(&mut next, 1501, true), [false; 4]);
    assert_eq!(sweep_due(&mut next, 2500, true), [true; 4]);
}

/// The number of the newest submission begun, and of the newest of which all
/// before it have finished too.
pub(crate) fn submissions() -> (u64, u64) {
    (
        STARTED.load(Ordering::Acquire),
        FINISHED.load(Ordering::Acquire),
    )
}

/// Drops `object` once every submission running now has finished: at once
/// if none is.
pub(crate) fn retire<T: 'static>(object: T) {
    // (Those the title made and the host has not begun get the next numbers.)
    let queued = crate::queue::queued();
    let started = STARTED.load(Ordering::Acquire) + queued;
    if bury_lag() == 0 && started <= FINISHED.load(Ordering::Acquire) {
        RETIREMENTS[0].fetch_add(1, Ordering::Relaxed);
        drop(object);
        return;
    }
    RETIREMENTS[1].fetch_add(1, Ordering::Relaxed);
    RETIRED
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .push_back((started, Retired::Any(Box::new(object))));
}

/// [`retire`] for a resource.
pub(crate) fn retire_resource(object: ID3D12Resource) {
    let queued = crate::queue::queued();
    let started = STARTED.load(Ordering::Acquire) + queued;
    if bury_lag() == 0 && started <= FINISHED.load(Ordering::Acquire) {
        RETIREMENTS[0].fetch_add(1, Ordering::Relaxed);
        drop(object);
        return;
    }
    RETIREMENTS[1].fetch_add(1, Ordering::Relaxed);
    RETIRED
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .push_back((started, Retired::Resource(object)));
}

/// Batched [`retire_resource`]: acquires `RETIRED` once for the whole batch.
pub(crate) fn retire_resources(mut objects: Vec<ID3D12Resource>) {
    if objects.is_empty() {
        return;
    }
    let queued = crate::queue::queued();
    let started = STARTED.load(Ordering::Acquire) + queued;
    if bury_lag() == 0 && started <= FINISHED.load(Ordering::Acquire) {
        RETIREMENTS[0].fetch_add(objects.len() as u64, Ordering::Relaxed);
        drop(objects);
        return;
    }
    RETIREMENTS[1].fetch_add(objects.len() as u64, Ordering::Relaxed);
    let mut retired = RETIRED.lock().unwrap_or_else(|e| e.into_inner());
    if stage41_bulk_retire() && objects.len() > 1 {
        retired.push_back((started, Retired::Resources(objects)));
        return;
    }
    retired.reserve(objects.len());
    for object in objects.drain(..) {
        retired.push_back((started, Retired::Resource(object)));
    }
}

/// How many submissions later than it could (the last one that may use it
/// has finished) an object let go is dropped, and a host list that has run
/// is reset, about two frames: the device losses of the night of 2026-11-25
/// were page faults in memory nothing of ours named any more, at no command
/// in particular. Objects let go while nothing runs wait as well: lists
/// recorded and not yet sent may name them. `VICTORY_BURY_LAG=0`: not.
fn bury_lag() -> u64 {
    static LAG: OnceLock<u64> = OnceLock::new();
    *LAG.get_or_init(|| {
        let default = if crate::residency::limited_host_ram() {
            16
        } else {
            64
        };
        std::env::var("VICTORY_BURY_LAG")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(default)
    })
}

/// Drops what waited for submissions up to `finished` ([`bury_lag`]). The
/// numbers come in order, but for threads that overtake each other: one of
/// those is dropped a little later than it could be.
fn bury(finished: u64) {
    let finished = finished.saturating_sub(bury_lag());
    let done: Vec<(u64, Retired)> = {
        let mut retired = RETIRED.lock().unwrap_or_else(|e| e.into_inner());
        let n = retired.iter().take_while(|(at, _)| *at <= finished).count();
        if n == 0 {
            return;
        }
        retired.drain(..n).collect()
    };
    // Dropped by a thread of their own (`VICTORY_BURY_ASIDE=0`: here, as
    // before). The caller is the thread that lands flights and tells the
    // title the card is done: in one timeline its stage "read-backs,
    // telling the title" took 15 to 27 ms ten times in 2.4 s with nothing of
    // its own parts inside (some 20,000 slot references a frame released
    // here, and host copies whose release frees their memory), and the
    // title's blocking waits for the next landing stood behind it. Dropped
    // later is as safe as dropped now: nothing names these objects any more.
    //
    // But not much later: what waits to be dropped holds the card's memory.
    // In that timeline the thread was busy 1.75 s of 2.3 s at a scene's
    // start, and in the first play with it (2026-11-28, a long heavy scene) the
    // card stood at its budget with 12,000 textures waiting. So while more
    // than [`BURY_MOST`] objects wait for it the caller drops its own, as
    // before. (At the helpers' priority and with a bound of 40,000 the
    // caller's stalls were back, three or four of 17 to 25 ms in the same
    // 60 frames, and the frame's threads stood "woken, not running" longer:
    // runs opt5-tl, opt6-w8. The bound is far now, the priority normal.)
    static ASIDE: OnceLock<Option<Mutex<std::sync::mpsc::Sender<Vec<(u64, Retired)>>>>> =
        OnceLock::new();
    let aside = ASIDE.get_or_init(|| {
        if std::env::var_os("VICTORY_BURY_ASIDE").is_some_and(|v| v == "0") {
            return None;
        }
        let (sender, receiver) = std::sync::mpsc::channel::<Vec<(u64, Retired)>>();
        std::thread::Builder::new()
            .name("victory-bury".into())
            .spawn(move || {
                for gone in receiver {
                    let _dropping = crate::timeline::span("retired objects dropped");
                    let n = if stage41_bulk_retire() { gone.iter().map(|(_, object)| object.count()).sum::<u64>() } else { gone.len() as u64 };
                    #[cfg(feature = "diagnostics")]
                    bury_timed(gone);
                    #[cfg(not(feature = "diagnostics"))]
                    drop(gone);
                    BURY_WAITING.fetch_sub(n, Ordering::Relaxed);
                }
            })
            .ok()
            .map(|_| Mutex::new(sender))
    });
    static BOUNDED: OnceLock<bool> = OnceLock::new();
    let bounded = *BOUNDED.get_or_init(|| crate::switch::on("VICTORY_STAGE24B_BURY_BOUND"));
    let n = if stage41_bulk_retire() { done.iter().map(|(_, object)| object.count()).sum::<u64>() } else { done.len() as u64 };
    // A count bound is not a byte budget. Limit backlog more tightly only
    // when commit is low; never change the existing retirement fence.
    let cap = if bounded && crate::residency::commit_close() { 40_000 } else { BURY_MOST };
    let reserved = aside.is_some() && BURY_WAITING.fetch_update(Ordering::Relaxed, Ordering::Relaxed,
        |waiting| waiting.checked_add(n).filter(|&total| total <= cap)).is_ok();
    match aside {
        Some(sender) if reserved => {
            let waiting = BURY_WAITING.load(Ordering::Relaxed);
            BURY_SEEN[0].fetch_max(waiting, Ordering::Relaxed);
            // (The thread gone, which it never is: here.)
            if let Err(back) = sender.lock().unwrap_or_else(|e| e.into_inner()).send(done) {
                BURY_WAITING.fetch_sub(n, Ordering::Relaxed);
                drop(back.0);
            }
        }
        _ => {
            if aside.is_some() {
                let n = BURY_SEEN[1].fetch_add(1, Ordering::Relaxed) + 1;
                if n == 1 || n.is_multiple_of(1000) {
                    tracing::info!(
                        times = n,
                        waiting = BURY_WAITING.load(Ordering::Relaxed),
                        most_waiting = BURY_SEEN[0].load(Ordering::Relaxed),
                        "retired objects dropped by the caller: the thread that drops them is behind (VICTORY_BURY_ASIDE)"
                    );
                }
            }
            drop(done);
        }
    }
}

/// Retired objects handed to the thread that drops them and not dropped yet
/// ([`bury`]); the most there were, and how often the caller dropped its own
/// because more than [`BURY_MOST`] waited.
static BURY_WAITING: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static BURY_SEEN: [std::sync::atomic::AtomicU64; 2] =
    [const { std::sync::atomic::AtomicU64::new(0) }; 2];
/// Some fifty frames' worth of what a frame retires (some 20,000 slot
/// references).
const BURY_MOST: u64 = 1_000_000;

/// Diagnostics: drops `gone` one by one and counts them by what they are (a
/// slot's reference, anything else) and by how long each took (under 1 us,
/// 10 us, 100 us, 1 ms, more), with the time of each class; a line every
/// five seconds. The thread was busy 1.7 s of 2.4 s at a scene's start, and
/// nothing said whether that is 600,000 cheap releases a second or a few
/// thousand objects whose release frees their memory.
#[cfg(feature = "diagnostics")]
fn bury_timed(gone: Vec<(u64, Retired)>) {
    use std::sync::atomic::AtomicU64;
    // [kind][band]: count, nanoseconds.
    static SEEN: [[[AtomicU64; 2]; 5]; 2] =
        [const { [const { [const { AtomicU64::new(0) }; 2] }; 5] }; 2];
    static SINCE: Mutex<Option<std::time::Instant>> = Mutex::new(None);
    static BULK: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];
    for (_, object) in gone {
        if matches!(&object, Retired::Resources(_)) {
            let n = object.count();
            let began = std::time::Instant::now();
            drop(object);
            BULK[0].fetch_add(1, Ordering::Relaxed);
            BULK[1].fetch_add(n, Ordering::Relaxed);
            BULK[2].fetch_add(began.elapsed().as_nanos() as u64, Ordering::Relaxed);
            continue;
        }
        let kind = usize::from(matches!(object, Retired::Any(_)));
        let began = std::time::Instant::now();
        drop(object);
        let ns = began.elapsed().as_nanos() as u64;
        let band = match ns {
            0..1_000 => 0,
            1_000..10_000 => 1,
            10_000..100_000 => 2,
            100_000..1_000_000 => 3,
            _ => 4,
        };
        SEEN[kind][band][0].fetch_add(1, Ordering::Relaxed);
        SEEN[kind][band][1].fetch_add(ns, Ordering::Relaxed);
    }
    let mut since = SINCE.lock().unwrap_or_else(|e| e.into_inner());
    let began = *since.get_or_insert_with(std::time::Instant::now);
    if began.elapsed().as_secs() >= 5 {
        *since = Some(std::time::Instant::now());
        let line = |kind: usize| {
            (0..5)
                .map(|band| {
                    let [n, ns] = [0, 1].map(|i| SEEN[kind][band][i].swap(0, Ordering::Relaxed));
                    format!("{n} in {:.1} ms", ns as f64 / 1e6)
                })
                .collect::<Vec<_>>()
                .join(", ")
        };
        let [batches, references, ns] = BULK.each_ref().map(|v| v.swap(0, Ordering::Relaxed));
        if batches != 0 { tracing::info!(batches, references, drop_ms = ns as f64 / 1e6,
            "stage41 bulk retired references (last 5 s; not in individual histogram)"); }
        tracing::info!(
            "retired objects dropped in the last 5 s, by how long each took (under 1 us, 10 us, 100 us, 1 ms, more): slots' references {}; others {}; {} waiting now, {} at most",
            line(0),
            line(1),
            BURY_WAITING.load(Ordering::Relaxed),
            BURY_SEEN[0].load(Ordering::Relaxed)
        );
    }
}

/// Objects [`retire`] dropped at once (no submission was running) and
/// kept until a running submission finished, since the start.
static RETIREMENTS: [std::sync::atomic::AtomicU64; 2] =
    [const { std::sync::atomic::AtomicU64::new(0) }; 2];

/// What the layer did to the host's objects lately, newest last (sweeps
/// that let host copies go, pipeline library calls, saves and trims): said
/// once when the host device is removed ([`log_removal_context`]), with
/// what the submitting thread and the pipeline workers were doing at that
/// moment. A device the driver removes "internally" names no command, and
/// the pass that happens to notice first names only the view it was at:
/// the three such losses of runs 72, 73 and 82 each came within 5 ms of a
/// pipeline library call that no line of the log tied to them.
/// `VICTORY_TRAIL=0`: nothing is kept and nothing is said.
static TRAIL: Mutex<std::collections::VecDeque<(u64, u32, String)>> =
    Mutex::new(std::collections::VecDeque::new());
/// The entries kept.
const TRAIL_MOST: usize = 96;

fn trail_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_TRAIL").is_none_or(|v| v != "0"))
}

/// Microseconds since the first call.
pub(crate) fn now_us() -> u64 {
    static EPOCH: OnceLock<std::time::Instant> = OnceLock::new();
    EPOCH
        .get_or_init(std::time::Instant::now)
        .elapsed()
        .as_micros() as u64
}

/// The calling thread, as the log's other lines name threads.
pub(crate) fn thread_id() -> u32 {
    // SAFETY: a plain query.
    unsafe { windows::Win32::System::Threading::GetCurrentThreadId() }
}

/// Notes something done to the host's objects ([`TRAIL`]); `what` is only
/// run when the trail is kept.
pub(crate) fn trail(what: impl FnOnce() -> String) {
    if !trail_on() {
        return;
    }
    let entry = (now_us(), thread_id(), what());
    let mut trail = TRAIL.lock().unwrap_or_else(|e| e.into_inner());
    if trail.len() >= TRAIL_MOST {
        trail.pop_front();
    }
    trail.push_back(entry);
}

/// What the submitting thread is doing (0 nothing: between submissions,
/// 1 preparing one, 2 waiting for the card to run it, 3 copying back what
/// it wrote), the lists of that submission, and since when ([`now_us`]).
static SUBMITTING: [std::sync::atomic::AtomicU64; 3] =
    [const { std::sync::atomic::AtomicU64::new(0) }; 3];

fn submitting(phase: u64, lists: usize) {
    SUBMITTING[1].store(lists as u64, Ordering::Relaxed);
    SUBMITTING[2].store(now_us(), Ordering::Relaxed);
    SUBMITTING[0].store(phase, Ordering::Relaxed);
}

/// Since the last frame-rate line: lists of sends up to copies in the
/// card's memory recorded, the copies they served, the microseconds of all
/// of it (reset, recording, close, handing to the queue), and of those the
/// microseconds from the list's close on (log only).
static SEND_RECORDING: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

#[cfg(debug_assertions)]
thread_local! {
    /// Debug builds: whether this thread is in [`Host::submit`], from the
    /// moment it holds the submission lock.
    static IN_SUBMIT: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Debug builds: whether this thread is preparing a submission under the
/// submission lock (for `crate::tilepool::map_pending`).
#[cfg(debug_assertions)]
pub(crate) fn submitting_here() -> bool {
    IN_SUBMIT.with(std::cell::Cell::get)
}

/// Debug builds: [`IN_SUBMIT`] is set while this is held, and what it was
/// is put back when it is dropped.
#[cfg(debug_assertions)]
struct InSubmit(bool);

#[cfg(debug_assertions)]
impl Drop for InSubmit {
    fn drop(&mut self) {
        IN_SUBMIT.with(|c| c.set(self.0));
    }
}

/// What was going on when the host device went: whether a submission was
/// on the card, the pipeline library's state and the calls running in it,
/// and the trail.
pub(crate) fn removal_context() -> String {
    use std::fmt::Write;
    let now = now_us();
    let ms = |at: u64| now.saturating_sub(at) as f64 / 1000.0;
    let phase = match SUBMITTING[0].load(Ordering::Relaxed) {
        0 => "between submissions (nothing of ours was running on the card)",
        1 => "preparing a submission (nothing of ours was running on the card)",
        2 => "waiting for the card to run a submission",
        _ => "copying back what a submission wrote (nothing of ours was running on the card)",
    };
    let mut text = format!(
        "the submitting thread was {phase}, of {} lists, for {:.1} ms; {}; objects let go at once {} and after a running submission {}; submissions started {} finished {}",
        SUBMITTING[1].load(Ordering::Relaxed),
        ms(SUBMITTING[2].load(Ordering::Relaxed)),
        crate::pipeline::library_removal_note(),
        RETIREMENTS[0].load(Ordering::Relaxed),
        RETIREMENTS[1].load(Ordering::Relaxed),
        STARTED.load(Ordering::Relaxed),
        FINISHED.load(Ordering::Relaxed),
    );
    let trail = TRAIL.lock().unwrap_or_else(|e| e.into_inner());
    let _ = write!(text, "; the last {} things done, newest last:", trail.len());
    for (at, thread, what) in trail.iter() {
        let _ = write!(
            text,
            "\n  {:.1} ms before, thread {thread}: {what}",
            ms(*at)
        );
    }
    text
}

/// The card's memory at every look since the last [`video_memory_row`]: the
/// most of the card's own in use, the least its budget was, the most of the
/// PC's shared memory in use, and the looks. A look is every asking of
/// [`Host::video_memory`] and one of our own at most every tenth of a second
/// ([`Host::video_memory_look`]): the memory line is one look in five
/// seconds, and what the card held between two of them was not known when
/// a device went. After fxceless a59a95c57 (carried in mandy-port),
/// GPL-3.0.
static VIDEO_PEAK: [std::sync::atomic::AtomicU64; 4] = [
    std::sync::atomic::AtomicU64::new(0),
    std::sync::atomic::AtomicU64::new(u64::MAX),
    std::sync::atomic::AtomicU64::new(0),
    std::sync::atomic::AtomicU64::new(0),
];

/// The last [`MEMORY_ROWS`] rows of [`video_memory_row`], oldest first, said
/// at a removal: when (ms), the card's own in use at most, its budget at
/// least, the PC's shared in use at most (bytes), the PC's commit (bytes)
/// and the looks.
static MEMORY_HISTORY: Mutex<std::collections::VecDeque<[u64; 6]>> = Mutex::new(std::collections::VecDeque::new());
const MEMORY_ROWS: usize = 16;

/// Whether the card's memory is looked at between the memory lines and a
/// row kept each second for a removal (`VICTORY_VIDEO_LOOK=0`: not; `=2`:
/// each row also said as a line).
fn video_look() -> u8 {
    static ON: OnceLock<u8> = OnceLock::new();
    *ON.get_or_init(|| match std::env::var("VICTORY_VIDEO_LOOK").as_deref().map(str::trim) {
        Ok("0") => 0,
        Ok("2") => 2,
        _ => 1,
    })
}

/// The PC's committed bytes and their limit, the PC's free memory, and
/// this process's private bytes: two plain questions to the system.
fn commit_now() -> (u64, u64, u64, u64) {
    use windows_sys::Win32::System::ProcessStatus::{
        K32GetPerformanceInfo, K32GetProcessMemoryInfo, PERFORMANCE_INFORMATION, PROCESS_MEMORY_COUNTERS,
    };
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    // SAFETY: plain data the calls fill in, our own process.
    unsafe {
        let mut p: PERFORMANCE_INFORMATION = std::mem::zeroed();
        p.cb = size_of::<PERFORMANCE_INFORMATION>() as u32;
        K32GetPerformanceInfo(&mut p, p.cb);
        let mut c: PROCESS_MEMORY_COUNTERS = std::mem::zeroed();
        c.cb = size_of::<PROCESS_MEMORY_COUNTERS>() as u32;
        K32GetProcessMemoryInfo(GetCurrentProcess(), &mut c, c.cb);
        let page = p.PageSize as u64;
        (p.CommitTotal as u64 * page, p.CommitLimit as u64 * page, p.PhysicalAvailable as u64 * page, c.PagefileUsage as u64)
    }
}

/// With the frame-rate line, about once a second: a row of what the looks
/// at the card's memory saw since the last row ([`VIDEO_PEAK`], taken),
/// kept for a removal ([`MEMORY_HISTORY`]).
fn video_memory_row() {
    let on = video_look();
    if on == 0 {
        return;
    }
    let most = VIDEO_PEAK[0].swap(0, Ordering::Relaxed);
    let least = VIDEO_PEAK[1].swap(u64::MAX, Ordering::Relaxed);
    let shared = VIDEO_PEAK[2].swap(0, Ordering::Relaxed);
    let looks = VIDEO_PEAK[3].swap(0, Ordering::Relaxed);
    if looks == 0 {
        return;
    }
    let (commit, _, _, _) = commit_now();
    let row = [now_ms(), most, least, shared, commit, looks];
    {
        let mut history = MEMORY_HISTORY.lock().unwrap_or_else(|e| e.into_inner());
        if history.len() == MEMORY_ROWS {
            history.pop_front();
        }
        history.push_back(row);
    }
    if on == 2 {
        tracing::info!("video memory since the last row: {}", memory_row_text(&row));
    }
}

fn memory_row_text(row: &[u64; 6]) -> String {
    format!(
        "at {} ms: the card's own in use at most {} MB, its budget at least {} MB, the PC's shared in use at most {} MB, the PC's commit {} MB ({} looks)",
        row[0],
        row[1] >> 20,
        if row[2] == u64::MAX { 0 } else { row[2] >> 20 },
        row[3] >> 20,
        row[4] >> 20,
        row[5]
    )
}

/// The memory side of a removal: the process's and the PC's memory at
/// this moment, what the looks saw since the last row (not taken), and the
/// rows of the last seconds. Atomics, one short lock of its own, and plain
/// questions to the system.
fn removal_memory() -> Vec<String> {
    let (commit, limit, free, private) = commit_now();
    let peak = [0, 1, 2, 3].map(|i| VIDEO_PEAK[i].load(Ordering::Relaxed));
    let mut lines = vec![format!(
        "memory when the host device went: the process {} MB private; the PC {} MB free, {} MB committed of a limit of {} MB; since the last row: {}",
        private >> 20,
        free >> 20,
        commit >> 20,
        limit >> 20,
        memory_row_text(&[now_ms(), peak[0], peak[1], peak[2], commit, peak[3]])
    )];
    let history = MEMORY_HISTORY.lock().unwrap_or_else(|e| e.into_inner());
    lines.extend(history.iter().map(|row| format!("memory before the removal, {}", memory_row_text(row))));
    lines
}

/// Says [`removal_context`] in the log, once: called by whoever finds the
/// host device removed. The memory at that moment and in the seconds before
/// is said whatever else is on ([`removal_memory`]; `VICTORY_VIDEO_LOOK=0`:
/// not).
pub(crate) fn log_removal_context() {
    static MEMORY_SAID: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    if video_look() != 0 && !MEMORY_SAID.swap(true, Ordering::Relaxed) {
        for line in removal_memory() {
            tracing::error!("{line}");
        }
        if let Some(host) = host() {
            host.log_video_memory("where the removal was found");
        }
    }
    static SAID: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    if !(trail_on() || dred_any()) || SAID.swap(true, Ordering::Relaxed) {
        return;
    }
    tracing::error!("when the host device went: {}", removal_context());
    if dred_any() {
        let data = host().map(|h| h.removal_data(&[])).unwrap_or_default();
        tracing::error!(
            "device-removed data{}",
            if data.is_empty() { "; none" } else { &data }
        );
    }
}

/// Time spent in submissions since the last frame-rate line, in
/// microseconds: preparing them on the CPU (title memory copies, texture
/// detiling), then waiting for the GPU.
static SUBMISSION_US: [std::sync::atomic::AtomicU64; 2] = [
    std::sync::atomic::AtomicU64::new(0),
    std::sync::atomic::AtomicU64::new(0),
];

/// After submissions: shader-written ranges compared and copied back into
/// title memory (microseconds, bytes that differed), since the last
/// frame-rate line.
static COPY_BACK: [std::sync::atomic::AtomicU64; 2] = [
    std::sync::atomic::AtomicU64::new(0),
    std::sync::atomic::AtomicU64::new(0),
];

/// The card's clock, for the frame line of every run, in microseconds since
/// the last one: how long the card had nothing of ours queued; how much of
/// that while the thread that holds the submission lock was working (the
/// card idle behind us: preparing and copying back are done with the card
/// standing); and how long that thread stood waiting for the card.
///
/// Every send of lists to the queue is followed by a signal on a fence of
/// the clock's own ([`Host::card_sent`]). A thread of the clock waits for
/// the newest signal and notes the moment the card reached it with nothing
/// newer sent; the next send ends that idle stretch.
static CARD_CLOCK_US: [std::sync::atomic::AtomicU64; 3] =
    [const { std::sync::atomic::AtomicU64::new(0) }; 3];

/// Of the thread that holds the submission lock: the microseconds it has
/// worked so far (preparing, copying back; not its waits for the card), and
/// since when it works now ([`now_us`] plus one; 0: it does not).
static WORKING: [std::sync::atomic::AtomicU64; 2] =
    [const { std::sync::atomic::AtomicU64::new(0) }; 2];

/// The thread that holds the submission lock starts (`on`) or stops
/// working; whether it worked until now.
fn working(on: bool) -> bool {
    let now = now_us() + 1;
    let since = WORKING[1].swap(if on { now } else { 0 }, Ordering::Relaxed);
    if since != 0 {
        WORKING[0].fetch_add(now.saturating_sub(since), Ordering::Relaxed);
    }
    since != 0
}

/// [`WORKING`] as of now: microseconds worked so far.
fn worked() -> u64 {
    let since = WORKING[1].load(Ordering::Relaxed);
    let now = if since != 0 {
        (now_us() + 1).saturating_sub(since)
    } else {
        0
    };
    WORKING[0].load(Ordering::Relaxed) + now
}

/// The thread that holds the submission lock stood waiting for the card
/// from `since` until now ([`CARD_CLOCK_US`]).
fn stood(since: std::time::Instant) {
    CARD_CLOCK_US[2].fetch_add(since.elapsed().as_micros() as u64, Ordering::Relaxed);
}

/// What [`CARD_CLOCK_US`] is measured with.
struct CardClock {
    fence: ID3D12Fence,
    /// Signals sent so far; and, while the card has reached the last of
    /// them, since when and what [`worked`] said then.
    state: Mutex<(u64, Option<(std::time::Instant, u64)>)>,
    sent: std::sync::Condvar,
}

// SAFETY: a fence (free-threaded) behind a lock.
unsafe impl Send for CardClock {}
// SAFETY: as above.
unsafe impl Sync for CardClock {}

/// The clock's thread: waits for the newest signal sent and notes when the
/// card got there with nothing newer behind it.
fn card_clock_watch(clock: &'static CardClock) {
    // SAFETY: a plain event of our own.
    let Ok(event) = (unsafe { CreateEventW(None, false, false, None) }) else {
        return;
    };
    let mut seen = 0;
    loop {
        let target = {
            let mut state = clock.state.lock().unwrap_or_else(|e| e.into_inner());
            while state.0 == seen {
                state = clock.sent.wait(state).unwrap_or_else(|e| e.into_inner());
            }
            state.0
        };
        // SAFETY: the clock's fence and this thread's event.
        unsafe {
            if clock.fence.SetEventOnCompletion(target, event).is_ok() {
                WaitForSingleObject(event, INFINITE);
            }
        }
        seen = target;
        let mut state = clock.state.lock().unwrap_or_else(|e| e.into_inner());
        if state.0 == target && state.1.is_none() {
            state.1 = Some((std::time::Instant::now(), worked()));
        }
    }
}

/// For the frame-rate line: [`CARD_CLOCK_US`] per frame, `ms` being the
/// frame's time.
fn card_clock_line(frames: f64, ms: f64) {
    let [idle, behind, stood] =
        [0, 1, 2].map(|i| CARD_CLOCK_US[i].swap(0, Ordering::Relaxed) as f64 / 1000.0 / frames);
    tracing::info!(
        "the card's clock per frame: nothing of ours queued {idle:.1} ms (the card about {:.0}% busy by this count), \
         {behind:.1} ms of that while the submitting thread was working (the card idle behind us), the rest while the title \
         had not submitted; the submitting thread stood waiting for the card {stood:.1} ms",
        if ms > 0.0 {
            (100.0 * (1.0 - idle / ms)).clamp(0.0, 100.0)
        } else {
            0.0
        }
    );
}

/// Of the preparing: title memory copies (microseconds, bytes) and texture
/// refreshes (microseconds, bytes hashed), since the last frame-rate line.
pub(crate) static PREPARING: [std::sync::atomic::AtomicU64; 4] = [
    std::sync::atomic::AtomicU64::new(0),
    std::sync::atomic::AtomicU64::new(0),
    std::sync::atomic::AtomicU64::new(0),
    std::sync::atomic::AtomicU64::new(0),
];

/// Host buffers made since the start, as (count, bytes): in the upload heap
/// (staging, list scratch), shared with the processor (host copies of title
/// memory) and the graphics card's own (indirect arguments, twins' copies).
/// For the memory line: against what is alive, they show what was let go.
pub(crate) static MADE: [std::sync::atomic::AtomicU64; 6] =
    [const { std::sync::atomic::AtomicU64::new(0) }; 6];

/// What of that is alive now, for the memory line (`MADE` counts what was
/// ever made: 42,607 upload buffers, 77.9 GB, in five minutes of run 60,
/// and nothing said how many were alive): host lists; the lists' scratch
/// chunks and their bytes; of those, the chunks no list holds (kept for the
/// next list, [`Spare`]) and their bytes; chunks taken from those kept
/// instead of made, since the start; and the lists' other upload buffers
/// (texture data copied from buffers, scratch too big for a chunk) and
/// their bytes.
pub(crate) static ALIVE: [std::sync::atomic::AtomicU64; 8] =
    [const { std::sync::atomic::AtomicU64::new(0) }; 8];

/// About host lists, for the memory line: lists made by the host since the
/// start; preludes made (a list's second allocator and list, made when it
/// first needs one, [`lazy_prelude`]); and, in diagnostics builds, the
/// bytes the process's private memory grew by while lists were being made
/// (what a list costs: host objects with the driver's command memory; 631
/// lists were alive in run 65, each with a prelude it may never use).
/// Then the lists alive that were never reset since they were made: the
/// host sides of title lists the title made and has not used (a host list
/// cost 0.68 MB of private memory in run 69: 431 MB for the 632 the title
/// makes at its start).
pub(crate) static LISTS: [std::sync::atomic::AtomicU64; 4] =
    [const { std::sync::atomic::AtomicU64::new(0) }; 4];

/// The process's private bytes (diagnostics: around the making of lists).
#[cfg(feature = "diagnostics")]
fn private_bytes() -> u64 {
    use windows_sys::Win32::System::ProcessStatus::{
        K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS,
    };
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    let mut c = PROCESS_MEMORY_COUNTERS {
        cb: size_of::<PROCESS_MEMORY_COUNTERS>() as u32,
        ..Default::default()
    };
    // SAFETY: our own process and a sized structure.
    unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), &mut c, c.cb) };
    c.PagefileUsage as u64
}

/// What the runtime does when the host GPU fails for good: report it like a
/// crash and end the run. The console has no such state, and carrying on
/// draws nothing at seconds per frame.
static ON_FAILURE: OnceLock<fn(&str) -> !> = OnceLock::new();

/// Sets what a host GPU failure does (the runtime's crash report).
pub fn on_failure(report: fn(&str) -> !) {
    let _ = ON_FAILURE.set(report);
}

/// Ends the run on a host GPU failure: what failed, the removal reason and
/// the debug layer's first error, if any (`VICTORY_D3D12_DEBUG=1` in a
/// diagnostics build names the command).
pub(crate) fn fail(what: std::fmt::Arguments) -> ! {
    let mut text = what.to_string();
    if let Some(host) = host() {
        // SAFETY: a plain query.
        if let Err(e) = unsafe { host.device.GetDeviceRemovedReason() } {
            text.push_str(&format!("; device removed: {e}"));
            log_removal_context();
        }
        match host.log_messages() {
            Some(first) => text.push_str(&format!("; debug layer: {first}")),
            None if host.messages.is_none() => {
                text.push_str("; a diagnostics build with VICTORY_D3D12_DEBUG=1 names the command")
            }
            None => {}
        }
    }
    tracing::error!("{text}");
    // Tests have no log: the reason goes to their output.
    #[cfg(test)]
    eprintln!("host GPU failure: {text}");
    match ON_FAILURE.get() {
        Some(report) => report(&text),
        None => std::process::abort(),
    }
}

static HOST: OnceLock<Option<Host>> = OnceLock::new();

/// The host GPU if it is made already.
#[cfg(feature = "diagnostics")]
pub(crate) fn made_host() -> Option<&'static Host> {
    HOST.get()?.as_ref()
}

/// The host GPU, created on first use; `None` without one (a run then
/// behaves as before: nothing executes).
/// The most of the card's memory taken as this process's budget, in bytes, whatever the system
/// gives (`VICTORY_VRAM_BUDGET_MB=<n>`, 2048 at least; not given: the system's budget). The
/// texture queue's line, the card copies of title buffers and what is kept for render targets
/// are all sized from the budget, so a smaller one leaves the rest of the card to other
/// programs, and keeps a card with little memory from being filled to the point where the
/// system moves its memory into the PC's.
fn vram_budget_cap() -> Option<u64> {
    static CAP: OnceLock<Option<u64>> = OnceLock::new();
    *CAP.get_or_init(|| {
        let mb = std::env::var("VICTORY_VRAM_BUDGET_MB")
            .ok()?
            .trim()
            .parse::<u64>()
            .ok()?;
        let mb = mb.max(2048);
        tracing::info!(
            mb,
            "the card's memory: no more than this is taken as the budget (VICTORY_VRAM_BUDGET_MB)"
        );
        Some(mb << 20)
    })
}

/// What of a `budget` (bytes) of the card's memory is left free while frame generation runs and
/// no limit is given (`VICTORY_VRAM_BUDGET_MB`): a sixteenth, 256 MB at least and 512 MB at
/// most (`VICTORY_FRAMEGEN_RESERVE_MB=<n>` says another, 0: none). Frame generation makes its own
/// textures at its first present and the system lowers the budget then (15,209 MB to 13,691 MB
/// on a 16 GB card, foxhound#153's log); planned up to the whole budget, the card was full some
/// 20 to 30 minutes in, DLSS answered "out of VRAM" for every upscaling and no generated frame
/// was shown (foxhound#106, #169, #202).
///
/// Small on purpose: an eighth (1,403 MB of 11,229 MB on a 12 GB card) took the texture queue's
/// line from some 10,300 MB to 8,630 MB, and in a 95 s run 12 of 21 looks found no room and
/// 5,000 textures (827 MB) were made in the PC's memory. What a long session needs beyond
/// this comes off the budget when DLSS does run out ([`dlss_out_of_memory`]).
fn framegen_reserve(budget: u64) -> u64 {
    static ASKED: OnceLock<Option<u64>> = OnceLock::new();
    let asked = *ASKED.get_or_init(|| {
        let mb = std::env::var("VICTORY_FRAMEGEN_RESERVE_MB").ok()?.trim().parse::<u64>().ok()?;
        tracing::info!(mb, "the card's memory left free for frame generation (VICTORY_FRAMEGEN_RESERVE_MB)");
        Some(mb << 20)
    });
    if !crate::streamline::framegen_planned() {
        return 0;
    }
    let reserve = asked.unwrap_or_else(|| framegen_reserve_of(budget));
    static SAID: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    if reserve != 0 && !SAID.swap(true, Ordering::Relaxed) {
        tracing::info!(
            "frame generation is on: {} MB of the card's {} MB budget are left free for it (VICTORY_FRAMEGEN_RESERVE_MB=0: none; VICTORY_VRAM_BUDGET_MB sets the budget itself)",
            reserve >> 20,
            budget >> 20
        );
    }
    // (Never more than half: a small budget still plans with something.)
    reserve.min(budget / 2)
}

/// [`framegen_reserve`]'s own rule for a `budget` in bytes.
fn framegen_reserve_of(budget: u64) -> u64 {
    (budget / 16).clamp(256 << 20, 512 << 20)
}

/// Optional proactive headroom for an active upscaler; no change when disabled.
fn stage48_upscale_reserve(base: u64, upscaling: bool, mb: u64) -> u64 {
    if !upscaling { return 0; }
    mb.min(2048).saturating_mul(1 << 20).min(base / 8)
}

#[test]
fn stage48_upscale_reserve_bounds_and_preserves_shed() {
    let m = 1 << 20;
    assert_eq!(stage48_upscale_reserve(10_000*m,true,512),512*m);
    assert_eq!(stage48_upscale_reserve(4096*m,true,1024),512*m);
    assert_eq!(stage48_upscale_reserve(10_000*m,false,512),0);
    assert_eq!(stage48_upscale_reserve(10_000*m,true,u64::MAX),1250*m);
    assert_eq!(budget_after(8192*m,512*m,256*m),(7424*m,false));
    assert_eq!(budget_after(8192*m,512*m,2048*m),(6144*m,true));
}

/// The budget planned with, from the system's (or the limit's) `base`, less
/// upscaler and frame generation share `reserve` and what DLSS's failures took off it
/// (`shed`), the two together a quarter of `base` at most; and whether that
/// quarter held them. Each alone took up to 512 and 2,048 MB, so on an 8 GB
/// card (a budget of 7.2 GB) textures could keep under 4.7 GB of it.
fn budget_after(base: u64, reserve: u64, shed: u64) -> (u64, bool) {
    let off = reserve.saturating_add(shed);
    let most = base / 4;
    (base - off.min(most), off > most)
}

/// Bytes taken off the budget of the card's memory since DLSS ran out of it ([`dlss_out_of_memory`]).
static DLSS_SHED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// One step of [`DLSS_SHED`], and the most it comes to.
const DLSS_SHED_STEP: u64 = 512 << 20;
const DLSS_SHED_MOST: u64 = 2048 << 20;

/// DLSS answered "out of VRAM" for a run of upscalings (`crate::streamline` counts them): the
/// budget is taken a step lower from now on, to 2,048 MB lower at most, so the texture queue's
/// line comes down and textures leave the card until DLSS has its memory again
/// (`VICTORY_DLSS_SHED=0`: the failures are only logged, as before). Sessions on cards of 8 to
/// 16 GB ran into this some 20 to 30 minutes in and stayed in it, every upscaling failing
/// (foxhound#169, #202, #100).
pub(crate) fn dlss_out_of_memory() {
    static ON: OnceLock<bool> = OnceLock::new();
    if !*ON.get_or_init(|| std::env::var_os("VICTORY_DLSS_SHED").is_none_or(|v| v != "0")) {
        return;
    }
    DLSS_FINE.store(0, Ordering::Relaxed);
    let stepped = DLSS_SHED.fetch_update(Ordering::Relaxed, Ordering::Relaxed, dlss_shed_next);
    match stepped {
        Ok(was) => tracing::warn!(
            "DLSS is out of the card's memory: the budget is taken {} MB lower from now on (VICTORY_DLSS_SHED=0: not)",
            (was + DLSS_SHED_STEP) >> 20
        ),
        Err(_) => {
            static SAID: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
            if !SAID.swap(true, Ordering::Relaxed) {
                tracing::warn!(
                    "DLSS is still out of the card's memory with the budget {} MB lower: no further step; a lower VRAM limit, DLSS mode or resolution is needed",
                    DLSS_SHED_MOST >> 20
                );
            }
        }
    }
}

/// [`DLSS_SHED`] after one more step, `None` at the most.
fn dlss_shed_next(shed: u64) -> Option<u64> {
    (shed < DLSS_SHED_MOST).then_some(shed + DLSS_SHED_STEP)
}

/// Upscalings in a row that DLSS did without running out of memory, while
/// some of the budget is taken off ([`DLSS_SHED`]).
static DLSS_FINE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// So many upscalings in a row without "out of VRAM" (about a minute at 30
/// a second) give one step of [`DLSS_SHED`] back.
const DLSS_GIVE_BACK_AFTER: u64 = 1800;

/// DLSS did an upscaling: after [`DLSS_GIVE_BACK_AFTER`] of them in a row
/// with some of the budget taken off, a step of it is given back. Taken off
/// for good, four seconds of failures (a burst while a scene loads) left the
/// card 2,048 MB short for the rest of the session (review N4, 2026-12-01),
/// and textures with it. A step comes off again at the next run of failures.
pub(crate) fn dlss_memory_fine() {
    if DLSS_SHED.load(Ordering::Relaxed) == 0 {
        return;
    }
    if DLSS_FINE.fetch_add(1, Ordering::Relaxed) + 1 < DLSS_GIVE_BACK_AFTER {
        return;
    }
    DLSS_FINE.store(0, Ordering::Relaxed);
    if let Ok(was) = DLSS_SHED.fetch_update(Ordering::Relaxed, Ordering::Relaxed, |s| s.checked_sub(DLSS_SHED_STEP)) {
        tracing::info!(
            "DLSS has had its memory for {DLSS_GIVE_BACK_AFTER} upscalings: {} MB of the budget given back, {} MB still taken off",
            DLSS_SHED_STEP >> 20,
            (was - DLSS_SHED_STEP) >> 20
        );
    }
}

/// The host if it has been made (never makes it).
pub(crate) fn host_made() -> Option<&'static Host> {
    HOST.get().and_then(|h| h.as_ref())
}

pub(crate) fn host() -> Option<&'static Host> {
    HOST.get_or_init(|| match create() {
        Ok(host) => Some(host),
        Err(e) => {
            tracing::warn!(error = %e, "no host D3D12 device; command lists will not run");
            None
        }
    })
    .as_ref()
}

fn create() -> windows::core::Result<Host> {
    // SAFETY: plain D3D12 object creation with valid descriptions.
    unsafe {
        // The debug layer only in builds with diagnostics.
        let debug = cfg!(feature = "diagnostics") && crate::switch::on("VICTORY_D3D12_DEBUG");
        if debug {
            let mut layer: Option<ID3D12Debug> = None;
            match D3D12GetDebugInterface(&mut layer) {
                Ok(()) => layer.iter().for_each(|l| l.EnableDebugLayer()),
                Err(e) => tracing::warn!(error = %e, "no D3D12 debug layer"),
            }
            // GPU-based validation (`VICTORY_D3D12_GBV`): out-of-range
            // descriptor heap indices and the like become messages naming
            // the command instead of page faults. Without state tracking
            // (directly indexed textures are not transitioned).
            if crate::switch::on("VICTORY_D3D12_GBV")
                && let Some(l) = &layer
            {
                if let Ok(d1) = l.cast::<ID3D12Debug1>() {
                    d1.SetEnableGPUBasedValidation(true);
                }
                if let Ok(d2) = l.cast::<ID3D12Debug2>() {
                    d2.SetGPUBasedValidationFlags(
                        D3D12_GPU_BASED_VALIDATION_FLAGS_DISABLE_STATE_TRACKING,
                    );
                }
                tracing::info!("GPU-based validation on");
            }
        }
        // Diagnostics: device-removed data (the command that faulted, the
        // faulting address), read when the device is removed.
        if dred_any() {
            let mut dred: Option<ID3D12DeviceRemovedExtendedDataSettings> = None;
            if D3D12GetDebugInterface(&mut dred).is_ok()
                && let Some(dred) = dred
            {
                if dred_on() || dred_light() {
                    dred.SetAutoBreadcrumbsEnablement(D3D12_DRED_ENABLEMENT_FORCED_ON);
                }
                dred.SetPageFaultEnablement(D3D12_DRED_ENABLEMENT_FORCED_ON);
                tracing::info!(
                    breadcrumbs = dred_on() || dred_light(),
                    markers = dred_on(),
                    "crash tracing on (device-removed data)"
                );
            } else {
                tracing::warn!(
                    "crash tracing asked for and not there: no device-removed data settings"
                );
            }
        }
        let mut device: Option<ID3D12Device> = None;
        // The card's maker and memory of its own, for hardware ray tracing's budget (`crate::hwrt`).
        let mut card: Option<(u32, u64)> = None;
        // Whether the device is on a software adapter, which may advertise a
        // feature it does not enforce.
        let software;
        // Diagnostics: the software adapter, on which a shader's wild access
        // is an access violation in this process (a crash report with the
        // address and instruction) instead of a GPU fault and driver reset.
        if cfg!(feature = "diagnostics") && crate::switch::on("VICTORY_D3D12_WARP") {
            let adapter = warp_adapter()?;
            D3D12CreateDevice(&adapter, D3D_FEATURE_LEVEL_12_0, &mut device)?;
            software = true;
            tracing::info!("host device on the software adapter (WARP)");
        } else {
            // The card with the most memory of its own (or the one
            // VICTORY_ADAPTER names), not Windows' first adapter, which is
            // often an integrated GPU.
            let mut on_card = false;
            if let Some((adapter, name, own)) = victory_shader::emit::host::hardware_adapter()
                && D3D12CreateDevice(&adapter, D3D_FEATURE_LEVEL_12_0, &mut device).is_ok()
            {
                // A render driver can be enumerated without DXGI's software
                // flag (a virtual machine's, a remote session's): it is
                // Microsoft's, and it has no memory of its own.
                on_card = adapter.GetDesc1().is_ok_and(|desc| {
                    desc.Flags
                        & (DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32 | DXGI_ADAPTER_FLAG_REMOTE.0 as u32)
                        == 0
                        && desc.VendorId != 0x1414
                        && desc.DedicatedVideoMemory > 0
                });
                if on_card {
                    card = adapter.GetDesc1().ok().map(|desc| (desc.VendorId, own));
                    tracing::info!(adapter = %name, own_memory_mb = own >> 20, "host device on the card with the most memory of its own (VICTORY_ADAPTER names another)");
                }
            }
            if device.is_none() {
                D3D12CreateDevice(None, D3D_FEATURE_LEVEL_12_0, &mut device)?;
            }
            // No card took the device: what DXGI gave is software.
            software = !on_card;
            // Whether a GPU hang ends the run or freezes the PC (#1054).
            crate::tdr::log();
        }
        let device = device.ok_or_else(windows::core::Error::empty)?;
        require_direct_heaps(&device);
        // Hardware ray tracing, if asked for: whether this card can, and its structures' budget.
        if crate::hwrt::asked() {
            let mut options = D3D12_FEATURE_DATA_D3D12_OPTIONS5::default();
            // (Inside the unsafe block above: the feature query writes the structure of the given size.)
            let tier = device
                .CheckFeatureSupport(D3D12_FEATURE_D3D12_OPTIONS5, (&raw mut options).cast(), size_of_val(&options) as u32)
                .map_or(0, |()| options.RaytracingTier.0 as u32);
            // (Shader model 6.6 was required just above: 6.5 is there.)
            crate::hwrt::start(crate::hwrt::CardCaps { tier, shader_model: 0x66 }, card.filter(|_| !software));
            // Programs lift their ray queries to the card only where the route runs (the shader
            // cache keys on it).
            victory_shader::emit::set_host_hw_rt(crate::hwrt::enabled());
        }
        // Before anything is made with it (`VICTORY_RECORD`).
        #[cfg(feature = "diagnostics")]
        crate::replay::record::from_env(&device);
        // Before anything else has a static sampler (`pipeline::samplers`): the
        // first thing made with the device, in the run as in the tools. Made
        // after Streamline had the device (DLSS loaded, in the run only), the
        // run drew a white-painted material black with the pipelines `victory
        // warm` had compiled (launcher run rel4, 2026-11-27).
        crate::pipeline::samplers::prime(&device);
        // `VICTORY_D3D12_BACKGROUND=0`: the runtime's background work (the
        // driver compiling shaders again on the "D3D Background Thread"s,
        // for minutes after pipelines were made or loaded) is switched off.
        // An experiment: while those threads ran, the same shot took
        // 1,000-1,200 ms a frame, and 830-950 ms from the moment they
        // stopped (run 54, 08:32:01 to 08:32:06). Left as it is by default:
        // whether the card is slower with the shaders it then keeps is not
        // known.
        if std::env::var_os("VICTORY_D3D12_BACKGROUND").is_some_and(|v| v == "0")
            && let Ok(device6) = device.cast::<ID3D12Device6>()
        {
            let set = device6.SetBackgroundProcessingMode(
                D3D12_BACKGROUND_PROCESSING_MODE_DISABLE_BACKGROUND_WORK,
                D3D12_MEASUREMENTS_ACTION_KEEP_ALL,
                None,
                None,
            );
            tracing::info!(
                ok = set.is_ok(),
                "the host's background shader work is switched off (VICTORY_D3D12_BACKGROUND=0)"
            );
        }
        // the widest wave the GPU runs: 32 (NVIDIA) gets console wave64 compute programs whose
        // cross-lane code stays in 32-lane halves translated for waves of 32
        let mut o1 = D3D12_FEATURE_DATA_D3D12_OPTIONS1::default();
        if device
            .CheckFeatureSupport(
                D3D12_FEATURE_D3D12_OPTIONS1,
                (&raw mut o1).cast(),
                size_of_val(&o1) as u32,
            )
            .is_ok()
        {
            tracing::info!(
                min = o1.WaveLaneCountMin,
                max = o1.WaveLaneCountMax,
                "host wave lanes"
            );
            victory_shader::emit::set_host_max_wave(o1.WaveLaneCountMax);
            // (RDNA has waves of 32 and 64, the vendor's older cards of 64 alone.)
            let vendor = crate::indirect::vendor(&device);
            victory_shader::emit::set_host_rdna(
                vendor == Some(0x1002) && o1.WaveLaneCountMin == 32 && o1.WaveLaneCountMax == 64,
            );
            victory_shader::emit::set_host_nvidia(vendor == Some(0x10DE));
            // Which the vendor decides for every translation from here on (the shader cache
            // keys on it): NVIDIA's compiler refuses atomic subtractions on group memory.
            if victory_shader::emit::atomic_sub_loops() {
                tracing::info!("atomic subtractions on group memory are compare-exchange loops (VICTORY_ATOMIC_SUB_LOOP=0: not)");
            }
        }
        let messages = debug
            .then(|| device.cast::<ID3D12InfoQueue>().ok())
            .flatten();
        // Streamline is given the device (DLSS, `VICTORY_DLSS`); for frame
        // generation (`VICTORY_FRAMEGEN`) the direct queue is made through
        // its device proxy.
        let queue: ID3D12CommandQueue = match crate::streamline::device_made(&device) {
            Some(queue) => queue,
            None => device.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC {
                Type: D3D12_COMMAND_LIST_TYPE_DIRECT,
                ..Default::default()
            })?,
        };
        let fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE)?;
        let event = CreateEventW(None, false, false, None)?;
        let rtvs: ID3D12DescriptorHeap =
            device.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                Type: D3D12_DESCRIPTOR_HEAP_TYPE_RTV,
                NumDescriptors: RTV_RING,
                ..Default::default()
            })?;
        let rtv_size = device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_RTV);
        let dsvs: ID3D12DescriptorHeap =
            device.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                Type: D3D12_DESCRIPTOR_HEAP_TYPE_DSV,
                NumDescriptors: RTV_RING,
                ..Default::default()
            })?;
        let dsv_size = device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_DSV);
        let adapter = CreateDXGIFactory2::<IDXGIFactory4>(DXGI_CREATE_FACTORY_FLAGS(0))
            .and_then(|factory| factory.EnumAdapterByLuid::<IDXGIAdapter3>(device.GetAdapterLuid()))
            .ok();
        tracing::info!(software, "host D3D12 device ready");
        crate::upload::reserve_early();
        Ok(Host {
            device,
            queue,
            fence,
            submitted: Mutex::new(0),
            event,
            rtvs,
            rtv_size,
            dsvs,
            dsv_size,
            next_dsv: AtomicU32::new(0),
            messages,
            next_rtv: AtomicU32::new(0),
            presenter: Mutex::new(None),
            adapter,
            software,
            fallback_view: OnceLock::new(),
            fallback_sampler: OnceLock::new(),
            relay_copying: OnceLock::new(),
        })
    }
}

impl Host {
    /// The driver's version, as the system counts it (0: not known).
    pub(crate) fn driver(&self) -> i64 {
        let adapter = self.adapter.as_ref();
        // SAFETY: a plain query.
        adapter.map_or(0, |a| {
            unsafe { a.CheckInterfaceSupport(&IDXGIDevice::IID) }.unwrap_or(0)
        })
    }
}

/// DXGI may return hardware for `EnumWarpAdapter` (notably under Proton).
/// Reject it before creating a device in diagnostics' software-only mode.
pub(crate) fn warp_adapter() -> windows::core::Result<IDXGIAdapter> {
    // SAFETY: plain DXGI adapter queries.
    unsafe {
        let factory: IDXGIFactory4 = CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0))?;
        let adapter: IDXGIAdapter = factory.EnumWarpAdapter()?;
        let desc = adapter.cast::<IDXGIAdapter1>()?.GetDesc1()?;
        if desc.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32 == 0 {
            tracing::warn!(
                vendor = format_args!("{:#x}", desc.VendorId),
                flags = format_args!("{:#x}", desc.Flags),
                "DXGI did not identify the WARP adapter as software; refusing device"
            );
            return Err(windows::core::Error::from_hresult(
                windows::Win32::Foundation::E_FAIL,
            ));
        }
        Ok(adapter)
    }
}

#[cfg(test)]
mod tests;

/// Scratch buffers of batched clamps that lists which have run gave back
/// ([`HostList::reset`]), in the common state, for the next list to batch.
static BATCH_SPARES: Mutex<Vec<ID3D12Resource>> = Mutex::new(Vec::new());
/// How many of them are kept (64 KiB each; the system counts 256 KiB).
const BATCH_SPARES_KEPT: usize = 512;

// Stage 45: only a completed, reset recording returns its indirect scratch.
// The next recorder receives a whole COMMON-state resource, not an alias
// of its allocation. Keep a bounded shared warm stock instead of one
// high-watermark allocation per physical recorder.
static STAGE45_ARGS: Mutex<(Vec<(ID3D12Resource, u64)>, u64)> = Mutex::new((Vec::new(), 0));
// hits, misses, returns, refused, trim bytes
static STAGE45_ARGS_STATS: [AtomicU64; 5] = [const { AtomicU64::new(0) }; 5];
fn stage45_shared_args() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    #[cfg(feature = "diagnostics")]
    if crate::replay::record::on() { return false; }
    *ON.get_or_init(|| crate::switch::on("VICTORY_STAGE45_SHARED_ARGS"))
}
fn stage45_args_limit(pressure: bool, critical: bool, over: bool) -> u64 {
    if critical { 0 } else if pressure || over { 16 << 20 } else { 64 << 20 }
}
fn stage45_args_cap() -> u64 {
    stage45_args_limit(crate::residency::pressured(),
        crate::residency::critical_commit() || crate::residency::physical_critical(),
        crate::resource::over_budget())
}
// Best fit with a bounded excess; never pin an arbitrarily large buffer
// to a small recording merely because it happens to be in the stock.
fn stage45_args_pick(sizes: impl Iterator<Item = u64>, needed: u64) -> Option<usize> {
    sizes.enumerate().filter(|&(_, cap)| cap >= needed && cap <= needed.saturating_mul(2))
        .min_by_key(|&(_, cap)| cap).map(|(i, _)| i)
}
fn stage45_take_args(needed: u64) -> Option<(ID3D12Resource, u64)> {
    let mut stock = STAGE45_ARGS.lock().unwrap_or_else(|e| e.into_inner());
    let picked = stage45_args_pick(stock.0.iter().map(|(_, cap)| *cap), needed);
    if let Some(i) = picked {
        let found = stock.0.swap_remove(i);
        stock.1 -= found.1;
        STAGE45_ARGS_STATS[0].fetch_add(1, Ordering::Relaxed);
        Some(found)
    } else {
        STAGE45_ARGS_STATS[1].fetch_add(1, Ordering::Relaxed);
        None
    }
}
fn stage45_give_args(item: (ID3D12Resource, u64)) {
    let cap = stage45_args_cap();
    let mut stock = STAGE45_ARGS.lock().unwrap_or_else(|e| e.into_inner());
    if item.1 <= (4 << 20) && stock.1.saturating_add(item.1) <= cap && stock.0.len() < 256 {
        stock.1 += item.1;
        stock.0.push(item);
        STAGE45_ARGS_STATS[2].fetch_add(1, Ordering::Relaxed);
    } else {
        STAGE45_ARGS_STATS[3].fetch_add(1, Ordering::Relaxed);
        drop(stock);
        // Already completed and reset; do not keep another reference.
        drop(item);
    }
}
fn stage45_trim_args() {
    if !stage45_shared_args() { return; }
    let cap = stage45_args_cap();
    let mut gone = Vec::new();
    {
        let mut stock = STAGE45_ARGS.lock().unwrap_or_else(|e| e.into_inner());
        while stock.1 > cap {
            let Some(i) = stock.0.iter().enumerate().max_by_key(|(_, item)| item.1).map(|(i, _)| i) else { break; };
            let (buffer, bytes) = stock.0.swap_remove(i);
            stock.1 -= bytes;
            STAGE45_ARGS_STATS[4].fetch_add(bytes, Ordering::Relaxed);
            gone.push(buffer);
        }
    }
    retire_resources(gone);
}
#[cfg(test)]
pub(crate) fn stage45_args_stats() -> [u64; 5] {
    STAGE45_ARGS_STATS.each_ref().map(|n| n.load(Ordering::Relaxed))
}
fn stage45_args_log() {
    if !stage45_shared_args() { return; }
    let [hits, misses, returned, refused, trimmed_bytes] = STAGE45_ARGS_STATS.each_ref().map(|n| n.load(Ordering::Relaxed));
    let (idle, idle_bytes) = { let s = STAGE45_ARGS.lock().unwrap_or_else(|e| e.into_inner()); (s.0.len(), s.1) };
    tracing::info!(hits, misses, returned, refused, trimmed_bytes, idle, idle_bytes,
        "stage45 shared indirect argument scratch (cumulative)");
}

#[test]
fn stage45_args_best_fit_and_caps() {
    assert_eq!(stage45_args_pick([64, 128, 256, 128].into_iter(), 100), Some(1));
    assert_eq!(stage45_args_pick([64, 256].into_iter(), 100), None);
    assert_eq!(stage45_args_pick([64, 128].into_iter(), 64), Some(0));
    assert_eq!(stage45_args_limit(false, false, false), 64 << 20);
    assert_eq!(stage45_args_limit(true, false, false), 16 << 20);
    assert_eq!(stage45_args_limit(false, false, true), 16 << 20);
    assert_eq!(stage45_args_limit(false, true, false), 0);
}


/// The batches of clamped records in one scratch buffer
/// ([`HostList::batch_place`]).
const BATCHES: u32 = 8;

/// A host command list and its allocator, always used together.
pub(crate) struct HostList {
    /// The card's time by pass: this recording's timestamps ([`prof`],
    /// `VICTORY_PROFILE=1`).
    prof: Mutex<prof::ListStamps>,
    /// Its command allocator and when it was made ([`now_ms`]): with
    /// [`allocator_trim`] a reset now and then takes a new one, and the old
    /// one, which keeps the most memory its list ever recorded into it, goes.
    // The last observed title-call serial and maximum calls in a recording
    // are also kept here (a workload proxy, not measured driver bytes).
    allocator: Mutex<(ID3D12CommandAllocator, u64, u64, u64)>,
    pub(crate) list: ID3D12GraphicsCommandList,
    pub(crate) list6: Option<ID3D12GraphicsCommandList6>,
    /// Scratch of hardware ray tracing's builds recorded into this list (`crate::hwrt`), with its
    /// size: it moves with the list, is used again only when the list is recorded again (after
    /// its fence), and goes when the list goes.
    pub(crate) rt_scratch: Mutex<Option<(ID3D12Resource, u64)>>,
    /// Its occlusion queries while it is recorded (`VICTORY_QUERIES=1`, `crate::query::occlusion`).
    pub(crate) queries: Mutex<crate::query::occlusion::Recording>,
    /// Work for submission time, in recorded order.
    deferred: Mutex<Deferred>,
    descriptor_dirty_proof: std::sync::atomic::AtomicU8,
    pipeline_time: Mutex<Option<pipeline_times::Recorded>>,
    /// Upload memory for data the list's draws make (expanded vertices),
    /// reused after a reset.
    scratch: Mutex<Scratch>,
    /// Host texture states the list assumes, by host copy: at its start and
    /// at its end. Lists are recorded on many threads and run in submission
    /// order, so the transitions from a texture's real state are made at
    /// submission, in `prelude`. Holding the copies keeps every texture the
    /// list names alive until it is reset, even if the title releases the
    /// resource first.
    states: Mutex<States>,
    /// What the list does with depth textures that have a colour twin, by
    /// twin ([`TwinUse`]).
    twins: Mutex<
        std::collections::HashMap<usize, TwinUse, std::hash::BuildHasherDefault<AddressHash>>,
    >,
    /// Set once `deferred.prelude_uploads` is non-empty so `prelude_uploads`
    /// skips locking `deferred` on lists with none.
    has_prelude_uploads: std::sync::atomic::AtomicBool,
    /// The list that runs those transitions just before this one: taken
    /// from [`PRELUDES`] when a submission of the list first needs one, given
    /// back when the list is reset (every submission of it has run).
    prelude: Mutex<Option<Prelude>>,
    /// The pipelines the list binds, for reports of slow submissions.
    pipelines: std::sync::Arc<Mutex<std::collections::BTreeSet<String>>>,
    /// What its indirect executions ran, for the report of a removed device.
    #[cfg(feature = "diagnostics")]
    indirects: indirects::Shared,
    /// The work its indirect executions may still do (`indirect`): a
    /// shader-writable word, zeroed when the list is submitted, and after
    /// it what the clamp notes about mesh records. In memory the CPU maps.
    budget: OnceLock<Option<(ID3D12Resource, usize)>>,
    /// The same words in the card's own memory ([`card_budget`]), which the
    /// clamp uses instead when there is one: zeroed in the list before its
    /// first clamp, its notes copied to `budget` when the list closes.
    card_budget: OnceLock<Option<ID3D12Resource>>,
    /// Device-local scratch buffer for clamped indirect arguments (`indirect`),
    /// grown to the largest indirect execution recorded on the list.
    indirect_args: Mutex<Option<(ID3D12Resource, u64)>>,
    /// Scratch buffers of the batched clamps (`crate::indirect::batch`), and
    /// how many batches of this recording have a place in them.
    batch_args: Mutex<(Vec<ID3D12Resource>, u32)>,
    /// Refreshes of host copies that a thread of ours is still finding, and
    /// where among the list's steps they belong ([`aside`]).
    coming: Mutex<Option<(usize, std::sync::Arc<aside::Coming>)>>,
    /// Another number each time something changes that what a draw reads
    /// depends on ([`HostList::changed_something`]); no two lists have the
    /// same.
    epoch: std::sync::atomic::AtomicU64,
    /// The title calls that may record into the list ([`HostList::title_call`]).
    title_calls: std::sync::atomic::AtomicU64,
    /// The run of indirect executions the list's last one belongs to
    /// ([`crate::indirect::merge`]), and its execution if it is held back.
    indirect_run: Mutex<
        Option<(
            crate::indirect::merge::Run,
            Option<crate::indirect::merge::Held>,
        )>,
    >,
    /// Whether an execution is held back.
    holding: std::sync::atomic::AtomicBool,
    /// The upscaling (`crate::streamline`) recorded in the list, noted for
    /// the present after its submission; 0 for none.
    upscale: std::sync::atomic::AtomicU64,
    /// The copy of the colour without the interface (`crate::streamline`)
    /// recorded in the list, noted likewise; 0 for none.
    hudless: std::sync::atomic::AtomicU64,
    /// Left open and empty, as made or reset, for the title's next reset
    /// ([`HostList::leave_open`]): that reset finds nothing to undo. The
    /// list's title calls and epoch then, each plus one (0: not left open).
    left_open: [std::sync::atomic::AtomicU64; 2],
    /// Counts the list in [`ALIVE`] while it lives.
    _alive: Counted,
    /// The texts of the markers `note_op` set, in order (for device-removed
    /// data without marker texts), with the host GPU range a copy reads.
    #[cfg(feature = "diagnostics")]
    notes: std::sync::Arc<Mutex<Vec<Note>>>,
    /// With `VICTORY_GPU_TIMING`: a GPU timestamp before each noted command
    /// and at the end, and where they are read back.
    #[cfg(feature = "diagnostics")]
    stamps: OnceLock<Option<(ID3D12QueryHeap, ID3D12Resource)>>,
}

/// A list's prelude: an allocator and a closed list.
type Prelude = (ID3D12CommandAllocator, ID3D12GraphicsCommandList);

/// Preludes no list holds. Each host list kept its own from its first
/// submission that needed one until the list went: 1,140 alive in a
/// 25-minute run (leak3), beside 1,526 lists, each pair of an allocator and
/// a list costing the driver about 2.9 MB of the PC's memory at creation. A
/// prelude is used only while its list's submission runs, so a list takes
/// one then and gives it back at its reset; the lists in the air hold
/// theirs. `VICTORY_PRELUDE_POOL=0`: each list keeps its own, as before.
static PRELUDES: Mutex<Vec<Prelude>> = Mutex::new(Vec::new());

impl Drop for HostList {
    fn drop(&mut self) {
        pipeline_times::release(self);
        if self
            .prelude
            .get_mut()
            .unwrap_or_else(|e| e.into_inner())
            .is_some()
        {
            PRELUDES_ALIVE.fetch_sub(1, Ordering::Relaxed);
        }
    }
}

/// The most preludes [`PRELUDES`] keeps.
const PRELUDES_KEPT: usize = 256;

// Allocator trim: after VIctory-NVIDIA 64d4931b3 (trustno1-coder), itself from skornuta's memory
// stack (skornuta/victory-memory-stack 57fb136, patches 13 and 17), GPL-3.0. Host lists only here.

/// Whether host lists' command allocators are taken anew now and then
/// (`VICTORY_ALLOCATOR_TRIM=1`; off by default), and after how many
/// seconds. A D3D12 command allocator never gives back the memory of the
/// most its list ever recorded into it: a list that once took a loading
/// frame's commands keeps that for the run, and upstream 1,600 allocators
/// (host lists and their preludes) held about 2.3 GB of the PC's memory.
/// With the switch a host list's reset (the moment its allocator holds
/// nothing that runs) takes a new allocator when the one it has is
/// `VICTORY_ALLOCATOR_TRIM_S` seconds old (30; 5 to 3600), and the old one
/// goes behind the submissions still running ([`retire`]).
pub(crate) fn allocator_trim() -> Option<u64> {
    static S: OnceLock<Option<u64>> = OnceLock::new();
    *S.get_or_init(|| {
        std::env::var_os("VICTORY_ALLOCATOR_TRIM").is_some_and(|v| v == "1").then(|| {
            std::env::var("VICTORY_ALLOCATOR_TRIM_S")
                .ok()
                .and_then(|v| v.trim().parse().ok())
                .unwrap_or(30u64)
                .clamp(5, 3600)
        })
    })
}

/// Since the start: host list allocators taken anew ([`allocator_trim`]);
/// the second for preludes, not trimmed yet.
pub(crate) static ALLOCATOR_TRIMS: [std::sync::atomic::AtomicU64; 2] = [const { std::sync::atomic::AtomicU64::new(0) }; 2];

/// With [`allocator_trim`]: `allocator`, made at `made`, is replaced by a
/// new one if it is old enough, and the old one is retired. Whether it was
/// (the new one needs no reset). To be called only where the allocator's
/// last commands have run. Without the switch: nothing, false.
fn allocator_refresh(allocator: &mut ID3D12CommandAllocator, made: &mut u64, count: &std::sync::atomic::AtomicU64, high_calls: u64) -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    let renew = *ON.get_or_init(|| crate::switch::on("VICTORY_STAGE24B_ALLOCATOR_RENEW"));
    let trim = allocator_trim();
    if !renew && trim.is_none() { return false; }
    let now = now_ms();
    let age = now.saturating_sub(*made);
    let periodic = trim.is_some_and(|secs| age >= secs * 1000);
    // Do not destroy a hot command-list object just to release its allocator.
    // Renew only old allocators that recorded a heavy list, with room to
    // create the replacement before releasing the old one, and globally
    // stagger attempts (including failed attempts).
    static LAST: AtomicU64 = AtomicU64::new(0);
    let pressure = renew
        && age >= 30_000 && high_calls >= 2048
        && ((512u64 << 20)..=(1536u64 << 20)).contains(&crate::residency::commit_headroom())
        && LAST.fetch_update(Ordering::Relaxed, Ordering::Relaxed, |last|
            (now.saturating_sub(last) >= 250).then_some(now)).is_ok();
    if !periodic && !pressure { return false; }
    let Some(host) = host() else {
        return false;
    };
    // SAFETY: plain object creation.
    let fresh: windows::core::Result<ID3D12CommandAllocator> =
        unsafe { host.device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT) };
    match fresh {
        Ok(fresh) => {
            retire(std::mem::replace(allocator, fresh));
            *made = now;
            count.fetch_add(1, Ordering::Relaxed);
            true
        }
        Err(_) => {
            // No new one now: the old one serves on, and is asked again later.
            *made = now;
            false
        }
    }
}

/// A list's prelude as decided at submission ([`HostList::prelude_work`]), to be recorded.
struct PreludeWork {
    allocator: ID3D12CommandAllocator,
    list: ID3D12GraphicsCommandList,
    aliasing: Vec<D3D12_RESOURCE_BARRIER>,
    to_copy: Vec<D3D12_RESOURCE_BARRIER>,
    syncs: Vec<(std::sync::Arc<crate::resource::HostTexture>, std::sync::Arc<crate::resource::Twin>, bool)>,
    uploads: Vec<(crate::texture::PreludeUpload, bool)>,
    barriers: Vec<D3D12_RESOURCE_BARRIER>,
    /// The textures `barriers` names (they borrow), alive until it is recorded.
    _keep: Vec<std::sync::Arc<crate::resource::HostTexture>>,
}

// SAFETY: D3D12 objects are free-threaded; the barriers borrow resources that `syncs`, `uploads`
// and `_keep` hold, and the work is recorded by one thread.
unsafe impl Send for PreludeWork {}

impl PreludeWork {
    /// Records the prelude into its list.
    fn record(&self) -> windows::core::Result<()> {
        let (allocator, list) = (&self.allocator, &self.list);
        // SAFETY: the prelude is not executing (every submission is waited
        // for); the textures are live (held by `self`).
        unsafe {
            allocator.Reset()?;
            list.Reset(allocator, None)?;
            if !self.aliasing.is_empty() {
                list.ResourceBarrier(&self.aliasing);
            }
            if !self.to_copy.is_empty() {
                list.ResourceBarrier(&self.to_copy);
            }
            for (depth, twin, colour) in &self.syncs {
                record_twin_copy(list, &depth.texture, twin, *colour);
            }
            for (upload, _) in &self.uploads {
                upload.record(list);
            }
            if !self.barriers.is_empty() {
                list.ResourceBarrier(&self.barriers);
            }
            list.Close()
        }
    }

    /// Records it on this thread: the list to execute.
    fn record_here(self) -> ID3D12CommandList {
        if let Err(e) = self.record() {
            fail(format_args!("a host state prelude did not record ({e})"));
        }
        self.list.cast().unwrap_or_else(|e| fail(format_args!("a host state prelude is no command list ({e})")))
    }
}

/// Whether a submission's preludes are recorded on a thread of their own while the submitting
/// thread goes on (`VICTORY_PRELUDE_AWAY=1`, on by default; `0`: recorded where they are decided,
/// as before; `ab`: on and off by turns every 20 seconds, said in the log, for a comparison inside
/// one run). The textures' states still move at submission, in order; only the driver's work moves.
///
/// Why: each of the title's lists that changes a texture's state gets a prelude list, some 226 a
/// frame in the world, and recording one (allocator and list reset, barriers, close) is ~16 us of
/// the driver: 8 % of the submitting thread (3.6 ms a frame; RTX 4070, Ryzen 5 5600X, Series S,
/// 2026-11-30). The lists wait for their preludes only when they are sent.
fn prelude_away() -> bool {
    static MODE: OnceLock<u8> = OnceLock::new();
    // 0 off, 1 on, 2 by turns.
    let mode = *MODE.get_or_init(|| match std::env::var("VICTORY_PRELUDE_AWAY").ok().as_deref().map(str::trim) {
        Some("0") => 0,
        Some("ab") => {
            tracing::info!("preludes recorded on a thread of their own by turns, 20 seconds each (VICTORY_PRELUDE_AWAY=ab)");
            2
        }
        _ => 1,
    });
    if mode != 2 {
        return mode == 1;
    }
    static STATE: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(2);
    let unix_ms = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64);
    let on = (unix_ms / 20_000).is_multiple_of(2);
    if STATE.swap(u8::from(on), Ordering::Relaxed) != u8::from(on) {
        tracing::info!("prelude-away switch {unix_ms} {}", if on { "on" } else { "off" });
    }
    on
}

/// A prelude's recording ([`record_away`]): not begun yet, being recorded on the thread kept for
/// it, or recorded.
enum Rec {
    Queued(PreludeWork),
    Running,
    Done(Result<ID3D12CommandList, String>),
}

/// A prelude being recorded on the thread kept for it ([`record_away`]).
struct Recording(std::sync::Arc<(Mutex<Rec>, std::sync::Condvar)>);

// SAFETY: D3D12 objects are free-threaded.
unsafe impl Send for Recording {}

/// Since the start: preludes the submitting thread recorded itself when it needed them, as the
/// kept thread had not begun them yet.
static PRELUDES_TAKEN_BACK: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

impl Recording {
    /// The recorded list, once it is. One the kept thread has not begun is recorded here: the
    /// submitting thread waits only for those being recorded, not behind the kept thread's queue
    /// (one thread records every prelude of a submission, some 226 a frame in the world).
    fn wait(self) -> ID3D12CommandList {
        let (state, moved) = &*self.0;
        let mut s = state.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            match std::mem::replace(&mut *s, Rec::Running) {
                Rec::Queued(work) => {
                    drop(s);
                    let n = PRELUDES_TAKEN_BACK.fetch_add(1, Ordering::Relaxed) + 1;
                    if n.is_power_of_two() && n >= 64 {
                        tracing::info!(n, "preludes recorded by the submitting thread, the kept thread not having begun them");
                    }
                    return work.record_here();
                }
                Rec::Done(Ok(list)) => return list,
                Rec::Done(Err(e)) => fail(format_args!("a host state prelude did not record ({e})")),
                Rec::Running => s = moved.wait(s).unwrap_or_else(|e| e.into_inner()),
            }
        }
    }
}

/// Puts the recorded preludes in their places among `lists`.
fn place_preludes(lists: &mut [Option<ID3D12CommandList>], preludes: Vec<(usize, Recording)>) {
    for (at, recording) in preludes {
        lists[at] = Some(recording.wait());
    }
}

/// Records `work` on the thread kept for preludes ([`prelude_away`]); where it is waited for, if
/// that thread has not begun it by then or there is no such thread.
fn record_away(work: PreludeWork) -> Recording {
    static THREAD: OnceLock<Option<Mutex<std::sync::mpsc::Sender<Recording>>>> = OnceLock::new();
    let recording = Recording(std::sync::Arc::new((Mutex::new(Rec::Queued(work)), std::sync::Condvar::new())));
    let told = Recording(recording.0.clone());
    let thread = THREAD.get_or_init(|| {
        let (send, jobs) = std::sync::mpsc::channel::<Recording>();
        std::thread::Builder::new()
            .name("victory-prelude".into())
            .spawn(move || {
                crate::cores::keep_helper_on_fast_cores("victory-prelude");
                for told in jobs {
                    let (state, moved) = &*told.0;
                    let work = {
                        let mut s = state.lock().unwrap_or_else(|e| e.into_inner());
                        match std::mem::replace(&mut *s, Rec::Running) {
                            Rec::Queued(work) => work,
                            // Taken back by the submitting thread.
                            other => {
                                *s = other;
                                continue;
                            }
                        }
                    };
                    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        work.record().map_err(|e| e.to_string()).and_then(|()| work.list.cast::<ID3D12CommandList>().map_err(|e| e.to_string()))
                    }))
                    .unwrap_or_else(|_| Err("recording it panicked".into()));
                    *state.lock().unwrap_or_else(|e| e.into_inner()) = Rec::Done(result);
                    moved.notify_all();
                }
            })
            .ok()
            .map(|_| Mutex::new(send))
    });
    // Not sent (no thread, or it is gone): it stays queued, and is recorded where it is waited for.
    if let Some(send) = thread {
        let _ = send.lock().unwrap_or_else(|e| e.into_inner()).send(told);
    }
    recording
}

fn prelude_pool() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_PRELUDE_POOL").is_none_or(|v| v != "0"))
}

/// Preludes alive (held by a list or kept), for the memory line.
pub(crate) static PRELUDES_ALIVE: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(0);

/// Whether the new host list each of the title's lists gets when it is
/// submitted is left open for the title's next reset ([`HostList::leave_open`];
/// `VICTORY_FRESH_OPEN=0`: closed at once and reset again, as before). What
/// runs on the card is the same: those lists are empty either way.
fn fresh_open() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_FRESH_OPEN").is_none_or(|v| v != "0"))
}

fn stage25_fresh_reset() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("VICTORY_STAGE25_FRESH_RESET"))
}
static STAGE25_FRESH_RESET: AtomicU64 = AtomicU64::new(0);
fn pristine_marker(mark_calls: u64, mark_epoch: u64, calls: u64, epoch: u64, holding: bool) -> bool {
    mark_calls != 0 && mark_calls == calls.wrapping_add(1)
        && mark_epoch == epoch.wrapping_add(1) && !holding
}
#[cfg(test)]
#[test]
fn stage25_pristine_marker_requires_unchanged_recording() {
    assert!(pristine_marker(5, 10, 4, 9, false));
    assert!(!pristine_marker(0, 10, 4, 9, false));
    assert!(!pristine_marker(5, 10, 5, 9, false));
    assert!(!pristine_marker(5, 10, 4, 10, false));
    assert!(!pristine_marker(5, 10, 4, 9, true));
}

/// Since the last frame line: left open, kept open on reset, and closed after all.
static FRESH_OPEN: [std::sync::atomic::AtomicU64; 3] =
    [const { std::sync::atomic::AtomicU64::new(0) }; 3];

/// [`FRESH_OPEN`], for the frame-rate line.
fn fresh_open_line(frames: f64) {
    if stage25_fresh_reset() {
        let skipped = STAGE25_FRESH_RESET.swap(0, Ordering::Relaxed);
        tracing::info!(skipped, per_frame = skipped as f64 / frames.max(1.0), "stage25 pristine title resets");
    }
    let [open, kept, closed] =
        [0, 1, 2].map(|i| FRESH_OPEN[i].swap(0, Ordering::Relaxed) as f64 / frames);
    if open + kept + closed > 0.0 {
        tracing::info!(
            "new host lists for the title's lists left open per frame (VICTORY_FRESH_OPEN=0: closed at once): {open:.1}, \
             {kept:.1} resets of the title found them so and had nothing to undo, {closed:.2} closed after all"
        );
    }
}

/// Whether a host list's prelude is made when the list first needs one. A
/// prelude runs the texture transitions and twin copies a list needs before
/// it; lists that name no texture never have one, and every host list was
/// made with one all the same: twice the host objects per list, for the
/// title's 630 lists and for every list made anew.
/// `VICTORY_LAZY_PRELUDE=0`: made with the list, as before.
fn lazy_prelude() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_LAZY_PRELUDE").is_none_or(|v| v != "0"))
}

/// Timestamps per list (diagnostics); commands past them are not timed.
#[cfg(feature = "diagnostics")]
const STAMPS: u32 = 4096;

/// A marker's text and the host range its command reads (diagnostics).
#[cfg(feature = "diagnostics")]
type Note = (String, Option<(u64, u64)>);

type States = std::collections::HashMap<
    usize,
    (u32, u32, std::sync::Arc<crate::resource::HostTexture>),
    std::hash::BuildHasherDefault<AddressHash>,
>;

/// What a list does with a depth texture that has a colour twin
/// ([`crate::resource::Twin`]). Lists are recorded on many threads and run
/// in submission order, so a list cannot know which side an earlier list
/// leaves behind: it notes which sides it uses as it finds them, and its
/// prelude copies one side into the other at submission if that side is
/// behind then. From its first use of a side on, the list knows.
struct TwinUse {
    /// The depth texture (the title resource's host copy) and its twin.
    depth: std::sync::Arc<crate::resource::HostTexture>,
    twin: std::sync::Arc<crate::resource::Twin>,
    /// The sides (depth texture, twin) the list uses as it finds them.
    needs: [bool; 2],
    /// Whether each side lacks what the other was written last, where the
    /// list is now; `None`: as the list found it.
    behind: [Option<bool>; 2],
    /// The draw or dispatch being prepared writes the twin.
    writing: bool,
    /// The depth plane's twin holds what the plane lacks although the list
    /// copied the twins since: the plane's pass waits for the list's close.
    late: bool,
}

/// The pass that draws the twin of a depth plane into the plane: one
/// triangle over each mip of each slice, its pixel shader writing the
/// twin's texel as the depth, with the depth test "always" and no stencil
/// (the stencil plane is copied through a buffer and not touched here).
///
/// A 16-bit twin holds whole steps of 1/65535, and the depth written is
/// the step times the float nearest 1/65535 (0x37800080), the constant a
/// program that draws with the depth test "equal" against such a plane may
/// multiply a class number by, so the pass and the draw give the host the
/// same float, and the host turns the same float into the same 24 bits. The step divided
/// by 65535 is another float for 512 of the 65,536 steps (none under 257),
/// and lands in another 24-bit step for 127 of them (none under 385).
const PLANE_CORNERS: &str = crate::shader_sources::PLANE_CORNERS;
const PLANE_STEPS: &str = crate::shader_sources::PLANE_STEPS;
const PLANE_FLOATS: &str = crate::shader_sources::PLANE_FLOATS;

/// Views of twins the pass reads, in a heap of ours used as a ring.
/// shortcut: a view must last until its list has run; with one or two
/// passes a frame the ring is far from coming round.
const PLANE_VIEWS: u32 = 256;

/// What the pass draws with: the heap of its views of twins, and per kind
/// of twin (16-bit steps or floats) and depth format the root signature
/// and pipeline, made when first needed (`None`: the host refused).
struct PlanePass {
    views: ID3D12DescriptorHeap,
    cpu: usize,
    gpu: u64,
    step: u32,
    next: AtomicU32,
    made: Mutex<Vec<(bool, i32, Option<PlanePipeline>)>>,
}

/// The pass's root signature and pipeline for one kind of twin and one
/// depth format.
type PlanePipeline = (ID3D12RootSignature, ID3D12PipelineState);

// SAFETY: D3D12 objects are free-threaded.
unsafe impl Send for PlanePass {}
// SAFETY: as above.
unsafe impl Sync for PlanePass {}

fn plane_pass() -> Option<&'static PlanePass> {
    static PASS: OnceLock<Option<PlanePass>> = OnceLock::new();
    PASS.get_or_init(|| {
        let host = host()?;
        let kind = D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV;
        // SAFETY: plain heap creation and queries.
        unsafe {
            let views: ID3D12DescriptorHeap = host
                .device
                .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                    Type: kind,
                    NumDescriptors: PLANE_VIEWS,
                    Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                    NodeMask: 0,
                })
                .ok()?;
            Some(PlanePass {
                cpu: views.GetCPUDescriptorHandleForHeapStart().ptr,
                gpu: views.GetGPUDescriptorHandleForHeapStart().ptr,
                step: host.device.GetDescriptorHandleIncrementSize(kind),
                views,
                next: AtomicU32::new(0),
                made: Mutex::default(),
            })
        }
    })
    .as_ref()
}

/// Compiles function `entry` of `source` for `target` with the system's
/// compiler, as the indirect-argument clamp is (`crate::indirect`).
/// The composer for two planes in `format`, made on a thread of ours so that
/// the present thread never waits in the driver for it ([`composer_aside_on`]):
/// `None` while it is being made (the first plane is shown alone meanwhile),
/// then what was made, once. Port of VIctory-NVIDIA 5dde8828 (author 101Leafy).
fn composer_aside(format: DXGI_FORMAT) -> Option<Result<crate::compose::Composer, String>> {
    type Slot = Option<(i32, Option<Result<crate::compose::Composer, String>>)>;
    static SLOT: Mutex<Slot> = Mutex::new(None);
    let made_now = move || {
        host()
            .ok_or_else(|| "no host".to_string())
            .and_then(|host| crate::compose::Composer::new(host, format).map_err(|e| e.to_string()))
    };
    let make = move || {
        let made = made_now();
        let mut slot = SLOT.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((f, kept)) = slot.as_mut()
            && *f == format.0
            && kept.is_none()
        {
            *kept = Some(made);
        }
    };
    let mut slot = SLOT.lock().unwrap_or_else(|e| e.into_inner());
    match slot.as_mut() {
        Some((f, kept)) if *f == format.0 => {
            let made = kept.take();
            if made.is_some() {
                *slot = None;
            }
            made
        }
        _ => {
            *slot = Some((format.0, None));
            drop(slot);
            match std::thread::Builder::new().name("victory-composer".into()).spawn(make) {
                Ok(_) => None,
                // No thread for it: made here (else the slot waited for a thread that never
                // came, and every present after was left out).
                Err(e) => {
                    tracing::warn!(error = %e, "the display composer's thread did not start: it is made on the presenting thread");
                    *SLOT.lock().unwrap_or_else(|e| e.into_inner()) = None;
                    Some(made_now())
                }
            }
        }
    }
}

/// Whether the two-plane composer is made aside ([`composer_aside`]):
/// `VICTORY_COMPOSER_ASIDE=1` yes, `=0` no; unset: with frame generation
/// (`VICTORY_FRAMEGEN=1`), whose present a pipeline made on its thread put at
/// 14 fps for the rest of the run in VIctory-NVIDIA's measures (and ours: the
/// launcher logs of 2026-11-29, the present call ~67 ms a frame).
fn composer_aside_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        match std::env::var("VICTORY_COMPOSER_ASIDE")
            .ok()
            .as_deref()
            .map(str::trim)
        {
            Some("1") => true,
            Some("0") => false,
            _ => std::env::var("VICTORY_FRAMEGEN").is_ok_and(|v| v.trim() == "1"),
        }
    })
}

/// The two-plane composer for `format`: made aside ([`composer_aside_on`],
/// `None` while it is being made) or here. With `wait` (black bars: a present
/// without the composer shows nothing) this thread waits up to half a second
/// for the one being made aside: the pipeline is still made on its own thread,
/// which is what keeps the present from slowing, and the presents of the first
/// frames are not left out (they were, with frame generation, for as long as
/// it took). The presents left out while it is made are counted in one line.
fn composer_for(host: &Host, format: DXGI_FORMAT, wait: bool) -> Option<Result<crate::compose::Composer, String>> {
    if !composer_aside_on() {
        return Some(crate::compose::Composer::new(host, format).map_err(|e| e.to_string()));
    }
    let until = std::time::Instant::now() + std::time::Duration::from_millis(if wait { 500 } else { 0 });
    loop {
        if let Some(made) = composer_aside(format) {
            let skipped = COMPOSER_SKIPPED.swap(0, Ordering::Relaxed);
            if skipped > 0 {
                tracing::info!(skipped, "the display composer is made: presents left out while it was being made");
            }
            return Some(made);
        }
        if std::time::Instant::now() >= until {
            if wait {
                COMPOSER_SKIPPED.fetch_add(1, Ordering::Relaxed);
            }
            return None;
        }
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
}

/// Presents with black bars left out while the composer was being made aside.
static COMPOSER_SKIPPED: AtomicU64 = AtomicU64::new(0);

/// One of our HLSL programs: the bytes compiled when the crate was built ([`crate::shaders`]),
/// or, for a form not among them, compiled now (said once per entry).
pub(crate) fn compile(
    source: &str,
    entry: windows::core::PCSTR,
    target: windows::core::PCSTR,
) -> windows::core::Result<Vec<u8>> {
    // SAFETY: both are NUL-terminated strings of ours.
    let (entry_s, target_s) = unsafe { (entry.to_string().unwrap_or_default(), target.to_string().unwrap_or_default()) };
    if let Some(bytes) = crate::shaders::find(source, &entry_s, &target_s) {
        return Ok(bytes.to_vec());
    }
    // Every form the crate compiles is in `shader_sources::forms()`: a test that reaches a compile
    // site with one missing fails here rather than only logging it.
    debug_assert!(
        std::env::var_os("VICTORY_SHADERS_AT_RUNTIME").is_some_and(|v| v == "1"),
        "a shader of ours not among those built with the program: {entry_s} ({target_s})"
    );
    static SAID: Mutex<Vec<String>> = Mutex::new(Vec::new());
    {
        let mut said = SAID.lock().unwrap_or_else(|e| e.into_inner());
        if !said.contains(&entry_s) {
            said.push(entry_s.clone());
            tracing::info!(entry = %entry_s, target = %target_s, "a shader of ours compiled at run time (not among those built with the program)");
        }
    }
    compile_now(source, entry, target)
}

/// [`compile`] with the system's compiler, now.
pub(crate) fn compile_now(
    source: &str,
    entry: windows::core::PCSTR,
    target: windows::core::PCSTR,
) -> windows::core::Result<Vec<u8>> {
    use windows::Win32::Graphics::Direct3D::Fxc::D3DCompile;
    use windows::Win32::Graphics::Direct3D::ID3DBlob;
    let mut code: Option<ID3DBlob> = None;
    let mut errors: Option<ID3DBlob> = None;
    // SAFETY: the source and names live through the call; out pointers ours.
    let compiled = unsafe {
        D3DCompile(
            source.as_ptr().cast(),
            source.len(),
            windows::core::s!("victory"),
            None,
            None,
            entry,
            target,
            0,
            0,
            &mut code,
            Some(&mut errors),
        )
    };
    if let Err(e) = compiled {
        if let Some(errors) = errors {
            // SAFETY: the blob's own bytes.
            let text = unsafe {
                std::slice::from_raw_parts(
                    errors.GetBufferPointer().cast::<u8>(),
                    errors.GetBufferSize(),
                )
            };
            tracing::warn!("a shader of ours: {}", String::from_utf8_lossy(text));
        }
        return Err(e);
    }
    let code = code.ok_or_else(windows::core::Error::empty)?;
    // SAFETY: the blob's own bytes.
    let bytes = unsafe {
        std::slice::from_raw_parts(code.GetBufferPointer().cast::<u8>(), code.GetBufferSize())
    };
    Ok(bytes.to_vec())
}

impl PlanePass {
    /// The root signature and pipeline for a twin of 16-bit steps (`steps`)
    /// or of floats and the depth format `format`.
    fn pipeline(&self, steps: bool, format: DXGI_FORMAT) -> Option<PlanePipeline> {
        let mut made = self.made.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((_, _, pipeline)) = made.iter().find(|m| (m.0, m.1) == (steps, format.0)) {
            return pipeline.clone();
        }
        let pipeline = match Self::make(steps, format) {
            Ok(pipeline) => Some(pipeline),
            Err(e) => {
                tracing::warn!(
                    error = %e,
                    steps,
                    format = format.0,
                    "no pipeline to draw a depth plane from its twin: such planes stay as they are"
                );
                None
            }
        };
        made.push((steps, format.0, pipeline.clone()));
        pipeline
    }

    fn make(steps: bool, format: DXGI_FORMAT) -> windows::core::Result<PlanePipeline> {
        use windows::core::s;
        let device = &host().ok_or_else(windows::core::Error::empty)?.device;
        let vs = compile(PLANE_CORNERS, s!("corner"), s!("vs_5_1"))?;
        let source = if steps { PLANE_STEPS } else { PLANE_FLOATS };
        let ps = compile(source, s!("plane"), s!("ps_5_1"))?;
        let code = |bytes: &[u8]| D3D12_SHADER_BYTECODE {
            pShaderBytecode: bytes.as_ptr().cast(),
            BytecodeLength: bytes.len(),
        };
        // SAFETY: the root signature is inside the pixel shader; the
        // description points at live data and never releases its pointer.
        unsafe {
            let root: ID3D12RootSignature = device.CreateRootSignature(0, &ps[..])?;
            let desc = D3D12_GRAPHICS_PIPELINE_STATE_DESC {
                pRootSignature: std::mem::transmute_copy(&root),
                VS: code(&vs[..]),
                PS: code(&ps[..]),
                SampleMask: u32::MAX,
                RasterizerState: D3D12_RASTERIZER_DESC {
                    FillMode: D3D12_FILL_MODE_SOLID,
                    CullMode: D3D12_CULL_MODE_NONE,
                    DepthClipEnable: true.into(),
                    ..Default::default()
                },
                // Every texel is written; stencil stays off.
                DepthStencilState: D3D12_DEPTH_STENCIL_DESC {
                    DepthEnable: true.into(),
                    DepthWriteMask: D3D12_DEPTH_WRITE_MASK_ALL,
                    DepthFunc: D3D12_COMPARISON_FUNC_ALWAYS,
                    ..Default::default()
                },
                PrimitiveTopologyType: D3D12_PRIMITIVE_TOPOLOGY_TYPE_TRIANGLE,
                DSVFormat: format,
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                ..Default::default()
            };
            let pipeline: ID3D12PipelineState = device.CreateGraphicsPipelineState(&desc)?;
            Ok((root, pipeline))
        }
    }
}

/// Records into `list` the pass that draws `plane`, the twin of the depth
/// plane of `depth`, into that plane: `depth` in the depth-write state,
/// `plane` readable by pixel shaders. The pass sets the list's descriptor
/// heap, graphics root signature, pipeline, depth target, viewport,
/// scissor and topology and puts none of them back: it is for a list that
/// records nothing of the title's after it.
fn record_plane_pass(
    list: &ID3D12GraphicsCommandList,
    depth: &ID3D12Resource,
    plane: &ID3D12Resource,
) {
    let (Some(host), Some(pass)) = (host(), plane_pass()) else {
        return;
    };
    // SAFETY: live resources.
    let (of, twin) = unsafe { (depth.GetDesc(), plane.GetDesc()) };
    // An R16 typeless twin (53) holds steps, read as R16_UINT (57); an R32
    // typeless one floats, read as R32_FLOAT (41). The depth view names
    // the depth-stencil format of the texture's family (44: 45, 19: 20).
    let steps = twin.Format.0 == 53;
    let format = DXGI_FORMAT(match of.Format.0 {
        44 => 45,
        19 => 20,
        typed => typed,
    });
    let Some((root, pipeline)) = pass.pipeline(steps, format) else {
        return;
    };
    for slice in 0..u32::from(of.DepthOrArraySize) {
        for mip in 0..u32::from(of.MipLevels) {
            let slot = pass.next.fetch_add(1, Ordering::Relaxed) % PLANE_VIEWS;
            let view = D3D12_SHADER_RESOURCE_VIEW_DESC {
                Format: DXGI_FORMAT(if steps { 57 } else { 41 }),
                ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2DARRAY,
                Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
                Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                    Texture2DArray: D3D12_TEX2D_ARRAY_SRV {
                        MostDetailedMip: mip,
                        MipLevels: 1,
                        FirstArraySlice: slice,
                        ArraySize: 1,
                        ..Default::default()
                    },
                },
            };
            let target = D3D12_DEPTH_STENCIL_VIEW_DESC {
                Format: format,
                ViewDimension: D3D12_DSV_DIMENSION_TEXTURE2DARRAY,
                Anonymous: D3D12_DEPTH_STENCIL_VIEW_DESC_0 {
                    Texture2DArray: D3D12_TEX2D_ARRAY_DSV {
                        MipSlice: mip,
                        FirstArraySlice: slice,
                        ArraySize: 1,
                    },
                },
                ..Default::default()
            };
            let target = host.dsv(depth, Some(&target));
            let (width, height) = ((of.Width >> mip).max(1) as u32, (of.Height >> mip).max(1));
            let cpu = D3D12_CPU_DESCRIPTOR_HANDLE {
                ptr: pass.cpu + (slot * pass.step) as usize,
            };
            let gpu = D3D12_GPU_DESCRIPTOR_HANDLE {
                ptr: pass.gpu + u64::from(slot * pass.step),
            };
            // SAFETY: an open list; a slot of our heap; live resources and
            // objects (the pass's own live as long as the process).
            unsafe {
                host.device
                    .CreateShaderResourceView(plane, Some(&view), cpu);
                list.SetDescriptorHeaps(&[Some(pass.views.clone())]);
                list.SetGraphicsRootSignature(&root);
                list.SetPipelineState(&pipeline);
                list.SetGraphicsRootDescriptorTable(0, gpu);
                list.OMSetRenderTargets(0, None, false, Some(&target));
                list.RSSetViewports(&[D3D12_VIEWPORT {
                    TopLeftX: 0.0,
                    TopLeftY: 0.0,
                    Width: width as f32,
                    Height: height as f32,
                    MinDepth: 0.0,
                    MaxDepth: 1.0,
                }]);
                list.RSSetScissorRects(&[RECT {
                    left: 0,
                    top: 0,
                    right: width as i32,
                    bottom: height as i32,
                }]);
                list.IASetPrimitiveTopology(
                    windows::Win32::Graphics::Direct3D::D3D_PRIMITIVE_TOPOLOGY(4),
                );
                list.DrawInstanced(3, 1, 0, 0);
            }
            crate::resource::PLANES[0].fetch_add(1, Ordering::Relaxed);
        }
    }
}

/// Records into `list` the copy of a depth texture into its colour twin
/// (`colour`) or of the twin into the depth texture, both already in their
/// copy states: whole textures of one size in one format family, which the
/// host copies as they are; or, for the twin of a stencil plane, that plane
/// alone, through the twin's buffer.
fn record_twin_copy(
    list: &ID3D12GraphicsCommandList,
    depth: &ID3D12Resource,
    twin: &crate::resource::Twin,
    colour: bool,
) {
    let (from, to) = if colour {
        (depth, &twin.colour.texture)
    } else {
        (&twin.colour.texture, depth)
    };
    crate::resource::TWINS[2 + usize::from(colour)].fetch_add(1, Ordering::Relaxed);
    // shortcut: the depth plane's twin is not given the plane (that is a
    // pass the other way: the plane read by a shader, the twin as its
    // target). The twin then lacks what draws and clears wrote to the
    // plane since shaders last wrote the twin. In the title
    // nothing writes that plane but the twin's pass (its 192 draws against
    // it only test, run 29), so the twin lacks nothing. Counted.
    if colour && twin.plane.is_some() {
        crate::resource::PLANES[1].fetch_add(1, Ordering::Relaxed);
    }
    let Some(through) = &twin.through else {
        // SAFETY: an open list and two live textures.
        unsafe { list.CopyResource(to, from) };
        return;
    };
    // A stencil plane and its twin: each mip and slice of the plane goes
    // into the buffer, laid out as the host lays the plane out for copies,
    // and from the buffer into the other texture, whole subresources both
    // times. In the depth texture the stencil plane's subresources follow
    // the depth plane's; the twin has the one plane.
    let Some(host) = host() else { return };
    // SAFETY: a live texture.
    let of = unsafe { depth.GetDesc() };
    let planes = u32::from(of.MipLevels) * u32::from(of.DepthOrArraySize);
    let mut rows = vec![D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default(); planes as usize];
    // SAFETY: a plain query writing `planes` footprints.
    unsafe {
        host.device.GetCopyableFootprints(
            &of,
            planes,
            planes,
            0,
            Some(rows.as_mut_ptr()),
            None,
            None,
            None,
        );
    }
    let (first_from, first_to) = if colour { (planes, 0) } else { (0, planes) };
    let subresource = |texture: &ID3D12Resource, index: u32| D3D12_TEXTURE_COPY_LOCATION {
        // SAFETY: a borrowed pointer the location never releases.
        pResource: unsafe { std::mem::transmute_copy(texture) },
        Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
        Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
            SubresourceIndex: index,
        },
    };
    let placed = |row: &D3D12_PLACED_SUBRESOURCE_FOOTPRINT| D3D12_TEXTURE_COPY_LOCATION {
        // SAFETY: as above.
        pResource: unsafe { std::mem::transmute_copy(through) },
        Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
        Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
            PlacedFootprint: *row,
        },
    };
    let (common, source, dest) = (
        D3D12_RESOURCE_STATE_COMMON,
        D3D12_RESOURCE_STATE_COPY_SOURCE,
        D3D12_RESOURCE_STATE_COPY_DEST,
    );
    // SAFETY: an open list and live resources; the buffer was made as big
    // as these footprints, and rests in the common state between copies.
    unsafe {
        list.ResourceBarrier(&[transition(through, common, dest)]);
        for (i, row) in rows.iter().enumerate() {
            let index = first_from + i as u32;
            list.CopyTextureRegion(&placed(row), 0, 0, 0, &subresource(from, index), None);
        }
        list.ResourceBarrier(&[transition(through, dest, source)]);
        for (i, row) in rows.iter().enumerate() {
            let index = first_to + i as u32;
            list.CopyTextureRegion(&subresource(to, index), 0, 0, 0, &placed(row), None);
        }
        list.ResourceBarrier(&[transition(through, source, common)]);
    }
}

/// Whether device-removed data is on (`VICTORY_D3D12_DRED`, diagnostics
/// builds).
pub(crate) fn dred_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        cfg!(feature = "diagnostics")
            && crate::switch::on("VICTORY_D3D12_DRED")
            && !dred_faults()
            && !dred_light()
    })
}

/// Breadcrumbs and the faulting address, but no markers and no texts
/// (`VICTORY_D3D12_DRED=light`, in every build): which list a removed device stopped in, at
/// which of its commands, and the pipelines the list binds; formatting a text
/// for every command is what makes the whole of it slow.
pub(crate) fn dred_light() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_D3D12_DRED").is_some_and(|v| v == "light"))
}

/// Any of the three.
pub(crate) fn dred_any() -> bool {
    dred_on() || dred_light() || dred_faults()
}

/// Whether only the faulting address of a removed device is kept
/// (`VICTORY_D3D12_DRED=faults`): no breadcrumbs, no markers and no texts, so
/// it costs next to nothing and can stay on while the title is played. On by default in every
/// build (`VICTORY_D3D12_DRED=0`: off): 0.8.3 compiled every level out of release builds, so a
/// removed device's report could not tell a bad address from a hang. In a release build `1` asks
/// for this level too (the whole of it is the diagnostics build's).
pub(crate) fn dred_faults() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| match std::env::var("VICTORY_D3D12_DRED") {
        Err(_) => true,
        Ok(v) => v.trim() == "faults" || (v.trim() == "1" && !cfg!(feature = "diagnostics")),
    })
}

/// Whether a level of device-removed data was asked for by `VICTORY_D3D12_DRED` (not only the
/// default): our objects are named, and diagnostics builds keep their memory book, only then. The
/// default `faults` level names nothing (a name for every texture made costs at each creation);
/// the faulting address is still placed among our memory by `shadow::near` and `near_heaps`.
pub(crate) fn dred_asked() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| dred_any() && std::env::var_os("VICTORY_D3D12_DRED").is_some())
}

/// The lists alive while device-removed data is on, by the number their name
/// ends in, with their marker texts and the pipelines they bind: a report made
/// on another thread than the one that submits has no lists of its own.
#[cfg(feature = "diagnostics")]
#[allow(clippy::type_complexity)]
static LIST_NOTES: Mutex<
    std::collections::BTreeMap<
        u32,
        (
            std::sync::Weak<Mutex<Vec<Note>>>,
            std::sync::Weak<Mutex<std::collections::BTreeSet<String>>>,
            std::sync::Weak<Mutex<indirects::Indirects>>,
        ),
    >,
> = Mutex::new(std::collections::BTreeMap::new());

/// The number in the name of a list of ours ("victory host list 7", which the
/// debug layer ends with a note of its own in brackets).
#[cfg(feature = "diagnostics")]
fn list_number(name: &str) -> Option<u32> {
    let rest = name.strip_prefix("victory host list ")?;
    let digits = rest.split(' ').next()?;
    (rest.len() == digits.len() || rest[digits.len()..].starts_with(" ("))
        .then(|| digits.parse().ok())
        .flatten()
}

/// Mesh records that held a Y or Z of 0 and ran as (X, 1, 1) since the last frame line
/// (`VICTORY_MESH_ONE_DIM`; from the lists' budget buffers, a run late).
static MESH_ONE_DIM_RESCUED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Indirect mesh dispatches since the last frame line: the largest group
/// count a record asked for, and the groups asked in all (from the lists'
/// budget buffers, a run late).
static MESH_GROUPS: [std::sync::atomic::AtomicU64; 2] =
    [const { std::sync::atomic::AtomicU64::new(0) }; 2];

/// Indirect records that ran empty for want of their list's budget, and the
/// largest cost of one (told from 2^22 on), likewise.
static BUDGET_NOTES: [std::sync::atomic::AtomicU64; 2] =
    [const { std::sync::atomic::AtomicU64::new(0) }; 2];

/// Whether a list's indirect-work budget lives in the card's own memory
/// (`VICTORY_INDIRECT_CARD_BUDGET=0` keeps it in memory the CPU maps, as
/// before). The clamp charges it with atomics, at least two in a row for
/// every clamp; in mapped memory on a card of its own each of them
/// crosses the bus.
fn card_budget() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_INDIRECT_CARD_BUDGET").is_none_or(|v| v != "0"))
}

/// Whether each list of a submission runs and is timed on its own, slow
/// ones logged with their commands (`VICTORY_GPU_TIMING`, diagnostics
/// builds; the commands are noted with `VICTORY_D3D12_DRED` on).
#[cfg(feature = "diagnostics")]
fn timing() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = crate::switch::on("VICTORY_GPU_TIMING");
        if on && std::env::var_os("VICTORY_TIMELINE").is_some_and(|v| !v.is_empty()) {
            tracing::warn!("legacy per-list GPU timing disabled during timeline capture to preserve asynchronous submission");
            false
        } else { on }
    })
}

/// `VICTORY_SPLIT_SUBMIT=N` (off by default): a submission goes to the
/// queue as one ExecuteCommandLists per N of its runs (each run with its
/// prelude) instead of one call for all, still followed by one signal (and,
/// in order, one wait). Sent ahead (late wait), the cuts add to those of
/// `VICTORY_JOIN_PARTS`. On a 12 GB RDNA2 card near its memory budget the
/// timing run (`VICTORY_GPU_TIMING`), which sends each list on its own,
/// took 209 ms of card time a frame against 800-1250 ms for the same frames
/// in one call: every call's memory has to be resident together, and a call
/// that names more than fits is paged.
fn split_submit() -> usize {
    static N: OnceLock<usize> = OnceLock::new();
    *N.get_or_init(|| {
        let n = std::env::var("VICTORY_SPLIT_SUBMIT")
            .ok()
            .and_then(|v| v.trim().parse().ok())
            .unwrap_or(0);
        if n > 0 {
            tracing::info!(
                runs_per_call = n,
                "submissions split into one ExecuteCommandLists per {n} runs (VICTORY_SPLIT_SUBMIT)"
            );
        }
        n
    })
}

/// Names a host object for the device-removed report, which names the
/// allocations a page fault hit (only with device-removed data on), or for
/// the frame recorder (`VICTORY_RECORD`).
pub(crate) fn name(object: &impl Interface, text: impl FnOnce() -> String) {
    #[cfg(feature = "diagnostics")]
    if crate::book::on()
        && let Ok(resource) = object.cast::<ID3D12Resource>()
    {
        let text = text();
        crate::book::made(&resource, || text.clone());
        return name_it(object, || text);
    }
    name_it(object, text);
}

fn name_it(object: &impl Interface, text: impl FnOnce() -> String) {
    #[cfg(feature = "diagnostics")]
    if crate::replay::record::on() {
        let text = text();
        crate::replay::record::name(object, &text);
        if dred_asked()
            && let Ok(object) = object.cast::<ID3D12Object>()
        {
            // SAFETY: a plain call on a live object.
            let _ = unsafe { object.SetName(&windows::core::HSTRING::from(text)) };
        }
        return;
    }
    if dred_asked()
        && let Ok(object) = object.cast::<ID3D12Object>()
    {
        // SAFETY: a plain call on a live object.
        let _ = unsafe { object.SetName(&windows::core::HSTRING::from(text())) };
    }
}

/// One in [`ALIVE`]`[0]` while it lives (a host list), and one in
/// [`LISTS`]`[3]` until it is first reset.
struct Counted {
    /// Not reset since it was made.
    fresh: std::sync::atomic::AtomicBool,
}

impl Counted {
    fn new() -> Counted {
        ALIVE[0].fetch_add(1, Ordering::Relaxed);
        LISTS[3].fetch_add(1, Ordering::Relaxed);
        Counted {
            fresh: std::sync::atomic::AtomicBool::new(true),
        }
    }

    /// The list is reset: it is in use.
    fn used(&self) {
        if self.fresh.swap(false, Ordering::Relaxed) {
            LISTS[3].fetch_sub(1, Ordering::Relaxed);
        }
    }
}

impl Drop for Counted {
    fn drop(&mut self) {
        ALIVE[0].fetch_sub(1, Ordering::Relaxed);
        self.used();
    }
}

/// A chunk of upload memory for lists' scratch data: the buffer, its
/// mapping, and its cached GPU virtual address.
struct Chunk {
    buffer: ID3D12Resource,
    data: usize,
    gpu: u64,
}

// SAFETY: a D3D12 resource (free-threaded) and its persistent mapping,
// written only by the list that holds the chunk.
unsafe impl Send for Chunk {}

/// Upload chunks handed out front to back: the chunks (each with its
/// bytes), the one in use and the bytes used in it.
#[derive(Default)]
struct Scratch {
    chunks: Vec<(Chunk, u64)>,
    current: usize,
    used: u64,
}

// SAFETY: the chunk pointers are persistent mappings of upload buffers.
unsafe impl Send for Scratch {}

impl Drop for Scratch {
    fn drop(&mut self) {
        give_chunks(std::mem::take(&mut self.chunks));
    }
}

const SCRATCH_CHUNK: u64 = 4 << 20;
/// A list's first chunk when the chunks are shared ([`scratch_pool`]): most
/// lists put a few constants or a rectangle's corners there, and every
/// list that did took 4 MiB of the PC's memory for it.
const SCRATCH_FIRST: u64 = 256 << 10;
/// The most bytes of chunks kept while no list holds them.
const SPARE_MOST: u64 = 128 << 20;
/// The same with [`keep_freed`].
const SPARE_KEPT: u64 = 1 << 30;

/// [`SPARE_MOST`], or `VICTORY_SPARE_MOST_MB` (local tuning). Under memory pressure the cap fell to
/// 128 MiB and lists made new write-back chunks again: a twenty-seventh of the list threads' time
/// in the driver's resource creation (profile of 2026-12-01).
fn spare_most() -> u64 {
    static MOST: OnceLock<u64> = OnceLock::new();
    *MOST.get_or_init(|| {
        std::env::var("VICTORY_SPARE_MOST_MB").ok().and_then(|v| v.trim().parse::<u64>().ok()).map_or(SPARE_MOST, |mb| mb.clamp(16, 4096) << 20)
    })
}

/// Whether lists share their scratch chunks: a list takes a chunk when it
/// first needs one, a small one first, and gives all of them back when it
/// is reset or dropped, for the next list. Before, a list kept every chunk
/// it ever took (4 MiB each) for as long as it lived, used or not, and the
/// host lists of held submissions, which live for one submission, each
/// made theirs anew: some 57 upload buffers of 4 MiB made, zeroed and
/// freed per frame of gameplay (run 60).
/// `VICTORY_SCRATCH_POOL=0`: chunks of 4 MiB kept by their list, as before.
fn scratch_pool() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_SCRATCH_POOL").is_none_or(|v| v != "0"))
}

/// Things of some sizes that nothing holds now, kept for whoever next asks
/// for one of the same size.
struct Spare<T> {
    kept: Vec<(T, u64)>,
    bytes: u64,
}

impl<T> Spare<T> {
    const fn new() -> Self {
        Spare {
            kept: Vec::new(),
            bytes: 0,
        }
    }

    /// A kept thing of `size` bytes, the one given last.
    fn take(&mut self, size: u64) -> Option<T> {
        let at = self.kept.iter().rposition(|(_, s)| *s == size)?;
        self.bytes -= size;
        Some(self.kept.remove(at).0)
    }

    /// Keeps `thing` (`size` bytes) unless that takes the kept bytes past
    /// `most`: then it comes back.
    fn give(&mut self, thing: T, size: u64, most: u64) -> Option<T> {
        if self.bytes + size > most {
            return Some(thing);
        }
        self.bytes += size;
        self.kept.push((thing, size));
        None
    }
}

/// Scratch chunks no list holds.
static SPARE: Mutex<Spare<Chunk>> = Mutex::new(Spare::new());

/// Whether [`HostList`] scratch chunks use CPU write-back (`L0`) memory
/// instead of write-combined upload memory (on by default;
/// `VICTORY_SCRATCH_WB=0`: write-combined upload heap, as before).
/// Scratch chunks hold a small hot working set (~4â€“12 MiB of constant buffers,
/// draw arguments and uniforms) that fits in L3/3D V-Cache, cutting batch fill
/// and command translation latency while staying coherent for GPU reads.
fn scratch_wb() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_SCRATCH_WB").is_none_or(|v| v != "0"))
}

/// The most bytes of scratch chunks kept for the next lists (`VICTORY_SCRATCH_KEEP_MB=<MiB>`; not given: 1 GiB,
/// [`SPARE_MOST`] on a PC of 32 GB or less of memory, [`crate::residency::limited_host_ram`]; `ab:<a>:<b>`: a and
/// b by turns every 20 seconds, said in the log, on: b).
///
/// The 512 MiB measured below is not the default on such a PC: its memory is what players of 32 GB PCs run
/// short of, so there the larger keep is asked for by the switch (`VICTORY_SCRATCH_KEEP_MB=512`).
///
/// On such a PC the lists in the air held more than the 128 MiB kept before: what came back past that was let go,
/// and made again for the next lists, ~3 chunks a frame, each a kernel allocation that waits for the card
/// (writeback upload memory made resident), ~4 % of the list threads' busy time. Kept up to 512 MiB (`ab`, 40
/// neighbouring 20 s windows; RTX 4070, Ryzen 5 5600X, 32 GB, Series X 1440p DLSS Quality, 2026-11-30): 3.2 -> 0.1
/// chunks made a frame (36 of 36), the list threads' translating 2.9 ms a frame less in all (32 of 44), frame
/// median 0.4 ms less (25 of 40). Spare chunks are still let go when the PC's memory runs short
/// ([`trim_spare_chunks`]).
fn scratch_keep() -> Option<u64> {
    static MODE: OnceLock<Option<(u64, u64, bool)>> = OnceLock::new();
    let (a, b, turns) = (*MODE.get_or_init(|| {
        let v = std::env::var("VICTORY_SCRATCH_KEEP_MB").ok()?;
        let mb = |x: &str| x.trim().parse::<u64>().ok().map(|m| m << 20);
        if let Some(rest) = v.trim().strip_prefix("ab:") {
            let mut it = rest.split(':');
            let (a, b) = (it.next().and_then(mb)?, it.next().and_then(mb)?);
            tracing::info!(a, b, "bytes of scratch chunks kept by turns (VICTORY_SCRATCH_KEEP_MB)");
            Some((a, b, true))
        } else {
            let k = mb(&v)?;
            Some((k, k, false))
        }
    }))?;
    if !turns {
        return Some(a);
    }
    static STATE: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(2);
    let unix_ms = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64);
    let on = (unix_ms / 20_000).is_multiple_of(2);
    if STATE.swap(u8::from(on), Ordering::Relaxed) != u8::from(on) {
        tracing::info!("scratch-keep switch {unix_ms} {}", if on { "on" } else { "off" });
    }
    Some(if on { b } else { a })
}

/// A scratch chunk of `size` bytes: one kept ([`SPARE`]) or a new one.
fn take_chunk(host: &Host, size: u64) -> Option<Chunk> {
    if scratch_pool()
        && let Some(chunk) = SPARE.lock().unwrap_or_else(|e| e.into_inner()).take(size)
    {
        ALIVE[3].fetch_sub(1, Ordering::Relaxed);
        ALIVE[4].fetch_sub(size, Ordering::Relaxed);
        ALIVE[5].fetch_add(1, Ordering::Relaxed);
        return Some(chunk);
    }
    let (buffer, data) = if scratch_wb() {
        host.writeback_upload_buffer(size)
            .or_else(|| host.upload_buffer(size))?
    } else {
        host.upload_buffer(size)?
    };
    name(&buffer, || "list scratch".into());
    // SAFETY: a live buffer.
    let gpu = unsafe { buffer.GetGPUVirtualAddress() };
    ALIVE[1].fetch_add(1, Ordering::Relaxed);
    ALIVE[2].fetch_add(size, Ordering::Relaxed);
    Some(Chunk {
        buffer,
        data: data as usize,
        gpu,
    })
}

/// A list is done with `chunks` (it was reset after its submissions ran,
/// or dropped): kept for the next list, or freed past [`SPARE_MOST`] and
/// without the pool.
fn give_chunks(chunks: Vec<(Chunk, u64)>) {
    if chunks.is_empty() {
        return;
    }
    let mut freed = Vec::new();
    {
        let mut spare = SPARE.lock().unwrap_or_else(|e| e.into_inner());
        for (chunk, size) in chunks {
            let back = if scratch_pool() {
                let limit = scratch_keep().unwrap_or(if keep_freed() && !crate::residency::limited_host_ram() {
                    SPARE_KEPT
                } else {
                    spare_most()
                });
                spare.give(chunk, size, limit)
            } else {
                Some(chunk)
            };
            match back {
                None => {
                    ALIVE[3].fetch_add(1, Ordering::Relaxed);
                    ALIVE[4].fetch_add(size, Ordering::Relaxed);
                }
                Some(chunk) => {
                    ALIVE[1].fetch_sub(1, Ordering::Relaxed);
                    ALIVE[2].fetch_sub(size, Ordering::Relaxed);
                    freed.push(chunk);
                }
            }
        }
    }
    // Freed outside the lock.
    drop(freed);
}

/// The bytes of spare scratch chunks kept while host memory is pressured
/// (`VICTORY_SPARE_WARM_MB`, 128 unless set; 0: none, as before). After
/// VIctory AMD eb7ca47 (eikkapine, GPL-3.0), which found its spares made
/// anew some 330 buffers a second for as long as the pressure held.
fn spare_warm() -> u64 {
    static WARM: OnceLock<u64> = OnceLock::new();
    *WARM.get_or_init(|| {
        std::env::var("VICTORY_SPARE_WARM_MB").ok().and_then(|v| v.trim().parse::<u64>().ok()).map_or(128 << 20, |mb| mb.min(4096) << 20)
    })
}

/// Spare scratch chunks let go by the pressure trim since the start, and
/// their bytes.
pub(crate) static SPARE_PRESSURE_TRIMMED: [std::sync::atomic::AtomicU64; 2] = [const { std::sync::atomic::AtomicU64::new(0) }; 2];

/// Drops spare scratch chunks kept idle when host memory is pressured, the
/// oldest first, down to `keep` bytes.
fn trim_spare_chunks(keep: u64) {
    let freed: Vec<(Chunk, u64)> = {
        let mut spare = SPARE.lock().unwrap_or_else(|e| e.into_inner());
        let mut n = 0;
        while n < spare.kept.len() && spare.bytes > keep {
            spare.bytes -= spare.kept[n].1;
            n += 1;
        }
        if n == 0 {
            return;
        }
        spare.kept.drain(..n).collect()
    };
    SPARE_PRESSURE_TRIMMED[0].fetch_add(freed.len() as u64, Ordering::Relaxed);
    SPARE_PRESSURE_TRIMMED[1].fetch_add(freed.iter().map(|(_, s)| *s).sum::<u64>(), Ordering::Relaxed);
    let count = freed.len() as u64;
    let bytes: u64 = freed.iter().map(|(_, s)| *s).sum();
    ALIVE[1].fetch_sub(count, Ordering::Relaxed);
    ALIVE[2].fetch_sub(bytes, Ordering::Relaxed);
    ALIVE[3].fetch_sub(count, Ordering::Relaxed);
    ALIVE[4].fetch_sub(bytes, Ordering::Relaxed);
    crate::idle_release::release(freed, bytes);
}

/// What the host keeps for copies in the card's own memory
/// ([`crate::shadow::cards`]): three lists of ours and the compare.
struct CardWork {
    /// Before a submission's lists: what changed on the copies' CPU side
    /// goes to their card side. Those not in use: a plan takes one and
    /// gives it back when its submission has run (`Host::card_done`), so
    /// that submissions sent ahead ([`late`]) each have their own.
    sync: Vec<Prelude>,
    /// After them, in the same submission: the compare of the declared
    /// ranges with their bytes from before. As `sync`.
    check: Vec<Prelude>,
    /// After it ran: the pieces that differ come down.
    fetch: Prelude,
    root: ID3D12RootSignature,
    pso: ID3D12PipelineState,
    /// Batched piece-table variant ([`CARD_COMPARE_BATCH`]): collapses many
    /// scattered spans of one copy into a single dispatch.
    batch_root: ID3D12RootSignature,
    batch_pso: ID3D12PipelineState,
    /// Optional 64 physical threads, 256 logical hash lanes, same roots.
    pc_hash: Option<(ID3D12PipelineState, ID3D12PipelineState)>,
    /// Persistent upload ring of `[piece, out_at_bytes]` job entries read by
    /// [`CARD_COMPARE_BATCH`] (buffer, mapping, bytes).
    jobs: (ID3D12Resource, usize, u64),
    /// Bump cursor, or current recording's job-lease endpoint in Stage 25.
    jobs_taken: u32,
    job_leases: retired_arena::Arena,
    /// One dword per piece compared, odd where the piece differs: PC
    /// memory, mapped (buffer, mapping, bytes).
    differs: (ID3D12Resource, usize, u64),
    /// Optional local result UAV. One contiguous copy per plan publishes
    /// the same result slots to `differs` before the flight fence.
    local_differs: Option<ID3D12Resource>,
    /// Where the pieces that differ are fetched to: PC memory, mapped.
    fetched: Option<(ID3D12Resource, usize, u64)>,
    /// Bump cursor, or latest result-lease endpoint in Stage 25.
    taken: u32,
    result_leases: retired_arena::Arena,
    /// Plans made and not done with (`Host::card_done`).
    out: u32,
}

static STAGE43_HASH: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
fn stage43_hash_auto() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("VICTORY_STAGE43_HASH_AUTO"))
}
fn stage43_large_hash(size: u64, pieces: u64) -> bool {
    size >= 64 << 20 && pieces >= 1024
}
impl CardWork {
    fn folded(&self, shadow: &crate::shadow::Shadow, size: u64, pieces: u64) -> bool {
        let selected = self.pc_hash.is_some() && stage43_large_hash(size, pieces) && shadow.hash_pc_backing();
        if selected {
            STAGE43_HASH[0].fetch_add(1, Ordering::Relaxed);
            STAGE43_HASH[1].fetch_add(pieces, Ordering::Relaxed);
        }
        selected
    }
    fn hash_pso(&self, batch: bool, folded: bool) -> &ID3D12PipelineState {
        if folded && let Some((single, batched)) = &self.pc_hash {
            return if batch { batched } else { single };
        }
        if batch { &self.batch_pso } else { &self.pso }
    }
}

#[cfg(test)]
#[test]
fn stage43_hash_geometry_only_for_large_backing_and_dispatch() {
    assert!(!stage43_large_hash(4 << 20, 1024));
    assert!(!stage43_large_hash(128 << 20, 1023));
    assert!(stage43_large_hash(64 << 20, 1024));
}

// SAFETY: D3D12 objects (free-threaded) and persistent mappings, used only
// under the submission lock.
unsafe impl Send for CardWork {}

static CARD_WORK: Mutex<Option<CardWork>> = Mutex::new(None);
static ARENA_PEAK_RESULTS: AtomicU64 = AtomicU64::new(0);
static ARENA_PEAK_JOBS: AtomicU64 = AtomicU64::new(0);
static ARENA_DRAIN_REQUESTS: AtomicU64 = AtomicU64::new(0);
static ARENA_RESETS: AtomicU64 = AtomicU64::new(0);
static ARENA_WAIT_US: AtomicU64 = AtomicU64::new(0);
static ARENA_FALLBACK: AtomicU64 = AtomicU64::new(0);
static ARENA_PICKED_SKIPPED: AtomicU64 = AtomicU64::new(0);
static ARENA_JOB_FALLBACK: AtomicU64 = AtomicU64::new(0);
static ARENA_LIVE_RESULTS: AtomicU64 = AtomicU64::new(0);
static ARENA_LIVE_JOBS: AtomicU64 = AtomicU64::new(0);
static ARENA_LEASES: AtomicU64 = AtomicU64::new(0);
fn stage25_retired_arena() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("VICTORY_STAGE25_RETIRED_ARENA"))
}

/// The compare of a declared range of a copy in the card's memory with
/// its bytes from before, one group per 64 KiB piece (cut at multiples of
/// 64 KiB of title memory, as `Shadow::card_piece` cuts them): `differs`
/// gets a dword per piece, odd where a byte differs. The offsets are widened
/// to 16 bytes; buffers are multiples of 64 KiB, and a piece flagged for a
/// byte just outside the range costs a fetch that finds nothing.
///
/// A piece's 64 threads walk it side by side, each every 64th 16 bytes, and
/// one of them hashes their 64 hashes: 64 steps after one another. One thread
/// walked the piece before, 4,096 steps; the passes took 24.8 ms of a frame's
/// 82 on the card (capture replay1, 405 of them), most of it waiting for
/// those steps.
pub(crate) const CARD_COMPARE: &str = r#"
#define RS "RootConstants(num32BitConstants=6, b0), SRV(t0), UAV(u0), UAV(u1)"
cbuffer Span : register(b0) {
    uint first;    // the first piece
    uint skew;     // where the copy starts in its piece 0
    uint size;     // the copy's buffer, in bytes (a multiple of 64 KiB)
    uint pieces;
    uint out_at;   // the first piece's dword in `differs`, in bytes
    uint compare;  // 0: the hashes are stored; else compared with those stored (2: and then stored)
};
ByteAddressBuffer now : register(t0);
// 16 bytes per piece of the copy: the hash of its bytes when they were
// last sent up (or hashed whole, the first time).
RWByteAddressBuffer hashes : register(u0);
RWByteAddressBuffer differs : register(u1);
groupshared uint4 parts[64];
[RootSignature(RS)]
[numthreads(64, 1, 1)]
void main(uint3 id : SV_GroupID, uint thread : SV_GroupIndex) {
    uint piece = first + id.x;
    uint lo = piece * 65536u;
    lo = lo > skew ? lo - skew : 0u;
    uint hi = min((piece + 1u) * 65536u - skew, size);
    lo = lo & ~15u;
    hi = (hi + 15u) & ~15u;
    uint4 h = uint4(0x9E3779B9u, 0x85EBCA6Bu, 0xC2B2AE35u, 0x27D4EB2Fu) + thread;
    uint at = lo + thread * 16u;
    // Eight loads at once: one after the other, each waits for memory.
#ifdef VICTORY_FAST_HASH
    // The normal interior piece has exactly 64 KiB. All lanes take eight
    // iterations of the existing eight-load sequence, with no tail.
    bool full = hi - lo == 65536u;
    uint blocks = full ? 8u : (hi > at ? ((hi - at + 1023u) >> 13u) : 0u);
    [loop]
    for (uint block = 0u; block < blocks; ++block) {
#else
    [loop]
    for (; at + 7168u < hi; at += 8192u) {
#endif
        uint4 v0 = now.Load4(at + 0u);
        uint4 v1 = now.Load4(at + 1024u);
        uint4 v2 = now.Load4(at + 2048u);
        uint4 v3 = now.Load4(at + 3072u);
        uint4 v4 = now.Load4(at + 4096u);
        uint4 v5 = now.Load4(at + 5120u);
        uint4 v6 = now.Load4(at + 6144u);
        uint4 v7 = now.Load4(at + 7168u);
        h = (h ^ v0) * uint4(0x01000193u, 0x9E3779B1u, 0x85EBCA77u, 0xC2B2AE3Du);
        h = h.yzwx ^ (h >> 15);
        h = (h ^ v1) * uint4(0x01000193u, 0x9E3779B1u, 0x85EBCA77u, 0xC2B2AE3Du);
        h = h.yzwx ^ (h >> 15);
        h = (h ^ v2) * uint4(0x01000193u, 0x9E3779B1u, 0x85EBCA77u, 0xC2B2AE3Du);
        h = h.yzwx ^ (h >> 15);
        h = (h ^ v3) * uint4(0x01000193u, 0x9E3779B1u, 0x85EBCA77u, 0xC2B2AE3Du);
        h = h.yzwx ^ (h >> 15);
        h = (h ^ v4) * uint4(0x01000193u, 0x9E3779B1u, 0x85EBCA77u, 0xC2B2AE3Du);
        h = h.yzwx ^ (h >> 15);
        h = (h ^ v5) * uint4(0x01000193u, 0x9E3779B1u, 0x85EBCA77u, 0xC2B2AE3Du);
        h = h.yzwx ^ (h >> 15);
        h = (h ^ v6) * uint4(0x01000193u, 0x9E3779B1u, 0x85EBCA77u, 0xC2B2AE3Du);
        h = h.yzwx ^ (h >> 15);
        h = (h ^ v7) * uint4(0x01000193u, 0x9E3779B1u, 0x85EBCA77u, 0xC2B2AE3Du);
        h = h.yzwx ^ (h >> 15);
#ifdef VICTORY_FAST_HASH
        at += 8192u;
#endif
    }
#ifdef VICTORY_FAST_HASH
    if (!full) {
#endif
    [loop]
    for (; at < hi; at += 1024u) {
        h = (h ^ now.Load4(at)) * uint4(0x01000193u, 0x9E3779B1u, 0x85EBCA77u, 0xC2B2AE3Du);
        h = h.yzwx ^ (h >> 15);
    }
#ifdef VICTORY_FAST_HASH
    }
#endif
    parts[thread] = h;
    GroupMemoryBarrierWithGroupSync();
#ifdef VICTORY_TREE_HASH
    // Experimental: preserve all four hash words, but mix disjoint pairs
    // in parallel instead of a single lane's 63 serial mixes. The CPU torn
    // fetch check uses the identical tree; never mix variants in a process.
    [unroll]
    for (uint stride = 1u; stride < 64u; stride *= 2u) {
        if ((thread & (2u * stride - 1u)) == 0u) {
            uint4 x = (parts[thread] ^ parts[thread + stride]) * uint4(0x01000193u, 0x9E3779B1u, 0x85EBCA77u, 0xC2B2AE3Du);
            parts[thread] = x.yzwx ^ (x >> 15);
        }
        GroupMemoryBarrierWithGroupSync();
    }
    if (thread != 0u) return;
    h = parts[0];
#else
    if (thread != 0u) return;
    h = parts[0];
#ifdef VICTORY_FAST_HASH
    [loop]
    for (uint i = 1u; i < 61u; i += 4u) {
        [unroll]
        for (uint j = 0u; j < 4u; ++j) {
            h = (h ^ parts[i + j]) * uint4(0x01000193u, 0x9E3779B1u, 0x85EBCA77u, 0xC2B2AE3Du);
            h = h.yzwx ^ (h >> 15);
        }
    }
    [unroll]
    for (uint i = 61u; i < 64u; ++i) {
        h = (h ^ parts[i]) * uint4(0x01000193u, 0x9E3779B1u, 0x85EBCA77u, 0xC2B2AE3Du);
        h = h.yzwx ^ (h >> 15);
    }
#else
    [loop]
    for (uint i = 1u; i < 64u; ++i) {
        h = (h ^ parts[i]) * uint4(0x01000193u, 0x9E3779B1u, 0x85EBCA77u, 0xC2B2AE3Du);
        h = h.yzwx ^ (h >> 15);
    }
#endif
#endif
    if (compare != 0u) {
        // The flag, and above it 31 bits of the hash (`torn`).
        uint folded = h.x ^ (h.y * 3u) ^ (h.z * 5u) ^ (h.w * 7u);
        differs.Store(out_at + id.x * 4u, (folded << 1u) | (any(h != hashes.Load4(piece * 16u)) ? 1u : 0u));
        // With the copy-back on its own thread: the next compare of the
        // piece finds what is written from here on.
        if (compare == 2u) hashes.Store4(piece * 16u, h);
    } else {
        hashes.Store4(piece * 16u, h);
    }
}
"#;

// Monotonic address bitmap: audit remains authoritative via the ordinary
// hash. The opt-in skip is experimental; descriptor writes and aliases
// are not fully instrumented. Never use a clean bit as a general proof.
fn card_dirty_shader(source: &str, batch: bool) -> String {
    use victory_shader::emit::{MEMORY_DIRTY_WORDS, MEMORY_FAULTS};
    let old = if batch { 4 } else { 6 };
    let counter = MEMORY_FAULTS + MEMORY_DIRTY_WORDS;
    let output = if batch {
        "out_at"
    } else {
        "out_at + id.x * 4u"
    };
    let source = source.replace(&format!("num32BitConstants={old},"), &format!("num32BitConstants={},", old + 2))
        .replace("UAV(u1)\"", "UAV(u1), UAV(u2)\"")
        .replace("};\nByteAddressBuffer now", "    uint dirty_base;\n    uint dirty_mode;\n};\nByteAddressBuffer now")
        .replace("RWByteAddressBuffer differs : register(u1);", "RWByteAddressBuffer differs : register(u1);\nRWByteAddressBuffer dirty : register(u2);\ngroupshared uint dirty_clean;");
    let pre = format!(
        r#"    if (dirty_mode != 0u && compare != 0u) {{
        uint page = dirty_base + piece;
        if (thread == 0u) {{
            uint ignored;
            dirty_clean = (dirty.Load(({MEMORY_FAULTS}u + (page >> 5u)) * 4u) & (1u << (page & 31u))) == 0u ? 1u : 0u;
            if (dirty_clean != 0u) dirty.InterlockedAdd(({counter}u + (page & 63u)) * 4u, 1u, ignored);
        }}
        GroupMemoryBarrierWithGroupSync();
        if (dirty_mode == 2u && dirty_clean != 0u) {{
            if (thread == 0u) {{
                uint4 h = hashes.Load4(piece * 16u);
                uint folded = h.x ^ (h.y * 3u) ^ (h.z * 5u) ^ (h.w * 7u);
                differs.Store({output}, folded << 1u);
                uint ignored;
                dirty.InterlockedAdd(({skip}u + (page & 63u)) * 4u, 1u, ignored);
            }}
            return;
        }}
    }}
    uint lo = piece * 65536u;"#,
        skip = counter + 128
    );
    let post = format!(
        r#"    if (dirty_mode == 1u && compare != 0u) {{
        if (dirty_clean != 0u && any(h != hashes.Load4(piece * 16u))) {{
            uint ignored;
            dirty.InterlockedAdd(({mismatch}u + ((dirty_base + piece) & 63u)) * 4u, 1u, ignored);
        }}
    }}
    if (compare != 0u) {{"#,
        mismatch = counter + 64
    );
    source
        .replace("    uint lo = piece * 65536u;", &pre)
        .replace("    if (compare != 0u) {", &post)
}

// The descriptor audit is deliberately independent of the by-address
// memory directory (the 174 MiB heap uses ordinary UAV bindings).
// Only the GPU writes the local tracker after creation; the CPU reads a
// separate cumulative counter copy. Queue-ordered clears delimit plans.
const DESCRIPTOR_BITMAP_BYTES: u64 = (victory_shader::emit::MEMORY_FAULTS as u64
    + victory_shader::emit::MEMORY_DIRTY_WORDS as u64)
    * 4;
const DESCRIPTOR_COUNTER_BYTES: u64 =
    (victory_shader::emit::MEMORY_DIRTY_COUNTERS as u64 + 128) * 4;
struct DescriptorDirty {
    buffer: ID3D12Resource,
    zero: ID3D12Resource,
    stats: ID3D12Resource,
    data: usize,
    gpu: u64,
    initialized: std::sync::atomic::AtomicBool,
}
static DESCRIPTOR_DIRTY: OnceLock<Option<DescriptorDirty>> = OnceLock::new();
static DESCRIPTOR_DIRTY_PLANS: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];
fn descriptor_dirty() -> Option<&'static DescriptorDirty> {
    DESCRIPTOR_DIRTY.get().and_then(Option::as_ref)
}
pub(crate) fn descriptor_dirty_gpu() -> Option<u64> {
    if !victory_shader::emit::dirty_descriptor_audit() {
        return None;
    }
    DESCRIPTOR_DIRTY
        .get_or_init(|| {
            let host = host()?;
            let total = DESCRIPTOR_BITMAP_BYTES + DESCRIPTOR_COUNTER_BYTES;
            let buffer = host.uav_buffer(total)?;
            let (zero, z) = host.upload_buffer(total)?;
            let (stats, data) = host.shared_buffer_now(DESCRIPTOR_COUNTER_BYTES)?;
            // SAFETY: fresh mapped allocations of the stated sizes. The zero
            // source is immutable for its entire GPU lifetime.
            unsafe {
                std::ptr::write_bytes(z, 0, total as usize);
                std::ptr::write_bytes(data, 0, DESCRIPTOR_COUNTER_BYTES as usize);
            }
            let gpu = unsafe { buffer.GetGPUVirtualAddress() };
            name(&buffer, || "stage17 local shader write bitmap".into());
            tracing::info!(bytes = total, "stage17 descriptor dirty tracker allocated");
            Some(DescriptorDirty {
                buffer,
                zero,
                stats,
                data: data as usize,
                gpu,
                initialized: std::sync::atomic::AtomicBool::new(false),
            })
        })
        .as_ref()
        .map(|d| d.gpu)
}
fn card_any_dirty_audit() -> bool {
    victory_shader::emit::dirty_address_audit() || victory_shader::emit::dirty_descriptor_audit()
}
fn descriptor_dirty_proof(runs: &[&HostList]) -> bool {
    if !victory_shader::emit::dirty_descriptor_audit() || crate::picked::on() || two_queues::on() {
        return false;
    }
    let mut writer = false;
    for l in runs {
        let state = l.descriptor_dirty_proof.load(Ordering::Relaxed);
        if state == 2 {
            return false;
        }
        let d = l.deferred();
        if d.forward_unknown
            || !d.forward_unbacked.is_empty()
            || !d.backs.is_empty()
            || !d.texture_backs.is_empty()
            || d.copies.iter().any(|s| {
                matches!(
                    s,
                    Step::Placed(..) | Step::Copy(..) | Step::Run(..) | Step::Host(..)
                )
            })
        {
            return false;
        }
        if d.copies.iter().any(|s| matches!(s, Step::GpuWrite(..))) {
            if state != 1 {
                return false;
            }
            writer = true;
        }
    }
    writer
}
fn card_descriptor_dirty_source(source: &str, batch: bool) -> String {
    // Descriptor audit cannot skip a hash. Read the bitmap only in the
    // final lane, after the existing reduction; no extra group rendezvous.
    use victory_shader::emit::{MEMORY_DIRTY_COUNTERS, MEMORY_DIRTY_WORDS, MEMORY_FAULTS};
    let old = if batch { 4 } else { 6 };
    let counter = MEMORY_FAULTS + MEMORY_DIRTY_WORDS;
    let proof = counter + MEMORY_DIRTY_COUNTERS;
    let audit = format!(
        r#"    if (compare != 0u) {{
        bool changed = any(h != hashes.Load4(piece * 16u));
        if (dirty_mode != 0u) {{
            uint page = dirty_base + piece;
            uint lane = page & 63u;
            uint ignored;
            if ((dirty.Load(({MEMORY_FAULTS}u + (page >> 5u)) * 4u) & (1u << (page & 31u))) == 0u) {{
                dirty.InterlockedAdd(({counter}u + lane) * 4u, 1u, ignored);
                if (changed) dirty.InterlockedAdd(({mismatch}u + lane) * 4u, 1u, ignored);
                if (dirty_mode == 3u) {{
                    dirty.InterlockedAdd(({proof}u + lane) * 4u, 1u, ignored);
                    if (changed) dirty.InterlockedAdd(({proof_mismatch}u + lane) * 4u, 1u, ignored);
                }}
            }}
        }}"#,
        mismatch = counter + 64,
        proof_mismatch = proof + 64
    );
    source.replace(&format!("num32BitConstants={old},"),&format!("num32BitConstants={},",old+2))
        .replace("UAV(u1)\"","UAV(u1), UAV(u2)\"")
        .replace("};\nByteAddressBuffer now","    uint dirty_base;\n    uint dirty_mode;\n};\nByteAddressBuffer now")
        .replace("RWByteAddressBuffer differs : register(u1);","RWByteAddressBuffer differs : register(u1);\nRWByteAddressBuffer dirty : register(u2);")
        .replace("(any(h != hashes.Load4(piece * 16u)) ? 1u : 0u)","(changed ? 1u : 0u)")
        .replace("    if (compare != 0u) {",&audit)
}

fn log_descriptor_dirty() {
    if !victory_shader::emit::dirty_descriptor_audit() {
        return;
    }
    let [plans, proof_plans, jobs, proof_jobs] = DESCRIPTOR_DIRTY_PLANS
        .each_ref()
        .map(|n| n.swap(0, Ordering::Relaxed));
    if let Some(d) = descriptor_dirty() {
        let mut counts = [0u64; 5];
        // These are cumulative asynchronous observations of a GPU copy;
        // not a synchronization primitive or a coverage proof.
        for (i, n) in counts.iter_mut().enumerate() {
            for j in 0..64 {
                *n += u64::from(unsafe { (d.data as *const u32).add(i * 64 + j).read_volatile() });
            }
        }
        let [clean, mismatched, skipped, proof_clean, proof_mismatched] = counts;
        tracing::info!(
            plans,
            proof_plans,
            jobs,
            proof_jobs,
            clean,
            mismatched,
            skipped,
            proof_clean,
            proof_mismatched,
            "stage17 descriptor dirty audit (cumulative GPU counters)"
        );
    }
}
fn card_dirty_gate(r: &CardRange, gpu: u64, descriptor: bool, proof: bool) -> (u32, u32) {
    if descriptor {
        let (start, len) = r.shadow.span();
        if gpu == 0 || r.picked || start.checked_add(len).is_none_or(|end| end > (1u64 << 37)) {
            return (0, 0);
        }
        let pieces = r.job().map_or(0, |(s, _)| u64::from(s.pieces));
        // Certify only large aligned backings and root-only writers, never
        // a descriptor selected dynamically or another known copy writer.
        let eligible =
            proof && start.is_multiple_of(65536) && len >= 64 << 20 && r.shadow.forward_source_ok();
        DESCRIPTOR_DIRTY_PLANS[2].fetch_add(pieces, Ordering::Relaxed);
        if eligible {
            DESCRIPTOR_DIRTY_PLANS[3].fetch_add(pieces, Ordering::Relaxed);
        }
        static SKIP: OnceLock<bool> = OnceLock::new();
        let skip = *SKIP.get_or_init(|| {
            if crate::switch::on("VICTORY_DIRTY_DESCRIPTOR_SKIP") {
                tracing::warn!("descriptor dirty skipping is not certified; audit only");
            }
            false
        });
        return (
            (start >> 16) as u32,
            if eligible {
                if skip { 2 } else { 3 }
            } else {
                1
            },
        );
    }
    if gpu == 0 || r.picked || !victory_shader::emit::dirty_address_audit() {
        return (0, 0);
    }
    let Some(base) = r.shadow.addressed_dirty_base() else {
        return (0, 0);
    };
    static SKIP: OnceLock<bool> = OnceLock::new();
    (
        base,
        if *SKIP.get_or_init(|| crate::switch::on("VICTORY_DIRTY_ADDRESS_SKIP")) {
            2
        } else {
            1
        },
    )
}

#[cfg(test)]
#[test]
fn stage16_dirty_compare_source() {
    for lanes in [64, 128, 256] {
        for (batch, raw) in [(false, CARD_COMPARE), (true, CARD_COMPARE_BATCH)] {
            let raw = if lanes == 64 {
                raw.to_string()
            } else {
                card_hash_parallel_source(raw, lanes)
            };
            let s = card_dirty_shader(&raw, batch);
            assert!(s.contains(if batch {
                "num32BitConstants=6,"
            } else {
                "num32BitConstants=8,"
            }));
            assert!(s.contains("UAV(u2)"));
            assert!(s.contains("dirty_mode == 2u"));
            assert!(s.contains("dirty_mode == 1u"));
            assert!(s.contains(if batch {
                "differs.Store(out_at, folded << 1u)"
            } else {
                "differs.Store(out_at + id.x * 4u, folded << 1u)"
            }));
        }
    }
}

/// The hash [`CARD_COMPARE`] gives of a piece with its flag.
#[cfg(test)]
pub(crate) fn piece_hash(bytes: &[u8]) -> u32 {
    torn::hash_variant(bytes, false)
}

#[cfg(test)]
pub(crate) fn piece_hash_tree(bytes: &[u8]) -> u32 {
    torn::hash_variant(bytes, true)
}

/// One pass of [`CARD_COMPARE`] over a span's pieces, into `differs` from
/// dword `at` on (`mode` as the shader's `compare`): a group per piece, in
/// parts a dispatch can hold.
///
/// # Safety
/// The list is open with the compare's root signature, pipeline and buffers
/// set, and the pieces lie in the buffer.
unsafe fn card_pass(
    list: &ID3D12GraphicsCommandList,
    span: &crate::shadow::CardSpan,
    size: u32,
    at: u32,
    mode: u32,
    gate: (u32, u32),
) {
    CARD_DISPATCH_PIECES[mode.min(2) as usize].fetch_add(u64::from(span.pieces), Ordering::Relaxed);
    const MOST: u32 = D3D12_CS_DISPATCH_MAX_THREAD_GROUPS_PER_DIMENSION;
    let mut done = 0;
    while done < span.pieces {
        let n = (span.pieces - done).min(MOST);
        let constants = [
            span.first + done,
            span.skew,
            size,
            n,
            (at + done) * 4,
            mode,
            gate.0,
            gate.1,
        ];
        // SAFETY: the caller's.
        unsafe {
            list.SetComputeRoot32BitConstants(
                0,
                if card_any_dirty_audit() { 8 } else { 6 },
                constants.as_ptr().cast(),
                0,
            );
            list.Dispatch(n, 1, 1);
        }
        done += n;
    }
}

/// Batched piece-table variant of [`CARD_COMPARE`]: instead of one `Dispatch`
/// per contiguous piece span, one dispatch processes an arbitrary list of
/// `(piece, out_at_bytes)` jobs for a `(copy, hashes, mode)` group. Produces
/// bit-identical hashes and `differs` dwords to [`CARD_COMPARE`].
pub(crate) const CARD_COMPARE_BATCH: &str = r#"
#define RS "RootConstants(num32BitConstants=4, b0), SRV(t0), SRV(t1), UAV(u0), UAV(u1)"
cbuffer Batch : register(b0) {
    uint skew;     // where the copy starts in its piece 0
    uint size;     // the copy's buffer, in bytes (a multiple of 64 KiB)
    uint job_base; // byte offset of the first uint2(piece, out_at_bytes) job in `jobs`
    uint compare;  // 0: store hashes; 1: compare; 2: compare and store
};
ByteAddressBuffer now : register(t0);
ByteAddressBuffer jobs : register(t1);
RWByteAddressBuffer hashes : register(u0);
RWByteAddressBuffer differs : register(u1);
groupshared uint4 parts[64];
[RootSignature(RS)]
[numthreads(64, 1, 1)]
void main(uint3 id : SV_GroupID, uint thread : SV_GroupIndex) {
    uint2 job = jobs.Load2(job_base + id.x * 8u);
    uint piece = job.x;
    uint out_at = job.y;
    uint lo = piece * 65536u;
    lo = lo > skew ? lo - skew : 0u;
    uint hi = min((piece + 1u) * 65536u - skew, size);
    lo = lo & ~15u;
    hi = (hi + 15u) & ~15u;
    uint4 h = uint4(0x9E3779B9u, 0x85EBCA6Bu, 0xC2B2AE35u, 0x27D4EB2Fu) + thread;
    uint at = lo + thread * 16u;
#ifdef VICTORY_FAST_HASH
    // The normal interior piece has exactly 64 KiB. All lanes take eight
    // iterations of the existing eight-load sequence, with no tail.
    bool full = hi - lo == 65536u;
    uint blocks = full ? 8u : (hi > at ? ((hi - at + 1023u) >> 13u) : 0u);
    [loop]
    for (uint block = 0u; block < blocks; ++block) {
#else
    [loop]
    for (; at + 7168u < hi; at += 8192u) {
#endif
        uint4 v0 = now.Load4(at + 0u);
        uint4 v1 = now.Load4(at + 1024u);
        uint4 v2 = now.Load4(at + 2048u);
        uint4 v3 = now.Load4(at + 3072u);
        uint4 v4 = now.Load4(at + 4096u);
        uint4 v5 = now.Load4(at + 5120u);
        uint4 v6 = now.Load4(at + 6144u);
        uint4 v7 = now.Load4(at + 7168u);
        h = (h ^ v0) * uint4(0x01000193u, 0x9E3779B1u, 0x85EBCA77u, 0xC2B2AE3Du);
        h = h.yzwx ^ (h >> 15);
        h = (h ^ v1) * uint4(0x01000193u, 0x9E3779B1u, 0x85EBCA77u, 0xC2B2AE3Du);
        h = h.yzwx ^ (h >> 15);
        h = (h ^ v2) * uint4(0x01000193u, 0x9E3779B1u, 0x85EBCA77u, 0xC2B2AE3Du);
        h = h.yzwx ^ (h >> 15);
        h = (h ^ v3) * uint4(0x01000193u, 0x9E3779B1u, 0x85EBCA77u, 0xC2B2AE3Du);
        h = h.yzwx ^ (h >> 15);
        h = (h ^ v4) * uint4(0x01000193u, 0x9E3779B1u, 0x85EBCA77u, 0xC2B2AE3Du);
        h = h.yzwx ^ (h >> 15);
        h = (h ^ v5) * uint4(0x01000193u, 0x9E3779B1u, 0x85EBCA77u, 0xC2B2AE3Du);
        h = h.yzwx ^ (h >> 15);
        h = (h ^ v6) * uint4(0x01000193u, 0x9E3779B1u, 0x85EBCA77u, 0xC2B2AE3Du);
        h = h.yzwx ^ (h >> 15);
        h = (h ^ v7) * uint4(0x01000193u, 0x9E3779B1u, 0x85EBCA77u, 0xC2B2AE3Du);
        h = h.yzwx ^ (h >> 15);
#ifdef VICTORY_FAST_HASH
        at += 8192u;
#endif
    }
#ifdef VICTORY_FAST_HASH
    if (!full) {
#endif
    [loop]
    for (; at < hi; at += 1024u) {
        h = (h ^ now.Load4(at)) * uint4(0x01000193u, 0x9E3779B1u, 0x85EBCA77u, 0xC2B2AE3Du);
        h = h.yzwx ^ (h >> 15);
    }
#ifdef VICTORY_FAST_HASH
    }
#endif
    parts[thread] = h;
    GroupMemoryBarrierWithGroupSync();
#ifdef VICTORY_TREE_HASH
    // Experimental: preserve all four hash words, but mix disjoint pairs
    // in parallel instead of a single lane's 63 serial mixes. The CPU torn
    // fetch check uses the identical tree; never mix variants in a process.
    [unroll]
    for (uint stride = 1u; stride < 64u; stride *= 2u) {
        if ((thread & (2u * stride - 1u)) == 0u) {
            uint4 x = (parts[thread] ^ parts[thread + stride]) * uint4(0x01000193u, 0x9E3779B1u, 0x85EBCA77u, 0xC2B2AE3Du);
            parts[thread] = x.yzwx ^ (x >> 15);
        }
        GroupMemoryBarrierWithGroupSync();
    }
    if (thread != 0u) return;
    h = parts[0];
#else
    if (thread != 0u) return;
    h = parts[0];
#ifdef VICTORY_FAST_HASH
    [loop]
    for (uint i = 1u; i < 61u; i += 4u) {
        [unroll]
        for (uint j = 0u; j < 4u; ++j) {
            h = (h ^ parts[i + j]) * uint4(0x01000193u, 0x9E3779B1u, 0x85EBCA77u, 0xC2B2AE3Du);
            h = h.yzwx ^ (h >> 15);
        }
    }
    [unroll]
    for (uint i = 61u; i < 64u; ++i) {
        h = (h ^ parts[i]) * uint4(0x01000193u, 0x9E3779B1u, 0x85EBCA77u, 0xC2B2AE3Du);
        h = h.yzwx ^ (h >> 15);
    }
#else
    [loop]
    for (uint i = 1u; i < 64u; ++i) {
        h = (h ^ parts[i]) * uint4(0x01000193u, 0x9E3779B1u, 0x85EBCA77u, 0xC2B2AE3Du);
        h = h.yzwx ^ (h >> 15);
    }
#endif
#endif
    if (compare != 0u) {
        uint folded = h.x ^ (h.y * 3u) ^ (h.z * 5u) ^ (h.w * 7u);
        differs.Store(out_at, (folded << 1u) | (any(h != hashes.Load4(piece * 16u)) ? 1u : 0u));
        if (compare == 2u) hashes.Store4(piece * 16u, h);
    } else {
        hashes.Store4(piece * 16u, h);
    }
}
"#;

/// Shader variants: fast preserves every hash operation; tree changes only
/// the reduction and requires the matching CPU hash in `torn`.
pub(crate) fn card_hash_source(source: &str, fast: bool, tree: bool) -> String {
    format!(
        "{}{}{source}",
        if fast {
            "#define VICTORY_FAST_HASH 1\n"
        } else {
            ""
        },
        if tree {
            "#define VICTORY_TREE_HASH 1\n"
        } else {
            ""
        }
    )
}

// Wider groups shorten the per-thread dependency chain from 64 to 16
// Load4/mix operations on a 64 KiB piece. Keep the four-word hash and
// ordered tree reduction, with a matching CPU implementation for torn fetches.
pub(super) fn card_hash_lanes() -> u32 {
    static LANES: OnceLock<u32> = OnceLock::new();
    *LANES.get_or_init(
        || match std::env::var("VICTORY_CARD_HASH_LANES").ok().as_deref() {
            Some("128") => 128,
            Some("256") => 256,
            _ => 64,
        },
    )
}

pub(crate) fn card_hash_parallel_source(source: &str, lanes: u32) -> String {
    assert!(matches!(lanes, 128 | 256));
    let begin = source
        .find("    // Eight loads at once:")
        .or_else(|| source.find("#ifdef VICTORY_FAST_HASH"))
        .expect("hash loop");
    let end = source
        .find("    if (compare != 0u) {")
        .expect("hash output");
    let stride = lanes * 16;
    let body = format!(
        r#"
    // Independent stripes, each lane covering its own 16-byte words.
    // Four independent memory requests before the dependent mixes.
    const uint stride = {stride}u;
    [loop]
    for (; at + 3u * stride < hi; at += 4u * stride) {{
        uint4 a = now.Load4(at);
        uint4 b = now.Load4(at + stride);
        uint4 c = now.Load4(at + 2u * stride);
        uint4 d = now.Load4(at + 3u * stride);
        h = (h ^ a) * uint4(0x01000193u, 0x9E3779B1u, 0x85EBCA77u, 0xC2B2AE3Du);
        h = h.yzwx ^ (h >> 15);
        h = (h ^ b) * uint4(0x01000193u, 0x9E3779B1u, 0x85EBCA77u, 0xC2B2AE3Du);
        h = h.yzwx ^ (h >> 15);
        h = (h ^ c) * uint4(0x01000193u, 0x9E3779B1u, 0x85EBCA77u, 0xC2B2AE3Du);
        h = h.yzwx ^ (h >> 15);
        h = (h ^ d) * uint4(0x01000193u, 0x9E3779B1u, 0x85EBCA77u, 0xC2B2AE3Du);
        h = h.yzwx ^ (h >> 15);
    }}
    [loop]
    for (; at < hi; at += stride) {{
        h = (h ^ now.Load4(at)) * uint4(0x01000193u, 0x9E3779B1u, 0x85EBCA77u, 0xC2B2AE3Du);
        h = h.yzwx ^ (h >> 15);
    }}
    parts[thread] = h;
    GroupMemoryBarrierWithGroupSync();
    [unroll]
    for (uint span = {lanes}u / 2u; span > 0u; span >>= 1u) {{
        if (thread < span) {{
            uint4 x = (parts[thread] ^ parts[thread + span]) * uint4(0x01000193u, 0x9E3779B1u, 0x85EBCA77u, 0xC2B2AE3Du);
            parts[thread] = x.yzwx ^ (x >> 15);
        }}
        GroupMemoryBarrierWithGroupSync();
    }}
    if (thread != 0u) return;
    h = parts[0];
"#
    );
    format!("{}{}{}", &source[..begin], body, &source[end..])
        .replace("parts[64]", &format!("parts[{lanes}]"))
        .replace(
            "numthreads(64, 1, 1)",
            &format!("numthreads({lanes}, 1, 1)"),
        )
}

/// Experimental: retain the exact wider hash's logical stripes and tree,
/// but use fewer physical workers. This is not the 64-stripe hash. Baselines,
/// flags and CPU torn-fetch verification must stay interchangeable.
pub(crate) fn card_hash_folded_source(source: &str, lanes: u32, threads: u32) -> String {
    assert!(matches!(lanes, 128 | 256) && matches!(threads, 64 | 128 | 256) && threads <= lanes);
    if threads == lanes { return card_hash_parallel_source(source, lanes); }
    let raw = card_hash_parallel_source(source, lanes);
    let begin = raw.find("    // Independent stripes,").expect("wide hash body");
    let end = raw.find("    if (compare != 0u) {").expect("hash output");
    let stripes = lanes / threads;
    let body = format!(r#"
    const uint stride = {lanes}u * 16u;
    [unroll]
    for (uint stripe = 0u; stripe < {stripes}u; ++stripe) {{
        uint logical = thread + stripe * {threads}u;
        h = uint4(0x9E3779B9u, 0x85EBCA6Bu, 0xC2B2AE35u, 0x27D4EB2Fu) + logical;
        at = lo + logical * 16u;
        [loop]
        for (; at + 3u * stride < hi; at += 4u * stride) {{
            uint4 a = now.Load4(at);
            uint4 b = now.Load4(at + stride);
            uint4 c = now.Load4(at + 2u * stride);
            uint4 d = now.Load4(at + 3u * stride);
            h = (h ^ a) * uint4(0x01000193u, 0x9E3779B1u, 0x85EBCA77u, 0xC2B2AE3Du);
            h = h.yzwx ^ (h >> 15);
            h = (h ^ b) * uint4(0x01000193u, 0x9E3779B1u, 0x85EBCA77u, 0xC2B2AE3Du);
            h = h.yzwx ^ (h >> 15);
            h = (h ^ c) * uint4(0x01000193u, 0x9E3779B1u, 0x85EBCA77u, 0xC2B2AE3Du);
            h = h.yzwx ^ (h >> 15);
            h = (h ^ d) * uint4(0x01000193u, 0x9E3779B1u, 0x85EBCA77u, 0xC2B2AE3Du);
            h = h.yzwx ^ (h >> 15);
        }}
        [loop]
        for (; at < hi; at += stride) {{
            h = (h ^ now.Load4(at)) * uint4(0x01000193u, 0x9E3779B1u, 0x85EBCA77u, 0xC2B2AE3Du);
            h = h.yzwx ^ (h >> 15);
        }}
        parts[logical] = h;
    }}
    GroupMemoryBarrierWithGroupSync();
    [unroll]
    for (uint span = {lanes}u / 2u; span > 0u; span >>= 1u) {{
        [unroll]
        for (uint stripe = 0u; stripe < {stripes}u; ++stripe) {{
            uint logical = thread + stripe * {threads}u;
            if (logical < span) {{
                uint4 x = (parts[logical] ^ parts[logical + span]) * uint4(0x01000193u, 0x9E3779B1u, 0x85EBCA77u, 0xC2B2AE3Du);
                parts[logical] = x.yzwx ^ (x >> 15);
            }}
        }}
        GroupMemoryBarrierWithGroupSync();
    }}
    if (thread != 0u) return;
    h = parts[0];
"#);
    format!("{}{}{}", &raw[..begin], body, &raw[end..]).replace(
        &format!("numthreads({lanes}, 1, 1)"), &format!("numthreads({threads}, 1, 1)"))
}

fn stage42_hash_threads(lanes: u32) -> u32 {
    static THREADS: OnceLock<u32> = OnceLock::new();
    let threads = *THREADS.get_or_init(|| std::env::var("VICTORY_STAGE42_HASH_THREADS").ok()
        .and_then(|v| v.parse::<u32>().ok()).filter(|&v| matches!(v, 64 | 128 | 256)).unwrap_or(0));
    if lanes > 64 && threads != 0 && threads < lanes { threads } else { lanes }
}

#[cfg(test)]
pub(crate) fn piece_hash_parallel(bytes: &[u8], lanes: u32) -> u32 {
    torn::hash_parallel(bytes, lanes as usize)
}

pub(super) fn card_hash_tree() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("VICTORY_CARD_HASH_TREE"))
}

/// Whether multi-span rehash and compare passes on a carded copy are batched
/// through [`CARD_COMPARE_BATCH`] (`VICTORY_CARD_BATCH=0`: off, per-span
/// `card_pass` as before).
fn card_batch() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_CARD_BATCH").is_none_or(|v| v != "0"))
}

/// Dispatches `count` pre-written `[piece, out_at_bytes]` entries starting at
/// job index `first_job` via [`CARD_COMPARE_BATCH`]. Returns the number of
/// `Dispatch` calls emitted.
///
/// # Safety
/// The list is open with `batch_root`, `batch_pso`, `now`, `jobs`, `hashes`,
/// and `differs` bound, and all job entries lie within `now`, `hashes`, and
/// `differs`.
unsafe fn card_batch_pass(
    list: &ID3D12GraphicsCommandList,
    skew: u32,
    size: u32,
    first_job: u32,
    count: u32,
    mode: u32,
    gate: (u32, u32),
) -> u64 {
    const MOST: u32 = D3D12_CS_DISPATCH_MAX_THREAD_GROUPS_PER_DIMENSION;
    let mut done = 0u32;
    let mut dispatches = 0u64;
    CARD_DISPATCH_PIECES[mode.min(2) as usize].fetch_add(u64::from(count), Ordering::Relaxed);
    while done < count {
        let n = (count - done).min(MOST);
        let constants = [skew, size, (first_job + done) * 8, mode, gate.0, gate.1];
        // SAFETY: the caller's.
        unsafe {
            list.SetComputeRoot32BitConstants(
                0,
                if card_any_dirty_audit() { 6 } else { 4 },
                constants.as_ptr().cast(),
                0,
            );
            list.Dispatch(n, 1, 1);
        }
        done += n;
        dispatches += 1;
    }
    dispatches
}

/// Whether the pieces hashed again after ranges were sent up to a copy in
/// the card's memory are hashed in runs of pieces that touch, each piece
/// once (`VICTORY_CARD_REHASH_RUNS=1`; off by default), and not in a pass
/// per range sent up.
///
/// These passes are ours, they run on the card before every submission's
/// lists: a pass takes the time of one piece however few its pieces are.
/// Run 102 sent up 514 ranges a frame: 514 such passes. The same pieces are hashed either way;
/// a piece hashed when it need not be, or not hashed when it should, costs
/// a fetch that finds nothing and loses no shader write.
fn lazy_card_hashes() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("VICTORY_CARD_HASH_LAZY")) && !crate::picked::on()
}
static LAZY_HASH: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
fn hash_census_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("VICTORY_CARD_HASH_CENSUS"))
}
static HASH_CENSUS: Mutex<std::collections::BTreeMap<(u64, u64), u64>> =
    Mutex::new(std::collections::BTreeMap::new());
fn hash_census(ranges: &[CardRange]) {
    if !hash_census_on() {
        return;
    }
    let mut census = HASH_CENSUS.lock().unwrap_or_else(|e| e.into_inner());
    for r in ranges {
        if let Some((span, _)) = r.job() {
            let key = r.shadow.span();
            if census.len() < 4096 || census.contains_key(&key) {
                *census.entry(key).or_default() += u64::from(span.pieces);
            }
        }
    }
}
fn log_hash_census(frames: f64) {
    if !hash_census_on() {
        return;
    }
    let mut entries: Vec<_> =
        std::mem::take(&mut *HASH_CENSUS.lock().unwrap_or_else(|e| e.into_inner()))
            .into_iter()
            .collect();
    entries.sort_unstable_by_key(|e| std::cmp::Reverse(e.1));
    for ((address, len), jobs) in entries.into_iter().take(8) {
        tracing::info!(
            address = format_args!("{address:#x}"),
            length_mib = len as f64 / 1048576.0,
            jobs_per_frame = jobs as f64 / frames,
            logical_mib_per_frame = jobs as f64 / 16.0 / frames,
            "stage16 hot hash backing"
        );
    }
}
fn rehash_runs() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_CARD_REHASH_RUNS").is_some_and(|v| v == "1"))
}

/// Since the last frame-rate line, of our own passes over copies in the
/// card's memory: hash passes after ranges were sent up, the pieces they
/// hashed, and compare passes after the lists.
static CARD_SHARED_PIECES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static CARD_LOCAL_RESULTS: [std::sync::atomic::AtomicU64; 2] =
    [const { std::sync::atomic::AtomicU64::new(0) }; 2];

fn card_local_results() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("VICTORY_CARD_LOCAL_RESULTS"))
}

/// The check's result slots are disjoint from earlier in-flight plans.
/// Keep offsets identical; all CPU readers and torn checks still see the
/// same mapped buffer and wait for exactly the same flight fence.
fn card_result_span(first: u32, end: u32, capacity: u64) -> Option<(u64, u64)> {
    let (first, end) = (u64::from(first) * 4, u64::from(end) * 4);
    (first < end && end <= capacity).then(|| (first, end - first))
}
// Count actual dispatched piece jobs, unlike the landing counter which
// includes declared ranges and shared slots. Bytes are a logical upper
// bound (edge pieces may contain less than 64 KiB), not measured bus traffic.
static CARD_DISPATCH_PIECES: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];
static CARD_PASSES: [std::sync::atomic::AtomicU64; 3] =
    [const { std::sync::atomic::AtomicU64::new(0) }; 3];

/// Whether what shaders wrote to copies in the card's memory is merged
/// into title memory on several threads (`VICTORY_WIDE_MERGE=1`; off by
/// default). The pieces the card's compare found differing come down in
/// one fetch and were then merged one after the other on the thread that
/// settles: about 630 pieces and 40 MB a frame (run 104), each compared
/// with the copy's CPU side byte by byte and put into title memory through
/// the kernel. A piece is its own bytes of its copy and of title memory,
/// so eight threads take an eighth of them each. (Not with [`relay`], whose
/// landings do not come here: `crate::land` has threads of its own.)
fn wide_merge() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_WIDE_MERGE").is_some_and(|v| v == "1"))
}

/// One declared range of a copy in the card's memory, in a submission.
struct CardRange {
    shadow: std::sync::Arc<crate::shadow::Shadow>,
    /// As declared (title addresses), for the statistics.
    declared: (usize, usize),
    span: crate::shadow::CardSpan,
    /// Its first piece's dword in the compare's results.
    at: u32,
    /// Whether the card compares it; else every piece is fetched.
    compared: bool,
    /// Leading whole pieces already compared by another range of this plan.
    /// Landing still uses the original exact byte range and shared slots.
    compare_prefix: u32,
    /// Looked at by `crate::picked`, and not declared: what is found changed
    /// there was written through a view nobody declared. Not landed.
    picked: bool,
}

impl CardRange {
    fn job(&self) -> Option<(crate::shadow::CardSpan, u32)> {
        if !self.compared || self.compare_prefix >= self.span.pieces {
            return None;
        }
        let mut span = self.span;
        span.first += self.compare_prefix;
        span.pieces -= self.compare_prefix;
        Some((span, self.at + self.compare_prefix))
    }
}

impl CardPlan {
    /// `crate::picked` is told where what it looked at changed, by the
    /// compare's results.
    fn picked_found(&self, differs: &[u32]) {
        for r in self.ranges.iter().filter(|r| r.picked) {
            let changed = (0..r.span.pieces).find(|p| {
                differs
                    .get((r.at + p) as usize)
                    .is_some_and(|&d| torn::flagged(d))
            });
            if let Some(p) = changed {
                crate::picked::found(&r.shadow, r.shadow.card_piece(&r.span, p).0);
            }
        }
    }

    /// With `VICTORY_GPU_RO_CHECK=1`: a warning for each piece the compare
    /// found changed that overlaps title memory with a read-only GPU
    /// protection (shaders should not have written it, so leaving such
    /// memory out of declared writes would lose nothing).
    ///
    /// With `VICTORY_GPU_RO_GUARD` (on with the skip): the same look at the
    /// ranges it kept whole, and a changed piece in read-only memory turns
    /// the skip off for the run (`shadow::gpu_ro_guard_trip`, one warning).
    fn gpu_readonly_found(&self, differs: &[u32]) {
        if !crate::shadow::gpu_ro_looked_at() {
            return;
        }
        let checking = crate::shadow::gpu_ro_check();
        static WARNED: AtomicU64 = AtomicU64::new(0);
        for r in self.ranges.iter().filter(|r| !r.picked && r.compared) {
            let (base, len) = r.shadow.span();
            // With the skip on, a declared span that still touches read-only
            // memory holds a range the guard kept whole: it is checked here.
            if !checking && crate::shadow::overlaps_gpu_readonly(r.declared.0 as u64, (r.declared.1 - r.declared.0) as u64) {
                crate::shadow::gpu_ro_guard_compared();
            }
            for p in 0..r.span.pieces {
                if !differs.get((r.at + p) as usize).is_some_and(|&d| torn::flagged(d)) {
                    continue;
                }
                let (from, to) = r.shadow.card_piece(&r.span, p);
                let at = base + from as u64;
                let n = (to - from) as u64;
                if crate::shadow::overlaps_gpu_readonly(at, n) {
                    if !checking {
                        // Only a piece wholly in read-only memory trips the guard (only a range kept
                        // whole declares one); a straddling piece is counted.
                        if !crate::shadow::within_gpu_readonly(at, n) {
                            crate::shadow::gpu_ro_guard_straddle();
                            continue;
                        }
                        if crate::shadow::gpu_ro_guard_trip() {
                            tracing::warn!(
                                piece = format_args!("{at:#x}..{:#x}", at + n),
                                declared = format_args!("{:#x}..{:#x}", r.declared.0, r.declared.1),
                                copy = format_args!("{base:#x}+{len:#x}"),
                                "VICTORY_GPU_RO_GUARD: a range kept whole changed in memory with a read-only GPU protection: \
                                 the skip of such memory is off for the rest of the run"
                            );
                        }
                        return;
                    }
                    let hit = WARNED.fetch_add(1, Ordering::Relaxed) + 1;
                    if hit <= 16 || hit.is_power_of_two() {
                        tracing::warn!(
                            hit,
                            piece = format_args!("{at:#x}..{:#x}", at + n),
                            declared = format_args!("{:#x}..{:#x}", r.declared.0, r.declared.1),
                            copy = format_args!("{base:#x}+{len:#x}"),
                            "VICTORY_GPU_RO_CHECK: the compare found changed bytes in memory with a read-only GPU protection"
                        );
                    }
                }
            }
        }
    }
}

/// What a submission does for copies in the card's memory.
struct CardPlan {
    /// Contiguous ranges owned until both the GPU and CPU landing are done.
    /// Empty ranges need no lease. The legacy bump allocator ignores them.
    result_lease: (u32, u32),
    job_lease: (u32, u32),
    phase_times: Option<phase_times::Sample>,
    ranges: Vec<CardRange>,
    /// The compare, run after the submission's lists.
    check: Option<ID3D12CommandList>,
    /// The copies whose card side was brought up to date, alive until the
    /// submission has run.
    _synced: Vec<std::sync::Arc<crate::shadow::Shadow>>,
    /// The lists of ours the plan recorded (whether the compare, the
    /// list), given back by `Host::card_done`.
    lists: Vec<(bool, Prelude)>,
    /// With [`relay`]: the number of the send to copies in the card's memory
    /// that the submission ran behind ([`QUEUE_ORDER`]).
    sent_as: u64,
    /// With [`upcheck`]: the look at what it sent up.
    looks: Option<upcheck::Looks>,
    /// With [`send`]: the memory its sends come from.
    sends: Option<send::Memory>,
}

/// One piece of submission-time work, in recorded order.
enum Step {
    /// A copy into title memory (destination, source, bytes): the title's
    /// buffer copies, which later refreshes must see.
    Copy(usize, usize, usize),
    /// A copy of title memory into the list's own upload memory, and how
    /// the card could bring the bytes instead.
    Fill(constant_fill::Destination, usize, usize),
    /// Brings a range (address, bytes) of a buffer's host copy up to date:
    /// once per submission, whichever lists ask, until a `Copy` or `Run`
    /// intervenes.
    Refresh(std::sync::Arc<crate::shadow::Shadow>, usize, usize),
    /// Work that may write title memory.
    Run(Box<dyn Fn() + Send>),
    /// Work that writes host memory only, and the title memory it reads
    /// (from, to; empty for none).
    Host(Box<dyn Fn() + Send>, (usize, usize)),
    /// Shaders write a range (address, bytes) of a buffer's host copy.
    GpuWrite(std::sync::Arc<crate::shadow::Shadow>, usize, usize),
    /// Brings a texture's staging buffer up to date: once per submission,
    /// whichever lists sample it, until a `Copy` or `Run` intervenes.
    Texture(std::sync::Arc<crate::texture::Staging>),
    /// Reads a CPU-written linear movie plane into a per-list upload buffer.
    Plane((usize, usize), Box<dyn Fn() + Send>),
    /// A title buffer copy that the list does on the card ([`place`]): what
    /// is done on the CPU for it.
    Placed(place::Placed),
}

/// A pooled mapped buffer used by [`HostList::upload`].
struct ListUpload {
    buffer: ID3D12Resource,
    data: usize,
    size: u64,
    shared: bool,
}
// SAFETY: D3D12 resources are free-threaded; the persistent mapping is
// exclusively written by the owning list while checked out, and returned
// only when no other reference remains (`references(&u.buffer) == 1`).
unsafe impl Send for ListUpload {}

const LIST_UPLOAD_MAX_BUCKET: u64 = 16 << 20;
const LIST_UPLOAD_POOL_LIMIT: u64 = 64 << 20;
const LIST_UPLOAD_POOL_PRESSURED: u64 = 16 << 20;

/// What the pool of list upload buffers keeps while the PC's memory is
/// short: all of [`LIST_UPLOAD_POOL_LIMIT`] (`VICTORY_LIST_UPLOAD_FLOOR=0`:
/// 16 MB, as before). The buffers lists in flight use come back the next
/// frame; cut to 16 MB they were made anew for as long as the pressure
/// held, and pressure once said stays said for most of a session here (the
/// PC stands at its ceiling within five minutes).
///
/// Port of the AMD build's eb7ca478 (eikkapine), GPL-3.0: its figure is 330
/// committed buffers a second remade under pressure. The spare chunks' half
/// of that change is here already (`VICTORY_SPARE_WARM_MB`).
fn list_upload_pool_pressured() -> u64 {
    static FLOOR: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    if *FLOOR.get_or_init(|| std::env::var_os("VICTORY_LIST_UPLOAD_FLOOR").is_none_or(|v| v != "0")) {
        LIST_UPLOAD_POOL_LIMIT
    } else {
        LIST_UPLOAD_POOL_PRESSURED
    }
}

/// List upload buffers made because the pool had none of the size, since
/// the last line that says so.
static LIST_UPLOADS_MADE: AtomicU64 = AtomicU64::new(0);

static LIST_UPLOAD_POOL: Mutex<(Vec<ListUpload>, u64)> = Mutex::new((Vec::new(), 0));

fn take_list_upload(host: &Host, size: u64, shared: bool) -> Option<ListUpload> {
    let alloc_size = size.max(64 << 10).next_power_of_two();
    if alloc_size <= LIST_UPLOAD_MAX_BUCKET {
        let mut pool = LIST_UPLOAD_POOL.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(pos) = pool
            .0
            .iter()
            .position(|u| u.shared == shared && u.size == alloc_size)
        {
            let item = pool.0.swap_remove(pos);
            pool.1 = pool.1.saturating_sub(item.size);
            return Some(item);
        }
    }
    let make_size = if alloc_size <= LIST_UPLOAD_MAX_BUCKET {
        alloc_size
    } else {
        size
    };
    let (buffer, data) = if shared {
        host.shared_buffer(make_size)?
    } else {
        host.upload_buffer(make_size)?
    };
    name(&buffer, || format!("list upload {make_size:#x}"));
    Some(ListUpload {
        buffer,
        data: data as usize,
        size: make_size,
        shared,
    })
}

fn trim_list_uploads() {
    let dropped = {
        let mut pool = LIST_UPLOAD_POOL.lock().unwrap_or_else(|e| e.into_inner());
        pool.1 = 0;
        std::mem::take(&mut pool.0)
    };
    if !dropped.is_empty() {
        tracing::info!(
            buffers = dropped.len(),
            bytes = dropped.iter().map(|u| u.size).sum::<u64>(),
            "stage14 released idle list uploads"
        );
    }
    let bytes = dropped.iter().map(|u| u.size).sum();
    crate::idle_release::release(dropped, bytes);
}

fn give_list_uploads(uploads: Vec<ListUpload>) {
    if uploads.is_empty() {
        return;
    }
    let limit = if crate::residency::pressured() {
        list_upload_pool_pressured()
    } else {
        LIST_UPLOAD_POOL_LIMIT
    };
    let mut dropped = Vec::new();
    {
        let mut pool = LIST_UPLOAD_POOL.lock().unwrap_or_else(|e| e.into_inner());
        for u in uploads {
            if u.size <= LIST_UPLOAD_MAX_BUCKET
                && references(&u.buffer) == 1
                && pool.1.saturating_add(u.size) <= limit
            {
                pool.1 += u.size;
                pool.0.push(u);
            } else {
                dropped.push(u);
            }
        }
    }
    // Drop any excess or externally referenced buffers outside the pool mutex.
    drop(dropped);
}

/// What a list does on the CPU when it is submitted: copies between host
/// memory regions (title buffers, upload buffers and buffer copies), and
/// the upload buffers its GPU commands read, kept until the list is reset.
// An exact union of at most four disjoint intervals. When it fills, forget
// earlier proofs instead of inventing coverage across a hole. It is always
// safe to emit a redundant step; never safe to omit an unproven one.
#[derive(Default)]
struct RefreshCoverage {
    ranges: [(usize, usize); 4],
    used: usize,
}
impl RefreshCoverage {
    fn note(&mut self, from: usize, to: usize) -> bool {
        if from >= to {
            return false;
        }
        if self.ranges[..self.used]
            .iter()
            .any(|&(a, b)| a <= from && to <= b)
        {
            return true;
        }
        let (mut a, mut b) = (from, to);
        let mut first = 0;
        while first < self.used && self.ranges[first].1 < a {
            first += 1;
        }
        let mut last = first;
        while last < self.used && self.ranges[last].0 <= b {
            a = a.min(self.ranges[last].0);
            b = b.max(self.ranges[last].1);
            last += 1;
        }
        if first == last && self.used == self.ranges.len() {
            self.ranges[0] = (from, to);
            self.used = 1;
            return false;
        }
        self.ranges.copy_within(last..self.used, first + 1);
        self.ranges[first] = (a, b);
        self.used = self.used - (last - first) + 1;
        false
    }
}
fn refresh_coverage_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("VICTORY_REFRESH_COVERAGE"))
}
static REFRESH_COVERAGE: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

// Exact keys only. Every cached key was inserted into refreshed; collisions
// cause a normal set lookup, never an omitted refresh. Invalidate alongside
// the set on title_written. Not used with the stronger range-coverage path.
#[derive(Default)]
struct RecentRefresh([Option<(usize, usize, usize)>; 16]);
impl RecentRefresh {
    fn hit(&mut self, key: (usize, usize, usize)) -> bool {
        let slot = ((key.0 >> 4) ^ (key.1 >> 4) ^ key.2.rotate_right(4)) & 15;
        let hit = self.0[slot] == Some(key);
        self.0[slot] = Some(key);
        hit
    }
    fn clear(&mut self) {
        self.0.fill(None);
    }
}
fn recent_refresh_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("VICTORY_REFRESH_RECENT"))
}
static RECENT_REFRESH: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
#[cfg(test)]
#[test]
fn stage19_recent_refresh_never_invents_keys() {
    let mut recent = RecentRefresh::default();
    let mut seen = std::collections::HashSet::new();
    for n in 0usize..10000 {
        if n % 137 == 0 {
            recent.clear();
            seen.clear();
        }
        let key = (16 * (n % 7), 16 * (n % 11), n % 5);
        if recent.hit(key) {
            assert!(seen.contains(&key));
        }
        seen.insert(key);
    }
    recent.clear();
    assert!(!recent.hit((16, 32, 48)));
}

#[cfg(test)]
mod stage11_coverage_tests {
    use super::*;
    #[test]
    fn stage11_coverage_does_not_bridge_holes() {
        let mut c = RefreshCoverage::default();
        assert!(!c.note(0, 10));
        assert!(!c.note(20, 30));
        assert!(c.note(2, 6));
        assert!(!c.note(5, 25));
        assert!(c.note(0, 30));
        for a in [40, 60, 80, 100] {
            assert!(!c.note(a, a + 10));
        }
        assert!(!c.note(0, 30));
        assert!(c.note(101, 109));
    }
    #[test]
    fn stage11_coverage_matches_byte_oracle() {
        let mut seed = 51u64;
        let mut coverage = RefreshCoverage::default();
        let mut seen = [false; 128];
        for i in 0..100_000 {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
            let from = ((seed >> 32) as usize) % 120;
            let to = (from + 1 + (seed as usize & 15)).min(128);
            if i % 37 == 0 {
                coverage = RefreshCoverage::default();
                seen.fill(false);
            }
            if coverage.note(from, to) {
                assert!(seen[from..to].iter().all(|&v| v));
            }
            seen[from..to].fill(true);
        }
    }
}

#[derive(Default)]
struct Deferred {
    /// Destination, source, bytes.
    copies: Vec<Step>,
    uploads: Vec<ID3D12Resource>,
    /// Pooled per-copy upload buffers returned to [`LIST_UPLOAD_POOL`] when dropped.
    pooled_uploads: Vec<ListUpload>,
    /// Standalone upload footprints kept through this list's fence (movie planes).
    plane_uploads: Vec<(Chunk, u64)>,
    /// Title textures whose upload the list's prelude records if the check at
    /// submission finds it due (`crate::texture::prelude_uploads`).
    prelude_uploads: Vec<crate::texture::PreludeUpload>,
    /// The bytes of `uploads` (counted in [`ALIVE`] while they are held).
    upload_bytes: u64,
    /// Host objects the list's commands name (pipelines, root signatures,
    /// descriptor heaps): the title may release its objects before it
    /// submits the list.
    kept: Vec<windows::core::IUnknown>,
    /// The pipelines [`HostList::bind_pipeline`] kept, by address.
    bound: std::collections::HashSet<usize, std::hash::BuildHasherDefault<AddressHash>>,
    /// Buffer ranges refreshed since the last title copy (host copy,
    /// address, bytes): refreshing them again would find the same bytes.
    refreshed: std::collections::HashSet<
        (usize, usize, usize),
        std::hash::BuildHasherDefault<AddressHash>,
    >,
    // A bounded union of ranges actually emitted in the current consecutive
    // refresh run. No proof survives another kind of deferred step.
    refresh_coverage: ByCopy<RefreshCoverage>,
    refresh_coverage_stats: [u64; 2],
    recent_refresh: RecentRefresh,
    recent_refresh_stats: [u64; 2],
    // GPU writes omitted from the ordinary landing steps (e.g. WC_NO_BACK).
    // Forwarding cannot assume that missing landing records mean no writes.
    forward_unbacked: Vec<(usize, usize)>,
    forward_unknown: bool,
    has_gpu_placed: bool,
    // Native-list ordered writes: exact destinations and the live resources
    // they actually name. No address lookup may substitute another owner.
    ordered_placed: Vec<(usize, usize, std::sync::Arc<crate::shadow::Shadow>)>,
    ordered_constants: Vec<(ID3D12Resource, u64, bool)>,
    // Immutable arena snapshots, valid only within this recording.
    // Never transferred by reset_reusing, including replay/reset cycles.
    ordered_versions: buffer_versions::Ledger,
    ordered_filled: std::collections::HashMap<
        (usize, usize),
        (usize, u64),
        std::hash::BuildHasherDefault<AddressHash>,
    >,
    /// Ranges declared written by shaders since the list last wrote title
    /// memory (host copy, address, bytes): declaring them again would
    /// change nothing.
    gpu_written: std::collections::HashSet<
        (usize, usize, usize),
        std::hash::BuildHasherDefault<AddressHash>,
    >,
    /// Scratch memory [`HostList::fill_scratch`] fills since the list last
    /// wrote title memory (source, bytes): its host address.
    filled:
        std::collections::HashMap<(usize, usize), u64, std::hash::BuildHasherDefault<AddressHash>>,
    private_uploads: ByCopy<constant_fill::Upload>,
    /// Textures whose contents the list brings up to date.
    textures: std::collections::HashSet<usize, std::hash::BuildHasherDefault<AddressHash>>,
    /// Bottom-of-pipe writes, done once the list has run: address, what,
    /// bytes.
    writes: Vec<(usize, crate::queue::Written, usize)>,
    /// Textures read back (texture to buffer copies), done once the list
    /// has run: the host buffer the list copies the texels into, the title
    /// memory they go to, the bytes of a row, the rows, the title's row
    /// pitch.
    backs: Vec<linear_readback::Readback>,
    /// Title textures of the kinds copied back ([`crate::texback`]) that
    /// the list's shaders write, copied when the list closes.
    back_wanted: Vec<crate::texback::Target>,
    /// Those copies, whose texels go to title memory once the list has run.
    texture_backs: Vec<crate::texback::Back>,
    /// Whether the indirect-work budget is zeroed for this recording (a
    /// step on the CPU, or in the list for the card's copy).
    budget_zeroed: bool,
    /// The indirect scratch buffer (`HostList::indirect_args`, by its
    /// interface pointer) that a clamp in this recording left readable as
    /// indirect arguments; 0 if none. It stays readable until the next
    /// clamp into it ([`HostList::indirect_state`]).
    indirect_readable: usize,
}

fn stage25_reuse_books() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("VICTORY_STAGE25_REUSE_BOOKS"))
}

impl Deferred {
    /// Empty reusable storage only: no resource, proof or deferred step
    /// survives a reset. The old Deferred still owns its upload accounting
    /// and runs its normal Drop before replacement. Bound retained capacity
    /// per collection; do not retain unusually large loading recordings.
    fn reset_reusing(&mut self) {
        let mut old = std::mem::take(self);
        // Keep copies' release before pooled upload admission exactly as Drop.
        macro_rules! reuse {
            ($field:ident, $cap:expr) => {
                if old.$field.capacity() <= $cap {
                    old.$field.clear();
                    self.$field = std::mem::take(&mut old.$field);
                }
            };
        }
        reuse!(copies, 64);
        // Only collections containing plain CPU keys/values are moved.
        reuse!(bound, 64);
        reuse!(refreshed, 128);
        reuse!(gpu_written, 128);
        reuse!(filled, 64);
        reuse!(textures, 64);
        reuse!(ordered_filled, 32);
        reuse!(forward_unbacked, 32);
        // All COM/resource-bearing collections other than copies, counters,
        // cache proofs, flags, and ownership state are discarded by old's
        // normal destructor. No counter is transferred.
        drop(old);
    }

    /// Holds `buffer` (`size` bytes of upload memory) until the list is
    /// reset.
    fn hold_upload(&mut self, buffer: ID3D12Resource, size: u64) {
        ALIVE[6].fetch_add(1, Ordering::Relaxed);
        ALIVE[7].fetch_add(size, Ordering::Relaxed);
        self.upload_bytes += size;
        self.uploads.push(buffer);
    }

    /// Holds a pooled upload buffer until the list is reset and returns it to
    /// [`LIST_UPLOAD_POOL`] on drop.
    fn hold_pooled_upload(&mut self, upload: ListUpload) {
        ALIVE[6].fetch_add(1, Ordering::Relaxed);
        ALIVE[7].fetch_add(upload.size, Ordering::Relaxed);
        self.upload_bytes += upload.size;
        self.pooled_uploads.push(upload);
    }

    /// The steps recorded last write title memory: what was brought up to
    /// date before them is not any more.
    fn title_written(&mut self) {
        self.refreshed.clear();
        self.recent_refresh.clear();
        self.refresh_coverage.clear();
        self.gpu_written.clear();
        self.filled.clear();
        self.ordered_placed.clear();
        self.ordered_filled.clear();
        self.ordered_versions.clear();
    }

    fn placed_written(
        &mut self,
        dst: usize,
        len: usize,
        shadow: std::sync::Arc<crate::shadow::Shadow>,
    ) {
        if !place::ordered_on() {
            self.title_written();
            return;
        }
        let mut owners = std::mem::take(&mut self.ordered_placed);
        let mut versions = std::mem::take(&mut self.ordered_versions);
        self.title_written();
        let Some(end) = dst.checked_add(len) else {
            return;
        };
        // Latest producer wins. Partial overlaps are deliberately forgotten,
        // not combined into an invented ownership proof.
        owners.retain(|(a, b, _)| *b <= dst || end <= *a);
        if owners.len() >= 32 {
            owners.remove(0);
        }
        if place::stage34_native_versions() && !self.forward_unknown {
            if let Some(range) = buffer_versions::Range::new(shadow.id(), shadow.buffer.as_raw() as usize, dst, len) {
                versions.invalidate(range);
                self.ordered_versions = versions;
            }
        }
        owners.push((dst, end, shadow));
        self.ordered_placed = owners;
    }
}

#[cfg(test)]
#[test]
fn stage25_deferred_reuse_drops_steps_and_forgets_proofs() {
    let mut d = Deferred::default();
    let seen = std::sync::Arc::new(());
    let held = seen.clone();
    d.copies.push(Step::Run(Box::new(move || { let _ = &held; })));
    d.bound.insert(7);
    d.refreshed.insert((1, 2, 3));
    d.gpu_written.insert((4, 5, 6));
    d.recent_refresh.hit((1, 2, 3));
    d.forward_unknown = true;
    d.budget_zeroed = true;
    d.indirect_readable = 99;
    let cap = d.copies.capacity();
    d.reset_reusing();
    assert_eq!(std::sync::Arc::strong_count(&seen), 1);
    assert!(d.copies.is_empty() && d.bound.is_empty() && d.refreshed.is_empty() && d.gpu_written.is_empty());
    assert_eq!(d.copies.capacity(), cap);
    assert!(!d.recent_refresh.hit((1, 2, 3)));
    assert!(!d.forward_unknown && !d.budget_zeroed && d.indirect_readable == 0);
    d.copies.reserve(1024);
    d.reset_reusing();
    assert_eq!(d.copies.capacity(), 0);
}

impl Drop for Deferred {
    fn drop(&mut self) {
        // Drop `copies` first so a fill targeting a buffer
        // releases its local clones before `give_list_uploads` checks `references == 1`.
        self.copies.clear();
        let count = self.uploads.len() + self.pooled_uploads.len();
        give_chunks(std::mem::take(&mut self.plane_uploads));
        give_list_uploads(std::mem::take(&mut self.pooled_uploads));
        place::give_native(std::mem::take(&mut self.ordered_constants));
        ALIVE[6].fetch_sub(count as u64, Ordering::Relaxed);
        ALIVE[7].fetch_sub(self.upload_bytes, Ordering::Relaxed);
    }
}

/// Whether a queue's submissions go to the card without a wait for each
/// (`VICTORY_LATE_WAIT=1`; off by default, and off in the timing run, which
/// waits for every list on its own).
///
/// Every submission was prepared, sent, waited for and copied back before
/// the next one was looked at, so the card stood idle while we prepared
/// and we stood idle while it ran: in run 86 a frame of 446 ms is 134 ms of
/// preparing, 194 ms of waiting and 78 ms of copying back, one after the
/// other, on the one thread that submits.
///
/// With the switch a queue's submission is sent and joins a line of
/// "flights" ([`Flight`]); the thread goes on to the next one while the
/// card runs. The flights are settled together ([`Host::settle`]: one wait
/// for the card, what their shaders wrote copied back once per byte, then
/// their bottom-of-pipe writes and the fence signals behind them, in
/// order) at the next point where the title, or our own preparing, can
/// observe what they do. Those points, exactly:
///
/// 1. a synchronous submission of ours ([`Host::execute`]): a present, a
///    read-back or map of a texture, a clear or upload run at once;
/// 2. the next submission reads title memory that a flight's shaders may
///    write: a title buffer copy, a fill of upload memory, a texture's
///    memory, any step that runs code of ours on title memory
///    ([`late_blocked`]);
/// 3. the next submission refreshes a range of a host copy that a flight's
///    shaders may write, and the title wrote a page of it since it was last
///    copied ([`stale_under_flights`]): the refresh leaves such a range
///    alone until the flight's writes are back, as it always did within a
///    submission;
/// 4. a queue stands at a wait for a memory value that no flight's
///    bottom-of-pipe write is known to satisfy, at an address a flight may
///    write ([`late_met`]);
/// 5. the title blocks on a fence without an event;
/// 6. the card has run every flight (a thread of ours waits for that:
///    [`late_helper`]), or the flights hold [`late_most`] host lists.
///
/// What the title is told (bottom-of-pipe writes, fence values) is told
/// when the card has really run the work, later than before and never
/// earlier; a fence signalled on a queue while flights are in the air is
/// set behind them. A wait for a memory value that a flight's
/// bottom-of-pipe write satisfies counts as met: the waiting part goes to
/// the card behind that flight, which is the order the wait asks for.
///
/// What it assumes beyond today: memory the title rewrites between two of
/// its submissions, without waiting for the first, may be seen by the
/// first's shaders (as on the console, where the card reads title memory
/// when it runs, not when the list is submitted).
pub(crate) fn late() -> bool {
    late_stage() > 0
}

/// `VICTORY_LATE_WAIT`: 0 (off), 1, or 2 ([`late_exact`]).
fn late_stage() -> u8 {
    static STAGE: OnceLock<u8> = OnceLock::new();
    *STAGE.get_or_init(|| {
        #[cfg(feature = "diagnostics")]
        if timing() {
            return 0;
        }
        match std::env::var("VICTORY_LATE_WAIT").as_deref() {
            Ok("1") => 1,
            Ok("2") => 2,
            Ok("3") => 3,
            // The relay alone: on top of stage 3.
            Err(_) if crate::shadow::relay() => 3,
            _ => 0,
        }
    })
}

/// Stage 2 of [`late`] (`VICTORY_LATE_WAIT=2`): point 3 of its list is no
/// longer a point. Where the title wrote a page that lies in a range a
/// flight's shaders may write, the bytes the title changed are found (the
/// page as it is now against what the copy held when the flight was
/// prepared) and put into the copy, and only those: what the flight's
/// shaders write beside them stays (`Shadow::merge_under_writes`). The
/// flights are settled for it only where that cannot be done: memory that
/// is not write-watched, or a copy in the card's memory with more changed
/// runs than a submission should send up one by one.
///
/// In run 92 (stage 1) this point settled the flights five times a frame
/// of twelve, each time with the card's work still to wait for: 172 ms a
/// frame of waiting were left of 200.
///
/// What differs from settling first: a byte both the title and a flight's
/// shader wrote is the title's if the shader wrote it first, the shader's
/// if it wrote it afterwards; settled first it was always the shader's.
/// The title writing a byte a shader of its own is writing is a race on
/// the console too.
fn late_exact() -> bool {
    late_stage() > 1
}

/// Stage 3 of [`late`] (`VICTORY_LATE_WAIT=3`: stage 2, and the present is
/// no longer a point where flights are settled). The copy to the back
/// buffer is sent as a flight of its own (`Host::execute_own`, a list of
/// its own for each present in the air) and the swap chain is told to
/// present behind it; the queue's call returns, and the card finishes the
/// frame while the title records the next one. What the title is told
/// about the frame (bottom-of-pipe writes, fences) is told when the card
/// has run it, by the settling thread.
///
/// What is left out with it: the look whether the presented frame is black
/// (diagnostics; it reads the frame back at once). A frame that is saved
/// or listed is presented the old way. Once every second and a half a
/// submission settles the flights all the same, for the sweep that lets
/// idle host objects go (it needs nothing in the air).
pub(crate) fn late_free_present() -> bool {
    late_stage() > 2
}

/// The relay's first stage (`VICTORY_RELAY=1`; off by default; it turns
/// [`late`] on at stage 3 unless `VICTORY_LATE_WAIT` says another stage,
/// and is off with it, in the timing run and with kept snapshots).
///
/// With [`late`] alone every settle does three things on the thread that
/// holds the submission lock: it waits for everything in the air, copies
/// back with the card standing, and only then goes on preparing. The frame
/// stays a relay: the card works about 242 ms of it and one thread
/// prepares, waits and copies back for about 220.
///
/// With the switch a thread of its own ([`relay_worker`]) lands flights as
/// soon as the card has run them, in the order they were sent and without
/// the submission lock: it fetches and merges what their shaders wrote to
/// copies in the card's memory, compares and merges the other copies,
/// frees the flights' ranges, and then does their read-backs, their
/// bottom-of-pipe writes and the fence signals behind them, in the line's
/// order. The submitting thread meanwhile prepares and sends the next
/// submissions. [`Host::settle`] no longer settles anything: it waits until
/// that thread has landed everything in the air, at the same points as
/// before (the list in [`late`]), so whoever can observe title memory, a
/// fence or a present still does so only after the flights before it are
/// merged.
///
/// What makes that safe is in `crate::shadow::relay` (ranges counted per
/// flight; a merge that never stores into memory the card may be writing;
/// sends to card copies numbered) and here: flights land in the order of
/// [`LINE`] by one thread, so a later flight's results never reach title
/// memory before an earlier flight's; the compare on the card stores the
/// hash it made, so each flight's compare flags exactly what changed since
/// the compare before it, however late the pieces are fetched; the fetch
/// goes to the queue under [`QUEUE_ORDER`], which says which sends of
/// title bytes the card had received when it ran.
pub(crate) fn relay() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| late_stage() > 0 && crate::shadow::relay())
}

/// The relay's second stage (`VICTORY_RELAY=2`): a submission that reads
/// title memory a flight's shaders may write (a title buffer copy, a fill
/// of upload memory, a texture) waits only until the flights that declared
/// that memory have landed, not for everything in the air; and at
/// [`late_most`] lists in the air it waits until there are fewer. At `1`
/// both wait for everything.
fn relay_exact() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    // Stage 2 unless `VICTORY_RELAY=1` asks for the first one (the default
    // since the walls of the first room were found drawn in every run with
    // this set and in fewer than half without it).
    *ON.get_or_init(|| relay() && std::env::var_os("VICTORY_RELAY").is_none_or(|v| v == "2"))
}

/// Whether the pieces the relay fetches from the card's memory come over the
/// card's copy queue (`VICTORY_RELAY_COPY=1`) and not over the queue that
/// draws.
///
/// On the drawing queue a fetch runs behind whatever was sent meanwhile,
/// and with the relay that is most of a frame: the thread that lands flights
/// stood 48 ms of a 120 ms frame waiting for seven fetches of 94 MB in all,
/// a few milliseconds of copying, and everything that waits for a landing
/// (the title's fences, reads of memory flights may write) waited with it.
///
/// What changes: the fetch runs when its flights are done and beside later
/// submissions, so of the sends of title bytes it is only known to have run
/// behind those its own flights ran behind (`CardPlan::sent_as`). Bytes sent
/// later are left out of the merge (`Shadow::card_merge_relay`): they are
/// the title's, newer than what the flights wrote. A later flight's bytes
/// may be in what is fetched, as before.
fn relay_copy() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_RELAY_COPY").is_some_and(|v| v == "1"))
}

/// Told when something joins [`LINE`], for the thread that lands flights
/// ([`relay`]); [`LINE_MOVED`] stays the word for the thread that looks at
/// what queues hold.
static RELAY_MOVED: std::sync::Condvar = std::sync::Condvar::new();

/// Told when flights have landed ([`relay`]): who waits for that looks
/// again.
static LINE_LANDED: std::sync::Condvar = std::sync::Condvar::new();

/// With [`relay`], the order of what we put on the queue: the number of
/// sends of changed ranges to copies in the card's memory so far
/// (`Host::card_before`). Held from the taking of the ranges until their
/// list is on the queue, and while a fetch of pieces goes to the queue: a
/// fetch sent with the count at N ran behind sends 1..N and ahead of every
/// later one.
static QUEUE_ORDER: Mutex<u64> = Mutex::new(0);

/// Since the last frame-rate line, of the thread that lands flights
/// ([`relay`]): landings, flights landed, microseconds it waited for the
/// card with nothing to land, microseconds it waited for fetches of card
/// copies' pieces, microseconds of landing in all.
static RELAY_STATS: [std::sync::atomic::AtomicU64; 5] =
    [const { std::sync::atomic::AtomicU64::new(0) }; 5];

/// Of the line's things in order (a flight: the value signalled on the
/// host's fence behind it; a write or a signal behind a flight: `None`):
/// how many, from the front, can be landed when the card has reached
/// `completed`: everything ahead of the first flight it has not run. A
/// later flight never lands before an earlier one, and what follows a
/// flight (its bottom-of-pipe writes, signals) never before the flight.
fn landable(line: &[Option<u64>], completed: u64) -> usize {
    line.iter()
        .position(|f| f.is_some_and(|f| f > completed))
        .unwrap_or(line.len())
}

/// For one plan of copies in the card's memory, with [`relay`]: `flags`
/// holds, for every piece of every range of the plan, the copy, the
/// piece's number in the copy and whether the compare flagged it there (or
/// did not run). The pieces to fetch, under whichever range, in order: all
/// of them flagged under any. Two ranges of a plan may hold parts of the same
/// 64 KiB piece; the compare hashes the whole piece for each and stores
/// the hash, so the second of them may find it stored already and not
/// flag it.
fn flagged_pieces(flags: &[(usize, u32, bool)]) -> Vec<(usize, u32)> {
    let mut pieces: Vec<(usize, u32)> = flags.iter().filter(|f| f.2).map(|f| (f.0, f.1)).collect();
    pieces.sort_unstable();
    pieces.dedup();
    pieces
}

#[cfg(test)]
mod relay_tests {
    use super::{flagged_pieces, landable};

    /// Two flights and what follows each: nothing of the second lands
    /// before the card has run it, and nothing behind a flight lands
    /// before the flight.
    #[test]
    fn flights_land_in_the_order_they_were_sent() {
        // Flight (fence 5), its write, a signal, flight (fence 6), its write.
        let line = [Some(5), None, None, Some(6), None];
        assert_eq!(landable(&line, 4), 0);
        assert_eq!(landable(&line, 5), 3);
        assert_eq!(landable(&line, 6), 5);
        assert_eq!(landable(&line, u64::MAX), 5);
        // Signals with no flight ahead land at once; behind one they wait.
        assert_eq!(landable(&[None, None], 0), 2);
        assert_eq!(landable(&[None, Some(9), None], 8), 1);
        assert_eq!(landable(&[], 3), 0);
        // After the first three landed, the rest when its turn comes.
        assert_eq!(landable(&line[3..], 5), 0);
        assert_eq!(landable(&line[3..], 6), 2);
    }

    /// A piece flagged under one range of a plan is fetched under every
    /// range that holds a part of it; pieces of other copies are not.
    #[test]
    fn a_piece_flagged_under_one_range_is_fetched_under_all() {
        let (a, b) = (0x1000usize, 0x2000usize);
        // Copy a: piece 3 under two ranges, flagged under the first only;
        // piece 4 not flagged; copy b: piece 3 not flagged, piece 9 flagged.
        let flags = [
            (a, 3, true),
            (a, 4, false),
            (a, 3, false),
            (b, 3, false),
            (b, 9, true),
        ];
        let fetch = flagged_pieces(&flags);
        assert!(fetch.contains(&(a, 3)));
        assert!(!fetch.contains(&(a, 4)));
        assert!(!fetch.contains(&(b, 3)));
        assert!(fetch.contains(&(b, 9)));
        assert_eq!(fetch.len(), 2);
    }
}

/// The most host lists in the air before the flights are settled
/// (`VICTORY_LATE_WAIT_LISTS`, 256; `=128` is the value before: with the
/// relay it stopped the submitting thread twice a frame for 92-103 ms in
/// all while the card stood idle 64-113 ms a frame, runs 158, 159 and 162;
/// 32 settled the flights three times a
/// frame in run 92 and 64 still 1.3-1.7 times in run 99, with 12,919 tables
/// asked and none refused; watch "tables asked, N refused"): their dynamic
/// descriptor slots, upload
/// memory and scratch chunks are held until then, and a frame's lists held
/// all at once ran the slots out before (run 45).
fn late_most() -> usize {
    static MOST: OnceLock<usize> = OnceLock::new();
    *MOST.get_or_init(|| {
        std::env::var("VICTORY_LATE_WAIT_LISTS")
            .ok()
            .and_then(|v| v.trim().parse().ok())
            .unwrap_or(256)
            .max(1)
    })
}

/// Whether a submission with bottom-of-pipe writes may fly
/// (`VICTORY_LATE_WAIT_WRITES=0`: it is settled as soon as it is sent, so
/// the title is told at once, as before; for telling a title that polls
/// such a value from one that does not).
fn late_writes() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_LATE_WAIT_WRITES").is_none_or(|v| v != "0"))
}

/// Per host copy, the ranges a submission's shaders may write, as declared
/// (address, end).
type Declared = (std::sync::Arc<crate::shadow::Shadow>, Vec<(usize, usize)>);

/// What [`Host::submit`] hands back for a submission it sent and did not
/// wait for.
struct Sent {
    /// Its number among the submissions started.
    number: u64,
    card: Option<CardPlan>,
    back: Vec<Declared>,
    /// What was taken off it to be done on the card.
    own: Option<card_steps::Taken>,
    /// Guest bytes that become visible only when this flight's readbacks land.
    publication_ranges: Vec<(usize, usize)>,
    /// Its bottom-of-pipe writes.
    writes: Vec<(usize, crate::queue::Written, usize)>,
    /// Published ([`split_send`]): what the thread that sends it does.
    handoff: Option<Box<Handoff>>,
}

/// Whether the descriptor slots a published submission's steps on the card
/// fill ([`card_steps::Slots`]) are written by [`sender`], not by the line's
/// thread (opt-in with `VICTORY_OFF_LINE=1`, and only with [`split_send`];
/// unset: written on the line's thread, exactly as before; `VICTORY_AB` can
/// switch it in diagnostics builds).
///
/// Ported from Biskwit/VIctory-reloaded (commit 821867c, "perf(host): the
/// card steps' slots and list closes off the line", GPL-3.0-or-later), where
/// it is on by default with the split. Only its slots half is here: its
/// other half closed host lists when they are reset instead of when one is
/// taken for a title's list, and this tree already leaves those lists open
/// for the title's next reset (`HostList::leave_open`). Its diagnostics
/// count of slot records (`VICTORY_SLOT_ORDER_COUNT`) is left out too.
///
/// Why: there the line's thread was 37 of a 39 ms frame (split-now-tl-3),
/// 1.9 ms of it these slots (11,000 a frame, 7 ms on all threads), while the
/// sender was idle 30 ms; frames came out about 1.7 ms shorter
/// (split-now-off2-1..3, i9-12900K + RTX 4090).
///
/// The slots, published: the sender writes them after the submission's
/// heaps' records and before its lists go to the queue, in the order
/// submissions were published, as the slots that wait for textures.
/// - Nothing of the preparing reads host heap slots (what a draw reads
///   through a table it made itself, when recorded), so the next
///   submission's preparing does not wait for them.
/// - Records the title copied before the submission are made first, and
///   the slot after them, as the card's fill comes after them on the
///   console. (Before, the line's thread wrote the slot first and the
///   records' round after it.) In Biskwit's cell, no slot such a step fills
///   had its title record changed at all (counted, split-now-cnt-1): the
///   order changed nothing there.
/// - The title writes such a slot again only once the submission ran (its
///   fence), so no later record of its is written over.
/// - A slot two submissions fill is written in their order: both by the
///   sender, or the later one by the line's thread once every published
///   one was sent ([`wait_sent`]).
pub(crate) fn off_line() -> bool {
    crate::asked_for!("VICTORY_OFF_LINE") && split_send()
}

/// Whether a submission's preparing and its sending are done by two threads
/// in a row (opt-in with `VICTORY_SUBMIT_SPLIT=1`; unset or anything else:
/// one thread does both, exactly as before): the line's thread prepares the
/// next submission while [`sender`] sends this one. Only with the relay's
/// second stage, its fetches on the copy queue and the sends taken at
/// preparing (`relay_exact`, `relay_copy` = `VICTORY_RELAY_COPY=1`,
/// `send::own`); without any of those the switch does nothing. The copy
/// queue must really be there ([`Host::relay_copying`]): if the card gave
/// none, the fetches go to the drawing queue, and one of those takes every
/// flight in the line as given to the queue already (`line().target`,
/// [`QUEUE_ORDER`]), which a published one is not until it is sent.
///
/// Ported from Biskwit/VIctory-reloaded (commit d5bd9d8, "perf(host): prepare
/// a submission while one is sent", GPL-3.0-or-later), where it is on by
/// default; here it is off until measured on more machines. It was also
/// carried, off by default, in Keel62155/VIctoryUnified.
///
/// One thread did both, 45 of a 47 ms frame (timeline split-tl-1), some 7 ms
/// of it after the submission was prepared: the lists that send to copies
/// in the card's memory and the compare, the wait for the heaps' records,
/// the slots that wait for textures, the lists' sending. Nothing of the next
/// submission's preparing needs those.
///
/// The line's thread prepares as before, takes what goes up to copies in the
/// card's memory (`card_take`, numbered in the queue's order) and puts the
/// placed copies' bytes into their references. Then it *publishes* the
/// submission under the submission lock: its fence value, and its flight,
/// bottom-of-pipe writes and declared ranges in [`LINE`]; the rest goes to
/// [`SENDS`]. The sender takes them in that order, records what was taken
/// (`card_record`), gives the flight its compare plan, waits for the heaps'
/// records, sends the lists and signals the fence value.
///
/// What the next submission's preparing may assume of a published one:
/// - It is in the air. Whatever asks what flights write (the line's ranges,
///   the copies done on the card, bottom-of-pipe writes, `writes_pending`)
///   sees it, so the next one waits for it to land where it would have, or
///   has the card read behind it. Such a wait ends: the relay lands it once
///   the card reached its fence, and the sender needs nothing the waiter
///   holds (below).
/// - Its CPU work is done: title memory its steps wrote, its declared ranges
///   and snapshots, its bytes for copies in the card's memory (taken, so the
///   next one's refreshes of those CPU sides do not reach it), its placed
///   copies' references.
/// - Not done: nothing of it is on the queue, its compare plan is not made
///   (only [`Host::relay_land`] reads it, once the card ran it), its slots
///   that wait for textures are not made, nor (with [`off_line`]) the slots
///   its steps on the card fill.
///
/// Order: no submission of ours goes to the queue ahead of a published one.
/// Every other one (waited for, the present's copy) first waits, under the
/// submission lock, until every one published was sent ([`wait_sent`]), and
/// gets a higher fence value. The relay's fetches go to the copy queue and
/// know their order from their plans' numbers, not from the drawing queue.
///
/// Locks: the sender never takes the submission lock nor waits for the
/// line's thread, only for landings of flights it sent (`card_results_low`)
/// and for the heaps' records' thread. So a holder of the submission lock
/// may wait for published flights to land (a title's thread at a blocking
/// fence wait, a submission that is waited for, the line's thread).
///
/// A published submission is sent or the host fails: the sender alone takes
/// from [`SENDS`] and does every one; a failed send or signal, a lost card or
/// a panic on it is [`fail`], as on the one thread before.
fn split_send() -> bool {
    // With `VICTORY_AB` naming it (diagnostics builds) it goes on and off
    // while the title runs; a submission sent here first waits for those
    // published ([`wait_sent`]).
    // The copy queue is asked for last: only a run with the switch on makes
    // it here, before the first submission is published, and the answer
    // stays (the thread that lands flights takes the same one).
    !crate::heapfeed::restrict_submission() && !crate::wc65::native_on() && crate::asked_for!("VICTORY_SUBMIT_SPLIT")
        && relay_exact()
        && relay_copy()
        && send::own()
        && host_made().is_some_and(|host| host.relay_copying().is_some())
}

/// What [`Host::submit`] took for copies in the card's memory, for
/// [`Host::card_record`].
struct CardTake {
    declared: Vec<Declared>,
    looked: Vec<crate::picked::Range>,
    sent_as: u64,
    dirty: Vec<(std::sync::Arc<crate::shadow::Shadow>, Vec<(usize, usize)>)>,
    whole: Vec<std::sync::Arc<crate::shadow::Shadow>>,
    own: Option<send::Own>,
    descriptor_proof: bool,
}

/// A published submission ([`split_send`]), for [`sender`].
struct Handoff {
    /// Its number among the submissions started, and its fence value.
    number: u64,
    fence: u64,
    lists: Vec<Option<ID3D12CommandList>>,
    /// Preludes being recorded, and their places in `lists` ([`prelude_away`]).
    preludes: Vec<(usize, Recording)>,
    /// Where each run's lists begin in `lists`, and the runs at which
    /// another part begins.
    firsts: Vec<usize>,
    parts: Vec<usize>,
    take: Option<CardTake>,
    flown: bool,
    heaps: crate::descriptor::SyncedHeaps,
    /// The slots its steps on the card fill ([`off_line`]).
    slots: Option<card_steps::Slots>,
}

// SAFETY: D3D12 objects are free-threaded; a handoff is touched by the
// thread that publishes it and then by the sender alone.
unsafe impl Send for Handoff {}

/// With [`split_send`]: the submissions published and not taken by [`sender`]
/// yet, oldest first; how many were published, and how many sent.
static SENDS: Mutex<(std::collections::VecDeque<Box<Handoff>>, u64, u64)> =
    Mutex::new((std::collections::VecDeque::new(), 0, 0));
static SENDS_MOVED: std::sync::Condvar = std::sync::Condvar::new();

/// Since the last frame-rate line, of [`sender`]: submissions sent,
/// microseconds it worked, of them waiting for landings; microseconds other
/// submissions waited for it ([`wait_sent`]).
static SEND_STATS: [std::sync::atomic::AtomicU64; 4] =
    [const { std::sync::atomic::AtomicU64::new(0) }; 4];

/// A submission is published ([`split_send`]): the sender sends it.
fn publish(handoff: Box<Handoff>) {
    static STARTED: std::sync::Once = std::sync::Once::new();
    STARTED.call_once(|| {
        if let Err(e) = std::thread::Builder::new().name("victory-send".into()).spawn(sender) {
            fail(format_args!("no thread to send prepared submissions (VICTORY_SUBMIT_SPLIT): {e}"));
        }
        tracing::info!("submissions are sent by a thread of their own, the next one prepared meanwhile (VICTORY_SUBMIT_SPLIT)");
    });
    EVER_PUBLISHED.store(true, Ordering::Relaxed);
    let mut sends = SENDS.lock().unwrap_or_else(|e| e.into_inner());
    sends.0.push_back(handoff);
    sends.1 += 1;
    drop(sends);
    SENDS_MOVED.notify_all();
}

/// Whether anything was ever published ([`publish`]); until then
/// [`wait_sent`] has nothing to wait for and does not take [`SENDS`], so a run
/// without `VICTORY_SUBMIT_SPLIT` never touches it.
static EVER_PUBLISHED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Waits until [`sender`] has sent every submission published so far.
pub(crate) fn wait_sent() {
    // A present out on its own thread goes first (`VICTORY_PRESENT_ASIDE`).
    present_aside::wait();
    // (Set by the thread that publishes, under the submission lock, which
    // every caller of this holds: never missed by one that must wait.)
    if !EVER_PUBLISHED.load(Ordering::Relaxed) {
        return;
    }
    let mut sends = SENDS.lock().unwrap_or_else(|e| e.into_inner());
    if sends.1 == sends.2 {
        return;
    }
    let waiting = std::time::Instant::now();
    let _waiting = crate::timeline::span("waiting for published submissions to be sent");
    while sends.1 != sends.2 {
        sends = SENDS_MOVED.wait(sends).unwrap_or_else(|e| e.into_inner());
    }
    SEND_STATS[3].fetch_add(waiting.elapsed().as_micros() as u64, Ordering::Relaxed);
}

/// The thread that sends published submissions ([`split_send`]), in order.
fn sender() {
    use windows_sys::Win32::System::Threading::{
        GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_ABOVE_NORMAL,
    };
    // SAFETY: this thread's own priority.
    unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_ABOVE_NORMAL) };
    crate::cores::keep_on_fast_cores("victory-send");
    // It does work the line of the title's submissions waits for.
    crate::queue::no_drain_here();
    let Some(host) = host() else {
        return;
    };
    let ended = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        loop {
            let handoff = {
                let mut sends = SENDS.lock().unwrap_or_else(|e| e.into_inner());
                loop {
                    if let Some(handoff) = sends.0.pop_front() {
                        break handoff;
                    }
                    sends = SENDS_MOVED.wait(sends).unwrap_or_else(|e| e.into_inner());
                }
            };
            // Behind a present out on its own thread (`VICTORY_PRESENT_ASIDE`).
            present_aside::wait();
            host.send_published(*handoff);
            SENDS.lock().unwrap_or_else(|e| e.into_inner()).2 += 1;
            SENDS_MOVED.notify_all();
        }
    }));
    if ended.is_err() {
        // Nothing published would ever be sent, nor land.
        fail(format_args!(
            "the thread that sends prepared submissions panicked (VICTORY_SUBMIT_SPLIT)"
        ));
    }
}

/// A submission on the card that has not been waited for ([`late`]): its
/// host lists, taken from the title's (which it may reset meanwhile), and
/// what is to be done once it has run.
struct Flight {
    number: u64,
    /// The value signalled on the host's fence behind it.
    fence: u64,
    lists: Vec<crate::list::Detached>,
    order: Vec<usize>,
    card: Option<CardPlan>,
    back: Vec<Declared>,
    /// The list of ours that ran ahead of them ([`card_steps`]).
    own: Option<card_steps::Taken>,
    publication_ranges: Vec<(usize, usize)>,
}

/// One thing in the line of what waits for the card, in order.
#[allow(clippy::large_enum_variant)]
enum Late {
    Run(Flight),
    /// A bottom-of-pipe write of the flight before it: address, what, bytes.
    Write(usize, crate::queue::Written, usize),
    /// A fence (its address) signalled behind the flights before it.
    Signal(usize, u64),
}

struct Line {
    line: Vec<Late>,
    /// The title memory the flights' shaders and texture readbacks may write
    /// (address, end), in order and joined.
    written: Vec<(usize, usize)>,
    /// Readback bytes awaiting guest publication, including flights being landed.
    publications: Vec<(usize, usize)>,
    /// Host lists in the flights.
    lists: usize,
    /// The value signalled on the host's fence behind the last flight.
    target: u64,
    /// A settle has taken the line and is not done: a signal still goes
    /// behind it.
    settling: bool,
    /// Something was settled away from a queue's own calls: the helper
    /// thread looks at what queues hold.
    poke: bool,
    /// Host lists of settled flights, reset and given back outside the
    /// submission lock ([`land`]: a settle may run under a caller's own
    /// locks).
    landed: Vec<(Vec<crate::list::Detached>, Vec<usize>)>,
    /// With [`relay`]: the bottom-of-pipe writes of the flights being
    /// landed (taken out of `line`, not done yet), for [`late_met`].
    in_hand: Vec<(usize, crate::queue::Written, usize)>,
    /// With [`card_steps`]: what the flights being landed write.
    landing: Vec<card_steps::Writer>,
}

// SAFETY: D3D12 objects (free-threaded) and host lists nothing records
// into; touched under the lock.
unsafe impl Send for Line {}

static LINE: Mutex<Line> = Mutex::new(Line {
    line: Vec::new(),
    written: Vec::new(),
    publications: Vec::new(),
    lists: 0,
    target: 0,
    settling: false,
    poke: false,
    landed: Vec::new(),
    in_hand: Vec::new(),
    landing: Vec::new(),
});
/// Told when a flight joins [`LINE`] or it is poked.
static LINE_MOVED: std::sync::Condvar = std::sync::Condvar::new();

fn line() -> std::sync::MutexGuard<'static, Line> {
    LINE.lock().unwrap_or_else(|e| e.into_inner())
}

/// Why flights were settled ([`LATE_STATS`]' places from 2 on).
pub(crate) const WHY_SYNC: usize = 2;
const WHY_CARD_DONE: usize = 3;
const WHY_VALUE: usize = 4;
const WHY_STALE: usize = 5;
const WHY_READ: usize = 6;
const WHY_RUN: usize = 7;
const WHY_MOST: usize = 8;
const WHY_WRITES: usize = 9;
const WHY_FENCE: usize = 10;

/// Since the last frame-rate line: submissions sent without a wait;
/// settles; settles by reason ([`WHY_SYNC`]..); flights settled;
/// microseconds settles waited for the card; value waits met by a flight's
/// bottom-of-pipe write; fence signals set behind flights.
/// Then: the settles for title memory read, by what read it (a buffer
/// copy, a fill of upload memory, a texture).
static LATE_STATS: [std::sync::atomic::AtomicU64; 18] =
    [const { std::sync::atomic::AtomicU64::new(0) }; 18];

/// Since the last frame-rate line: the microseconds settles waited for the
/// card, by why they settled (the `WHY_` places).
static LATE_WAITED: [std::sync::atomic::AtomicU64; 11] =
    [const { std::sync::atomic::AtomicU64::new(0) }; 11];

/// Whether `[from, to)` touches one of `ranges` (in order, joined).
fn touches(ranges: &[(usize, usize)], from: usize, to: usize) -> bool {
    if from >= to {
        return false;
    }
    let at = ranges.partition_point(|r| r.1 <= from);
    ranges.get(at).is_some_and(|r| r.0 < to)
}

/// `ranges` with `more`, in order, joined where they overlap or touch.
fn join_ranges(ranges: &mut Vec<(usize, usize)>, more: impl IntoIterator<Item = (usize, usize)>) {
    ranges.extend(more.into_iter().filter(|r| r.0 < r.1));
    ranges.sort_unstable();
    let mut used = 0usize;
    for i in 0..ranges.len() {
        let (from, to) = ranges[i];
        if used != 0 && from <= ranges[used - 1].1 {
            ranges[used - 1].1 = ranges[used - 1].1.max(to);
        } else {
            ranges[used] = (from, to);
            used += 1;
        }
    }
    ranges.truncate(used);
}

/// Whether anything is in the air.
fn flying() -> bool {
    if !late() {
        return false;
    }
    let line = line();
    // (With the relay: also while flights are being landed.)
    line.settling || line.line.iter().any(|l| matches!(l, Late::Run(_)))
}

/// With flights in the air ([`late`]): why `runs` cannot be prepared
/// before they are settled, if so. Preparing reads title memory on the
/// CPU (the title's buffer copies, fills of upload memory, textures) and
/// runs steps of ours that may read or write it anywhere; what the
/// flights' shaders write is not there yet.
fn late_blocked(runs: &[&HostList]) -> Option<usize> {
    late_blocked_counted(runs, true)
}

static CARD_STEPS_RETRY_STATS: [std::sync::atomic::AtomicU64; 2] =
    [const { std::sync::atomic::AtomicU64::new(0) }; 2];

fn late_blocked_counted(runs: &[&HostList], count: bool) -> Option<usize> {
    let (written, copies) = {
        let line = line();
        if line.written.is_empty() {
            return None;
        }
        (line.written.clone(), card_steps::copies(&line))
    };
    blocked_by(&written, runs, count)
        .or_else(|| card_steps::copied_read(&copies, runs).then_some(WHY_READ))
}

/// Whether a small fill of upload memory, or copy of a title buffer, goes on without waiting for
/// flights when the title itself wrote the memory since they were given it
/// (`VICTORY_FILL_TITLE=1`; off by default).
///
/// The title's 174 MB heap is declared written as a whole (a root view has
/// no size), and the title keeps a ring of constants in it: one fill of 480
/// bytes a frame, at a new place each time, waited for every flight's
/// copy-back, some 30 ms of a 130 ms frame (run blame1: 38 of the 40 waits
/// named). The title writes those bytes just before the draw that reads
/// them, which takes the block's guard off ([`crate::watch::written_since_taken`]).
///
/// Or no shader's write went into that page in the last 600 frames
/// ([`crate::watch::landed_lately`]): the first alone left two thirds of
/// the wait, for constants at the end of a 64 KiB page that the title wrote
/// before the page was taken.
///
/// What can go wrong: a constant a flight's shader really writes, in a
/// block that the title (or an earlier flight's copy-back) also wrote, or
/// for the first time, is read as it was before that flight.
fn fill_is_titles(src: usize, len: usize) -> bool {
    const SMALL: usize = 64 << 10;
    static ON: OnceLock<bool> = OnceLock::new();
    let on = *ON.get_or_init(|| std::env::var_os("VICTORY_FILL_TITLE").is_some_and(|v| v == "1"));
    on && len <= SMALL
        && (crate::watch::written_since_taken(src, len)
            || !crate::watch::landed_lately(src, len, 600))
}

/// Diagnostics: the waits for flights, by what waited, why it was not done
/// on the card ([`card_steps`]), its bytes, and the declared write it lies
/// in (start, bytes).
#[cfg(feature = "diagnostics")]
type Blamed = (&'static str, &'static str, usize, usize, usize);
/// How often and how long, and the address the last one read.
#[cfg(feature = "diagnostics")]
static BLAME: Mutex<Option<std::collections::HashMap<Blamed, (u64, u64, usize)>>> =
    Mutex::new(None);
/// What the wait that comes next is for, and why not on the card.
#[cfg(feature = "diagnostics")]
static BLAMED: Mutex<(Option<(Blamed, usize)>, &'static str)> = Mutex::new((None, ""));

/// Diagnostics: shader writes declared over a megabyte or more: the range
/// (from, to) and what declares it ([`wide_write`]): how often, and its
/// shaders.
#[cfg(feature = "diagnostics")]
static WIDE_WRITES: Mutex<Option<std::collections::HashMap<(usize, usize, usize), (u64, String)>>> =
    Mutex::new(None);

/// Diagnostics: a draw or dispatch declares that it writes `len` bytes at
/// `address`, through a root view of `pipeline`, a view in a table (0) or a
/// raw address (1).
#[cfg(feature = "diagnostics")]
pub(crate) fn wide_write(address: u64, len: u64, pipeline: usize) {
    if len < 1 << 20 {
        return;
    }
    let mut all = WIDE_WRITES.lock().unwrap_or_else(|e| e.into_inner());
    let e = all
        .get_or_insert_with(Default::default)
        .entry((address as usize, (address + len) as usize, pipeline))
        .or_insert_with(|| {
            let shaders = match pipeline {
                0 => "a view in a table".into(),
                1 => "a raw address".into(),
                p => crate::pipeline::host_pipeline(p as crate::object::This).map_or_else(
                    String::new,
                    |p| {
                        p.stages
                            .iter()
                            .map(|s| s.shader.hash.to_string())
                            .collect::<Vec<_>>()
                            .join("+")
                    },
                ),
            };
            (0, shaders)
        });
    e.0 += 1;
}

#[cfg(feature = "diagnostics")]
fn blame(kind: &'static str, written: &[(usize, usize)], at: usize, len: usize) {
    let i = written.partition_point(|r| r.1 <= at);
    let (from, to) = written.get(i).copied().unwrap_or((0, 0));
    let mut blamed = BLAMED.lock().unwrap_or_else(|e| e.into_inner());
    let why = blamed.1;
    blamed.0 = Some(((kind, why, len, from, to - from), at));
}

/// Why [`card_steps`] left the submission to the wait that comes next.
#[cfg(feature = "diagnostics")]
fn refused(why: &'static str) {
    *BLAMED.lock().unwrap_or_else(|e| e.into_inner()) = (None, why);
}

/// The wait that comes next is for these ranges ([`stale_under_flights`]).
#[cfg(feature = "diagnostics")]
fn blame_stale(stale: &[(std::sync::Arc<crate::shadow::Shadow>, usize, usize)]) {
    if let Some((shadow, from, _)) = stale.first() {
        let (start, len) = shadow.span();
        let key = (
            "title memory changed under shader writes",
            crate::shadow::stale_why(),
            0,
            start as usize,
            len as usize,
        );
        BLAMED.lock().unwrap_or_else(|e| e.into_inner()).0 = Some((key, *from));
    }
}

/// The wait for what [`blame`] last named, or a wait of another reason than
/// title memory read, took `us`.
#[cfg(feature = "diagnostics")]
fn blamed(why: usize, us: u64) {
    let (named, refused) = std::mem::take(&mut *BLAMED.lock().unwrap_or_else(|e| e.into_inner()));
    let (key, at) = match (why, named) {
        (WHY_READ | WHY_STALE, Some(named)) => named,
        (WHY_READ, None) => (
            (
                "a host copy of what a copy done on the card wrote",
                refused,
                0,
                0,
                0,
            ),
            0,
        ),
        _ => {
            let kind = match why {
                WHY_SYNC => "a synchronous submission, a present or the sweep",
                WHY_VALUE => "a memory value",
                WHY_STALE => "title memory changed under shader writes",
                WHY_RUN => "a step of ours",
                WHY_MOST => "lists in the air",
                WHY_FENCE => "a blocking fence wait",
                _ => "another reason",
            };
            ((kind, "", 0, 0, 0), 0)
        }
    };
    let mut all = BLAME.lock().unwrap_or_else(|e| e.into_inner());
    let e = all
        .get_or_insert_with(Default::default)
        .entry(key)
        .or_default();
    *e = (e.0 + 1, e.1 + us, at);
}

/// For the frame-rate line: the five that waited longest.
#[cfg(feature = "diagnostics")]
fn log_blame(frames: f64) {
    let all = BLAME
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .take()
        .unwrap_or_default();
    let wide = WIDE_WRITES
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .take()
        .unwrap_or_default();
    let mut all: Vec<_> = all.into_iter().collect();
    all.sort_unstable_by_key(|(_, (_, us, _))| std::cmp::Reverse(*us));
    for ((kind, why, len, from, size), (n, us, at)) in all.into_iter().take(5) {
        // The passes that declare it written, the ones that do so most.
        let mut passes: std::collections::BTreeMap<&str, u64> = std::collections::BTreeMap::new();
        for ((a, b, _), (n, shaders)) in &wide {
            if *a < at + len && at < *b {
                *passes.entry(shaders).or_default() += n;
            }
        }
        let mut passes: Vec<(&str, u64)> = passes.into_iter().collect();
        passes.sort_unstable_by_key(|p| std::cmp::Reverse(p.1));
        let passes: Vec<String> = passes
            .into_iter()
            .take(5)
            .map(|(shaders, n)| format!("{shaders} {:.1}x", n as f64 / frames))
            .collect();
        tracing::info!(
            "waited for flights, per frame: {:.1} ms in {:.2} waits for {kind} +{len:#x} (last at {at:#x}), in shader writes declared \
             over {from:#x}+{size:#x} (declared per frame over a megabyte or more there, by shader: {}){}{why}",
            us as f64 / 1e3 / frames,
            n as f64 / frames,
            passes.join(", "),
            match (why.is_empty(), kind) {
                (true, _) => "",
                (_, "title memory changed under shader writes") => "; not put in under them: ",
                _ => "; not done on the card: ",
            },
        );
    }
}

/// Whether flights that write `written` stop a read of `len` bytes at `src`.
fn read_blocked(written: &[(usize, usize)], src: usize, len: usize) -> bool {
    touches(written, src, src + len) && !fill_is_titles(src, len)
}

/// Whether they stop a title buffer copy, and if so whether by its source.
fn copy_blocked(written: &[(usize, usize)], dst: usize, src: usize, len: usize) -> Option<bool> {
    let read = read_blocked(written, src, len);
    (read || touches(written, dst, dst + len)).then_some(read)
}

/// [`late_blocked`] against `written`, the title memory flights' shaders
/// may write (in order, joined); `count` whether the kind of read is
/// counted for the frame line.
fn blocked_by(written: &[(usize, usize)], runs: &[&HostList], count: bool) -> Option<usize> {
    if written.is_empty() {
        return None;
    }
    // Destinations of copies at their place, if a step reads them.
    let mut placed: Vec<(usize, usize)> = Vec::new();
    for list in runs {
        for step in &list.deferred().copies {
            match step {
                &Step::Copy(dst, src, len) => {
                    if let Some(_read) = copy_blocked(written, dst, src, len) {
                        if count {
                            LATE_STATS[15].fetch_add(1, Ordering::Relaxed);
                            #[cfg(feature = "diagnostics")]
                            if _read {
                                blame("a buffer copy's source", written, src, len);
                            } else {
                                blame("a buffer copy's destination", written, dst, len);
                            }
                        }
                        return Some(WHY_READ);
                    }
                }
                &Step::Fill(_, src, len) => {
                    if read_blocked(written, src, len) {
                        if count {
                            LATE_STATS[16].fetch_add(1, Ordering::Relaxed);
                            #[cfg(feature = "diagnostics")]
                            blame("a fill of upload memory", written, src, len);
                        }
                        return Some(WHY_READ);
                    }
                }
                Step::Texture(staging) => {
                    let (at, len) = staging.memory();
                    if touches(written, at, at + len) {
                        if count {
                            LATE_STATS[17].fetch_add(1, Ordering::Relaxed);
                            #[cfg(feature = "diagnostics")]
                            blame("a texture", written, at, len);
                        }
                        return Some(WHY_READ);
                    }
                }
                &Step::Plane((at, len), _) => {
                    if touches(written, at, at.saturating_add(len)) {
                        if count {
                            LATE_STATS[17].fetch_add(1, Ordering::Relaxed);
                            #[cfg(feature = "diagnostics")]
                            blame("a movie plane", written, at, len);
                        }
                        return Some(WHY_READ);
                    }
                }
                Step::Run(_) => return Some(WHY_RUN),
                Step::Placed(p) => match p.waits(written) {
                    place::Waits::No => {}
                    place::Waits::ForReaders => placed.push((p.dst, p.dst + p.len)),
                    place::Waits::Yes => {
                        if count {
                            LATE_STATS[15].fetch_add(1, Ordering::Relaxed);
                            #[cfg(feature = "diagnostics")]
                            blame("a buffer copy at its place", written, p.src, p.len);
                        }
                        return Some(WHY_READ);
                    }
                },
                Step::Refresh(..) | Step::GpuWrite(..) | Step::Host(..) => {}
            }
        }
    }
    (!placed.is_empty() && place::read_by(runs, placed)).then_some(WHY_READ)
}

/// With flights in the air, after the submission's write-watch asking:
/// whether `runs` refresh a range of a host copy that a flight's shaders
/// may write and that the title wrote since it was last copied. The
/// refresh leaves ranges shaders are writing alone (`Shadow::update`), so
/// the title's bytes there would reach the card a submission late.
fn stale_under_flights(
    runs: &[&HostList],
) -> Vec<(std::sync::Arc<crate::shadow::Shadow>, usize, usize)> {
    use std::sync::Arc;
    // Per copy, the span of what is refreshed (a flush brings that much
    // up to date at most).
    let mut spans: Vec<(Arc<crate::shadow::Shadow>, usize, usize)> = Vec::new();
    // Where each copy is in it, if shaders may be writing it (none begins to
    // while this runs): a frame has 20,000 refreshes of some 4,500 copies.
    let mut places: ByCopy<Option<usize>> = ByCopy::default();
    for list in runs {
        for step in &list.deferred().copies {
            if let Step::Refresh(shadow, address, len) = step {
                let place = places
                    .entry(Arc::as_ptr(shadow) as usize)
                    .or_insert_with(|| {
                        shadow.writes_pending().then(|| {
                            spans.push((shadow.clone(), *address, *address + *len));
                            spans.len() - 1
                        })
                    });
                if let Some(i) = *place {
                    let s = &mut spans[i];
                    (s.1, s.2) = (s.1.min(*address), s.2.max(*address + *len));
                }
            }
        }
    }
    stale_of(spans)
}

/// Of `spans` (a copy shaders may be writing, and the span of what a
/// submission refreshes of it), those [`stale_under_flights`] answers.
fn stale_of(
    mut spans: Vec<(std::sync::Arc<crate::shadow::Shadow>, usize, usize)>,
) -> Vec<(std::sync::Arc<crate::shadow::Shadow>, usize, usize)> {
    if late_exact() {
        // The title's bytes are put in beside the flights' writes; a
        // settle is still due where that could not be done. At most this
        // many changed runs go up to copies in the card's memory, each a
        // copy of its own there. With [`card_steps`] the pages of the
        // title's ring of constants come here too, which were waited for
        // before: hundreds of short runs each, at about 1.5 us a run.
        let mut runs_left = if card_steps::stage() > 0 { 4096 } else { 512 };
        spans.retain(|(shadow, from, to)| {
            shadow.merge_under_writes(*from, *to - *from, &mut runs_left)
        });
        return spans;
    }
    spans.retain(|(shadow, from, to)| shadow.stale_under_writes(*from, *to - *from));
    spans
}

/// How many parts of submissions, and lists, the line's thread gives to the
/// host as one (`VICTORY_JOIN_PARTS=<n>`; off by default, 1; `VICTORY_JOIN_LISTS`,
/// 48).
///
/// The idea is fxceless/victory-fork's, commit 39731795 (GPL-3.0-or-later, as
/// this): the title's lists wait for memory values, which cuts a frame into
/// some 29 parts, each prepared on its own: the write watch asked, the heaps'
/// records, the title's bytes under the flights' writes, a list that sends
/// what changed and one that compares. (Run submit-1, the dorm, 12 of 28 parts
/// joined, eight at most: the thread works 51.4 ms a frame instead of 54.8, the
/// frame is 0.6 to 3 ms shorter.) What differs here: the parts are taken
/// off one queue's entries of the line (`crate::queue`), still go to the queue
/// in calls of their own, and everything they refresh is brought up to date in
/// front of the first ([`refresh_front`], without which a later part's title
/// bytes under an earlier part's declared writes would go missing).
pub(crate) fn joins() -> (usize, usize) {
    if ahead_of_writes() {
        joins_asked()
    } else {
        (1, 1)
    }
}

fn joins_asked() -> (usize, usize) {
    static MOST: OnceLock<(usize, usize)> = OnceLock::new();
    let of = |name: &str| {
        std::env::var(name)
            .ok()
            .and_then(|v| v.trim().parse::<usize>().ok())
    };
    let (parts, lists) = *MOST.get_or_init(|| {
        let parts = of("VICTORY_JOIN_PARTS").unwrap_or(1).max(1);
        let lists = of("VICTORY_JOIN_LISTS").unwrap_or(48).max(1);
        let (parts, lists) = if hash_join_on() && parts > 1 {
            (
                of("VICTORY_HASH_JOIN_PARTS")
                    .unwrap_or(parts.max(16))
                    .clamp(2, 32),
                of("VICTORY_HASH_JOIN_LISTS")
                    .unwrap_or(lists.max(96))
                    .clamp(2, 128),
            )
        } else {
            (parts, lists)
        };
        tracing::info!(
            parts,
            lists,
            "stage18 effective submission join limits (when ahead-of-writes is active)"
        );
        (parts, lists)
    });
    #[cfg(feature = "diagnostics")]
    if let Some(on) = crate::ab::pick("VICTORY_JOIN_PARTS") {
        return (if on { 8 } else { 1 }, lists);
    }
    (parts, lists)
}

fn hash_join_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("VICTORY_HASH_JOIN"))
}
static HASH_JOIN_COUNTS: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

// Separate from the historical counters, which omit early Copy/Run refusals.
#[derive(Clone, Copy)]
pub(crate) enum HashJoinEvent {
    PartLimit, ListLimit, CopyOrRun, Dependency, ValueWait, FenceWait, Boundary,
    Accepted, HotAccepted, HotNoOverlap, HotAttempted,
}
const JOIN_EVENTS: usize = HashJoinEvent::HotAttempted as usize + 1;
#[repr(align(64))]
struct JoinCounts([AtomicU64; JOIN_EVENTS]);
static JOIN_COUNTS: [JoinCounts; 16] =
    [const { JoinCounts([const { AtomicU64::new(0) }; JOIN_EVENTS]) }; 16];
thread_local! {
    static JOIN_SHARD: usize = {
        static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        NEXT.fetch_add(1, Ordering::Relaxed) % JOIN_COUNTS.len()
    };
}
fn hash_join_stats() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| hash_coverage::on() || crate::switch::on("VICTORY_HASH_JOIN_STATS"))
}
pub(crate) fn note_hash_join(event: HashJoinEvent) {
    if hash_join_stats() {
        JOIN_COUNTS[JOIN_SHARD.with(|s| *s)].0[event as usize].fetch_add(1, Ordering::Relaxed);
    }
}
fn log_hash_join_events() {
    if !hash_join_stats() { return; }
    let mut counts = [0; JOIN_EVENTS];
    for shard in &JOIN_COUNTS {
        for (total, counter) in counts.iter_mut().zip(&shard.0) {
            *total += counter.swap(0, Ordering::Relaxed);
        }
    }
    let [part_limit, list_limit, copy_or_run, dependency, value_wait, fence_wait,
        boundary, accepted, hot_accepted, hot_no_overlap, hot_attempted] = counts;
    tracing::info!(part_limit, list_limit, copy_or_run, dependency, value_wait, fence_wait,
        boundary, accepted, hot_attempted, hot_accepted, hot_no_overlap, "stage22b hash join outcomes");
}

pub(crate) fn hot_hash_join() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = crate::switch::on("VICTORY_HASH_JOIN_HOT") && incremental_hash_join();
        if on {
            tracing::info!(parts = 32, lists = 128, overlap_mib = 16, "stage22b hot hash join extension active");
        }
        on
    })
}

// This is a profitability hint ONLY. It does not prove independence:
// joinable_ranges must still accept every candidate. `written` is the
// existing sorted union of title addresses, not an ownership proof.
fn hot_overlap(written: &[(usize, usize)], from: usize, to: usize) -> bool {
    const MIN_OVERLAP: usize = 16 << 20;
    if to.saturating_sub(from) < MIN_OVERLAP { return false; }
    let i = written.partition_point(|r| r.1 <= from);
    written[i..].iter().take_while(|r| r.0 < to).any(|&(a, b)|
        b.min(to).saturating_sub(a.max(from)) >= MIN_OVERLAP)
}
pub(crate) fn hot_hash_join_overlap(written: &[(usize, usize)], next: &[&HostList]) -> bool {
    next.iter().any(|l| l.deferred().copies.iter().any(|s| {
        if let Step::GpuWrite(shadow, at, len) = s {
            shadow.carded() && shadow.span().1 >= 64 << 20 && hot_overlap(written, *at, at.saturating_add(*len))
        } else { false }
    }))
}

#[cfg(test)]
#[test]
fn stage22b_hot_overlap_is_half_open_and_bounded() {
    let m = 1usize << 20;
    let ranges = [(0, 32*m), (64*m, 96*m)];
    assert!(!hot_overlap(&ranges, 32*m, 64*m));
    assert!(!hot_overlap(&ranges, 16*m+1, 64*m));
    assert!(hot_overlap(&ranges, 16*m, 32*m));
    assert!(hot_overlap(&ranges, 80*m, 112*m));
    assert!(!hot_overlap(&ranges, 80*m, 80*m));
    assert!(!hot_overlap(&[], 0, usize::MAX));
}

static HASH_PRODUCER_COUNTS: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];
fn hash_producers_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("VICTORY_HASH_PRODUCERS"))
}
pub(crate) fn hash_producer(len: u64, root: bool) {
    if len < 64 << 20 || !hash_producers_on() {
        return;
    }
    let i = if root { 0 } else { 2 };
    HASH_PRODUCER_COUNTS[i].fetch_add(1, Ordering::Relaxed);
    HASH_PRODUCER_COUNTS[i + 1].fetch_add(len, Ordering::Relaxed);
}
fn log_hash_join(frames: f64) {
    log_hash_join_events();
    if hash_join_on() {
        let [checks, accepted] = HASH_JOIN_COUNTS
            .each_ref()
            .map(|n| n.swap(0, Ordering::Relaxed));
        tracing::info!(checks, accepted, "stage17 hash join checks");
        if incremental_hash_join() {
            tracing::info!(
                reused = JOIN_REUSED.swap(0, Ordering::Relaxed),
                "stage18 cached join unions"
            );
        }
    }
    if hash_producers_on() {
        let [root, root_bytes, table, table_bytes] = HASH_PRODUCER_COUNTS
            .each_ref()
            .map(|n| n.swap(0, Ordering::Relaxed));
        tracing::info!(
            root,
            table,
            root_mib_per_frame = root_bytes as f64 / 1048576.0 / frames,
            table_mib_per_frame = table_bytes as f64 / 1048576.0 / frames,
            "stage17 large UAV declarations"
        );
    }
}

/// Whether the part `next` can be prepared together with `ahead`, which goes
/// before it and has not been sent: nothing done on the CPU for it reads what
/// those give their shaders, write back or write when they are done, and it
/// changes no title memory that they read ([`Step::Copy`], [`Step::Run`]).
pub(crate) fn joinable<'a>(ahead: impl Iterator<Item = &'a HostList>, next: &[&HostList]) -> bool {
    if contains_copy_or_run(next) {
        note_hash_join(HashJoinEvent::CopyOrRun);
        return false;
    }
    if hash_join_on() {
        let ranges = join_write_ranges(ahead);
        return joinable_after_copy_check(&ranges.written, next) && !linear_readback::conflicts(&ranges.publications, next);
    }
    let ahead: Vec<&HostList> = ahead.collect();
    let mut written: Vec<(usize, usize)> = declared_writes(&ahead)
        .into_iter()
        .flat_map(|(_, ranges)| ranges)
        .collect();
    let mut publications = Vec::new();
    for list in &ahead {
        let deferred = list.deferred();
        written.extend(
            deferred
                .writes
                .iter()
                .map(|&(at, _, bytes)| (at, at + bytes)),
        );
        publications.extend(deferred.publication_ranges());
    }
    let mut joined = Vec::new();
    join_ranges(&mut publications, []);
    join_ranges(&mut joined, written.into_iter().chain(publications.iter().copied()));
    let ok = !linear_readback::conflicts(&publications, next) && blocked_by(&joined, next, false).is_none();
    if !ok { note_hash_join(HashJoinEvent::Dependency); }
    ok
}

fn list_write_ranges(d: &Deferred) -> impl Iterator<Item = (usize, usize)> + '_ {
    d.copies.iter().filter_map(|step| match step {
        Step::GpuWrite(_, at, len) => Some((*at, at.saturating_add(*len))),
        _ => None,
    }).chain(d.writes.iter().map(|&(at, _, n)| (at, at.saturating_add(n))))

}

/// Declared shader writes have heuristic admission rules. Explicit readback
/// publications always constrain overlapping CPU preparation.
#[derive(Default)]
pub(crate) struct JoinWrites {
    pub(crate) written: Vec<(usize, usize)>,
    publications: Vec<(usize, usize)>,
}

/// An owned union of recorded writes, kept only in the queue's pending Job.
pub(crate) fn join_write_ranges<'a>(
    lists: impl Iterator<Item = &'a HostList>,
) -> JoinWrites {
    let mut joined = JoinWrites::default();
    extend_join_writes(&mut joined, lists);
    joined
}

// Only the scheduler's address union is deduplicated here. Each original
// write still reaches submission and memory-coherence processing.
pub(crate) fn extend_join_writes<'a>(ranges: &mut JoinWrites, lists: impl Iterator<Item = &'a HostList>) {
    let mut new = std::collections::HashSet::<_, std::hash::BuildHasherDefault<AddressHash>>::default();
    for list in lists {
        let d = list.deferred();
        new.extend(list_write_ranges(&d).filter(|&(lo, hi)| adds_write_range(&ranges.written, lo, hi)));
        if !d.backs.is_empty() || !d.texture_backs.is_empty() {
            join_ranges(&mut ranges.publications, d.publication_ranges());
            new.extend(d.publication_ranges());
        }
    }
    if !new.is_empty() {
        join_ranges(&mut ranges.written, new);
    }
}
fn adds_write_range(written: &[(usize, usize)], start: usize, end: usize) -> bool {
    if start >= end { return false; }
    let at = written.partition_point(|r| r.1 <= start);
    !written.get(at).is_some_and(|&(lo, hi)| lo <= start && hi >= end)
}

#[cfg(test)]
#[test]
fn stage23_cached_writes_match_full_union() {
    for &(base, len) in &[(0, 16), (usize::MAX - 16, 16)] {
        let old = [(base + 2, base + 5), (base + 8, base + 13)];
        for lo in 0..=len {
            for hi in 0..=len {
                let range = (base + lo, base + hi);
                let mut expected = old.to_vec();
                join_ranges(&mut expected, [range]);
                assert_eq!(adds_write_range(&old, range.0, range.1), expected != old);
            }
        }
    }
}
fn contains_copy_or_run(next: &[&HostList]) -> bool {
    next.iter().any(|l| {
        l.deferred()
            .copies
            .iter()
            .any(|s| matches!(s, Step::Copy(..) | Step::Run(_)))
    })
}
pub(crate) fn joinable_ranges(ranges: &JoinWrites, next: &[&HostList]) -> bool {
    if contains_copy_or_run(next) {
        note_hash_join(HashJoinEvent::CopyOrRun);
        return false;
    }
    !linear_readback::conflicts(&ranges.publications, next) && joinable_after_copy_check(&ranges.written, next)
}
fn joinable_after_copy_check(written: &[(usize, usize)], next: &[&HostList]) -> bool {
    let ok = blocked_by(written, next, false).is_none();
    HASH_JOIN_COUNTS[0].fetch_add(1, Ordering::Relaxed);
    if ok {
        HASH_JOIN_COUNTS[1].fetch_add(1, Ordering::Relaxed);
    } else {
        note_hash_join(HashJoinEvent::Dependency);
    }
    ok
}
pub(crate) fn incremental_hash_join() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    hash_join_on() && *ON.get_or_init(|| crate::switch::on("VICTORY_HASH_JOIN_INCREMENTAL"))
}
static JOIN_REUSED: AtomicU64 = AtomicU64::new(0);
pub(crate) fn note_join_reused() {
    JOIN_REUSED.fetch_add(1, Ordering::Relaxed);
}

/// Whether a bottom-of-pipe write of `list` meets `wait`.
pub(crate) fn will_meet(list: &HostList, wait: &crate::list::ValueWait) -> bool {
    let (address, bytes) = wait.place();
    // The last write there says.
    let deferred = list.deferred();
    let last = deferred
        .writes
        .iter()
        .rev()
        .find(|(at, _, n)| *at < address + bytes && address < *at + *n);
    matches!(last, Some((at, crate::queue::Written::Value(v), n)) if *at == address && *n >= bytes && wait.holds_for(*v))
}

/// Lists and the order they run in.
type Run<T> = (Vec<T>, Vec<usize>);

/// `order`'s first `cut` places and the rest, each with the lists they name;
/// as it was if a list is named on both sides.
fn split<T>(lists: Vec<T>, order: Vec<usize>, cut: usize) -> Result<[Run<T>; 2], Run<T>> {
    let (first, second) = order.split_at(cut);
    if first.is_empty() || second.is_empty() || first.iter().any(|i| second.contains(i)) {
        return Err((lists, order));
    }
    let behind: Vec<bool> = (0..lists.len()).map(|i| second.contains(&i)).collect();
    let place = |i: usize| behind[..i].iter().filter(|&&b| b == behind[i]).count();
    let orders = [first, second].map(|half| half.iter().map(|&i| place(i)).collect::<Vec<_>>());
    let mut halves: [Vec<T>; 2] = [Vec::new(), Vec::new()];
    for (list, behind) in lists.into_iter().zip(&behind) {
        halves[usize::from(*behind)].push(list);
    }
    let [a, b] = halves;
    let [x, y] = orders;
    Ok([(a, x), (b, y)])
}

/// A fence signal on a queue ([`late`]): goes behind the flights in the
/// air, if there are any, and is set when they are settled. Whether it
/// did; if not the caller sets the fence now.
pub(crate) fn late_signal(fence: usize, value: u64) -> bool {
    if !late() {
        return false;
    }
    let mut line = line();
    if line.line.is_empty() && !line.settling {
        return false;
    }
    line.line.push(Late::Signal(fence, value));
    LATE_STATS[14].fetch_add(1, Ordering::Relaxed);
    drop(line);
    // A signal alone (behind a settle under way) has no flight to wake
    // the helper thread for it.
    LINE_MOVED.notify_one();
    RELAY_MOVED.notify_one();
    true
}

/// A queue stands at `wait`, which memory does not meet now ([`late`]):
/// whether it is met once the flights in the air have run. A flight's
/// bottom-of-pipe write of a value that meets it says yes without a wait
/// for the card: the part behind the wait goes to the card behind that
/// flight, which is the order the wait asks for. If the flights may write
/// the value in a way not known here (shaders, a timestamp, another
/// width), they are settled and memory is asked again.
pub(crate) fn late_met(wait: &crate::list::ValueWait) -> bool {
    if let Some(met) = late_met_known(wait) {
        return met;
    }
    settle_now(WHY_VALUE);
    wait.met()
}

/// [`late_met`] without a wait for the card; `None`: it has to be waited for.
pub(crate) fn late_met_known(wait: &crate::list::ValueWait) -> Option<bool> {
    let (address, bytes) = wait.place();
    {
        let line = line();
        if linear_readback::value_pending(&line.publications, address, bytes) { return None; }
        if line.line.is_empty() && line.in_hand.is_empty() && line.written.is_empty() {
            return Some(false);
        }
        let mut unsure = touches(&line.written, address, address + bytes);
        // (With the relay: first the writes of flights being landed.)
        let writes = line
            .in_hand
            .iter()
            .map(|(at, what, n)| (at, what, n))
            .chain(line.line.iter().filter_map(|item| match item {
                Late::Write(at, what, n) => Some((at, what, n)),
                _ => None,
            }));
        for (at, what, n) in writes {
            if *at >= address + bytes || address >= *at + *n {
                continue;
            }
            match what {
                crate::queue::Written::Value(v) if *at == address && *n >= bytes => {
                    if wait.holds_for(*v) {
                        LATE_STATS[13].fetch_add(1, Ordering::Relaxed);
                        return Some(true);
                    }
                }
                _ => unsure = true,
            }
        }
        if !unsure {
            return Some(false);
        }
    }
    None
}

/// The number of the flight in the air whose bottom-of-pipe write meets
/// `wait` ([`late_met_known`]), for `two_queues`: the part behind the wait
/// goes to the card behind that flight, on the one queue; on a queue of its
/// own it would have to wait for it. `None`: memory meets it now, the
/// flight is being landed (the card has run it), or no flight's write does.
pub(crate) fn late_met_by(wait: &crate::list::ValueWait) -> Option<u64> {
    if !late() || wait.met() {
        return None;
    }
    let (address, bytes) = wait.place();
    let line = line();
    let mut flight = None;
    for item in &line.line {
        match item {
            Late::Run(f) => flight = Some(f.number),
            Late::Write(at, crate::queue::Written::Value(v), n)
                if *at == address && *n >= bytes && wait.holds_for(*v) =>
            {
                return flight;
            }
            _ => {}
        }
    }
    None
}

/// Tiles were mapped on `queue`: counted for `two_queues` if it is the
/// host's direct queue.
pub(crate) fn tiles_mapped_on(queue: &ID3D12CommandQueue) {
    if two_queues::on() && host().is_some_and(|h| h.queue.as_raw() == queue.as_raw()) {
        two_queues::tiles_mapped();
    }
}

/// Settles the flights in the air, if any ([`Host::settle`]), for reason
/// `why` (one of the `WHY_` places). Not from inside a submission.
pub(crate) fn settle_now(why: usize) {
    if !late() {
        return;
    }
    let Some(host) = host() else {
        return;
    };
    let mut submitted = host.submitted.lock().unwrap_or_else(|e| e.into_inner());
    host.settle(&mut submitted, why);
}

/// [`settle_now`] at a present, and for a fence the title blocks on.
pub(crate) fn settle_for_present() {
    settle_now(WHY_SYNC);
}
pub(crate) fn settle_for_fence() {
    settle_now(WHY_FENCE);
}

/// Resets the host lists of settled flights and keeps them for reuse, as
/// a queue does for the lists it ran (`crate::list::recycle`).
fn land() {
    let landed: Vec<_> = {
        let mut line = line();
        let n = line.landed.len().saturating_sub(bury_lag() as usize);
        line.landed.drain(..n).collect()
    };
    retirement::timed(retirement::RECYCLE, || {
        for (lists, order) in landed {
            crate::list::recycle(lists, &order);
        }
    });
}

/// Trim cold objects on the helper, not the relay. Prelude objects have
/// no idle-age tracking yet, so leave their existing bounded pool alone.
fn stage24_trim_retirement_pools() {
    if !crate::list::stage24_idle_pressure() { return; }
    static LAST: AtomicU64 = AtomicU64::new(0);
    let now = coarse_ms();
    if LAST.fetch_update(Ordering::Relaxed, Ordering::Relaxed, |last| {
        (now.saturating_sub(last) >= 1000).then_some(now)
    }).is_err() { return; }
    crate::list::stage24_trim_idle();
}

/// The thread that settles the flights once the card has run them all
/// ([`late`]): without it a bottom-of-pipe write would reach the title only
/// at the next call that settles, and a title thread that polls such a
/// value while the submitting thread waits for that thread would never
/// see it.
fn late_helper() {
    crate::cores::keep_on_fast_cores("victory-late-wait");
    let Some(host) = host() else {
        return;
    };
    // SAFETY: a plain event of our own.
    let Ok(event) = (unsafe { CreateEventW(None, false, false, None) }) else {
        tracing::warn!("no event for the thread that settles submissions sent ahead");
        return;
    };
    loop {
        let target = {
            let mut line = line();
            loop {
                if line.poke {
                    line.poke = false;
                    break None;
                }
                // (With the relay the flights are another thread's.)
                if !relay() && !line.line.is_empty() && !line.settling {
                    break Some(line.target);
                }
                line = LINE_MOVED.wait(line).unwrap_or_else(|e| e.into_inner());
            }
        };
        let Some(target) = target else {
            let mut helping = crate::timeline::span("helper: landed lists reset and given back");
            land();
            stage24_trim_retirement_pools();
            helping.next("helper: looking at what queues hold");
            crate::queue::release_held(false);
            continue;
        };
        // The card first, without the submission lock: the submitting
        // thread prepares and sends meanwhile.
        // SAFETY: our fence and event.
        unsafe {
            if host.fence.SetEventOnCompletion(target, event).is_ok() {
                #[cfg(feature = "diagnostics")]
                let _card = crate::timeline::card_wait(Some(target));
                WaitForSingleObject(event, INFINITE);
            }
        }
        {
            let mut submitted = host.submitted.lock().unwrap_or_else(|e| e.into_inner());
            // Something newer went up meanwhile: the card is waited for
            // again, the submitting thread is not held up for it.
            if line().target != target {
                continue;
            }
            host.settle(&mut submitted, WHY_CARD_DONE);
        }
        land();
        stage24_trim_retirement_pools();
        crate::queue::release_held(false);
    }
}

/// Starts the threads of [`late`], once: the one that settles flights when
/// the card has run them and looks at what queues hold, and with [`relay`]
/// the one that lands flights.
fn late_threads() {
    static HELPER: std::sync::Once = std::sync::Once::new();
    HELPER.call_once(|| {
        if let Err(e) = std::thread::Builder::new().name("victory-late-wait".into()).spawn(late_helper) {
            tracing::warn!(error = %e, "no thread to settle submissions sent ahead: they are settled by the calls that follow");
        }
        tracing::info!(
            most = late_most(),
            writes = late_writes(),
            "submissions are sent to the card without a wait for each (VICTORY_LATE_WAIT=1)"
        );
        if relay() {
            // Without it nothing would ever land.
            if let Err(e) = std::thread::Builder::new().name("victory-relay".into()).spawn(relay_worker) {
                fail(format_args!("no thread to land submissions sent ahead (VICTORY_RELAY=1): {e}"));
            }
            tracing::info!(
                exact = relay_exact(),
                "what shaders wrote is copied back by a thread of its own, beside the submitting thread (VICTORY_RELAY=1)"
            );
        }
    });
}

/// With [`relay`]: waits until `done` says so of the line, looked at each
/// time flights have landed. Counted as a settle for `why`, and its time
/// as waiting for the card. The caller may hold the submission lock: the
/// thread that lands flights never takes it.
/// True when it stood (some flight had to land first); false when nothing in
/// the air held it.
fn relay_wait(why: usize, done: impl Fn(&Line) -> bool) -> bool {
    let mut line = line();
    if done(&line) {
        return false;
    }
    LATE_STATS[1].fetch_add(1, Ordering::Relaxed);
    LATE_STATS[why].fetch_add(1, Ordering::Relaxed);
    let was_working = working(false);
    let waiting = std::time::Instant::now();
    let _waiting = crate::timeline::span(match why {
        WHY_SYNC => "waiting for landings: everything (a present, the sweep)",
        WHY_VALUE => "waiting for landings: a memory value",
        WHY_STALE => "waiting for landings: title memory changed under shader writes",
        WHY_READ => "waiting for landings: title memory read",
        WHY_MOST => "waiting for landings: lists in the air",
        WHY_FENCE => "waiting for landings: a blocking fence wait",
        _ => "waiting for landings: another reason",
    });
    while !done(&line) {
        line = LINE_LANDED.wait(line).unwrap_or_else(|e| e.into_inner());
    }
    drop(line);
    stood(waiting);
    working(was_working);
    let us = waiting.elapsed().as_micros() as u64;
    LATE_STATS[12].fetch_add(us, Ordering::Relaxed);
    LATE_WAITED[why.min(10)].fetch_add(us, Ordering::Relaxed);
    SUBMISSION_US[1].fetch_add(us, Ordering::Relaxed);
    #[cfg(feature = "diagnostics")]
    blamed(why, us);
    true
}

/// As [`relay_wait`], for [`sender`], which does not hold the submission
/// lock: the wait alone. None of that thread's counts are touched, which are
/// the lock holder's and may be moving on its thread at this moment: whether
/// it works or stands ([`WORKING`], the card's clock), the settles and their
/// waits by reason ([`LATE_STATS`], `LATE_WAITED`), the frame line's wait for
/// the card (`SUBMISSION_US`), and what the lock holder last named as the
/// memory it waits for (`blamed`). The sender's wait has its own count
/// ([`SEND_STATS`]).
fn sender_wait(done: impl Fn(&Line) -> bool) {
    let mut line = line();
    if done(&line) {
        return;
    }
    let _waiting = crate::timeline::span("waiting for landings: lists in the air");
    while !done(&line) {
        line = LINE_LANDED.wait(line).unwrap_or_else(|e| e.into_inner());
    }
}

/// What the thread that lands flights fetches card copies' pieces with
/// ([`relay`]): a list, a fence and an event of its own (the host's are
/// behind the submission lock), and the memory the pieces come down to.
struct RelayFetch {
    list: Prelude,
    /// With [`relay_copy`]: the card's copy queue, which `list` is for.
    queue: Option<ID3D12CommandQueue>,
    fence: ID3D12Fence,
    event: HANDLE,
    /// The last value signalled on `fence`.
    sent: u64,
    /// Buffer, mapping, bytes.
    buffer: Option<(ID3D12Resource, usize, u64)>,
    /// Pieces caught while a later flight was writing them.
    suspects: torn::Suspects,
    /// What earlier fetches brought of flights not landed yet.
    had: crate::land::Had,
}

/// The thread that lands flights ([`relay`]): as soon as the card has run
/// the first flights of the line it takes them, with what follows them,
/// and does what they left to do ([`Host::relay_land`]); else it waits for
/// the card, or for a flight. It takes neither the submission lock nor
/// anything a caller of [`Host::settle`] may hold: resetting the landed
/// lists and looking at what queues hold are left to [`late_helper`].
fn relay_worker() {
    crate::cores::keep_on_fast_cores("victory-relay");
    let Some(host) = host() else {
        return;
    };
    // SAFETY: a plain event of our own.
    let Ok(event) = (unsafe { CreateEventW(None, false, false, None) }) else {
        fail(format_args!(
            "no event for the thread that lands submissions sent ahead (VICTORY_RELAY=1)"
        ));
    };
    let mut fetch: Option<RelayFetch> = None;
    loop {
        let next = {
            let mut line = line();
            loop {
                if line.line.is_empty() {
                    line = RELAY_MOVED.wait(line).unwrap_or_else(|e| e.into_inner());
                    continue;
                }
                // SAFETY: a plain query.
                let completed = unsafe { host.fence.GetCompletedValue() };
                let fence_of = |l: &Late| match l {
                    Late::Run(flight) => Some(flight.fence),
                    _ => None,
                };
                let n = if retirement::indexed() {
                    line.line.iter().take_while(|l| fence_of(l).is_none_or(|f| f <= completed)).count()
                } else {
                    let fences: Vec<_> = line.line.iter().map(fence_of).collect();
                    landable(&fences, completed)
                };
                if n == 0 {
                    // The first thing is a flight the card has not run.
                    break Err(fence_of(&line.line[0]).unwrap_or(0));
                }
                line.settling = true;
                let items: Vec<Late> = line.line.drain(..n).collect();
                line.in_hand = items
                    .iter()
                    .filter_map(|l| match l {
                        Late::Write(at, what, bytes) => Some((*at, *what, *bytes)),
                        _ => None,
                    })
                    .collect();
                if card_steps::stage() > 0 {
                    line.landing = card_steps::writers(&items);
                }
                break Ok(items);
            }
        };
        match next {
            Ok(items) => host.relay_land(items, &mut fetch),
            Err(target) => {
                let waiting = std::time::Instant::now();
                #[cfg(feature = "diagnostics")]
                let _card = crate::timeline::card_wait(Some(target));
                // SAFETY: the host's fence and this thread's event.
                let waited = unsafe {
                    host.fence.SetEventOnCompletion(target, event).map(|()| {
                        WaitForSingleObject(event, INFINITE);
                    })
                };
                if waited.is_err() {
                    std::thread::sleep(std::time::Duration::from_millis(1));
                }
                RELAY_STATS[2].fetch_add(waiting.elapsed().as_micros() as u64, Ordering::Relaxed);
            }
        }
    }
}

/// [`relay`]: what shaders wrote to the declared ranges `back` of copies
/// in the PC's memory goes into title memory. As [`hand_back`], each byte
/// once, the pieces that differ found on several threads; but the merge is
/// `Shadow::relay_merge`, which does not write the copy, and the ranges
/// are not done with here (each flight's are, afterwards). In two steps:
/// what is to be looked through and what of it differs ([`RelayBack::look`],
/// which needs nothing that the fetch from the card's memory brings), and
/// the merge.
struct RelayBack {
    work: Vec<(std::sync::Arc<crate::shadow::Shadow>, usize, usize)>,
    found: Option<Vec<Vec<(usize, usize)>>>,
}

fn relay_hand_back(back: &[Declared]) -> RelayBack {
    let mut work: Vec<(std::sync::Arc<crate::shadow::Shadow>, usize, usize)> = Vec::new();
    for (shadow, declared) in back {
        if shadow.carded() {
            continue;
        }
        let mut spans: Vec<(usize, usize)> = Vec::new();
        join_ranges(&mut spans, declared.iter().copied());
        for &(from, to) in &spans {
            shadow.relay_compared(from, to - from);
        }
        work.extend(
            spans
                .into_iter()
                .map(|(from, to)| (shadow.clone(), from, to)),
        );
    }
    RelayBack { work, found: None }
}

impl RelayBack {
    /// Looks the ranges through, once; its time counts as `stat`.
    fn look(&mut self, stat: usize) {
        if self.work.is_empty() || self.found.is_some() {
            return;
        }
        let scanning = std::time::Instant::now();
        // Looked through without a lock: a piece that changes meanwhile (a
        // later flight writing, the title's bytes going in) is found now or
        // by that flight's landing, and the merge looks again under the
        // lock.
        self.found = Some(crate::shadow::find_all(&self.work));
        crate::land::spent(stat, scanning);
        #[cfg(feature = "diagnostics")]
        crate::copystat::add(
            crate::copystat::C::BackScanUs,
            scanning.elapsed().as_micros() as u64,
        );
    }

    /// What differs goes into title memory.
    fn merge(mut self) {
        use crate::land;
        self.look(land::stat::SCAN);
        let Some(found) = self.found else {
            return;
        };
        let merging = std::time::Instant::now();
        let mut written: Vec<u64> = Vec::new();
        if land::on() {
            // Pieces in the same block of title memory in one job, in order.
            let pieces: Vec<(usize, usize, usize)> = found
                .iter()
                .enumerate()
                .flat_map(|(i, found)| found.iter().map(move |&(at, n)| (i, at, n)))
                .collect();
            let start = |i: usize| self.work[i].0.span().0 as usize;
            let mut order: Vec<usize> = (0..pieces.len()).collect();
            order.sort_by_key(|&p| (start(pieces[p].0) + pieces[p].1) / crate::land::BLOCK);
            let cut: Vec<(usize, usize)> = order
                .iter()
                .map(|&p| (start(pieces[p].0) + pieces[p].1, pieces[p].2))
                .collect();
            let jobs = land::jobs(&cut);
            let put: Vec<std::sync::atomic::AtomicU64> =
                self.work.iter().map(|_| Default::default()).collect();
            land::each(jobs.len(), &|j| {
                let working = std::time::Instant::now();
                let mut notes = land::Notes::default();
                for &p in &order[jobs[j].clone()] {
                    let (i, at, n) = pieces[p];
                    put[i].fetch_add(
                        self.work[i].0.land_back(at, n, &mut notes),
                        Ordering::Relaxed,
                    );
                }
                notes.flush();
                land::spent(land::stat::BACK_ALL, working);
            });
            land::count(land::stat::JOBS, jobs.len() as u64);
            written.extend(put.iter().map(|p| p.load(Ordering::Relaxed)));
        } else {
            let (mut now, mut title) = (Vec::new(), Vec::new());
            for ((shadow, ..), found) in self.work.iter().zip(found) {
                let merge = |(at, n)| shadow.relay_merge(at, n, &mut now, &mut title) as u64;
                written.push(found.into_iter().map(merge).sum());
            }
        }
        land::spent(land::stat::BACK, merging);
        for ((_, from, to), written) in self.work.iter().zip(written) {
            COPY_BACK[1].fetch_add(written, Ordering::Relaxed);
            #[cfg(feature = "diagnostics")]
            crate::copystat::compared(*from, to - from, written as usize);
            let _ = (from, to);
        }
    }
}

/// For the frame-rate line, with [`late`]: what the line of flights did
/// per frame since the last one.
fn late_line(frames: f64) {
    if !late() {
        return;
    }
    retirement::line(frames);
    if retirement::detailed() {
        tracing::info!(peak_result_slots = ARENA_PEAK_RESULTS.swap(0, Ordering::Relaxed),
            peak_job_entries = ARENA_PEAK_JOBS.swap(0, Ordering::Relaxed),
            drain_requests = ARENA_DRAIN_REQUESTS.swap(0, Ordering::Relaxed),
            cursor_resets = ARENA_RESETS.swap(0, Ordering::Relaxed),
            drain_wait_us = ARENA_WAIT_US.swap(0, Ordering::Relaxed),
            capacity_fallback_pieces = ARENA_FALLBACK.swap(0, Ordering::Relaxed),
            picked_capacity_skipped = ARENA_PICKED_SKIPPED.swap(0, Ordering::Relaxed),
            job_capacity_fallback_groups = ARENA_JOB_FALLBACK.swap(0, Ordering::Relaxed),
            "stage24b compare arena lifetime");
        if stage25_retired_arena() {
            tracing::info!(plans = ARENA_LEASES.swap(0, Ordering::Relaxed),
                peak_live_result_slots = ARENA_LIVE_RESULTS.swap(0, Ordering::Relaxed),
                peak_live_job_entries = ARENA_LIVE_JOBS.swap(0, Ordering::Relaxed),
                "stage25 retired compare arena");
        }
    }
    crate::list::stage24_pool_line();
    let sends: Vec<f64> = SEND_STATS
        .iter()
        .map(|s| s.swap(0, Ordering::Relaxed) as f64 / frames)
        .collect();
    if sends[0] > 0.0 || split_send() {
        tracing::info!(
            "the thread that sends prepared submissions, per frame (VICTORY_SUBMIT_SPLIT): {:.1} sent, it worked {:.1} ms, \
             {:.1} of them waiting for landings; other submissions waited {:.1} ms for it",
            sends[0],
            sends[1] / 1000.0,
            sends[2] / 1000.0,
            sends[3] / 1000.0
        );
    }
    let s: Vec<f64> = LATE_STATS
        .iter()
        .map(|s| s.swap(0, Ordering::Relaxed) as f64 / frames)
        .collect();
    tracing::info!(
        "submissions sent ahead per frame: {:.1} in {:.1} settles ({:.1} flights each time), {:.1} ms waiting for the card in them; \
         settled for: a synchronous submission or present {:.1}, the card had run them {:.1}, a wait for a memory value {:.1}, \
         title memory changed under shader writes {:.1}, title memory read {:.1} (by a buffer copy {:.1}, a fill of upload memory {:.1}, \
         a texture {:.1}), a step of ours {:.1}, {} lists in the air {:.1}, \
         bottom-of-pipe writes (VICTORY_LATE_WAIT_WRITES=0) {:.1}, a blocking fence wait {:.1}; \
         {:.1} waits for memory values met by a flight's bottom-of-pipe write, {:.1} fence signals set behind flights",
        s[0],
        s[1],
        if s[1] > 0.0 { s[11] / s[1] } else { 0.0 },
        s[12] / 1000.0,
        s[WHY_SYNC],
        s[WHY_CARD_DONE],
        s[WHY_VALUE],
        s[WHY_STALE],
        s[WHY_READ],
        s[15],
        s[16],
        s[17],
        s[WHY_RUN],
        late_most(),
        s[WHY_MOST],
        s[WHY_WRITES],
        s[WHY_FENCE],
        s[13],
        s[14],
    );
    {
        let w: Vec<f64> = LATE_WAITED
            .iter()
            .map(|w| w.swap(0, Ordering::Relaxed) as f64 / 1000.0 / frames)
            .collect();
        tracing::info!(
            "of the waiting for the card in settles, per frame, by what settled: a synchronous submission or present {:.1} ms, \
             the card had run them {:.1}, a wait for a memory value {:.1}, title memory changed under shader writes {:.1}, \
             title memory read {:.1}, a step of ours {:.1}, lists in the air {:.1}, bottom-of-pipe writes {:.1}, a blocking fence wait {:.1}",
            w[WHY_SYNC],
            w[WHY_CARD_DONE],
            w[WHY_VALUE],
            w[WHY_STALE],
            w[WHY_READ],
            w[WHY_RUN],
            w[WHY_MOST],
            w[WHY_WRITES],
            w[WHY_FENCE],
        );
    }
    if relay() {
        let r: Vec<f64> = RELAY_STATS
            .iter()
            .map(|r| r.swap(0, Ordering::Relaxed) as f64 / frames)
            .collect();
        tracing::info!(
            "the relay per frame (VICTORY_RELAY=1): {:.1} flights landed in {:.1} landings by the thread that copies back, \
             beside the submitting thread; that thread waited {:.1} ms for the card with nothing to land and {:.1} ms for \
             fetches of card copies' pieces, and was {:.1} ms landing in all (the frame line's \"copying back\" is its time; \
             \"settles\" above are waits of other threads for it)",
            r[1],
            r[0],
            r[2] / 1000.0,
            r[3] / 1000.0,
            r[4] / 1000.0,
        );
        if send::own() {
            let t: Vec<f64> = send::STATS
                .iter()
                .map(|r| r.swap(0, Ordering::Relaxed) as f64 / frames)
                .collect();
            tracing::info!(
                "bytes of submissions' own sent up per frame (VICTORY_SEND_OWN): {:.1} MB in {:.0} runs, {:.0} words in scatters; {:.2} ms \
                 taking them out of the CPU sides",
                t[0] / (1 << 20) as f64,
                t[1],
                t[2],
                t[3] / 1000.0,
            );
        }
        let t: Vec<f64> = torn::STATS
            .iter()
            .map(|r| r.swap(0, Ordering::Relaxed) as f64 / frames)
            .collect();
        if t[0] > 0.0 {
            tracing::info!(
                "fetched pieces checked per frame (VICTORY_FETCH_CHECK): {:.1}, of which {:.2} were not what their flight ended with (caught while a later flight was at them, or title bytes went up meanwhile); {:.2} were found whole when fetched again",
                t[0],
                t[1],
                t[2],
            );
        }
    }
    crate::land::log(frames);
    if place::on() {
        let t: Vec<f64> = place::STATS
            .iter()
            .map(|r| r.swap(0, Ordering::Relaxed) as f64 / frames)
            .collect();
        tracing::info!(
            "title buffer copies at their place in the lists, per frame (VICTORY_COPIES_IN_PLACE): {:.1} of {:.1} KB, {:.1} of them out of what shaders wrote; {:.2} copies into textures out of what shaders wrote",
            t[0],
            t[1] / 1024.0,
            t[2],
            t[3],
        );
    }
    card_steps::log(frames);
    constant_fill::line();
    place::log_ordered();
    crate::shadow::stage35_ownership_log();
    crate::port::log(frames);
    crate::heapfeed::log();
    crate::picked::log(frames);
    #[cfg(feature = "diagnostics")]
    log_blame(frames);
    if late_exact() {
        let [pages, runs, bytes] = crate::shadow::merged_stats().map(|n| n as f64 / frames);
        tracing::info!(
            "title bytes put in under flights' shader writes per frame (VICTORY_LATE_WAIT=2): {pages:.0} pages looked at, \
             {runs:.0} changed runs, {:.2} MB",
            bytes / (1 << 20) as f64
        );
    }
}

pub(crate) mod aside;
pub(crate) mod awake;
mod card_steps;
mod buffer_versions;
mod linear_readback;
mod prepare_steps;
pub(crate) mod constant_fill;
mod hash_coverage;
#[cfg(feature = "diagnostics")]
pub(crate) mod indirects;
pub(crate) mod prof;

/// Puts the profile's end stamp and resolve into a host list when dropped
/// (`VICTORY_PROFILE=1`, [`prof::close`]).
struct ProfClose<'a>(&'a HostList);

impl Drop for ProfClose<'_> {
    fn drop(&mut self) {
        prof::close(self.0);
    }
}
mod fps;
mod mark;
mod panel;
mod place;
pub(crate) mod present_aside;
mod send;
pub(crate) use send::{goes_as_words, words_under};
mod phase_times;
#[cfg(feature = "diagnostics")]
pub(crate) mod gpu_cost;
mod pipeline_times;
mod retirement;
mod residency_batch;
mod retired_arena;
#[cfg(feature = "diagnostics")]
pub(crate) mod spans;
#[cfg(feature = "diagnostics")]
mod stamps;
mod torn;
#[cfg(feature = "diagnostics")]
mod traffic;
pub(crate) mod two_queues;
pub(crate) mod upcheck;
pub(crate) mod upload_blocks;
mod compare_groups;
#[cfg(feature = "diagnostics")]
pub(crate) use stamps::{timeline_ready, timeline_stamps, stamp_sent};
#[cfg(feature = "diagnostics")]
pub(crate) use stamps::Clock as TimelineClock;

#[cfg(test)]
mod late_tests {
    use super::{continues, join_ranges, touches};

    /// Copies join only when both ends continue and the whole does not
    /// overlap itself.
    #[test]
    fn copies_join_only_end_to_end_and_apart() {
        // (destination, source, bytes)
        assert!(continues((1000, 5000, 16), (1016, 5016, 32)));
        assert!(continues((5000, 1000, 16), (5016, 1016, 32)));
        // A gap, or only one side continues.
        assert!(!continues((1000, 5000, 16), (1020, 5016, 32)));
        assert!(!continues((1000, 5000, 16), (1016, 5020, 32)));
        assert!(!continues((1000, 5000, 16), (1000, 5000, 16)));
        // Together they would overlap: the second reads what the first wrote.
        assert!(!continues((1000, 1016, 16), (1016, 1032, 16)));
        assert!(!continues((1016, 1000, 16), (1032, 1016, 16)));
        // They touch without overlapping.
        assert!(continues((1000, 1032, 16), (1016, 1048, 16)));
        assert!(!continues((usize::MAX - 8, 0, 8), (0, 8, 8)));
    }

    /// Ranges are found by what they hold, not by where they start, and a
    /// range that only touches another's end does not touch it.
    #[test]
    fn ranges_touch_where_they_overlap() {
        let mut ranges = Vec::new();
        join_ranges(
            &mut ranges,
            [(40, 50), (10, 20), (20, 25), (45, 60), (7, 7)],
        );
        assert_eq!(ranges, [(10, 25), (40, 60)]);
        join_ranges(&mut ranges, [(25, 40)]);
        assert_eq!(ranges, [(10, 60)]);
        let ranges = [(10usize, 25usize), (40, 60), (100, 101)];
        for (from, to, hit) in [
            (0, 10, false),
            (0, 11, true),
            (24, 25, true),
            (25, 40, false),
            (25, 41, true),
            (59, 200, true),
            (60, 100, false),
            (100, 101, true),
            (101, 500, false),
            (30, 30, false),
            (50, 50, false),
        ] {
            assert_eq!(touches(&ranges, from, to), hit, "{from}..{to}");
        }
        assert!(!touches(&[], 0, usize::MAX));
    }
}

/// Whether a title buffer copy that continues the one recorded before it
/// in its list becomes one step with it (`VICTORY_JOIN_COPIES=1`; off by
/// default).
///
/// Each copy is done at submission through the kernel, which reports a
/// page that is not there instead of faulting (`copy_mapped`), tells the
/// write watch and the guards, and ends the refreshes gathered so far: a
/// call into the kernel for some 480 bytes, 14,042 times a frame in run 86
/// (6.8 MB; "moves 19 ms" with the refreshes' own reads). How many of them
/// continue the one before is counted either way and said on its own line
/// with the frame rate; the switch is worth that many kernel calls.
///
/// Joined, the same bytes move: [`continues`] joins only copies whose
/// ranges, taken together, do not overlap, and nothing is recorded between
/// two steps that follow each other. At submission adjacent copies also join
/// across lists ([`Batch::join_copy`]), but a list with prelude uploads has
/// the pending one made before its uploads read title memory. What differs:
/// a page that is not mapped now fails the joined copy as a whole (it then
/// goes page by page, zeros for what cannot be read, as a single copy does),
/// where before only the copy that held it did.
fn join_copies() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_JOIN_COPIES").is_some_and(|v| v == "1"))
}

/// Since the last frame-rate line: title buffer copies recorded, and those
/// that continue the one before ([`join_copies`]).
static COPIES_JOINED_ACROSS: AtomicU64 = AtomicU64::new(0);
static COPIES_JOINED: [std::sync::atomic::AtomicU64; 2] =
    [const { std::sync::atomic::AtomicU64::new(0) }; 2];

/// Whether the copy `next` (destination, source, bytes) goes on exactly
/// where `last` ended, source and destination both, and the two as one do
/// not overlap (source over destination): then one copy of both moves the
/// bytes the two would move in turn.
fn continues(last: (usize, usize, usize), next: (usize, usize, usize)) -> bool {
    let ((d, s, n), (dst, src, len)) = (last, next);
    let Some(all) = n.checked_add(len) else {
        return false;
    };
    d.checked_add(n) == Some(dst)
        && s.checked_add(n) == Some(src)
        && (d.checked_add(all).is_some_and(|end| end <= s)
            || s.checked_add(all).is_some_and(|end| end <= d))
}

/// See [`HostList::defer_gpu_write`].
fn declare_once() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var("VICTORY_DECLARE_ONCE").map_or(true, |v| v != "0"))
}

/// The ranges the shaders of `runs` may write, per host copy, as declared.
/// One list's lock at a time: a submission may name a list twice.
fn declared_writes(runs: &[&HostList]) -> Vec<Declared> {
    let mut back: Vec<Declared> = Vec::new();
    // Where each copy is in it, and the ranges seen: dispatches declare the
    // same ranges thousands of times a frame.
    let mut places: ByCopy<usize> = ByCopy::default();
    let mut seen = std::collections::HashSet::<
        (usize, usize, usize),
        std::hash::BuildHasherDefault<AddressHash>,
    >::default();
    for list in runs {
        for step in &list.deferred().copies {
            if let Step::GpuWrite(shadow, address, len) = step {
                let key = std::sync::Arc::as_ptr(shadow) as usize;
                if !seen.insert((key, *address, *len)) {
                    continue;
                }
                let i = *places.entry(key).or_insert_with(|| {
                    back.push((shadow.clone(), Vec::new()));
                    back.len() - 1
                });
                back[i].1.push((*address, *address + *len));
            }
        }
    }
    back
}

/// The walls trace (`VICTORY_WALLS_TRACE=1` or `2`; off by default): log
/// lines that say what the title's CPU was given while it decided whether
/// the camera is in a room. The values of the small read-backs
/// ([`read_backs`]), the frame's main pass by scissor rectangle with its
/// culling dispatches (`draw.rs`, `walls_census`), the shader-written
/// buffers merged into title memory (`shadow.rs`, `walls_merged`), host
/// copies found stale after their refresh (`shadow.rs`; only with
/// `VICTORY_REFRESH_CHECK=1` as well: it costs about 100 ms a frame), and, in the
/// runtime, the read requests that fail (with 2: every request).
pub(crate) fn walls_trace() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        std::env::var_os("VICTORY_WALLS_TRACE").is_some_and(|v| v == "1" || v == "2")
    })
}

/// After `list` has run: the texels its read-backs copied into host
/// buffers of ours go to the title's memory (`HostList::defer_read_back`).
///
/// A submission that is waited for did this itself. One sent ahead
/// ([`late`]) did not, at any stage: the flights' lists were settled
/// without it, so the title read a buffer nobody wrote, as before read-backs
/// were made (the exposure metering's two small float targets, every frame).
fn read_backs(list: &HostList) {
    // Textures shaders wrote that the title reads on the CPU
    // ([`crate::texback`]).
    // Both collections belong to this completed list. One lock acquisition;
    // still publish in original order before signaling the guest.
    let deferred = list.deferred();
    retirement::detail(retirement::READ_TEXTURE, || crate::texback::land_all(&deferred.texture_backs));
    let began = retirement::detail_start();
    for back in &deferred.backs { back.publish(); }
    retirement::detail_end(retirement::READ_LINEAR, began);
}

pub(crate) fn stage24b_readback() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("VICTORY_STAGE24B_READBACK"))
}

pub(crate) fn time_readback<T>(phase: usize, f: impl FnOnce() -> T) -> T {
    let kind = [retirement::READ_OLD, retirement::READ_TILE, retirement::READ_WRITE][phase];
    retirement::detail(kind, f)
}

/// After the card ran what declared `back`: what shaders wrote there goes
/// into title memory, and the ranges are done with.
fn hand_back(back: &[Declared]) {
    if crate::shadow::wide_back() {
        // Every range first (the pieces that differ, found on several
        // threads), then the merges, in order, as below.
        let mut work: Vec<(std::sync::Arc<crate::shadow::Shadow>, usize, usize)> = Vec::new();
        for (shadow, declared) in back {
            if shadow.carded() {
                continue;
            }
            let mut sorted = declared.clone();
            sorted.sort_unstable();
            let mut spans: Vec<(usize, usize)> = Vec::new();
            for (from, to) in sorted {
                match spans.last_mut() {
                    Some(last) if from <= last.1 => last.1 = last.1.max(to),
                    _ => spans.push((from, to)),
                }
            }
            work.extend(
                spans
                    .into_iter()
                    .map(|(from, to)| (shadow.clone(), from, to)),
            );
        }
        #[cfg(feature = "diagnostics")]
        let scanning = std::time::Instant::now();
        let found = crate::shadow::find_all(&work);
        #[cfg(feature = "diagnostics")]
        crate::copystat::add(
            crate::copystat::C::BackScanUs,
            scanning.elapsed().as_micros() as u64,
        );
        for ((shadow, from, to), found) in work.iter().zip(found) {
            let written = shadow.copy_back_with(*from, to - from, Some(found));
            COPY_BACK[1].fetch_add(written as u64, Ordering::Relaxed);
            #[cfg(feature = "diagnostics")]
            crate::copystat::compared(*from, to - from, written);
        }
        for (shadow, declared) in back {
            shadow.copy_back_done(declared);
        }
        return;
    }
    for (shadow, declared) in back {
        if shadow.carded() {
            // Done before (`Host::card_back`).
            shadow.copy_back_done(declared);
            continue;
        }
        // Each byte compared once: the world declares dozens of views
        // of its 174 MB heap that overlap almost entirely, and comparing
        // every one whole was gigabytes a frame (0.3-0.5 s) for the few
        // MB shaders wrote. Only ranges that overlap or touch are
        // joined: what lies between two was not given to shaders (the
        // snapshot does not hold it).
        let mut sorted = declared.clone();
        sorted.sort_unstable();
        let mut spans: Vec<(usize, usize)> = Vec::new();
        for (from, to) in sorted {
            match spans.last_mut() {
                Some(last) if from <= last.1 => last.1 = last.1.max(to),
                _ => spans.push((from, to)),
            }
        }
        for (from, to) in spans {
            let written = shadow.copy_back(from, to - from);
            COPY_BACK[1].fetch_add(written as u64, Ordering::Relaxed);
            #[cfg(feature = "diagnostics")]
            crate::copystat::compared(from, to - from, written);
        }
        shadow.copy_back_done(declared);
    }
}

impl Host {
    /// Whether the host runs mesh shaders at shader model 6.6 (translated
    /// mesh shaders need both); logged once.
    pub(crate) fn mesh_shaders(&self) -> bool {
        static MESH: OnceLock<bool> = OnceLock::new();
        *MESH.get_or_init(|| {
            let mut options = D3D12_FEATURE_DATA_D3D12_OPTIONS7::default();
            let mut model = D3D12_FEATURE_DATA_SHADER_MODEL {
                HighestShaderModel: D3D_SHADER_MODEL_6_6,
            };
            // SAFETY: each query writes its own structure of the given size.
            let ok = unsafe {
                self.device
                    .CheckFeatureSupport(
                        D3D12_FEATURE_D3D12_OPTIONS7,
                        (&raw mut options).cast(),
                        size_of_val(&options) as u32,
                    )
                    .is_ok()
                    && self
                        .device
                        .CheckFeatureSupport(
                            D3D12_FEATURE_SHADER_MODEL,
                            (&raw mut model).cast(),
                            size_of_val(&model) as u32,
                        )
                        .is_ok()
            };
            let mesh = ok
                && options.MeshShaderTier != D3D12_MESH_SHADER_TIER_NOT_SUPPORTED
                && model.HighestShaderModel.0 >= D3D_SHADER_MODEL_6_6.0;
            tracing::info!(mesh, "host mesh shader support");
            mesh
        })
    }

    /// Whether the host GPU supports the depth bounds test; logged once.
    pub(crate) fn depth_bounds(&self) -> bool {
        static BOUNDS: OnceLock<bool> = OnceLock::new();
        *BOUNDS.get_or_init(|| {
            // A software adapter may advertise the test and ignore the bounds.
            if self.software {
                return false;
            }
            let mut options = D3D12_FEATURE_DATA_D3D12_OPTIONS2::default();
            // SAFETY: writes `options` of the given size.
            let ok = unsafe {
                self.device
                    .CheckFeatureSupport(
                        D3D12_FEATURE_D3D12_OPTIONS2,
                        (&raw mut options).cast(),
                        size_of_val(&options) as u32,
                    )
                    .is_ok()
            };
            let supported = ok && options.DepthBoundsTestSupported.as_bool();
            tracing::info!(supported, "host depth bounds support");
            supported
        })
    }

    /// A new list, open for recording.
    pub(crate) fn new_list(&self) -> windows::core::Result<HostList> {
        #[cfg(feature = "diagnostics")]
        let started = std::time::Instant::now();
        #[cfg(feature = "diagnostics")]
        let before = private_bytes();
        let list = self.make_list();
        LISTS[0].fetch_add(1, Ordering::Relaxed);
        // (May shrink while a list is made, on another thread's account:
        // added as it is, the sum is what counts.)
        #[cfg(feature = "diagnostics")]
        LISTS[2].fetch_add(private_bytes().wrapping_sub(before), Ordering::Relaxed);
        #[cfg(feature = "diagnostics")]
        {
            use crate::copystat::{C, add};
            add(C::HostLists, 1);
            add(C::HostListNs, started.elapsed().as_nanos() as u64);
        }
        list
    }

    /// An allocator and a closed list for a prelude.
    fn make_prelude(&self) -> Option<Prelude> {
        // SAFETY: plain object creation.
        let made: windows::core::Result<Prelude> = unsafe {
            (|| {
                let allocator: ID3D12CommandAllocator = self
                    .device
                    .CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT)?;
                let list: ID3D12GraphicsCommandList = self.device.CreateCommandList(
                    0,
                    D3D12_COMMAND_LIST_TYPE_DIRECT,
                    &allocator,
                    None,
                )?;
                list.Close()?;
                Ok((allocator, list))
            })()
        };
        LISTS[1].fetch_add(1, Ordering::Relaxed);
        match made {
            Ok(prelude) => {
                PRELUDES_ALIVE.fetch_add(1, Ordering::Relaxed);
                Some(prelude)
            }
            Err(e) => {
                tracing::warn!(error = %e, "no host list for a prelude");
                None
            }
        }
    }

    fn make_list(&self) -> windows::core::Result<HostList> {
        // SAFETY: plain object creation.
        unsafe {
            let allocator: ID3D12CommandAllocator = self
                .device
                .CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT)?;
            let list: ID3D12GraphicsCommandList = self.device.CreateCommandList(
                0,
                D3D12_COMMAND_LIST_TYPE_DIRECT,
                &allocator,
                None,
            )?;
            let list6 = list.cast::<ID3D12GraphicsCommandList6>().ok();
            let prelude = Mutex::new(None);
            if !lazy_prelude() {
                *prelude.lock().unwrap_or_else(|e| e.into_inner()) = self.make_prelude();
            }
            #[cfg(feature = "diagnostics")]
            let notes = std::sync::Arc::<Mutex<Vec<Note>>>::default();
            let pipelines = std::sync::Arc::<Mutex<std::collections::BTreeSet<String>>>::default();
            #[cfg(feature = "diagnostics")]
            let indirects = indirects::Shared::default();
            #[cfg(feature = "diagnostics")]
            if dred_on() || dred_light() {
                static NUMBER: AtomicU32 = AtomicU32::new(0);
                let number = NUMBER.fetch_add(1, Ordering::Relaxed);
                name(&list, || format!("victory host list {number}"));
                let mut all = LIST_NOTES.lock().unwrap_or_else(|e| e.into_inner());
                if number.is_multiple_of(256) {
                    all.retain(|_, l| l.0.strong_count() > 0);
                }
                all.insert(
                    number,
                    (
                        std::sync::Arc::downgrade(&notes),
                        std::sync::Arc::downgrade(&pipelines),
                        std::sync::Arc::downgrade(&indirects),
                    ),
                );
            }
            Ok(HostList {
                allocator: Mutex::new((allocator, now_ms(), 0, 0)),
                list,
                list6,
                rt_scratch: Mutex::default(),
                queries: Mutex::default(),
                deferred: Mutex::default(),
                descriptor_dirty_proof: std::sync::atomic::AtomicU8::new(0),
                pipeline_time: Mutex::default(),
                scratch: Mutex::default(),
                states: Mutex::default(),
                twins: Mutex::default(),
                prof: Mutex::default(),
                has_prelude_uploads: std::sync::atomic::AtomicBool::new(false),
                prelude,
                pipelines,
                #[cfg(feature = "diagnostics")]
                indirects,
                budget: OnceLock::new(),
                card_budget: OnceLock::new(),
                indirect_args: Mutex::default(),
                batch_args: Mutex::default(),
                coming: Mutex::default(),
                epoch: std::sync::atomic::AtomicU64::new(next_epoch()),
                title_calls: std::sync::atomic::AtomicU64::new(0),
                indirect_run: Mutex::default(),
                holding: std::sync::atomic::AtomicBool::new(false),
                upscale: std::sync::atomic::AtomicU64::new(0),
                hudless: std::sync::atomic::AtomicU64::new(0),
                left_open: [const { std::sync::atomic::AtomicU64::new(0) }; 2],
                _alive: Counted::new(),
                #[cfg(feature = "diagnostics")]
                notes,
                #[cfg(feature = "diagnostics")]
                stamps: OnceLock::new(),
            })
        }
    }

    /// The card's clock ([`CARD_CLOCK_US`]), made at the first send.
    fn card_clock(&self) -> Option<&'static CardClock> {
        static CLOCK: OnceLock<Option<CardClock>> = OnceLock::new();
        static WATCH: std::sync::Once = std::sync::Once::new();
        let clock = CLOCK
            .get_or_init(|| {
                // SAFETY: a plain fence on our device.
                let fence = unsafe {
                    self.device
                        .CreateFence::<ID3D12Fence>(0, D3D12_FENCE_FLAG_NONE)
                }
                .ok()?;
                Some(CardClock {
                    fence,
                    state: Mutex::new((0, None)),
                    sent: std::sync::Condvar::new(),
                })
            })
            .as_ref()?;
        WATCH.call_once(|| {
            if let Err(e) = std::thread::Builder::new().name("victory-card-clock".into()).spawn(move || card_clock_watch(clock)) {
                tracing::warn!(error = %e, "no thread for the card's clock: the frame line's idle times stay 0");
            }
        });
        Some(clock)
    }

    /// Lists of ours just went to the queue: the clock's signal goes
    /// behind them, and an idle stretch of the card, if one was under way,
    /// ends here ([`CARD_CLOCK_US`]).
    fn card_sent(&self) {
        let Some(clock) = self.card_clock() else {
            return;
        };
        let mut state = clock.state.lock().unwrap_or_else(|e| e.into_inner());
        state.0 += 1;
        // SAFETY: our queue and the clock's fence.
        let _ = unsafe { self.queue.Signal(&clock.fence, state.0) };
        if let Some((since, worked_then)) = state.1.take() {
            CARD_CLOCK_US[0].fetch_add(since.elapsed().as_micros() as u64, Ordering::Relaxed);
            CARD_CLOCK_US[1].fetch_add(worked().saturating_sub(worked_then), Ordering::Relaxed);
        }
        drop(state);
        clock.sent.notify_one();
    }

    /// Whether the host has what copies in the card's memory need (three
    /// lists and the compare); made at the first ask. A copy goes to the
    /// card's memory only if it has.
    pub(crate) fn card_ready(&self) -> bool {
        static READY: OnceLock<bool> = OnceLock::new();
        *READY.get_or_init(|| match self.make_card_work() {
            Ok(work) => {
                *CARD_WORK.lock().unwrap_or_else(|e| e.into_inner()) = Some(work);
                true
            }
            Err(e) => {
                tracing::warn!(error = %e, "no host copies in the card's memory: the compare could not be made");
                false
            }
        })
    }

    fn make_card_work(&self) -> windows::core::Result<CardWork> {
        use windows::Win32::Graphics::Direct3D::Fxc::D3DCompile;
        use windows::Win32::Graphics::Direct3D::ID3DBlob;
        let compile =
            |source: &str, name: windows::core::PCSTR| -> windows::core::Result<ID3DBlob> {
                let mut code: Option<ID3DBlob> = None;
                // SAFETY: the source and names live through the call; the out
                // pointer is ours.
                unsafe {
                    D3DCompile(
                        source.as_ptr().cast(),
                        source.len(),
                        name,
                        None,
                        None,
                        windows::core::s!("main"),
                        windows::core::s!("cs_5_1"),
                        0,
                        0,
                        &mut code,
                        None,
                    )?;
                }
                code.ok_or_else(windows::core::Error::empty)
            };
        let fast = crate::switch::on("VICTORY_CARD_HASH_FAST");
        let tree = card_hash_tree();
        let lanes = card_hash_lanes();
        let source = |s: &str, batch: bool, threads: u32| {
            let raw = if lanes == 64 {
                card_hash_source(s, fast, tree)
            } else {
                card_hash_folded_source(s, lanes, threads)
            };
            if victory_shader::emit::dirty_descriptor_audit() {
                card_descriptor_dirty_source(&raw, batch)
            } else if victory_shader::emit::dirty_address_audit() {
                card_dirty_shader(&raw, batch)
            } else {
                raw
            }
        };
        let pair = |threads| -> windows::core::Result<(ID3DBlob, ID3DBlob)> {
            Ok((compile(&source(CARD_COMPARE, false, threads), windows::core::s!("card compare"))?,
                compile(&source(CARD_COMPARE_BATCH, true, threads), windows::core::s!("card compare batch"))?))
        };
        let mut threads = stage42_hash_threads(lanes);
        let (code, batch_code) = match pair(threads) {
            Ok(pair) => pair,
            Err(e) if threads != lanes => {
                tracing::warn!(error = %e, threads, lanes, "stage42 folded hash compile failed; using original threads");
                threads = lanes;
                pair(threads)?
            }
            Err(e) => return Err(e),
        };
        tracing::info!(
            fast,
            tree,
            lanes,
            threads,
            "card hash variant (VICTORY_CARD_HASH_FAST / VICTORY_CARD_HASH_TREE / VICTORY_CARD_HASH_LANES)"
        );
        let list = || self.make_prelude().ok_or_else(windows::core::Error::empty);
        // A megabyte of results: 262,144 pieces, 16 GB of declared ranges
        // in one submission. Twice that for `[piece, out_at_bytes]` batch jobs.
        const RESULTS: u64 = 1 << 20;
        const JOBS: u64 = RESULTS * 2;
        let (differs, data) = self
            .shared_buffer(RESULTS)
            .ok_or_else(windows::core::Error::empty)?;
        name(&differs, || "card compare results".into());
        let local_differs = if card_local_results() {
            let local = self.uav_buffer(RESULTS);
            if let Some(buffer) = &local {
                name(buffer, || "card compare results (local)".into());
            }
            tracing::info!(enabled = local.is_some(), "stage7 local compare results");
            local
        } else {
            None
        };
        let (jobs, jobs_data) = self
            .upload_buffer(JOBS)
            .ok_or_else(windows::core::Error::empty)?;
        name(&jobs, || "card compare batch jobs".into());
        // SAFETY: the blobs' own bytes; each root signature is inside its
        // shader.
        unsafe {
            let bytes = std::slice::from_raw_parts(
                code.GetBufferPointer().cast::<u8>(),
                code.GetBufferSize(),
            );
            let root: ID3D12RootSignature = self.device.CreateRootSignature(0, bytes)?;
            let pso: ID3D12PipelineState =
                self.device
                    .CreateComputePipelineState(&D3D12_COMPUTE_PIPELINE_STATE_DESC {
                        pRootSignature: std::mem::transmute_copy(&root),
                        CS: D3D12_SHADER_BYTECODE {
                            pShaderBytecode: bytes.as_ptr().cast(),
                            BytecodeLength: bytes.len(),
                        },
                        ..Default::default()
                    })?;
            let batch_bytes = std::slice::from_raw_parts(
                batch_code.GetBufferPointer().cast::<u8>(),
                batch_code.GetBufferSize(),
            );
            let batch_root: ID3D12RootSignature =
                self.device.CreateRootSignature(0, batch_bytes)?;
            let batch_pso: ID3D12PipelineState =
                self.device
                    .CreateComputePipelineState(&D3D12_COMPUTE_PIPELINE_STATE_DESC {
                        pRootSignature: std::mem::transmute_copy(&batch_root),
                        CS: D3D12_SHADER_BYTECODE {
                            pShaderBytecode: batch_bytes.as_ptr().cast(),
                            BytecodeLength: batch_bytes.len(),
                        },
                        ..Default::default()
                    })?;
            // Do not change the logical lane count, CPU verification or
            // either root layout. A failed optional compile is nonfatal.
            let mut auto = stage43_hash_auto() && lanes == 256 && threads == lanes && !self.software;
            #[cfg(feature = "diagnostics")]
            { auto &= !crate::replay::record::on(); }
            let pc_hash = if auto {
                let make = |blob: &ID3DBlob, root: &ID3D12RootSignature| -> windows::core::Result<ID3D12PipelineState> {
                    self.device.CreateComputePipelineState(&D3D12_COMPUTE_PIPELINE_STATE_DESC {
                        pRootSignature: std::mem::transmute_copy(root),
                        CS: D3D12_SHADER_BYTECODE { pShaderBytecode: blob.GetBufferPointer().cast(), BytecodeLength: blob.GetBufferSize() },
                        ..Default::default()
                    })
                };
                match pair(64).and_then(|(a,b)| Ok((make(&a,&root)?,make(&b,&batch_root)?))) {
                    Ok(p) => { tracing::info!("stage43 automatic PC-backed hash geometry enabled"); Some(p) }
                    Err(e) => { tracing::warn!(error = %e, "stage43 alternate hash unavailable; keeping original PSOs"); None }
                }
            } else { None };
            #[cfg(feature = "diagnostics")]
            name(&pso, || crate::replay::play::COMPARE.into());
            #[cfg(feature = "diagnostics")]
            name(&batch_pso, || crate::replay::play::COMPARE_BATCH.into());
            Ok(CardWork {
                sync: vec![list()?],
                check: vec![list()?],
                fetch: list()?,
                root,
                pso,
                batch_root,
                batch_pso,
                pc_hash,
                jobs: (jobs, jobs_data as usize, JOBS),
                jobs_taken: 0,
                job_leases: Default::default(),
                differs: (differs, data as usize, RESULTS),
                local_differs,
                fetched: None,
                taken: 0,
                result_leases: Default::default(),
                out: 0,
            })
        }
    }

    /// Before a submission's lists run, for copies in the card's memory
    /// ([`crate::shadow::cards`]): what changed on their CPU side since
    /// the last submission goes to their card side (a list of ours, run
    /// now; the submission's lists follow it on the queue), and the ranges
    /// this submission's shaders may write get a compare to run after its
    /// lists. `None` if there is nothing to do.
    ///
    /// `flown`: the submission is sent ahead with [`relay`]. Its compare
    /// then stores the hashes it makes (see [`flagged_pieces`] and
    /// `relay`).
    /// `picked`: ranges that may be written too, and ranges to look at
    /// (`crate::picked`).
    fn card_before(
        &self,
        declared: &[Declared],
        picked: &crate::picked::Ranges,
        flown: bool,
        descriptor_proof: bool,
    ) -> Option<CardPlan> {
        // With the relay: the order of the queue is held from here until
        // what is taken is on the queue, and the taking is numbered.
        let mut order = relay().then(|| QUEUE_ORDER.lock().unwrap_or_else(|e| e.into_inner()));
        let take = self.card_take(declared, picked, order.as_deref_mut(), descriptor_proof)?;
        self.card_record(take, order, flown)
    }

    /// [`Host::card_before`]'s first half: what changed on the copies' CPU
    /// sides is taken, numbered with `order` (the order of the queue, which
    /// the caller holds), with its bytes as they are now ([`send`]); copies
    /// declared for the first time get the buffers of their hashes.
    fn card_take(
        &self,
        declared: &[Declared],
        picked: &crate::picked::Ranges,
        order: Option<&mut u64>,
        descriptor_proof: bool,
    ) -> Option<CardTake> {
        use std::sync::Arc;
        if !crate::shadow::cards() {
            return None;
        }
        // The ranges this submission's shaders may write, per copy.
        let declared: Vec<Declared> = declared
            .iter()
            .filter(|(shadow, _)| shadow.carded())
            .cloned()
            .collect();
        let declared = if crate::picked::lands() {
            crate::picked::with(declared, &picked.written)
        } else {
            declared
        };
        // (Of a copy with a declared range here, that says it.)
        let looked: Vec<crate::picked::Range> = picked
            .looked
            .iter()
            .filter(|l| !declared.iter().any(|(s, _)| Arc::ptr_eq(s, &l.0)))
            .cloned()
            .collect();
        let sent_as = match order {
            Some(order) => {
                *order += 1;
                *order
            }
            None => 0,
        };
        let gathering = crate::timeline::span("copies in the card's memory: what changed");
        let mut dirty = crate::shadow::card_dirty(sent_as);
        let mut in_dirty: Option<std::collections::HashSet<usize>> = None;
        gathering.end();
        if declared.is_empty() && dirty.is_empty() && looked.is_empty() {
            return None;
        }
        // (Not under CARD_WORK's lock, which the thread that sends holds while
        // it records: the work is made once, before any copy is the card's.)
        if !self.card_ready() {
            if crate::shadow::unwatched_diff_enabled() {
                for (shadow, ranges) in &dirty {
                    shadow.note_unwatched_upload(ranges, false);
                }
            }
            return None;
        }
        // A copy whose shader writes are declared for the first time gets
        // its bytes from before, whole.
        let mut whole: Vec<Arc<crate::shadow::Shadow>> = Vec::new();
        for shadow in declared
            .iter()
            .map(|d| &d.0)
            .chain(looked.iter().map(|l| &l.0))
        {
            if shadow.card_make_before(|size| {
                let before = self.uav_buffer(crate::shadow::card_hash_bytes(size))?;
                name(&before, || {
                    "title buffer on the card, hashes of its pieces".into()
                });
                Some(before)
            }) {
                whole.push(shadow.clone());
                let set = in_dirty.get_or_insert_with(|| dirty.iter().map(|(s, _)| Arc::as_ptr(s) as usize).collect());
                if set.insert(Arc::as_ptr(shadow) as usize) {
                    dirty.push((shadow.clone(), Vec::new()));
                }
            }
        }
        if lazy_card_hashes() {
            // Extra entries have no upload bytes. They provide a place in
            // the ordered sync list for newly requested hash baselines.
            for (shadow, ranges) in &declared {
                if shadow.card_hash_needs_baseline(ranges)
                    && !dirty.iter().any(|(s, _)| Arc::ptr_eq(s, shadow))
                {
                    dirty.push((shadow.clone(), Vec::new()));
                }
            }
        }
        // The bytes as they are now, whatever later submissions put there.
        let taking = crate::timeline::span("copies in the card's memory: taken");
        let own = if send::own() {
            send::take(self, &dirty)
        } else {
            None
        };
        taking.end();
        Some(CardTake {
            declared,
            looked,
            sent_as,
            dirty,
            whole,
            own,
            descriptor_proof,
        })
    }

    /// [`Host::card_before`]'s second half: the list that sends what was
    /// taken goes to the queue (`order`, if held, is let go once it is
    /// there), and the compare of the declared ranges is recorded.
    fn card_record(
        &self,
        take: CardTake,
        order: Option<std::sync::MutexGuard<'_, u64>>,
        flown: bool,
    ) -> Option<CardPlan> {
        use std::sync::Arc;
        let CardTake {
            declared,
            looked,
            sent_as,
            dirty,
            whole,
            own,
            descriptor_proof,
        } = take;
        let mut work = CARD_WORK.lock().unwrap_or_else(|e| e.into_inner());
        let work = work.as_mut()?;
        let indexed_arena = stage25_retired_arena();
        let result_capacity = (work.differs.2 / 4) as u32;
        let job_capacity = (work.jobs.2 / 8) as u32;
        let (result_begin, result_cap) = if indexed_arena {
            work.result_leases.largest_gap(result_capacity)
        } else { (work.taken, result_capacity) };
        let (job_begin, jobs_cap) = if indexed_arena {
            work.job_leases.largest_gap(job_capacity)
        } else { (work.jobs_taken, job_capacity) };
        work.jobs_taken = job_begin;
        let mut used: Vec<(bool, Prelude)> = Vec::new();
        let mut looks = None;
        let mut phase_times = phase_times::take(self);
        let tracker = descriptor_dirty();
        let descriptor = tracker.is_some();
        let dirty_gpu = tracker.map_or_else(
            || {
                if victory_shader::emit::dirty_descriptor_audit() {
                    0
                } else {
                    crate::memory::dirty_gpu()
                }
            },
            |d| d.gpu,
        );
        let audit = card_any_dirty_audit();
        // All ordinary title commands follow this prelude on the same
        // native queue. Reset before any writes of this plan, not from CPU.
        if !dirty.is_empty() || descriptor {
            let Some(sync) = work.sync.pop().or_else(|| self.make_prelude()) else {
                fail(format_args!(
                    "no host list to bring host copies in the card's memory up to date"
                ));
            };
            let _recording = crate::timeline::span("copies in the card's memory: the list");
            let recording_began = std::time::Instant::now();
            let (allocator, list) = &sync;
            // SAFETY: the list's last run finished (it ran ahead of a
            // submission that was waited for, and came back after that);
            // live buffers, and the ranges lie in them.
            let recorded = unsafe {
                (|| -> windows::core::Result<()> {
                    allocator.Reset()?;
                    list.Reset(allocator, None)?;
                    if let Some(t) = phase_times.as_mut() {
                        t.begin_sync(list);
                    }
                    if let Some(d) = tracker {
                        let bytes = if d.initialized.swap(true, Ordering::Relaxed) {
                            DESCRIPTOR_BITMAP_BYTES
                        } else {
                            DESCRIPTOR_BITMAP_BYTES + DESCRIPTOR_COUNTER_BYTES
                        };
                        list.ResourceBarrier(&[transition(
                            &d.buffer,
                            D3D12_RESOURCE_STATE_COMMON,
                            D3D12_RESOURCE_STATE_COPY_DEST,
                        )]);
                        list.CopyBufferRegion(&d.buffer, 0, &d.zero, 0, bytes);
                        list.ResourceBarrier(&[transition(
                            &d.buffer,
                            D3D12_RESOURCE_STATE_COPY_DEST,
                            D3D12_RESOURCE_STATE_COMMON,
                        )]);
                    }
                    if !dirty.is_empty() && upcheck::on() {
                        looks = upcheck::record(self, list, &dirty);
                    }
                    // Every copy first, then one barrier call, then every
                    // pass: a wait between each copy and its pass had the
                    // card do them one after the other.
                    let mut sent = Vec::new();
                    let mut transitioned = AddressSet::default();
                    if let Some(own) = &own {
                        own.record(self, list, &dirty, |shadow| {
                            looks.as_ref().is_some_and(|l| l.hold(shadow))
                        });
                    }
                    for (shadow, ranges) in &dirty {
                        let Some((staging, before, _)) = shadow.card_sides() else {
                            continue;
                        };
                        if own.is_none() {
                            for &(a, b) in ranges {
                                list.CopyBufferRegion(
                                    &shadow.buffer,
                                    a as u64,
                                    staging,
                                    a as u64,
                                    (b - a) as u64,
                                );
                            }
                        }
                        let bytes: u64 = ranges.iter().map(|&(a, b)| (b - a) as u64).sum();
                        crate::shadow::CARD_STATS[0].fetch_add(bytes, Ordering::Relaxed);
                        crate::shadow::CARD_STATS[1]
                            .fetch_add(ranges.len() as u64, Ordering::Relaxed);
                        #[cfg(feature = "diagnostics")]
                        traffic::moved(traffic::UP, shadow.span(), ranges.iter().copied());
                        if own.is_none() && before.is_some() && !ranges.is_empty() {
                            let raw = shadow.buffer.as_raw();
                            if transitioned.insert(raw as usize) {
                                sent.push(transition(
                                    &shadow.buffer,
                                    D3D12_RESOURCE_STATE_COPY_DEST,
                                    D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
                                ));
                            }
                        }
                    }
                    if !sent.is_empty() {
                        list.ResourceBarrier(&sent);
                    }
                    if let Some(t) = phase_times.as_ref() {
                        t.stamp(list, 1);
                    }
                    let mut bound_batch: Option<(bool,bool)> = None;
                    let batch_enabled = card_batch();
                    let differs_gpu = work.differs.0.GetGPUVirtualAddress();
                    let jobs_gpu = work.jobs.0.GetGPUVirtualAddress();
                    let whole_set: AddressSet = whole.iter().map(|s| Arc::as_ptr(s) as usize).collect();
                    for (shadow, ranges) in &dirty {
                        let is_whole = whole_set.contains(&(Arc::as_ptr(shadow) as usize));
                        if !lazy_card_hashes() && !is_whole && ranges.is_empty() {
                            continue;
                        }
                        let (Some(before_gpu), size) =
                            (shadow.card_before_gpu(), shadow.card_hash_size())
                        else {
                            continue;
                        };
                        // No twin (it cost the card the copy's size again,
                        // 399 MB in run 75): `before` holds a 128-bit hash
                        // of each 64 KiB piece. The pieces just sent up are
                        // hashed again, all of them the first time; the
                        // compare after the lists hashes the declared
                        // pieces and flags those whose hash is another.
                        let joins = rehash_runs() || own.is_some();
                        let (runs, sorted) = if lazy_card_hashes() {
                            let requested = declared
                                .iter()
                                .find(|(s, _)| Arc::ptr_eq(s, shadow))
                                .map_or(&[][..], |(_, r)| r.as_slice());
                            let runs = shadow.lazy_hash_runs(requested, ranges);
                            let original = if is_whole {
                                u64::from(shadow.card_run(0, usize::MAX).pieces)
                            } else {
                                crate::shadow::joined_piece_runs(
                                    ranges.iter().map(|&(a, b)| shadow.card_run(a, b)).collect(),
                                )
                                .iter()
                                .map(|r| u64::from(r.pieces))
                                .sum()
                            };
                            let actual: u64 = runs.iter().map(|r| u64::from(r.pieces)).sum();
                            LAZY_HASH[0]
                                .fetch_add(original.saturating_sub(actual), Ordering::Relaxed);
                            LAZY_HASH[1]
                                .fetch_add(actual.saturating_sub(original), Ordering::Relaxed);
                            (runs, true)
                        } else if is_whole {
                            (vec![shadow.card_run(0, usize::MAX)], true)
                        } else {
                            // (In order: the next of the same piece, of the
                            // tens of thousands there are, says nothing.)
                            let mut runs: Vec<crate::shadow::CardSpan> = Vec::new();
                            let mut sorted = true;
                            for run in ranges.iter().map(|&(a, b)| shadow.card_run(a, b)) {
                                match runs.last_mut() {
                                    Some(last)
                                        if joins
                                            && run.first >= last.first
                                            && run.first <= last.first + last.pieces =>
                                    {
                                        last.pieces =
                                            last.pieces.max(run.first + run.pieces - last.first);
                                        last.to = last.to.max(run.to);
                                    }
                                    Some(last) => {
                                        if run.first < last.first {
                                            sorted = false;
                                        }
                                        runs.push(run);
                                    }
                                    None => runs.push(run),
                                }
                            }
                            (runs, sorted)
                        };
                        // The same pieces in fewer passes (`rehash_runs`).
                        let runs = if joins && !sorted {
                            crate::shadow::joined_piece_runs(runs)
                        } else {
                            runs
                        };
                        if runs.is_empty() {
                            continue;
                        }
                        let total_pieces_u64: u64 = runs.iter().map(|r| u64::from(r.pieces)).sum();
                        if total_pieces_u64 == 0 {
                            continue;
                        }
                        CARD_PASSES[1].fetch_add(total_pieces_u64, Ordering::Relaxed);
                        let batch_pieces = (batch_enabled && runs.len() > 1)
                            .then(|| u32::try_from(total_pieces_u64).ok())
                            .flatten()
                            .filter(|&t| {
                                let fits = t <= jobs_cap - work.jobs_taken;
                                if !fits && retirement::detailed() { ARENA_JOB_FALLBACK.fetch_add(1, Ordering::Relaxed); }
                                fits
                            });
                        if let Some(total_pieces) = batch_pieces {
                            let folded = work.folded(shadow, size, u64::from(total_pieces));
                            if bound_batch != Some((true,folded)) {
                                list.SetComputeRootSignature(&work.batch_root);
                                list.SetPipelineState(work.hash_pso(true,folded));
                                list.SetComputeRootShaderResourceView(2, jobs_gpu);
                                list.SetComputeRootUnorderedAccessView(4, differs_gpu);
                                if audit {
                                    list.SetComputeRootUnorderedAccessView(
                                        5,
                                        if dirty_gpu != 0 {
                                            dirty_gpu
                                        } else {
                                            differs_gpu
                                        },
                                    );
                                }
                                bound_batch = Some((true,folded));
                            }
                            list.SetComputeRootShaderResourceView(1, shadow.buffer_gpu());
                            list.SetComputeRootUnorderedAccessView(3, before_gpu);
                            let first_job = work.jobs_taken;
                            let mut out = (work.jobs.1 as *mut [u32; 2]).add(first_job as usize);
                            for run in &runs {
                                for p in 0..run.pieces {
                                    out.write([run.first + p, 0]);
                                    out = out.add(1);
                                }
                            }
                            work.jobs_taken = first_job + total_pieces;
                            let dispatches = card_batch_pass(
                                list,
                                runs[0].skew,
                                size as u32,
                                first_job,
                                total_pieces,
                                0,
                                (0, 0),
                            );
                            CARD_PASSES[0].fetch_add(dispatches, Ordering::Relaxed);
                        } else {
                            let folded = runs.len() == 1 && work.folded(shadow, size, total_pieces_u64);
                            if bound_batch != Some((false,folded)) {
                                list.SetComputeRootSignature(&work.root);
                                list.SetPipelineState(work.hash_pso(false,folded));
                                list.SetComputeRootUnorderedAccessView(3, differs_gpu);
                                if audit {
                                    list.SetComputeRootUnorderedAccessView(
                                        4,
                                        if dirty_gpu != 0 {
                                            dirty_gpu
                                        } else {
                                            differs_gpu
                                        },
                                    );
                                }
                                bound_batch = Some((false,folded));
                            }
                            list.SetComputeRootShaderResourceView(1, shadow.buffer_gpu());
                            list.SetComputeRootUnorderedAccessView(2, before_gpu);
                            CARD_PASSES[0].fetch_add(runs.len() as u64, Ordering::Relaxed);
                            for run in runs {
                                card_pass(list, &run, size as u32, 0, 0, (0, 0));
                            }
                        }
                    }
                    if let Some(t) = phase_times.as_ref() {
                        t.end_sync(list);
                    }
                    let closing = std::time::Instant::now();
                    list.Close()?;
                    self.queue.ExecuteCommandLists(&[Some(list.cast()?)]);
                    SEND_RECORDING[3].fetch_add(closing.elapsed().as_micros() as u64, Ordering::Relaxed);
                    Ok(())
                })()
            };
            let sent = recorded.is_ok();
            // (The list of sends up, recorded and handed to the queue: what one
            // dispatch for the small runs could spare of the submitting thread.)
            SEND_RECORDING[0].fetch_add(1, Ordering::Relaxed);
            SEND_RECORDING[1].fetch_add(dirty.len() as u64, Ordering::Relaxed);
            SEND_RECORDING[2].fetch_add(recording_began.elapsed().as_micros() as u64, Ordering::Relaxed);
            if let Err(e) = recorded {
                fail(format_args!(
                    "host copies in the card's memory could not be brought up to date ({e})"
                ));
            }
            // Kept as the copy's baseline only for an upload that went to the card in a list of
            // our own; one that did not reach it loses the baseline.
            if crate::shadow::unwatched_diff_enabled() {
                let reached = sent && own.is_some();
                for (shadow, ranges) in &dirty {
                    shadow.note_unwatched_upload(ranges, reached);
                }
            }
            used.push((false, sync));
        }
        drop(order);
        let mut plan = CardPlan {
            result_lease: (result_begin, result_begin),
            job_lease: (job_begin, job_begin),
            phase_times,
            ranges: Vec::new(),
            check: None,
            _synced: dirty.into_iter().map(|(shadow, _)| shadow).collect(),
            lists: used,
            sent_as,
            looks,
            sends: own.map(send::Own::memory),
        };
        // Each byte once, as the copy-back joins the declared ranges. The
        // results go behind those of plans still in the air.
        let mut at = result_begin;
        let cap = result_cap;
        static SHARE: OnceLock<bool> = OnceLock::new();
        let share = *SHARE.get_or_init(|| crate::switch::on("VICTORY_CARD_SHARE_PIECES"));
        let mut saved = 0u64;
        for (shadow, ranges) in &declared {
            let mut slots = crate::card_jobs::Slots::default();
            let mut sorted = ranges.clone();
            sorted.sort_unstable();
            let mut spans: Vec<(usize, usize)> = Vec::new();
            for (from, to) in sorted {
                match spans.last_mut() {
                    Some(last) if from <= last.1 => last.1 = last.1.max(to),
                    _ => spans.push((from, to)),
                }
            }
            let twin = shadow.card_has_before();
            for (from, to) in spans {
                let Some(span) = shadow.card_span(from, to) else {
                    continue;
                };
                let reserved = if twin {
                    slots.reserve(&mut at, cap, span.first, span.pieces, share)
                } else {
                    None
                };
                let (slot, prefix) = reserved.unwrap_or((at, 0));
                let compared = reserved.is_some();
                if twin && !compared && retirement::detailed() {
                    ARENA_FALLBACK.fetch_add(u64::from(span.pieces), Ordering::Relaxed);
                }
                if compared {
                    saved += u64::from(prefix);
                }
                plan.ranges.push(CardRange {
                    shadow: shadow.clone(),
                    declared: (from, to),
                    span,
                    at: slot,
                    compared,
                    compare_prefix: prefix,
                    picked: false,
                });
            }
        }
        for (shadow, from, len) in &looked {
            let twin = shadow.card_has_before();
            if let Some(span) = shadow.card_span(*from, from + len)
                && twin
            {
                if !at.checked_add(span.pieces).is_some_and(|end| end <= cap) {
                    if retirement::detailed() {
                        ARENA_PICKED_SKIPPED.fetch_add(u64::from(span.pieces), Ordering::Relaxed);
                    }
                    continue;
                }
                plan.ranges.push(CardRange {
                    shadow: shadow.clone(),
                    declared: (*from, from + len),
                    span,
                    at,
                    compared: true,
                    compare_prefix: 0,
                    picked: true,
                });
                at += span.pieces;
            }
        }
        work.taken = at;
        if saved != 0 {
            CARD_SHARED_PIECES.fetch_add(saved, Ordering::Relaxed);
        }
        hash_census(&plan.ranges);
        hash_coverage::planned(&plan.ranges, flown);
        if plan.ranges.iter().any(|r| r.job().is_some()) {
            if descriptor {
                DESCRIPTOR_DIRTY_PLANS[0].fetch_add(1, Ordering::Relaxed);
                if descriptor_proof {
                    DESCRIPTOR_DIRTY_PLANS[1].fetch_add(1, Ordering::Relaxed);
                }
            }
            let Some(check) = work.check.pop().or_else(|| self.make_prelude()) else {
                fail(format_args!(
                    "no host list for the compare of host copies in the card's memory"
                ));
            };
            let (allocator, list) = &check;
            // SAFETY: the list's last run finished (its submission was
            // waited for, and it came back after that); live buffers; the
            // compare's own root signature.
            let recorded = unsafe {
                (|| -> windows::core::Result<ID3D12CommandList> {
                    allocator.Reset()?;
                    list.Reset(allocator, None)?;
                    if let Some(t) = plan.phase_times.as_mut() {
                        t.begin_check(list);
                    }
                    // What the submission's shaders wrote, first.
                    list.ResourceBarrier(&[D3D12_RESOURCE_BARRIER {
                        Type: D3D12_RESOURCE_BARRIER_TYPE_UAV,
                        Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
                        Anonymous: D3D12_RESOURCE_BARRIER_0 {
                            UAV: std::mem::ManuallyDrop::new(D3D12_RESOURCE_UAV_BARRIER {
                                pResource: std::mem::ManuallyDrop::new(None),
                            }),
                        },
                    }]);
                    let local_results = work.local_differs.as_ref().zip(card_result_span(
                        result_begin,
                        at,
                        work.differs.2,
                    ));
                    let differs_gpu = if let Some((local, _)) = local_results {
                        list.ResourceBarrier(&[transition(
                            local,
                            D3D12_RESOURCE_STATE_COMMON,
                            D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                        )]);
                        local.GetGPUVirtualAddress()
                    } else {
                        work.differs.0.GetGPUVirtualAddress()
                    };
                    if card_batch() {
                        // Group compared ranges by `(buf_gpu, before_gpu, skew, size, mode)`
                        // for one batched dispatch per copy and mode.
                        #[derive(Clone, Copy, PartialEq, Eq, Hash)]
                        struct BatchKey {
                            buf_gpu: u64,
                            before_gpu: u64,
                            skew: u32,
                            size: u32,
                            mode: u32,
                            gate: (u32, u32),
                        }
                        let mut groups = compare_groups::Groups::for_plan(
                            compare_groups::enabled(), plan.ranges.len());
                        for (idx, r) in plan.ranges.iter().enumerate() {
                            let Some((span, _)) = r.job() else {
                                continue;
                            };
                            let (Some(before_gpu), size) =
                                (r.shadow.card_before_gpu(), r.shadow.card_hash_size())
                            else {
                                continue;
                            };
                            // (What is only looked at keeps its hashes: what
                            // changed there is the next declared range's to land.)
                            let mode = if flown && !r.picked { 2 } else { 1 };
                            let key = BatchKey {
                                buf_gpu: r.shadow.buffer_gpu(),
                                before_gpu,
                                skew: span.skew,
                                size: size as u32,
                                mode,
                                gate: card_dirty_gate(
                                    r,
                                    dirty_gpu,
                                    descriptor,
                                    descriptor_proof && flown,
                                ),
                            };
                            groups.add(key, u64::from(span.pieces), idx);
                        }
                        let jobs_gpu = work.jobs.0.GetGPUVirtualAddress();
                        let mut bound_batch: Option<(bool,bool)> = None;
                        let mut last_bound = (0u64, 0u64);
                        for (key, total_pieces_u64, indices) in groups.finish() {
                            let batch_pieces = (indices.len() > 1)
                                .then(|| u32::try_from(total_pieces_u64).ok())
                                .flatten()
                                .filter(|&t| {
                                    let fits = t <= jobs_cap - work.jobs_taken;
                                    if !fits && retirement::detailed() { ARENA_JOB_FALLBACK.fetch_add(1, Ordering::Relaxed); }
                                    fits
                                });
                            if let Some(total_pieces) = batch_pieces {
                                let folded = work.folded(&plan.ranges[indices[0]].shadow, u64::from(key.size), u64::from(total_pieces));
                                if bound_batch != Some((true,folded)) {
                                    list.SetComputeRootSignature(&work.batch_root);
                                    list.SetPipelineState(work.hash_pso(true,folded));
                                    list.SetComputeRootShaderResourceView(2, jobs_gpu);
                                    list.SetComputeRootUnorderedAccessView(4, differs_gpu);
                                    if audit {
                                        list.SetComputeRootUnorderedAccessView(
                                            5,
                                            if dirty_gpu != 0 {
                                                dirty_gpu
                                            } else {
                                                differs_gpu
                                            },
                                        );
                                    }
                                    bound_batch = Some((true,folded));
                                    last_bound = (0, 0);
                                }
                                if last_bound != (key.buf_gpu, key.before_gpu) {
                                    list.SetComputeRootShaderResourceView(1, key.buf_gpu);
                                    list.SetComputeRootUnorderedAccessView(3, key.before_gpu);
                                    last_bound = (key.buf_gpu, key.before_gpu);
                                }
                                let first_job = work.jobs_taken;
                                let mut out =
                                    (work.jobs.1 as *mut [u32; 2]).add(first_job as usize);
                                for idx in indices {
                                    let (span, at) = plan.ranges[idx].job().expect("compare job");
                                    for p in 0..span.pieces {
                                        out.write([span.first + p, (at + p) * 4]);
                                        out = out.add(1);
                                    }
                                }
                                work.jobs_taken = first_job + total_pieces;
                                let dispatches = card_batch_pass(
                                    list,
                                    key.skew,
                                    key.size,
                                    first_job,
                                    total_pieces,
                                    key.mode,
                                    key.gate,
                                );
                                CARD_PASSES[2].fetch_add(dispatches, Ordering::Relaxed);
                            } else {
                                let folded = indices.len() == 1 && work.folded(&plan.ranges[indices[0]].shadow, u64::from(key.size), total_pieces_u64);
                                if bound_batch != Some((false,folded)) {
                                    list.SetComputeRootSignature(&work.root);
                                    list.SetPipelineState(work.hash_pso(false,folded));
                                    list.SetComputeRootUnorderedAccessView(3, differs_gpu);
                                    if audit {
                                        list.SetComputeRootUnorderedAccessView(
                                            4,
                                            if dirty_gpu != 0 {
                                                dirty_gpu
                                            } else {
                                                differs_gpu
                                            },
                                        );
                                    }
                                    bound_batch = Some((false,folded));
                                    last_bound = (0, 0);
                                }
                                if last_bound != (key.buf_gpu, key.before_gpu) {
                                    list.SetComputeRootShaderResourceView(1, key.buf_gpu);
                                    list.SetComputeRootUnorderedAccessView(2, key.before_gpu);
                                    last_bound = (key.buf_gpu, key.before_gpu);
                                }
                                for idx in indices {
                                    let (span, at) = plan.ranges[idx].job().expect("compare job");
                                    card_pass(list, &span, key.size, at, key.mode, key.gate);
                                    CARD_PASSES[2].fetch_add(1, Ordering::Relaxed);
                                }
                            }
                        }
                    } else {
                        list.SetComputeRootSignature(&work.root);
                        list.SetPipelineState(&work.pso);
                        list.SetComputeRootUnorderedAccessView(3, differs_gpu);
                        if audit {
                            list.SetComputeRootUnorderedAccessView(
                                4,
                                if dirty_gpu != 0 {
                                    dirty_gpu
                                } else {
                                    differs_gpu
                                },
                            );
                        }
                        let mut last_bound = (0u64, 0u64);
                        for r in &plan.ranges {
                            let Some((span, at)) = r.job() else {
                                continue;
                            };
                            let (Some(before_gpu), size) =
                                (r.shadow.card_before_gpu(), r.shadow.card_hash_size())
                            else {
                                continue;
                            };
                            let buf_gpu = r.shadow.buffer_gpu();
                            if last_bound != (buf_gpu, before_gpu) {
                                list.SetComputeRootShaderResourceView(1, buf_gpu);
                                list.SetComputeRootUnorderedAccessView(2, before_gpu);
                                last_bound = (buf_gpu, before_gpu);
                            }
                            card_pass(
                                list,
                                &span,
                                size as u32,
                                at,
                                if flown && !r.picked { 2 } else { 1 },
                                card_dirty_gate(
                                    r,
                                    dirty_gpu,
                                    descriptor,
                                    descriptor_proof && flown,
                                ),
                            );
                            CARD_PASSES[2].fetch_add(1, Ordering::Relaxed);
                        }
                    }
                    if let Some(t) = plan.phase_times.as_ref() {
                        t.stamp(list, 4);
                    }
                    if let Some(d) = tracker
                        && plan.ranges.iter().any(|r| {
                            r.job().is_some()
                                && !r.picked
                                && r.shadow
                                    .span()
                                    .0
                                    .checked_add(r.shadow.span().1)
                                    .is_some_and(|end| end <= (1u64 << 37))
                        })
                    {
                        // A compare group used the UAV. Publish just the
                        // counter tail, not the 256 KiB bitmap, then decay
                        // both buffers for the next queue-ordered plan.
                        list.ResourceBarrier(&[
                            transition(
                                &d.buffer,
                                D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                                D3D12_RESOURCE_STATE_COPY_SOURCE,
                            ),
                            transition(
                                &d.stats,
                                D3D12_RESOURCE_STATE_COMMON,
                                D3D12_RESOURCE_STATE_COPY_DEST,
                            ),
                        ]);
                        list.CopyBufferRegion(
                            &d.stats,
                            0,
                            &d.buffer,
                            DESCRIPTOR_BITMAP_BYTES,
                            DESCRIPTOR_COUNTER_BYTES,
                        );
                        list.ResourceBarrier(&[
                            transition(
                                &d.buffer,
                                D3D12_RESOURCE_STATE_COPY_SOURCE,
                                D3D12_RESOURCE_STATE_COMMON,
                            ),
                            transition(
                                &d.stats,
                                D3D12_RESOURCE_STATE_COPY_DEST,
                                D3D12_RESOURCE_STATE_COMMON,
                            ),
                        ]);
                    }
                    if let Some((local, (offset, bytes))) = local_results {
                        list.ResourceBarrier(&[
                            transition(
                                local,
                                D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                                D3D12_RESOURCE_STATE_COPY_SOURCE,
                            ),
                            transition(
                                &work.differs.0,
                                D3D12_RESOURCE_STATE_COMMON,
                                D3D12_RESOURCE_STATE_COPY_DEST,
                            ),
                        ]);
                        list.CopyBufferRegion(&work.differs.0, offset, local, offset, bytes);
                        list.ResourceBarrier(&[
                            transition(
                                local,
                                D3D12_RESOURCE_STATE_COPY_SOURCE,
                                D3D12_RESOURCE_STATE_COMMON,
                            ),
                            transition(
                                &work.differs.0,
                                D3D12_RESOURCE_STATE_COPY_DEST,
                                D3D12_RESOURCE_STATE_COMMON,
                            ),
                        ]);
                        CARD_LOCAL_RESULTS[0].fetch_add(1, Ordering::Relaxed);
                        CARD_LOCAL_RESULTS[1].fetch_add(bytes, Ordering::Relaxed);
                    }
                    if let Some(t) = plan.phase_times.as_ref() {
                        t.end_check(list);
                    }
                    list.Close()?;
                    list.cast()
                })()
            };
            match recorded {
                Ok(list) => plan.check = Some(list),
                Err(e) => fail(format_args!(
                    "the compare of host copies in the card's memory could not be recorded ({e})"
                )),
            }
            plan.lists.push((true, check));
        }
        if indexed_arena {
            plan.result_lease = (result_begin, at);
            plan.job_lease = (job_begin, work.jobs_taken);
            work.result_leases.claim(plan.result_lease, result_capacity);
            work.job_leases.claim(plan.job_lease, job_capacity);
            if retirement::detailed() {
                ARENA_LIVE_RESULTS.fetch_max(u64::from(work.result_leases.live()), Ordering::Relaxed);
                ARENA_LIVE_JOBS.fetch_max(u64::from(work.job_leases.live()), Ordering::Relaxed);
                ARENA_LEASES.fetch_add(1, Ordering::Relaxed);
            }
        }
        work.out += 1;
        if retirement::detailed() {
            ARENA_PEAK_RESULTS.fetch_max(u64::from(work.taken), Ordering::Relaxed);
            ARENA_PEAK_JOBS.fetch_max(u64::from(work.jobs_taken), Ordering::Relaxed);
        }
        Some(plan)
    }

    /// With relay: leave half of the result arena available for the next
    /// plan, draining only if the bump tail (legacy) or the largest free
    /// contiguous range (Stage 25) is smaller than that headroom.
    fn card_results_low(&self) -> bool {
        let low = CARD_WORK
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .is_some_and(|work| {
                if stage25_retired_arena() {
                    let capacity = (work.differs.2 / 4) as u32;
                    let (start, end) = work.result_leases.largest_gap(capacity);
                    end - start < capacity / 2
                } else { u64::from(work.taken) * 8 > work.differs.2 }
            });
        if low && retirement::detailed() {
            ARENA_DRAIN_REQUESTS.fetch_add(1, Ordering::Relaxed);
        }
        low
    }

    /// The plan's submission has run and its results were read
    /// ([`Host::card_back`]): its lists are free for the next plan. Called
    /// when nothing of ours is on the card, so the compare's results start
    /// from the beginning again.
    fn card_done(&self, plan: CardPlan) {
        if let Some(t) = plan.phase_times {
            phase_times::done(t);
        }
        if let Some(looks) = plan.looks {
            looks.read();
        }
        if let Some(memory) = plan.sends {
            send::give_back(memory);
        }
        let mut work = CARD_WORK.lock().unwrap_or_else(|e| e.into_inner());
        let Some(work) = work.as_mut() else {
            return;
        };
        for (check, list) in plan.lists {
            if check {
                work.check.push(list)
            } else {
                work.sync.push(list)
            }
        }
        work.out = work.out.saturating_sub(1);
        if stage25_retired_arena() {
            work.result_leases.release(plan.result_lease);
            work.job_leases.release(plan.job_lease);
        }
        // With the relay other plans may be on the card, their results
        // not read yet: the area starts again only when none is out.
        if !relay() || work.out == 0 {
            if stage25_retired_arena() && work.out == 0 {
                debug_assert_eq!(work.result_leases.live(), 0);
                debug_assert_eq!(work.job_leases.live(), 0);
            }
            if retirement::detailed() { ARENA_RESETS.fetch_add(1, Ordering::Relaxed); }
            work.taken = 0;
            work.jobs_taken = 0;
        }
    }

    /// With [`relay_copy`]: the card's copy queue and the list that goes to
    /// it, for the fetches of [`Host::relay_card_back`]; `None` if they could
    /// not be made (said once), and the fetches go to the drawing queue.
    /// Made once, by whoever asks first: the thread that lands flights at
    /// its first fetch, as before, or [`split_send`] before anything is
    /// published, which must know that the fetches will not be on the
    /// drawing queue. Only the thread that lands flights uses the list.
    fn relay_copying(&self) -> Option<&(Prelude, ID3D12CommandQueue)> {
        self.relay_copying
            .get_or_init(|| {
                // SAFETY: plain object creation.
                let made = unsafe {
                    (|| -> windows::core::Result<(Prelude, ID3D12CommandQueue)> {
                        let allocator: ID3D12CommandAllocator = self.device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_COPY)?;
                        let list: ID3D12GraphicsCommandList =
                            self.device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_COPY, &allocator, None)?;
                        list.Close()?;
                        let queue: ID3D12CommandQueue = self.device.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC {
                            Type: D3D12_COMMAND_LIST_TYPE_COPY,
                            Priority: D3D12_COMMAND_QUEUE_PRIORITY_HIGH.0,
                            ..Default::default()
                        })?;
                        Ok(((allocator, list), queue))
                    })()
                };
                made.inspect_err(|e| {
                    tracing::warn!(error = %e, "no copy queue: what shaders wrote to the card's memory is fetched on the drawing queue");
                })
                .ok()
            })
            .as_ref()
    }

    /// The relay's own list, fence, event for [`Host::relay_card_back`].
    fn make_relay_fetch(&self) -> Option<RelayFetch> {
        let copying = if relay_copy() {
            self.relay_copying()
        } else {
            None
        };
        let (list, queue) = match copying {
            Some((list, queue)) => (list.clone(), Some(queue.clone())),
            None => (self.make_prelude()?, None),
        };
        // SAFETY: plain objects of our own.
        unsafe {
            let fence: ID3D12Fence = self.device.CreateFence(0, D3D12_FENCE_FLAG_NONE).ok()?;
            let event = CreateEventW(None, false, false, None).ok()?;
            Some(RelayFetch {
                list,
                queue,
                fence,
                event,
                sent: 0,
                buffer: None,
                suspects: torn::Suspects::default(),
                had: crate::land::Had::default(),
            })
        }
    }

    /// [`relay`], on the thread that lands flights: for the plans of the
    /// flights being landed (the card has run them), the pieces their
    /// compares flagged are fetched, once each, with a list and a wait of
    /// this thread's own, and what shaders wrote in them goes into title
    /// memory (`Shadow::card_merge_relay`). As [`Host::card_back`], but:
    /// no submission lock; a piece flagged under one range of a plan is
    /// fetched under all ([`flagged_pieces`]); the fetch runs behind
    /// whatever was sent meanwhile, so it may bring a later flight's
    /// bytes, which that flight's landing then finds merged already; and
    /// nothing is sent back up. `plans` come with the value signalled behind
    /// their flight. `meanwhile` is called while the fetch is on its way, if
    /// there is one.
    fn relay_card_back(
        &self,
        plans: &[(&CardPlan, u64)],
        fetch: &mut Option<RelayFetch>,
        meanwhile: &mut dyn FnMut(),
    ) {
        use crate::land;
        let gathering = std::time::Instant::now();
        let differs = {
            let work = CARD_WORK.lock().unwrap_or_else(|e| e.into_inner());
            work.as_ref()
                .map(|work| (work.differs.1, (work.differs.2 / 4) as usize))
        };
        let mut pieces: Vec<(std::sync::Arc<crate::shadow::Shadow>, usize, usize, u64)> =
            Vec::new();
        let mut total = 0u64;
        if let (Some(fetch), Some(first)) = (fetch.as_mut(), plans.iter().map(|p| p.1).min()) {
            fetch.had.landing(first);
        }
        // SAFETY: the mapping of the results. The compares of these plans
        // have run, and their dwords are given to no other plan before these
        // are done with (`card_done`).
        let differs = differs.map(|(differs, dwords)| unsafe {
            std::slice::from_raw_parts(differs as *const u32, dwords)
        });
        if let Some(differs) = differs {
            // Pieces caught while a later flight was at them (`torn`).
            let suspects = fetch.as_ref().map(|f| &f.suspects);
            let mut seen = std::collections::HashSet::new();
            for &(plan, behind) in plans {
                hash_coverage::landed(&plan.ranges, differs);
                plan.picked_found(differs);
                plan.gpu_readonly_found(differs);
                let wanted = |r: &CardRange, p: u32| {
                    let flagged = !r.compared || differs.get((r.at + p) as usize).is_none_or(|&d| torn::flagged(d));
                    suspects.map_or(flagged, |s| s.wanted((r.shadow.id(), r.span.first + p), flagged))
                };
                let indexed = retirement::indexed();
                let fetched = if indexed {
                    let mut flagged = Vec::new();
                    for r in plan.ranges.iter().filter(|r| !r.picked) {
                        let copy = std::sync::Arc::as_ptr(&r.shadow) as usize;
                        for p in 0..r.span.pieces {
                            if wanted(r, p) { flagged.push((copy, r.span.first + p)); }
                        }
                    }
                    flagged.sort_unstable();
                    flagged.dedup();
                    flagged
                } else {
                    let flags: Vec<_> = plan.ranges.iter().filter(|r| !r.picked).flat_map(|r| {
                        let wanted = &wanted;
                        (0..r.span.pieces).map(move |p| {
                            (std::sync::Arc::as_ptr(&r.shadow) as usize, r.span.first + p, wanted(r, p))
                        })
                    }).collect();
                    flagged_pieces(&flags)
                };
                for r in plan.ranges.iter().filter(|r| !r.picked) {
                    let copy = std::sync::Arc::as_ptr(&r.shadow) as usize;
                    if upcheck::on() {
                        upcheck::declared(r.shadow.id(), r.span.from as usize, r.span.to as usize);
                    }
                    // Iterate in exactly the old range/piece order, including
                    // pieces flagged by another overlapping range of this plan.
                    let sparse = if indexed {
                        retirement::flagged_in_range(&fetched, copy, r.span.first, r.span.pieces)
                    } else { &[] };
                    let candidates = if indexed { sparse.len() } else { r.span.pieces as usize };
                    for i in 0..candidates {
                        let p = if indexed { sparse[i].1 - r.span.first } else { i as u32 };
                        if !indexed && fetched.binary_search(&(copy, r.span.first + p)).is_err() {
                            continue;
                        }
                        let (lo, hi) = r.shadow.card_piece(&r.span, p);
                        if lo < hi && !seen.contains(&(copy, lo, hi)) {
                            let key = (r.shadow.id(), r.shadow.span().0 as usize + lo, hi - lo);
                            if fetch.as_ref().is_some_and(|f| f.had.holds(behind, key)) {
                                land::count(land::stat::HAD, 1);
                                land::count(land::stat::HAD_BYTES, (hi - lo) as u64);
                                if land::skip_on() {
                                    continue;
                                }
                            }
                            if upcheck::on() {
                                upcheck::fetched(r.shadow.id(), lo);
                            }
                            seen.insert((copy, lo, hi));
                            pieces.push((r.shadow.clone(), lo, hi, total));
                            total += (hi - lo) as u64;
                        }
                    }
                    crate::shadow::CARD_STATS[2]
                        .fetch_add(u64::from(r.span.pieces), Ordering::Relaxed);
                }
            }
        }
        if land::on() {
            // In the order they are landed, each byte of a copy once.
            let keys: Vec<land::Piece> = pieces
                .iter()
                .map(|(shadow, lo, hi, _)| (shadow.id(), shadow.span().0 as usize + lo, hi - lo))
                .collect();
            total = 0;
            pieces = land::ordered(&keys)
                .into_iter()
                .map(|(i, title, len)| {
                    let shadow = &pieces[i].0;
                    let lo = title - shadow.span().0 as usize;
                    let at = total;
                    total += len as u64;
                    (shadow.clone(), lo, lo + len, at)
                })
                .collect();
        }
        land::spent(land::stat::GATHER, gathering);
        if fetch.is_none() {
            *fetch = self.make_relay_fetch();
        }
        // On the copy queue a later flight may be at a piece while it is
        // fetched: the pieces come down whole, to be hashed.
        let check = (torn::on() && fetch.as_ref().is_some_and(|f| f.queue.is_some())).then(|| {
            torn::Check::new(
                plans.iter().map(|p| p.0),
                differs.unwrap_or_default(),
                &mut pieces,
            )
        });
        if let Some(check) = &check {
            total = check.total;
        }
        #[cfg(feature = "diagnostics")]
        for (shadow, lo, hi, _) in &pieces {
            traffic::moved(traffic::FETCHED, shadow.span(), std::iter::once((*lo, *hi)));
        }
        // The sends these flights ran behind, all a fetch on the copy queue
        // is known to have run behind.
        let behind = plans.iter().map(|p| p.0.sent_as).max().unwrap_or(0);
        if pieces.is_empty() {
            // Nothing to fetch: every send so far is older than the next
            // fetch, if that goes to the queue the sends went to.
            let after = match fetch.as_ref().is_some_and(|f| f.queue.is_some()) {
                true => behind,
                false => *QUEUE_ORDER.lock().unwrap_or_else(|e| e.into_inner()),
            };
            crate::shadow::relay_fetched(after);
            return;
        }
        let Some(f) = fetch.as_mut() else {
            fail(format_args!(
                "no list, fence or event to fetch what shaders wrote to the card's memory (VICTORY_RELAY=1)"
            ));
        };
        if f.buffer.as_ref().is_none_or(|b| b.2 < total) {
            let size = total.next_multiple_of(16 << 20);
            f.buffer = self
                .shared_buffer(size)
                .map(|(buffer, data)| (buffer, data as usize, size));
        }
        let Some((buffer, data, _)) = f.buffer.clone() else {
            fail(format_args!(
                "no memory to fetch what shaders wrote to the card's memory ({total} bytes, VICTORY_RELAY=1)"
            ));
        };
        f.sent += 1;
        let ((allocator, list), fence, event, sent) =
            (f.list.clone(), f.fence.clone(), f.event, f.sent);
        let copy_queue = f.queue.clone();
        let waiting = std::time::Instant::now();
        // The flights the fetch runs behind: those in the line by now have
        // been given to the queue. On the copy queue, those landed here.
        let ahead = match copy_queue {
            Some(_) => 0,
            None => line().target,
        };
        // SAFETY: the list's last run was waited for by this thread; live
        // buffers (the copies are held by the plans); the fence and the
        // event are this thread's.
        let ran = unsafe {
            (|| -> windows::core::Result<u64> {
                allocator.Reset()?;
                list.Reset(&allocator, None)?;
                for (shadow, lo, hi, at) in check.as_ref().map_or(&pieces, |c| &c.copies) {
                    list.CopyBufferRegion(
                        &buffer,
                        *at,
                        &shadow.buffer,
                        *lo as u64,
                        (*hi - *lo) as u64,
                    );
                }
                list.Close()?;
                let lists = [Some(list.cast::<ID3D12CommandList>()?)];
                let _fetching = crate::timeline::span("landing: fetching pieces");
                if let Some(queue) = &copy_queue {
                    queue.ExecuteCommandLists(&lists);
                    queue.Signal(&fence, sent)?;
                    meanwhile();
                    fence.SetEventOnCompletion(sent, event)?;
                    #[cfg(feature = "diagnostics")]
                    let _card = crate::timeline::card_wait(None);
                    WaitForSingleObject(event, INFINITE);
                    return Ok(behind);
                }
                // In the order of the queue: the sends of title bytes so
                // far are ahead of this fetch, every later one behind it.
                let order = QUEUE_ORDER.lock().unwrap_or_else(|e| e.into_inner());
                self.queue.ExecuteCommandLists(&lists);
                let after = *order;
                drop(order);
                self.card_sent();
                self.queue.Signal(&fence, sent)?;
                meanwhile();
                fence.SetEventOnCompletion(sent, event)?;
                #[cfg(feature = "diagnostics")]
                let _card = crate::timeline::card_wait(None);
                WaitForSingleObject(event, INFINITE);
                Ok(after)
            })()
        };
        let after = match ran {
            Ok(after) => after,
            Err(e) => fail(format_args!(
                "what shaders wrote to the card's memory could not be fetched ({e}, VICTORY_RELAY=1)"
            )),
        };
        let us = waiting.elapsed().as_micros() as u64;
        RELAY_STATS[3].fetch_add(us, Ordering::Relaxed);
        {
            use crate::shadow::CARD_STATS;
            CARD_STATS[3].fetch_add(pieces.len() as u64, Ordering::Relaxed);
            CARD_STATS[4].fetch_add(total, Ordering::Relaxed);
            CARD_STATS[5].fetch_add(1, Ordering::Relaxed);
            CARD_STATS[6].fetch_add(us, Ordering::Relaxed);
        }
        let merging = std::time::Instant::now();
        let _merging = crate::timeline::span("landing: merging fetched pieces");
        let mut written = 0;
        if land::on() {
            let titles: Vec<(usize, usize)> = pieces
                .iter()
                .map(|(shadow, lo, hi, _)| (shadow.span().0 as usize + lo, hi - lo))
                .collect();
            let jobs = land::jobs(&titles);
            let put = std::sync::atomic::AtomicU64::new(0);
            land::each(jobs.len(), &|j| {
                let working = std::time::Instant::now();
                if let Some(check) = &check {
                    for i in jobs[j].clone() {
                        // SAFETY: as below.
                        unsafe { check.look(i, data) };
                    }
                }
                let mut notes = land::Notes::default();
                for run in
                    pieces[jobs[j].clone()].chunk_by(|a, b| std::sync::Arc::ptr_eq(&a.0, &b.0))
                {
                    let addressed: Vec<(usize, usize, usize)> = run
                        .iter()
                        .map(|(_, lo, hi, at)| (*lo, *hi, data + *at as usize))
                        .collect();
                    // SAFETY: the mapping of the fetched bytes, `total` of
                    // them; the copy into it has run, and the next waits
                    // for this call.
                    put.fetch_add(
                        unsafe { run[0].0.land_card(&addressed, after, &mut notes) },
                        Ordering::Relaxed,
                    );
                }
                notes.flush();
                land::spent(land::stat::CARD_ALL, working);
            });
            land::count(land::stat::JOBS, jobs.len() as u64);
            written = put.into_inner();
        } else {
            let mut title = Vec::new();
            for (i, (shadow, lo, hi, at)) in pieces.iter().enumerate() {
                if let Some(check) = &check {
                    // SAFETY: as below.
                    unsafe { check.look(i, data) };
                }
                // SAFETY: the mapping of the fetched bytes, `total` of them;
                // the copy into it has run.
                let gpu = unsafe {
                    std::slice::from_raw_parts((data + *at as usize) as *const u8, hi - lo)
                };
                let merged = shadow.card_merge_relay(*lo, gpu, after, &mut title);
                shadow.walls_merged(gpu.len(), merged);
                written += merged as u64;
            }
        }
        land::spent(land::stat::CARD, merging);
        COPY_BACK[1].fetch_add(written, Ordering::Relaxed);
        if let Some(f) = fetch.as_mut() {
            if let Some(check) = &check {
                check.done(&mut f.suspects);
            }
            f.had.fetched(
                ahead,
                pieces.iter().map(|(shadow, lo, hi, _)| {
                    (shadow.id(), shadow.span().0 as usize + lo, hi - lo)
                }),
            );
        }
        // Sends up to `after` are of no use to any later merge.
        crate::shadow::relay_fetched(after);
    }

    /// [`relay`], on the thread that lands flights: `items` are the first
    /// things of the line, flights the card has run and what follows them.
    /// What their shaders wrote goes into title memory (copies in the
    /// card's memory first, then the others, each byte once whichever
    /// flights declared it); then every flight's ranges are done with;
    /// then, in the line's order, each flight's read-backs, its
    /// bottom-of-pipe writes and the fence signals behind it. Title memory
    /// is complete before the title is told anything.
    fn relay_land(&self, items: Vec<Late>, fetch: &mut Option<RelayFetch>) {
        #[cfg(feature = "diagnostics")]
        let trace_start = crate::timeline::on().then(crate::timeline::ticks);
        #[cfg(feature = "diagnostics")]
        let mut trace_batch = None;
        let landing = std::time::Instant::now();
        let mut stage = crate::timeline::span("landing: what is to be looked through");
        {
            let flights: Vec<&Flight> = items
                .iter()
                .filter_map(|l| match l {
                    Late::Run(flight) => Some(flight),
                    _ => None,
                })
                .collect();
            if !flights.is_empty() {
                #[cfg(feature = "diagnostics")]
                if let Some(start) = trace_start {
                    trace_batch = Some((start, flights.last().unwrap().fence, flights.len()));
                }
                // SAFETY: a plain query.
                if unsafe { self.device.GetDeviceRemovedReason() }.is_err() {
                    let runs: Vec<&HostList> = flights
                        .iter()
                        .flat_map(|f| f.order.iter().map(|&i| f.lists[i].host()))
                        .collect();
                    fail(format_args!(
                        "host GPU device removed after {} submissions sent ahead (VICTORY_RELAY=1) of {} lists{}{}",
                        flights.len(),
                        runs.len(),
                        self.removal_data(&runs),
                        last_notes(&runs)
                    ));
                }
                let plans: Vec<(&CardPlan, u64)> = flights
                    .iter()
                    .filter_map(|f| Some((f.card.as_ref()?, f.fence)))
                    .collect();
                // (Each byte once: the ranges are joined.)
                let mut back: Vec<Declared> = Vec::new();
                for flight in &flights {
                    for (shadow, ranges) in
                        flight.back.iter().filter(|(shadow, _)| !shadow.carded())
                    {
                        match back
                            .iter_mut()
                            .find(|(s, _)| std::sync::Arc::ptr_eq(s, shadow))
                        {
                            Some((_, all)) => all.extend_from_slice(ranges),
                            None => back.push((shadow.clone(), ranges.clone())),
                        }
                    }
                }
                let mut hand_back = relay_hand_back(&back);
                stage.next("landing: copies in the card's memory");
                self.relay_card_back(&plans, fetch, &mut || {
                    if crate::land::on() {
                        let _looking = crate::timeline::span(
                            "landing: looking through copies, beside the fetch",
                        );
                        hand_back.look(crate::land::stat::SCAN_BESIDE);
                    }
                });
                stage.next("landing: copies in the PC's memory");
                hand_back.merge();
                stage.next("landing: ranges done with");
                let finishing = std::time::Instant::now();
                // Only now, and flight by flight: a range another flight
                // in the air declared too stays closed to refreshes.
                for flight in &flights {
                    for (shadow, ranges) in &flight.back {
                        shadow.copy_back_done(ranges);
                    }
                }
                crate::land::spent(crate::land::stat::DONE, finishing);
                COPY_BACK[0].fetch_add(landing.elapsed().as_micros() as u64, Ordering::Relaxed);
                RELAY_STATS[0].fetch_add(1, Ordering::Relaxed);
                RELAY_STATS[1].fetch_add(flights.len() as u64, Ordering::Relaxed);
            }
        }
        // In the order given: what tells the title the card is done.
        stage.next("landing: read-backs, telling the title");
        let mut last = 0;
        let mut landed = Vec::new();
        let mut telling = std::time::Instant::now();
        for item in items {
            telling = match item {
                Late::Run(mut flight) => {
                    last = flight.number;
                    // (Spans of their own: one timeline had single
                    // frames of 22 and 45 ms in this stage, and nothing said
                    // in which part.)
                    {
                        let _part = crate::timeline::span("landing: read-backs into title memory");
                        for &i in &flight.order {
                            {
                                let _phase = crate::timeline::span("landing: publish readback bytes");
                                retirement::timed(retirement::READBACK, || read_backs(flight.lists[i].host()));
                            }
                            {
                                let _phase = crate::timeline::span("landing: retire pipeline timestamps");
                                retirement::timed(retirement::TIMESTAMPS, || flight.lists[i].host().pipeline_time_completed());
                            }
                        }
                    }
                    if let Some(card) = flight.card {
                        let _part = crate::timeline::span("landing: the card's steps done");
                        retirement::timed(retirement::CARD_DONE, || self.card_done(card));
                    }
                    if let Some(own) = flight.own {
                        let _part = crate::timeline::span("landing: our list landed");
                        retirement::timed(retirement::OWN_DONE, || own.landed());
                    }
                    {
                        let _part = crate::timeline::span("landing: tables released");
                        retirement::timed(retirement::TABLES, || {
                            if retirement::batched_tables() {
                                let mut tables = Vec::new();
                                for detached in &mut flight.lists { detached.take_dynamic_tables(&mut tables); }
                                if !tables.is_sorted_by_key(|&(heap, id, _, _)| (heap, id)) {
                                    tables.sort_by_key(|&(heap, id, _, _)| (heap, id));
                                }
                                crate::descriptor::release_dynamic_batch(tables);
                            }
                            for detached in &mut flight.lists {
                                detached.release_tables();
                            }
                        });
                    }
                    landed.push((flight.lists, flight.order));
                    crate::land::spent(crate::land::stat::READ_BACKS, telling)
                }
                Late::Write(at, what, bytes) => {
                    let _part = crate::timeline::span("landing: a value written for the title");
                    what.write(at as *mut u8, bytes);
                    crate::land::spent(crate::land::stat::TOLD, telling)
                }
                Late::Signal(fence, value) => {
                    let _part = crate::timeline::span("landing: a fence signalled");
                    crate::fence::set(fence as crate::object::This, value);
                    crate::land::spent(crate::land::stat::TOLD, telling)
                }
            };
        }
        if last > 0 {
            FINISHED.store(last, Ordering::Release);
            retirement::timed(retirement::BURY, || bury(last));
        }
        stage.next("landing: the rest");
        retirement::timed(retirement::LOG, || self.log_messages());
        crate::land::spent(crate::land::stat::REST, telling);
        RELAY_STATS[4].fetch_add(landing.elapsed().as_micros() as u64, Ordering::Relaxed);
        retirement::timed(retirement::PUBLISH, || {
            let mut line = line();
            let Line {
                line: items,
                written,
                publications,
                lists,
                settling,
                poke,
                landed: kept,
                in_hand,
                landing,
                ..
            } = &mut *line;
            kept.extend(landed);
            in_hand.clear();
            landing.clear();
            // What is still in the air, from the flights that are.
            written.clear();
            publications.clear();
            *lists = 0;
            let mut ranges = Vec::new();
            for item in items.iter() {
                if let Late::Run(flight) = item {
                    *lists += flight.order.len().max(1);
                    ranges.extend(flight.back.iter().flat_map(|(_, r)| r.iter().copied()));
                    publications.extend_from_slice(&flight.publication_ranges);
                }
            }
            join_ranges(publications, []);
            join_ranges(written, ranges.into_iter().chain(publications.iter().copied()));
            *settling = false;
            // The landed lists are reset, and what queues hold looked at,
            // by the helper thread (they take locks a waiter may hold).
            *poke = true;
        });
        LINE_MOVED.notify_all();
        LINE_LANDED.notify_all();
        #[cfg(feature = "diagnostics")]
        if let Some((start, fence, flights)) = trace_batch {
            crate::timeline::relay_published(start, fence, flights);
        }
    }

    /// After a submission ran, for copies in the card's memory: the pieces
    /// of the declared ranges that the compare found differing (all of a
    /// range it did not compare) are fetched, with one more wait for the
    /// card, and what shaders wrote in them goes into title memory.
    /// `submitted` is the last value signalled on the fence. `seen` holds
    /// the pieces fetched already since the card was last waited for
    /// (several submissions settled together name the same ones).
    fn card_back(
        &self,
        plan: &CardPlan,
        submitted: &mut u64,
        seen: &mut std::collections::HashSet<(usize, usize, usize)>,
    ) {
        if plan.ranges.is_empty() {
            return;
        }
        let mut work = CARD_WORK.lock().unwrap_or_else(|e| e.into_inner());
        let Some(work) = work.as_mut() else {
            return;
        };
        // SAFETY: the mapping of the results, which the compare (it has
        // run) wrote.
        let differs = unsafe {
            std::slice::from_raw_parts(work.differs.1 as *const u32, (work.differs.2 / 4) as usize)
        };
        // The pieces to fetch: the range, the offsets in its copy, and
        // where the bytes come down.
        let mut pieces: Vec<(usize, usize, usize, u64)> = Vec::new();
        let mut total = 0u64;
        hash_coverage::landed(&plan.ranges, differs);
        plan.picked_found(differs);
        plan.gpu_readonly_found(differs);
        for (i, r) in plan.ranges.iter().enumerate().filter(|(_, r)| !r.picked) {
            for p in 0..r.span.pieces {
                if r.compared && !torn::flagged(differs[(r.at + p) as usize]) {
                    continue;
                }
                let (lo, hi) = r.shadow.card_piece(&r.span, p);
                if lo < hi && seen.insert((std::sync::Arc::as_ptr(&r.shadow) as usize, lo, hi)) {
                    pieces.push((i, lo, hi, total));
                    total += (hi - lo) as u64;
                }
            }
            crate::shadow::CARD_STATS[2].fetch_add(u64::from(r.span.pieces), Ordering::Relaxed);
        }
        let mut written = vec![0usize; plan.ranges.len()];
        if !pieces.is_empty() {
            if work.fetched.as_ref().is_none_or(|f| f.2 < total) {
                let size = total.next_multiple_of(16 << 20);
                work.fetched = self
                    .shared_buffer(size)
                    .map(|(buffer, data)| (buffer, data as usize, size));
            }
            let Some((fetched, data, _)) = &work.fetched else {
                fail(format_args!(
                    "no memory to fetch what shaders wrote to the card's memory ({total} bytes)"
                ));
            };
            let waiting = std::time::Instant::now();
            let (allocator, list) = &work.fetch;
            // SAFETY: the list's last run was waited for; live buffers; the
            // fence and event are ours, under the submission lock.
            let ran = unsafe {
                (|| -> windows::core::Result<()> {
                    allocator.Reset()?;
                    list.Reset(allocator, None)?;
                    prof::own_begin(list, prof::OWN_FETCH);
                    for &(i, lo, hi, at) in &pieces {
                        list.CopyBufferRegion(
                            fetched,
                            at,
                            &plan.ranges[i].shadow.buffer,
                            lo as u64,
                            (hi - lo) as u64,
                        );
                    }
                    prof::own_end(list);
                    list.Close()?;
                    self.queue.ExecuteCommandLists(&[Some(list.cast()?)]);
                    self.card_sent();
                    *submitted += 1;
                    self.queue.Signal(&self.fence, *submitted)?;
                    self.fence.SetEventOnCompletion(*submitted, self.event)?;
                    let was_working = working(false);
                    WaitForSingleObject(self.event, INFINITE);
                    stood(waiting);
                    working(was_working);
                    Ok(())
                })()
            };
            if let Err(e) = ran {
                fail(format_args!(
                    "what shaders wrote to the card's memory could not be fetched ({e})"
                ));
            }
            {
                use crate::shadow::CARD_STATS;
                CARD_STATS[3].fetch_add(pieces.len() as u64, Ordering::Relaxed);
                CARD_STATS[4].fetch_add(total, Ordering::Relaxed);
                CARD_STATS[5].fetch_add(1, Ordering::Relaxed);
                CARD_STATS[6].fetch_add(waiting.elapsed().as_micros() as u64, Ordering::Relaxed);
            }
            if wide_merge() && pieces.len() >= 8 {
                // The pieces are apart from one another (each its own bytes
                // of its copy and of title memory): several at a time.
                let fetched = *data;
                let counts: std::sync::Arc<Vec<std::sync::atomic::AtomicUsize>> =
                    std::sync::Arc::new(
                        (0..plan.ranges.len())
                            .map(|_| std::sync::atomic::AtomicUsize::new(0))
                            .collect(),
                    );
                let each = pieces.len().div_ceil(8);
                let jobs: Vec<Box<dyn FnOnce() + Send>> = pieces
                    .chunks(each)
                    .map(|chunk| {
                        let chunk: Vec<(
                            std::sync::Arc<crate::shadow::Shadow>,
                            usize,
                            usize,
                            usize,
                            u64,
                        )> = chunk
                            .iter()
                            .map(|&(i, lo, hi, at)| (plan.ranges[i].shadow.clone(), i, lo, hi, at))
                            .collect();
                        let counts = counts.clone();
                        Box::new(move || {
                            let mut title = Vec::new();
                            for (shadow, i, lo, hi, at) in chunk {
                                // SAFETY: the mapping of the fetched bytes;
                                // the copy into it has run, and the caller
                                // waits for this job.
                                let gpu = unsafe {
                                    std::slice::from_raw_parts(
                                        (fetched + at as usize) as *const u8,
                                        hi - lo,
                                    )
                                };
                                let merged = shadow.card_merge(lo, gpu, &mut title);
                                shadow.walls_merged(gpu.len(), merged);
                                counts[i].fetch_add(merged, Ordering::Relaxed);
                            }
                        }) as Box<dyn FnOnce() + Send>
                    })
                    .collect();
                crate::shadow::wide_run(jobs);
                for (written, count) in written.iter_mut().zip(counts.iter()) {
                    *written += count.load(Ordering::Relaxed);
                }
            } else {
                let mut title = Vec::new();
                for &(i, lo, hi, at) in &pieces {
                    // SAFETY: the mapping of the fetched bytes, `total` of
                    // them; the copy into it has run.
                    let gpu = unsafe {
                        std::slice::from_raw_parts((*data + at as usize) as *const u8, hi - lo)
                    };
                    let merged = plan.ranges[i].shadow.card_merge(lo, gpu, &mut title);
                    plan.ranges[i].shadow.walls_merged(gpu.len(), merged);
                    written[i] += merged;
                }
            }
        }
        for (r, written) in plan.ranges.iter().zip(written) {
            COPY_BACK[1].fetch_add(written as u64, Ordering::Relaxed);
            let (from, to) = r.declared;
            #[cfg(feature = "diagnostics")]
            crate::copystat::compared(from, to - from, written);
            let _ = (from, to);
        }
    }

    /// Runs closed lists and waits for them, and with [`late`] for
    /// everything sent to the card before them, which is settled first.
    pub(crate) fn execute(&self, runs: &[&HostList]) {
        // Behind what the title's queues were given before it.
        crate::queue::before_sync();
        self.execute_publishing(runs, &[]);
    }

    fn execute_publishing(&self, runs: &[&HostList], parts: &[usize]) {
        let mut start = 0;
        loop {
            let tail = &runs[start..];
            let count = linear_readback::first_boundary(tail).unwrap_or(tail.len());
            let end = start + count;
            let cuts: Vec<_> = parts.iter().filter(|&&p| p > start && p < end).map(|p| p - start).collect();
            let _ = self.submit(&runs[start..end], &cuts, false, false);
            if end == runs.len() { return; }
            start = end;
        }
    }

    /// Runs a closed internal upload-only host list synchronously without
    /// draining title queues (`queue::before_sync`), so it is deadlock-safe
    /// when invoked from `VICTORY_THIN=1` worker threads. Settles in-flight
    /// GPU work and waits for the upload list's fence before returning.
    pub(crate) fn execute_sync_internal(&self, list: &HostList) {
        let _ = self.submit(&[list], &[], false, false);
    }

    /// A queue's submission with [`late`]: the host lists `lists`, taken
    /// from the title's, go to the card in `order` and are not waited for.
    /// They join the line of flights and are settled, with the others in
    /// the air, at the next point where what they do can be observed
    /// ([`late`] lists those points); their host lists are reset and kept
    /// for reuse then, as a queue does for the lists it ran.
    pub(crate) fn execute_late(&self, lists: Vec<crate::list::Detached>, order: Vec<usize>) {
        self.execute_parts(lists, order, &[]);
    }

    /// [`Host::execute_late`] of parts of submissions in one: another begins
    /// at each place of `order` in `parts` ([`joins`]).
    pub(crate) fn execute_parts(
        &self,
        lists: Vec<crate::list::Detached>,
        order: Vec<usize>,
        parts: &[usize],
    ) {
        let mut island_budget = 4;
        self.execute_islands(lists, order, parts, &mut island_budget);
    }

    fn execute_islands(
        &self,
        lists: Vec<crate::list::Detached>,
        order: Vec<usize>,
        parts: &[usize],
        island_budget: &mut usize,
    ) {
        if order.is_empty() {
            crate::list::recycle(lists, &order);
            return;
        }
        late_threads();
        // A repeated recording can occur on both sides of a required cut.
        // Retain its slots and backing through every execution in that case.
        let mandatory = if order.len() > 1 {
            let runs: Vec<_> = order.iter().map(|&i| lists[i].host()).collect();
            linear_readback::first_boundary(&runs)
        } else { None };
        if let Some(cut) = mandatory {
            // Use the normal relay on either side when both halves own their lists.
            if order[..cut].iter().any(|i| order[cut..].contains(i)) || *island_budget == 0 {
                let runs: Vec<_> = order.iter().map(|&i| lists[i].host()).collect();
                self.execute_publishing(&runs, parts);
                crate::list::recycle(lists, &order);
                return;
            }
            *island_budget -= 1;
        }
        if let Some((cut, island)) = mandatory.map(|cut| (cut, false)).or_else(|| {
            let runs: Vec<&HostList> = order.iter().map(|&i| lists[i].host()).collect();
            card_steps::cut_for(&runs)
                .map(|cut| (cut, false))
                .or_else(|| {
                    if *island_budget == 0 {
                        None
                    } else {
                        card_steps::island_cut(&runs).map(|cut| (cut, true))
                    }
                })
        }) {
            match split(lists, order, cut) {
                Ok([(lists, order), (more, behind)]) => {
                    if island {
                        *island_budget -= 1;
                        card_steps::island_applied(cut);
                    } else if mandatory.is_none() {
                        card_steps::partition_applied();
                    }
                    let first: Vec<usize> = parts.iter().copied().filter(|&p| p < cut).collect();
                    let second: Vec<usize> = parts
                        .iter()
                        .filter(|&&p| p > cut)
                        .map(|p| p - cut)
                        .collect();
                    self.execute_islands(lists, order, &first, island_budget);
                    self.execute_islands(more, behind, &second, island_budget);
                }
                Err((lists, order)) => self.send_late(lists, order, parts),
            }
            return;
        }
        self.send_late(lists, order, parts);
    }

    fn send_late(&self, lists: Vec<crate::list::Detached>, order: Vec<usize>, parts: &[usize]) {
        let apart = split_send();
        let sent = {
            let runs: Vec<&HostList> = order.iter().map(|&i| lists[i].host()).collect();
            self.submit(&runs, parts, true, apart)
        };
        let Some((mut submitted, sent)) = sent else {
            // (Not reached: a submission sent ahead always comes back.)
            crate::list::recycle(lists, &order);
            return;
        };
        let after = std::time::Instant::now();
        let told = !sent.writes.is_empty();
        let sizes = crate::memory::asked_sizes(order.iter().map(|&i| lists[i].host()));
        let most = {
            let mut line = line();
            let Line {
                line: items,
                written,
                publications,
                lists: flying,
                target,
                ..
            } = &mut *line;
            join_ranges(
                written,
                sent.back
                    .iter()
                    .flat_map(|(_, ranges)| ranges.iter().copied())
                    .chain(sent.publication_ranges.iter().copied()),
            );
            if !sent.publication_ranges.is_empty() { join_ranges(publications, sent.publication_ranges.iter().copied()); }
            *flying += order.len();
            *target = *submitted;
            items.push(Late::Run(Flight {
                number: sent.number,
                fence: *target,
                lists,
                order,
                card: sent.card,
                back: sent.back,
                own: sent.own,
                publication_ranges: sent.publication_ranges,
            }));
            items.extend(
                sent.writes
                    .into_iter()
                    .map(|(at, what, bytes)| Late::Write(at, what, bytes)),
            );
            *flying >= late_most()
        };
        // Published: in the air from here on; the sender sends it.
        if let Some(handoff) = sent.handoff {
            publish(handoff);
        }
        LATE_STATS[0].fetch_add(1, Ordering::Relaxed);
        RELAY_MOVED.notify_one();
        if told && !late_writes() {
            self.settle(&mut submitted, WHY_WRITES);
        } else if sizes {
            self.settle(&mut submitted, WHY_READ);
        } else if most && relay_exact() {
            // Until there are fewer, not until there are none.
            let _ = relay_wait(WHY_MOST, |line| line.lists < late_most());
        } else if most {
            self.settle(&mut submitted, WHY_MOST);
        } else {
            LINE_MOVED.notify_one();
        }
        drop(submitted);
        // Published: the helper thread does it, poked by every landing
        // ([`late_helper`]), and this one goes on to the next submission.
        if !apart {
            let _landing = crate::timeline::span("landed lists reset and given back");
            land();
        }
        AFTER_SEND.fetch_add(after.elapsed().as_nanos() as u64, Ordering::Relaxed);
    }

    /// Sends `list`, a closed list of ours (the present's copy), as a
    /// flight ([`late_free_present`]): not waited for, settled with the
    /// others. The caller keeps the list and does not reset it before the
    /// submission whose number comes back has finished ([`FINISHED`]); 0 if
    /// it ran and was waited for after all.
    fn execute_own(&self, list: &HostList) -> u64 {
        late_threads();
        let Some((submitted, sent)) = self.submit(&[list], &[], true, false) else {
            return 0;
        };
        let number = sent.number;
        {
            let mut line = line();
            let Line {
                line: items,
                written,
                publications,
                lists: flying,
                target,
                ..
            } = &mut *line;
            join_ranges(
                written,
                sent.back
                    .iter()
                    .flat_map(|(_, ranges)| ranges.iter().copied())
                    .chain(sent.publication_ranges.iter().copied()),
            );
            if !sent.publication_ranges.is_empty() { join_ranges(publications, sent.publication_ranges.iter().copied()); }
            *flying += 1;
            *target = *submitted;
            items.push(Late::Run(Flight {
                number,
                fence: *target,
                lists: Vec::new(),
                order: Vec::new(),
                card: sent.card,
                back: sent.back,
                own: sent.own,
                publication_ranges: sent.publication_ranges,
            }));
            items.extend(
                sent.writes
                    .into_iter()
                    .map(|(at, what, bytes)| Late::Write(at, what, bytes)),
            );
        }
        LATE_STATS[0].fetch_add(1, Ordering::Relaxed);
        LINE_MOVED.notify_one();
        RELAY_MOVED.notify_one();
        drop(submitted);
        number
    }

    /// [`sender`]: the rest of [`Host::submit`] for a published submission
    /// ([`split_send`]), without the submission lock.
    fn send_published(&self, mut h: Handoff) {
        let began = std::time::Instant::now();
        let split = Split::begin_sending();
        let mut stage = crate::timeline::span("sending: copies in the card's memory");
        // The compare's results start from the beginning only when no plan
        // is out: until every flight ahead of this one has landed (those
        // published behind it have no plan yet, and only this thread sends
        // them). Ahead of it is every flight with a lower fence value, and
        // each has been sent by now, so the wait ends: the values are given
        // under the submission lock in the order of publishing, this thread
        // sends the published ones in that order, and one sent under the
        // lock (the present's copy, a submission from before the split was
        // switched on) was on the queue before the lock was let go, which is
        // before this one was published. Those hold plans too: left out,
        // their plans stayed out and the results never started again.
        if h.flown && self.card_results_low() {
            let waiting = std::time::Instant::now();
            sender_wait(|line| {
                !line.settling
                    && !line
                        .line
                        .iter()
                        .any(|l| matches!(l, Late::Run(f) if f.fence < h.fence))
            });
            let waited = waiting.elapsed().as_micros() as u64;
            SEND_STATS[2].fetch_add(waited, Ordering::Relaxed);
            if retirement::detailed() { ARENA_WAIT_US.fetch_add(waited, Ordering::Relaxed); }
        }
        let card = h
            .take
            .take()
            .and_then(|take| self.card_record(take, None, h.flown));
        if let Some(check) = card.as_ref().and_then(|c| c.check.clone()) {
            h.lists.push(Some(check));
        }
        // The plan goes with its flight before the card can reach it.
        if let Some(card) = card {
            let mut line = line();
            match line.line.iter_mut().find_map(|l| match l {
                Late::Run(f) if f.number == h.number => Some(f),
                _ => None,
            }) {
                Some(flight) => flight.card = Some(card),
                None => fail(format_args!(
                    "a published submission is not in the line (VICTORY_SUBMIT_SPLIT)"
                )),
            }
        }
        split.part(4);
        stage.next("sending: waiting for the heaps' records");
        let heaps_began = std::time::Instant::now();
        drop(h.heaps);
        if crate::heap_marks::on() {
            crate::heap_marks::heaps_waited(heaps_began.elapsed().as_nanos() as u64);
        }
        // The slots that waited for a texture's host copy, before the
        // lists that may read them run.
        crate::descriptor::make_waiting();
        // The slots its steps on the card fill, after the records.
        if let Some(slots) = h.slots.take() {
            stage.next("sending: the slots steps on the card fill");
            slots.write();
        }
        place_preludes(&mut h.lists, std::mem::take(&mut h.preludes));
        split.part(15);
        stage.next("sending: the lists");
        // When it runs on the card, for the timeline.
        #[cfg(feature = "diagnostics")]
        let stamp = stamps::take();
        #[cfg(feature = "diagnostics")]
        if let Some((ahead, behind)) = stamp.and_then(stamps::lists) {
            h.lists.insert(0, Some(ahead));
            h.lists.push(Some(behind));
            h.firsts.iter_mut().for_each(|first| *first += 1);
        }
        #[cfg(feature = "diagnostics")]
        let sending = crate::timeline::ticks();
        #[cfg(feature = "diagnostics")]
        if let Some([front, behind]) = self.span_lists() {
            h.lists.insert(0, Some(front));
            h.lists.push(Some(behind));
            h.firsts.iter_mut().for_each(|first| *first += 1);
        }
        let cuts: Vec<usize> = h
            .parts
            .iter()
            .filter_map(|&n| h.firsts.get(n).copied())
            .collect();
        // SAFETY: closed lists; the fence is ours, and its value was given
        // under the submission lock, in the order of this thread's sends.
        let signalled = unsafe {
            let mut from = 0;
            for to in cuts.into_iter().chain([h.lists.len()]) {
                self.queue.ExecuteCommandLists(&h.lists[from..to]);
                from = to;
            }
            self.queue.Signal(&self.fence, h.fence)
        };
        awake::sent(&self.device);
        #[cfg(feature = "diagnostics")]
        crate::timeline::sent(
            sending,
            h.fence,
            stamp,
            two_queues::title_kind() == Some(two_queues::COMPUTE),
        );
        self.card_sent();
        if let Err(e) = signalled {
            fail(format_args!(
                "a submission sent ahead could not be followed by a signal ({e})"
            ));
        }
        split.part(5);
        SEND_STATS[0].fetch_add(1, Ordering::Relaxed);
        SEND_STATS[1].fetch_add(began.elapsed().as_micros() as u64, Ordering::Relaxed);
    }

    /// Waits for the card to run every flight in the air ([`late`]) and
    /// does what they left to do, as [`Host::execute`] does for one
    /// submission after its wait: the pieces their shaders wrote in copies
    /// in the card's memory are fetched and merged (each once), the ranges
    /// they declared in the other copies are compared and copied back
    /// (each byte once, whichever flights declared it), and then, in the
    /// order they were given: their bottom-of-pipe writes and the fence
    /// signals behind them. `submitted` is the submission lock's value;
    /// `why` one of the `WHY_` places. Nothing happens if nothing flies.
    ///
    /// Everything in the air is settled, never the first flights alone:
    /// the merge writes the copies' CPU side, which a flight still on the
    /// card may be writing too.
    fn settle(&self, submitted: &mut u64, why: usize) {
        if !late() {
            return;
        }
        if relay() {
            // Nothing is settled here: the thread that lands flights does
            // it, in order, and this waits until nothing is in the air and
            // nothing is being landed. Every point that settled before
            // comes here, so each still sees title memory, fences and
            // bottom-of-pipe values as after a settle.
            let _ = relay_wait(why, |line| line.line.is_empty() && !line.settling);
            return;
        }
        let was_working = working(true);
        let _settling = crate::timeline::span("settling flights");
        let mut counted = false;
        loop {
            let items = {
                let mut line = line();
                if line.line.is_empty() {
                    line.settling = false;
                    line.publications.clear();
                    break;
                }
                line.settling = true;
                line.written.clear();
                line.lists = 0;
                std::mem::take(&mut line.line)
            };
            let flights = items.iter().filter(|i| matches!(i, Late::Run(_))).count();
            if !counted {
                counted = true;
                LATE_STATS[1].fetch_add(1, Ordering::Relaxed);
                LATE_STATS[why].fetch_add(1, Ordering::Relaxed);
            }
            LATE_STATS[11].fetch_add(flights as u64, Ordering::Relaxed);
            if flights > 0 {
                submitting(2, flights);
                let waiting = std::time::Instant::now();
                // SAFETY: the fence and event are ours, under the
                // submission lock; `submitted` is the last value signalled.
                unsafe {
                    match self.fence.SetEventOnCompletion(*submitted, self.event) {
                        Ok(()) => {
                            working(false);
                            #[cfg(feature = "diagnostics")]
                            let _card = crate::timeline::card_wait(Some(*submitted));
                            WaitForSingleObject(self.event, INFINITE);
                            stood(waiting);
                            working(true);
                        }
                        Err(e) => {
                            tracing::warn!(error = %e, "submissions sent ahead not waited for")
                        }
                    }
                }
                let gpu = waiting.elapsed();
                LATE_STATS[12].fetch_add(gpu.as_micros() as u64, Ordering::Relaxed);
                LATE_WAITED[why.min(10)].fetch_add(gpu.as_micros() as u64, Ordering::Relaxed);
                SUBMISSION_US[1].fetch_add(gpu.as_micros() as u64, Ordering::Relaxed);
                #[cfg(feature = "diagnostics")]
                crate::copystat::card_waited(gpu.as_micros() as u64, || {
                    format!("{flights} submissions sent ahead, settled together")
                });
                // SAFETY: a plain query.
                if unsafe { self.device.GetDeviceRemovedReason() }.is_err() {
                    let runs: Vec<&HostList> = items
                        .iter()
                        .filter_map(|i| match i {
                            Late::Run(f) => Some(f),
                            _ => None,
                        })
                        .flat_map(|f| f.order.iter().map(|&i| f.lists[i].host()))
                        .collect();
                    fail(format_args!(
                        "host GPU device removed after {flights} submissions sent ahead (VICTORY_LATE_WAIT=1) of {} lists{}{}",
                        runs.len(),
                        self.removal_data(&runs),
                        last_notes(&runs)
                    ));
                }
                submitting(3, flights);
                let copying = std::time::Instant::now();
                let mut seen = std::collections::HashSet::new();
                let mut back: Vec<Declared> = Vec::new();
                for item in &items {
                    let Late::Run(flight) = item else {
                        continue;
                    };
                    if let Some(card) = &flight.card {
                        self.card_back(card, submitted, &mut seen);
                    }
                    for (shadow, ranges) in &flight.back {
                        match back
                            .iter_mut()
                            .find(|(s, _)| std::sync::Arc::ptr_eq(s, shadow))
                        {
                            Some((_, all)) => {
                                for range in ranges {
                                    if !all.contains(range) {
                                        all.push(*range);
                                    }
                                }
                            }
                            None => back.push((shadow.clone(), ranges.clone())),
                        }
                    }
                }
                hand_back(&back);
                COPY_BACK[0].fetch_add(copying.elapsed().as_micros() as u64, Ordering::Relaxed);
            }
            // In the order given: what tells the title the card is done.
            let mut last = 0;
            let mut landed = Vec::new();
            for item in items {
                match item {
                    Late::Run(mut flight) => {
                        last = flight.number;
                        for &i in &flight.order {
                            read_backs(flight.lists[i].host());
                            flight.lists[i].host().pipeline_time_completed();
                        }
                        if let Some(card) = flight.card {
                            self.card_done(card);
                        }
                        for detached in &mut flight.lists {
                            detached.release_tables();
                        }
                        landed.push((flight.lists, flight.order));
                    }
                    Late::Write(at, what, bytes) => what.write(at as *mut u8, bytes),
                    Late::Signal(fence, value) => {
                        crate::fence::set(fence as crate::object::This, value)
                    }
                }
            }
            if last > 0 {
                FINISHED.store(last, Ordering::Release);
                bury(last);
            }
            line().landed.extend(landed);
        }
        if counted {
            self.log_messages();
            submitting(0, 0);
            // What was settled may be what a queue stands at, and the
            // caller may not be one that looks (a read-back, a present).
            if why != WHY_CARD_DONE {
                line().poke = true;
                LINE_MOVED.notify_one();
            }
        }
        working(was_working);
    }

    /// For a submission of `runs` that refreshes the ranges `stale` of host
    /// copies, which flights may be writing and the title wrote too
    /// ([`stale_under_flights`]): the flights land first. `ranges` are
    /// those of the submission's one asking, which is made again.
    ///
    /// With [`card_steps`] only the flights that declared them: a range of
    /// a copy nobody declared any more is refreshed like any other. What
    /// they landed is title memory written, so everything is asked and
    /// looked at again; what is left after three times waits as before.
    fn settle_stale(
        &self,
        submitted: &mut u64,
        runs: &[&HostList],
        mut stale: Vec<(std::sync::Arc<crate::shadow::Shadow>, usize, usize)>,
        ranges: &[(usize, usize)],
    ) {
        if relay_exact() && card_steps::stage() > 0 {
            for _ in 0..3 {
                #[cfg(feature = "diagnostics")]
                blame_stale(&stale);
                let _ = relay_wait(WHY_STALE, |_| stale.iter().all(|(shadow, from, to)| !shadow.writes_pending_in(*from, *to)));
                crate::watch::ask_once(ranges);
                stale = stale_under_flights(runs);
                if stale.is_empty() {
                    return;
                }
            }
        }
        #[cfg(feature = "diagnostics")]
        blame_stale(&stale);
        self.settle(submitted, WHY_STALE);
        crate::watch::ask_once(ranges);
    }

    /// [`Host::execute`], or with `late` the first half of
    /// [`Host::execute_late`]: the lists are prepared and sent, and what is
    /// to be done once they have run comes back with the submission lock
    /// still held.
    ///
    /// `parts`: the lists of `runs` at which another part begins
    /// ([`joins`]): those go to the queue in calls of their own, one after the
    /// other, as they would have.
    ///
    /// `publish` ([`split_send`], with `late`): the submission is prepared and
    /// published, and the thread that sends submissions sends it
    /// (`Sent::handoff`); else it is sent here, after every one published.
    fn submit<'a>(
        &'a self,
        runs: &[&HostList],
        parts: &[usize],
        late: bool,
        publish: bool,
    ) -> Option<(std::sync::MutexGuard<'a, u64>, Sent)> {
        let called = std::time::Instant::now();
        #[cfg(feature = "diagnostics")]
        crate::copystat::submission_begins();
        // One submission at a time from preparation to copy-back: snapshots
        // and the ranges shaders write are per host copy, not per submission.
        let mut stage = crate::timeline::span("submit: the submission lock");
        let mut submitted = self.submitted.lock().unwrap_or_else(|e| e.into_inner());
        #[cfg(debug_assertions)]
        let _in_submit = InSubmit(IN_SUBMIT.with(|c| c.replace(true)));
        // What goes to the queue from here goes behind what was published
        // (with `VICTORY_SUBMIT_SPLIT` unset nothing ever is, and this
        // returns at once).
        if !publish {
            wait_sent();
        }
        // Upscalings these lists recorded, in submission order: the next
        // present tags the latest (frame generation).
        for run in runs {
            let id = run.take_upscale();
            if id != 0 {
                crate::streamline::submitted(id);
            }
            let id = run.take_hudless();
            if id != 0 {
                crate::streamline::hudless_submitted(id);
            }
        }
        let was_working = working(true);
        submitting(1, runs.len());
        self.video_memory_look();
        // The round of the heaps' records asked for when the title submitted
        // these lists, if that is known (`crate::heap_marks`, 0: not).
        // A readback heap has no GPU representation the prelude may forward.
        // Wait only when this submission consumes or overwrites pending bytes.
        let waited_for_publication = if late && relay() {
            relay_wait(WHY_READ, |line| !linear_readback::conflicts(&line.publications, runs))
        } else if late && linear_readback::conflicts(&line().publications, runs) {
            self.settle(&mut submitted, WHY_READ);
            true
        } else { false };
        let heaps_mark = if late && !waited_for_publication { crate::heap_marks::needed() } else { 0 };
        // Else with [`heap_sync_first`]: the heaps' records begun now, beside
        // the planning of steps done on the card and the look at flights.
        let first_heaps = (late && heaps_mark == 0 && heap_sync_first())
            .then(crate::descriptor::begin_sync_heaps);
        let ahead = Split::begin();
        SPLIT[11].fetch_add(called.elapsed().as_nanos() as u64, Ordering::Relaxed);
        let mut batch = Batch::reused();
        // `VICTORY_ASK_FIRST`: the submission's one asking begun now, on a
        // thread of its own, beside the planning and the look at flights
        // below; it is waited for where it was made before.
        let asked_first = (late && crate::watch::first() && !upcheck::on()).then(|| {
            batch.copy_spans(runs);
            let ranges: Vec<(usize, usize)> = batch
                .spans
                .iter()
                .filter(|s| s.0.asked_ahead())
                .map(|s| (s.1, s.2))
                .collect();
            SPLIT[8].fetch_add(ahead.so_far(), Ordering::Relaxed);
            let guarded = if !crate::watch::guard_first() {
                Vec::new()
            } else if crate::watch::copy_walk_once() {
                batch.guarded.clone()
            } else {
                guarded_refreshes(runs)
            };
            let first = crate::watch::ask_first(ranges, guarded);
            ahead.part(0);
            first
        });
        // Whether flights were settled for the sweep meanwhile.
        let mut settled_for_sweep = false;
        stage.next("submit: steps given to the card");
        // Flights in the air ([`late`]): a submission that is waited for
        // settles them first, one sent ahead only if preparing it reads
        // what they write.
        // Or the reads are done on the card, behind the flights.
        let mut own = if late {
            self.card_steps(runs, publish && off_line())
        } else {
            None
        };
        ahead.part(12);
        stage.next("submit: waiting for flights it reads from");
        let mut waited_for_flights = false;
        // Steps the card took, and copies at their place that need flights' bytes all the same:
        // only until those flights have landed (`VICTORY_PLACED_WAIT`). The heaps' sync begun
        // before is redone only if a flight did land meanwhile: when none was in the way, the
        // wait stood for nothing and the first round saw what there is.
        if let Some(taken) = &own
            && !taken.placed_wait().is_empty()
            && card_steps::wait_for_placed(taken.placed_wait())
        {
            waited_for_flights = true;
        }
        if !late {
            self.settle(&mut submitted, WHY_SYNC);
        } else if own.is_none()
            && let Some(why) = late_blocked(runs)
        {
            waited_for_flights = true;
            if relay_exact() && why == WHY_READ {
                // Only until the flights that may write what is read have
                // landed: their copy-back's end, not the card's other work.
                static RETRY: OnceLock<bool> = OnceLock::new();
                if *RETRY.get_or_init(|| crate::switch::on("VICTORY_CARD_STEPS_RETRY")) {
                    // The first plan may have been refused by a dependency
                    // in an early flight. Replan after that flight lands,
                    // rather than waiting for every reader to be CPU-ready.
                    // Never relax the planner's own dependency checks.
                    for _ in 0..2 {
                        let count = line().lists;
                        if count == 0 {
                            break;
                        }
                        let _ = relay_wait(why, |l| {
                            l.lists < count
                                || (blocked_by(&l.written, runs, false).is_none()
                                    && !card_steps::copied_read(&card_steps::copies(l), runs))
                        });
                        if late_blocked_counted(runs, false) != Some(WHY_READ) {
                            break;
                        }
                        CARD_STEPS_RETRY_STATS[0].fetch_add(1, Ordering::Relaxed);
                        own = self.card_steps(runs, publish && off_line());
                        if own.is_some() {
                            CARD_STEPS_RETRY_STATS[1].fetch_add(1, Ordering::Relaxed);
                            break;
                        }
                    }
                }
                if own.is_none() {
                    let _ = relay_wait(why, |line| {
                        blocked_by(&line.written, runs, false).is_none()
                            && !card_steps::copied_read(&card_steps::copies(line), runs)
                    });
                }
            } else {
                self.settle(&mut submitted, why);
            }
        }
        ahead.part(13);
        // Descriptors the title copied into placed heaps directly, before
        // command lists that index those slots are submitted. (Begun first:
        // again after a wait for flights, whose landings wrote title memory,
        // as the round began here saw them; the first is not waited for.)
        // With a mark (`crate::heap_marks`): that round, unless the
        // submission waited for flights, whose landings came after it.
        let heaps_synced = match first_heaps {
            Some(first) if !waited_for_flights => {
                HEAP_SYNC_FIRST[0].fetch_add(1, Ordering::Relaxed);
                first
            }
            first => {
                if let Some(first) = first {
                    HEAP_SYNC_FIRST[1].fetch_add(1, Ordering::Relaxed);
                    std::mem::forget(first);
                }
                if heaps_mark != 0 && !waited_for_flights {
                    crate::descriptor::begin_sync_heaps_after(heaps_mark)
                } else {
                    crate::descriptor::begin_sync_heaps()
                }
            }
        };
        // That list runs first, and is one of the submission's from here on.
        let with: Vec<&HostList>;
        let has_prelude = own.as_ref().and_then(card_steps::Taken::list).is_some();
        let runs = match own.as_ref().and_then(card_steps::Taken::list) {
            Some(prelude) => {
                with = std::iter::once(prelude)
                    .chain(runs.iter().copied())
                    .collect();
                &with[..]
            }
            None => runs,
        };
        let parts: Vec<usize> = parts
            .iter()
            .map(|&n| n + usize::from(has_prelude))
            .collect();
        // The plan for two queues: the textures' states before the preludes
        // move them.
        let probe = two_queues::on().then(|| two_queues::probe(runs));
        stage.next("submit: the sweep");
        let behind = late && flying();
        // Before this submission counts as started: what the sweep lets go
        // of is named by no list, and nothing runs now (behind flights the
        // sweep waits for a submission that finds none in the air: there is
        // one at every present).
        static SWEPT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        if !behind {
            if upcheck::on() {
                upcheck::at_rest(self);
            }
            sweep();
            SWEPT.store(now_ms(), Ordering::Relaxed);
        } else if late_free_present() && now_ms() > SWEPT.load(Ordering::Relaxed) + 1500 {
            // With the present sent ahead nothing else brings a moment
            // with nothing in the air: one is made for the sweep.
            self.settle(&mut submitted, WHY_SYNC);
            settled_for_sweep = true;
            if upcheck::on() {
                upcheck::at_rest(self);
            }
            sweep();
            SWEPT.store(now_ms(), Ordering::Relaxed);
        }
        let behind = late && flying();
        stage.next("submit: gathering what to ask about");
        // The helpers awake from here to the end (`VICTORY_PASSES_HOT`,
        // `crate::shadow::passes_hot_us`): this submission's passes find
        // them so, the waking overlapping the asking below.
        let _hot = crate::shadow::hot();
        let this_submission = STARTED.fetch_add(1, Ordering::AcqRel) + 1;
        // The ranges shaders write are counted for it (with the relay).
        crate::shadow::preparing(this_submission);
        let started = std::time::Instant::now();
        ahead.part(14);
        #[cfg(feature = "diagnostics")]
        let lock = (started - called).as_micros() as u64;
        #[cfg(feature = "diagnostics")]
        crate::copystat::add(crate::copystat::C::Submissions, 1);
        let mut lists: Vec<Option<ID3D12CommandList>> = Vec::with_capacity(2 * runs.len());
        // Where each run's lists start in `lists`.
        let mut firsts = Vec::with_capacity(runs.len());
        let split = Split::begin();
        // The time a settle of flights takes inside this preparing: the
        // wait for the card and the copy-back have their own places on the
        // frame line (run 92 showed them twice, "preparing" 250 ms for 135).
        let mut settled = std::time::Duration::ZERO;
        // One write-watch asking for everything the submission refreshes
        // (`VICTORY_ASK_ONCE`): per copy, the span of its refreshed ranges.
        if crate::watch::once() {
            // Walked already where the asking was begun first: only the list of steps done on the
            // card, made since, is walked now, if the other lists' steps are as many as then
            // (steps are only ever added). After pull request 291.
            let others: usize = runs.iter().skip(usize::from(own.is_some())).map(|l| l.deferred().copies.len()).sum();
            if crate::watch::copy_walk_once() && asked_first.is_some() && batch.spans_steps == others {
                if let Some(list) = own.as_ref().and_then(card_steps::Taken::list) {
                    batch.copy_spans_first(list);
                }
            } else {
                batch.copy_spans(runs);
            }
            let Batch { spans, ranges, .. } = &mut batch;
            ranges.clear();
            ranges.extend(
                spans
                    .iter()
                    .filter(|s| s.0.asked_ahead())
                    .map(|s| (s.1, s.2)),
            );
            SPLIT[8].fetch_add(split.so_far(), Ordering::Relaxed);
            stage.next("submit: asking the write watch");
            match asked_first {
                // Begun beside the first steps: waited for here. Made again,
                // whole, if flights were waited for or settled since (what
                // they landed is title memory written); else only what it
                // does not hold is asked: the ranges of the list of steps
                // done on the card, which was made after it.
                Some(first) => {
                    first.wait();
                    ASKED_FIRST[0].fetch_add(1, Ordering::Relaxed);
                    if waited_for_flights || settled_for_sweep {
                        ASKED_FIRST[1].fetch_add(1, Ordering::Relaxed);
                        crate::watch::ask_once(&batch.ranges);
                    } else if crate::watch::ask_more(&batch.ranges) {
                        ASKED_FIRST[2].fetch_add(1, Ordering::Relaxed);
                    }
                }
                None => crate::watch::ask_once(&batch.ranges),
            }
            // The view memory its lists refresh, guarded in one go (`crate::watch::guard_ahead`):
            // the refreshes then find it published.
            if crate::watch::copy_walk_once() {
                crate::watch::guard_ahead(&batch.guarded);
            } else {
                crate::watch::guard_ahead(&guarded_refreshes(runs));
            }
            split.part(0);
            stage.next("submit: title bytes under flights' writes");
            // Behind flights: the title wrote memory that a flight's shaders
            // may write too, and this submission refreshes it. The flights
            // are settled, and the asking made again: the copy-back wrote
            // title memory, which other copies of it must see.
            if upcheck::on() {
                upcheck::order(runs);
                if behind {
                    upcheck::reads(runs);
                }
            }
            let stale = if behind {
                batch.stale_under_flights()
            } else {
                Vec::new()
            };
            if !stale.is_empty() {
                let settling = std::time::Instant::now();
                self.settle_stale(&mut submitted, runs, stale, &batch.ranges);
                settled += settling.elapsed();
            }
        } else if behind && !stale_under_flights(runs).is_empty() {
            let settling = std::time::Instant::now();
            self.settle(&mut submitted, WHY_STALE);
            settled += settling.elapsed();
        }
        split.part(1);
        // What flights in the air may write.
        let air = line().written.clone();
        stage.next("submit: refreshes ahead of writes");
        if refresh_front() {
            batch.refresh_front(runs, &parts);
        } else if ahead_of_writes() {
            batch.refresh_ahead(runs, |list, i| {
                own.as_ref().is_some_and(|own| own.takes(list, i))
            });
        }
        stage.next("submit: the lists' steps");
        let mirrors = place::MirrorPlan::for_runs(runs);
        let away = prelude_away()
            && runs.iter().enumerate().all(|(i, a)| runs[..i].iter().all(|b| !std::ptr::eq(*a, *b)));
        let mut preludes: Vec<(usize, Recording)> = Vec::new();
        let own_aside = own.as_ref().filter(|own| own.aside()).and_then(card_steps::Taken::list);
        let mut own_aside_at = None;
        for list in runs {
            batch.list_number += 1;
            list.run_deferred(&mut batch, &air, own.as_ref(), &mirrors);
            if list.has_prelude_uploads.load(Ordering::Relaxed) {
                batch.flush_copy();
            }
            firsts.push(lists.len());
            // (None unless `VICTORY_PRELUDE_UPLOADS=1`.)
            let uploads = list.prelude_uploads(&mut batch);
            if away {
                if let Some(work) = list.prelude_work(uploads) {
                    preludes.push((lists.len(), record_away(work)));
                    lists.push(None);
                }
            } else if let Some(prelude) = list.prelude(uploads) {
                lists.push(Some(prelude));
            }
            if own_aside.is_some_and(|own| std::ptr::eq(own, *list)) {
                own_aside_at = Some(lists.len());
                lists.push(None);
            } else {
                lists.push(list.list.cast().ok());
            }
        }
        batch.fill();
        stage.next("submit: the last refreshes");
        batch.flush();
        crate::watch::ask_once_end();
        split.part(2);
        stage.next("submit: snapshots");
        // The snapshots of the ranges shaders may write, if they were left
        // for now (`crate::shadow::wide_back`): the refreshes are done, the
        // lists have not gone to the card.
        {
            #[cfg(feature = "diagnostics")]
            let snapshots = std::time::Instant::now();
            crate::shadow::take_snapshots();
            #[cfg(feature = "diagnostics")]
            crate::copystat::add(
                crate::copystat::C::SnapshotUs,
                snapshots.elapsed().as_micros() as u64,
            );
        }
        split.part(3);
        stage.next("submit: copies in the card's memory");
        // Copies in the card's memory: what changed on their CPU side goes
        // up ahead of the lists, and a compare of what the shaders may
        // write follows them in the same submission.
        let flown = late && relay();
        // (Published: the thread that sends it waits, for the flights it sent.)
        if flown && !publish && self.card_results_low() {
            let settling = std::time::Instant::now();
            self.settle(&mut submitted, WHY_MOST);
            let elapsed = settling.elapsed();
            settled += elapsed;
            if retirement::detailed() { ARENA_WAIT_US.fetch_add(elapsed.as_micros() as u64, Ordering::Relaxed); }
        }
        // What shaders may write through views they pick: last, so that no
        // refresh of this submission leaves it alone.
        let picked = crate::picked::declare(runs);
        for (shadow, at, len) in &picked.written {
            shadow.writing(*at, *len);
        }
        let declared = declared_writes(runs);
        let descriptor_proof = descriptor_dirty_proof(runs);
        // Published: what goes up is taken here, before the next
        // submission's steps and refreshes write the CPU sides ([`send`]);
        // the list that sends it is recorded by the thread that sends.
        let (card, take) = if publish {
            (
                None,
                self.card_take(
                    &declared,
                    &picked,
                    Some(&mut *QUEUE_ORDER.lock().unwrap_or_else(|e| e.into_inner())),
                    descriptor_proof,
                ),
            )
        } else {
            (
                self.card_before(&declared, &picked, flown, descriptor_proof),
                None,
            )
        };
        if let Some(probe) = probe {
            let finished = FINISHED.load(Ordering::Acquire);
            let carded = card.is_some() || take.is_some();
            two_queues::place(
                probe,
                this_submission,
                carded,
                has_prelude,
                runs.len(),
                finished,
            );
        }
        // The sends are taken: from here on the references hold what the
        // copies in the lists put.
        for (shadow, at, bytes) in batch.placed.drain(..) {
            shadow.placed_copy(at, &bytes);
        }
        if let Some(check) = card.as_ref().and_then(|c| c.check.clone()) {
            lists.push(Some(check));
        }
        // Tiled windows (`VICTORY_WINDOWS_TILED`): the pages given tiles while
        // this submission was prepared are mapped now, on this thread and
        // ahead of its lists in the queue, also when another thread is to
        // send them (published).
        if crate::shadow::windows_tiled() {
            crate::tilepool::map_pending();
        }
        split.part(4);
        // The list of steps done on the card that the helper records
        // (`card_steps::aside`): waited for and closed here, on this thread
        // (`HostList::close`), before anything sends it; only then is its
        // command list taken.
        if let (Some(at), Some(own)) = (own_aside_at, own.as_ref()) {
            let _waiting = crate::timeline::span("submit: the steps on the card, recorded aside");
            lists[at] = own.command_list();
        }
        if publish {
            // Its fence value now, under the lock: what is sent later, by
            // any thread, signals a higher one.
            *submitted += 1;
            let back = crate::picked::with(declared, &picked.written);
            let publication_ranges = linear_readback::pending(runs);
            let writes = runs
                .iter()
                .flat_map(|l| l.deferred().writes.clone())
                .collect();
            SUBMISSION_US[0].fetch_add(
                started.elapsed().saturating_sub(settled).as_micros() as u64,
                Ordering::Relaxed,
            );
            submitting(0, 0);
            #[cfg(feature = "diagnostics")]
            crate::copystat::submission_ends(lock);
            let handoff = Handoff {
                number: this_submission,
                fence: *submitted,
                lists,
                preludes,
                firsts,
                parts,
                take,
                flown,
                heaps: heaps_synced,
                slots: own.as_mut().and_then(card_steps::Taken::slots),
            };
            let sent = Sent {
                number: this_submission,
                card: None,
                back,
                own,
                publication_ranges,
                writes,
                handoff: Some(Box::new(handoff)),
            };
            batch.give_back();
            working(was_working);
            return Some((submitted, sent));
        }
        stage.next("submit: waiting for the heaps' records");
        let heaps_began = std::time::Instant::now();
        drop(heaps_synced);
        if crate::heap_marks::on() {
            crate::heap_marks::heaps_waited(heaps_began.elapsed().as_nanos() as u64);
        }
        // The slots that waited for a texture's host copy, before the
        // lists that may read them run.
        crate::descriptor::make_waiting();
        place_preludes(&mut lists, preludes);
        crate::heapfeed::flush(self);
        split.part(15);
        let prepared = std::time::Instant::now();
        stage.next("submit: sending");
        // When it runs on the card, for the timeline.
        #[cfg(feature = "diagnostics")]
        let stamp = stamps::take();
        #[cfg(feature = "diagnostics")]
        if let Some((ahead, behind)) = stamp.and_then(stamps::lists) {
            lists.insert(0, Some(ahead));
            lists.push(Some(behind));
            firsts.iter_mut().for_each(|first| *first += 1);
        }
        #[cfg(feature = "diagnostics")]
        let sending = crate::timeline::ticks();
        if late {
            *submitted += 1;
            #[cfg(feature = "diagnostics")]
            if let Some([front, behind]) = self.span_lists() {
                lists.insert(0, Some(front));
                lists.push(Some(behind));
                firsts.iter_mut().for_each(|first| *first += 1);
            }
            let mut cuts: Vec<usize> = parts
                .iter()
                .filter_map(|&n| firsts.get(n).copied())
                .collect();
            // `VICTORY_SPLIT_SUBMIT`: the same cut at every Nth run's first
            // list as in order, so one call does not name a whole
            // submission's memory at once.
            if let n @ 1.. = split_submit() {
                cuts.extend(firsts.iter().copied().skip(n).step_by(n));
                cuts.retain(|&c| c > 0 && c < lists.len());
                cuts.sort_unstable();
                cuts.dedup();
            }
            // (Anything a tiled window asked for since, mapped ahead.)
            if crate::shadow::windows_tiled() {
                crate::tilepool::map_pending();
            }
            // SAFETY: closed lists; the fence is ours.
            let signalled = unsafe {
                let mut from = 0;
                for to in cuts.into_iter().chain([lists.len()]) {
                    self.queue.ExecuteCommandLists(&lists[from..to]);
                    from = to;
                }
                self.queue.Signal(&self.fence, *submitted)
            };
            awake::sent(&self.device);
            #[cfg(feature = "diagnostics")]
            crate::timeline::sent(
                sending,
                *submitted,
                stamp,
                two_queues::title_kind() == Some(two_queues::COMPUTE),
            );
            self.card_sent();
            stage.next("submit: noting what is in the air");
            if let Err(e) = signalled {
                fail(format_args!(
                    "a submission sent ahead could not be followed by a signal ({e})"
                ));
            }
            split.part(5);
            let back = crate::picked::with(declared, &picked.written);
            let publication_ranges = linear_readback::pending(runs);
            let writes = runs
                .iter()
                .flat_map(|l| l.deferred().writes.clone())
                .collect();
            SUBMISSION_US[0].fetch_add(
                (prepared - started).saturating_sub(settled).as_micros() as u64,
                Ordering::Relaxed,
            );
            submitting(0, 0);
            #[cfg(feature = "diagnostics")]
            crate::copystat::submission_ends(lock);
            let sent = Sent {
                number: this_submission,
                card,
                back,
                own,
                publication_ranges,
                writes,
                handoff: None,
            };
            batch.give_back();
            working(was_working);
            return Some((submitted, sent));
        }
        // Diagnostics: each list on its own, timed (`VICTORY_GPU_TIMING`).
        #[cfg(feature = "diagnostics")]
        let groups: Vec<&[Option<ID3D12CommandList>]> = if timing() {
            firsts
                .iter()
                .zip(firsts.iter().skip(1).chain([&lists.len()]))
                .map(|(&a, &b)| &lists[a..b])
                .collect()
        } else {
            vec![&lists[..]]
        };
        #[cfg(not(feature = "diagnostics"))]
        let groups = [&lists[..]];
        submitting(2, runs.len());
        // `VICTORY_SPLIT_SUBMIT`: where the one call for all is cut (only
        // when the lists go as one group, not in a timing run).
        let cuts: Vec<usize> = match split_submit() {
            0 => Vec::new(),
            _ if groups.len() != 1 => Vec::new(),
            n => firsts
                .iter()
                .copied()
                .skip(n)
                .step_by(n)
                .filter(|&c| c > 0 && c < lists.len())
                .collect(),
        };
        for (i, group) in groups.iter().enumerate() {
            *submitted += 1;
            let started = std::time::Instant::now();
            // (Anything a tiled window asked for since, mapped ahead.)
            if crate::shadow::windows_tiled() {
                crate::tilepool::map_pending();
            }
            // SAFETY: closed lists; the fence and event are ours.
            unsafe {
                if cuts.is_empty() || group.len() != lists.len() {
                    self.queue.ExecuteCommandLists(group);
                } else {
                    let mut from = 0;
                    for to in cuts.iter().copied().chain([group.len()]) {
                        self.queue.ExecuteCommandLists(&group[from..to]);
                        from = to;
                    }
                }
                self.card_sent();
                let waited = self
                    .queue
                    .Signal(&self.fence, *submitted)
                    .and_then(|()| self.fence.SetEventOnCompletion(*submitted, self.event));
                #[cfg(feature = "diagnostics")]
                crate::timeline::sent(
                    sending,
                    *submitted,
                    stamp,
                    two_queues::title_kind() == Some(two_queues::COMPUTE),
                );
                match waited {
                    Ok(()) => {
                        working(false);
                        #[cfg(feature = "diagnostics")]
                        let _card = crate::timeline::card_wait(Some(*submitted));
                        WaitForSingleObject(self.event, INFINITE);
                        stood(started);
                        working(true);
                    }
                    Err(e) => tracing::warn!(error = %e, "host submission not waited for"),
                }
            }
            // With timing on each group is one of `runs` (and the compare
            // of copies in the card's memory, with the last): every
            // command's time on the card goes to the sums by pipeline.
            #[cfg(feature = "diagnostics")]
            if timing() {
                // SAFETY: a plain query.
                let frequency = unsafe { self.queue.GetTimestampFrequency() }.unwrap_or(1);
                for (ms, op) in runs[i].slowest(frequency, usize::MAX) {
                    crate::copystat::command_took(&op, ms);
                }
            }
            // A submission of one list was never named here (`groups.len()
            // > 1` was the test): the two 50 ms lists of the gameplay
            // frame, each a submission of its own, printed nothing.
            #[cfg(feature = "diagnostics")]
            if timing() && started.elapsed() > std::time::Duration::from_millis(50) {
                // SAFETY: a plain query.
                let frequency = unsafe { self.queue.GetTimestampFrequency() }.unwrap_or(1);
                let commands = runs[i]
                    .notes
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .len();
                tracing::warn!(
                    ms = started.elapsed().as_millis(),
                    commands,
                    "slow host list"
                );
                for (ms, op) in runs[i].slowest(frequency, 6) {
                    tracing::warn!("slow list command, {ms:.1} ms: {op}");
                }
            }
            let _ = (i, started);
        }
        let _ = &firsts;
        FINISHED.store(this_submission, Ordering::Release);
        bury(this_submission);
        let gpu = prepared.elapsed();
        SUBMISSION_US[0].fetch_add((prepared - started).as_micros() as u64, Ordering::Relaxed);
        SUBMISSION_US[1].fetch_add(gpu.as_micros() as u64, Ordering::Relaxed);
        #[cfg(feature = "diagnostics")]
        crate::copystat::card_waited(gpu.as_micros() as u64, || {
            let pipelines: std::collections::BTreeSet<String> = runs
                .iter()
                .flat_map(|l| {
                    l.pipelines
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .clone()
                })
                .collect();
            let text = format!("{} lists, pipelines {pipelines:?}", runs.len());
            text.chars().take(1200).collect()
        });
        // The host resets a device whose submission runs for about 2 s.
        if gpu > std::time::Duration::from_millis(250) {
            let pipelines: std::collections::BTreeSet<String> = runs
                .iter()
                .flat_map(|l| {
                    l.pipelines
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .clone()
                })
                .collect();
            tracing::warn!(
                ms = gpu.as_millis(),
                lists = runs.len(),
                ?pipelines,
                "slow host submission"
            );
        }
        // SAFETY: a plain query.
        if unsafe { self.device.GetDeviceRemovedReason() }.is_err() {
            fail(format_args!(
                "host GPU device removed after a submission of {} lists{}{}",
                runs.len(),
                self.removal_data(runs),
                last_notes(runs)
            ));
        }
        submitting(3, runs.len());
        stage.next("submit: copying back");
        // What shaders wrote goes back before the bottom-of-pipe writes,
        // which tell the title the GPU is done; each range once per
        // submission, however many dispatches declared it (the world's
        // passes declare the same big ranges dozens of times).
        let copying = std::time::Instant::now();
        // For copies in the card's memory the compare has run there: the
        // pieces that differ are fetched and merged.
        if let Some(card) = &card {
            self.card_back(card, &mut submitted, &mut std::collections::HashSet::new());
        }
        let back = crate::picked::with(declared, &picked.written);
        hand_back(&back);
        if let Some(card) = card {
            self.card_done(card);
        }
        #[cfg(feature = "diagnostics")]
        if !back.is_empty() {
            crate::copystat::add(crate::copystat::C::BackSubmissions, 1);
        }
        // Nothing of this submission goes back to the title: no range of
        // shader writes, no value written when it is done. The wait for
        // such a one is only for order and for what the card still holds.
        #[cfg(feature = "diagnostics")]
        if back.is_empty() && runs.iter().all(|l| l.deferred().writes.is_empty()) {
            use crate::copystat::{C, add};
            add(C::NothingBack, 1);
            add(C::NothingBackUs, gpu.as_micros() as u64);
        }
        COPY_BACK[0].fetch_add(copying.elapsed().as_micros() as u64, Ordering::Relaxed);
        for list in runs {
            // Read backs first: a value written at the bottom of the pipe
            // may be what tells the title that they are there.
            read_backs(list);
            for &(at, what, bytes) in &list.deferred().writes {
                what.write(at as *mut u8, bytes);
            }
        }
        self.log_messages();
        submitting(0, 0);
        #[cfg(feature = "diagnostics")]
        crate::copystat::submission_ends(lock);
        // With the relay: nothing is in the air now, so no fetch still to
        // be merged is older than the sends to card copies so far, and
        // their notes can go.
        if relay() {
            crate::shadow::relay_fetched(*QUEUE_ORDER.lock().unwrap_or_else(|e| e.into_inner()));
        }
        batch.give_back();
        working(was_working);
        None
    }

    /// With `VICTORY_D3D12_DRED`: the faulting address and the allocations
    /// it lies in (by the names we give them) or the title memory copy just
    /// below it; for each list that did not finish, the command it stopped
    /// at and what the draws and dispatches in flight there run (or, in
    /// lists that never started, the pipelines they bind).
    fn removal_data(&self, runs: &[&HostList]) -> String {
        let Ok(dred) = self.device.cast::<ID3D12DeviceRemovedExtendedData1>() else {
            return String::new();
        };
        let mut text = String::new();
        let mut fault_va = None;
        // SAFETY: the outputs are the runtime's, valid while the device
        // lives; nodes are walked as linked, histories have their counts.
        unsafe {
            if let Ok(fault) = dred.GetPageFaultAllocationOutput1()
                && fault.PageFaultVA != 0
            {
                let va = fault.PageFaultVA;
                fault_va = Some(va);
                text.push_str(&format!("; page fault at {va:#x}"));
                for (what, head) in [
                    ("inside", fault.pHeadExistingAllocationNode),
                    ("inside freed", fault.pHeadRecentFreedAllocationNode),
                ] {
                    let mut names = Vec::new();
                    let mut node = head;
                    while let Some(n) = node.as_ref()
                        && names.len() < 8
                    {
                        let name = if n.ObjectNameW.is_null() {
                            "unnamed".to_owned()
                        } else {
                            n.ObjectNameW.to_string().unwrap_or_default()
                        };
                        names.push(format!("{name} (type {})", n.AllocationType.0));
                        node = n.pNext;
                    }
                    if !names.is_empty() {
                        text.push_str(&format!("; {what} {names:?}"));
                    }
                }
                text.push_str(&crate::shadow::near(va));
                text.push_str(&crate::descriptor::host::near_heaps(va));
                #[cfg(feature = "diagnostics")]
                text.push_str(&crate::book::at_loss(va));
            } else if dred_any() {
                // (The card stopped without a bad address: a hang the driver reset, or a fault
                // of another kind.)
                text.push_str("; no page fault was recorded (a hang or reset, not a bad address)");
            }
            // The plain output: the extended one (with marker texts) came
            // back without stopped lists on this host.
            if dred_faults() {
                return text;
            }
            let crumbs = match dred.GetAutoBreadcrumbsOutput() {
                Ok(crumbs) => crumbs,
                Err(e) => {
                    text.push_str(&format!("; no breadcrumbs ({e})"));
                    return text;
                }
            };
            // Every list's progress (done/count), in the runtime's order.
            let mut progress = Vec::new();
            let mut node = crumbs.pHeadAutoBreadcrumbNode;
            while let Some(p) = node.as_ref() {
                let done = p.pLastBreadcrumbValue.as_ref().copied().unwrap_or(0);
                let ours = p.pCommandList.as_ref().map(|l| l.as_raw());
                let index = runs.iter().position(|r| Some(r.list.as_raw()) == ours);
                progress.push(format!("{done}/{} {index:?}", p.BreadcrumbCount));
                node = p.pNext;
            }
            text.push_str(&format!("; breadcrumbs (done/count, list) {progress:?}"));
            let mut plain = crumbs.pHeadAutoBreadcrumbNode;
            while let Some(p) = plain.as_ref() {
                let done = p.pLastBreadcrumbValue.as_ref().copied().unwrap_or(0);
                if done < p.BreadcrumbCount && !p.pCommandHistory.is_null() {
                    let history =
                        std::slice::from_raw_parts(p.pCommandHistory, p.BreadcrumbCount as usize);
                    text.push_str(&format!(
                        "; a list stopped at command {done} of {} (op {})",
                        p.BreadcrumbCount, history[done as usize].0
                    ));
                    let list = p.pCommandList.as_ref().map(|l| l.as_raw());
                    let run = runs.iter().find(|r| Some(r.list.as_raw()) == list);
                    let named = [
                        (!p.pCommandListDebugNameW.is_null())
                            .then(|| p.pCommandListDebugNameW.to_string().unwrap_or_default()),
                        (!p.pCommandListDebugNameA.is_null()).then(|| {
                            std::ffi::CStr::from_ptr(p.pCommandListDebugNameA.cast())
                                .to_string_lossy()
                                .into_owned()
                        }),
                    ]
                    .into_iter()
                    .flatten()
                    .next()
                    .unwrap_or_default();
                    text.push_str(&format!(" of \"{named}\""));
                    // Not one of the caller's: by the name.
                    #[cfg(feature = "diagnostics")]
                    let by_name = list_number(&named).and_then(|n| {
                        let all = LIST_NOTES.lock().unwrap_or_else(|e| e.into_inner());
                        all.get(&n)
                            .map(|(notes, pipelines, _)| (notes.upgrade(), pipelines.upgrade()))
                    });
                    #[cfg(feature = "diagnostics")]
                    let indirects = run.map(|r| r.indirects.clone()).or_else(|| {
                        let n = list_number(&named)?;
                        LIST_NOTES
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .get(&n)?
                            .2
                            .upgrade()
                    });
                    #[cfg(not(feature = "diagnostics"))]
                    #[allow(clippy::type_complexity)]
                    let by_name: Option<(
                        Option<()>,
                        Option<std::sync::Arc<Mutex<std::collections::BTreeSet<String>>>>,
                    )> = None;
                    #[cfg(feature = "diagnostics")]
                    let noted = run
                        .map(|r| r.notes.clone())
                        .or_else(|| by_name.as_ref().and_then(|b| b.0.clone()));
                    let bound = run
                        .map(|r| r.pipelines.clone())
                        .or_else(|| by_name.as_ref().and_then(|b| b.1.clone()));
                    // The k-th marker command is the k-th note.
                    #[cfg(feature = "diagnostics")]
                    let markers: Vec<(u32, String)> = noted.map_or_else(Vec::new, |notes| {
                        let notes = notes.lock().unwrap_or_else(|e| e.into_inner());
                        history
                            .iter()
                            .enumerate()
                            .filter(|(_, op)| **op == D3D12_AUTO_BREADCRUMB_OP_SETMARKER)
                            .zip(notes.iter())
                            .map(|((at, _), (note, range))| {
                                let place = fault_va.zip(*range).map(|(va, r)| fault_in(va, r));
                                (at as u32, format!("{note}{}", place.unwrap_or_default()))
                            })
                            .collect()
                    });
                    #[cfg(not(feature = "diagnostics"))]
                    let markers: Vec<(u32, String)> = Vec::new();
                    #[cfg(not(feature = "diagnostics"))]
                    let _ = fault_va;
                    if done > 0 {
                        text.push_str(&in_flight(history, &markers, done as usize));
                    }
                    #[cfg(feature = "diagnostics")]
                    if let Some(indirects) = indirects {
                        text.push_str(&indirects_around(history, done as usize, &indirects));
                    }
                    // (Without markers a list that stopped midway says what
                    // it may have been at only by what it binds.)
                    if (done == 0 || markers.is_empty())
                        && let Some(bound) = bound
                    {
                        let pipelines = bound.lock().unwrap_or_else(|e| e.into_inner());
                        text.push_str(&format!(", its pipelines {pipelines:?}"));
                    }
                }
                plain = p.pNext;
            }
        }
        text
    }

    /// Moves the debug layer's messages into our log; returns the first
    /// error among them.
    pub(crate) fn log_messages(&self) -> Option<String> {
        let Some(queue) = &self.messages else {
            return None;
        };
        let mut first_error = None;
        // SAFETY: each message is read into a buffer of the size the queue
        // reports, then the queue is emptied.
        unsafe {
            for i in 0..queue.GetNumStoredMessages() {
                let mut size = 0;
                if queue.GetMessage(i, None, &mut size).is_err() || size == 0 {
                    continue;
                }
                let mut buffer = vec![0u64; size.div_ceil(8)];
                let message = buffer.as_mut_ptr().cast::<D3D12_MESSAGE>();
                if queue.GetMessage(i, Some(message), &mut size).is_ok() {
                    let m = &*message;
                    let text = std::slice::from_raw_parts(m.pDescription, m.DescriptionByteLength);
                    let text = String::from_utf8_lossy(text);
                    let text = text.trim_end_matches('\0');
                    tracing::warn!(id = m.ID.0, severity = m.Severity.0, "D3D12: {text}");
                    if m.Severity.0 <= D3D12_MESSAGE_SEVERITY_ERROR.0 && first_error.is_none() {
                        first_error = Some(text.to_owned());
                    }
                }
            }
            queue.ClearStoredMessages();
        }
        first_error
    }

    /// A host render target view of `resource`, valid until it is recorded.
    pub(crate) fn rtv(
        &self,
        resource: Option<&ID3D12Resource>,
        desc: Option<&D3D12_RENDER_TARGET_VIEW_DESC>,
    ) -> D3D12_CPU_DESCRIPTOR_HANDLE {
        let slot = self.next_rtv.fetch_add(1, Ordering::Relaxed) % RTV_RING;
        if let (Some(r), Some(d)) = (resource, desc) {
            // SAFETY: a live resource.
            let own = unsafe { r.GetDesc() }.Format.0 as u32;
            crate::resource::note_cast("render target", own, d.Format.0 as u32);
        }
        // SAFETY: a slot of our heap and a live resource, or none with a
        // description (a typed null view).
        unsafe {
            let mut handle = self.rtvs.GetCPUDescriptorHandleForHeapStart();
            handle.ptr += (slot * self.rtv_size) as usize;
            self.device
                .CreateRenderTargetView(resource, desc.map(|d| d as *const _), handle);
            handle
        }
    }

    /// A host depth view of `resource`, valid until it is recorded.
    pub(crate) fn dsv(
        &self,
        resource: &ID3D12Resource,
        desc: Option<&D3D12_DEPTH_STENCIL_VIEW_DESC>,
    ) -> D3D12_CPU_DESCRIPTOR_HANDLE {
        let slot = self.next_dsv.fetch_add(1, Ordering::Relaxed) % RTV_RING;
        // SAFETY: a slot of our heap and a live resource.
        unsafe {
            let mut handle = self.dsvs.GetCPUDescriptorHandleForHeapStart();
            handle.ptr += (slot * self.dsv_size) as usize;
            self.device
                .CreateDepthStencilView(resource, desc.map(|d| d as *const _), handle);
            handle
        }
    }

    /// 1-descriptor shader-visible CBV/SRV/UAV fallback heap for directly-indexed root signatures.
    pub(crate) fn fallback_view_heap(&self) -> Option<&ID3D12DescriptorHeap> {
        self.fallback_view
            .get_or_init(|| {
                // SAFETY: plain 1-descriptor shader-visible heap + null SRV initialization.
                unsafe {
                    let heap: ID3D12DescriptorHeap = self
                        .device
                        .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                            Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
                            NumDescriptors: 1,
                            Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                            NodeMask: 0,
                        })
                        .ok()?;
                    let desc = D3D12_SHADER_RESOURCE_VIEW_DESC {
                        Format: windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_R32_UINT,
                        ViewDimension: D3D12_SRV_DIMENSION_BUFFER,
                        Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
                        Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                            Buffer: D3D12_BUFFER_SRV::default(),
                        },
                    };
                    self.device.CreateShaderResourceView(
                        None,
                        Some(&desc),
                        heap.GetCPUDescriptorHandleForHeapStart(),
                    );
                    Some(heap)
                }
            })
            .as_ref()
    }

    /// 1-descriptor shader-visible Sampler fallback heap for directly-indexed root signatures.
    pub(crate) fn fallback_sampler_heap(&self) -> Option<&ID3D12DescriptorHeap> {
        self.fallback_sampler
            .get_or_init(|| {
                // SAFETY: plain 1-descriptor shader-visible sampler heap initialization.
                unsafe {
                    let heap: ID3D12DescriptorHeap = self
                        .device
                        .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                            Type: D3D12_DESCRIPTOR_HEAP_TYPE_SAMPLER,
                            NumDescriptors: 1,
                            Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                            NodeMask: 0,
                        })
                        .ok()?;
                    let desc = D3D12_SAMPLER_DESC {
                        Filter: D3D12_FILTER_MIN_MAG_MIP_POINT,
                        AddressU: D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
                        AddressV: D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
                        AddressW: D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
                        MaxLOD: f32::MAX,
                        ..Default::default()
                    };
                    self.device
                        .CreateSampler(&desc, heap.GetCPUDescriptorHandleForHeapStart());
                    Some(heap)
                }
            })
            .as_ref()
    }
}

impl HostList {
    /// The timestamp heap and its read-back buffer (diagnostics, timing on).
    #[cfg(feature = "diagnostics")]
    fn stamps(&self) -> Option<&(ID3D12QueryHeap, ID3D12Resource)> {
        if !timing() {
            return None;
        }
        self.stamps
            .get_or_init(|| {
                let device = &host()?.device;
                let mut heap: Option<ID3D12QueryHeap> = None;
                let mut back: Option<ID3D12Resource> = None;
                let readback = D3D12_HEAP_PROPERTIES {
                    Type: D3D12_HEAP_TYPE_READBACK,
                    ..Default::default()
                };
                let desc = D3D12_RESOURCE_DESC {
                    Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                    Width: u64::from(STAMPS) * 8,
                    Height: 1,
                    DepthOrArraySize: 1,
                    MipLevels: 1,
                    SampleDesc: DXGI_SAMPLE_DESC {
                        Count: 1,
                        Quality: 0,
                    },
                    Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
                    ..Default::default()
                };
                // SAFETY: plain object creation.
                unsafe {
                    device
                        .CreateQueryHeap(
                            &D3D12_QUERY_HEAP_DESC {
                                Type: D3D12_QUERY_HEAP_TYPE_TIMESTAMP,
                                Count: STAMPS,
                                NodeMask: 0,
                            },
                            &mut heap,
                        )
                        .ok()?;
                    device
                        .CreateCommittedResource(
                            &readback,
                            D3D12_HEAP_FLAG_NONE,
                            &desc,
                            D3D12_RESOURCE_STATE_COPY_DEST,
                            None,
                            &mut back,
                        )
                        .ok()?;
                }
                Some((heap?, back?))
            })
            .as_ref()
    }

    /// The noted commands that took longest on the GPU, longest first, as
    /// (milliseconds, text) (diagnostics, timing on, after the list ran).
    #[cfg(feature = "diagnostics")]
    fn slowest(&self, frequency: u64, n: usize) -> Vec<(f64, String)> {
        let notes = self.notes.lock().unwrap_or_else(|e| e.into_inner());
        let (Some((_, back)), count) = (self.stamps(), notes.len().min(STAMPS as usize - 1)) else {
            return Vec::new();
        };
        let mut data = std::ptr::null_mut();
        let range = D3D12_RANGE {
            Begin: 0,
            End: (count + 1) * 8,
        };
        // SAFETY: a read-back buffer the finished list resolved into.
        let stamps: Vec<u64> = unsafe {
            if back.Map(0, Some(&range), Some(&mut data)).is_err() {
                return Vec::new();
            }
            let s = std::slice::from_raw_parts(data.cast::<u64>(), count + 1).to_vec();
            back.Unmap(0, None);
            s
        };
        let mut times: Vec<(f64, String)> = (0..count)
            .map(|i| {
                let ticks = stamps[i + 1].saturating_sub(stamps[i]);
                (
                    ticks as f64 * 1e3 / frequency.max(1) as f64,
                    notes[i].0.chars().take(300).collect(),
                )
            })
            .collect();
        times.sort_by(|a, b| b.0.total_cmp(&a.0));
        times.truncate(n);
        times
    }

    pub(crate) fn close(&self) {
        let _closing = crate::timeline::span("closing a host list");
        self.left_open[0].store(0, Ordering::Release);
        // The card's time by pass (`VICTORY_PROFILE=1`): the end stamp and
        // the resolve (after the steps below, which record into the list).
        let _prof = ProfClose(self);
        // Queries still open are ended unresolved (D3D12 asks for balance; they answer visible).
        if crate::query::occlusion::enabled() {
            self.queries.lock().unwrap_or_else(|e| e.into_inner()).close(&self.list);
        }
        self.flush_indirect();
        self.twins_to_depth();
        self.textures_back();
        let scratch = self
            .indirect_args
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        if let Some((scratch, _)) = scratch {
            self.indirect_common(&scratch);
        }
        self.batches_common();
        self.card_budget_out();
        self.ordered_constants_common();
        self.take_coming();
        #[cfg(feature = "diagnostics")]
        if let Some((heap, back)) = self.stamps() {
            let count =
                (self.notes.lock().unwrap_or_else(|e| e.into_inner()).len() as u32).min(STAMPS - 1);
            // SAFETY: an open list, our heap and read-back buffer.
            unsafe {
                self.list.EndQuery(heap, D3D12_QUERY_TYPE_TIMESTAMP, count);
                self.list
                    .ResolveQueryData(heap, D3D12_QUERY_TYPE_TIMESTAMP, 0, count + 1, back, 0);
            }
        }
        drop(_prof);
        // SAFETY: our list.
        if let Err(e) = unsafe { self.list.Close() } {
            // (Out of memory is not an invalid command: the card or the PC had no room for the
            // list's memory.)
            let why = if e.code() == windows::Win32::Foundation::E_OUTOFMEMORY {
                "the card or the PC ran out of memory for the list (a lower VRAM limit, texture quality or resolution may help)"
            } else if e.code() == windows::Win32::Graphics::Dxgi::DXGI_ERROR_DEVICE_REMOVED {
                "the host device was removed"
            } else {
                "a command recorded into it was invalid"
            };
            fail(format_args!("a host command list did not close ({e}): {why}"));
        }
    }

    /// `work` finds, on a thread of ours, refreshes that belong at this
    /// place among the list's steps; they are there when the list is closed.
    pub(crate) fn refreshes_coming(
        &self,
        work: impl FnOnce() -> Vec<aside::Refresh> + Send + 'static,
    ) {
        self.take_coming();
        let at = self.deferred().copies.len();
        let coming = aside::begin(work);
        *self.coming.lock().unwrap_or_else(|e| e.into_inner()) = Some((at, coming));
    }

    /// The refreshes that were still to come are put among the steps.
    fn take_coming(&self) {
        let Some((at, coming)) = self.coming.lock().unwrap_or_else(|e| e.into_inner()).take()
        else {
            return;
        };
        let found = coming.wait();
        let mut deferred = self.deferred();
        let at = at.min(deferred.copies.len());
        deferred.copies.splice(
            at..at,
            found.into_iter().map(|(shadow, from, to)| {
                Step::Refresh(shadow, from as usize, (to - from) as usize)
            }),
        );
    }

    /// A new host list for one of the title's lists (`crate::list::detach`),
    /// open and empty as it was made or reset: left so, for the title's next
    /// call on its list, a reset, which then has nothing to undo
    /// ([`fresh_open`]); or closed now, as before.
    ///
    /// Each of the title's lists got a new host list at every submission,
    /// closed at once on the submitting thread (an empty list's close, some
    /// 5 us in the driver, 200 a frame) and reset again by the title's reset
    /// (allocator and list) after the reset that made it ready for reuse.
    pub(crate) fn leave_open(&self) {
        if !fresh_open() {
            self.close();
            return;
        }
        // (The marks first: a reset that sees the list left open sees them.)
        self.left_open[1].store(self.epoch() + 1, Ordering::Relaxed);
        self.left_open[0].store(self.title_calls() + 1, Ordering::Release);
        FRESH_OPEN[0].fetch_add(1, Ordering::Relaxed);
    }

    /// A host list taken from one of the title's lists to run
    /// (`crate::list::detach`): closed first if it was left open
    /// ([`HostList::leave_open`]), as it is when the title submits its list
    /// again without a reset.
    pub(crate) fn close_if_left_open(&self) {
        if self.left_open[0].load(Ordering::Acquire) != 0 {
            FRESH_OPEN[2].fetch_add(1, Ordering::Relaxed);
            self.close();
        }
    }

    /// Whether the list is as [`HostList::leave_open`] left it: nothing was
    /// recorded into it since, as far as its title calls and its epoch say.
    /// It is no longer marked so; one left open that something was recorded
    /// into is closed here, for the reset that follows.
    fn pristine_left_open(&self) -> bool {
        let calls = self.left_open[0].load(Ordering::Acquire);
        pristine_marker(calls, self.left_open[1].load(Ordering::Relaxed),
            self.title_calls(), self.epoch(), self.holding.load(Ordering::Relaxed))
    }

    /// A recording access which deliberately does not count as a title call
    /// (binding/indirect). Do not let such access certify a pristine list.
    pub(crate) fn touch_open_recording(&self) {
        if stage25_fresh_reset() && self.left_open[0].load(Ordering::Acquire) != 0 {
            self.changed_something();
        }
    }

    /// Reset is not a command recorded into the *old* recording. Checking
    /// the marker after title_call made every pristine reset fail. Only the
    /// explicitly marked new/recycled lists can take this path; all other
    /// lists go through the original flush, cleanup and native reset.
    pub(crate) fn reset_title(&self) {
        if stage25_fresh_reset() && self.pristine_left_open() {
            self.left_open[0].store(0, Ordering::Release);
            self.left_open[1].store(0, Ordering::Relaxed);
            self.title_calls.fetch_add(1, Ordering::Relaxed);
            self.changed_something();
            self._alive.used();
            // A newly made list can have a speculative prelude. Return it
            // just as the full reset would (usually absent with lazy preludes).
            self.give_prelude();
            FRESH_OPEN[1].fetch_add(1, Ordering::Relaxed);
            STAGE25_FRESH_RESET.fetch_add(1, Ordering::Relaxed);
            return;
        }
        self.title_call();
        self.reset();
    }

    fn still_left_open(&self) -> bool {
        let calls = self.left_open[0].swap(0, Ordering::AcqRel);
        let epoch = self.left_open[1].swap(0, Ordering::Relaxed);
        if calls == 0 {
            return false;
        }
        if calls == self.title_calls() + 1 && epoch == self.epoch() + 1 {
            return true;
        }
        FRESH_OPEN[2].fetch_add(1, Ordering::Relaxed);
        // SAFETY: our list, open; what went into it goes with the reset.
        let _ = unsafe { self.list.Close() };
        false
    }

    /// Its prelude to [`PRELUDES`] (or gone, past [`PRELUDES_KEPT`]). Only
    /// after the list's last submission finished.
    pub(crate) fn give_prelude(&self) {
        if !prelude_pool() {
            return;
        }
        let Some(prelude) = self
            .prelude
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
        else {
            return;
        };
        let mut kept = PRELUDES.lock().unwrap_or_else(|e| e.into_inner());
        if kept.len() < PRELUDES_KEPT {
            kept.push(prelude);
        } else {
            drop(kept);
            drop(prelude);
            PRELUDES_ALIVE.fetch_sub(1, Ordering::Relaxed);
        }
    }

    /// Only after the list's last submission finished (every one is waited
    /// for).
    pub(crate) fn reset(&self) {
        let books_began = retirement::detail_start();
        // Every submission of the recording has run: its stamps are read
        // (`VICTORY_PROFILE=1`).
        prof::harvest(self);
        pipeline_times::release(self);
        // Before the epoch moves on below.
        let left_open = self.still_left_open();
        self.changed_something();
        self.holding.store(false, Ordering::Relaxed);
        *self.indirect_run.lock().unwrap_or_else(|e| e.into_inner()) = None;
        #[cfg(feature = "diagnostics")]
        let started = std::time::Instant::now();
        let _resetting = crate::timeline::span("resetting a host list");
        self._alive.used();
        self.upscale.store(0, Ordering::Relaxed);
        self.hudless.store(0, Ordering::Relaxed);
        *self.coming.lock().unwrap_or_else(|e| e.into_inner()) = None;
        if stage25_reuse_books() {
            self.deferred().reset_reusing();
        } else {
            *self.deferred() = Deferred::default();
        }
        self.descriptor_dirty_proof.store(0, Ordering::Relaxed);
        // An unsubmitted recording may have a sample too: discard, never map it.
        self.pipeline_time
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        self.states
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
        self.twins.lock().unwrap_or_else(|e| e.into_inner()).clear();
        self.has_prelude_uploads.store(false, Ordering::Relaxed);
        self.pipelines
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
        #[cfg(feature = "diagnostics")]
        self.indirects
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
        #[cfg(feature = "diagnostics")]
        self.notes.lock().unwrap_or_else(|e| e.into_inner()).clear();
        retirement::detail_end(retirement::RESET_BOOKS, books_began);
        let scratch_began = retirement::detail_start();
        {
            let mut scratch = self.scratch.lock().unwrap_or_else(|e| e.into_inner());
            (scratch.current, scratch.used) = (0, 0);
            // Every submission of the list has run: nothing reads its
            // scratch memory any more, and the next list to ask takes it.
            if scratch_pool() {
                give_chunks(std::mem::take(&mut scratch.chunks));
            }
        }
        // Nor reads the scratch buffers of its batched clamps, which its
        // last recording left in the common state (`batches_common`): the
        // next list to batch takes them. A list kept its own for good, those
        // of its busiest recording: with some 1,500 lists alive that was
        // 12,719 buffers, 3.2 GB of the card by the system's count (256 KiB
        // each), in eight minutes of play on a 16 GB card (2026-11-27,
        // `VICTORY_INDIRECT_BATCH=1`), past its budget and 200 ms a frame on
        // the card from there. (Letting a list's own go after 128 recordings
        // without use still had the card 1.5 GB over its budget for a minute
        // where every list was busy in turn.)
        {
            let mut args = self.batch_args.lock().unwrap_or_else(|e| e.into_inner());
            args.1 = 0;
            let mut given = std::mem::take(&mut args.0);
            drop(args);
            let mut spares = BATCH_SPARES.lock().unwrap_or_else(|e| e.into_inner());
            let room = BATCH_SPARES_KEPT.saturating_sub(spares.len());
            let gone = given.split_off(room.min(given.len()));
            spares.append(&mut given);
            drop(spares);
            retire_resources(gone);
        }
        // Nor runs its prelude: the next submission to need one takes it.
        self.give_prelude();
        retirement::detail_end(retirement::RESET_SCRATCH, scratch_began);
        // Open and empty since it was made or last reset: the allocator holds
        // nothing, the list nothing recorded (`HostList::leave_open`).
        if left_open {
            FRESH_OPEN[1].fetch_add(1, Ordering::Relaxed);
        } else {
            let mut held = self.allocator.lock().unwrap_or_else(|e| e.into_inner());
            let (allocator, made, last_calls, high_calls) = &mut *held;
            // (A new allocator holds nothing: no reset of its own.)
            let calls = self.title_calls();
            *high_calls = (*high_calls).max(calls.saturating_sub(*last_calls));
            *last_calls = calls;
            let fresh = retirement::detail(retirement::RESET_REFRESH, ||
                allocator_refresh(allocator, made, &ALLOCATOR_TRIMS[0], *high_calls));
            if fresh { *high_calls = 0; }
            // SAFETY: the list is not executing.
            let reset = (if fresh { Ok(()) } else {
                retirement::detail(retirement::RESET_ALLOCATOR, || unsafe { allocator.Reset() })
            }).and_then(|()| retirement::detail(retirement::RESET_LIST, || unsafe { self.list.Reset(&*allocator, None) }));
            if let Err(e) = reset {
                fail(format_args!("a host command list did not reset ({e})"));
            }
        }
        #[cfg(feature = "diagnostics")]
        crate::copystat::add(
            crate::copystat::C::ResetNs,
            started.elapsed().as_nanos() as u64,
        );
    }

    #[inline]
    pub(crate) fn time_pipeline(&self, kind: &'static str, pipeline: &str, run: impl FnOnce()) {
        if pipeline_times::pick(pipeline) {
            pipeline_times::record(self, kind, pipeline, run);
        } else {
            run();
        }
    }

    // Called only after a real submission's fence has completed.
    pub(crate) fn pipeline_time_completed(&self) {
        pipeline_times::completed(self);
    }

    /// Something changed in this list that bringing a draw's textures and
    /// buffers up to date depends on: a texture's state, a twin, what was
    /// refreshed.
    pub(crate) fn changed_something(&self) {
        self.epoch.store(next_epoch(), Ordering::Relaxed);
    }

    /// See [`HostList::changed_something`].
    pub(crate) fn epoch(&self) -> u64 {
        self.epoch.load(Ordering::Relaxed)
    }

    /// A title call that may record into the list (all but indirect
    /// executions and calls that only change what the next draw or dispatch
    /// binds, `crate::list`): the indirect execution held back, if one is,
    /// is recorded first ([`crate::indirect::merge`]).
    pub(crate) fn title_call(&self) {
        self.title_calls.fetch_add(1, Ordering::Relaxed);
        self.flush_indirect();
    }

    /// The title calls recorded into the list so far.
    pub(crate) fn title_calls(&self) -> u64 {
        self.title_calls.load(Ordering::Relaxed)
    }

    /// Records the indirect execution held back, if one is: before
    /// anything else is recorded into the list.
    pub(crate) fn flush_indirect(&self) {
        if self.holding.load(Ordering::Relaxed) {
            self.record_held(&mut self.indirect_run());
        }
    }

    /// As [`HostList::flush_indirect`], with the list's run in hand.
    pub(crate) fn record_held(
        &self,
        run: &mut Option<(
            crate::indirect::merge::Run,
            Option<crate::indirect::merge::Held>,
        )>,
    ) {
        if let Some((run, held)) = run.as_mut()
            && let Some(held) = held.take()
        {
            self.holding.store(false, Ordering::Relaxed);
            held.record(&self.list, run);
        }
    }

    /// The list's run of indirect executions ([`crate::indirect::merge`]).
    pub(crate) fn indirect_run(
        &self,
    ) -> std::sync::MutexGuard<
        '_,
        Option<(
            crate::indirect::merge::Run,
            Option<crate::indirect::merge::Held>,
        )>,
    > {
        self.indirect_run.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The list's run holds its execution back from here on.
    pub(crate) fn hold_indirect(&self) {
        self.holding.store(true, Ordering::Relaxed);
    }

    /// Whether any deferred steps or texture state transitions have been
    /// recorded into this list since creation or its last [`HostList::reset`].
    pub(crate) fn has_recorded_work(&self) -> bool {
        !self.deferred().copies.is_empty()
            || !self
                .states
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .is_empty()
    }

    /// Moves a title texture's host copy to `wanted` (a host state) in this
    /// list: the host texture and the state it leaves, if that is a change.
    /// The list's first use of a texture records nothing: its prelude brings
    /// the texture there at submission.
    pub(crate) fn transition(
        &self,
        resource: crate::object::This,
        wanted: u32,
    ) -> Option<(&'static ID3D12Resource, u32)> {
        let copy = crate::resource::host_copy(resource)?;
        self.transition_copy(&copy, wanted)
    }

    /// As [`HostList::transition`], taking an already resolved `copy` and
    /// skipping `Arc::clone` on repeated uses in the same list.
    pub(crate) fn transition_copy(
        &self,
        copy: &std::sync::Arc<crate::resource::HostTexture>,
        wanted: u32,
    ) -> Option<(&'static ID3D12Resource, u32)> {
        // SAFETY: as in `crate::resource::host_resource`; the list's states
        // hold the copy from here on.
        let texture: &'static ID3D12Resource = unsafe { &*std::ptr::from_ref(&copy.texture) };
        let wanted = legal_for(copy.flags(), wanted);
        let key = std::sync::Arc::as_ptr(copy) as usize;
        let mut states = self.states.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((_, current, _)) = states.get_mut(&key) {
            let before = std::mem::replace(current, wanted);
            if before != wanted {
                self.changed_something();
            }
            (before != wanted).then_some((texture, before))
        } else {
            states.insert(key, (wanted, wanted, copy.clone()));
            self.changed_something();
            None
        }
    }

    /// Moves host texture `copy` to `wanted` (a host state) in this list,
    /// as [`HostList::transition`] does a title resource's host copy, and
    /// records the barrier: for textures that are not a title resource's
    /// host copy (colour twins) and for the copies between the two.
    fn settle(&self, copy: &std::sync::Arc<crate::resource::HostTexture>, wanted: u32) {
        let wanted = legal_for(copy.flags(), wanted);
        self.changed_something();
        let mut states = self.states.lock().unwrap_or_else(|e| e.into_inner());
        let before = match states.entry(std::sync::Arc::as_ptr(copy) as usize) {
            std::collections::hash_map::Entry::Vacant(v) => {
                v.insert((wanted, wanted, copy.clone()));
                None
            }
            std::collections::hash_map::Entry::Occupied(mut o) => {
                let before = std::mem::replace(&mut o.get_mut().1, wanted);
                (before != wanted).then_some(before)
            }
        };
        drop(states);
        if let Some(before) = before {
            let barrier = transition(
                &copy.texture,
                D3D12_RESOURCE_STATES(before as i32),
                D3D12_RESOURCE_STATES(wanted as i32),
            );
            // SAFETY: an open list and a live texture.
            unsafe { self.list.ResourceBarrier(&[barrier]) };
        }
    }

    /// A use of title texture `resource` about to be recorded, if it is a
    /// depth texture with a colour twin (false if it is not): of the twin
    /// (`colour`: unordered access) or of the depth texture (depth target,
    /// clear, shader read, copy, resolve), writing it or only reading. The
    /// side used is first brought up to date: by a copy recorded here if
    /// this list wrote the other side since, by the list's prelude if the
    /// list uses the side as it finds it. The twin is left in the
    /// unordered access state; the caller moves the depth texture to the
    /// state its use needs, as for any texture. A twin still ahead when the
    /// list closes is copied then (`twins_to_depth`).
    /// shortcut: every depth target bound for a draw counts as written
    /// (also when the draw only tests), and every unordered access view a
    /// shader names as written; views a shader picks from the heap by a
    /// computed index are not seen here at all.
    pub(crate) fn twin_use(
        &self,
        resource: crate::object::This,
        colour: bool,
        write: bool,
    ) -> bool {
        const UNORDERED_ACCESS: u32 = 0x8;
        // Asked for every texture a draw reads: most have no twin.
        let Some(twin) = crate::resource::twin(resource) else {
            return false;
        };
        let Some(depth) = crate::resource::host_copy(resource) else {
            return false;
        };
        let side = usize::from(colour);
        let mut twins = self.twins.lock().unwrap_or_else(|e| e.into_inner());
        let u = twins
            .entry(std::sync::Arc::as_ptr(&twin) as usize)
            .or_insert_with(|| TwinUse {
                depth: depth.clone(),
                twin: twin.clone(),
                needs: [false; 2],
                behind: [None; 2],
                writing: false,
                late: false,
            });
        let was = (u.needs, u.behind, u.writing);
        let copy = match u.behind[side] {
            Some(behind) => behind,
            None => {
                u.needs[side] = true;
                false
            }
        };
        u.behind[side] = Some(false);
        match (write, colour) {
            // Shaders write the twin when the draw or dispatch runs: what
            // the same one reads of the depth texture is prepared before
            // (`twins_written`).
            (true, true) => u.writing = true,
            (true, false) => u.behind[1] = Some(true),
            (false, _) => {}
        }
        if was != (u.needs, u.behind, u.writing) || copy || colour {
            self.changed_something();
        }
        // shortcut: the depth plane's twin is not drawn into the plane
        // here: the pass sets a pipeline and a target of ours, which a list
        // still recording the title's commands cannot take. This use sees
        // the plane as it was; the pass runs when the list closes
        // (`twins_to_depth`). Counted.
        if copy && !colour && twin.plane.is_some() {
            u.late = true;
            crate::resource::PLANES[2].fetch_add(1, Ordering::Relaxed);
        }
        drop(twins);
        if copy {
            self.twin_copy(&depth, &twin, colour);
        } else if colour {
            self.settle(&twin.colour, UNORDERED_ACCESS);
        }
        // The depth plane's twin is written through unordered access too.
        if colour && let Some(plane) = &twin.plane {
            self.settle(plane, UNORDERED_ACCESS);
        }
        true
    }

    /// Records the pass that draws the twin of the depth plane of `depth`
    /// into the plane, if `twin` has one, with the moves to the states the
    /// pass needs; the twin is left in the unordered access state. Only
    /// for a list that records nothing of the title's afterwards
    /// (`record_plane_pass`).
    fn pass_plane(
        &self,
        depth: &std::sync::Arc<crate::resource::HostTexture>,
        twin: &crate::resource::Twin,
    ) {
        const UNORDERED_ACCESS: u32 = 0x8;
        const DEPTH_WRITE: u32 = 0x10;
        const PIXEL_SHADER_RESOURCE: u32 = 0x80;
        let Some(plane) = &twin.plane else { return };
        self.settle(depth, DEPTH_WRITE);
        self.settle(plane, PIXEL_SHADER_RESOURCE);
        record_plane_pass(&self.list, &depth.texture, &plane.texture);
        self.settle(plane, UNORDERED_ACCESS);
    }

    /// Records the copy of a depth texture into its colour twin (`colour`)
    /// or of the twin into the depth texture, with the moves to the copy
    /// states. The twin is left in the unordered access state.
    fn twin_copy(
        &self,
        depth: &std::sync::Arc<crate::resource::HostTexture>,
        twin: &crate::resource::Twin,
        colour: bool,
    ) {
        const UNORDERED_ACCESS: u32 = 0x8;
        const COPY_DEST: u32 = 0x400;
        const COPY_SOURCE: u32 = 0x800;
        let (from, to) = if colour {
            (depth, &twin.colour)
        } else {
            (&twin.colour, depth)
        };
        self.settle(from, COPY_SOURCE);
        self.settle(to, COPY_DEST);
        record_twin_copy(&self.list, &depth.texture, twin, colour);
        self.settle(&twin.colour, UNORDERED_ACCESS);
    }

    /// Before the list closes: the depth textures whose twins it wrote last
    /// are given what was written, and left readable by shaders. Shaders
    /// that pick a view from the heap by a computed index are not seen by
    /// `twin_use` and read the depth texture in lists that never name it
    /// (in a captured frame of the title no table names a shadow
    /// map for reading but the pass that fills the next one).
    fn twins_to_depth(&self) {
        const SHADER_RESOURCE: u32 = 0x40 | 0x80;
        let mut twins = self.twins.lock().unwrap_or_else(|e| e.into_inner());
        let written: Vec<_> = twins
            .values_mut()
            .filter(|u| u.behind[0] == Some(true) || u.late)
            .map(|u| {
                // Not copied again if the list copied since the last write
                // and only the depth plane's pass is left.
                let copy = u.behind[0] == Some(true);
                u.behind[0] = Some(false);
                u.late = false;
                (u.depth.clone(), u.twin.clone(), copy)
            })
            .collect();
        drop(twins);
        for (depth, twin, copy) in &written {
            if *copy {
                self.twin_copy(depth, twin, false);
            }
            // Nothing of the title's is recorded after this: the pass may
            // leave its own pipeline and target set.
            self.pass_plane(depth, twin);
            self.settle(depth, SHADER_RESOURCE);
        }
    }

    /// A draw or dispatch being prepared writes title texture `resource`
    /// through unordered access: if it is of a kind copied back
    /// ([`crate::texback`]), the list copies it when it closes.
    pub(crate) fn texture_written(&self, resource: crate::object::This) {
        if !crate::texback::wanted(resource) {
            return;
        }
        let mut deferred = self.deferred();
        if !deferred
            .back_wanted
            .iter()
            .any(|target| target.owner() == resource as usize)
            && let Some(target) = crate::texback::Target::new(resource)
        {
            deferred.back_wanted.push(target);
        }
    }

    /// Before the list closes: the textures its shaders wrote that are copied
    /// back go into read-back buffers ([`crate::texback::record`]).
    fn textures_back(&self) {
        const COPY_SOURCE: u32 = 0x800;
        let wanted = std::mem::take(&mut self.deferred().back_wanted);
        for target in wanted {
            self.settle(&target.copy, COPY_SOURCE);
            if let Some(back) = crate::texback::record(&self.list, target) {
                self.deferred().texture_backs.push(back);
            }
        }
    }

    /// The draw or dispatch just prepared is recorded: the twins it writes
    /// now hold what their depth textures lack.
    pub(crate) fn twins_written(&self) {
        let mut twins = self.twins.lock().unwrap_or_else(|e| e.into_inner());
        for u in twins.values_mut().filter(|u| u.writing) {
            u.writing = false;
            u.behind[0] = Some(true);
            self.changed_something();
        }
    }

    /// At submission: the list that moves each texture this list uses from
    /// its real state to the one the list starts with; the textures' real
    /// states become those the list ends with. For depth textures with a
    /// colour twin it first copies the side the list uses as it finds it
    /// from the other, if a list submitted earlier left it behind. Title
    /// textures whose upload is decided at submission (`uploads`,
    /// `crate::texture::prelude_uploads`) are copied into their host copies
    /// here, right before the list runs (Belobug/VIctory-Belobug-AMD
    /// 5d6bd84).
    fn prelude(&self, uploads: Vec<(crate::texture::PreludeUpload, bool)>) -> Option<ID3D12CommandList> {
        self.prelude_work(uploads).map(PreludeWork::record_here)
    }

    /// [`HostList::prelude`] without the recording: what goes in the list, and the list
    /// ([`PreludeWork::record`]). The textures' states move here, in submission order.
    fn prelude_work(&self, uploads: Vec<(crate::texture::PreludeUpload, bool)>) -> Option<PreludeWork> {
        const COPY_DEST: u32 = 0x400;
        const COPY_SOURCE: u32 = 0x800;
        let host_state = |state: u32| D3D12_RESOURCE_STATES(state as i32);
        let states = self.states.lock().unwrap_or_else(|e| e.into_inner());
        let twins = self.twins.lock().unwrap_or_else(|e| e.into_inner());
        if twins.is_empty() && uploads.is_empty() && states.is_empty() {
            return None;
        }
        // The copies (depth texture, twin, whether into the twin); the
        // sides are then as this list leaves them.
        let mut syncs = Vec::new();
        for u in twins.values() {
            let real = u.twin.behind.load(Ordering::Relaxed);
            let mut behind = [real & 1 != 0, real & 2 != 0];
            for side in [0, 1] {
                if u.needs[side] && behind[side] {
                    syncs.push((u.depth.clone(), u.twin.clone(), side == 1));
                    behind = [false; 2];
                }
            }
            let left = [0, 1].map(|side| u.behind[side].unwrap_or(behind[side]));
            let left = u32::from(left[0]) | (u32::from(left[1]) << 1);
            u.twin.behind.store(left, Ordering::Relaxed);
        }
        drop(twins);
        // A copy runs with its textures in the copy states: each moves
        // there from its real state, and from there to the state the list
        // starts with (back to its real state if the list does not use it).
        let mut to_copy = Vec::new();
        let mut barriers = Vec::new();
        let mut copying = std::collections::HashMap::new();
        for (depth, twin, colour) in &syncs {
            let (from, to) = if *colour {
                (depth, &twin.colour)
            } else {
                (&twin.colour, depth)
            };
            for (texture, state) in [(from, COPY_SOURCE), (to, COPY_DEST)] {
                let key = std::sync::Arc::as_ptr(texture) as usize;
                let real = texture.state.load(Ordering::Relaxed);
                copying.insert(key, state);
                if real != state {
                    to_copy.push(transition(
                        &texture.texture,
                        host_state(real),
                        host_state(state),
                    ));
                    if !states.contains_key(&key) {
                        barriers.push(transition(
                            &texture.texture,
                            host_state(state),
                            host_state(real),
                        ));
                    }
                }
            }
        }
        // The uploads decided at submission: each host copy to the copy
        // destination state, and from there to the state the list starts
        // with (back to its real state if the list does not use it).
        let mut aliasing = Vec::new();
        for (upload, first_upload) in &uploads {
            let copy = &upload.copy;
            let key = std::sync::Arc::as_ptr(copy) as usize;
            // A texture cut from a block may lie where another did: what the
            // card holds of that one is done with before the first upload
            // into this one. (Not one in the PC's memory,
            // `resource::textures_in_pc`: an allocation of its own, which the
            // runtime refuses such a barrier for, and the whole prelude with
            // it: run pre5-test6, 2026-11-28.)
            if crate::pool::on() && *first_upload && in_card_heap(&copy.texture) {
                aliasing.push(D3D12_RESOURCE_BARRIER {
                    Type: D3D12_RESOURCE_BARRIER_TYPE_ALIASING,
                    Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
                    Anonymous: D3D12_RESOURCE_BARRIER_0 {
                        Aliasing: std::mem::ManuallyDrop::new(D3D12_RESOURCE_ALIASING_BARRIER {
                            pResourceBefore: std::mem::ManuallyDrop::new(None),
                            // SAFETY: a borrowed pointer the barrier never releases.
                            pResourceAfter: unsafe { std::mem::transmute_copy(&copy.texture) },
                        }),
                    },
                });
            }
            let real = copying
                .get(&key)
                .copied()
                .unwrap_or_else(|| copy.state.load(Ordering::Relaxed));
            if real != COPY_DEST {
                to_copy.push(transition(
                    &copy.texture,
                    host_state(real),
                    host_state(COPY_DEST),
                ));
                if !states.contains_key(&key) {
                    barriers.push(transition(
                        &copy.texture,
                        host_state(COPY_DEST),
                        host_state(real),
                    ));
                }
            }
            copying.insert(key, COPY_DEST);
        }
        // (The textures these barriers name, held until they are recorded: the barriers borrow.)
        let mut keep = Vec::new();
        barriers.extend(states.iter().filter_map(|(key, (first, last, copy))| {
            let real = copy.state.swap(*last, Ordering::Relaxed);
            let real = if copying.is_empty() {
                real
            } else {
                copying.get(key).copied().unwrap_or(real)
            };
            (real != *first)
                .then(|| transition(&copy.texture, host_state(real), host_state(*first)))
        }));
        if barriers.is_empty() && syncs.is_empty() && uploads.is_empty() {
            return None;
        }
        let mut held = self.prelude.lock().unwrap_or_else(|e| e.into_inner());
        if held.is_none() {
            let kept = if prelude_pool() {
                PRELUDES.lock().unwrap_or_else(|e| e.into_inner()).pop()
            } else {
                None
            };
            *held = kept.or_else(|| host().and_then(|h| h.make_prelude()));
        }
        let Some((allocator, list)) = held.as_ref() else {
            fail(format_args!("no host list for a state prelude"));
        };
        Some(PreludeWork {
            allocator: allocator.clone(),
            list: list.clone(),
            aliasing,
            to_copy,
            syncs,
            uploads,
            barriers,
            _keep: keep,
        })
    }

    /// Notes what the command about to be recorded does, as a marker
    /// command whose text the list keeps (diagnostics, with device-removed
    /// data on): the report pairs the breadcrumbs' marker commands with the
    /// texts in order and names the commands a fault stopped among.
    #[cfg(feature = "diagnostics")]
    pub(crate) fn note_op(&self, what: impl FnOnce() -> String) {
        self.note(what, None);
    }

    /// As [`HostList::note_op`], for a copy that reads the host GPU range
    /// `(address, bytes)`: the report places the faulting address in it.
    #[cfg(feature = "diagnostics")]
    pub(crate) fn note_read(&self, what: impl FnOnce() -> String, range: (u64, u64)) {
        self.note(what, Some(range));
    }

    #[cfg(feature = "diagnostics")]
    fn note(&self, what: impl FnOnce() -> String, range: Option<(u64, u64)>) {
        if !dred_on() {
            crate::capture::op(std::ptr::from_ref(self) as usize, what);
            return;
        }
        {
            let started = std::time::Instant::now();
            let at = self.notes.lock().unwrap_or_else(|e| e.into_inner()).len() as u32;
            if let Some((heap, _)) = self.stamps()
                && at < STAMPS - 1
            {
                // SAFETY: an open list and our query heap.
                unsafe { self.list.EndQuery(heap, D3D12_QUERY_TYPE_TIMESTAMP, at) };
            }
            let what = what();
            crate::capture::op(std::ptr::from_ref(self) as usize, || what.clone());
            let text: Vec<u16> = what.encode_utf16().chain([0]).collect();
            const UNICODE: u32 = 0;
            // SAFETY: an open list; the marker is copied when recorded.
            unsafe {
                self.list
                    .SetMarker(UNICODE, Some(text.as_ptr().cast()), 2 * text.len() as u32)
            };
            self.notes
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push((what, range));
            crate::copystat::add(
                crate::copystat::C::NoteNs,
                started.elapsed().as_nanos() as u64,
            );
        }
    }

    /// Whether nothing recorded since the list was opened does any work:
    /// no draw or dispatch (the first keeps its pipeline), no copy, clear,
    /// upload or resolve (they defer a step or move a texture's state), no
    /// bottom-of-pipe write. State set on the list does not count.
    pub(crate) fn untouched(&self) -> bool {
        {
            let deferred = self.deferred();
            if !(deferred.copies.is_empty()
                && deferred.uploads.is_empty()
                && deferred.pooled_uploads.is_empty()
                && deferred.kept.is_empty()
                && deferred.textures.is_empty()
                && deferred.writes.is_empty()
                && deferred.backs.is_empty()
                && deferred.texture_backs.is_empty())
            {
                return false;
            }
        }
        self.states
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_empty()
            && self
                .twins
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .is_empty()
    }

    /// Notes an indirect execution, while device-removed data is kept
    /// ([`indirects`]).
    #[cfg(feature = "diagnostics")]
    pub(crate) fn ran_indirect(
        &self,
        pipeline: usize,
        name: &str,
        kind: u32,
        count: u32,
        user: &[u32],
    ) {
        if dred_on() || dred_light() {
            self.indirects
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .note(pipeline, name, kind, count, user);
        }
    }

    /// Notes a pipeline the list binds.
    pub(crate) fn used_pipeline(&self, name: &str) {
        let mut pipelines = self.pipelines.lock().unwrap_or_else(|e| e.into_inner());
        if !pipelines.contains(name) {
            pipelines.insert(name.to_owned());
        }
    }

    /// The list binds a pipeline: it and its root signature are kept until
    /// the list is reset, and its name noted, the first time only (a kept
    /// pipeline's address names no other).
    pub(crate) fn bind_pipeline(
        &self,
        name: &str,
        pso: &ID3D12PipelineState,
        root: &ID3D12RootSignature,
    ) {
        {
            let mut deferred = self.deferred();
            if !deferred.bound.insert(pso.as_raw() as usize) {
                return;
            }
            deferred.kept.push(pso.clone().into());
            deferred.kept.push(root.clone().into());
        }
        self.used_pipeline(name);
    }

    fn deferred(&self) -> std::sync::MutexGuard<'_, Deferred> {
        self.deferred.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Copies `len` bytes from `src` to `dst` when the list is submitted.
    pub(crate) fn defer_copy(&self, dst: *mut u8, src: *const u8, len: usize) {
        let mut deferred = self.deferred();
        COPIES_JOINED[0].fetch_add(1, Ordering::Relaxed);
        // A copy that goes on where the one recorded just before it ended,
        // source and destination both: with `join_copies` the two are one
        // step.
        if let Some(Step::Copy(d, s, n)) = deferred.copies.last_mut()
            && continues((*d, *s, *n), (dst as usize, src as usize, len))
        {
            COPIES_JOINED[1].fetch_add(1, Ordering::Relaxed);
            if join_copies() {
                *n += len;
                return;
            }
        }
        deferred
            .copies
            .push(Step::Copy(dst as usize, src as usize, len));
        deferred.title_written();
        self.changed_something();
    }

    /// Copies `len` bytes of title memory at `src` into the list's upload
    /// memory at `dst` when the list is submitted.
    pub(crate) fn defer_fill(&self, dst: *mut u8, src: *const u8, len: usize) {
        self.deferred()
            .copies
            .push(Step::Fill(constant_fill::Destination::Mapped(dst as usize, None), src as usize, len));
    }

    /// The host address of `len` bytes of scratch memory that hold the title
    /// memory at `src` as of the list's submission: one fill for every ask
    /// until the list next writes title memory.
    pub(crate) fn fill_scratch(&self, src: *const u8, len: u64) -> Option<u64> {
        if let Some((_, gpu)) = self.ordered_constant(src as u64, len) {
            return Some(gpu);
        }
        let key = (src as usize, len as usize);
        let known = self.deferred().filled.get(&key).copied();
        if known.is_some() {
            return known;
        }
        let (gpu, to) = self.scratch(len)?;
        self.defer_fill(to, src, len as usize);
        self.deferred().filled.insert(key, gpu);
        Some(gpu)
    }

    /// As [`HostList::defer_fill`], for upload memory that only `slot` (a
    /// title heap's address, and the slot) shows.
    pub(crate) fn defer_constants(
        &self,
        dst: Option<*mut u8>,
        src: *const u8,
        len: usize,
        slot: crate::descriptor::PrivateConstant,
    ) {
        let target = match dst {
            Some(dst) => constant_fill::Destination::Mapped(dst as usize, Some(card_steps::FillTo::Slot(slot))),
            None => constant_fill::Destination::Private(slot),
        };
        self.deferred().copies.push(Step::Fill(target, src as usize, len));
    }

    /// As [`HostList::defer_fill`], for the beginning of a buffer
    /// [`HostList::upload`] made.
    pub(crate) fn defer_fill_buffer(
        &self,
        buffer: &ID3D12Resource,
        dst: *mut u8,
        src: *const u8,
        len: usize,
    ) {
        let to = (card_steps::stage() > 1).then(|| card_steps::FillTo::Buffer(buffer.clone()));
        self.deferred()
            .copies
            .push(Step::Fill(constant_fill::Destination::Mapped(dst as usize, to), src as usize, len));
    }

    /// Brings `[address, address + len)` of a buffer's host copy up to date
    /// when the list is submitted (once per range until a title copy
    /// intervenes), keeping the copy alive until the list is reset.
    pub(crate) fn defer_refresh(
        &self,
        shadow: &std::sync::Arc<crate::shadow::Shadow>,
        address: usize,
        len: usize,
    ) {
        let mut deferred = self.deferred();
        Self::note_refresh(&mut deferred, shadow, address, len);
    }

    fn note_refresh(
        deferred: &mut Deferred,
        shadow: &std::sync::Arc<crate::shadow::Shadow>,
        address: usize,
        len: usize,
    ) {
        let key = (std::sync::Arc::as_ptr(shadow) as usize, address, len);
        if !refresh_coverage_on() {
            if recent_refresh_on() {
                deferred.recent_refresh_stats[0] += 1;
                if deferred.recent_refresh.hit(key) {
                    deferred.recent_refresh_stats[1] += 1;
                    return;
                }
            }
            crate::submission_batch::note_once(
                &mut deferred.refreshed,
                &mut deferred.copies,
                key,
                || Step::Refresh(shadow.clone(), address, len),
            );
            return;
        }
        // Preserve the old exact-key deduplication. Do not use it as a
        // coverage proof: the previous exact step may be before a boundary.
        if !matches!(deferred.copies.last(), Some(Step::Refresh(..))) {
            deferred.refresh_coverage.clear();
        }
        if !deferred.refreshed.insert(key) {
            return;
        }
        deferred.refresh_coverage_stats[0] += 1;
        if let Some(end) = address.checked_add(len) {
            // Cap retained per-list metadata; an untracked shadow simply
            // takes the original path. Never approximate a missing proof.
            let may_track = deferred.refresh_coverage.len() < 128
                || deferred.refresh_coverage.contains_key(&key.0);
            if address < end
                && may_track
                && deferred
                    .refresh_coverage
                    .entry(key.0)
                    .or_default()
                    .note(address, end)
            {
                deferred.refresh_coverage_stats[1] += 1;
                return;
            }
        }
        deferred
            .copies
            .push(Step::Refresh(shadow.clone(), address, len));
    }

    /// As defer_refresh, for complete shadows in recording order. No refresh
    /// is omitted: the existing exact-key dedup and title-write boundaries remain.
    pub(crate) fn defer_refresh_all<'a>(
        &self,
        shadows: impl IntoIterator<Item = &'a std::sync::Arc<crate::shadow::Shadow>>,
    ) {
        crate::submission_batch::batch_locked(&self.deferred, shadows, |deferred, shadow| {
            let (start, len) = shadow.span();
            Self::note_refresh(deferred, shadow, start as usize, len as usize);
        });
    }

    // 0 no translated stage bound, 1 only certified stages, 2 at least
    // one unproven stage. Recording never turns a 2 back into a proof.
    pub(crate) fn note_descriptor_dirty(&self, proof: bool) {
        self.descriptor_dirty_proof
            .fetch_max(if proof { 1 } else { 2 }, Ordering::Relaxed);
    }

    pub(crate) fn note_unbacked_gpu_write(&self, address: u64, len: u64) {
        if !(card_steps::forward_on() || place::ordered_on() || place::deferred_mirror_on())
            || len == 0
        {
            return;
        }
        let mut deferred = self.deferred();
        // Unknown backing identity cannot certify any immutable version.
        deferred.ordered_versions.clear();
        if place::ordered_on() {
            let end = address.saturating_add(len);
            deferred
                .ordered_placed
                .retain(|(a, b, _)| (*b as u64) <= address || end <= *a as u64);
            deferred
                .ordered_filled
                .retain(|&(a, n), _| (a.saturating_add(n) as u64) <= address || end <= a as u64);
        }
        if deferred.forward_unknown {
            return;
        }
        let Some(end) = address
            .checked_add(len)
            .and_then(|v| usize::try_from(v).ok())
        else {
            deferred.forward_unknown = true;
            return;
        };
        let Ok(start) = usize::try_from(address) else {
            deferred.forward_unknown = true;
            return;
        };
        if deferred
            .forward_unbacked
            .iter()
            .any(|&(a, b)| a <= start && end <= b)
        {
            return;
        }
        if deferred.forward_unbacked.len() >= 64 {
            deferred.forward_unknown = true;
            return;
        }
        deferred.forward_unbacked.push((start, end));
    }

    /// Shaders of the list write `[address, address + len)` of a buffer's
    /// host copy: copied back into title memory once the list has run.
    /// Declared once until the list next writes title memory (but with
    /// `VICTORY_DECLARE_ONCE=0`): the dispatches of a frame declared the
    /// same ranges thousands of times, each a step of its own.
    pub(crate) fn defer_gpu_write(
        &self,
        shadow: &std::sync::Arc<crate::shadow::Shadow>,
        address: usize,
        len: usize,
    ) {
        let mut deferred = self.deferred();
        let key = (std::sync::Arc::as_ptr(shadow) as usize, address, len);
        // Even a deduplicated GPU write is a barrier for the stronger range
        // proof. Other copies may alias these bytes.
        deferred.refresh_coverage.clear();
        if !deferred.ordered_versions.is_empty() {
            if let Some(range) = buffer_versions::Range::new(shadow.id(), shadow.buffer.as_raw() as usize, address, len) {
                deferred.ordered_versions.invalidate(range);
            } else { deferred.ordered_versions.clear(); }
        }
        if place::ordered_on() && !deferred.ordered_placed.is_empty() {
            let end = address.saturating_add(len);
            deferred.ordered_placed.retain(|(a, b, s)| {
                *b <= address || end <= *a || std::sync::Arc::ptr_eq(s, shadow)
            });
            deferred
                .ordered_filled
                .retain(|&(a, n), _| a.saturating_add(n) <= address || end <= a);
        }
        if deferred.gpu_written.insert(key) || !declare_once() {
            deferred
                .copies
                .push(Step::GpuWrite(shadow.clone(), address, len));
        }
    }

    /// A read back: once the list has run, `rows` rows of `row` bytes go
    /// from `buffer` (rows 256-byte pitched, see `PlacedFootprint::host_rows`)
    /// to title memory at `dst`, pitched `pitch`. The buffer lives until
    /// the list is reset.
    pub(crate) fn defer_read_back(
        &self,
        buffer: ID3D12Resource,
        target: std::sync::Arc<crate::texback::Ticket>,
        rows: crate::resource::ReadbackRows,
    ) {
        self.deferred().backs.push(linear_readback::Readback { buffer, target, rows });
    }

    /// Stores `what` (`bytes` of it) at `dst` once the list has run.
    pub(crate) fn defer_write(&self, dst: *mut u8, what: crate::queue::Written, bytes: usize) {
        self.deferred().writes.push((dst as usize, what, bytes));
    }

    /// A mapped upload buffer of `size` bytes, alive until the list is
    /// reset and recycled via [`LIST_UPLOAD_POOL`].
    pub(crate) fn upload(&self, host: &Host, size: u64) -> Option<(ID3D12Resource, *mut u8)> {
        // With [`card_steps`] the card may be the one that fills it.
        let shared = card_steps::stage() > 1;
        let upload = take_list_upload(host, size, shared)?;
        let out = (upload.buffer.clone(), upload.data as *mut u8);
        self.deferred().hold_pooled_upload(upload);
        Some(out)
    }

    /// `len` bytes of upload memory (256-byte aligned) until the list is
    /// reset: the host GPU address and the CPU pointer.
    pub(crate) fn scratch(&self, len: u64) -> Option<(u64, *mut u8)> {
        let (_, gpu, _, data) = self.scratch_alloc(len, false)?;
        Some((gpu, data))
    }

    /// [`HostList::scratch`] and the buffer it lies in, for a descriptor
    /// slot to hold: the slot outlives the list's use of it.
    pub(crate) fn scratch_held(&self, len: u64) -> Option<(ID3D12Resource, u64, *mut u8)> {
        let (buffer, gpu, _, data) = self.scratch_alloc(len, true)?;
        Some((buffer?, gpu, data))
    }

    /// [`HostList::scratch`]: the buffer, the offset in it and the CPU
    /// pointer.
    fn scratch_at(&self, len: u64) -> Option<(ID3D12Resource, u64, *mut u8)> {
        let (buffer, _, at, data) = self.scratch_alloc(len, true)?;
        Some((buffer?, at, data))
    }

    /// [`HostList::scratch`]: optional cloned buffer (only when `need_buffer`),
    /// GPU virtual address, byte offset in the buffer, and CPU pointer.
    fn scratch_alloc(
        &self,
        len: u64,
        need_buffer: bool,
    ) -> Option<(Option<ID3D12Resource>, u64, u64, *mut u8)> {
        let host = host()?;
        let mut s = self.scratch.lock().unwrap_or_else(|e| e.into_inner());
        let len = len.max(1).next_multiple_of(256);
        if len > SCRATCH_CHUNK {
            let (buffer, data) = if scratch_wb() {
                host.writeback_upload_buffer(len)
                    .or_else(|| host.upload_buffer(len))?
            } else {
                host.upload_buffer(len)?
            };
            name(&buffer, || format!("list scratch {len:#x}"));
            // SAFETY: a live buffer.
            let gpu = unsafe { buffer.GetGPUVirtualAddress() };
            let out_buf = need_buffer.then(|| buffer.clone());
            self.deferred().hold_upload(buffer, len);
            return Some((out_buf, gpu, 0, data));
        }
        // The chunk in use while `len` fits in what is left of it, else the
        // next one (a list's first chunk may be a small one).
        while s.current < s.chunks.len() && s.used + len > s.chunks[s.current].1 {
            (s.current, s.used) = (s.current + 1, 0);
        }
        if s.current == s.chunks.len() {
            let size = if scratch_pool() && s.chunks.is_empty() && len <= SCRATCH_FIRST {
                SCRATCH_FIRST
            } else {
                SCRATCH_CHUNK
            };
            let chunk = take_chunk(host, size)?;
            s.chunks.push((chunk, size));
            s.used = 0;
        }
        let chunk = &s.chunks[s.current].0;
        let at = s.used;
        let gpu = chunk.gpu + at;
        let ptr = (chunk.data + at as usize) as *mut u8;
        let out_buf = need_buffer.then(|| chunk.buffer.clone());
        s.used += len;
        Some((out_buf, gpu, at, ptr))
    }

    /// The bytes of scratch chunks the list holds now (after a reset:
    /// none while lists share their chunks).
    pub(crate) fn scratch_kept(&self) -> u64 {
        let scratch = self.scratch.lock().unwrap_or_else(|e| e.into_inner());
        scratch.chunks.iter().map(|c| c.1).sum()
    }

    /// The host address of the list's indirect-work budget, zeroed at each
    /// submission of the list from the first use after a reset on.
    pub(crate) fn budget(&self) -> Option<u64> {
        let (buffer, data) = self
            .budget
            .get_or_init(|| {
                let (b, d) = host()?.shared_buffer(256)?;
                Some((b, d as usize))
            })
            .as_ref()?;
        let card = self
            .card_budget
            .get_or_init(|| self.make_card_budget())
            .as_ref();
        let mut deferred = self.deferred();
        if !deferred.budget_zeroed {
            deferred.budget_zeroed = true;
            let at = *data;
            // SAFETY: the list's own mapped words, written before it runs.
            // The words after the budget hold what the clamp noted about the
            // list's last run (mesh dispatches: the largest group count
            // asked for, the groups asked in all; the records refused, the
            // largest cost; with the card's copy, as
            // the list's end copied them here): taken, then zeroed.
            let notes = Box::new(move || unsafe {
                let words = at as *mut u32;
                let (largest, all) = (words.add(1).read_volatile(), words.add(2).read_volatile());
                MESH_GROUPS[0].fetch_max(u64::from(largest), Ordering::Relaxed);
                MESH_GROUPS[1].fetch_add(u64::from(all), Ordering::Relaxed);
                let (refused, biggest) =
                    (words.add(3).read_volatile(), words.add(4).read_volatile());
                BUDGET_NOTES[0].fetch_add(u64::from(refused), Ordering::Relaxed);
                BUDGET_NOTES[1].fetch_max(u64::from(biggest), Ordering::Relaxed);
                MESH_ONE_DIM_RESCUED.fetch_add(u64::from(words.add(5).read_volatile()), Ordering::Relaxed);
                for k in 0..6 {
                    words.add(k).write_volatile(0);
                }
            });
            deferred.copies.push(Step::Host(notes, (0, 0)));
            drop(deferred);
            if let Some(card) = card {
                self.zero_card_budget(card);
            }
        }
        // SAFETY: a live buffer.
        Some(unsafe { card.unwrap_or(buffer).GetGPUVirtualAddress() })
    }

    /// The budget's words in the card's own memory ([`card_budget`]), if
    /// the list can zero them itself (`WriteBufferImmediate`).
    fn make_card_budget(&self) -> Option<ID3D12Resource> {
        if !card_budget() {
            return None;
        }
        self.list.cast::<ID3D12GraphicsCommandList2>().ok()?;
        let buffer = host()?.uav_buffer(256)?;
        name(&buffer, || "indirect budget".to_owned());
        Some(buffer)
    }

    /// Records, before the list's first clamp, the zeroing of the card's
    /// copy of the budget: common, written as a copy, then left for
    /// unordered access until the list closes ([`HostList::card_budget_out`]).
    fn zero_card_budget(&self, card: &ID3D12Resource) {
        let Ok(list2) = self.list.cast::<ID3D12GraphicsCommandList2>() else {
            return;
        };
        // SAFETY: a live buffer.
        let at = unsafe { card.GetGPUVirtualAddress() };
        let zeros = [0u64, 4, 8, 12, 16, 20].map(|offset| D3D12_WRITEBUFFERIMMEDIATE_PARAMETER {
            Dest: at + offset,
            Value: 0,
        });
        // SAFETY: an open list; the buffer is the list's own and in the
        // common state at the start of every recording.
        unsafe {
            self.list.ResourceBarrier(&[transition(
                card,
                D3D12_RESOURCE_STATE_COMMON,
                D3D12_RESOURCE_STATE_COPY_DEST,
            )]);
            list2.WriteBufferImmediate(zeros.len() as u32, zeros.as_ptr(), None);
            self.list.ResourceBarrier(&[transition(
                card,
                D3D12_RESOURCE_STATE_COPY_DEST,
                D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
            )]);
        }
    }

    /// Before the list closes, if this recording charged the card's copy
    /// of the budget: its notes on mesh records go to the mapped words
    /// (read at the next submission), and it goes back to common.
    fn card_budget_out(&self) {
        if !self.deferred().budget_zeroed {
            return;
        }
        let (Some(Some(card)), Some(Some((mapped, _)))) =
            (self.card_budget.get(), self.budget.get())
        else {
            return;
        };
        // SAFETY: an open list; both buffers are the list's own. The
        // mapped one is promoted from common to the copy destination.
        unsafe {
            self.list.ResourceBarrier(&[transition(
                card,
                D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                D3D12_RESOURCE_STATE_COPY_SOURCE,
            )]);
            self.list.CopyBufferRegion(mapped, 4, card, 4, 20);
            self.list.ResourceBarrier(&[transition(
                card,
                D3D12_RESOURCE_STATE_COPY_SOURCE,
                D3D12_RESOURCE_STATE_COMMON,
            )]);
        }
    }

    /// A device-local unordered-access buffer of at least `size` bytes for
    /// clamped indirect arguments, reused across executions and resets of the
    /// list. Smaller buffers replaced mid-list stay alive until
    /// [`HostList::reset`].
    pub(crate) fn indirect_scratch(&self, size: u64) -> Option<ID3D12Resource> {
        let needed = size.max(64 << 10);
        let mut slot = self.indirect_args.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((buffer, cap)) = &*slot
            && *cap >= needed
        {
            return Some(buffer.clone());
        }
        let prev = slot.as_ref().map_or(0, |(_, cap)| *cap);
        let alloc = prev
            .saturating_mul(2)
            .max(needed)
            .next_multiple_of(64 << 10);
        let (buffer, capacity) = if stage45_shared_args() {
            if let Some(found) = stage45_take_args(alloc) { found }
            else { (host()?.uav_buffer(alloc)?, alloc) }
        } else { (host()?.uav_buffer(alloc)?, alloc) };
        name(&buffer, || format!("indirect arguments {capacity:#x}"));
        let old = slot.replace((buffer.clone(), capacity));
        drop(slot);
        if let Some((old_buf, _)) = old {
            // It ends the list common, as every scratch buffer does.
            self.indirect_common(&old_buf);
            self.keep(&old_buf);
        }
        Some(buffer)
    }

    /// Called only by list::recycle, after the completed recording has
    /// been reset. close() restored its scratch to COMMON and the GPU
    /// fence and reset have removed both execution and recording uses.
    pub(crate) fn stage45_return_indirect_scratch(&self) {
        if !stage45_shared_args() { return; }
        let item = self.indirect_args.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(item) = item { stage45_give_args(item); }
    }

    /// Where the next batch of clamped records goes: a device-local buffer
    /// the list keeps from recording to recording, the batch's place in it
    /// and the state the buffer is in. Every batch of a recording has a place
    /// of its own: the executions before it may still read theirs.
    pub(crate) fn batch_place(&self) -> Option<(ID3D12Resource, u32, D3D12_RESOURCE_STATES)> {
        use crate::indirect::batch::{JOBS, SLOT};
        let mut args = self.batch_args.lock().unwrap_or_else(|e| e.into_inner());
        let (buffer, i) = ((args.1 / BATCHES) as usize, args.1 % BATCHES);
        if buffer == args.0.len() {
            // One a list that has run gave back ([`HostList::reset`]), else a
            // new one.
            let spare = BATCH_SPARES.lock().unwrap_or_else(|e| e.into_inner()).pop();
            let made = match spare {
                Some(spare) => spare,
                None => {
                    let size = u64::from(BATCHES * JOBS * SLOT);
                    let made = host()?.uav_buffer(size)?;
                    name(&made, || format!("indirect batches {size:#x}"));
                    made
                }
            };
            args.0.push(made);
        }
        args.1 += 1;
        // (Its first batch finds it as the recording before left it:
        // `batches_common`.)
        let state = if i == 0 {
            D3D12_RESOURCE_STATE_COMMON
        } else {
            D3D12_RESOURCE_STATE_INDIRECT_ARGUMENT
        };
        Some((args.0[buffer].clone(), i * JOBS * SLOT, state))
    }

    /// Before the list closes: the scratch buffers of the batched clamps go
    /// back to the common state, where the next recording expects them.
    fn batches_common(&self) {
        let mut args = self.batch_args.lock().unwrap_or_else(|e| e.into_inner());
        let used = std::mem::take(&mut args.1).div_ceil(BATCHES) as usize;
        let barriers: Vec<D3D12_RESOURCE_BARRIER> = args.0[..used]
            .iter()
            .map(|b| {
                transition(
                    b,
                    D3D12_RESOURCE_STATE_INDIRECT_ARGUMENT,
                    D3D12_RESOURCE_STATE_COMMON,
                )
            })
            .collect();
        if !barriers.is_empty() {
            // SAFETY: an open list and live buffers this recording left in
            // `INDIRECT_ARGUMENT`.
            unsafe { self.list.ResourceBarrier(&barriers) };
        }
    }

    /// Moves `scratch` back to the common state if a clamp left it readable
    /// as indirect arguments ([`HostList::indirect_readable`]): where the
    /// list's first clamp expects it. Done before the list closes and before
    /// a bigger scratch buffer replaces it: one barrier per list (where
    /// there was one per indirect execution), and the list ends as it
    /// begins however it is submitted.
    fn indirect_common(&self, scratch: &ID3D12Resource) {
        {
            let mut deferred = self.deferred();
            if deferred.indirect_readable != scratch.as_raw() as usize {
                return;
            }
            deferred.indirect_readable = 0;
        }
        let barrier = transition(
            scratch,
            D3D12_RESOURCE_STATE_INDIRECT_ARGUMENT,
            D3D12_RESOURCE_STATE_COMMON,
        );
        // SAFETY: an open list and a live buffer this recording left in
        // `INDIRECT_ARGUMENT`.
        unsafe { self.list.ResourceBarrier(&[barrier]) };
    }

    /// The state the list's indirect scratch buffer `scratch` is in at this
    /// point of the recording: indirect arguments if a clamp in this
    /// recording left it so ([`HostList::indirect_readable`]), otherwise
    /// common: the state a buffer is made in, and the one a recording
    /// leaves it in when it closes or replaces it ([`HostList::indirect_common`]).
    pub(crate) fn indirect_state(&self, scratch: &ID3D12Resource) -> D3D12_RESOURCE_STATES {
        if self.deferred().indirect_readable == scratch.as_raw() as usize {
            D3D12_RESOURCE_STATE_INDIRECT_ARGUMENT
        } else {
            D3D12_RESOURCE_STATE_COMMON
        }
    }

    /// A clamp recorded in this list left `scratch` readable as indirect
    /// arguments. It stays so for every execution that reads it, until the
    /// next clamp moves it back to unordered access.
    pub(crate) fn indirect_readable(&self, scratch: &ID3D12Resource) {
        self.deferred().indirect_readable = scratch.as_raw() as usize;
    }

    /// Keeps `object` alive until the list is reset.
    /// A draw was dropped (`VICTORY_QUERIES=1`): the occlusion queries open now answer visible.
    pub(crate) fn taint_queries(&self) {
        if crate::query::occlusion::enabled() {
            self.queries.lock().unwrap_or_else(|e| e.into_inner()).taint();
        }
    }

    pub(crate) fn keep(&self, object: &impl Interface) {
        if let Ok(object) = object.cast::<windows::core::IUnknown>() {
            self.deferred().kept.push(object);
        }
    }

    /// Whether this is the first time since the reset that the list asks
    /// about `key` (a texture to bring up to date).
    pub(crate) fn first_use(&self, key: usize) -> bool {
        self.deferred().textures.insert(key)
    }

    /// Whether `key` was asked about ([`HostList::first_use`]) since the
    /// reset.
    pub(crate) fn used(&self, key: usize) -> bool {
        self.deferred().textures.contains(&key)
    }

    /// The list recorded upscaling `id` (`crate::streamline`).
    pub(crate) fn mark_upscale(&self, id: u64) {
        self.upscale.store(id, Ordering::Relaxed);
    }

    /// The upscaling the list recorded, taken (0 for none).
    pub(crate) fn take_upscale(&self) -> u64 {
        self.upscale.swap(0, Ordering::Relaxed)
    }

    /// The list recorded copy `id` of the colour without the interface
    /// (`crate::streamline`, frame generation).
    pub(crate) fn mark_hudless(&self, id: u64) {
        self.hudless.store(id, Ordering::Relaxed);
    }

    /// The copy the list recorded (0 for none).
    pub(crate) fn hudless(&self) -> u64 {
        self.hudless.load(Ordering::Relaxed)
    }

    /// As [`HostList::hudless`], taken.
    pub(crate) fn take_hudless(&self) -> u64 {
        self.hudless.swap(0, Ordering::Relaxed)
    }

    /// Runs `work` when the list is submitted, in order with its copies.
    /// `work` may write title memory (refreshes after it copy again).
    pub(crate) fn defer(&self, work: impl Fn() + Send + 'static) {
        let mut deferred = self.deferred();
        deferred.copies.push(Step::Run(Box::new(work)));
        deferred.title_written();
        drop(deferred);
        self.changed_something();
    }

    /// As [`HostList::defer`], for work that writes only host memory.
    pub(crate) fn defer_host(&self, work: impl Fn() + Send + 'static) {
        self.deferred()
            .copies
            .push(Step::Host(Box::new(work), (0, 0)));
    }

    /// As [`HostList::defer_host`], for work that reads `len` bytes of title
    /// memory at `from`.
    pub(crate) fn defer_host_read(
        &self,
        from: usize,
        len: usize,
        work: impl Fn() + Send + 'static,
    ) {
        self.deferred()
            .copies
            .push(Step::Host(Box::new(work), (from, from + len)));
    }

    /// Brings a texture's staging buffer up to date when the list is
    /// submitted, keeping it alive until the list is reset.
    pub(crate) fn defer_texture(&self, staging: std::sync::Arc<crate::texture::Staging>) {
        self.deferred().copies.push(Step::Texture(staging));
    }

    /// [`HostList::defer_texture`] of a texture whose upload the list's
    /// prelude records if the check finds it due
    /// (`crate::texture::prelude_uploads`; [`HostList::prelude_uploads`]).
    pub(crate) fn defer_prelude_upload(&self, upload: crate::texture::PreludeUpload) {
        self.has_prelude_uploads.store(true, Ordering::Relaxed);
        let mut deferred = self.deferred();
        deferred.copies.push(Step::Texture(upload.staging()));
        deferred.prelude_uploads.push(upload);
    }

    /// At submission, after the list's steps: the textures whose upload its
    /// prelude records, each with whether it is the first upload into its
    /// host copy. Their staging buffers are refreshed first (those the
    /// submission's steps left pending). Ported from
    /// Belobug/VIctory-Belobug-AMD 5d6bd84.
    fn prelude_uploads(&self, batch: &mut Batch) -> Vec<(crate::texture::PreludeUpload, bool)> {
        if !self.has_prelude_uploads.load(Ordering::Relaxed) {
            return Vec::new();
        }
        let waiting = self.deferred().prelude_uploads.clone();
        if waiting.is_empty() {
            return Vec::new();
        }
        batch.refresh_textures();
        waiting
            .into_iter()
            .filter_map(|upload| upload.finish_refresh().map(|first| (upload, first)))
            .collect()
    }

    /// A copy source owned exclusively by this list until reset after its
    /// last execution. A different list can prepare its movie plane concurrently.
    pub(crate) fn plane_upload(
        &self,
        size: u64,
        read: (usize, usize),
        fill: impl Fn(usize) + Send + 'static,
    ) -> Option<ID3D12Resource> {
        let chunk = take_chunk(host()?, size)?;
        let source = chunk.buffer.clone();
        let destination = chunk.data;
        let mut deferred = self.deferred();
        deferred.plane_uploads.push((chunk, size));
        deferred
            .copies
            .push(Step::Plane(read, Box::new(move || fill(destination))));
        Some(source)
    }


}

/// The numbers of [`HostList::epoch`].
fn next_epoch() -> u64 {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

/// A table by a copy's address.
pub(crate) type ByCopy<T> =
    std::collections::HashMap<usize, T, std::hash::BuildHasherDefault<AddressHash>>;

/// A hash for addresses of ours: the bits that tell them apart, spread. The
/// tables it serves are asked 40,000 times a frame, and hold no one's keys
/// but our own.
#[derive(Default)]
pub(crate) struct AddressHash(u64);

/// A set of addresses (of copies, of buffers) with [`AddressHash`]: the membership tests of a
/// submission's copies in one look each, where a scan of the list was one per pair (some
/// thousands of copies a submission).
type AddressSet = std::collections::HashSet<usize, std::hash::BuildHasherDefault<AddressHash>>;

/// The items of `items` whose key (`key`) is not among `listed`, in their order: what
/// `items.filter(|i| !listed.any(|l| l == key(i)))` gives, in one pass over each.
fn not_among<T>(items: impl Iterator<Item = T>, listed: impl Iterator<Item = usize>, key: impl Fn(&T) -> usize) -> Vec<T> {
    let listed: AddressSet = listed.collect();
    items.filter(|i| !listed.contains(&key(i))).collect()
}

impl std::hash::Hasher for AddressHash {
    fn finish(&self) -> u64 {
        self.0
    }
    fn write(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.write_usize(usize::from(b));
        }
    }
    fn write_usize(&mut self, n: usize) {
        let h = (self.0.rotate_left(5) ^ n as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15);
        self.0 = h ^ (h >> 32);
    }
    fn write_u64(&mut self, n: u64) {
        self.write_usize(n as usize);
    }
    fn write_u32(&mut self, n: u32) {
        self.write_usize(n as usize);
    }
}

/// Since the last frame-rate line, nanoseconds of the submitting thread's
/// preparing: the write-watch asking for a submission; the title's bytes put
/// in under flights' writes; the lists' steps, the refreshes among them; the
/// snapshots; what goes to copies in the card's memory; the lists sent; and
/// of the steps: the refreshes, and the copies and fills (those with the
/// refreshes a copy of title memory flushes). Of the asking, which ranges it
/// is of. Of the refreshes, those before ranges are given to shaders, one
/// copy at a time: nanoseconds, and how many. Ahead of all that: the wait for
/// the submission lock, the steps done on the card planned ([`card_steps`]),
/// the flights waited for, the heaps' records and what is swept; and, at the
/// end, the wait for the heaps' records. In every build: some forty clock
/// reads a submission, for the frame line's split of the submitting thread
/// ([`submit_split_line`]).
static SPLIT: [std::sync::atomic::AtomicU64; 16] =
    [const { std::sync::atomic::AtomicU64::new(0) }; 16];

/// Diagnostics, since the last frame-rate line, of the refreshes done in front of a submission's
/// steps ([`Batch::refresh_front`]): the bytes of the one span each copy is refreshed over (its
/// lowest to its highest refreshed address), the bytes its refreshes ask for when only ranges
/// within 64 KiB of each other are joined, the pieces those make, and the copies. If the second is
/// far under the first, a refresh by pieces would ask about, and copy, less (another fork's
/// "exact refresh ranges", upstream PR #1555).
#[cfg(feature = "diagnostics")]
static GAPS: [std::sync::atomic::AtomicU64; 4] =
    [const { std::sync::atomic::AtomicU64::new(0) }; 4];

/// [`SPLIT`]'s parts of a published submission done by the thread that sends
/// it ([`Host::send_published`]), apart from the submitting thread's: what
/// goes up to copies in the card's memory recorded (4), the wait for the
/// heaps' records with the slots after it (15), the lists sent (5).
static SEND_SPLIT: [std::sync::atomic::AtomicU64; 16] =
    [const { std::sync::atomic::AtomicU64::new(0) }; 16];

/// Since the last frame-rate line: flushes of refreshes, their refreshes,
/// those known to copy nothing, and those done on several threads.
static FLUSHES: [std::sync::atomic::AtomicU64; 4] =
    [const { std::sync::atomic::AtomicU64::new(0) }; 4];

/// Since the last frame-rate line, nanoseconds of the submitting thread
/// around its submissions ([`Host::send_late`]): after one is sent, its
/// flight noted in the line, what settled meanwhile and the landed lists
/// reset and given back.
static AFTER_SEND: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Whether a submission sent ahead begins the round of the heaps' records
/// (`crate::descriptor::begin_sync_heaps`) as soon as it holds the
/// submission lock, before the steps done on the card are planned and
/// flights are looked at (`VICTORY_HEAP_SYNC_FIRST=1`; off by default: after
/// them, as before).
///
/// The submitting thread waited for those rounds at the end of its
/// preparing, 2.7-5.8 ms a frame in the release run 233354 ("ms waited for"
/// on the heaps' records line, 5% of its samples in profile-y-prof60), while
/// the planning ahead of the round's start took 2-4 ms a frame. What
/// changes: the round reads the heaps' pages earlier, by that planning's
/// time. A record the title writes for this submission after submitting it
/// (which the console's card could miss as well) is left to the next round;
/// a submission that waited for flights to land begins another round after
/// the wait, as the round began there saw what they landed.
fn heap_sync_first() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("VICTORY_HEAP_SYNC_FIRST"))
}

/// Since the last frame line, with [`heap_sync_first`]: submissions whose
/// round of the heaps' records was begun first, and those that began
/// another after a wait for flights.
static HEAP_SYNC_FIRST: [std::sync::atomic::AtomicU64; 2] =
    [const { std::sync::atomic::AtomicU64::new(0) }; 2];

/// Since the last frame line, with `VICTORY_ASK_FIRST` (`crate::watch::first`):
/// submissions whose asking was begun beside their first steps; those that
/// made it again after flights were waited for or settled; and those that
/// asked for more where it was made before.
static ASKED_FIRST: [std::sync::atomic::AtomicU64; 3] =
    [const { std::sync::atomic::AtomicU64::new(0) }; 3];

/// Counts into [`SPLIT`], or [`SEND_SPLIT`].
struct Split(
    std::cell::Cell<std::time::Instant>,
    &'static [std::sync::atomic::AtomicU64; 16],
);

impl Split {
    fn begin() -> Split {
        Split(std::cell::Cell::new(std::time::Instant::now()), &SPLIT)
    }

    /// On the thread that sends published submissions.
    fn begin_sending() -> Split {
        Split(std::cell::Cell::new(std::time::Instant::now()), &SEND_SPLIT)
    }

    /// Nanoseconds since the last part.
    fn so_far(&self) -> u64 {
        self.0.get().elapsed().as_nanos() as u64
    }

    /// What came since the last part was part `i`.
    fn part(&self, i: usize) {
        let now = std::time::Instant::now();
        self.1[i].fetch_add(
            (now - self.0.replace(now)).as_nanos() as u64,
            Ordering::Relaxed,
        );
    }
}

/// The split of the submitting thread's work, per frame, for the frame-rate
/// line, in every build: what its submissions spent where (the parts add up
/// to the first number; refreshes and copies are inside the lists' steps),
/// and its time after each sending.
fn submit_split_line(frames: f64) {
    let ms: [f64; 16] =
        std::array::from_fn(|i| SPLIT[i].swap(0, Ordering::Relaxed) as f64 / 1e6 / frames);
    let f: [f64; 4] =
        std::array::from_fn(|i| FLUSHES[i].swap(0, Ordering::Relaxed) as f64 / frames);
    if dense_refresh() {
        let requests = DENSE_REFRESHES[0].swap(0, Ordering::Relaxed);
        let spans = DENSE_REFRESHES[1].swap(0, Ordering::Relaxed);
        tracing::info!(requests, spans, "stage10 dense refresh plan");
    }
    if refresh_coverage_on() {
        tracing::info!(
            candidates = REFRESH_COVERAGE[0].swap(0, Ordering::Relaxed),
            covered = REFRESH_COVERAGE[1].swap(0, Ordering::Relaxed),
            "stage11 translation refresh coverage"
        );
    }
    if recent_refresh_on() {
        tracing::info!(
            requests = RECENT_REFRESH[0].swap(0, Ordering::Relaxed),
            hits = RECENT_REFRESH[1].swap(0, Ordering::Relaxed),
            "stage19 exact recent refresh cache"
        );
    }
    let after = AFTER_SEND.swap(0, Ordering::Relaxed) as f64 / 1e6 / frames;
    let all: f64 = [0, 1, 2, 3, 4, 5, 11, 12, 13, 14, 15]
        .iter()
        .map(|&i| ms[i])
        .sum();
    if all + after <= 0.0 {
        return;
    }
    tracing::info!(
        "preparing per frame, the submitting thread: {all:.1} ms in its submissions: {:.1} asking the write watch ({:.1} of them \
         finding what to ask), {:.1} putting the title's bytes under flights' writes, {:.1} in the lists' steps (refreshes {:.1} \
         in {:.0} flushes of {:.0}, {:.0} of them known to copy nothing, {:.0} on several threads, {:.1} one at a time in {:.0} \
         before shader writes; copies and fills {:.1}, the refreshes before copies among them), {:.1} snapshots, {:.1} for copies \
         in the card's memory, {:.1} sending the lists (VICTORY_LIGHT_REFRESH is {}); ahead of these {:.1} waiting for the \
         submission lock, {:.1} planning steps done on the card, {:.1} waiting for flights, {:.1} the heaps' records and what is \
         swept; at the end {:.1} waiting for the heaps' records; after the sending {after:.1} (the flight noted, landed lists \
         reset and given back)",
        ms[0],
        ms[8],
        ms[1],
        ms[2],
        ms[6],
        f[0],
        f[1],
        f[2],
        f[3],
        ms[9],
        ms[10] * 1e6,
        ms[7],
        ms[3],
        ms[4],
        ms[5],
        if crate::watch::light() { "on" } else { "off" },
        ms[11],
        ms[12],
        ms[13],
        ms[14],
        ms[15],
    );
    // The kernel's write-watch askings (log only): what they cost by calls, pages walked and pages reset.
    {
        let take = |a: &[AtomicU64; 4]| a.each_ref().map(|n| n.swap(0, Ordering::Relaxed) as f64 / frames);
        let [calls, found, walked, ns] = take(&crate::watch::KERNEL_ASKS);
        if calls > 0.0 {
            tracing::info!(
                "the kernel's write-watch askings per frame, all threads: {calls:.1} calls, {found:.0} pages found written and reset, \
                 {walked:.0} pages walked, {:.2} ms (the submitting thread's askings among them; its time is also in the preparing line)",
                ns / 1e6,
            );
        }
    }
    // `VICTORY_GUARD_PAGES` (log only): pages opened by write faults against blocks.
    if crate::watch::guard_pages_on() {
        let [one_page, whole, pages, blocks] =
            crate::watch::GUARD_PAGES.each_ref().map(|a| a.swap(0, Ordering::Relaxed) as f64 / frames);
        tracing::info!(
            "guards by the page per frame (VICTORY_GUARD_PAGES): write faults that opened one 4 KiB page {one_page:.0}, blocks \
             opened whole (past the page limit, or hot) {whole:.0}; askings told {pages:.0} pages of {blocks:.0} blocks by the page"
        );
    }
    let [begun, made_again, more] = [0, 1, 2].map(|i| ASKED_FIRST[i].swap(0, Ordering::Relaxed) as f64 / frames);
    if begun > 0.0 {
        tracing::info!(
            "the submissions' asking begun beside their first steps, per frame (VICTORY_ASK_FIRST=1): {begun:.1}, {made_again:.1} \
             made again after flights were waited for, {more:.1} asked for more where it was made before"
        );
    }
    let sent: Vec<f64> = SEND_SPLIT
        .iter()
        .map(|n| n.swap(0, Ordering::Relaxed) as f64 / 1e6 / frames)
        .collect();
    if sent.iter().any(|&ms| ms > 0.0) {
        tracing::info!(
            "the sending thread's part of the preparing per frame (VICTORY_SUBMIT_SPLIT): {:.1} ms recording what goes up to copies in \
             the card's memory, {:.1} ms until the heaps' records were made (and the slots after them), {:.1} ms putting the lists on \
             the queue",
            sent[4],
            sent[15],
            sent[5],
        );
    }
    let [first, again] =
        [0, 1].map(|i| HEAP_SYNC_FIRST[i].swap(0, Ordering::Relaxed) as f64 / frames);
    if first + again > 0.0 {
        tracing::info!(
            "the heaps' records begun as a submission took the lock, per frame (VICTORY_HEAP_SYNC_FIRST=1): {first:.1}, and \
             {again:.1} begun again after a wait for flights"
        );
    }
    let sent_back = crate::watch::faults_again() as f64 / frames;
    if sent_back > 0.0 {
        tracing::info!(
            "write faults on a block open already, per frame: {sent_back:.1} sent back to their write with no question to Windows (VICTORY_FAULT_ASK=1: asked first)"
        );
    }
}

/// More of the preparing, per frame, for the frame-rate line (diagnostics).
#[cfg(feature = "diagnostics")]
fn split_line(frames: f64) {
    let e: Vec<f64> = crate::watch::early_asks()
        .iter()
        .map(|&n| n as f64 / frames)
        .collect();
    let a: Vec<f64> = crate::watch::asks()
        .iter()
        .map(|&n| n as f64 / frames)
        .collect();
    let h: Vec<f64> = crate::draw::HEAP_SPLIT
        .iter()
        .map(|n| n.swap(0, Ordering::Relaxed) as f64 / 1e6 / frames)
        .collect();
    let s: Vec<f64> = crate::shadow::send_stats()
        .iter()
        .map(|&n| n as f64 / frames)
        .collect();
    if e[0] > 0.0 {
        tracing::info!(
            "asked early by a thread of its own per frame: {:.0} pieces of 2 MiB, {:.1} ms (VICTORY_ASK_EARLY)",
            e[0],
            e[1] / 1e3
        );
    }
    tracing::info!(
        "asking about title memory per frame, all threads: {:.0} kernel askings over {:.0} MB ({:.1} ms, {:.0} pages of 4 KiB found \
         written, {:.0} askings refused); {:.0} questions about holes; view ranges: {:.0} answered by their \
         bits, {:.0} by the guards whole, {:.0} block by block; {:.0} blocks made read-only, {:.0} opened by ourselves; {:.1} ms \
         waiting for the guards, {:.1} ms changing protections; pages taken for the card: {:.1} MB compared, {:.1} MB of them \
         as they were, {:.1} MB to go up in {:.0} runs (VICTORY_SEND_CHANGED)",
        a[0],
        a[1] / 1024.0,
        a[11] / 1e6,
        a[12],
        a[10],
        a[9],
        a[2],
        a[3],
        a[4],
        a[5],
        a[6],
        a[7] / 1e6,
        a[8] / 1e6,
        s[0] / 1048576.0,
        s[1] / 1048576.0,
        s[2] / 1048576.0,
        s[3],
    );
    for line in crate::shadow::watched_lengths() {
        tracing::info!("{line}");
    }
    // (Every third line, a quarter of a minute: it reads all of the heap's records.)
    {
        static LINES: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        if LINES.fetch_add(1, Ordering::Relaxed) % 3 == 2 {
            for line in crate::descriptor::slots_in_use(737_855) {
                tracing::info!("{line}");
            }
        }
    }
    let g: Vec<f64> = GAPS
        .iter()
        .map(|n| n.swap(0, Ordering::Relaxed) as f64 / frames)
        .collect();
    if g[3] > 0.0 {
        tracing::info!(
            "refreshes in front of a submission's steps, per frame: {:.0} copies over spans of {:.1} MB in all; joined only within 64 KiB their ranges are {:.1} MB in {:.0} pieces",
            g[3],
            g[0] / 1048576.0,
            g[1] / 1048576.0,
            g[2],
        );
    }
    tracing::info!(
        "the pass over the heap's views per frame: {:.1} ms looking at slots, {:.1} their copies' spans and refreshes, {:.1} textures; the \
         first two beside the recording (VICTORY_HEAP_PASS_ASIDE), {:.1} ms waited for at the lists' close",
        h[0],
        h[1],
        h[2],
        aside::WAITED.swap(0, Ordering::Relaxed) as f64 / 1e3 / frames,
    );
}

/// Whether a submission's refreshes of host copies run on several threads,
/// a copy to a thread (`VICTORY_WIDE_REFRESH=0` disables it; `=1` forces it).
///
/// A submission brings some sixty copies up to date, one after the other
/// on the submitting thread: for each, the pages the title wrote are asked
/// for and read through the kernel into the copy. That is the frame line's
/// "copies", 45-50 ms a frame, and the copies have nothing to do with one
/// another: each refresh writes its own copy and its own notes, and reads
/// title memory. With the switch the copies of a flush (four or more) are
/// spread over the threads kept for the snapshots (`crate::shadow::wide`).
/// The write-watch journal and the guards are behind their own locks, as
/// they are for the title's threads.
/// `VICTORY_JOURNAL_SHORT=1` (local tuning): the checks of copies known to copy nothing take the
/// write watch's journal one copy at a time, not for a whole batch (32 on a helper, up to 256 on
/// the submitting thread). A batch held it while a writer (a landing, a refresh that asked the
/// kernel) waited, and every other reader waited behind that writer: in the timeline of
/// 2026-12-01 the helpers of a refresh stood 2.5-4.8 ms at once on that lock.
fn journal_short() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_JOURNAL_SHORT").is_some_and(|v| v == "1"))
}

/// [`crate::shadow::Shadow::nothing_new_in`] with `j`, or taking the journal for this one check.
fn nothing_new_with(shadow: &crate::shadow::Shadow, j: Option<&crate::watch::JournalRead>, from: usize, len: usize) -> bool {
    match j {
        Some(j) => shadow.nothing_new_in(j, from, len),
        None => shadow.nothing_new(from, len),
    }
}
fn wide_refresh() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        wide_refresh_enabled(
            std::env::var("VICTORY_WIDE_REFRESH").ok().as_deref(),
            std::thread::available_parallelism().ok().map(|n| n.get()),
        )
    })
}

fn wide_refresh_enabled(setting: Option<&str>, logical_cpus: Option<usize>) -> bool {
    match setting {
        Some("1") => true,
        Some("0") => false,
        _ => logical_cpus.is_some_and(|n| n >= 4),
    }
}

#[cfg(test)]
mod wide_refresh_tests {
    use super::wide_refresh_enabled;

    #[test]
    fn parallel_refresh_is_default_on_multicore_and_can_be_overridden() {
        assert!(wide_refresh_enabled(None, Some(4)));
        assert!(wide_refresh_enabled(None, Some(16)));
        assert!(!wide_refresh_enabled(None, Some(2)));
        assert!(!wide_refresh_enabled(None, None));
        assert!(wide_refresh_enabled(Some("1"), Some(1)));
        assert!(!wide_refresh_enabled(Some("0"), Some(16)));
        assert!(wide_refresh_enabled(Some("auto"), Some(4)));
    }
}

/// A submission's refreshes not done yet, merged per buffer copy into the
/// range that covers them: done before a step that writes title memory or
/// gives a range to shaders, and before the lists run.
///
/// Also the textures brought up to date in the submission so far: most
/// lists of a world submission sample the same textures, and a texture in
/// physical-page memory is hashed whole each time it is checked. Checked
/// once, it is checked again only after a step that writes title memory.
#[derive(Default)]
struct Batch {
    refreshes: Vec<(std::sync::Arc<crate::shadow::Shadow>, usize, usize)>,
    /// Where each copy (by address) is in `refreshes`: the list that makes
    /// the heap's buffers ready adds some 4,100 copies, and searching them
    /// for every refresh of a submission was tens of millions of
    /// comparisons a frame.
    index: ByCopy<usize>,
    /// Staging buffers (by address) refreshed since the last title write,
    /// or due to be.
    textures: std::collections::HashSet<usize, std::hash::BuildHasherDefault<AddressHash>>,
    /// Those due ([`Batch::refresh_textures`]).
    due: Vec<std::sync::Arc<crate::texture::Staging>>,
    /// What copies at their place in the submission's lists put into title
    /// memory ([`place`]): the host copy, the title address, the bytes.
    placed: Vec<(std::sync::Arc<crate::shadow::Shadow>, usize, Vec<u8>)>,
    /// Fills not done yet (destination, source, bytes): [`wide_fills`].
    fills: Vec<(usize, usize, usize)>,
    /// One copy (destination, source, bytes) waiting for the next step, with the number of the
    /// list it began in ([`Batch::join_copy`], [`Batch::flush_copy`]).
    copy: Option<((usize, usize, usize), u64)>,
    /// The submission's list being run, counted from 1.
    list_number: u64,
    /// Copies (by address) brought up to date ahead of the steps, and the
    /// range (from, to) ([`Batch::refresh_ahead`]).
    ahead: ByCopy<(usize, usize)>,
    /// `ahead` holds everything the submission refreshes
    /// ([`Batch::refresh_front`]).
    front: bool,
    /// Per copy the submission refreshes, the span of all its refreshes, in
    /// the order the copies first come ([`Batch::copy_spans`]); where each
    /// copy (by address) is in it.
    spans: Vec<(std::sync::Arc<crate::shadow::Shadow>, usize, usize)>,
    spans_at: ByCopy<usize>,
    /// Room for [`Batch::copy_spans_first`]'s spans while it puts them first.
    spans_room: Vec<(std::sync::Arc<crate::shadow::Shadow>, usize, usize)>,
    spans_room_at: ByCopy<usize>,
    /// The ranges `(start, end)` the steps walked for `spans` refresh of copies of view memory,
    /// which they guard ([`crate::shadow::Shadow::guarded_copy`]), each as its step gives it: what
    /// [`crate::watch::guard_ahead`] guards in one go.
    guarded: Vec<(usize, usize)>,
    /// How many steps the lists of [`Batch::copy_spans`]'s walk had then.
    spans_steps: usize,
    /// Room for the submission's one asking's ranges, and for
    /// [`Batch::refresh_front`]'s walk over the steps.
    ranges: Vec<(usize, usize)>,
    touches: Vec<Touch>,
}

/// The ranges `(start, end)` the steps of `runs` refresh of copies of view memory, which they guard
/// ([`crate::shadow::Shadow::guarded_copy`]): what [`crate::watch::guard_ahead`] guards in one go,
/// walked again (`VICTORY_COPY_WALK_ONCE=0`, as before).
fn guarded_refreshes(runs: &[&HostList]) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    for list in runs {
        for step in &list.deferred().copies {
            if let Step::Refresh(shadow, at, len) = step
                && shadow.guarded_copy()
            {
                out.push((*at, *at + *len));
            }
        }
    }
    out
}

/// The refreshes among a list's steps: copy, title address, bytes.
fn refreshes_of(steps: &[Step]) -> impl Iterator<Item = (&std::sync::Arc<crate::shadow::Shadow>, usize, usize)> {
    steps.iter().filter_map(|step| match step {
        Step::Refresh(shadow, address, len) => Some((shadow, *address, *len)),
        _ => None,
    })
}

thread_local! {
    /// The last submission's [`Batch`] on this thread, emptied, with the
    /// room its tables and lists grew to: some 28 submissions a frame
    /// each made them anew, grown from nothing (hash tables rehashed as
    /// they grew, about 2% of the submitting thread in profile-y-prof60).
    static SPARE_BATCH: std::cell::Cell<Option<Batch>> = const { std::cell::Cell::new(None) };
}

/// Whether the copies that a submission's shaders write are brought up to
/// date together, on several threads, ahead of its steps
/// (`VICTORY_REFRESH_AHEAD=0`: each before the step that gives it to them).
///
/// 580 copies a frame, one after the other on the submitting thread, 3.4 to
/// 6.5 ms (session play-1125-0203).
fn ahead_of_writes() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        std::env::var_os("VICTORY_REFRESH_AHEAD").is_none_or(|v| v != "0")
            && wide_refresh()
            && crate::watch::light()
    })
}

/// Whether everything a submission refreshes is brought up to date in one go,
/// on several threads, ahead of its steps (`VICTORY_REFRESH_FRONT=1`, and with
/// `VICTORY_JOIN_PARTS`, which needs it; else in groups where the steps ask
/// for it). Measured on its own at nothing (one run: refreshes 17.1 ms a
/// frame without, 18.3 with).
///
/// A submission's refreshes were done in up to five groups one after the other
/// (the copies its shaders write, those between its steps, what is left),
/// each ending with the threads waiting for the last copy; and the submitting
/// thread went over all the steps once for each question it has (what to ask
/// about, what flights may write too, what shaders write). A refresh may come
/// earlier than its step: the title's bytes are the same until a step writes
/// title memory, and behind such a step everything is asked for again, as it
/// was.
fn refresh_front() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    ahead_of_writes()
        && (joins_asked().0 > 1 || *ON.get_or_init(|| crate::switch::on("VICTORY_REFRESH_FRONT")))
}

// A direct-index refresh plan. The submission already indexed every shadow
// for its write-watch query; do not build another hash table of Touch objects.
#[derive(Clone, Copy)]
struct FrontEntry {
    from: usize,
    to: usize,
    given: usize,
    seen: bool,
}

struct DenseFront {
    entries: Vec<FrontEntry>,
    order: Vec<usize>,
    part: usize,
}
impl DenseFront {
    fn new(n: usize) -> Self {
        Self {
            entries: vec![
                FrontEntry {
                    from: usize::MAX,
                    to: 0,
                    given: 0,
                    seen: false
                };
                n
            ],
            order: Vec::with_capacity(n),
            part: 1,
        }
    }
    fn part(&mut self) {
        self.part += 1;
    }
    fn entry(&mut self, i: usize) -> &mut FrontEntry {
        let e = &mut self.entries[i];
        if !e.seen {
            e.seen = true;
            self.order.push(i);
        }
        e
    }
    fn refresh(&mut self, i: usize, from: usize, to: usize) {
        let part = self.part;
        let e = self.entry(i);
        if e.given != part {
            e.from = e.from.min(from);
            e.to = e.to.max(to);
        }
    }
    fn write(&mut self, i: usize) {
        let part = self.part;
        self.entry(i).given = part;
    }
    fn finish(self) -> impl Iterator<Item = (usize, usize, usize)> {
        let Self { entries, order, .. } = self;
        order.into_iter().filter_map(move |i| {
            let e = entries[i];
            (e.from < e.to).then_some((i, e.from, e.to))
        })
    }
}

fn stage41_dense_diag() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("VICTORY_STAGE41_DENSE_DIAG"))
}

fn dense_refresh() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("VICTORY_REFRESH_DENSE"))
}
static DENSE_REFRESHES: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// Per copy what is refreshed in front of a submission's steps, as
/// [`written_spans`]'s but of all copies, up to the copy's first write by
/// shaders in each part of the submission (`Touch::Part`: another begins).
/// What a part refreshes of a copy it has given to its shaders stays where it
/// stands: around what they write. What a later part refreshes is the
/// title's bytes of before either.
fn front_spans(steps: impl Iterator<Item = Touch>) -> Vec<(usize, usize, usize)> {
    let mut at: ByCopy<usize> = ByCopy::default();
    // (Copy, from, to), in the order they come, and the part that gave it to
    // shaders last.
    let mut spans: Vec<(usize, usize, usize)> = Vec::new();
    let mut given: Vec<u32> = Vec::new();
    let (mut part, mut last) = (1, usize::MAX);
    for step in steps {
        match step {
            Touch::Refresh(copy, from, to) => {
                // (Most come several times on end.)
                let i = if spans.get(last).is_some_and(|s| s.0 == copy) {
                    last
                } else {
                    *at.entry(copy).or_insert_with(|| {
                        spans.push((copy, usize::MAX, 0));
                        given.push(0);
                        spans.len() - 1
                    })
                };
                last = i;
                if given[i] != part {
                    let span = &mut spans[i];
                    (span.1, span.2) = (span.1.min(from), span.2.max(to));
                }
            }
            Touch::Write(copy) => {
                let i = *at.entry(copy).or_insert_with(|| {
                    spans.push((copy, usize::MAX, 0));
                    given.push(0);
                    spans.len() - 1
                });
                given[i] = part;
            }
            Touch::Part => part += 1,
            Touch::Nothing => {}
        }
    }
    spans.retain(|s| s.1 < s.2);
    spans
}

#[cfg(test)]
mod stage10_dense_tests {
    use super::*;
    #[test]
    fn stage10_dense_plan_matches_existing_plan() {
        // Exhaustive small sequences, including a GPU write before the first
        // refresh and resets of per-part write boundaries.
        for mut sequence in 0usize..7usize.pow(6) {
            let mut plan = DenseFront::new(2);
            let mut steps = Vec::new();
            for _ in 0..6 {
                let item = sequence % 7;
                sequence /= 7;
                match item {
                    0 => {
                        plan.part();
                        steps.push(Touch::Part);
                    }
                    1 | 2 => {
                        let i = item - 1;
                        plan.write(i);
                        steps.push(Touch::Write(i));
                    }
                    3..=6 => {
                        let i = (item - 3) % 2;
                        let from = (item - 3) / 2 * 8;
                        plan.refresh(i, from, from + 16);
                        steps.push(Touch::Refresh(i, from, from + 16));
                    }
                    _ => unreachable!(),
                }
            }
            assert_eq!(
                plan.finish().collect::<Vec<_>>(),
                front_spans(steps.into_iter())
            );
        }
    }
}

/// What a step is to the copies' refreshes, for [`written_spans`].
enum Touch {
    /// A refresh of a copy (by address), from, to.
    Refresh(usize, usize, usize),
    /// The copy is given to shaders.
    Write(usize),
    Nothing,
    /// Another part of the submission begins.
    Part,
}

/// Of `steps`, up to the first that writes title memory: the copies given to
/// shaders, each with the range its refreshes before that cover.
fn written_spans(steps: impl Iterator<Item = Touch>) -> Vec<(usize, usize, usize)> {
    // (From, to, given to shaders.)
    let mut spans: ByCopy<(usize, usize, bool)> = ByCopy::default();
    for step in steps {
        match step {
            Touch::Refresh(copy, from, to) => {
                let span = spans.entry(copy).or_insert((from, to, false));
                if !span.2 {
                    (span.0, span.1) = (span.0.min(from), span.1.max(to));
                }
            }
            // (Not refreshed before: nothing of it is due.)
            Touch::Write(copy) => {
                if let Some(span) = spans.get_mut(&copy) {
                    span.2 = true;
                }
            }
            Touch::Nothing | Touch::Part => {}
        }
    }
    spans
        .into_iter()
        .filter(|(_, s)| s.2)
        .map(|(copy, (from, to, _))| (copy, from, to))
        .collect()
}

#[cfg(test)]
mod written_spans_tests;

/// Whether the fills of a submission's upload memory are done together on
/// several threads (`VICTORY_WIDE_FILLS=0`: one after the other, where the
/// lists name them).
///
/// They are 7,000 to 12,000 a frame, some 500 bytes each, 5 ms of the
/// submitting thread. Each reads title memory and writes memory of its own
/// that the card alone reads, when the lists run; they are done before the
/// next step that writes title memory or runs code of ours, and before the
/// submission goes on from its steps.
fn wide_fills() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        std::env::var_os("VICTORY_WIDE_FILLS").is_none_or(|v| v != "0") && wide_refresh()
    })
}

/// Whether a submission's textures are brought up to date on several
/// threads (`VICTORY_WIDE_TEXTURES=0`: one after the other, where the lists
/// name them, as before).
///
/// They are read, hashed and, if they changed, detiled into their staging
/// buffers: 5 ms a frame of the submitting thread, for some 16 MB. Each has
/// its own buffer, notes and lock, and is refreshed by the title's own
/// threads as it is. They are done before the next step that writes title
/// memory, as the copies' refreshes are, and before the lists go to the
/// card. What is new: the note of a list that its upload takes what the
/// buffer then holds (`texture.rs`, `dirty`) may come ahead of the refresh
/// an earlier list of the submission asked for, not behind it. The texture
/// is then uploaded by a later list too, once more than needed.
fn wide_textures() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        std::env::var_os("VICTORY_WIDE_TEXTURES").is_none_or(|v| v != "0") && wide_refresh()
    })
}

impl Batch {
    /// This thread's last one, emptied ([`SPARE_BATCH`]), or a new one.
    fn reused() -> Batch {
        SPARE_BATCH.take().unwrap_or_default()
    }

    /// Emptied (the room kept) for the thread's next submission.
    fn give_back(mut self) {
        self.flush_copy();
        self.list_number = 0;
        self.refreshes.clear();
        self.index.clear();
        self.textures.clear();
        self.due.clear();
        self.placed.clear();
        self.fills.clear();
        self.ahead.clear();
        self.front = false;
        self.spans.clear();
        self.spans_at.clear();
        self.spans_room.clear();
        self.spans_room_at.clear();
        self.guarded.clear();
        self.spans_steps = 0;
        self.ranges.clear();
        self.touches.clear();
        SPARE_BATCH.set(Some(self));
    }

    /// Per copy that `runs` refresh, the span of all its refreshes, into
    /// [`Batch::spans`]: the submission's one asking asks about those
    /// ([`crate::watch::ask_once`]), and behind flights those of copies
    /// shaders may be writing are looked at ([`Batch::stale_under_flights`]).
    /// One walk over the steps for both, where there were two, each with a
    /// table of its own.
    fn copy_spans(&mut self, runs: &[&HostList]) {
        self.spans.clear();
        self.spans_at.clear();
        self.guarded.clear();
        self.spans_steps = 0;
        for list in runs {
            self.spans_steps += self.copy_spans_of(list);
        }
    }

    /// [`Batch::copy_spans`] goes on with `list`'s steps; how many steps it has.
    fn copy_spans_of(&mut self, list: &HostList) -> usize {
        let deferred = list.deferred();
        self.copy_spans_steps(refreshes_of(&deferred.copies));
        deferred.copies.len()
    }

    /// [`Batch::copy_spans`] goes on with these refreshes (copy, title address, bytes).
    fn copy_spans_steps<'a>(&mut self, refreshes: impl Iterator<Item = (&'a std::sync::Arc<crate::shadow::Shadow>, usize, usize)>) {
        // (Most come several times on end.)
        let mut last = (0, 0);
        for (shadow, address, len) in refreshes {
            let (from, to) = (address, address + len);
            if shadow.guarded_copy() {
                self.guarded.push((from, to));
            }
            let key = std::sync::Arc::as_ptr(shadow) as usize;
            let at = if last.0 == key && key != 0 {
                last.1
            } else {
                match self.spans_at.entry(key) {
                    std::collections::hash_map::Entry::Occupied(at) => *at.get(),
                    std::collections::hash_map::Entry::Vacant(place) => {
                        place.insert(self.spans.len());
                        self.spans.push((shadow.clone(), from, to));
                        self.spans.len() - 1
                    }
                }
            };
            last = (key, at);
            let span = &mut self.spans[at];
            (span.1, span.2) = (span.1.min(from), span.2.max(to));
        }
    }

    /// [`Batch::copy_spans`] of `first` and then the lists walked before, without walking those
    /// again: `first` (the list of steps done on the card, made after the walk) runs before them,
    /// so its copies come first in [`Batch::spans`], as one walk of all would have them. The steps
    /// counted stay those of the lists walked before.
    fn copy_spans_first(&mut self, first: &HostList) {
        let deferred = first.deferred();
        self.copy_spans_first_steps(refreshes_of(&deferred.copies));
    }

    /// [`Batch::copy_spans_first`] of these refreshes.
    fn copy_spans_first_steps<'a>(&mut self, first: impl Iterator<Item = (&'a std::sync::Arc<crate::shadow::Shadow>, usize, usize)>) {
        let (mut spans, mut spans_at) = (std::mem::take(&mut self.spans_room), std::mem::take(&mut self.spans_room_at));
        std::mem::swap(&mut self.spans, &mut spans);
        std::mem::swap(&mut self.spans_at, &mut spans_at);
        // (`spans` are now the others'; ours are empty, with last time's room.)
        self.spans.clear();
        self.spans_at.clear();
        self.copy_spans_steps(first);
        for (shadow, from, to) in spans.drain(..) {
            let key = std::sync::Arc::as_ptr(&shadow) as usize;
            match self.spans_at.entry(key) {
                std::collections::hash_map::Entry::Occupied(at) => {
                    let span = &mut self.spans[*at.get()];
                    (span.1, span.2) = (span.1.min(from), span.2.max(to));
                }
                std::collections::hash_map::Entry::Vacant(place) => {
                    place.insert(self.spans.len());
                    self.spans.push((shadow, from, to));
                }
            }
        }
        spans_at.clear();
        (self.spans_room, self.spans_room_at) = (spans, spans_at);
    }

    /// [`stale_under_flights`] of the submission's refreshes, from
    /// [`Batch::copy_spans`]: the copies shaders may be writing now, in the
    /// order they first come, with the span of all their refreshes.
    fn stale_under_flights(&self) -> Vec<(std::sync::Arc<crate::shadow::Shadow>, usize, usize)> {
        stale_of(
            self.spans
                .iter()
                .filter(|s| s.0.writes_pending())
                .cloned()
                .collect(),
        )
    }

    fn add(&mut self, shadow: &std::sync::Arc<crate::shadow::Shadow>, address: usize, len: usize) {
        let end = address + len;
        let key = std::sync::Arc::as_ptr(shadow) as usize;
        if self
            .ahead
            .get(&key)
            .is_some_and(|&(from, to)| from <= address && end <= to)
        {
            return;
        }
        match self.index.get(&key) {
            Some(&at) => {
                let r = &mut self.refreshes[at];
                (r.1, r.2) = (r.1.min(address), r.2.max(end));
            }
            None => {
                self.index.insert(key, self.refreshes.len());
                self.refreshes.push((shadow.clone(), address, end));
            }
        }
    }

    /// Before shaders are given a range of `shadow`'s copy: its pending
    /// refresh is done, the others stay pending.
    fn flush_one(&mut self, shadow: &std::sync::Arc<crate::shadow::Shadow>) {
        // From here on it is refreshed around what the shaders write. (What
        // is in front of all the steps was, up to here.)
        if !self.front {
            self.ahead
                .remove(&(std::sync::Arc::as_ptr(shadow) as usize));
        }
        let Some(at) = self
            .index
            .remove(&(std::sync::Arc::as_ptr(shadow) as usize))
        else {
            return;
        };
        let (shadow, from, to) = self.refreshes.swap_remove(at);
        // The last entry took its place.
        if let Some(moved) = self.refreshes.get(at) {
            self.index
                .insert(std::sync::Arc::as_ptr(&moved.0) as usize, at);
        }
        let started = std::time::Instant::now();
        if !(crate::watch::light() && shadow.nothing_new(from, to - from)) {
            Self::update(&shadow, from, to);
        }
        let ns = started.elapsed().as_nanos() as u64;
        SPLIT[6].fetch_add(ns, Ordering::Relaxed);
        SPLIT[9].fetch_add(ns, Ordering::Relaxed);
        SPLIT[10].fetch_add(1, Ordering::Relaxed);
    }

    /// Brings `[from, to)` of a copy up to date, timed.
    fn update(shadow: &crate::shadow::Shadow, from: usize, to: usize) {
        let started = std::time::Instant::now();
        let _one = crate::timeline::span("a copy's refresh");
        let copied = shadow.update(from, to - from);
        let us = started.elapsed().as_micros() as u64;
        #[cfg(feature = "diagnostics")]
        crate::copystat::range(from, to - from, us, 0);
        PREPARING[0].fetch_add(us, Ordering::Relaxed);
        PREPARING[1].fetch_add(copied as u64, Ordering::Relaxed);
    }

    /// Whether `staging` is still to be refreshed in this submission (and
    /// notes it refreshed).
    fn texture_due<T>(&mut self, staging: &std::sync::Arc<T>) -> bool {
        self.textures
            .insert(std::sync::Arc::as_ptr(staging) as *const () as usize)
    }

    /// Before a step that writes title memory: pending refreshes are done
    /// first, and textures are checked again after it.
    fn title_written(&mut self) {
        self.flush();
        self.ahead.clear();
        self.textures.clear();
    }

    /// Before the steps of `runs` ([`refresh_front`]), a new part of the
    /// submission beginning at each of `parts`.
    fn refresh_front(&mut self, runs: &[&HostList], parts: &[usize]) {
        // The copies refreshed, by address: as the submission's one asking
        // found them, or found here.
        if self.spans.is_empty() {
            self.copy_spans(runs);
        }
        let mut due = Vec::new();
        // Diagnostics can select the same dense planner as the release build;
        // the older Touch path retains the detailed gap census.
        let spans: Vec<_> = if dense_refresh() && (!cfg!(feature = "diagnostics") || stage41_dense_diag()) {
            let mut plan = DenseFront::new(self.spans.len());
            let mut requests = 0u64;
            for (n, list) in runs.iter().enumerate() {
                if parts.contains(&n) {
                    plan.part();
                }
                for step in &list.deferred().copies {
                    match step {
                        Step::Refresh(shadow, at, len) => {
                            requests += 1;
                            if let Some(&i) = self
                                .spans_at
                                .get(&(std::sync::Arc::as_ptr(shadow) as usize))
                            {
                                plan.refresh(i, *at, *at + *len);
                            }
                        }
                        Step::GpuWrite(shadow, ..) => {
                            if let Some(&i) = self
                                .spans_at
                                .get(&(std::sync::Arc::as_ptr(shadow) as usize))
                            {
                                plan.write(i);
                            }
                        }
                        Step::Texture(staging) if wide_textures() => {
                            if self.texture_due(staging) {
                                due.push(staging.clone());
                            }
                        }
                        _ => {}
                    }
                }
            }
            let spans: Vec<_> = plan
                .finish()
                .map(|(i, from, to)| (self.spans[i].0.clone(), from, to))
                .collect();
            DENSE_REFRESHES[0].fetch_add(requests, Ordering::Relaxed);
            DENSE_REFRESHES[1].fetch_add(spans.len() as u64, Ordering::Relaxed);
            spans
        } else {
            self.touches.clear();
            for (n, list) in runs.iter().enumerate() {
                if parts.contains(&n) {
                    self.touches.push(Touch::Part);
                }
                for step in &list.deferred().copies {
                    match step {
                        Step::Refresh(shadow, at, len) => {
                            self.touches.push(Touch::Refresh(
                                std::sync::Arc::as_ptr(shadow) as usize,
                                *at,
                                *at + *len,
                            ));
                        }
                        Step::GpuWrite(shadow, ..) => self
                            .touches
                            .push(Touch::Write(std::sync::Arc::as_ptr(shadow) as usize)),
                        Step::Texture(staging) if wide_textures() => {
                            if self.texture_due(staging) {
                                due.push(staging.clone());
                            }
                        }
                        _ => {}
                    }
                }
            }
            // Diagnostics: how much of each copy's one span its refreshes really ask for (see `GAPS`).
            #[cfg(feature = "diagnostics")]
            {
                const NEAR: usize = 64 << 10;
                let mut by: ByCopy<Vec<(usize, usize)>> = ByCopy::default();
                for touch in &self.touches {
                    if let Touch::Refresh(copy, from, to) = touch {
                        by.entry(*copy).or_default().push((*from, *to));
                    }
                }
                let (mut span, mut exact, mut pieces) = (0u64, 0u64, 0u64);
                for ranges in by.values_mut() {
                    ranges.sort_unstable();
                    let (mut from, mut to) = ranges[0];
                    span += (ranges.iter().map(|r| r.1).max().unwrap_or(to) - from) as u64;
                    for &(a, b) in &ranges[1..] {
                        if a <= to + NEAR {
                            to = to.max(b);
                        } else {
                            exact += (to - from) as u64;
                            pieces += 1;
                            (from, to) = (a, b);
                        }
                    }
                    exact += (to - from) as u64;
                    pieces += 1;
                }
                GAPS[0].fetch_add(span, Ordering::Relaxed);
                GAPS[1].fetch_add(exact, Ordering::Relaxed);
                GAPS[2].fetch_add(pieces, Ordering::Relaxed);
                GAPS[3].fetch_add(by.len() as u64, Ordering::Relaxed);
            }
            let found = front_spans(self.touches.drain(..));
            found
                .into_iter()
                .filter_map(|(key, from, to)| {
                    Some((
                        self.spans.get(*self.spans_at.get(&key)?)?.0.clone(),
                        from,
                        to,
                    ))
                })
                .collect()
        };
        self.front = true;
        for (shadow, from, to) in &spans {
            self.ahead
                .insert(std::sync::Arc::as_ptr(shadow) as usize, (*from, *to));
        }
        FLUSHES[0].fetch_add(1, Ordering::Relaxed);
        FLUSHES[1].fetch_add(spans.len() as u64, Ordering::Relaxed);
        let _flush = crate::timeline::span("refreshes of copies");
        let started = std::time::Instant::now();
        let before = [0, 2].map(|i| PREPARING[i].load(Ordering::Relaxed));
        // Those known to copy nothing are said so here, unless they are very
        // many: then beside the others.
        const FEW: usize = 256;
        let mut spans = spans;
        let many = spans.len() > FEW;
        if !many {
            let all = spans.len();
            {
                let j = (!journal_short()).then(crate::watch::read_journal);
                spans.retain(|(shadow, from, to)| !nothing_new_with(shadow, j.as_ref(), *from, *to - *from));
            }
            FLUSHES[2].fetch_add((all - spans.len()) as u64, Ordering::Relaxed);
        }
        let ahead = !crate::watch::kept() && spans.len() > 1;
        if ahead {
            let ranges: Vec<(usize, usize)> = spans
                .iter()
                .filter(|r| r.0.asked_ahead())
                .map(|r| (r.1, r.2))
                .collect();
            crate::watch::ask_ahead(&ranges);
        }
        FLUSHES[3].fetch_add(spans.len() as u64, Ordering::Relaxed);
        crate::shadow::wide_chunks(
            due.len(),
            move |i| due[i].refresh(),
            spans.len(),
            SPANS_A_CHUNK,
            move |start, end| {
                let mut need = [0usize; SPANS_A_CHUNK];
                let mut need_len = 0usize;
                let mut skipped = 0u64;
                if many {
                    let j = (!journal_short()).then(crate::watch::read_journal);
                    for (offset, (shadow, from, to)) in spans[start..end].iter().enumerate() {
                        if nothing_new_with(shadow, j.as_ref(), *from, *to - *from) {
                            skipped += 1;
                        } else {
                            need[need_len] = start + offset;
                            need_len += 1;
                        }
                    }
                } else {
                    for idx in start..end {
                        need[need_len] = idx;
                        need_len += 1;
                    }
                }
                if skipped > 0 {
                    FLUSHES[2].fetch_add(skipped, Ordering::Relaxed);
                }
                for &idx in &need[..need_len] {
                    let (shadow, from, to) = &spans[idx];
                    Self::update(shadow, *from, *to);
                }
            },
        );
        if ahead {
            crate::watch::ask_ahead_done();
        }
        // The time counted is the time it took, not the threads' sum.
        let took = started.elapsed().as_micros() as u64;
        let summed: [u64; 2] = std::array::from_fn(|i| {
            PREPARING[[0, 2][i]]
                .load(Ordering::Relaxed)
                .saturating_sub(before[i])
        });
        PREPARING[2].fetch_sub(summed[1], Ordering::Relaxed);
        PREPARING[0].fetch_sub(summed[0], Ordering::Relaxed);
        PREPARING[0].fetch_add(took, Ordering::Relaxed);
        SPLIT[6].fetch_add(started.elapsed().as_nanos() as u64, Ordering::Relaxed);
    }

    /// Before the steps of `runs` ([`ahead_of_writes`]); copies and fills
    /// that `taken` names are not done on the CPU.
    fn refresh_ahead(&mut self, runs: &[&HostList], taken: impl Fn(&HostList, usize) -> bool) {
        let mut copies: ByCopy<std::sync::Arc<crate::shadow::Shadow>> = ByCopy::default();
        let mut touches = Vec::new();
        'steps: for list in runs {
            for (i, step) in list.deferred().copies.iter().enumerate() {
                touches.push(match step {
                    Step::Refresh(shadow, at, len) => {
                        let key = std::sync::Arc::as_ptr(shadow) as usize;
                        copies.entry(key).or_insert_with(|| shadow.clone());
                        Touch::Refresh(key, *at, *at + *len)
                    }
                    Step::GpuWrite(shadow, ..) => {
                        Touch::Write(std::sync::Arc::as_ptr(shadow) as usize)
                    }
                    Step::Copy(..) if taken(list, i) => Touch::Nothing,
                    Step::Copy(..) | Step::Run(_) | Step::Placed(_) => break 'steps,
                    _ => Touch::Nothing,
                });
            }
        }
        let due: Vec<_> = written_spans(touches.into_iter())
            .into_iter()
            .filter_map(|(key, from, to)| Some((copies.get(&key)?.clone(), from, to)))
            .collect();
        for (shadow, from, to) in &due {
            self.ahead
                .insert(std::sync::Arc::as_ptr(shadow) as usize, (*from, *to));
        }
        let started = std::time::Instant::now();
        let before = PREPARING[0].load(Ordering::Relaxed);
        // Those known to copy nothing are left out first, with one take of the journal for all
        // of them (as the refreshes of copies do), not one take per copy on the helpers.
        let due: Vec<_> = {
            let j = (!journal_short()).then(crate::watch::read_journal);
            due.into_iter().filter(|(shadow, from, to)| !nothing_new_with(shadow, j.as_ref(), *from, *to - *from)).collect()
        };
        crate::shadow::wide_each(due.len(), move |i| {
            let (shadow, from, to) = &due[i];
            Self::update(shadow, *from, *to);
        });
        // The time counted is the time it took, not the threads' sum.
        let summed = PREPARING[0].load(Ordering::Relaxed).saturating_sub(before);
        PREPARING[0].fetch_sub(
            summed.saturating_sub(started.elapsed().as_micros() as u64),
            Ordering::Relaxed,
        );
        let ns = started.elapsed().as_nanos() as u64;
        SPLIT[6].fetch_add(ns, Ordering::Relaxed);
        SPLIT[9].fetch_add(ns, Ordering::Relaxed);
    }

    /// Joins `next` to the pending copy when it continues it ([`continues`]); a copy of a later
    /// list counted so (`COPIES_JOINED_ACROSS`).
    fn join_copy(&mut self, next: (usize, usize, usize)) -> bool {
        let Some((last, began)) = self.copy.as_mut() else {
            return false;
        };
        if !continues(*last, next) {
            return false;
        }
        last.2 += next.2;
        if *began != self.list_number {
            COPIES_JOINED_ACROSS.fetch_add(1, Ordering::Relaxed);
        }
        true
    }

    /// Makes the pending copy, with what a copy step did, once for its whole range.
    fn flush_copy(&mut self) {
        let Some(((dst, src, len), _)) = self.copy.take() else {
            return;
        };
        let started = std::time::Instant::now();
        // Into a heap's records: the rounds asked for earlier did not see it (`crate::heap_marks`).
        if crate::heap_marks::on() && crate::descriptor::in_shader_heap(dst, len) {
            crate::heap_marks::prep_wrote();
        }
        crate::heapfeed::cpu_read(src as u64,len as u64);
        crate::heapfeed::cpu_write(dst as u64,len as u64);
        crate::port::copied(dst, src, len);
        copy_mapped(dst as *mut u8, src as *const u8, len, true);
        // With the submission's one asking: the journal learns it.
        crate::watch::wrote(dst, len);
        // What the card holds there may be another value although ours did not change.
        if send::own() {
            crate::shadow::send_copied(dst, len);
        }
        let took = started.elapsed();
        PREPARING[0].fetch_add(took.as_micros() as u64, Ordering::Relaxed);
        SPLIT[7].fetch_add(took.as_nanos() as u64, Ordering::Relaxed);
    }

    /// The fills noted are done.
    fn fill(&mut self) {
        self.flush_copy();
        // Below this many the threads cost more than they save.
        const FEW: usize = 96;
        const PART: usize = 64;
        if self.fills.is_empty() {
            return;
        }
        let started = std::time::Instant::now();
        if self.fills.len() < FEW {
            for (dst, src, len) in self.fills.drain(..) {
                copy_mapped(dst as *mut u8, src as *const u8, len, false);
            }
        } else {
            let fills = std::mem::take(&mut self.fills);
            crate::shadow::wide_each(fills.len().div_ceil(PART), move |i| {
                for &(dst, src, len) in fills.iter().skip(i * PART).take(PART) {
                    copy_mapped(dst as *mut u8, src as *const u8, len, false);
                }
            });
        }
        let took = started.elapsed();
        PREPARING[0].fetch_add(took.as_micros() as u64, Ordering::Relaxed);
        SPLIT[7].fetch_add(took.as_nanos() as u64, Ordering::Relaxed);
    }

    /// The textures due are brought up to date.
    fn refresh_textures(&mut self) {
        if self.due.len() < 2 || !wide_textures() {
            self.due.drain(..).for_each(|staging| staging.refresh());
            return;
        }
        let _textures = crate::timeline::span("textures brought up to date");
        // The time counted is the time it took, not the threads' sum.
        let started = std::time::Instant::now();
        let before = PREPARING[2].load(Ordering::Relaxed);
        let due = std::mem::take(&mut self.due);
        crate::shadow::wide_each(due.len(), move |i| due[i].refresh());
        let summed = PREPARING[2].load(Ordering::Relaxed).saturating_sub(before);
        PREPARING[2].fetch_sub(
            summed.saturating_sub(started.elapsed().as_micros() as u64),
            Ordering::Relaxed,
        );
    }

    fn flush(&mut self) {
        self.refresh_textures();
        self.index.clear();
        if self.refreshes.is_empty() {
            return;
        }
        let (began, all) = (std::time::Instant::now(), self.refreshes.len());
        let _flush = crate::timeline::span("refreshes of copies");
        self.flush_all();
        SPLIT[6].fetch_add(began.elapsed().as_nanos() as u64, Ordering::Relaxed);
        FLUSHES[0].fetch_add(1, Ordering::Relaxed);
        FLUSHES[1].fetch_add(all as u64, Ordering::Relaxed);
    }

    fn flush_all(&mut self) {
        // Most of a flush's copies are as they were: they are told so here,
        // from what the submission's asking found, before anything is asked
        // and any thread woken. (Thousands of them, the heap's buffer views
        // once a frame: on the threads, below.)
        const FEW: usize = 256;
        let light = crate::watch::light();
        if light && self.refreshes.len() <= FEW {
            let started = std::time::Instant::now();
            let all = self.refreshes.len();
            {
                let j = crate::watch::read_journal();
                self.refreshes
                    .retain(|(shadow, from, to)| !shadow.nothing_new_in(&j, *from, *to - *from));
            }
            PREPARING[0].fetch_add(started.elapsed().as_micros() as u64, Ordering::Relaxed);
            FLUSHES[2].fetch_add((all - self.refreshes.len()) as u64, Ordering::Relaxed);
        }
        // One write-watch asking for the copies that lie close together,
        // not one per copy.
        let ahead = !crate::watch::kept() && self.refreshes.len() > 1;
        if ahead {
            let started = std::time::Instant::now();
            let ranges: Vec<(usize, usize)> = self
                .refreshes
                .iter()
                .filter(|r| r.0.asked_ahead())
                .map(|r| (r.1, r.2))
                .collect();
            crate::watch::ask_ahead(&ranges);
            PREPARING[0].fetch_add(started.elapsed().as_micros() as u64, Ordering::Relaxed);
        }
        if wide_refresh() && self.refreshes.len() >= 4 {
            // Each copy on its own, several at a time: a copy's refresh
            // writes that copy and reads title memory, nothing of another's.
            // The time counted is the time it took, not the threads' sum.
            let started = std::time::Instant::now();
            let before = PREPARING[0].load(Ordering::Relaxed);
            FLUSHES[3].fetch_add(self.refreshes.len() as u64, Ordering::Relaxed);
            if light {
                let refreshes = std::mem::take(&mut self.refreshes);
                let many = refreshes.len() > FEW;
                crate::shadow::wide_chunks(
                    0,
                    |_| {},
                    refreshes.len(),
                    SPANS_A_CHUNK,
                    move |start, end| {
                        let mut need = [0usize; SPANS_A_CHUNK];
                        let mut need_len = 0usize;
                        let mut skipped = 0u64;
                        if many {
                            let j = crate::watch::read_journal();
                            for (offset, (shadow, from, to)) in
                                refreshes[start..end].iter().enumerate()
                            {
                                if shadow.nothing_new_in(&j, *from, *to - *from) {
                                    skipped += 1;
                                } else {
                                    need[need_len] = start + offset;
                                    need_len += 1;
                                }
                            }
                        } else {
                            for idx in start..end {
                                need[need_len] = idx;
                                need_len += 1;
                            }
                        }
                        if skipped > 0 {
                            FLUSHES[2].fetch_add(skipped, Ordering::Relaxed);
                        }
                        for &idx in &need[..need_len] {
                            let (shadow, from, to) = &refreshes[idx];
                            Self::update(shadow, *from, *to);
                        }
                    },
                );
            } else {
                let jobs: Vec<Box<dyn FnOnce() + Send>> = self
                    .refreshes
                    .drain(..)
                    .map(|(shadow, from, to)| {
                        Box::new(move || Self::update(&shadow, from, to))
                            as Box<dyn FnOnce() + Send>
                    })
                    .collect();
                crate::shadow::wide_run(jobs);
            }
            let summed = PREPARING[0].load(Ordering::Relaxed).saturating_sub(before);
            PREPARING[0].fetch_sub(
                summed.saturating_sub(started.elapsed().as_micros() as u64),
                Ordering::Relaxed,
            );
        } else {
            for (shadow, from, to) in self.refreshes.drain(..) {
                Self::update(&shadow, from, to);
            }
        }
        if ahead {
            crate::watch::ask_ahead_done();
        }
    }
}

/// Copies title memory at submission. The ranges were checked against their
/// resources when recorded, but the title may since have unmapped pages of
/// them (tiled memory, page mappings), which read as zeros here; a title
/// destination (`title_dst`) that is not all mapped is left alone.
///
/// The source is read through the kernel (`ReadProcessMemory`), which
/// reports an unmapped page instead of faulting. Asking `VirtualQuery` first
/// cost about 2 ms per copy in the title's big pools (it walks the page
/// tables to the region's end), which made copies run at 100-200 MB/s.
pub(crate) fn copy_mapped(dst: *mut u8, src: *const u8, len: usize, title_dst: bool) {
    crate::wc65::reject_native(src as usize,len);
    if title_dst{crate::wc65::reject_native(dst as usize,len);}
    #[cfg(feature = "diagnostics")]
    match crate::copystat::mode() {
        1 => {
            // SAFETY: timing only: the caller vouches for the source.
            unsafe { std::ptr::copy(src, dst, len) };
            return;
        }
        2 => return,
        _ => {}
    }
    if len == 0 {
        return;
    }
    // A title destination that is not all mapped is left alone. Asking
    // Windows first (`VirtualQuery`) walks the page tables to the end of
    // the destination's region: in the title's big blocks that is
    // milliseconds a copy, and it was a seventh of the submitting thread's
    // time in gameplay (run 60: 71 of 500 looks). The kernel's copy below
    // says the same when it fails, so the question is only asked then.
    // `VICTORY_COPY_ASK=1` asks first, as before.
    static ASK: OnceLock<bool> = OnceLock::new();
    let ask_first = title_dst
        && *ASK.get_or_init(|| std::env::var_os("VICTORY_COPY_ASK").is_some_and(|v| v == "1"));
    if ask_first && !crate::texture::committed(dst, len) {
        return;
    }
    if title_dst {
        // The kernel writes the destination: it must not be guarded, and it
        // must be a mapping of the host's.
        crate::watch::materialize(dst as usize, len);
        crate::watch::writing(dst as usize, len);
    }
    #[cfg(feature = "diagnostics")]
    let moved = std::time::Instant::now();
    let since = crate::watch::changes();
    // (A title destination that is away only while the runtime changes a
    // mapping beside it is written when that is done.)
    let whole = read(src, dst, len)
        || title_dst && crate::watch::again_after_change(since, || read(src, dst, len));
    #[cfg(feature = "diagnostics")]
    crate::copystat::add(
        crate::copystat::C::MoveUs,
        moved.elapsed().as_micros() as u64,
    );
    if whole {
        return;
    }
    // The copy failed: a source page is not there, or the destination is
    // not all mapped. Then the destination stays as it is (the kernel may
    // have written its first pages).
    if title_dst && !ask_first && !crate::texture::committed(dst, len) {
        // By the destination's 64 KiB pages: those committed take their bytes, the rest are left
        // as they are. Before, the whole copy was left, and a copy joined of several of the
        // title's (`VICTORY_JOIN_COPIES`) lost them all for one page of one of them.
        const PAGE: usize = 64 << 10;
        let (mut off, mut lost_any) = (0usize, false);
        while off < len {
            let here = dst as usize + off;
            let n = ((here / PAGE + 1) * PAGE - here).min(len - off);
            if crate::texture::committed(dst.wrapping_add(off), n) {
                read_pieces(src.wrapping_add(off), dst.wrapping_add(off), n);
            } else {
                lost_any = true;
            }
            off += n;
        }
        if lost_any {
            crate::watch::lost("a copy of the title's", dst as usize, len);
        }
        return;
    }
    #[cfg(feature = "diagnostics")]
    crate::copystat::add(crate::copystat::C::Fallbacks, 1);
    #[cfg(feature = "diagnostics")]
    let sparse = std::time::Instant::now();
    if !title_dst && len >= 64 << 10 {
        read_sparse(src, dst, len);
    } else {
        read_pieces(src, dst, len);
    }
    #[cfg(feature = "diagnostics")]
    crate::copystat::add(
        crate::copystat::C::SparseUs,
        sparse.elapsed().as_micros() as u64,
    );
}

/// After a failed bulk read into host memory, skip contiguous holes. Never
/// cache the query across copies: the title may remap the same address.
fn read_sparse(src: *const u8, dst: *mut u8, len: usize) {
    use windows_sys::Win32::System::Memory::{
        MEM_COMMIT, MEMORY_BASIC_INFORMATION, PAGE_NOACCESS, VirtualQuery,
    };
    let mut offset = 0;
    while offset < len {
        let at = src.wrapping_add(offset);
        let to = dst.wrapping_add(offset);
        let remaining = len - offset;
        // A view in the runtime's books alone (`VICTORY_SOFT_VIEWS`) is a
        // placeholder to the host, which would have it read as zeros: its
        // bytes come from the pages, and the host is asked only about what
        // lies before the next such view.
        let mut plain = remaining;
        if let Some(soft) = crate::watch::soft() {
            let (from_pages, n) = (soft.read)(at as usize, to, remaining);
            if from_pages && n != 0 {
                offset += n;
                continue;
            }
            if n != 0 {
                plain = n;
            }
        }
        // SAFETY: the query inspects an address and fills a local structure.
        let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
        let size = unsafe { VirtualQuery(at.cast(), &mut info, size_of_val(&info)) };
        let n = (info.BaseAddress as usize)
            .saturating_add(info.RegionSize)
            .saturating_sub(at as usize)
            .min(plain);
        if size != size_of_val(&info) || n == 0 {
            read_pieces(at, to, remaining);
            break;
        }
        if info.State != MEM_COMMIT || info.Protect == PAGE_NOACCESS {
            #[cfg(feature = "diagnostics")]
            crate::copystat::add(crate::copystat::C::Unmapped, n as u64);
            // SAFETY: this path is only used with a writable host destination.
            unsafe { to.write_bytes(0, n) };
        } else if !read(at, to, n) {
            // A mapping may change between query and read.
            read_pieces(at, to, n);
        }
        offset += n;
    }
}

fn read_pieces(src: *const u8, dst: *mut u8, len: usize) {
    // Something is unmapped: page by page (64 KiB, then 4 KiB in a piece
    // that fails), zeros for what cannot be read.
    for_pieces(src as usize, len, 64 << 10, |at, n| {
        let to = dst.wrapping_add(at - src as usize);
        if !read(at as *const u8, to, n) {
            for_pieces(at, n, 4 << 10, |at, n| {
                let to = dst.wrapping_add(at - src as usize);
                if !read(at as *const u8, to, n) {
                    #[cfg(feature = "diagnostics")]
                    crate::copystat::add(crate::copystat::C::Unmapped, n as u64);
                    zero(to, n);
                }
            });
        }
    });
}

/// Zeros at `to`, in one 4 KiB page or two. It may be title memory (the
/// destination of a title's copy), which can go between the question whether
/// it is there and this.
fn zero(to: *mut u8, n: usize) {
    static ZEROS: [u8; 4096] = [0; 4096];
    if n <= ZEROS.len() && crate::safecopy::on() {
        // SAFETY: a destination that is not there fails the copy.
        if !unsafe { crate::safecopy::copy(to, ZEROS.as_ptr(), n) } {
            crate::watch::lost("zeros", to as usize, n);
        }
        return;
    }
    // SAFETY: inside the destination, which is mapped.
    unsafe { to.write_bytes(0, n) };
}

/// Reads title memory at `src` into `dst`; false if a page of it is not
/// readable.
pub(crate) fn read_into(src: *const u8, dst: &mut [u8]) -> bool {
    read(src, dst.as_mut_ptr(), dst.len())
}

/// Reads what is there of the `dst.len()` bytes of title memory at `src`,
/// zeros for the rest; returns how many bytes were there. Safe while the
/// runtime remaps title memory (the kernel, or a copy that takes the fault,
/// reads). What the runtime's record says is mapped is read in one go each,
/// and by pieces where that fails; memory it has no record of by pieces.
pub(crate) fn read_there(src: *const u8, dst: &mut [u8]) -> usize {
    dst.fill(0);
    let (start, len) = (src as usize, dst.len());
    let mut got = 0;
    let mut runs = crate::inplace::shown_runs(start, len);
    if runs.is_empty() {
        runs.push((start, len));
    }
    for (at, n) in runs {
        let piece = &mut dst[at - start..at - start + n];
        if read_into(at as *const u8, piece) {
            got += n;
            continue;
        }
        // (What failed may have written its first pages.)
        piece.fill(0);
        for_pieces(at, n, 64 << 10, |from, n| {
            let piece = &mut dst[from - start..from - start + n];
            if read_into(from as *const u8, piece) {
                got += n;
                return;
            }
            piece.fill(0);
            for_pieces(from, n, 4 << 10, |from, n| {
                let piece = &mut dst[from - start..from - start + n];
                if read_into(from as *const u8, piece) {
                    got += n;
                } else {
                    piece.fill(0);
                }
            });
        });
    }
    got
}

/// Copies `len` bytes from `src` to `dst` unless a source page is not
/// readable.
fn read(src: *const u8, dst: *mut u8, len: usize) -> bool {
    crate::wc65::reject_native(src as usize,len);
    // Views the runtime keeps in its books alone (`VICTORY_SOFT_VIEWS`) are
    // read from their pages, and stay as they are: no view of the host's is
    // made for our reading. What lies between them is read as before.
    if let Some(soft) = crate::watch::soft() {
        let mut done = 0;
        while done < len {
            let (at, to) = (src.wrapping_add(done), dst.wrapping_add(done));
            let (mut from_pages, mut n) = (soft.read)(at as usize, to, len - done);
            if !from_pages && n != 0 && !read_plain(at, to, n) {
                // (Mapped so between the question and the read: once more.)
                (from_pages, n) = (soft.read)(at as usize, to, len - done);
                if !from_pages {
                    return false;
                }
            }
            if n == 0 {
                return false;
            }
            done += n;
        }
        return true;
    }
    // (The kernel's read does not fault into the handler that makes lazily
    // mapped title memory real.)
    crate::watch::materialize(src as usize, len);
    read_plain(src, dst, len)
}

/// [`read`] of memory the host has mapped, or has not.
fn read_plain(src: *const u8, dst: *mut u8, len: usize) -> bool {
    use windows_sys::Win32::System::Diagnostics::Debug::ReadProcessMemory;
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    if crate::safecopy::on() {
        // SAFETY: the destination is mapped writable memory of `len` bytes;
        // a source page that is not there fails the copy.
        return unsafe { crate::safecopy::copy(dst, src, len) };
    }
    let mut done = 0;
    // SAFETY: the destination is mapped writable memory of `len` bytes; the
    // kernel checks the source.
    unsafe { ReadProcessMemory(GetCurrentProcess(), src.cast(), dst.cast(), len, &mut done) != 0 }
}

#[link(name = "ntdll", kind = "raw-dylib")]
unsafe extern "system" {
    /// The kernel's write into a process's memory, `(process, address,
    /// bytes, length, written out)`: an NTSTATUS, negative when a page of
    /// the range is not there or not writable. It changes no protection.
    fn NtWriteVirtualMemory(
        process: *mut std::ffi::c_void,
        base: *mut std::ffi::c_void,
        buffer: *const std::ffi::c_void,
        size: usize,
        written: *mut usize,
    ) -> i32;
}

/// Whether title memory is written with the kernel's own call
/// (`NtWriteVirtualMemory`) and not `WriteProcessMemory`, which first asks
/// what the pages are (as `VirtualQuery` does: about 2 ms a call in the
/// title's big pools, see [`copy_mapped`]): putting back what shaders wrote
/// cost 1.2-1.9 s a frame for 430-800 pieces, 2 ms each whatever their size
/// (run 24). On by default; `VICTORY_DIRECT_WRITES=0` writes as before.
fn direct_writes() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_DIRECT_WRITES").is_none_or(|v| v != "0"))
}

/// Write from live host storage into an already materialized guest range.
/// A guarded publication cannot re-enter the mapping gate to retry.
fn write_open(at: usize, src: *const u8, len: usize) -> bool {
    use windows_sys::Win32::System::{Diagnostics::Debug::WriteProcessMemory, Threading::GetCurrentProcess};
    if crate::safecopy::on() {
        // SAFETY: the caller supplies len live bytes; an inaccessible destination fails the copy.
        return unsafe { crate::safecopy::copy(at as *mut u8, src, len) };
    }
    let mut done = 0;
    // SAFETY: the source is live and both system calls check destination accessibility.
    let ok = unsafe {
        if direct_writes() {
            NtWriteVirtualMemory(GetCurrentProcess(), at as _, src.cast(), len, &mut done) >= 0
        } else {
            WriteProcessMemory(GetCurrentProcess(), at as _, src.cast(), len, &mut done) != 0
        }
    };
    ok && done == len
}

/// Copies host memory into title memory after a submission (what shaders
/// wrote), leaving pages that are not mapped alone.
pub(crate) fn write_mapped(dst: *mut u8, src: *const u8, len: usize) {
    crate::watch::materialize(dst as usize, len);
    let since = crate::watch::changes();
    let write = |at: usize, n: usize| write_open(at, src.wrapping_add(at - dst as usize), n);
    if len == 0 || write(dst as usize, len) {
        return;
    }
    for_pieces(dst as usize, len, 64 << 10, |at, n| {
        if !write(at, n) {
            for_pieces(at, n, 4 << 10, |at, n| {
                if write(at, n) {
                    return;
                }
                // The kernel's write (`VICTORY_SAFE_COPY=0`) fails where a
                // refresh guarded the block again since the caller opened
                // it; and any where the runtime was changing a mapping.
                crate::watch::writing(at, n);
                if !write(at, n) && !crate::watch::again_after_change(since, || write(at, n)) {
                    crate::watch::lost("a host copy's bytes", at, n);
                }
            });
        }
    });
}

/// Calls `f` with the pieces of `[start, start + len)` cut at multiples of
/// `step`.
fn for_pieces(start: usize, len: usize, step: usize, mut f: impl FnMut(usize, usize)) {
    let end = start + len;
    let mut at = start;
    while at < end {
        let next = ((at / step + 1) * step).min(end);
        f(at, next - at);
        at = next;
    }
}

impl Host {
    /// The queue everything of ours runs on, for a call that must go to it
    /// in order with the lists (`crate::tiles`: a texture's levels are
    /// given memory ahead of the list that uploads them).
    pub(crate) fn queue(&self) -> &ID3D12CommandQueue {
        &self.queue
    }

    /// A buffer in the upload heap, mapped for writing.
    /// A buffer of `size` bytes the card writes and we read (a read back),
    /// in the state copies into it need.
    pub(crate) fn read_back_buffer(&self, size: u64) -> Option<ID3D12Resource> {
        let heap = D3D12_HEAP_PROPERTIES {
            Type: D3D12_HEAP_TYPE_READBACK,
            ..Default::default()
        };
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Width: size.max(1),
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            ..Default::default()
        };
        let mut buffer: Option<ID3D12Resource> = None;
        // SAFETY: plain creation of a read-back buffer.
        let made = unsafe {
            self.device.CreateCommittedResource(
                &heap,
                D3D12_HEAP_FLAG_NONE,
                &desc,
                D3D12_RESOURCE_STATE_COPY_DEST,
                None,
                &mut buffer,
            )
        };
        match made {
            Ok(()) => buffer,
            Err(e) => {
                tracing::warn!(error = %e, size, "no read-back buffer");
                None
            }
        }
    }

    pub(crate) fn upload_buffer(&self, size: u64) -> Option<(ID3D12Resource, *mut u8)> {
        MADE[0].fetch_add(1, Ordering::Relaxed);
        MADE[1].fetch_add(size, Ordering::Relaxed);
        if let Some((buffer, data)) = upload_blocks::alloc(self, size, false) {
            #[cfg(feature = "diagnostics")]
            crate::book::made(&buffer, || "an upload buffer (placed)".into());
            return Some((buffer, data));
        }
        let heap = D3D12_HEAP_PROPERTIES {
            Type: D3D12_HEAP_TYPE_UPLOAD,
            ..Default::default()
        };
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Width: size.max(1),
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            ..Default::default()
        };
        let mut buffer: Option<ID3D12Resource> = None;
        let mut data = std::ptr::null_mut();
        // SAFETY: plain creation and mapping of an upload buffer.
        let made = unsafe {
            self.device
                .CreateCommittedResource(
                    &heap,
                    not_resident(),
                    &desc,
                    D3D12_RESOURCE_STATE_GENERIC_READ,
                    None,
                    &mut buffer,
                )
                .and_then(|()| {
                    let b = buffer.as_ref().ok_or_else(windows::core::Error::empty)?;
                    resident_upload(&self.device, b)?;
                    b.Map(0, None, Some(&mut data))
                })
        };
        #[cfg(feature = "diagnostics")]
        if made.is_ok()
            && let Some(b) = &buffer
        {
            crate::book::made(b, || "an upload buffer".into());
        }
        match made {
            Ok(()) => Some((buffer?, data.cast())),
            Err(e) => {
                crate::residency::allocation_error(&e);
                tracing::warn!(error = %e, size, "no upload buffer");
                None
            }
        }
    }

    /// CPU-cached (`WRITE_BACK`, `L0`) read-only GPU buffer in `COMMON` state
    /// (implicitly promotable to `COPY_SOURCE` / `SRV` / `CBV` and decaying
    /// back to `COMMON` after each submission). Lets CPU upload fills hit L3
    /// cache instead of bypassing it through write-combined `UPLOAD` memory.
    pub(crate) fn writeback_upload_buffer(&self, size: u64) -> Option<(ID3D12Resource, *mut u8)> {
        MADE[0].fetch_add(1, Ordering::Relaxed);
        MADE[1].fetch_add(size, Ordering::Relaxed);
        if let Some((buffer, data)) = upload_blocks::alloc(self, size, true) {
            #[cfg(feature = "diagnostics")]
            crate::book::made(&buffer, || "a write-back upload buffer (placed)".into());
            return Some((buffer, data));
        }
        let heap = D3D12_HEAP_PROPERTIES {
            Type: D3D12_HEAP_TYPE_CUSTOM,
            CPUPageProperty: D3D12_CPU_PAGE_PROPERTY_WRITE_BACK,
            MemoryPoolPreference: D3D12_MEMORY_POOL_L0,
            ..Default::default()
        };
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Width: size.max(1),
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            ..Default::default()
        };
        let mut buffer: Option<ID3D12Resource> = None;
        let mut data = std::ptr::null_mut();
        // SAFETY: plain creation and mapping of a CPU write-back L0 buffer.
        let made = unsafe {
            self.device
                .CreateCommittedResource(
                    &heap,
                    not_resident(),
                    &desc,
                    D3D12_RESOURCE_STATE_COMMON,
                    None,
                    &mut buffer,
                )
                .and_then(|()| {
                    let b = buffer.as_ref().ok_or_else(windows::core::Error::empty)?;
                    resident_upload(&self.device, b)?;
                    b.Map(0, None, Some(&mut data))
                })
        };
        #[cfg(feature = "diagnostics")]
        if made.is_ok()
            && let Some(b) = &buffer
        {
            crate::book::made(b, || "a write-back upload buffer".into());
        }
        match made {
            Ok(()) => Some((buffer?, data.cast())),
            Err(e) => {
                crate::residency::allocation_error(&e);
                tracing::warn!(error = %e, size, "no write-back upload buffer");
                None
            }
        }
    }
}

/// The swap chain formats a presented texture can be copied into: its own
/// family's.
pub(crate) fn swap_format(format: DXGI_FORMAT) -> Option<DXGI_FORMAT> {
    Some(match format.0 {
        27..=32 => DXGI_FORMAT_R8G8B8A8_UNORM,
        87 | 90 | 91 => DXGI_FORMAT_B8G8R8A8_UNORM,
        23..=25 => DXGI_FORMAT_R10G10B10A2_UNORM,
        9..=14 => DXGI_FORMAT_R16G16B16A16_FLOAT,
        _ => return None,
    })
}

const BUFFERS: u32 = 2;

struct Presenter {
    swap_chain: IDXGISwapChain3,
    width: u32,
    height: u32,
    format: DXGI_FORMAT,
    copy: HostList,
    /// With presents sent ahead ([`late_free_present`]): a list for each
    /// present in the air, and the submission it last flew as (it is used
    /// again once that one has finished).
    ahead: Vec<(HostList, u64)>,
    hwnd: HWND,
    meter: Meter,
    fps: fps::Overlay,
    composer: Option<crate::compose::Composer>,
    /// The swap chain lets a frame be shown at once ([`tearing`]): its flags, kept for
    /// resizes; and whether presents still ask for it (a refused one turns it off).
    tearing: bool,
    presents_tearing: bool,
    panel: panel::Panel,
}

/// Whether the swap chain may show a frame at once rather than at the next
/// refresh (`DXGI_FEATURE_PRESENT_ALLOW_TEARING`; `VICTORY_TEARING=0`: not). Without it
/// a focused window's present (independent flip) waits for the refresh. Port of
/// VIctory-NVIDIA 8fc22547 (author trustno1-coder): about 2 fps more there.
fn tearing(factory: &IDXGIFactory2) -> bool {
    if std::env::var("VICTORY_TEARING").is_ok_and(|v| v.trim() == "0") {
        return false;
    }
    let Ok(factory) = factory.cast::<IDXGIFactory5>() else {
        return false;
    };
    let mut allowed = windows::core::BOOL(0);
    // SAFETY: writes `allowed` of the given size.
    let asked = unsafe {
        factory.CheckFeatureSupport(
            DXGI_FEATURE_PRESENT_ALLOW_TEARING,
            (&raw mut allowed).cast(),
            size_of_val(&allowed) as u32,
        )
    };
    asked.is_ok() && allowed.as_bool()
}

/// The swap chain's flags for [`tearing`].
fn chain_flags(tearing: bool) -> DXGI_SWAP_CHAIN_FLAG {
    if tearing {
        DXGI_SWAP_CHAIN_FLAG_ALLOW_TEARING
    } else {
        DXGI_SWAP_CHAIN_FLAG(0)
    }
}

/// The frame rate, shown in the window's caption every second and logged
/// every few seconds.
/// Logs how even the frames since the last line were: the median, the 95th
/// and 99th percentile and the longest interval between presents, and how
/// many took over 50 and over 100 ms (a frame rate of 30 with every frame
/// at 33 ms plays smoothly; one with frames of 20 and 80 ms stutters).
/// Port of VIctory-NVIDIA 9fed897 (author shawn).
fn frame_times_line(intervals: &mut Vec<f32>) {
    if intervals.is_empty() {
        return;
    }
    intervals.sort_unstable_by(f32::total_cmp);
    let at = |q: f32| intervals[((intervals.len() - 1) as f32 * q).round() as usize];
    let over = |ms: f32| intervals.iter().filter(|&&t| t > ms).count();
    tracing::info!(
        target: "victory_gpu::frame_times",
        "frame times: {} frames, median {:.1} ms, p95 {:.1}, p99 {:.1}, longest {:.1}; {} over 50 ms, {} over 100 ms",
        intervals.len(),
        at(0.5),
        at(0.95),
        at(0.99),
        intervals[intervals.len() - 1],
        over(50.0),
        over(100.0)
    );
    intervals.clear();
}

struct Meter {
    since: std::time::Instant,
    frames: u32,
    #[cfg(feature = "diagnostics")]
    copy_stats_frames: u64,
    drawn: u64,
    logged: std::time::Instant,
    /// The last present counted, and the intervals between presents since
    /// the last frame-rate line, in ms: what the average hides (stutter).
    last: std::time::Instant,
    intervals: Vec<f32>,
    /// The caption the window had, once read.
    caption: Option<Vec<u16>>,
}

impl Meter {
    fn new() -> Self {
        let now = std::time::Instant::now();
        Meter {
            since: now,
            frames: 0,
            #[cfg(feature = "diagnostics")]
            copy_stats_frames: 0,
            drawn: crate::draw::drawn(),
            logged: now,
            last: now,
            intervals: Vec::with_capacity(512),
            caption: None,
        }
    }

    /// Whether the next frame counted makes the frame-rate line.
    fn line_due(&self) -> bool {
        self.since.elapsed() >= std::time::Duration::from_secs(1)
    }

    /// Counts a presented frame.
    fn frame(&mut self, hwnd: HWND) {
        prof::presented();
        #[cfg(feature = "diagnostics")]
        tracing::debug!(target: "victory_gpu::frame", token = crate::frame::current(), "present");
        #[cfg(feature = "diagnostics")]
        crate::copystat::presented();
        self.frames += 1;
        #[cfg(feature = "diagnostics")]
        {
            self.copy_stats_frames += 1;
        }
        let now = std::time::Instant::now();
        self.intervals
            .push((now - self.last).as_secs_f32() * 1000.0);
        self.last = now;
        let elapsed = self.since.elapsed();
        if elapsed < std::time::Duration::from_secs(1) {
            return;
        }
        let mut meter_phase = crate::timeline::span("meter: frame statistics");
        frame_times_line(&mut self.intervals);
        let drawn = crate::draw::drawn();
        let frames = f64::from(self.frames);
        let fps = frames / elapsed.as_secs_f64();
        let ms = elapsed.as_secs_f64() * 1000.0 / frames;
        let draws = (drawn - self.drawn) as f64 / frames;
        (self.since, self.frames, self.drawn) = (std::time::Instant::now(), 0, drawn);
        // Of a frame, ms preparing submissions and ms waiting for the GPU.
        let [cpu, gpu] =
            [0, 1].map(|i| SUBMISSION_US[i].swap(0, Ordering::Relaxed) as f64 / 1000.0 / frames);
        let [copy_ms, copy_mb, texture_ms, texture_mb] = [0, 1, 2, 3].map(|i| {
            let scale = if i % 2 == 0 { 1e3 } else { 1e6 };
            PREPARING[i].swap(0, Ordering::Relaxed) as f64 / scale / frames
        });
        let [back_ms, back_mb] =
            [0, 1].map(|i| COPY_BACK[i].swap(0, Ordering::Relaxed) as f64 / [1e3, 1e6][i] / frames);
        let dropped = crate::draw::take_dropped() as f64 / frames;
        let indirect = crate::list::take_indirect() as f64 / frames;
        let left_out = crate::pipeline::take_left_out() as f64 / frames;
        let mesh_largest = MESH_GROUPS[0].swap(0, Ordering::Relaxed);
        let mesh_groups = MESH_GROUPS[1].swap(0, Ordering::Relaxed) as f64 / frames;
        let refused = BUDGET_NOTES[0].swap(0, Ordering::Relaxed) as f64 / frames;
        let biggest = BUDGET_NOTES[1].swap(0, Ordering::Relaxed);
        let one_dim = MESH_ONE_DIM_RESCUED.swap(0, Ordering::Relaxed) as f64 / frames;
        tracing::info!(
            "indirect mesh dispatches: the largest group count asked for {mesh_largest} (run: at most 65535), {mesh_groups:.0} groups asked per frame; {refused:.2} indirect records a frame ran empty for want of their list's budget (2^27), the largest cost of one {biggest} (0: under 2^22); {one_dim:.1} records a frame with a Y or Z of 0 run as (X, 1, 1) (VICTORY_MESH_ONE_DIM=0: they run nothing)"
        );
        crate::indirect::merge::line(frames);
        crate::shadow::exact_line(frames);
        crate::descriptor::sync_line(frames);
        late_line(frames);
        crate::queue::behind_line(frames);
        crate::streamline::line(frames);
        card_clock_line(frames, ms);
        two_queues::line(frames);
        #[cfg(feature = "diagnostics")]
        spans::line(frames);
        crate::shadow::back_line(frames);
        submit_split_line(frames);
        crate::hwrt::line();
        meter_phase.next("meter: video memory and counters");
        video_memory_row();
        crate::shadow::unwatched_diff_line(frames);
        crate::shadow::stage28_root_owner_line();
        residency_batch::line();
        fresh_open_line(frames);
        crate::heap_marks::line(frames);
        crate::watch::stage48_hint_line();
        crate::watch::stage49_guard_line();
        #[cfg(feature = "diagnostics")]
        split_line(frames);
        {
            let [passes, pieces, compares] =
                [0, 1, 2].map(|i| CARD_PASSES[i].swap(0, Ordering::Relaxed) as f64 / frames);
            let [rehash_jobs, compare_jobs, compare_store_jobs] = CARD_DISPATCH_PIECES
                .each_ref()
                .map(|n| n.swap(0, Ordering::Relaxed) as f64 / frames);
            if rehash_jobs + compare_jobs + compare_store_jobs > 0.0 {
                tracing::info!(
                    lanes = card_hash_lanes(),
                    rehash_jobs,
                    compare_jobs,
                    compare_store_jobs,
                    logical_mib_per_frame =
                        (rehash_jobs + compare_jobs + compare_store_jobs) / 16.0,
                    "stage15 actual GPU hash work"
                );
            }
            if lazy_card_hashes() {
                let [avoided, added] = LAZY_HASH.each_ref().map(|n| n.swap(0, Ordering::Relaxed));
                tracing::info!(avoided, added, "stage16 lazy baseline hash jobs");
            }
            log_hash_census(frames);
            upload_blocks::log();
            compare_groups::log();
            if stage43_hash_auto() {
                let [selected_groups, selected_pieces] = STAGE43_HASH.each_ref().map(|n| n.load(Ordering::Relaxed));
                tracing::info!(selected_groups, selected_pieces, "stage43 PC-backed hash geometry (cumulative)");
            }
            crate::pooled::stage43_log();
            stage45_args_log();
            crate::idle_release::log();
            crate::resource::stage53_scan_log();
            hash_coverage::line(frames);
            log_descriptor_dirty();
            phase_times::line();
            {
                let _phase = crate::timeline::span("meter: pipeline census");
                pipeline_times::line();
            }
            crate::draw::indirect_batch_line();
            log_hash_join(frames);
            let wc_left = crate::shadow::WC_LEFT.swap(0, Ordering::Relaxed) as f64 / 1e6 / frames;
            let shared = CARD_SHARED_PIECES.swap(0, Ordering::Relaxed) as f64 / frames;
            if shared > 0.0 {
                tracing::info!(
                    "card compare shared {shared:.0} pieces per frame (VICTORY_CARD_SHARE_PIECES)"
                );
            }
            if card_local_results() {
                let [plans, bytes] = CARD_LOCAL_RESULTS
                    .each_ref()
                    .map(|n| n.swap(0, Ordering::Relaxed));
                tracing::info!(
                    plans_per_frame = plans as f64 / frames,
                    result_kib_per_frame = bytes as f64 / frames / 1024.0,
                    "stage7 local compare readback"
                );
            }
            send::log_sized(frames);
            let [attempts, successes] = CARD_STEPS_RETRY_STATS
                .each_ref()
                .map(|s| s.swap(0, Ordering::Relaxed));
            if attempts != 0 {
                tracing::info!(attempts, successes, "stage8 card steps retry");
            }
            if passes + compares + wc_left > 0.0 {
                tracing::info!(
                    "our passes over copies in the card's memory per frame: {passes:.0} hash passes over {pieces:.0} pieces after \
                     ranges were sent up (VICTORY_CARD_REHASH_RUNS=1 joins them: now {}), {compares:.0} compare passes; \
                     {wc_left:.1} MB declared written in write-combined memory left on the card (VICTORY_WC_NO_BACK)",
                    if rehash_runs() { "on" } else { "off" }
                );
            }
            let ro_left = crate::shadow::GPU_RO_LEFT.swap(0, Ordering::Relaxed) as f64 / 1e6 / frames;
            if ro_left > 0.0 {
                tracing::info!(
                    "{ro_left:.1} MB per frame declared written by shaders in memory with a read-only GPU protection, left out (VICTORY_GPU_RO_SKIP)"
                );
            }
            // `VICTORY_GPU_RO_GUARD`, once a minute: that it ran, and whether it tripped.
            if crate::shadow::gpu_ro_guard() {
                static AT: std::sync::Mutex<Option<std::time::Instant>> = std::sync::Mutex::new(None);
                let mut at = AT.lock().unwrap_or_else(|e| e.into_inner());
                if at.is_none_or(|t| t.elapsed() >= std::time::Duration::from_secs(60)) {
                    *at = Some(std::time::Instant::now());
                    let [seen, kept, trips, straddles, compared] =
                        crate::shadow::GUARD_STATS.each_ref().map(|a| a.load(Ordering::Relaxed));
                    tracing::info!(
                        "the read-only skip's guard since the start (VICTORY_GPU_RO_GUARD): {seen} declared ranges touching read-only \
                         memory, {kept} of them kept whole, {compared} spans holding them compared (only those are checked), tripped \
                         {trips} times (the skip is {} now); straddles changed: {straddles} (pieces partly read-only that changed: no trip)",
                        if trips > 0 { "off" } else { "on" }
                    );
                }
            }
        }
        {
            let marked = crate::shadow::WORDS_KEPT[0].load(Ordering::Relaxed);
            let [compared, sent] = [1, 2].map(|i| crate::shadow::WORDS_KEPT[i].swap(0, Ordering::Relaxed) as f64 / 1e6 / frames);
            let resets = crate::shadow::WORDS_KEPT[3].swap(0, Ordering::Relaxed) as f64 / frames;
            if marked > 0 {
                tracing::info!(
                    "copies in the card's memory that go up by changed dwords only, as what shaders wrote in them is on the card alone (VICTORY_CARD_WORDS_KEPT=1): {marked} since the start; per frame {compared:.2} MB of pages the title wrote compared, {sent:.2} MB of them sent up, {resets:.1} parts written with no dword changed (a reset) sent whole"
                );
            }
        }
        {
            let [own, asking, still, all] = [0, 1, 2, 3].map(|i| {
                crate::texture::REFRESH_WAITS[i].swap(0, Ordering::Relaxed) as f64 / 1000.0 / frames
            });
            if all >= 1.0 {
                tracing::info!(
                    "texture refreshes per frame, all threads: {all:.1} ms, of them {own:.1} ms waiting for a texture another thread \
                     is refreshing, {asking:.1} ms asking the write watch and the guards, {still:.1} ms waiting for title memory to \
                     hold still (the runtime remapping it); the rest is reading, hashing and detiling"
                );
            }
            let d: Vec<f64> = crate::texture::DETILES.iter().map(|a| a.swap(0, Ordering::Relaxed) as f64 / frames).collect();
            if d[0] > 0.0 {
                tracing::info!(
                    "textures detiled whole per frame: {:.1}, {:.1} MB; of those after a named write (VICTORY_DETILE_COUNT=1): {:.1}, \
                     {:.0} pages with {:.0} written; written share at most 1/16: {:.1}, at most 1/4: {:.1}, at most 1/2: {:.1}, more: {:.1}",
                    d[0],
                    d[1] / (1 << 20) as f64,
                    d[2],
                    d[3],
                    d[4],
                    d[5],
                    d[6],
                    d[7],
                    d[8],
                );
            }
            if crate::texture::partial() {
                let p: Vec<f64> = crate::texture::PARTIAL.iter().map(|a| a.swap(0, Ordering::Relaxed) as f64 / frames).collect();
                tracing::info!(
                    "partial texture refreshes per frame (VICTORY_TEXTURE_PARTIAL): {:.1}, {:.2} MB read, {:.0} rectangles, \
                     {:.2} ms; whole instead for: no page listed {:.1}, over the share {:.1}, the layout {:.1}, levels on demand \
                     {:.1}, a failed rectangle {:.1}; differing from a whole detile (VICTORY_TEXTURE_PARTIAL_CHECK): {:.2}",
                    p[0],
                    p[1] / (1 << 20) as f64,
                    p[2],
                    p[3] / 1000.0,
                    p[4],
                    p[5],
                    p[6],
                    p[7],
                    p[8],
                    p[9],
                );
            }
            let [tables, waited, ns] =
                crate::descriptor::host::DYNAMIC_WAITS.each_ref().map(|a| a.swap(0, Ordering::Relaxed) as f64 / frames);
            if tables > 0.0 {
                tracing::info!(
                    "dynamic descriptor slots per frame (VICTORY_DYNAMIC_WAIT_COUNT): {tables:.0} tables asked for, {waited:.0} of them \
                     waited for the slots' lock, {:.2} ms waited (all recording threads)",
                    ns / 1e6
                );
            }
            let split = crate::descriptor::host::SPLIT_STATS.each_ref().map(|a| a.load(Ordering::Relaxed));
            if split[0] > 0 {
                tracing::info!(
                    "view split following the title (VICTORY_VIEW_SPLIT_ADAPTIVE), since the start: the line rose {} times; dynamic slots given to the title at once {}, when a table gave them back {}; title views not mirrored while a table held their slot {}, mirrored when it came free {}",
                    split[0], split[1], split[2], split[3], split[4],
                );
            }
            if crate::draw::table_dedupe() {
                let [hits, spared] = crate::draw::TABLE_DEDUPE.each_ref().map(|a| a.swap(0, Ordering::Relaxed) as f64 / frames);
                tracing::info!(
                    "descriptor tables made afresh that reused another's slots per frame (VICTORY_TABLE_DEDUPE): {hits:.0}, {spared:.0} \
                     dynamic slots spared"
                );
            }
            let [filtered, retries, sparse, pages_skipped] = crate::shadow::STAGE41_REFRESH.each_ref().map(|v| v.swap(0, Ordering::Relaxed));
            if filtered + retries + sparse != 0 {
                tracing::info!(filtered, retries, sparse, pages_skipped, "stage41 sparse refresh (reporting window)");
            }
            let paths = crate::shadow::REFRESH_PATHS.each_ref().map(|p| p.each_ref().map(|a| a.swap(0, Ordering::Relaxed) as f64 / frames));
            if paths.iter().any(|p| p[0] > 0.0) {
                let mb = |b: f64| b / (1 << 20) as f64;
                tracing::info!(
                    "title buffer copies refreshed per frame (all threads): by the write watch or the guards {:.0} refreshes, {:.1} MB \
                     looked at, {:.1} MB copied, {:.2} ms; by comparing both sides {:.0}, {:.1} MB, {:.1} MB, {:.2} ms; whole {:.0}, \
                     {:.1} MB, {:.1} MB, {:.2} ms",
                    paths[0][0], mb(paths[0][1]), mb(paths[0][2]), paths[0][3] / 1000.0,
                    paths[1][0], mb(paths[1][1]), mb(paths[1][2]), paths[1][3] / 1000.0,
                    paths[2][0], mb(paths[2][1]), mb(paths[2][2]), paths[2][3] / 1000.0,
                );
                if crate::shadow::copy_changed() {
                    let [looked, changed] = crate::shadow::COPY_CHANGED.each_ref().map(|a| a.swap(0, Ordering::Relaxed) as f64 / frames);
                    tracing::info!(
                        "of what the write watch or the guards had copied per frame, {:.1} MB looked at before the copy, {:.1} MB in \
                         64-byte lines that changed (VICTORY_COPY_CHANGED)",
                        mb(looked),
                        mb(changed)
                    );
                }
            }
            let [lists, copies, us, closing] = SEND_RECORDING.each_ref().map(|a| a.swap(0, Ordering::Relaxed) as f64 / frames);
            if lists > 0.0 {
                tracing::info!(
                    "lists of sends up to copies in the card's memory per frame: {lists:.1}, for {copies:.0} copies, {:.2} ms of the \
                     submitting thread: {:.2} ms recording, {:.2} ms closing and handing them to the queue",
                    us / 1000.0,
                    (us - closing).max(0.0) / 1000.0,
                    closing / 1000.0
                );
            }
            {
                let [asked, us] = [0, 1].map(|i| crate::shadow::WATCH_ASKED[i].swap(0, Ordering::Relaxed) as f64 / frames);
                let unwatched = crate::shadow::WATCH_ASKED[2].load(Ordering::Relaxed);
                let reserves = crate::shadow::RESERVES_WATCHED.each_ref().map(|a| a.load(Ordering::Relaxed));
                if asked > 0.0 || reserves[0] + reserves[2] > 0 {
                    tracing::info!(
                        "write watch asked by refreshes per frame: {asked:.0}, {:.2} ms; copies not watched for good since the start: \
                         {unwatched}; reservations at the title's own address given a write watch (VICTORY_WATCH_ALL_RESERVES): {} \
                         ({} MB), refused with it {}",
                        us / 1000.0,
                        reserves[0],
                        reserves[1] >> 20,
                        reserves[2],
                    );
                }
            }
            let bursts = crate::draw::TEXTURE_BURST[0].swap(0, Ordering::Relaxed);
            if bursts > 0 {
                tracing::info!(
                    "texture passes per frame that took their whole budget under memory pressure for a backlog of due slots \
                     (VICTORY_TEXTURE_BURST): {:.1}",
                    bursts as f64 / frames
                );
            }
            let past = crate::descriptor::host::PAST_SHARE[0].swap(0, Ordering::Relaxed);
            if past > 0 {
                tracing::info!(
                    "title view slots in written pages past the host heap's share per frame: {:.0}; the highest since the start {} \
                     of a share of {} (they read our per-draw tables or the null slot)",
                    past as f64 / frames,
                    crate::descriptor::host::PAST_SHARE[1].load(Ordering::Relaxed),
                    crate::descriptor::host::PAST_SHARE[2].load(Ordering::Relaxed),
                );
            }
            // Where past the share the title writes (log only).
            {
                use crate::descriptor::host::{PAST_BUCKETS, PAST_CHANGED, PAST_TABLES};
                let parts: Vec<[u64; 4]> =
                    PAST_BUCKETS.iter().map(|b| [0, 1, 2, 3].map(|i| b[i].swap(0, Ordering::Relaxed))).collect();
                let low = PAST_CHANGED[0].swap(u64::MAX, Ordering::Relaxed);
                let high = PAST_CHANGED[1].swap(0, Ordering::Relaxed);
                let [tables, table_slots] = [0, 1].map(|i| PAST_TABLES[i].swap(0, Ordering::Relaxed));
                if parts.iter().any(|p| p[0] > 0) || tables > 0 {
                    let each = parts
                        .iter()
                        .map(|p| format!("{:.1}/{:.0}/{:.0}", p[1] as f64 / frames, p[2] as f64 / frames, p[3] as f64 / frames))
                        .collect::<Vec<_>>()
                        .join(" ");
                    tracing::info!(
                        "title view slots past the host heap's share, in 16 parts to the heap's end, per frame (pages changed / \
                         records changed / of them views): {each}; changed slots from {} to {}; tables reaching past the line per \
                         frame: {:.1}, {:.0} slots (past the line; the first look and a moved share count every record once)",
                        if high > 0 { low } else { 0 },
                        high,
                        tables as f64 / frames,
                        table_slots as f64 / frames,
                    );
                }
            }
            let [through, left, filled, short] =
                [0, 1, 2, 3].map(|i| crate::texture::UNLOCKED[i].swap(0, Ordering::Relaxed) as f64 / frames);
            if through + left + filled > 0.0 {
                tracing::info!(
                    "texture refreshes that did not wait for title memory to hold still, per frame (VICTORY_TEXTURE_NO_WAIT=1): \
                     {through:.1} read through the kernel, {left:.1} left for the next refresh (a page was not there), \
                     {filled:.1} first fillings from the pages there (VICTORY_TEXTURE_FILL=0: left empty), {short:.1} of them \
                     with less than was mapped (looked at again)"
                );
            }
            let [read, waited] = [0, 1].map(|i| {
                crate::texture::EXACT_UNLOCKED[i].swap(0, Ordering::Relaxed) as f64 / frames
            });
            if read + waited > 0.0 {
                tracing::info!(
                    "exact texture refreshes (uploads before a bake) that found title memory being remapped, per frame: \
                     {read:.1} read whole through the kernel without waiting, {waited:.1} waited (a page was not there) \
                     (VICTORY_EXACT_NO_WAIT=0: all wait)"
                );
            }
        }
        {
            let across = COPIES_JOINED_ACROSS.swap(0, Ordering::Relaxed) as f64 / frames;
            let [copies, joined] =
                [0, 1].map(|i| COPIES_JOINED[i].swap(0, Ordering::Relaxed) as f64 / frames);
            if copies > 0.0 {
                tracing::info!(
                    "title buffer copies recorded per frame: {copies:.0}, of them {joined:.0} continue the one before \
                     (VICTORY_JOIN_COPIES=1 makes those one copy with it: now {}); joined with an earlier list's: {across:.2}",
                    if join_copies() { "on" } else { "off" }
                );
            }
        }
        // Passes over the heap's buffer views for shaders that pick them by index.
        let picked = crate::draw::HEAP_BUFFER_PASSES.swap(0, Ordering::Relaxed) as f64 / frames;
        let picked_ms =
            crate::draw::HEAP_BUFFER_MICROS.swap(0, Ordering::Relaxed) as f64 / 1e3 / frames;
        // The texture pass over the heap's views: where it ran, and what the
        // pass beside the lists gave the uploads ahead and handed back.
        {
            let per_frame = |n: &std::sync::atomic::AtomicU64| n.swap(0, Ordering::Relaxed) as f64 / frames;
            let t: Vec<f64> = crate::draw::TEXTURE_PASS_NS.iter().map(|n| per_frame(n) / 1e6).collect();
            let (ahead, handed) = (per_frame(&crate::draw::AHEAD_SLOTS), per_frame(&crate::draw::HANDED_BACK));
            if t.iter().sum::<f64>() > 0.0 {
                tracing::info!(
                    "the texture pass per frame (VICTORY_HEAP_TEXTURES_ASIDE={}): {:.1} ms on its thread beside the lists, {:.1} ms on the lists' threads ({:.1} of them the slots handed back to them); {:.1} slots given to the uploads ahead, {:.1} handed back to the lists ({} waiting there)",
                    if crate::draw::textures_aside() { "on" } else { "off" },
                    t[0],
                    t[1] + t[2],
                    t[2],
                    ahead,
                    handed,
                    crate::descriptor::with_view_heap(|h| h.handed.lock().unwrap_or_else(|e| e.into_inner()).len()).unwrap_or(0),
                );
            }
        }
        // Copies between depth textures and their colour twins, each way.
        let [twin_to_depth, twin_to_colour] =
            [2, 3].map(|i| crate::resource::TWINS[i].swap(0, Ordering::Relaxed) as f64 / frames);
        // Depth planes drawn from their twins.
        let planes = crate::resource::PLANES[0].swap(0, Ordering::Relaxed) as f64 / frames;
        // Copies in the card's memory (`crate::shadow::cards`).
        let card = crate::shadow::card_stats();
        #[cfg(feature = "diagnostics")]
        let slow = crate::watch::slow_asks();
        // Over the same frames as the counts above.
        let drops = crate::pipeline::take_drops();
        if self.logged.elapsed() >= std::time::Duration::from_secs(5) {
            self.logged = std::time::Instant::now();
            tracing::info!(
                "placed texture views: {} writes of another view of the texture a slot showed (it kept the old view until the new was made)",
                crate::descriptor::host::KEPT_VIEWS.load(Ordering::Relaxed)
            );
            crate::tiles::status();
            crate::draw::partly_watch::line();
            {
                let [queued, due, away, partly, oldest, again] = [0, 1, 2, 3, 4, 5]
                    .map(|i| crate::draw::HEAP_TEXTURES_QUEUE[i].load(Ordering::Relaxed));
                let [same, parts, tails] =
                    [0, 1, 2].map(|i| crate::draw::HEAP_TEXTURES_PARTLY[i].load(Ordering::Relaxed));
                tracing::info!(
                    "textures picked by index, the queue: {queued} slots, {due} of them due (the oldest not uploaded yet written \
                     {oldest} frames ago), {away} waiting for their memory, {partly} uploaded in part, {again} uploaded whole and \
                     waiting to be looked at again; since the start: {} slots found uploaded already by \
                     the draws that read them through tables, {} writes of tables' slots (due some frames later), {} slots taken out \
                     as read through a table, {parts} uploads of textures not all mapped ({tails} of them without their first page), \
                     {same} looks that found no more mapped; {} slots made stale by a newer view of other memory there, \
                     {} ranges of memory mapped, unmapped or written under texture views ({} dropped), {} slots made due by them, \
                     {} made slots found unmapped and made null",
                    crate::draw::HEAP_TEXTURES_TABLED.load(Ordering::Relaxed),
                    crate::descriptor::host::TABLED_WRITES[0].load(Ordering::Relaxed),
                    crate::descriptor::host::TABLED_WRITES[1].load(Ordering::Relaxed),
                    crate::descriptor::host::STALE[0].load(Ordering::Relaxed),
                    crate::descriptor::host::STALE[1].load(Ordering::Relaxed),
                    crate::descriptor::host::STALE[2].load(Ordering::Relaxed),
                    crate::descriptor::host::STALE[3].load(Ordering::Relaxed),
                    crate::descriptor::host::STALE[4].load(Ordering::Relaxed)
                );
                tracing::info!(
                    "list upload buffers made since the last such line because the pool had none of the size \
                     (VICTORY_LIST_UPLOAD_FLOOR): {}; the PC's memory is short now: {}",
                    LIST_UPLOADS_MADE.swap(0, Ordering::Relaxed),
                    crate::residency::pressured()
                );
                // What the queue's room test (`crate::resource::room`) weighs.
                if let Some([budget, used, blocks, buffers, targets, line]) =
                    crate::resource::room_terms(host().and_then(|h| h.video_memory()))
                {
                    let weighed = used.saturating_sub(blocks) + buffers + targets;
                    tracing::info!(
                        "the texture queue's room: {used} MB in use - {blocks} MB free in texture blocks + {buffers} MB kept for \
                         card copies of title buffers + {targets} MB kept for render targets = {weighed} MB against a line of \
                         {line} MB ({:.1} % of a budget of {budget} MB): {}",
                        line as f64 * 100.0 / budget.max(1) as f64,
                        if weighed < line {
                            "room"
                        } else {
                            "no room, new textures wait"
                        }
                    );
                    let s = crate::resource::SMALL_COUNTS.each_ref().map(|n| n.load(Ordering::Relaxed));
                    let w = crate::resource::SMALL_WHY.each_ref().map(|n| n.load(Ordering::Relaxed));
                    let v = crate::resource::SMALL_NO_VIEW.each_ref().map(|n| n.load(Ordering::Relaxed));
                    if s[0] > 0 || w.iter().any(|&n| n > 0) {
                        tracing::info!(
                            "textures made from their small levels for want of room (VICTORY_SMALL_WHEN_FULL), \
                             since the start: {}, grown to their levels since {}, gone before they grew {}; \
                             waiting to grow now {}; not made small: switch off {}, not filled by the title {}, \
                             not placed {}, an alias {}, refused {}, no smaller level {}, the pass's count \
                             reached {}, the card past 97 % {}, no texture view {} (none {}, of a buffer {}, \
                             unordered {}, other {}); shown from the host copy they had {}; made whole, small \
                             whole {}",
                            s[0],
                            s[1],
                            s[2],
                            crate::resource::small_waiting(),
                            w[0],
                            w[1],
                            w[2],
                            w[3],
                            w[5],
                            w[6],
                            w[7],
                            w[8],
                            w[9],
                            v[0],
                            v[1],
                            v[2],
                            v[3],
                            w[4],
                            crate::resource::SMALL_COUNTS_WHOLE.load(Ordering::Relaxed)
                        );
                    }
                }
                let [looks, mapped, same, staged, all, made, views] =
                    [0, 1, 2, 3, 4, 5, 6].map(|i| {
                        crate::draw::HEAP_TEXTURE_NANOS[i].swap(0, Ordering::Relaxed) / 1_000_000
                    });
                let rest = all.saturating_sub(looks + mapped + same + staged + made + views);
                let parts = crate::draw::HEAP_TEXTURE_REST
                    .each_ref()
                    .map(|n| n.swap(0, Ordering::Relaxed) / 1_000_000);
                let waits = crate::descriptor::LOCK_WAITS
                    .each_ref()
                    .map(|n| n.swap(0, Ordering::Relaxed) / 1_000_000);
                let passes = crate::draw::HEAP_TEXTURE_PASSES
                    .each_ref()
                    .map(|n| n.swap(0, Ordering::Relaxed));
                let slots = crate::draw::HEAP_TEXTURE_SLOTS
                    .each_ref()
                    .map(|n| n.swap(0, Ordering::Relaxed));
                if all > 0 {
                    tracing::info!(
                        "the pass over textures picked by index, in the last 5 seconds: {all} ms in all, of them {looks} ms looking \
                         again at slots uploaded whole, {mapped} ms asking what of a texture's memory is mapped, {same} ms asking \
                         whether a host copy holds what memory holds, {made} ms making host copies (creation and residency), \
                         {views} ms making the slots' views, {staged} ms staging uploads, {} ms the rest; uploaded since the start: \
                         {} textures, {} MB",
                        all.saturating_sub(looks + mapped + same + staged + made + views),
                        crate::draw::HEAP_TEXTURES.load(Ordering::Relaxed),
                        crate::draw::HEAP_TEXTURE_BYTES.load(Ordering::Relaxed) >> 20
                    );
                }
                let served = crate::descriptor::host::SERVED
                    .each_ref()
                    .map(|n| n.swap(0, Ordering::Relaxed));
                if served[0] + served[3] > 0 {
                    tracing::info!(
                        "textures picked by index served for the first time in the last 5 seconds: {} at their first look, \
                         {:.1} frames after they were due ({} at most: the pass's own lateness), {} after their memory was \
                         found not there, {:.1} frames after their write ({} at most)",
                        served[0],
                        served[1] as f64 / served[0].max(1) as f64,
                        served[2],
                        served[3],
                        served[4] as f64 / served[3].max(1) as f64,
                        served[5]
                    );
                }
                if all > 0 || parts[7] > 0 {
                    let [queue, records, prints, ahead, shown, whole, checks, before] = parts;
                    let [
                        n_frame,
                        n_early,
                        n_bake,
                        t_frame,
                        t_early,
                        t_bake,
                        at_time,
                        at_bytes,
                    ] = passes;
                    tracing::info!(
                        "the pass over textures picked by index, its rest in the last 5 seconds: {queue} ms telling the queue \
                         what came of each slot, {records} ms reading the slots' records, {prints} ms fingerprints after uploads \
                         and looks that found the host copy the same, {ahead} ms handing first uploads to the copy queue ahead, \
                         {shown} ms slots shown after their upload, flipped or made at once, {whole} ms asking whether a staged \
                         texture's memory is all there, {checks} ms other checks, {} ms not told apart; waited for locks: the \
                         queue's {} ms by the pass ({} ms by other threads), the views' {} ms by the pass ({} ms by other threads); \
                         {before} ms before the passes' loops (not in the line above); passes: {n_frame} the frame's ({} ms), \
                         {n_early} early ({} ms), {n_bake} before bakes ({} ms), {at_time} stopped at their time, {at_bytes} at their \
                         bytes; slots taken {}: {} looked at again and unchanged, {} memory not there, {} no more of it there, \
                         {} nothing to bring up to date, {} held back for room, {} the same as their host copy, {} uploaded \
                         ahead, {} uploaded in the pass's list, {} read through tables",
                        rest.saturating_sub(
                            queue + records + prints + ahead + shown + whole + checks
                        ),
                        waits[0],
                        waits[1],
                        waits[2],
                        waits[3],
                        t_frame / 1_000_000,
                        t_early / 1_000_000,
                        t_bake / 1_000_000,
                        slots[0],
                        slots[1],
                        slots[2],
                        slots[3],
                        slots[4],
                        slots[5],
                        slots[6],
                        slots[7],
                        slots[8],
                        slots[9],
                    );
                }
                let shown = crate::draw::HEAP_TEXTURE_SHOWN
                    .each_ref()
                    .map(|n| n.swap(0, Ordering::Relaxed));
                let nothing = crate::draw::HEAP_TEXTURE_NOTHING
                    .each_ref()
                    .map(|n| n.swap(0, Ordering::Relaxed));
                let ahead_of = crate::draw::HEAP_TEXTURE_BEFORE
                    .each_ref()
                    .map(|n| n.swap(0, Ordering::Relaxed) / 1_000_000);
                if all > 0 || parts[7] > 0 {
                    let [made_ns, after_ns, flipped_ns, made, after, flipped] = shown;
                    let [due_by_memory, remade, due_list] = ahead_of;
                    tracing::info!(
                        "the pass over textures picked by index, its parts in the last 5 seconds: slots shown: {} ms made at \
                         once ({made}), {} ms shown after their upload ({after}), {} ms flipped ({flipped}); nothing to bring \
                         up to date: {} views of textures the host writes, {} without a texture, {} the host's own texture, {} of \
                         them made at once; before the loops: {due_by_memory} ms making slots due, {remade} ms views made again \
                         and slots flipped, {due_list} ms taking the slots due, {} ms the rest",
                        made_ns / 1_000_000,
                        after_ns / 1_000_000,
                        flipped_ns / 1_000_000,
                        nothing[0],
                        nothing[1],
                        nothing[2],
                        nothing[3],
                        parts[7].saturating_sub(due_by_memory + remade + due_list),
                    );
                }
                if crate::descriptor::host::show_new_later() {
                    tracing::info!(
                        "slots of textures made while lists sent before them ran, shown once those had run \
                         (VICTORY_SHOW_NEW_LATER=1), since the start: {}",
                        crate::descriptor::host::NEW_LATER.load(Ordering::Relaxed)
                    );
                }
                // The queue's lock by place (`crate::descriptor::queue_site`).
                let lock = crate::descriptor::QUEUE_LOCK
                    .each_ref()
                    .map(|row| row.each_ref().map(|n| n.swap(0, Ordering::Relaxed)));
                let [taken, waited, held, skipped] = lock;
                if taken.iter().sum::<u64>() + skipped.iter().sum::<u64>() > 0 {
                    let ms = |ns: u64| ns / 1_000_000;
                    tracing::info!(
                        "the texture queue's lock in the last 5 seconds: taken {} times ({} by the pass asking of or telling of a \
                         slot, {} taking the slots due, {} making slots due, {} noting a slot's record, {} by table reads, {} for \
                         stale views, {} else); waited for {} ms ({}, {}, {}, {}, {}, {}, {} ms by the same places); held {} ms \
                         taking the slots due, {} ms making slots due, {} ms for stale views; not taken {} times, as nothing would \
                         have changed ({} noting a slot's record, {} by table reads, {} for stale views); since the start, {} slots \
                         taken out by a table read after the first of their frame (VICTORY_TABLED_REREAD=1), {} records of textures \
                         the host writes left out of the queue (VICTORY_QUEUE_HOST_TEXTURES=0)",
                        taken.iter().sum::<u64>(),
                        taken[0],
                        taken[1],
                        taken[2],
                        taken[3],
                        taken[4],
                        taken[5],
                        taken[6],
                        ms(waited.iter().sum::<u64>()),
                        ms(waited[0]),
                        ms(waited[1]),
                        ms(waited[2]),
                        ms(waited[3]),
                        ms(waited[4]),
                        ms(waited[5]),
                        ms(waited[6]),
                        ms(held[1]),
                        ms(held[2]),
                        ms(held[5]),
                        skipped.iter().sum::<u64>(),
                        skipped[3],
                        skipped[4],
                        skipped[5],
                        crate::descriptor::host::TABLED_WRITES[2].load(Ordering::Relaxed),
                        crate::descriptor::host::HOST_TEXTURES_LEFT_OUT.load(Ordering::Relaxed),
                    );
                }
            }
            crate::pool::log();
            prof::line();
            if crate::resource::held_levels() {
                let [copies, bytes, grown, whole] = [0, 1, 2, 3].map(|i| crate::resource::HELD[i].load(Ordering::Relaxed));
                let [flipped, missed] = [0, 1].map(|i| crate::descriptor::host::FLIPPED[i].load(Ordering::Relaxed));
                tracing::info!(
                    "textures from the first level viewed (VICTORY_HELD_LEVELS=0: whole), since the start: {copies} host copies of the \
                     levels viewed alone ({} MB on the card, {} MB of title memory whole), {grown} replaced by one with more levels, \
                     {flipped} slots made from their new view after its upload had run ({missed} written again first); {} uploads left \
                     out as the host copy held those bytes (VICTORY_TEXTURE_SAME=0: made); {} MB of texture blocks free; \
                     {} looks for textures to let go, {:.2} ms each, the longest {:.1}",
                    bytes >> 20,
                    whole >> 20,
                    crate::draw::HEAP_TEXTURES_SAME.load(Ordering::Relaxed),
                    crate::pool::texture_room() >> 20,
                    crate::resource::SWEPT_US[0].load(Ordering::Relaxed),
                    crate::resource::SWEPT_US[1].load(Ordering::Relaxed) as f64
                        / 1e3
                        / crate::resource::SWEPT_US[0].load(Ordering::Relaxed).max(1) as f64,
                    crate::resource::SWEPT_US[2].load(Ordering::Relaxed) as f64 / 1e3
                );
            }
            {
                let mode = crate::watch::page_writes();
                let [writes, bytes, guarded, plain] =
                    [0, 1, 2, 3].map(|i| crate::watch::WRITTEN[i].load(Ordering::Relaxed));
                let [kept, dropped, slots, uploaded] = [0, 1, 2, 3]
                    .map(|i| crate::descriptor::host::PAGE_WRITES[i].load(Ordering::Relaxed));
                tracing::info!(
                    "writes behind the guards, since the start: {writes} DirectStorage writes into physical pages at addresses the title had mapped ({} MB); {guarded} guarded 64 KiB blocks of host copies lay under them ({}); {plain} reads to plain addresses finished ({}); {kept} ranges under texture views kept for the texture pass ({dropped} dropped); {slots} slots of placed textures held their bytes, {uploaded} of them uploaded before the write ({}) (VICTORY_PAGE_WRITES: unset or guards opens the guarded blocks, 0 counts only, 1, slots, all)",
                    bytes >> 20,
                    if mode & 1 != 0 {
                        "opened, taken again"
                    } else {
                        "left as they were"
                    },
                    if mode & 4 != 0 {
                        "told as well"
                    } else {
                        "counted only"
                    },
                    if mode & 2 != 0 {
                        "made due again"
                    } else {
                        "left as they were"
                    }
                );
            }
            #[cfg(feature = "diagnostics")]
            tracing::info!(
                "write-watch askings of a millisecond or more: {:.1} a frame, {:.1} ms a frame; the longest asking {:.1} ms",
                slow[0] as f64 / frames,
                slow[1] as f64 / 1e3 / frames,
                slow[2] as f64 / 1e3
            );
            if crate::shadow::cards() {
                let per_frame = |i: usize| card[i] as f64 / frames;
                tracing::info!(
                    "host copies in the card's memory: {} copies {} MB, their bytes from before {} MB; per frame: \
                     {:.1} MB sent up in {:.0} ranges, {:.0} pieces compared on the card, {:.0} of them fetched \
                     ({:.1} MB) with {:.1} more waits for the card ({:.1} ms)",
                    card[7],
                    card[8] >> 20,
                    card[9] >> 20,
                    per_frame(0) / 1e6,
                    per_frame(1),
                    per_frame(2),
                    per_frame(3),
                    per_frame(4) / 1e6,
                    per_frame(5),
                    per_frame(6) / 1e3
                );
            }
            let [raw_srv, raw_uav] = crate::descriptor::host::raw_view_counts();
            tracing::info!(
                "{fps:.1} fps, {ms:.1} ms/frame ({cpu:.1} preparing: copies {copy_ms:.1} ms \
                 {copy_mb:.1} MB, textures {texture_ms:.1} ms {texture_mb:.1} MB; {gpu:.1} on the \
                 GPU; {back_ms:.1} copying back {back_mb:.1} MB), {draws:.0} draws/frame, \
                 dropped {dropped:.0} without a host pipeline ({making} being made) and \
                 {indirect:.0} indirect ({left_out:.0} of all these left out on purpose: \
                 ray-tracing passes and the structure builder's stages while it is off); heap buffers {picked:.1} passes {picked_ms:.1} ms; texture slots written so far: {placed} placed, {objects} of objects; \
                 textures picked by index: {picked_textures} uploaded so far ({picked_mb} MB), \
                 {picked_waiting} waiting, {picked_away} passed over unmapped; depth textures with unordered access: {du0} made, bound as depth {du1}x, cleared as depth {du2}x, unordered views refused {du3}x; buffer views left null as the host would refuse them: {refused}; \
                 raw view clamp (past end, shortened, sub-dword, unaligned) since start: SRV {raw_srv:?}, UAV {raw_uav:?}",
                picked_textures = crate::draw::HEAP_TEXTURES.load(Ordering::Relaxed),
                picked_mb = crate::draw::HEAP_TEXTURE_BYTES.load(Ordering::Relaxed) >> 20,
                picked_waiting = crate::draw::HEAP_TEXTURES_WAITING.load(Ordering::Relaxed),
                picked_away = crate::draw::HEAP_TEXTURES_AWAY.load(Ordering::Relaxed),
                du0 = crate::resource::DEPTH_UNORDERED[0].load(Ordering::Relaxed),
                du1 = crate::resource::DEPTH_UNORDERED[1].load(Ordering::Relaxed),
                du2 = crate::resource::DEPTH_UNORDERED[2].load(Ordering::Relaxed),
                du3 = crate::resource::DEPTH_UNORDERED[3].load(Ordering::Relaxed),
                refused = format!(
                    "{} ({} copies made of views off their buffer's elements); depth twins: {} alive, {} depth textures left without one; twin copies per frame: {twin_to_depth:.1} into depth textures, {twin_to_colour:.1} into twins; depth planes: {planes:.1} drawn from their twins per frame, {} times not given back to a twin, {} times used before the pass",
                    crate::descriptor::host::REFUSED_VIEWS.load(Ordering::Relaxed),
                    crate::shadow::OWN_MADE.load(Ordering::Relaxed),
                    crate::resource::TWINS[0].load(Ordering::Relaxed),
                    crate::resource::TWINS[1].load(Ordering::Relaxed),
                    crate::resource::PLANES[1].load(Ordering::Relaxed),
                    crate::resource::PLANES[2].load(Ordering::Relaxed)
                ),
                making = crate::pipeline::making(),
                placed = crate::descriptor::host::PLACED_TEXTURE_SLOTS.load(Ordering::Relaxed),
                objects = crate::descriptor::host::OBJECT_TEXTURE_SLOTS.load(Ordering::Relaxed)
            );
            #[cfg(feature = "diagnostics")]
            {
                let put = [0, 1, 2, 3]
                    .map(|i| crate::shadow::PUT[i].swap(0, Ordering::Relaxed) as f64 / frames);
                tracing::info!(
                    "what shaders wrote put into title memory per frame (VICTORY_EXACT_BACK): {:.0} pieces in {:.0} writes, {:.1} MB; {:.0} pieces joined over gaps",
                    put[0],
                    put[1],
                    put[2] / 1e6,
                    put[3]
                );
                traffic::line(self.copy_stats_frames as f64);
                crate::copystat::log(std::mem::take(&mut self.copy_stats_frames) as f64);
            }
            // Which draws and dispatches did not run, by reason (in release
            // too: the distant flashing on a 12 GB card left 100-360 a frame
            // with no pipeline being made and no reason in its log).
            for (why, n) in drops.iter().take(if cfg!(feature = "diagnostics") { 40 } else { 12 }) {
                tracing::info!("dropped {:.1}/frame: {why}", *n as f64 / frames);
            }
            // The card's memory by what holds it, once a minute: its use grows
            // past the budget over a session while the texture pool stays flat
            // (#133), and no release line said what grew. What is left over is
            // not ours to count (driver, pipelines, DLSS and frame generation).
            static MEMORY_LINES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
            if MEMORY_LINES.fetch_add(1, Ordering::Relaxed).is_multiple_of(12)
                && let Some([budget, used, ..]) = host().and_then(|h| h.video_memory())
            {
                let mb = |b: u64| b >> 20;
                let textures = crate::resource::HOST_TEXTURES[1].load(Ordering::Relaxed);
                let filled = crate::resource::KINDS[1].load(Ordering::Relaxed);
                let free_blocks = crate::pool::texture_room();
                let tiles = crate::tiles::given_total();
                let card = crate::shadow::card_stats_alive();
                let ours = textures + free_blocks + tiles + card[0] + card[1];
                tracing::info!(
                    "the card's memory by what holds it: {} MB in use of a budget of {} MB; host textures {} MB \
                     ({} MB the title fills, {} MB render targets and twins); free space in texture blocks {} MB; \
                     tiles {} MB; copies of title buffers and windows {} MB (of them tiles of windows the CPU maps {} MB), \
                     their before-twins {} MB; \
                     {} pipelines made; not counted by the layer {} MB",
                    mb(used),
                    mb(budget),
                    mb(textures),
                    mb(filled),
                    mb(textures.saturating_sub(filled)),
                    mb(free_blocks),
                    mb(tiles),
                    mb(card[0]),
                    mb(crate::shadow::mapped_window_tiles()),
                    mb(card[1]),
                    crate::pipeline::made(),
                    mb(used.saturating_sub(ours))
                );
                // Long sessions (#414), log only: host slots keeping released resources alive (a
                // window of 65,536 slots a minute, in turn), and the write watch's journal size.
                // The slot count (`VICTORY_KEPT_CENSUS=1`, off): a lock and a view lookup for each
                // of the window's slots, on this thread, while the title plays.
                {
                    static WINDOW: AtomicU64 = AtomicU64::new(0);
                    static CENSUS_ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
                    const N: usize = 1 << 16;
                    let (journal, fast) = crate::watch::journal_entries();
                    let census_on = *CENSUS_ON.get_or_init(|| crate::switch::on("VICTORY_KEPT_CENSUS"));
                    let census = census_on.then(|| crate::descriptor::with_view_heap(|heap| {
                        let slots = heap.slots().max(1);
                        let from = (WINDOW.fetch_add(N as u64, Ordering::Relaxed) as usize) % slots;
                        let (kept, stale) = heap.kept_census(from, N);
                        (from, slots, kept, stale)
                    })).flatten();
                    let released = crate::descriptor::host::STALE_RELEASED.each_ref().map(|a| a.load(Ordering::Relaxed));
                    if !census_on {
                        tracing::info!(
                            "host slots made null since the start (VICTORY_RELEASE_STALE_SLOTS): {} slots, {} MB; the write \
                             watch's journal: {journal} pages ({fast} in the fast map); slots that keep a released \
                             resource are counted with VICTORY_KEPT_CENSUS=1",
                            released[0],
                            released[1] >> 20,
                        );
                    }
                    if let Some((from, slots, kept, stale)) = census {
                        tracing::info!(
                            "host slots {from}..{} of {slots}: {kept} keep a host resource, {stale} of them made from a view whose \
                             resource was released (they keep its card memory until written again); made null since the start \
                             (VICTORY_RELEASE_STALE_SLOTS): {} slots, {} MB; the write watch's journal: {journal} pages ({fast} in \
                             the fast map)",
                            (from + N).min(slots),
                            released[0],
                            released[1] >> 20,
                        );
                    }
                }
                // What the "render targets and twins" share holds, by kind and size (log only).
                {
                    let c = crate::resource::CENSUS.each_ref().map(|r| [r[0].load(Ordering::Relaxed), r[1].load(Ordering::Relaxed)]);
                    let kinds: Vec<String> = crate::resource::CENSUS_KINDS
                        .iter()
                        .enumerate()
                        .map(|(i, name)| format!("{name} {} ({} MB)", c[i][0], mb(c[i][1])))
                        .collect();
                    tracing::info!(
                        "host textures the title does not fill, by kind: {}; by size: under 4 MB {} ({} MB), 4 to 16 MB {} ({} MB), 16 to 64 MB {} ({} MB), 64 MB and more {} ({} MB)",
                        kinds.join(", "),
                        c[5][0], mb(c[5][1]), c[6][0], mb(c[6][1]), c[7][0], mb(c[7][1]), c[8][0], mb(c[8][1]),
                    );
                }
                // The PC's memory beside it: PCs of 32 GB sat at their limit (#222, #159, #111)
                // and no release line said what of the process's memory is the layer's.
                // What is left over is the title's own memory, the driver's and the
                // runtime's.
                if let Some([physical, free, limit, left]) = crate::residency::system_memory() {
                    let (in_memory, committed) = panel::process_memory();
                    let alive = ALIVE.each_ref().map(|n| n.load(Ordering::Relaxed));
                    let mirrors = crate::shadow::live_span_bytes();
                    let staging = crate::texture::live_staging_bytes();
                    let in_pc = crate::resource::IN_PC_MADE[1].load(Ordering::Relaxed);
                    let read_back = crate::texback::pool_bytes();
                    let copies = crate::shadow::copies_alive();
                    tracing::info!(
                        "the PC's memory: this process has {} MB committed, {} MB of it in physical memory; \
                         the PC has {} MB of {} MB physical memory free and {} MB of {} MB left to commit; \
                         of the layer's: copies of title buffers and windows {} MB, texture staging {} MB, \
                         the lists' scratch chunks {} MB ({} MB of them kept spare), their other upload \
                         buffers {} MB, read-back buffers kept {} MB, textures made in the PC's memory \
                         since the start {} MB; {} host lists and {} preludes alive; {} host copies of title \
                         memory copying {} MB, {} snapshot buffers kept reserving {} MB",
                        mb(committed),
                        mb(in_memory),
                        mb(free),
                        mb(physical),
                        mb(left),
                        mb(limit),
                        mb(mirrors),
                        mb(staging),
                        mb(alive[2]),
                        mb(alive[4]),
                        mb(alive[7]),
                        mb(read_back),
                        mb(in_pc),
                        alive[0],
                        PRELUDES_ALIVE.load(Ordering::Relaxed),
                        copies[0],
                        mb(copies[1]),
                        copies[2],
                        mb(copies[3])
                    );
                    tracing::info!(
                        "spare scratch chunks let go under host memory pressure since the start: {} ({} MB); up \
                         to {} MB of spares are kept through it (VICTORY_SPARE_WARM_MB)",
                        SPARE_PRESSURE_TRIMMED[0].load(Ordering::Relaxed),
                        mb(SPARE_PRESSURE_TRIMMED[1].load(Ordering::Relaxed)),
                        mb(spare_warm())
                    );
                    // Tiled windows (`VICTORY_WINDOWS_TILED`), when on.
                    if let Some(line) = crate::shadow::tiled_line() {
                        tracing::info!("{line}");
                    }
                    if retirement::detailed() {
                        let (commit, limit, _, private) = commit_now();
                        let arena = CARD_WORK.try_lock().ok().and_then(|work| work.as_ref()
                            .map(|work| (work.taken, work.jobs_taken, work.out)));
                        let quarantine = RETIRED.try_lock().ok().map(|retired| {
                            if stage41_bulk_retire() { retired.iter().map(|(_, object)| object.count()).sum::<u64>() }
                            else { retired.len() as u64 }
                        });
                        let idle_upload_bytes = LIST_UPLOAD_POOL.try_lock().ok().map(|p| p.1);
                        let idle_batch_buffers = BATCH_SPARES.try_lock().ok().map(|p| p.len());
                        let idle_preludes = PRELUDES.try_lock().ok().map(|p| p.len());
                        tracing::info!(mirrors, staging, scratch_bytes = alive[2],
                            idle_scratch_bytes = alive[4], active_upload_bytes = alive[7],
                            ?idle_upload_bytes, ?idle_batch_buffers, ?idle_preludes,
                            read_back_pool_bytes = read_back,
                            "stage25 known memory categories (not additive, not driver commit)");
                        tracing::info!(commit, limit, private, ?arena,
                            retired_waiting = BURY_WAITING.load(Ordering::Relaxed),
                            ?quarantine,
                            allocator_renews = ALLOCATOR_TRIMS[0].load(Ordering::Relaxed),
                            "stage24b allocation lifetime census (counts, not driver byte attribution)");
                    }
                    crate::residency::memory_map_line();
                }
            }
        }
        if self.caption.is_none() {
            // The window's own text, read without a message.
            let mut buffer = vec![0u16; 512];
            // SAFETY: a window handle and a buffer of that length.
            let n = unsafe { InternalGetWindowText(hwnd, &mut buffer) };
            buffer.truncate(n.max(0) as usize);
            self.caption = Some(buffer);
        }
        let Some(caption) = &self.caption else { return };
        // One decimal below 1 fps (a 0 reads as a stopped picture), and the
        // pipelines being made while there are some.
        let fps_text = if fps < 0.95 { format!("{fps:.1}") } else { format!("{fps:.0}") };
        let making = crate::pipeline::making();
        let making = if making > 0 { format!(", making {making} pipelines") } else { String::new() };
        let text = format!(" | VIctory {fps_text} fps {ms:.1} ms/frame {draws:.0} draws/frame{making}");
        let mut text: Vec<u16> = caption.iter().copied().chain(text.encode_utf16()).collect();
        text.push(0);
        // Setting the text waits for the window's thread (a title thread,
        // which may not pump for a while), so a thread of ours does it and
        // presenting never waits; it takes the newest text when free.
        static PENDING: Mutex<Option<(usize, Vec<u16>)>> = Mutex::new(None);
        static SETTER: std::sync::Once = std::sync::Once::new();
        *PENDING.lock().unwrap_or_else(|e| e.into_inner()) = Some((hwnd.0 as usize, text));
        SETTER.call_once(|| {
            let _ = std::thread::Builder::new()
                .name("victory-caption".into())
                .spawn(|| {
                    loop {
                        let next = PENDING.lock().unwrap_or_else(|e| e.into_inner()).take();
                        match next {
                            // SAFETY: a window handle and a NUL-terminated text.
                            Some((hwnd, text)) => unsafe {
                                let _ = SetWindowTextW(HWND(hwnd as *mut _), PCWSTR(text.as_ptr()));
                            },
                            None => std::thread::sleep(std::time::Duration::from_millis(100)),
                        }
                    }
                });
        });
    }
}

impl Host {
    /// Shows `texture`, which is in `state` (a host state) and stays in it,
    /// as frame `frame` (saved if captures are on). `None` if nothing was
    /// shown; else, in diagnostics builds, whether the frame was black.
    #[allow(dead_code)]
    pub(crate) fn present(&self, texture: &ID3D12Resource, state: u32, frame: u64) -> Option<bool> {
        self.present_planes(texture, state, None, frame)
    }

    /// Shows `texture`, optionally alpha-compositing a second `overlay` plane
    /// over it (Series S two-plane presentation), and returns them to their states.
    pub(crate) fn present_planes(
        &self,
        texture: &ID3D12Resource,
        state: u32,
        overlay: Option<(&ID3D12Resource, u32)>,
        frame: u64,
    ) -> Option<bool> {
        // The one before, if out on its own thread, has returned: the swap
        // chain's back buffer index is the one after it.
        present_aside::wait();
        // SAFETY: a live resource.
        let hdr_output = crate::hdr::display_info().is_some();
        // The title may supply the SDR interface before the HDR scene.
        let (texture, state, overlay) = if hdr_output {
            match overlay {
                Some((other, other_state)) if unsafe {
                    swap_format(other.GetDesc().Format) == Some(DXGI_FORMAT_R10G10B10A2_UNORM)
                        && swap_format(texture.GetDesc().Format) != Some(DXGI_FORMAT_R10G10B10A2_UNORM)
                } => (other, other_state, Some((texture, state))),
                _ => (texture, state, overlay),
            }
        } else { (texture, state, overlay) };
        let desc = unsafe { texture.GetDesc() };
        let planes = overlay.and_then(|(over, over_state)| {
            // SAFETY: a live overlay resource.
            let over_desc = unsafe { over.GetDesc() };
            Some((
                over,
                D3D12_RESOURCE_STATES(over_state as i32),
                crate::compose::view(&desc)?,
                crate::compose::view(&over_desc)?,
            ))
        });
        // The title's 16:9 output is scaled to the monitor by DXGI. On a
        // differently shaped fullscreen display that would stretch it, so
        // compose into a monitor-sized buffer with black bars instead.
        let source_size = (desc.Width as u32, desc.Height);
        let fitted = fullscreen_output_size(source_size);
        // (The buffer the size this process sees the monitor at; the fit by the
        // shape of its mode in pixels.)
        let target_size = fitted.map(|(buffer, _)| buffer);
        let fit = fitted.map_or([1.0, 1.0], |(_, mode)| crate::compose::fit_span(source_size, mode));
        let letterbox = target_size.is_some();
        let composite = if let Some(planes) = planes {
            Some(planes)
        } else if letterbox {
            let Some(view) = crate::compose::view(&desc) else {
                tracing::warn!(
                    format = desc.Format.0,
                    "cannot letterbox this display format"
                );
                return bars_failed();
            };
            Some((texture, D3D12_RESOURCE_STATES(state as i32), view, view))
        } else {
            None
        };
        let format = if composite.is_some() {
            if hdr_output && swap_format(desc.Format) == Some(DXGI_FORMAT_R10G10B10A2_UNORM) {
                DXGI_FORMAT_R10G10B10A2_UNORM
            } else { DXGI_FORMAT_R8G8B8A8_UNORM }
        } else {
            let Some(format) = swap_format(desc.Format) else {
                tracing::warn!(format = desc.Format.0, "cannot present this format");
                return None;
            };
            format
        };
        let (width, height) = target_size.unwrap_or(source_size);
        let mut presenter = self.presenter.lock().unwrap_or_else(|e| e.into_inner());
        if presenter.is_none() {
            *presenter = match self.presenter(width, height, format) {
                Ok(p) => Some(p),
                Err(e) => {
                    tracing::warn!(error = %e, "no swap chain");
                    return None;
                }
            };
        }
        let state_u32 = state;
        let p = presenter.as_mut()?;
        if letterbox {
            static NOTED: std::sync::Once = std::sync::Once::new();
            NOTED.call_once(|| {
                tracing::info!(
                    source = ?source_size,
                    output = ?(width, height),
                    "fullscreen output fitted to the monitor with black bars"
                )
            });
        }
        if composite.is_some() && p.composer.is_none() {
            let Some(made) = composer_for(self, format, letterbox) else {
                if letterbox {
                    drop(presenter);
                    return None;
                }
                // Being made aside: the first plane alone meanwhile.
                drop(presenter);
                return self.present_planes(texture, state_u32, None, frame);
            };
            match made {
                Ok(c) => p.composer = Some(c),
                Err(e) => {
                    tracing::warn!(error = %e, "display composer not made");
                    if letterbox {
                        return bars_failed();
                    }
                    drop(presenter);
                    return self.present_planes(texture, state_u32, None, frame);
                }
            }
        }
        if (p.width, p.height, p.format) != (width, height, format) {
            // Presents sent ahead hold back buffers until they have run.
            settle_now(WHY_SYNC);
            crate::streamline::resizing();
            crate::streamline::fsr::resizing();
            // SAFETY: no back buffer is held; every submission was waited for.
            let resized = unsafe {
                p.swap_chain
                    .ResizeBuffers(BUFFERS, width, height, format, chain_flags(p.tearing))
            };
            match resized {
                Ok(()) => {
                    if p.format != format {
                        p.composer = None;
                    }
                    (p.width, p.height, p.format) = (width, height, format);
                    if crate::hdr::hdr_enabled() { crate::hdr::apply_swap_chain(&p.swap_chain, format); }
                    tracing::info!(
                        width,
                        height,
                        format = format.0,
                        frame,
                        "the swap chain's buffers were made again for another size or format"
                    );
                    self.log_video_memory("right after the swap chain's buffers were made again");
                }
                Err(e) => {
                    tracing::warn!(error = %e, width, height, "swap chain not resized");
                    return None;
                }
            }
        }
        if composite.is_some() && p.composer.is_none() {
            let Some(made) = composer_for(self, format, letterbox) else {
                if letterbox {
                    drop(presenter);
                    return None;
                }
                drop(presenter);
                return self.present_planes(texture, state_u32, None, frame);
            };
            match made {
                Ok(c) => p.composer = Some(c),
                Err(e) => {
                    tracing::warn!(error = %e, "display composer not made after resize");
                    if letterbox {
                        return bars_failed();
                    }
                    drop(presenter);
                    return self.present_planes(texture, state_u32, None, frame);
                }
            }
        }
        let state = D3D12_RESOURCE_STATES(state_u32 as i32);
        // SAFETY: our swap chain, list and live source texture(s).
        unsafe {
            let index = p.swap_chain.GetCurrentBackBufferIndex();
            let Ok(back) = p.swap_chain.GetBuffer::<ID3D12Resource>(index) else {
                return None;
            };
            // Sent ahead ([`late_free_present`]) unless the frame is to be
            // read back at once (a saved or listed frame): then a list of
            // its own, one whose last flight has finished or a new one.
            #[cfg(feature = "diagnostics")]
            let read_now = crate::capture::wanted(frame) || crate::capture::listed(frame);
            #[cfg(not(feature = "diagnostics"))]
            let read_now = false;
            let slot = if late_free_present() && !read_now {
                let finished = FINISHED.load(Ordering::Acquire);
                p.ahead
                    .iter()
                    .position(|(_, flown)| *flown <= finished)
                    .or_else(|| {
                        let list = self.new_list().ok()?;
                        list.close();
                        p.ahead.push((list, 0));
                        Some(p.ahead.len() - 1)
                    })
            } else {
                None
            };
            let copy = match slot {
                Some(i) => &p.ahead[i].0,
                None => &p.copy,
            };
            copy.reset();
            copy.keep(texture);
            let list = &copy.list;
            let composed = if let Some((over, over_state, base_fmt, over_fmt)) = composite {
                copy.keep(over);
                if let Some(composer) = p.composer.as_mut() {
                    let mut pre = Vec::with_capacity(3);
                    if state != D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE {
                        pre.push(transition(
                            texture,
                            state,
                            D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE,
                        ));
                    }
                    if over_state != D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE {
                        pre.push(transition(
                            over,
                            over_state,
                            D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE,
                        ));
                    }
                    pre.push(transition(
                        &back,
                        D3D12_RESOURCE_STATE_PRESENT,
                        D3D12_RESOURCE_STATE_RENDER_TARGET,
                    ));
                    list.ResourceBarrier(&pre);
                    let compose_slot = slot.map_or(0, |i| i + 1);
                    if let Err(err) = composer.record(
                        self,
                        compose_slot,
                        list,
                        [(texture, base_fmt), (over, over_fmt)],
                        &back,
                        (width, height),
                        fit,
                    ) {
                        copy.close();
                        drop(back);
                        drop(presenter);
                        if letterbox {
                            tracing::warn!(%err, "could not record fullscreen aspect-ratio fit");
                            return bars_failed();
                        }
                        tracing::warn!(%err, "could not record display composite; presenting the base plane");
                        return self.present_planes(texture, state_u32, None, frame);
                    }
                    static ONCE: std::sync::atomic::AtomicBool =
                        std::sync::atomic::AtomicBool::new(false);
                    if !ONCE.swap(true, Ordering::Relaxed) {
                        tracing::info!(
                            frame,
                            width,
                            height,
                            base_format = base_fmt.0,
                            overlay_format = over_fmt.0,
                            "display output: compositing two planes (overlay active)"
                        );
                    }
                    let mut post = Vec::with_capacity(3);
                    if state != D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE {
                        post.push(transition(
                            texture,
                            D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE,
                            state,
                        ));
                    }
                    if over_state != D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE {
                        post.push(transition(
                            over,
                            D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE,
                            over_state,
                        ));
                    }
                    post.push(transition(
                        &back,
                        D3D12_RESOURCE_STATE_RENDER_TARGET,
                        D3D12_RESOURCE_STATE_COPY_DEST,
                    ));
                    list.ResourceBarrier(&post);
                    true
                } else {
                    false
                }
            } else {
                false
            };
            if !composed {
                let mut pre = Vec::with_capacity(2);
                if state != D3D12_RESOURCE_STATE_COPY_SOURCE {
                    pre.push(transition(texture, state, D3D12_RESOURCE_STATE_COPY_SOURCE));
                }
                pre.push(transition(
                    &back,
                    D3D12_RESOURCE_STATE_PRESENT,
                    D3D12_RESOURCE_STATE_COPY_DEST,
                ));
                list.ResourceBarrier(&pre);
                list.CopyResource(&back, texture);
            }
            #[cfg(feature = "diagnostics")]
            let capture = crate::capture::wanted(frame)
                .then(|| {
                    if composed {
                        list.ResourceBarrier(&[transition(
                            &back,
                            D3D12_RESOURCE_STATE_COPY_DEST,
                            D3D12_RESOURCE_STATE_COPY_SOURCE,
                        )]);
                        let res = crate::capture::read_back(&self.device, list, &back);
                        list.ResourceBarrier(&[transition(
                            &back,
                            D3D12_RESOURCE_STATE_COPY_SOURCE,
                            D3D12_RESOURCE_STATE_COPY_DEST,
                        )]);
                        res
                    } else {
                        crate::capture::read_back(&self.device, list, texture)
                    }
                })
                .flatten();
            #[cfg(feature = "diagnostics")]
            let probe = if slot.is_some() || composed {
                None
            } else {
                crate::capture::probe(&self.device, list, texture)
            };
            // F8: a mark, the picture of what is shown and a line in the log (`mark`).
            let marked = if mark::pressed() {
                if composed {
                    list.ResourceBarrier(&[transition(&back, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_COPY_SOURCE)]);
                    let taken = mark::take(&self.device, list, &back, frame);
                    list.ResourceBarrier(&[transition(&back, D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_STATE_COPY_DEST)]);
                    taken
                } else {
                    mark::take(&self.device, list, texture, frame)
                }
            } else {
                None
            };
            #[cfg(feature = "diagnostics")]
            let watched = if composed {
                None
            } else {
                crate::popwatch::take(&self.device, list, texture)
            };
            p.fps.frame(crate::streamline::generated_frames());
            // The existing UI overlay shaders output SDR; do not blend those
            // values directly into the PQ output.
            if !crate::hdr::hdr_active() {
                p.panel.draw(self, copy, &back, (width, height), format);
                p.fps.draw(self, copy, &back, (width, height), format);
            }
            #[cfg(not(feature = "diagnostics"))]
            let _ = frame;
            if composed {
                list.ResourceBarrier(&[transition(
                    &back,
                    D3D12_RESOURCE_STATE_COPY_DEST,
                    D3D12_RESOURCE_STATE_PRESENT,
                )]);
            } else {
                let mut post = Vec::with_capacity(2);
                if state != D3D12_RESOURCE_STATE_COPY_SOURCE {
                    post.push(transition(texture, D3D12_RESOURCE_STATE_COPY_SOURCE, state));
                }
                post.push(transition(
                    &back,
                    D3D12_RESOURCE_STATE_COPY_DEST,
                    D3D12_RESOURCE_STATE_PRESENT,
                ));
                list.ResourceBarrier(&post);
            }
            // FSR 3 frame generation: this frame's prepare dispatch, last in
            // the list before the Present (its own descriptor heaps).
            crate::streamline::fsr::before_present(
                &self.device,
                &p.swap_chain,
                list,
                [width, height],
                format,
                (texture, state_u32),
                composed && overlay.is_some(),
            );
            copy.close();
            let flown = match slot {
                Some(i) => {
                    let flown = self.execute_own(copy);
                    p.ahead[i].1 = flown;
                    flown
                }
                None => {
                    self.execute(&[copy]);
                    0
                }
            };
            if let Some(taken) = marked {
                mark::sent(taken, flown, frame);
            }
            #[cfg(feature = "diagnostics")]
            if let Some(taken) = watched {
                crate::popwatch::sent(taken, flown, frame);
            }
            #[cfg(not(feature = "diagnostics"))]
            let _ = flown;
            #[cfg(feature = "diagnostics")]
            if let Some((buffer, footprint)) = capture {
                crate::capture::save_read_back(frame, &buffer, &footprint);
            }
            #[cfg(feature = "diagnostics")]
            crate::replay::record::present(texture, state);
            let mut showing = crate::timeline::span("the host's Present");
            // A first start's frames that lack the pipelines being made: the
            // last whole picture stays (`crate::pipeline::hold_present`).
            if !crate::pipeline::hold_present() {
                // Frame generation: the frame's markers, constants and tags.
                let presenting = crate::streamline::present_begins(
                    frame,
                    crate::streamline::Planes {
                        base: (texture, state_u32),
                        overlay: overlay.filter(|_| composed),
                        size: [width, height],
                        source_size: [source_size.0, source_size.1],
                        picture: letterbox.then(|| crate::compose::fit_rect(fit, (width, height))),
                    },
                );
                if present_aside::on() {
                    // The copy is on the queue; the call that waits (frame
                    // generation's pacing) goes to a thread of its own.
                    present_aside::hand(present_aside::Job {
                        swap_chain: p.swap_chain.clone(),
                        tearing: p.presents_tearing,
                        presenting,
                        keep: (texture.clone(), overlay.map(|(o, _)| o.clone())),
                    });
                } else {
                    present_aside::present(&p.swap_chain, &mut p.presents_tearing, presenting);
                }
            }
            showing.next("the frame meter");
            {
                let _phase = crate::timeline::span("meter: panel counters");
                p.panel.frame(p.meter.line_due());
            }
            {
                let _phase = crate::timeline::span("meter: statistics and reports");
                p.meter.frame(p.hwnd);
            }
            showing.end();
            #[cfg(feature = "diagnostics")]
            return Some(probe.is_some_and(|b| crate::capture::black(&b)));
            #[cfg(not(feature = "diagnostics"))]
            Some(false)
        }
    }

    /// Wait for the final asynchronous present and its submissions in the check.
    pub(crate) fn wait_present_calls(&self) {
        present_aside::wait();
        settle_now(WHY_SYNC);
    }

    /// Lets the swap chain go after pending presentation/submission work.
    pub(crate) fn drop_presenter(&self) {
        self.wait_present_calls();
        *self.presenter.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }

    fn presenter(
        &self,
        width: u32,
        height: u32,
        format: DXGI_FORMAT,
    ) -> windows::core::Result<Presenter> {
        let hwnd = match title_window() {
            Some(hwnd) => hwnd,
            None => window(width, height)?,
        };
        self.log_video_memory("right before the swap chain is made");
        tracing::info!(
            allocator = crate::heap::name(),
            "the allocator of our own code (VICTORY_ALLOCATOR=system: the system's heap)"
        );
        // SAFETY: plain object creation for our window.
        unsafe {
            let factory: IDXGIFactory2 = CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0))?;
            // (Not with FSR 3 frame generation: its frame interpolation swap chain paces the presents.)
            let tearing = tearing(&factory) && !crate::streamline::fsr::asked_from_env();
            tracing::info!(
                tearing,
                "swap chain: frames shown as soon as presented (VICTORY_TEARING=0: at the next refresh)"
            );
            let desc = DXGI_SWAP_CHAIN_DESC1 {
                Width: width,
                Height: height,
                Format: format,
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
                BufferCount: BUFFERS,
                SwapEffect: DXGI_SWAP_EFFECT_FLIP_DISCARD,
                Flags: chain_flags(tearing).0 as u32,
                ..Default::default()
            };
            // FSR 3 frame generation (where DLSS Frame Generation does not
            // run, or in its place): FidelityFX's frame interpolation swap chain.
            let fsr = crate::streamline::fsr::swap_chain(&factory, &self.queue, hwnd, &desc);
            if fsr.is_some() {
                // Alt+Enter would take FidelityFX's swap chain to exclusive full screen (VIctory-NVIDIA a30a8eca).
                let _ = factory.MakeWindowAssociation(hwnd, DXGI_MWA_NO_ALT_ENTER);
            }
            // With frame generation, through Streamline's factory proxy and
            // on its queue proxy: the swap chain is its proxy.
            crate::streamline::new_present_chain(fsr.is_some());
            let proxied = if fsr.is_some() {
                None
            } else {
                crate::streamline::swap_chain_factory(&factory)
            }
            .map(|(proxy, queue)| {
                proxy
                    .CreateSwapChainForHwnd(&queue, hwnd, &desc, None, None)
                    .and_then(|s| s.cast::<IDXGISwapChain3>())
            });
            let mut path = match (&fsr, &proxied) {
                (Some(_), _) => "FidelityFX's frame interpolation swap chain",
                (None, Some(Ok(_))) => "Streamline's proxy",
                (None, Some(Err(_))) => "plain (Streamline's proxy refused)",
                (None, None) => "plain",
            };
            let swap_chain = if let Some(swap_chain) = fsr { swap_chain } else { match proxied {
                Some(Ok(swap_chain)) => {
                    crate::streamline::swap_chain_made(true, None);
                    // Frame generation must be off across a change between
                    // windowed and full screen (Streamline's guide, 12.0):
                    // the system's own Alt+Enter is not taken for this window.
                    if let Ok(parent) = swap_chain.GetParent::<IDXGIFactory1>() {
                        let _ = parent.MakeWindowAssociation(hwnd, DXGI_MWA_NO_ALT_ENTER);
                    }
                    swap_chain
                }
                Some(Err(e)) => {
                    crate::streamline::swap_chain_made(false, Some(&e));
                    crate::streamline::present_hooked(factory.CreateSwapChainForHwnd(&self.queue, hwnd, &desc, None, None)?.cast::<IDXGISwapChain3>()?)
                }
                // (DLSS without frame
                // generation: Streamline's proxy of it, for its present hook.)
                None => crate::streamline::present_hooked(
                    factory.CreateSwapChainForHwnd(&self.queue, hwnd, &desc, None, None)?.cast::<IDXGISwapChain3>()?,
                ),
            } };
            if crate::hdr::hdr_enabled() { crate::hdr::apply_swap_chain(&swap_chain, format); }
            if crate::streamline::present_proxy_active() { path = "Streamline's proxy"; }
            // Every chain, the plain one too: the system's Alt+Enter would take it to exclusive
            // full screen, which this presenter does not follow (its buffers are the picture's
            // size, the window is styled by `VICTORY_DISPLAY`). Asked of the factory that made it.
            match swap_chain.GetParent::<IDXGIFactory1>() {
                Ok(parent) => {
                    let _ = parent.MakeWindowAssociation(hwnd, DXGI_MWA_NO_ALT_ENTER);
                }
                Err(_) => {
                    let _ = factory.MakeWindowAssociation(hwnd, DXGI_MWA_NO_ALT_ENTER);
                }
            }
            let copy = self.new_list()?;
            copy.close();
            let mut client = windows::Win32::Foundation::RECT::default();
            let _ = GetClientRect(hwnd, &mut client);
            tracing::info!(
                width,
                height,
                format = format.0,
                path,
                window = ?(client.right - client.left, client.bottom - client.top),
                "presenting to a window (the window's size now; the display choice may restyle it in its first seconds, said by its own line)"
            );
            self.log_video_memory("right after the swap chain is made");
            Ok(Presenter {
                swap_chain,
                width,
                height,
                format,
                copy,
                ahead: Vec::new(),
                hwnd,
                meter: Meter::new(),
                fps: fps::Overlay::new(),
                composer: None,
                tearing,
                presents_tearing: tearing,
                panel: panel::Panel::new(),
            })
        }
    }
}

/// A visible top-level window of this process: the one the title made, if
/// it made one.
pub(crate) fn title_window() -> Option<HWND> {
    extern "system" fn visit(hwnd: HWND, found: LPARAM) -> windows::core::BOOL {
        let mut process = 0;
        // SAFETY: a window handle from the enumeration; `found` is ours.
        unsafe {
            GetWindowThreadProcessId(hwnd, Some(&mut process));
            if process == windows::Win32::System::Threading::GetCurrentProcessId()
                && IsWindowVisible(hwnd).as_bool()
            {
                *(found.0 as *mut Option<HWND>) = Some(hwnd);
                return false.into();
            }
        }
        true.into()
    }
    let mut found: Option<HWND> = None;
    // SAFETY: the callback only writes `found`, which outlives the call.
    let _ = unsafe { EnumWindows(Some(visit), LPARAM(&raw mut found as isize)) };
    found
}

/// Drawing the bars failed: none from now on (the next present goes out
/// without them, its back buffer made again at the picture's size), and
/// this present is skipped. Without this a failure showed nothing at all,
/// every frame.
static BARS_FAILED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

fn bars_failed<T>() -> Option<T> {
    if !BARS_FAILED.swap(true, Ordering::Relaxed) {
        tracing::warn!("black bars could not be drawn: the picture is shown without them from now on");
    }
    None
}

/// A monitor-sized target, and the shape the picture is fitted to, when the
/// fullscreen picture needs bars, or when it is larger than the monitor's mode
/// in pixels (the program's own 3840x2160 output on a smaller monitor: left to
/// the swap chain's scaling, a player's picture was white; the composer now
/// scales it into a monitor-sized buffer). The explicitly selected ultrawide
/// profile keeps its existing fill behavior. The fit is worked out from the
/// mode in pixels, not from the size this process sees, which Windows' display
/// scale rounds.
///
/// `VICTORY_FIT_BARS=0`: no bars (stretched, as before). `VICTORY_FIT_AS=<W>x<H>`
/// (a test): the monitor is taken to be that size, so the bars and frame
/// generation with them can be seen on a 16:9 monitor (Windows then squeezes
/// the result into the window). After a failure to draw the bars
/// ([`bars_failed`]), none for the rest of the session.
fn fullscreen_output_size(source: (u32, u32)) -> Option<((u32, u32), (u32, u32))> {
    static MONITOR: OnceLock<((u32, u32), (u32, u32))> = OnceLock::new();
    static ENABLED: OnceLock<bool> = OnceLock::new();
    static AS: OnceLock<Option<(u32, u32)>> = OnceLock::new();
    if !*ENABLED.get_or_init(|| {
        std::env::var("VICTORY_DISPLAY").as_deref() == Ok("fullscreen")
            && std::env::var("VICTORY_NATIVE_ULTRAWIDE").as_deref() != Ok("1")
            && std::env::var_os("VICTORY_FIT_BARS").is_none_or(|v| v != "0")
            && {
                // FSR 3 frame generation works on the whole back buffer
                // (`fsr::before_present`: its generation rectangle is full
                // width, and the colour without the interface must be the
                // back buffer's size), so with bars it would move the picture
                // by motion vectors of a different rectangle. No bars while
                // it is asked for; its generation rectangle set to the
                // picture's part is to come.
                let fsr = crate::streamline::fsr::asked_from_env();
                if fsr {
                    tracing::info!("no black bars: FSR 3 frame generation is on (VICTORY_FSR_FRAMEGEN=1); the picture is stretched to the monitor as before");
                }
                !fsr
            }
    }) || BARS_FAILED.load(Ordering::Relaxed)
    {
        return None;
    }
    let pretend = *AS.get_or_init(|| {
        let text = std::env::var("VICTORY_FIT_AS").ok()?;
        let (w, h) = text.trim().split_once(['x', 'X'])?;
        let size = (w.trim().parse::<u32>().ok()?, h.trim().parse::<u32>().ok()?);
        (size.0 > 0 && size.1 > 0).then_some(size)
    });
    // (The monitor as this process sees it, the size of the fullscreen window
    // the swap chain fills; and its mode in pixels, whose shape is the
    // monitor's own.)
    let (monitor, mode) = if let Some(size) = pretend {
        (size, size)
    } else if let Some(&sizes) = MONITOR.get() {
        sizes
    } else {
        let hwnd = title_window()?;
        let sizes = monitor_sizes(hwnd)?;
        if sizes.0 != sizes.1 {
            tracing::info!(
                seen = ?sizes.0,
                mode = ?sizes.1,
                "the monitor: this process sees it scaled (not DPI aware); its shape is taken from its mode"
            );
        }
        let _ = MONITOR.set(sizes);
        sizes
    };
    let fitted = fit_decision(source, monitor, mode)?;
    static SAID: std::sync::Once = std::sync::Once::new();
    SAID.call_once(|| {
        tracing::info!(
            ?source,
            buffer = ?monitor,
            ?mode,
            bars = !same_shape(source, mode),
            larger = source.0 > mode.0 || source.1 > mode.1,
            "fullscreen: the picture is composed into a monitor-sized buffer"
        );
    });
    Some(fitted)
}

/// [`fullscreen_output_size`]'s choice for a picture of `source` on a monitor
/// this process sees as `monitor` whose mode in pixels is `mode`: the buffer
/// (`monitor`) and the shape the picture is fitted to (`mode`), or `None`
/// where the swap chain shows the picture as it is (its shape, and no larger).
fn fit_decision(source: (u32, u32), monitor: (u32, u32), mode: (u32, u32)) -> Option<((u32, u32), (u32, u32))> {
    let larger = source.0 > mode.0 || source.1 > mode.1;
    (!same_shape(source, mode) || larger).then_some((monitor, mode))
}

/// The monitor of `hwnd`: its size as this process sees it (scaled by
/// Windows' display scale, the process not being DPI aware), and its mode in
/// pixels (`EnumDisplaySettingsW`; the first where there is none).
fn monitor_sizes(hwnd: HWND) -> Option<((u32, u32), (u32, u32))> {
    use windows::Win32::Graphics::Gdi::{
        DEVMODEW, ENUM_CURRENT_SETTINGS, EnumDisplaySettingsW, GetMonitorInfoW, MONITOR_DEFAULTTONEAREST,
        MONITORINFO, MONITORINFOEXW, MonitorFromWindow,
    };
    // SAFETY: the queries fill correctly sized structures of ours, for a live
    // window handle's monitor; the device name is the one they gave.
    unsafe {
        let monitor = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
        let mut info = MONITORINFOEXW::default();
        info.monitorInfo.cbSize = std::mem::size_of::<MONITORINFOEXW>() as u32;
        if !GetMonitorInfoW(monitor, (&raw mut info).cast::<MONITORINFO>()).as_bool() {
            return None;
        }
        let r = info.monitorInfo.rcMonitor;
        let (width, height) = (r.right - r.left, r.bottom - r.top);
        let seen = (width > 0 && height > 0).then_some((width as u32, height as u32))?;
        let mut mode = DEVMODEW { dmSize: std::mem::size_of::<DEVMODEW>() as u16, ..Default::default() };
        let named = windows::core::PCWSTR(info.szDevice.as_ptr());
        let pixels = (EnumDisplaySettingsW(named, ENUM_CURRENT_SETTINGS, &mut mode).as_bool()
            && mode.dmPelsWidth > 0
            && mode.dmPelsHeight > 0)
            .then_some((mode.dmPelsWidth, mode.dmPelsHeight));
        Some((seen, pixels.unwrap_or(seen)))
    }
}

/// Whether a picture of `source` fills `output` without bars: their shapes
/// within 0.5 % (a desktop scaled by 175 % is 2194x1234 to this process, and
/// 1366x768 is sold as 16:9).
fn same_shape(source: (u32, u32), output: (u32, u32)) -> bool {
    if source.1 == 0 || output.1 == 0 {
        return true;
    }
    let ratio = (f64::from(source.0) / f64::from(source.1)) / (f64::from(output.0) / f64::from(output.1));
    (ratio - 1.0).abs() <= 0.005
}

#[cfg(test)]
mod shape_tests {
    use super::{fit_decision, same_shape};

    /// A picture larger than the monitor's mode is composed into a
    /// monitor-sized buffer even with the monitor's shape (the program's own
    /// 3840x2160 on a 2560x1440 monitor); one of its shape and no larger is
    /// left to the swap chain; the fit follows the mode in pixels where the
    /// process sees the monitor scaled.
    #[test]
    fn larger_pictures_are_scaled_down_by_the_composer() {
        let qhd = (2560, 1440);
        assert_eq!(fit_decision((3840, 2160), qhd, qhd), Some((qhd, qhd)));
        assert_eq!(fit_decision((2560, 1440), qhd, qhd), None);
        assert_eq!(fit_decision((1920, 1080), qhd, qhd), None);
        // 16:10 at 150 %: the buffer the size seen, the fit the mode's shape.
        assert_eq!(fit_decision((2560, 1440), (1707, 1067), (2560, 1600)), Some(((1707, 1067), (2560, 1600))));
        // A 4K monitor at 175 %, seen as 2194x1234: 2560x1440 is not larger than its mode.
        assert_eq!(fit_decision((2560, 1440), (2194, 1234), (3840, 2160)), None);
    }

    /// 16:9 on 16:9 screens, scaled or sold as such, takes no bars; 21:9 and
    /// 16:10 do.
    #[test]
    fn near_shapes_take_no_bars() {
        assert!(same_shape((2560, 1440), (3840, 2160)));
        assert!(same_shape((2560, 1440), (2194, 1234)));
        assert!(same_shape((2560, 1440), (1366, 768)));
        assert!(!same_shape((2560, 1440), (3440, 1440)));
        assert!(!same_shape((2560, 1440), (2560, 1600)));
        assert!(!same_shape((2560, 1440), (5120, 1440)));
    }
}

/// `state` without the bits the host texture's flags forbid: the console
/// lets the title name states its own resources allow (unordered access on
/// a depth target, whose host copy cannot have both).
pub(crate) fn legal_state(texture: &ID3D12Resource, state: u32) -> u32 {
    // SAFETY: a plain query.
    legal_for(unsafe { texture.GetDesc() }.Flags.0 as u32, state)
}

/// [`legal_state`] for a texture with resource flags `flags`.
pub(crate) fn legal_for(flags: u32, state: u32) -> u32 {
    // (flag, set or clear forbids, state bits): render target, unordered
    // access, depth, denied shader resource.
    const FORBIDDEN: [(u32, bool, u32); 4] = [
        (0x1, false, 0x4),
        (0x4, false, 0x8),
        (0x2, false, 0x10 | 0x20),
        (0x8, true, 0x40 | 0x80),
    ];
    FORBIDDEN
        .iter()
        .filter(|&&(flag, deny, _)| (flags & flag != 0) == deny)
        .fold(state, |s, &(_, _, bits)| s & !bits)
}

impl Host {
    /// The card's memory as the system accounts it to this process, in
    /// bytes: the budget and the use of the card's own memory, then of the
    /// PC's memory shared with the card (where the system moves what does
    /// not fit on the card).
    pub(crate) fn video_memory(&self) -> Option<[u64; 4]> {
        self.sample_video_memory(None)
    }

    /// Optionally logs the full DXGI sample alongside its budget and usage.
    pub(crate) fn sample_video_memory(&self, log_when: Option<&str>) -> Option<[u64; 4]> {
        let [own, shared] = self.video_memory_info()?;
        // The card's budget moved by 256 MB or more since the last look:
        // said at once, with what was in use at the last look, so the log
        // has the moment. (It fell from 11,242 MB to some 10,300 MB with
        // the first world frame in runs 179 to 185, and the memory line,
        // seconds later, was the first to show it. We reserve nothing
        // and make the swap chain once, at the start.)
        static LAST: [std::sync::atomic::AtomicU64; 3] =
            [const { std::sync::atomic::AtomicU64::new(0) }; 3];
        let now = [own.Budget, own.CurrentUsage, shared.CurrentUsage];
        let last = [0, 1, 2].map(|i| LAST[i].swap(now[i], Ordering::Relaxed));
        if last[0] != 0 && last[0].abs_diff(own.Budget) >= (256u64 << 20) {
            tracing::info!(
                "the system changed the budget of the card's memory from {} MB to {} MB (frame {}); at the last look {} MB of the card's and {} MB of the PC's shared memory were in use",
                last[0] >> 20,
                own.Budget >> 20,
                crate::frame::current(),
                last[1] >> 20,
                last[2] >> 20
            );
            Self::log_video_memory_groups("right after that change", &own, &shared);
        }
        if let Some(when) = log_when {
            Self::log_video_memory_groups(when, &own, &shared);
        }
        // (`VICTORY_VRAM_BUDGET_MB`: no more than that is taken as the budget; without it,
        // frame generation's share is left free)
        let (base, reserve) = match vram_budget_cap() {
            Some(cap) => (own.Budget.min(cap), 0),
            None => (own.Budget, framegen_reserve(own.Budget)),
        };
        // (Lower by what DLSS's failures took off it: with frame generation's share, a
        // quarter of the budget at most.)
        let shed = DLSS_SHED.load(Ordering::Relaxed);
        static UPSCALE_MB: OnceLock<u64> = OnceLock::new();
        let upscale = stage48_upscale_reserve(base, crate::streamline::upscaling(),
            *UPSCALE_MB.get_or_init(|| std::env::var("VICTORY_STAGE48_UPSCALE_RESERVE_MB").ok()
                .and_then(|v| v.trim().parse().ok()).unwrap_or(0)));
        let reserve = reserve.saturating_add(upscale);
        let (budget, held) = budget_after(base, reserve, shed);
        if upscale != 0 {
            static LAST_RESERVE: AtomicU64 = AtomicU64::new(u64::MAX);
            let bucket = (budget >> 28) | ((upscale >> 26) << 32);
            if LAST_RESERVE.swap(bucket, Ordering::Relaxed) != bucket {
                tracing::info!(raw_budget_mib=own.Budget>>20,planned_budget_mib=budget>>20,
                    usage_mib=own.CurrentUsage>>20,upscale_reserve_mib=upscale>>20,
                    shed_mib=shed>>20,"stage48 proactive upscaler headroom (planning, not physical reservation)");
            }
        }
        if held {
            static SAID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(u64::MAX);
            if SAID.swap(shed, Ordering::Relaxed) != shed {
                tracing::info!(
                    "the card's budget is taken {} MB lower, a quarter of its {} MB, not the {} MB of presentation reserves and DLSS's failures together",
                    (base - budget) >> 20,
                    base >> 20,
                    (reserve + shed) >> 20
                );
            }
        }
        // For the rows kept for a removal ([`video_memory_row`]).
        VIDEO_PEAK[0].fetch_max(own.CurrentUsage, Ordering::Relaxed);
        VIDEO_PEAK[1].fetch_min(own.Budget, Ordering::Relaxed);
        VIDEO_PEAK[2].fetch_max(shared.CurrentUsage, Ordering::Relaxed);
        VIDEO_PEAK[3].fetch_add(1, Ordering::Relaxed);
        let memory = [budget, own.CurrentUsage, shared.Budget, shared.CurrentUsage];
        // (For what is made without asking for room: `resource::over_budget`.)
        crate::resource::note_video_memory(memory);
        Some(memory)
    }

    /// One look at the card's memory of our own, at most every tenth of a
    /// second, before a submission is prepared: for [`VIDEO_PEAK`], and so
    /// that a change of the budget is said within a tenth of a second
    /// ([`Self::video_memory`]). Two plain questions to the system.
    fn video_memory_look(&self) {
        if video_look() == 0 {
            return;
        }
        static LAST: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let now = now_ms();
        let last = LAST.load(Ordering::Relaxed);
        if now < last + 100 || LAST.compare_exchange(last, now, Ordering::Relaxed, Ordering::Relaxed).is_err() {
            return;
        }
        let _ = self.video_memory();
    }

    /// Both of the system's memory groups for this process, in bytes: for
    /// the card's own memory and then for the PC's memory shared with the
    /// card, the budget, the use, what could still be reserved and what
    /// is reserved (the layer reserves none).
    /// The card's own memory and the shared, as budget, usage, available for reservation and
    /// reserved, in bytes (the profile's line reads them in this shape).
    pub(crate) fn video_memory_groups(&self) -> Option<[[u64; 4]; 2]> {
        let all = |m: &DXGI_QUERY_VIDEO_MEMORY_INFO| [m.Budget, m.CurrentUsage, m.AvailableForReservation, m.CurrentReservation];
        self.video_memory_info().map(|[own, shared]| [all(&own), all(&shared)])
    }

    fn video_memory_info(&self) -> Option<[DXGI_QUERY_VIDEO_MEMORY_INFO; 2]> {
        let adapter = self.adapter.as_ref()?;
        let mut own = DXGI_QUERY_VIDEO_MEMORY_INFO::default();
        let mut shared = DXGI_QUERY_VIDEO_MEMORY_INFO::default();
        // SAFETY: plain queries that fill our structures.
        unsafe {
            adapter
                .QueryVideoMemoryInfo(0, DXGI_MEMORY_SEGMENT_GROUP_LOCAL, &mut own)
                .ok()?;
            adapter
                .QueryVideoMemoryInfo(0, DXGI_MEMORY_SEGMENT_GROUP_NON_LOCAL, &mut shared)
                .ok()?;
        }
        Some([own, shared])
    }

    /// Logs [`Self::video_memory_info`], with `when` it is said.
    pub(crate) fn log_video_memory(&self, when: &str) {
        if let Some([own, shared]) = self.video_memory_info() {
            Self::log_video_memory_groups(when, &own, &shared);
        }
    }

    fn log_video_memory_groups(when: &str, own: &DXGI_QUERY_VIDEO_MEMORY_INFO, shared: &DXGI_QUERY_VIDEO_MEMORY_INFO) {
        tracing::info!(
            "video memory as the system counts it, {}: the card's own: budget {} MB, in use {} MB, {} MB could still be reserved, {} MB reserved; the PC's shared with the card: budget {} MB, in use {} MB, {} MB could still be reserved, {} MB reserved (the layer reserves none)",
            when,
            own.Budget >> 20,
            own.CurrentUsage >> 20,
            own.AvailableForReservation >> 20,
            own.CurrentReservation >> 20,
            shared.Budget >> 20,
            shared.CurrentUsage >> 20,
            shared.AvailableForReservation >> 20,
            shared.CurrentReservation >> 20
        );
    }

    /// A buffer to fetch `total` bytes into ([`crate::fetchmem`]): the usual
    /// size (16 MiB steps) while the PC has room, smaller ones under host
    /// memory pressure or when the system turns it down, and the least once
    /// more after a moment (the card retires what it holds meanwhile). `None`
    /// only when not even the least fits: the caller skips the fetch. The
    /// buffer, its mapping and its size. After MiniVI 2c6762628 (Androtim).
    fn fetch_buffer(&self, total: u64) -> Option<(ID3D12Resource, usize, u64)> {
        crate::fetchmem::buffer(
            total,
            crate::residency::pressured(),
            |size| self.shared_buffer(size),
            || std::thread::sleep(std::time::Duration::from_millis(5)),
        )
        .map(|((buffer, data), size)| (buffer, data as usize, size))
    }

    /// A buffer in system memory that the CPU maps (write-back, so reading
    /// it is fast too) and shaders read and write: for host copies of title
    /// memory that shaders write, which upload memory cannot be. Starts in
    /// the common state (buffers move out of it implicitly).
    pub(crate) fn shared_buffer(&self, size: u64) -> Option<(ID3D12Resource, *mut u8)> {
        // (one made ahead, if it is of that size and one is in store: `crate::ahead`)
        if size == crate::ahead::SIZE
            && let Some(made) = crate::ahead::shared()
        {
            return Some(made);
        }
        self.shared_buffer_now(size)
    }

    /// [`Host::shared_buffer`], made now.
    pub(crate) fn shared_buffer_now(&self, size: u64) -> Option<(ID3D12Resource, *mut u8)> {
        MADE[2].fetch_add(1, Ordering::Relaxed);
        MADE[3].fetch_add(size, Ordering::Relaxed);
        // Placed in a pooled heap (`VICTORY_BUFFER_POOL=1`).
        if let Some(made) = crate::pooled::alloc_pooled_shared(self, size) {
            return Some(made);
        }
        let heap = D3D12_HEAP_PROPERTIES {
            Type: D3D12_HEAP_TYPE_CUSTOM,
            CPUPageProperty: D3D12_CPU_PAGE_PROPERTY_WRITE_BACK,
            MemoryPoolPreference: D3D12_MEMORY_POOL_L0,
            ..Default::default()
        };
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Width: size.max(1),
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
            ..Default::default()
        };
        let mut buffer: Option<ID3D12Resource> = None;
        let mut data = std::ptr::null_mut();
        // SAFETY: plain creation and mapping of a CPU-visible buffer.
        let made = unsafe {
            self.device
                .CreateCommittedResource(
                    &heap,
                    not_resident(),
                    &desc,
                    D3D12_RESOURCE_STATE_COMMON,
                    None,
                    &mut buffer,
                )
                .and_then(|()| {
                    let b = buffer.as_ref().ok_or_else(windows::core::Error::empty)?;
                    resident(&self.device, b)?;
                    mapped(&self.device)?;
                    b.Map(0, None, Some(&mut data))
                })
        };
        #[cfg(feature = "diagnostics")]
        if made.is_ok()
            && let Some(b) = &buffer
        {
            crate::book::made(b, || "a shared buffer".into());
        }
        match made {
            Ok(()) => Some((buffer?, data.cast())),
            Err(e) => {
                tracing::warn!(error = %e, size, "no shared buffer");
                None
            }
        }
    }

    /// Whether buffers can lie in the card's memory and be mapped by the CPU
    /// (`D3D12_HEAP_TYPE_GPU_UPLOAD`: a resizable BAR, and a system and driver
    /// that offer it); logged once.
    pub(crate) fn mapped_card_memory(&self) -> bool {
        static THERE: OnceLock<bool> = OnceLock::new();
        *THERE.get_or_init(|| {
            let mut options = D3D12_FEATURE_DATA_D3D12_OPTIONS16::default();
            // SAFETY: writes `options` of the given size.
            let ok = unsafe {
                self.device
                    .CheckFeatureSupport(
                        D3D12_FEATURE_D3D12_OPTIONS16,
                        (&raw mut options).cast(),
                        size_of_val(&options) as u32,
                    )
                    .is_ok()
            };
            let supported = ok && options.GPUUploadHeapSupported.as_bool();
            tracing::info!(supported, "card memory the CPU maps");
            supported
        })
    }

    /// A buffer in the card's own memory that the CPU maps, shaders read and
    /// (with `written`) may write. The CPU should only write it: a read of the
    /// mapping crosses the bus a few bytes at a time.
    pub(crate) fn mapped_card_buffer(
        &self,
        size: u64,
        written: bool,
    ) -> Option<(ID3D12Resource, *mut u8)> {
        if !self.mapped_card_memory() {
            return None;
        }
        MADE[4].fetch_add(1, Ordering::Relaxed);
        MADE[5].fetch_add(size, Ordering::Relaxed);
        let heap = D3D12_HEAP_PROPERTIES {
            Type: D3D12_HEAP_TYPE_GPU_UPLOAD,
            ..Default::default()
        };
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Width: size.max(1),
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            Flags: if written {
                D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS
            } else {
                D3D12_RESOURCE_FLAG_NONE
            },
            ..Default::default()
        };
        let mut buffer: Option<ID3D12Resource> = None;
        let mut data = std::ptr::null_mut();
        // SAFETY: plain creation and mapping of a CPU-visible buffer.
        let made = unsafe {
            self.device
                .CreateCommittedResource(
                    &heap,
                    not_resident(),
                    &desc,
                    D3D12_RESOURCE_STATE_COMMON,
                    None,
                    &mut buffer,
                )
                .and_then(|()| {
                    let b = buffer.as_ref().ok_or_else(windows::core::Error::empty)?;
                    resident(&self.device, b)?;
                    mapped(&self.device)?;
                    b.Map(0, None, Some(&mut data))
                })
        };
        match made {
            Ok(()) => Some((buffer?, data.cast())),
            Err(e) => {
                tracing::warn!(error = %e, size, "no buffer in card memory the CPU maps");
                None
            }
        }
    }

    /// A device-local buffer shaders may write (unordered access) and indirect
    /// execution may read, starting in the common state.
    pub(crate) fn uav_buffer(&self, size: u64) -> Option<ID3D12Resource> {
        MADE[4].fetch_add(1, Ordering::Relaxed);
        MADE[5].fetch_add(size, Ordering::Relaxed);
        // Placed in a pooled heap (`VICTORY_BUFFER_POOL=1`).
        if let Some(made) = crate::pooled::alloc_pooled_card(self, size) {
            return Some(made);
        }
        let heap = D3D12_HEAP_PROPERTIES {
            Type: D3D12_HEAP_TYPE_DEFAULT,
            ..Default::default()
        };
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Width: size.max(1),
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
            ..Default::default()
        };
        let mut buffer: Option<ID3D12Resource> = None;
        // SAFETY: plain creation of a device-local buffer.
        let made = unsafe {
            self.device.CreateCommittedResource(
                &heap,
                not_resident(),
                &desc,
                D3D12_RESOURCE_STATE_COMMON,
                None,
                &mut buffer,
            )
        };
        #[cfg(feature = "diagnostics")]
        if let Some(b) = &buffer {
            crate::book::made(b, || "an unordered access buffer".into());
        }
        let made = made
            .and_then(|()| {
                buffer
                    .as_ref()
                    .map_or(Ok(()), |b| resident(&self.device, b))
            })
            .and_then(|()| mapped(&self.device));
        match made {
            Ok(()) => buffer,
            Err(e) => {
                tracing::warn!(error = %e, size, "no unordered-access buffer");
                None
            }
        }
    }
}

/// For adapters without device-removed data (the software one): the last
/// commands each list of the failed submission noted (diagnostics, with
/// `VICTORY_D3D12_DRED`).
fn last_notes(runs: &[&HostList]) -> String {
    #[cfg(feature = "diagnostics")]
    {
        let mut text = String::new();
        for (i, r) in runs.iter().enumerate() {
            let notes = r.notes.lock().unwrap_or_else(|e| e.into_inner());
            for (n, _) in notes.iter().rev().take(6).rev() {
                text.push_str(&format!(
                    "; list {i} of {}, of its {}: {n}",
                    runs.len(),
                    notes.len()
                ));
            }
        }
        text
    }
    #[cfg(not(feature = "diagnostics"))]
    {
        let _ = runs;
        String::new()
    }
}

/// Where the faulting address `va` lies against a range `(start, bytes)` a
/// command reads (diagnostics).
#[cfg(feature = "diagnostics")]
fn fault_in(va: u64, (start, bytes): (u64, u64)) -> String {
    let end = start + bytes;
    if va < start {
        format!(" (fault {:#x} below its source)", start - va)
    } else if va < end {
        format!(" (fault at source +{:#x})", va - start)
    } else {
        format!(" (fault {:#x} past its source's end)", va - end)
    }
}

/// The commands that may have been running where a list stopped at
/// command `done`: those between the barriers around it (work between
/// barriers overlaps on the GPU), by kind, and what the markers just
/// before them say (`HostList::note_op`: diagnostics builds with
/// device-removed data on).
/// For a list that stopped at command `done`: what the indirect executions
/// there ran, from the one before it to the next barrier (four at most), and
/// what the heap slots their user data names hold now.
#[cfg(feature = "diagnostics")]
fn indirects_around(
    history: &[D3D12_AUTO_BREADCRUMB_OP],
    done: usize,
    all: &indirects::Shared,
) -> String {
    let indirect = |op: &D3D12_AUTO_BREADCRUMB_OP| *op == D3D12_AUTO_BREADCRUMB_OP_EXECUTEINDIRECT;
    let all = all.lock().unwrap_or_else(|e| e.into_inner());
    let mut text = String::new();
    let mut shown = 0;
    let mesh = |op: &D3D12_AUTO_BREADCRUMB_OP| *op == D3D12_AUTO_BREADCRUMB_OP_DISPATCHMESH;
    for (at, op) in history.iter().enumerate().skip(done.saturating_sub(1)) {
        if shown == 4 || (at > done && *op == D3D12_AUTO_BREADCRUMB_OP_RESOURCEBARRIER) {
            break;
        }
        if !indirect(op) && !mesh(op) {
            continue;
        }
        shown += 1;
        let direct = mesh(op);
        let nth = if direct {
            indirects::before(history, at, mesh)
        } else {
            indirects::before(history, at, indirect)
        };
        let Some((what, words)) = all.nth(nth, direct) else {
            continue;
        };
        text.push_str(&format!("; command {at} ran {what}"));
        for (word, slot, what) in crate::descriptor::host::describe_slots(words) {
            text.push_str(&format!(", word {word} slot {slot}: {what}"));
        }
    }
    text
}

/// Whether `texture` was cut from a block in the card's memory: not in the
/// PC's (`crate::resource::textures_in_pc`), and not an allocation of its own
/// (a texture over half a block, or one the pool turned down). The runtime
/// refuses an aliasing barrier on an allocation of its own, and the whole
/// prelude with it (runs pre5-test6, 2026-11-28, and exp1-vram, 2026-11-29:
/// 16 MB blocks, so every texture over 8 MB was one).
pub(crate) fn in_card_heap(texture: &ID3D12Resource) -> bool {
    let mut props = D3D12_HEAP_PROPERTIES::default();
    // SAFETY: a plain query into a struct of ours.
    unsafe { texture.GetHeapProperties(Some(&raw mut props), None) }
        .is_ok_and(|()| props.Type == D3D12_HEAP_TYPE_DEFAULT)
        && crate::pool::pooled(texture)
}

fn in_flight(
    history: &[D3D12_AUTO_BREADCRUMB_OP],
    markers: &[(u32, String)],
    done: usize,
) -> String {
    let barrier = |op: &D3D12_AUTO_BREADCRUMB_OP| *op == D3D12_AUTO_BREADCRUMB_OP_RESOURCEBARRIER;
    let from = history[..done]
        .iter()
        .rposition(barrier)
        .map_or(0, |b| b + 1);
    let to = history[done..]
        .iter()
        .position(barrier)
        .map_or(history.len(), |b| (done + b).max(done + 1));
    let mut text = format!(", commands {from}..{to} between its barriers:");
    let mut shown = 0;
    // From just before the command the GPU had not finished: the first
    // twelve after the barrier named draws long done when a list of 79
    // mesh draws stopped at its 45th (run 41).
    for i in from.max(done.saturating_sub(4))..to {
        let op = history[i];
        if op == D3D12_AUTO_BREADCRUMB_OP_SETMARKER || shown == 12 {
            continue;
        }
        shown += 1;
        let marker = i
            .checked_sub(1)
            .filter(|&m| history[m] == D3D12_AUTO_BREADCRUMB_OP_SETMARKER)
            .and_then(|m| markers.iter().find(|(at, _)| *at as usize == m))
            .map_or("no marker", |(_, s)| s.as_str());
        text.push_str(&format!("; command {i} (op {}): {marker}", op.0));
    }
    text
}

pub(crate) fn transition(
    resource: &ID3D12Resource,
    before: D3D12_RESOURCE_STATES,
    after: D3D12_RESOURCE_STATES,
) -> D3D12_RESOURCE_BARRIER {
    D3D12_RESOURCE_BARRIER {
        Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
        Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
        Anonymous: D3D12_RESOURCE_BARRIER_0 {
            Transition: std::mem::ManuallyDrop::new(D3D12_RESOURCE_TRANSITION_BARRIER {
                // SAFETY: a borrowed pointer; the barrier never releases it.
                pResource: unsafe { std::mem::transmute_copy(resource) },
                Subresource: D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
                StateBefore: before,
                StateAfter: after,
            }),
        },
    }
}

/// Every translated shader indexes the descriptor heaps directly (Shader
/// Model 6.6). Windows 10's own Direct3D 12 refuses those root signature
/// flags ("Unsupported bit-flag set (root signature flags c00)"): no pipeline
/// could be made, and the title failed a few seconds later with nothing said
/// of why (RTX 2080 Ti and RTX 2070 reports, Windows 10, 2026-11-27). Said
/// plainly here, and the process ends.
fn require_direct_heaps(device: &ID3D12Device) {
    let mut model = D3D12_FEATURE_DATA_SHADER_MODEL {
        HighestShaderModel: D3D_SHADER_MODEL_6_6,
    };
    // SAFETY: the feature query writes the structure of the given size.
    let asked = unsafe {
        device.CheckFeatureSupport(
            D3D12_FEATURE_SHADER_MODEL,
            (&raw mut model).cast(),
            size_of_val(&model) as u32,
        )
    };
    let model_ok = asked.is_ok() && model.HighestShaderModel.0 >= D3D_SHADER_MODEL_6_6.0;
    let root_ok = root_with_direct_heaps(device);
    if model_ok && root_ok {
        return;
    }
    let text = format!(
        "Error: this PC's Direct3D 12 cannot run the translated shaders: they need Shader Model 6.6 with directly indexed descriptor heaps (highest shader model here {:#x}; such a root signature was {}). Windows 10's built-in Direct3D 12 does not have it, Windows 11 does: on Windows 10 put Microsoft's newer runtime (scripts\\get-d3d12.ps1) in a D3D12 folder beside victory.exe. A current graphics driver is needed too.",
        model.HighestShaderModel.0,
        if root_ok { "made" } else { "refused" }
    );
    tracing::error!("{text}");
    println!("{text}");
    std::process::exit(3);
}

fn root_with_direct_heaps(device: &ID3D12Device) -> bool {
    let desc = D3D12_VERSIONED_ROOT_SIGNATURE_DESC {
        Version: D3D_ROOT_SIGNATURE_VERSION_1_1,
        Anonymous: D3D12_VERSIONED_ROOT_SIGNATURE_DESC_0 {
            Desc_1_1: D3D12_ROOT_SIGNATURE_DESC1 {
                Flags: D3D12_ROOT_SIGNATURE_FLAG_CBV_SRV_UAV_HEAP_DIRECTLY_INDEXED
                    | D3D12_ROOT_SIGNATURE_FLAG_SAMPLER_HEAP_DIRECTLY_INDEXED,
                ..Default::default()
            },
        },
    };
    // SAFETY: the description lives through the calls; the blob is read in
    // full before it is released.
    unsafe {
        let mut blob: Option<windows::Win32::Graphics::Direct3D::ID3DBlob> = None;
        if D3D12SerializeVersionedRootSignature(&desc, &mut blob, None).is_err() {
            return false;
        }
        let Some(blob) = blob else { return false };
        let bytes =
            std::slice::from_raw_parts(blob.GetBufferPointer().cast::<u8>(), blob.GetBufferSize());
        device
            .CreateRootSignature::<ID3D12RootSignature>(0, bytes)
            .is_ok()
    }
}

/// A window of the given client size, owned by its own message thread.
fn window(width: u32, height: u32) -> windows::core::Result<HWND> {
    let (sender, receiver) = std::sync::mpsc::channel();
    std::thread::Builder::new()
        .name("victory-window".into())
        .spawn(move || {
            let made = make_window(width, height);
            let ok = made.is_ok();
            let _ = sender.send(made.map(|h| h.0 as usize));
            if ok {
                pump();
            }
        })
        .map_err(|_| windows::core::Error::empty())?;
    let hwnd = receiver
        .recv()
        .map_err(|_| windows::core::Error::empty())??;
    Ok(HWND(hwnd as *mut _))
}

extern "system" fn window_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    // SAFETY: the default handling for our window.
    unsafe { DefWindowProcW(hwnd, message, wparam, lparam) }
}

fn make_window(width: u32, height: u32) -> windows::core::Result<HWND> {
    const CLASS: PCWSTR = w!("VIctory");
    // SAFETY: registers our class once and creates a window of it.
    unsafe {
        let instance = GetModuleHandleW(None)?;
        let class = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(window_proc),
            hInstance: instance.into(),
            lpszClassName: CLASS,
            hCursor: LoadCursorW(None, IDC_ARROW)?,
            ..Default::default()
        };
        RegisterClassExW(&class);
        let mut rect = RECT {
            left: 0,
            top: 0,
            right: width as i32,
            bottom: height as i32,
        };
        AdjustWindowRect(&mut rect, WS_OVERLAPPEDWINDOW, false)?;
        CreateWindowExW(
            WINDOW_EX_STYLE(0),
            CLASS,
            w!("VIctory"),
            WS_OVERLAPPEDWINDOW | WS_VISIBLE,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            rect.right - rect.left,
            rect.bottom - rect.top,
            None,
            None,
            Some(instance.into()),
            None,
        )
    }
}

fn pump() {
    let mut message = MSG::default();
    // SAFETY: the standard message loop of this thread's window.
    unsafe {
        while GetMessageW(&mut message, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&message);
            DispatchMessageW(&message);
        }
    }
}

#[cfg(test)]
mod trail {
    /// The trail keeps the newest things, and the report made when the
    /// host device is removed says them and the pipeline library's state
    /// (no card is asked for any of it).
    #[test]
    fn the_removal_report_says_the_newest_things_done() {
        for n in 0..super::TRAIL_MOST + 5 {
            super::trail(|| format!("thing {n} done"));
        }
        let text = super::removal_context();
        assert!(text.contains("the submitting thread was"));
        assert!(text.contains("pipeline library: no call running"));
        assert!(text.contains(&format!("thing {} done", super::TRAIL_MOST + 4)));
        assert!(
            !text.contains("thing 4 done"),
            "the oldest entries are dropped"
        );
    }
}

#[cfg(test)]
mod spare {
    use super::Spare;

    /// Kept things come back by size, the last given first, and nothing is
    /// kept past the limit.
    #[test]
    fn kept_things_come_back_by_size_within_the_limit() {
        let mut spare: Spare<u32> = Spare::new();
        assert_eq!(spare.take(4), None);
        assert_eq!(spare.give(1, 4, 10), None);
        assert_eq!(spare.give(2, 1, 10), None);
        assert_eq!(spare.give(3, 4, 10), None);
        assert_eq!(spare.bytes, 9);
        // Past the limit: handed back, nothing changes.
        assert_eq!(spare.give(4, 4, 10), Some(4));
        assert_eq!(spare.bytes, 9);
        assert_eq!(spare.take(2), None, "no thing of that size");
        assert_eq!(spare.take(4), Some(3));
        assert_eq!(spare.take(4), Some(1));
        assert_eq!(spare.take(4), None);
        assert_eq!(spare.take(1), Some(2));
        assert_eq!(spare.bytes, 0);
        assert!(spare.kept.is_empty());
    }
}

#[cfg(test)]
mod list_upload_tests {
    use super::{LIST_UPLOAD_POOL, LIST_UPLOAD_POOL_LIMIT, give_list_uploads, take_list_upload};
    use windows::core::Interface;

    #[test]
    fn list_upload_pool_recycles_sole_refs_and_respects_budget() {
        let Some(host) = super::host() else { return };
        // Clear any leftover entries from other tests in this process.
        {
            let mut pool = LIST_UPLOAD_POOL.lock().unwrap_or_else(|e| e.into_inner());
            pool.0.clear();
            pool.1 = 0;
        }
        // Sole reference returns to pool and is recycled for matching size/kind.
        let u = take_list_upload(host, 200 << 10, false).expect("list upload");
        assert_eq!(u.size, 256 << 10);
        let raw = u.buffer.as_raw();
        give_list_uploads(vec![u]);
        let recycled = take_list_upload(host, 200 << 10, false).expect("recycled upload");
        assert_eq!(recycled.buffer.as_raw(), raw);
        drop(recycled);

        // Extra reference prevents recycling so shared mappings cannot be aliased.
        let held = take_list_upload(host, 512 << 10, true).expect("shared list upload");
        let held_raw = held.buffer.as_raw();
        let extra = held.buffer.clone();
        give_list_uploads(vec![held]);
        {
            let pool = LIST_UPLOAD_POOL.lock().unwrap_or_else(|e| e.into_inner());
            assert!(pool.0.iter().all(|x| x.buffer.as_raw() != held_raw));
        }
        drop(extra);

        // Returning buffers beyond LIST_UPLOAD_POOL_LIMIT stays bounded.
        let mut many = Vec::new();
        for _ in 0..5 {
            many.push(take_list_upload(host, LIST_UPLOAD_MAX_TEST, false).expect("16 MiB upload"));
        }
        give_list_uploads(many);
        {
            let mut pool = LIST_UPLOAD_POOL.lock().unwrap_or_else(|e| e.into_inner());
            assert!(pool.1 <= LIST_UPLOAD_POOL_LIMIT);
            pool.0.clear();
            pool.1 = 0;
        }
    }

    const LIST_UPLOAD_MAX_TEST: u64 = 16 << 20;
}

#[cfg(test)]
mod refresh_tests;

#[cfg(test)]
mod batch;

#[cfg(test)]
mod stage7_results_tests {
    use super::card_result_span;
    #[test]
    fn result_slots_keep_offsets_and_bounds() {
        assert_eq!(card_result_span(11, 15, 64), Some((44, 16)));
        assert_eq!(card_result_span(0, 16, 64), Some((0, 64)));
        assert_eq!(card_result_span(16, 16, 64), None);
        assert_eq!(card_result_span(15, 14, 64), None);
        assert_eq!(card_result_span(15, 17, 64), None);
    }
}

#[cfg(test)]
#[test]
fn stage18_descriptor_audit_shader_shape() {
    for lanes in [64, 128, 256] {
        for (batch, raw) in [(false, CARD_COMPARE), (true, CARD_COMPARE_BATCH)] {
            let raw = if lanes == 64 {
                raw.to_string()
            } else {
                card_hash_parallel_source(raw, lanes)
            };
            let s = card_descriptor_dirty_source(&raw, batch);
            assert!(s.contains("UAV(u2)"));
            assert!(s.contains("bool changed = any(h != hashes.Load4(piece * 16u));"));
            assert_eq!(s.matches("hashes.Load4(piece * 16u)").count(), 1);
            assert_eq!(
                s.matches("GroupMemoryBarrierWithGroupSync()").count(),
                raw.matches("GroupMemoryBarrierWithGroupSync()").count()
            );
            assert!(!s.contains("dirty_mode == 2u"));
        }
    }
}
#[cfg(test)]
#[test]
fn stage18_join_in_place() {
    let mut ranges = vec![(0, 10), (20, 30)];
    join_ranges(
        &mut ranges,
        [(10, 20), (9, 11), (100, 110), (40, 41), (41, 50), (5, 5)],
    );
    assert_eq!(ranges, [(0, 30), (40, 50), (100, 110)]);
    join_ranges(&mut ranges, [(28, 102)]);
    assert_eq!(ranges, [(0, 110)]);
}
