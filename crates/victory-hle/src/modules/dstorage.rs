//! The console's DirectStorage (`XCRDAPI.dll`): a factory that opens files
//! and creates request queues and status arrays the title polls. Its
//! interfaces have grown since 2020 (new interface ids, new slots); the
//! slots here are the ones the title calls, read from its call
//! sites. Slots nobody has needed yet log their offset.
//!
//! A request starts once it is submitted, not before: the title maps the
//! pages a batch is read into, and fills in their page lists, in its own
//! submit (`submit`).
//!
//! Submitted requests of every queue run on one pool of workers, as the
//! console's hardware runs them: in parallel, started in queue order,
//! queues served by weighted round robin over their priorities (about 10x
//! per level, counted in bytes), with at most the staging buffer's worth of
//! compressed source in flight. Each request reads its source (a file or
//! memory), inflates zlib data and/or unpacks BCPack data, and writes the
//! destination (an address, or physical pages). Completion is what stays
//! in order: a status entry is written once every request enqueued before
//! it on its queue has finished, with the first failure (in queue order)
//! since the previous status entry, or success.
#![allow(non_snake_case)]
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::ffi::{CStr, c_char, c_void};
use std::os::windows::fs::FileExt;
use std::os::windows::io::FromRawHandle;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock};

use victory_formats::bcpack::{self, Tables};

use super::xasync::{E_INVALIDARG, E_NOTIMPL, E_PENDING};
use super::xgameruntime::{Guid, HRESULT, Methods, Object, S_OK, add_ref, missing, put};
use crate::{HleModule, hle_export};

/// The factory interface the title asks for.
const FACTORY: Guid = Guid::new(
    0x6295_9d11,
    0xd45f,
    0x4884,
    [0xa0, 0xa3, 0xf7, 0x86, 0x2e, 0xa2, 0x43, 0xae],
);
const E_NOINTERFACE: HRESULT = 0x8000_4002_u32 as i32;
const E_OUTOFMEMORY: HRESULT = 0x8007_000E_u32 as i32;
/// `HRESULT_FROM_WIN32(ERROR_HANDLE_EOF)`: the source ends early.
const END_OF_FILE: HRESULT = 0x8007_0026_u32 as i32;
/// `HRESULT_FROM_WIN32(ERROR_INVALID_DATA)`: a bad compressed stream.
const INVALID_DATA: HRESULT = 0x8007_000D_u32 as i32;

type Out = *mut *mut c_void;

static FACTORY_OBJECT: Object = Object::new("dstorage factory", &FACTORY_VTABLE);

pub extern "system" fn DStorageGetFactory(iid: *const Guid, out: Out) -> HRESULT {
    // SAFETY: the title passes a GUID (null tolerated).
    match unsafe { iid.as_ref() } {
        Some(&iid) if iid == FACTORY => {
            put(out, std::ptr::from_ref(&FACTORY_OBJECT).cast_mut().cast())
        }
        iid => {
            tracing::warn!(iid = ?iid.map(Guid::to_string), "DStorageGetFactory: unknown interface");
            E_NOINTERFACE
        }
    }
}

/// One of our objects with state: the runtime's object header (method
/// table first), a reference count, then `T`.
#[repr(C)]
struct Instance<T> {
    base: Object,
    refs: AtomicU32,
    state: T,
}

impl<T> Instance<T> {
    fn create(base: Object, state: T) -> *mut c_void {
        Box::into_raw(Box::new(Instance {
            base,
            refs: AtomicU32::new(1),
            state,
        }))
        .cast()
    }
}

extern "system" fn add_ref_instance<T>(this: *const Instance<T>) -> u32 {
    // SAFETY: an instance we created and the title still holds.
    unsafe { &*this }.refs.fetch_add(1, Ordering::Relaxed) + 1
}

extern "system" fn release<T>(this: *mut Instance<T>) -> u32 {
    // SAFETY: as above.
    let left = unsafe { &*this }.refs.fetch_sub(1, Ordering::AcqRel) - 1;
    if left == 0 {
        // SAFETY: the last reference; created by `Instance::create`.
        drop(unsafe { Box::from_raw(this) });
    }
    left
}

fn iid_text(iid: *const Guid) -> String {
    // SAFETY: the title passes a GUID (null tolerated).
    unsafe { iid.as_ref() }.map_or_else(|| "null".into(), Guid::to_string)
}

/// `HRESULT_FROM_WIN32` of a host error.
fn from_win32(error: &std::io::Error) -> HRESULT {
    error
        .raw_os_error()
        .map_or(E_INVALIDARG, |e| (0x8007_0000 | (e as u32 & 0xffff)) as i32)
}

// The factory.

type Factory = *const Object;

/// Opens `path` for reading; the file object owns the handle.
extern "system" fn open_file(_: Factory, path: *const u16, iid: *const Guid, out: Out) -> HRESULT {
    const GENERIC_READ: u32 = 0x8000_0000;
    const FILE_SHARE_READ: u32 = 1;
    const OPEN_EXISTING: u32 = 3;
    if path.is_null() {
        return E_INVALIDARG;
    }
    // Goes through `files`, so paths on our virtual drives work too.
    let handle = super::files::CreateFileW(
        path,
        GENERIC_READ,
        FILE_SHARE_READ,
        std::ptr::null(),
        OPEN_EXISTING,
        0,
        std::ptr::null_mut(),
    );
    // SAFETY: the title passes a NUL-terminated path.
    let name = unsafe {
        let len = (0..).take_while(|&i| *path.add(i) != 0).count();
        String::from_utf16_lossy(std::slice::from_raw_parts(path, len))
    };
    if handle as isize == -1 {
        let error = std::io::Error::last_os_error();
        tracing::warn!(path = name, %error, "dstorage: opening a file failed");
        return from_win32(&error);
    }
    let kept = name.clone();
    tracing::info!(path = name, iid = iid_text(iid), "dstorage: file opened");
    // SAFETY: a handle we just opened and nobody else owns.
    let file = unsafe { std::fs::File::from_raw_handle(handle) };
    let identity = file_identity(&kept, &file);
    let files = Files::new(file, Io::chosen());
    let file = Instance::create(Object::new("dstorage file", &FILE_VTABLE), File { files, identity });
    if stream_log::on() {
        stream_log::line(format_args!("F\t{:x}\t{kept}", file as usize));
    }
    WALLS_FILES.lock().unwrap_or_else(|e| e.into_inner()).push((file as usize, kept));
    put(out, file)
}

/// `(capacity, name, iid, out)`.
extern "system" fn create_status_array(
    _: Factory,
    capacity: u32,
    name: *const c_char,
    iid: *const Guid,
    out: Out,
) -> HRESULT {
    tracing::info!(
        capacity,
        name = text(name),
        iid = iid_text(iid),
        "dstorage: status array"
    );
    let entries = (0..capacity).map(|_| AtomicI32::new(S_OK)).collect();
    let written = (0..capacity).map(|_| AtomicU64::new(0)).collect();
    let array = Instance::create(
        Object::new("dstorage status array", &STATUS_VTABLE),
        StatusArray { entries, written },
    );
    put(out, array)
}

/// The queue's description: as in 2020 (source type, capacity, priority,
/// name), plus a field the title sets to 1.
#[repr(C)]
struct QueueDesc {
    source_type: u64,
    capacity: u16,
    priority: i8,
    name: *const c_char,
    unknown: u64,
}

extern "system" fn create_queue(
    _: Factory,
    desc: *const QueueDesc,
    iid: *const Guid,
    out: Out,
) -> HRESULT {
    // SAFETY: the title passes its description (null tolerated).
    let Some(desc) = (unsafe { desc.as_ref() }) else {
        return E_INVALIDARG;
    };
    let name = text(desc.name);
    tracing::info!(
        source = desc.source_type,
        capacity = desc.capacity,
        priority = desc.priority,
        name,
        unknown = desc.unknown,
        iid = iid_text(iid),
        "dstorage: queue"
    );
    let Some(scheduler) = scheduler() else {
        return E_OUTOFMEMORY;
    };
    let mut lanes = scheduler.lock();
    let id = lanes.next_id;
    lanes.next_id += 1;
    let lane = Lane::new(desc.priority, desc.capacity);
    lanes.lanes.insert(id, lane);
    drop(lanes);
    put(
        out,
        Instance::create(Object::new("dstorage queue", &QUEUE_VTABLE), Queue { id }),
    )
}

/// The title asks for 32 MiB and stops if this fails. Give PC worker threads
/// enough staging headroom (default 256 MiB) so multi-MB RPF chunks don't
/// starve the remaining cores.
extern "system" fn set_staging_buffer_size(_: Factory, size: u32) -> HRESULT {
    static FLOOR_MB: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    let floor = *FLOOR_MB.get_or_init(|| {
        std::env::var("VICTORY_DSTORAGE_STAGING_MB")
            .ok()
            .and_then(|v| v.trim().parse::<u64>().ok())
            .unwrap_or(256)
    }) << 20;
    let in_use = u64::from(size).max(floor);
    // (The size in use, not only the title's ask: a log said 32 MiB where 256 were in use.)
    tracing::info!(
        asked_mib = u64::from(size) >> 20,
        in_use_mib = in_use >> 20,
        "dstorage: staging buffer: the title's size, and the size in use (at least VICTORY_DSTORAGE_STAGING_MB, 256 unless set)"
    );
    if let Some(scheduler) = scheduler() {
        scheduler.lock().staging = in_use;
    }
    S_OK
}

fn text(name: *const c_char) -> String {
    if name.is_null() {
        return String::new();
    }
    // SAFETY: a NUL-terminated name from the title.
    unsafe { CStr::from_ptr(name) }
        .to_string_lossy()
        .into_owned()
}

static FACTORY_VTABLE: Methods<16> = Methods([
    missing::<0> as *const (),
    add_ref as *const (),
    add_ref as *const (),
    missing::<3> as *const (),            // 0x18 (2020: queue creation)
    open_file as *const (),               // 0x20
    create_status_array as *const (),     // 0x28
    missing::<6> as *const (),            // 0x30 (2020: CPU affinity)
    missing::<7> as *const (),            // 0x38 (2020: debug flags)
    set_staging_buffer_size as *const (), // 0x40
    missing::<9> as *const (),
    create_queue as *const (), // 0x50
    missing::<11> as *const (),
    missing::<12> as *const (),
    missing::<13> as *const (),
    missing::<14> as *const (),
    missing::<15> as *const (),
]);

// Files.

struct File {
    files: Files,
    /// What file this is, for [`same`]: a number of its own for every open,
    /// with the path it was opened by, its size and its last write time
    /// hashed in. A file object's address (or a handle) comes again after a
    /// close; this does not.
    identity: u64,
}

/// [`File::identity`] for a file opened by `path` now.
fn file_identity(path: &str, file: &std::fs::File) -> u64 {
    static OPENS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let open = OPENS.fetch_add(1, Ordering::Relaxed) + 1;
    let meta = file.metadata().ok();
    let written = meta
        .as_ref()
        .and_then(|m| m.modified().ok())
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_nanos() as u64);
    let mut h = blake3::Hasher::new();
    h.update(&open.to_le_bytes());
    h.update(&(path.len() as u64).to_le_bytes());
    h.update(path.as_bytes());
    h.update(&meta.map_or(0, |m| m.len()).to_le_bytes());
    h.update(&written.to_le_bytes());
    u64::from_le_bytes(h.finalize().as_bytes()[..8].try_into().unwrap_or([0; 8]))
}

impl Drop for File {
    fn drop(&mut self) {
        same::closed(self.identity);
    }
}

/// How files are read (`VICTORY_DSTORAGE_IO`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Io {
    /// `one`: all workers through the one handle, as before. The host does
    /// the reads of a handle one after the other.
    One,
    /// `handles`: a handle for each worker.
    Handles,
    /// `overlapped`: one handle, whose reads the host does side by side.
    Overlapped,
    /// `direct`: a handle for each worker, past the host's file cache.
    Direct,
}

impl Io {
    fn chosen() -> Io {
        static CHOSEN: OnceLock<Io> = OnceLock::new();
        *CHOSEN.get_or_init(|| {
            let io = match std::env::var("VICTORY_DSTORAGE_IO").as_deref().map(str::trim) {
                Ok("one") => Io::One,
                Ok("handles") => Io::Handles,
                Ok("overlapped") => Io::Overlapped,
                Ok("direct") => Io::Direct,
                _ => Io::DEFAULT,
            };
            tracing::info!(?io, "dstorage: how files are read (VICTORY_DSTORAGE_IO)");
            io
        })
    }

    const DEFAULT: Io = Io::Handles;
}

/// A file as the workers read it: the handle the title opened, and those
/// made from it when a worker first reads.
struct Files {
    first: std::fs::File,
    others: Box<[OnceLock<Option<std::fs::File>>]>,
    io: Io,
}

impl Files {
    fn new(first: std::fs::File, io: Io) -> Files {
        let workers = std::thread::available_parallelism().map_or(4, |n| n.get());
        let others = match io {
            Io::One => 0,
            Io::Overlapped => 1,
            Io::Handles | Io::Direct => workers,
        };
        Files { first, others: (0..others).map(|_| OnceLock::new()).collect(), io }
    }

    #[cfg(test)]
    fn open_for_test(path: &str, io: Io) -> Files {
        Files::new(std::fs::File::open(path).unwrap(), io)
    }

    /// Reads at `offset`; as [`FileExt::seek_read`].
    fn read_at(&self, out: &mut [u8], offset: u64) -> std::io::Result<usize> {
        use windows_sys::Win32::Storage::FileSystem::{FILE_FLAG_NO_BUFFERING, FILE_FLAG_OVERLAPPED};
        let flags = match self.io {
            Io::One | Io::Handles => 0,
            Io::Overlapped => FILE_FLAG_OVERLAPPED,
            Io::Direct => FILE_FLAG_OVERLAPPED | FILE_FLAG_NO_BUFFERING,
        };
        let other = match self.others.len() {
            0 => None,
            n => self.others[this_thread() % n].get_or_init(|| reopen(&self.first, flags)).as_ref(),
        };
        match (other, self.io) {
            (Some(file), Io::Overlapped) => read_overlapped(file, out, offset),
            (Some(file), Io::Direct) => read_direct(file, out, offset),
            (file, _) => file.unwrap_or(&self.first).seek_read(out, offset),
        }
    }
}

/// A number for this thread: 0 for the first that asks, and so on.
fn this_thread() -> usize {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    thread_local! {
        static NUMBER: usize = NEXT.fetch_add(1, Ordering::Relaxed) as usize;
    }
    NUMBER.with(|n| *n)
}

/// Another handle to `file`, for reading; `None` if the host gives none
/// (then the first one is used).
fn reopen(file: &std::fs::File, flags: u32) -> Option<std::fs::File> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Foundation::{GENERIC_READ, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::Storage::FileSystem::{FILE_SHARE_READ, ReOpenFile};
    // SAFETY: a file we hold open.
    let handle = unsafe { ReOpenFile(file.as_raw_handle(), GENERIC_READ, FILE_SHARE_READ, flags) };
    if handle == INVALID_HANDLE_VALUE {
        tracing::warn!(error = %std::io::Error::last_os_error(), flags, "dstorage: a file could not be opened again");
        return None;
    }
    // SAFETY: a handle just opened, ours alone.
    Some(unsafe { std::fs::File::from_raw_handle(handle) })
}

/// A read through a handle opened for overlapped reads, waited for.
fn read_overlapped(file: &std::fs::File, out: &mut [u8], offset: u64) -> std::io::Result<usize> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Foundation::{CloseHandle, ERROR_HANDLE_EOF, ERROR_IO_PENDING, HANDLE};
    use windows_sys::Win32::Storage::FileSystem::ReadFile;
    use windows_sys::Win32::System::IO::{GetOverlappedResult, OVERLAPPED};
    use windows_sys::Win32::System::Threading::CreateEventW;
    /// Set when this thread's read is done.
    struct Event(HANDLE);
    impl Drop for Event {
        fn drop(&mut self) {
            // SAFETY: our own event.
            unsafe { CloseHandle(self.0) };
        }
    }
    thread_local! {
        static DONE: Event =
            // SAFETY: a plain manual-reset event.
            Event(unsafe { CreateEventW(std::ptr::null(), 1, 0, std::ptr::null()) });
    }
    DONE.with(|done| {
        if done.0.is_null() {
            return Err(std::io::Error::last_os_error());
        }
        let mut overlapped = OVERLAPPED { hEvent: done.0, ..Default::default() };
        overlapped.Anonymous.Anonymous.Offset = offset as u32;
        overlapped.Anonymous.Anonymous.OffsetHigh = (offset >> 32) as u32;
        let len = out.len().min(1 << 30) as u32;
        let mut n = 0;
        // SAFETY: `out` and `overlapped` stay until the read is done, which
        // is waited for.
        let mut read = unsafe {
            ReadFile(file.as_raw_handle(), out.as_mut_ptr(), len, std::ptr::null_mut(), &mut overlapped)
        } != 0;
        let mut error = std::io::Error::last_os_error();
        if read || error.raw_os_error() == Some(ERROR_IO_PENDING as i32) {
            // SAFETY: as above.
            read = unsafe { GetOverlappedResult(file.as_raw_handle(), &overlapped, &mut n, 1) } != 0;
            error = std::io::Error::last_os_error();
        }
        match error.raw_os_error() {
            _ if read => Ok(n as usize),
            Some(code) if code == ERROR_HANDLE_EOF as i32 => Ok(0),
            _ => Err(error),
        }
    })
}

/// A read past the file cache: of the whole sectors around the bytes, into
/// a buffer of this thread's, unless `out` takes them as they are.
fn read_direct(file: &std::fs::File, out: &mut [u8], offset: u64) -> std::io::Result<usize> {
    /// Every disk's sectors are at most this; offsets, sizes and addresses
    /// are multiples of it.
    const SECTOR: usize = 4096;
    /// Read at a time.
    const MOST: usize = 1 << 20;
    let sector = SECTOR as u64;
    if offset.is_multiple_of(sector) && out.len().is_multiple_of(SECTOR) && (out.as_ptr() as usize).is_multiple_of(SECTOR) {
        return read_overlapped(file, out, offset);
    }
    thread_local! {
        static BUFFER: std::cell::RefCell<Vec<u8>> = std::cell::RefCell::new(vec![0; MOST + SECTOR]);
    }
    BUFFER.with_borrow_mut(|buffer| {
        let skip = buffer.as_ptr().align_offset(SECTOR);
        let before = (offset % sector) as usize;
        let len = (before + out.len()).next_multiple_of(SECTOR).min(MOST);
        let aligned = &mut buffer[skip..skip + len];
        let read = read_overlapped(file, aligned, offset - before as u64)?;
        let n = read.saturating_sub(before).min(out.len());
        out[..n].copy_from_slice(&aligned[before..before + n]);
        Ok(n)
    })
}

static FILE_VTABLE: Methods<8> = Methods([
    missing::<0> as *const (),
    add_ref_instance::<File> as *const (),
    release::<File> as *const (),
    missing::<3> as *const (),
    missing::<4> as *const (),
    missing::<5> as *const (),
    missing::<6> as *const (),
    missing::<7> as *const (),
]);

// Status arrays.

struct StatusArray {
    entries: Box<[AtomicI32]>,
    /// For the log: when each entry was written ([`stream_log::now`]); 0
    /// once the title has seen it.
    written: Box<[AtomicU64]>,
}

type Array = *mut Instance<StatusArray>;

/// The result of the requests before entry `index`: pending, the first
/// failure, or success.
extern "system" fn status_result(this: Array, index: u32) -> HRESULT {
    // SAFETY: an array we created and the title still holds.
    let entries = &unsafe { &*this }.state.entries;
    entries
        .get(index as usize)
        .map_or(E_INVALIDARG, |e| e.load(Ordering::Acquire))
}

/// The title polls this (entry 0, a `Sleep(1)` loop) and never
/// reads the result itself.
extern "system" fn is_complete(this: Array, index: u32) -> bool {
    let done = status_result(this, index) != E_PENDING;
    if done && stream_log::on() {
        // SAFETY: as above.
        let written = &unsafe { &*this }.state.written;
        if let Some(at) = written.get(index as usize).map(|w| w.swap(0, Ordering::Relaxed)).filter(|&at| at != 0) {
            stream_log::line(format_args!("P\t{:x}\t{at}\t{}", this as usize, stream_log::now()));
        }
    }
    done
}

static STATUS_VTABLE: Methods<5> = Methods([
    missing::<0> as *const (),
    add_ref_instance::<StatusArray> as *const (),
    release::<StatusArray> as *const (),
    is_complete as *const (),   // 0x18
    status_result as *const (), // 0x20
]);

// Queues.

/// A queue object: its lane in the scheduler.
struct Queue {
    id: u64,
}

impl Drop for Queue {
    fn drop(&mut self) {
        close_lane(self.id);
    }
}

type QueueRef = *const Instance<Queue>;

/// Every queue's requests, run by a pool of workers.
struct Scheduler {
    lanes: Mutex<Lanes>,
    /// Requests to start, or staging space freed.
    work: Condvar,
    /// A request finished (for full queues and `close`).
    finished: Condvar,
}

/// Priority weights per class (low, normal, high and real-time), as the
/// console's: about 10x per level, counted against request sizes.
const COST: [u64; 3] = [100, 10, 1];
/// The console's default staging buffer.
const STAGING: u64 = 32 << 20;

struct Lanes {
    lanes: HashMap<u64, Lane>,
    next_id: u64,
    /// Submission order over all queues.
    next_seq: u64,
    /// Bytes of staging held by running requests, and the limit.
    staged: u64,
    staging: u64,
    /// A start waited for staging space since the last finish.
    starved: bool,
    /// Weighted round robin: each class's virtual time (bytes × cost), and
    /// the time of the last start; within a class, the lane clock of the
    /// last start.
    clock: [u64; 3],
    now: u64,
    lane_now: [u64; 3],
    /// Since the last debug summary: requests, bytes written, time spent
    /// running them.
    done: (u64, u64, std::time::Duration),
    refused: u64,
    /// BCPack bytes written and time spent on them.
    bcpack: (u64, std::time::Duration),
    since: Option<std::time::Instant>,
}

/// A queue's requests in the scheduler.
struct Lane {
    class: usize,
    capacity: usize,
    /// Bytes started, for round robin among the lanes of a class.
    clock: u64,
    /// Enqueued, not yet submitted.
    unsubmitted: Vec<Command>,
    /// Submitted, by sequence number: reads not started, status entries
    /// not written, reads running, and failures not yet reported.
    reads: VecDeque<(u64, Read)>,
    statuses: VecDeque<(u64, Status)>,
    running: BTreeSet<u64>,
    failures: BTreeMap<u64, HRESULT>,
    closed: bool,
}

// SAFETY: requests point into title memory and our own objects, which stay
// valid until the title has seen them complete; status arrays count their
// references atomically.
unsafe impl Send for Lane {}

/// A read a worker runs.
struct Job {
    lane: u64,
    seq: u64,
    request: Request,
    note: Note,
    staging: u64,
}

// SAFETY: as for `Lane`.
unsafe impl Send for Job {}

/// The scheduler, with its workers started on first use; `None` if not
/// even one worker could start.
fn scheduler() -> Option<&'static Scheduler> {
    static SCHEDULER: OnceLock<Option<Scheduler>> = OnceLock::new();
    static STARTED: std::sync::Once = std::sync::Once::new();
    let scheduler = SCHEDULER
        .get_or_init(|| {
            Some(Scheduler {
                lanes: Mutex::new(Lanes {
                    lanes: HashMap::new(),
                    next_id: 0,
                    next_seq: 0,
                    staged: 0,
                    staging: STAGING,
                    starved: false,
                    clock: [0; 3],
                    now: 0,
                    lane_now: [0; 3],
                    done: Default::default(),
                    refused: 0,
                    bcpack: Default::default(),
                    since: None,
                }),
                work: Condvar::new(),
                finished: Condvar::new(),
            })
        })
        .as_ref()?;
    STARTED.call_once(|| {
        // As many workers as processors (`VICTORY_DSTORAGE_WORKERS=<n>`: that many), below
        // normal priority (`VICTORY_DSTORAGE_PRIORITY=<-2..2>`, 0: normal, as before
        // 2026-11-27). While a scene streams in, all of them unpack at once: in a crowded
        // heavy scene (one timeline, 176 s into play, 62 ms a frame) 16 workers ran 10 ms
        // a frame each beside 8 listing threads of 20 ms, and the threads a frame waits for
        // stood "woken, not running yet" for 9.5 ms of each frame's chain. Below them in
        // priority the workers take the processors nobody of the frame wants. The process
        // runs above normal (`runtime::ahead_of_other_programs`), so they still come before
        // other programs' threads.
        let number = |name: &str| std::env::var(name).ok().and_then(|v| v.trim().parse::<i32>().ok());
        let workers = match number("VICTORY_DSTORAGE_WORKERS") {
            Some(n) if n > 0 => n as usize,
            _ => std::thread::available_parallelism().map_or(4, |n| n.get()),
        };
        let priority = number("VICTORY_DSTORAGE_PRIORITY").map_or(-1, |p| p.clamp(-2, 2));
        let started = (0..workers)
            .filter(|i| {
                std::thread::Builder::new()
                    .name(format!("dstorage {i}"))
                    .spawn(move || {
                        #[cfg(windows)]
                        if priority != 0 {
                            use windows_sys::Win32::System::Threading::{GetCurrentThread, SetThreadPriority};
                            // SAFETY: this thread's own priority.
                            unsafe { SetThreadPriority(GetCurrentThread(), priority) };
                        }
                        work(scheduler)
                    })
                    .is_ok()
            })
            .count();
        tracing::info!(workers = started, priority, "dstorage: workers (VICTORY_DSTORAGE_WORKERS, VICTORY_DSTORAGE_PRIORITY)");
    });
    Some(scheduler)
}

impl Scheduler {
    fn lock(&self) -> MutexGuard<'_, Lanes> {
        self.lanes.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// The walls trace (`VICTORY_WALLS_TRACE`): 0 or unset: off; 1: a line for
/// every read request that fails, with its file; 2: for every request (the
/// list of a launch's reads, by file and offset, is what a launch with the
/// first room's walls and one without are compared by).
fn walls_trace() -> u8 {
    static ON: OnceLock<u8> = OnceLock::new();
    *ON.get_or_init(|| {
        std::env::var("VICTORY_WALLS_TRACE").ok().and_then(|v| v.trim().parse::<u8>().ok()).unwrap_or(0)
    })
}

/// The files opened, by the address of our file object, with their paths
/// (for the walls trace: a request names its file by that address).
static WALLS_FILES: Mutex<Vec<(usize, String)>> = Mutex::new(Vec::new());

/// The walls trace's line for a request that is done.
fn walls_request(request: &Request, result: &Result<(), HRESULT>, started: std::time::Instant) {
    let level = walls_trace();
    if level == 0 || (level == 1 && result.is_ok()) {
        return;
    }
    let file = if request.options & MEMORY_SOURCE != 0 {
        "memory".to_string()
    } else {
        let files = WALLS_FILES.lock().unwrap_or_else(|e| e.into_inner());
        let source = request.source as usize;
        files.iter().find(|f| f.0 == source).map_or_else(|| "?".to_string(), |f| f.1.clone())
    };
    let hr = match result {
        Ok(()) => 0,
        Err(hr) => *hr as u32,
    };
    tracing::info!(
        file,
        offset = request.offset,
        source_size = request.source_size,
        destination_size = request.destination_size,
        to_pages = request.options & PAGE_DESTINATION != 0,
        options = format_args!("{:#x}", request.options),
        ms = started.elapsed().as_millis() as u64,
        ok = result.is_ok(),
        hr = format_args!("{hr:#010x}"),
        "walls trace: a read request is done"
    );
}

/// The streaming log (`VICTORY_DSTORAGE_LOG=<file>`): a line for every
/// request (`R`: queue, number, file, offset, source bytes, destination
/// bytes, options, when enqueued, submitted, started, done, result, and where
/// the bytes went: `p<first page>+<pages>@<offset in it>` or `a<address>`), every
/// status entry written (`S`: array, number, when enqueued, when written),
/// the title's first look at it after (`P`: array, when written, when
/// seen), every file opened (`F`), and each second what the title's mapping
/// calls cost (`M`, `xmem::map_costs`). Times are milliseconds since the
/// Unix epoch.
pub(crate) mod stream_log {
    use super::*;
    use std::io::Write;

    type Log = Mutex<std::io::BufWriter<std::fs::File>>;

    fn log() -> Option<&'static Log> {
        static LOG: OnceLock<Option<Log>> = OnceLock::new();
        LOG.get_or_init(|| {
            let path = std::env::var_os("VICTORY_DSTORAGE_LOG")?;
            let file = std::fs::File::create(&path).ok()?;
            std::thread::spawn(|| {
                loop {
                    std::thread::sleep(std::time::Duration::from_secs(1));
                    if let Some(costs) = super::super::xmem::map_costs() {
                        line(format_args!("M\t{}\t{costs}", now()));
                    }
                    refused_line();
                    if let Some(log) = log() {
                        let _ = log.lock().unwrap_or_else(|e| e.into_inner()).flush();
                    }
                }
            });
            Some(Mutex::new(std::io::BufWriter::with_capacity(1 << 20, file)))
        })
        .as_ref()
    }

    pub(crate) fn on() -> bool {
        static ON: OnceLock<bool> = OnceLock::new();
        *ON.get_or_init(|| std::env::var_os("VICTORY_DSTORAGE_LOG").is_some())
    }

    /// Milliseconds since the Unix epoch.
    pub(super) fn now() -> u64 {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |t| t.as_millis() as u64)
    }

    pub(super) fn line(text: std::fmt::Arguments) {
        if let Some(log) = log() {
            let _ = writeln!(log.lock().unwrap_or_else(|e| e.into_inner()), "{text}");
        }
    }

    /// `VICTORY_DSTORAGE_LOG_MEM_KB=<n>`, with the log: an X line for each of
    /// the title's memory calls of n KiB or more (and for each release of a
    /// whole reservation): the time, the call, the address or first page
    /// number, the bytes. Beside the R lines it says whether memory the
    /// title reads the same piece into again was given back and taken again
    /// in between, or stayed the title's all the while.
    pub(crate) fn memory(call: std::fmt::Arguments, at: usize, bytes: usize) {
        static LEAST: OnceLock<Option<usize>> = OnceLock::new();
        let least = *LEAST.get_or_init(|| {
            if !on() {
                return None;
            }
            let kb = std::env::var("VICTORY_DSTORAGE_LOG_MEM_KB").ok()?;
            kb.trim().parse::<usize>().ok().map(|kb| kb << 10)
        });
        if least.is_some_and(|least| bytes == 0 || bytes >= least) {
            line(format_args!("X\t{}\t{call}\t{at:x}\t{bytes}", now()));
        }
    }

    /// Calls of the title's answered with a failure since the last E line,
    /// by kind ([`refused`]).
    static REFUSED: Mutex<Vec<(&'static str, u64)>> = Mutex::new(Vec::new());

    /// A call of the title's is answered with a failure: counted by `kind`
    /// for the log's E line, written once a second when any was: the time,
    /// then `kind=count` for each. A title that asks for the same thing
    /// again and again because it is refused shows here (2026-12-01: one
    /// object of 13.6 MB read every half second for a whole start, and
    /// nothing in the log to say why).
    pub(crate) fn refused(kind: &'static str) {
        if !on() {
            return;
        }
        let mut refused = REFUSED.lock().unwrap_or_else(|e| e.into_inner());
        match refused.iter_mut().find(|(k, _)| *k == kind) {
            Some((_, n)) => *n += 1,
            None => refused.push((kind, 1)),
        }
    }

    /// The E line: what [`refused`] counted since the last one, with the
    /// pipeline creation methods that are not implemented
    /// (`victory_gpu::device::CREATIONS_REFUSED`) and the page mappings that
    /// failed (`victory_gpu::queue::PAGE_MAPPINGS_REFUSED`), both counted on
    /// the GPU side whether this log is on or not.
    fn refused_line() {
        static CREATIONS: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
        static MAPPINGS: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];
        let mut kinds = std::mem::take(&mut *REFUSED.lock().unwrap_or_else(|e| e.into_inner()));
        for (i, kind) in ["create-1c8", "create-218"].into_iter().enumerate() {
            let now = victory_gpu::device::CREATIONS_REFUSED[i].load(Ordering::Relaxed);
            let since = now - CREATIONS[i].swap(now, Ordering::Relaxed);
            if since > 0 {
                kinds.push((kind, since));
            }
        }
        for (i, kind) in ["page-map", "page-map-outside", "page-map-kind"].into_iter().enumerate() {
            let now = victory_gpu::queue::PAGE_MAPPINGS_REFUSED[i].load(Ordering::Relaxed);
            let since = now - MAPPINGS[i].swap(now, Ordering::Relaxed);
            if since > 0 {
                kinds.push((kind, since));
            }
        }
        if !kinds.is_empty() {
            let text: Vec<String> = kinds.iter().map(|(k, n)| format!("{k}={n}")).collect();
            line(format_args!("E\t{}\t{}", now(), text.join("\t")));
        }
    }

    pub(super) fn request(job: &Job, started: std::time::Instant, result: &Result<(), HRESULT>) {
        if !on() {
            return;
        }
        let now = now();
        let ago = |t: Option<std::time::Instant>| now - t.map_or(0, |t| t.elapsed().as_millis() as u64);
        let r = &job.request;
        // Where the bytes went, as the list reads now: `p<first page>+<pages>` and where in the first
        // page (a destination of pages), or `a<address>`. A piece the title reads again is then seen
        // to go to the same pages as before or to others (2026-12-02: pieces of one pack were read
        // every 150 ms for minutes).
        let to = match list_of(r) {
            Some(pages) => format!("p{:x}+{}@{:x}", pages.first().copied().unwrap_or(0), pages.len(), r.page_offset & 0xffff),
            None => format!("a{:x}", r.destination as usize),
        };
        line(format_args!(
            "R\t{}\t{}\t{:x}\t{}\t{}\t{}\t{:x}\t{}\t{}\t{}\t{now}\t{:x}\t{to}",
            job.lane,
            job.seq,
            r.source as usize,
            r.offset,
            r.source_size,
            r.destination_size,
            r.options,
            ago(job.note.enqueued),
            ago(job.note.submitted),
            ago(Some(started)),
            result.err().unwrap_or(0)
        ));
    }
}

/// File pieces read more than once (`VICTORY_READS_AGAIN=1`; off, and then
/// a flag is read for each request and nothing else): what had become of the
/// memory a piece went to when the title read the same piece again. A title
/// that streams reads a piece again when it has let its memory go, or moves
/// what it holds to another place; a piece read again and again into memory
/// that stayed mapped all the while was not taken as read by the title. Two
/// lines every ten seconds; nothing is decided by them.
///
/// A destination is a page list (the title's streamed pages) or an address;
/// of an address the pages behind it are asked about, where it is pages of
/// the books that show there.
///
/// Read when the later read has finished: "the same place" is then written
/// a second time, and what is said of it is whether it was unmapped since
/// the read before, and what shows it now.
mod again {
    use super::super::xmem;
    use super::*;
    use std::time::Instant;

    pub(super) fn on() -> bool {
        static ON: OnceLock<bool> = OnceLock::new();
        *ON.get_or_init(|| {
            let on = std::env::var_os("VICTORY_READS_AGAIN").is_some_and(|v| v == "1");
            if on {
                xmem::count_let_go();
                tracing::info!(
                    "file pieces read into pages again are counted, with what became of the pages of the read before (VICTORY_READS_AGAIN=1)"
                );
            }
            on
        })
    }

    /// What became of the pages a piece went to, by the time it was read
    /// again; in the order the lines give them.
    #[derive(Clone, Copy, PartialEq, Eq, Debug)]
    pub(super) enum Fate {
        /// Unmapped at some address in between.
        LetGo,
        /// Mapped all the while, and a slot shaders pick by index holds a
        /// texture over them now.
        Viewed,
        /// Mapped all the while; no such slot.
        Mapped,
        /// In the runtime's books, shown at no address since.
        Nowhere,
        /// Given back by the title (pages), or nothing of the books is
        /// shown there any more (an address).
        Gone,
        /// An address that showed no pages of the books, then or now: memory
        /// of another kind, not asked about here.
        NotAsked,
    }

    /// The fates there are.
    const FATES: usize = 6;

    /// From what the books and the GPU side say: whether the pages were
    /// unmapped since, are still the title's, are shown at an address, and
    /// how many slots hold a texture over them.
    pub(super) fn fate(let_go: bool, known: bool, shown: bool, slots: usize) -> Fate {
        match (let_go, known, shown, slots) {
            (_, false, ..) => Fate::Gone,
            (true, ..) => Fate::LetGo,
            (_, _, false, _) => Fate::Nowhere,
            (_, _, true, 0) => Fate::Mapped,
            _ => Fate::Viewed,
        }
    }

    /// Where a piece went: the pages its list named and the bytes of them,
    /// or (no pages) the address and the bytes there; how often its pages
    /// had been unmapped by then; and for an address how many pages of the
    /// books it showed.
    #[derive(Clone)]
    struct Went {
        pages: Vec<usize>,
        at: usize,
        offset: usize,
        len: usize,
        let_go: (u64, u32),
        behind: usize,
    }

    impl Went {
        fn of(request: &Request) -> Went {
            let (offset, len) = Traced::bytes(request);
            match list_of(request) {
                Some(pages) => {
                    let let_go = xmem::pages_let_go(&pages, offset, len);
                    Went { pages, at: 0, offset, len, let_go, behind: 0 }
                }
                None => {
                    let at = request.destination as usize;
                    let (let_go, emptied, behind) = xmem::address_let_go(at, len);
                    Went { pages: Vec::new(), at, offset: 0, len, let_go: (let_go, emptied), behind }
                }
            }
        }

        /// Whether a title address shows it now, and how many slots hold a
        /// texture over it.
        fn shown(&self) -> (bool, usize) {
            if self.pages.is_empty() {
                return (true, victory_gpu::texture_slots_holding(self.at, self.len));
            }
            let at = xmem::shown_at(&self.pages, self.offset, self.len);
            (!at.is_empty(), at.iter().map(|&(at, bytes)| victory_gpu::texture_slots_holding(at, bytes)).sum())
        }

        fn fate(&self) -> Fate {
            let (let_go, emptied, known) = if self.pages.is_empty() {
                let (let_go, emptied, behind) = xmem::address_let_go(self.at, self.len);
                if behind == 0 && self.behind == 0 {
                    return Fate::NotAsked;
                }
                (let_go, emptied, behind > 0)
            } else {
                let (let_go, emptied) = xmem::pages_let_go(&self.pages, self.offset, self.len);
                (let_go, emptied, xmem::pages_known(&self.pages, self.offset, self.len))
            };
            let (shown, slots) = self.shown();
            fate(emptied == self.let_go.1 && let_go > self.let_go.0, known, shown, slots)
        }

        /// The same pages, or the same address.
        fn same_place(&self, other: &Went) -> bool {
            self.pages == other.pages && self.at == other.at
        }
    }

    /// A piece of a file: when it was read first and last, how often, where
    /// it went last, and what had become of the pages before at each later
    /// read (into the same pages; into others).
    struct Piece {
        reads: u32,
        first: Instant,
        last: Instant,
        went: Went,
        fates: [[u32; FATES]; 2],
    }

    /// Since the last line.
    #[derive(Default)]
    struct Sums {
        reads: u64,
        bytes: u64,
        again: u64,
        again_bytes: u64,
        /// Reads into memory a texture's slot showed when they finished.
        viewed: u64,
        /// Reads to an address.
        plain: u64,
        fates: [[u64; FATES]; 2],
    }

    struct State {
        /// By file, offset in it and bytes there.
        pieces: HashMap<(usize, u64, u32), Piece>,
        sums: Sums,
        said: Instant,
    }

    static STATE: Mutex<Option<State>> = Mutex::new(None);

    fn with<T>(f: impl FnOnce(&mut State) -> T) -> T {
        let mut state = STATE.lock().unwrap_or_else(|e| e.into_inner());
        f(state.get_or_insert_with(|| State { pieces: HashMap::new(), sums: Sums::default(), said: Instant::now() }))
    }

    /// Pieces kept; past it those read once are forgotten.
    const MOST: usize = 1 << 18;

    /// A request has finished and its bytes are where it put them.
    pub(super) fn done(request: &Request) {
        if !on() || request.options & MEMORY_SOURCE != 0 || request.destination.is_null() {
            return;
        }
        let key = (request.source as usize, request.offset, request.source_size);
        let went = Went::of(request);
        let len = went.len;
        let (viewed, plain) = (went.shown().1 > 0, went.pages.is_empty());
        // (The books and the heaps' spans are asked with our lock let go.)
        let before = with(|state| state.pieces.get(&key).map(|piece| piece.went.clone()));
        let became = before.map(|before| (usize::from(!before.same_place(&went)), before.fate() as usize));
        let now = Instant::now();
        with(|state| {
            let sums = &mut state.sums;
            sums.reads += 1;
            sums.bytes += len as u64;
            sums.viewed += u64::from(viewed);
            sums.plain += u64::from(plain);
            if let Some((place, fate)) = became {
                sums.again += 1;
                sums.again_bytes += len as u64;
                sums.fates[place][fate] += 1;
            }
            if state.pieces.len() >= MOST && !state.pieces.contains_key(&key) {
                state.pieces.retain(|_, piece| piece.reads > 1);
                if state.pieces.len() >= MOST {
                    state.pieces.clear();
                }
            }
            let piece = state.pieces.entry(key).or_insert_with(|| Piece {
                reads: 0,
                first: now,
                last: now,
                went: went.clone(),
                fates: [[0; FATES]; 2],
            });
            piece.reads += 1;
            piece.last = now;
            piece.went = went;
            if let Some((place, fate)) = became {
                piece.fates[place][fate] += 1;
            }
            if now.duration_since(state.said).as_secs() >= 10 {
                say(state, now);
            }
        });
    }

    /// The pieces read most often, most first: file, offset, bytes, reads,
    /// milliseconds between two reads in the mean, and what became of the
    /// pages.
    type Worst = Vec<((usize, u64, u32), u32, u64, [[u32; FATES]; 2])>;

    fn worst(pieces: &HashMap<(usize, u64, u32), Piece>, most: usize) -> Worst {
        let mut again: Vec<_> = pieces.iter().filter(|(_, piece)| piece.reads > 1).collect();
        again.sort_unstable_by_key(|&(key, piece)| (std::cmp::Reverse(piece.reads), *key));
        again
            .into_iter()
            .take(most)
            .map(|(key, piece)| {
                let every = piece.last.duration_since(piece.first).as_millis() as u64 / u64::from(piece.reads - 1);
                (*key, piece.reads, every, piece.fates)
            })
            .collect()
    }

    fn say(state: &mut State, now: Instant) {
        let sums = std::mem::take(&mut state.sums);
        let seconds = now.duration_since(state.said).as_secs_f64();
        state.said = now;
        let row = |r: [u64; FATES]| {
            format!(
                "{} unmapped in between, {} mapped all the while and under a texture's slot, {} mapped all the while with no texture's slot, {} shown nowhere since, {} given back, {} at an address that is not pages of the books",
                r[0], r[1], r[2], r[3], r[4], r[5]
            )
        };
        tracing::info!(
            "file pieces read in the last {seconds:.0} s (VICTORY_READS_AGAIN): {} reads of {} MB, {} of them to an address and the rest to page lists, {} of them ({} MB) of a piece read before; {} reads ended in memory a texture's slot showed; read again into the same place, that place: {}; read again into another place, the place of the read before: {}",
            sums.reads,
            sums.bytes >> 20,
            sums.plain,
            sums.again,
            sums.again_bytes >> 20,
            sums.viewed,
            row(sums.fates[0]),
            row(sums.fates[1])
        );
        let worst: Vec<String> = worst(&state.pieces, 8)
            .into_iter()
            .map(|((file, offset, bytes), reads, every, fates)| {
                format!(
                    "file {file:x} at {offset} of {bytes} bytes: {reads} reads, one every {every} ms, same place {:?}, another place {:?}",
                    fates[0], fates[1]
                )
            })
            .collect();
        if !worst.is_empty() {
            tracing::info!(
                "the file pieces read most often since the start, of {} kept (what became of the place of the read before, in the order of the line before): {}",
                state.pieces.len(),
                worst.join("; ")
            );
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        /// Pages the title gave back are that, whatever else; pages unmapped
        /// in between are that, whatever shows them now; pages that stayed
        /// mapped are told by the slots over them.
        #[test]
        fn what_became_of_a_piece_s_pages() {
            assert_eq!(fate(true, false, false, 0), Fate::Gone);
            assert_eq!(fate(false, false, true, 3), Fate::Gone);
            assert_eq!(fate(true, true, true, 3), Fate::LetGo);
            assert_eq!(fate(true, true, false, 0), Fate::LetGo);
            assert_eq!(fate(false, true, false, 0), Fate::Nowhere);
            assert_eq!(fate(false, true, true, 0), Fate::Mapped);
            assert_eq!(fate(false, true, true, 2), Fate::Viewed);
            // The order the lines give them in.
            assert_eq!(
                [Fate::LetGo, Fate::Viewed, Fate::Mapped, Fate::Nowhere, Fate::Gone, Fate::NotAsked].map(|f| f as usize),
                [0, 1, 2, 3, 4, 5]
            );
            assert_eq!(Fate::NotAsked as usize + 1, FATES);
        }

        /// The pieces read most often come first; one read once is not among
        /// them; the time between reads is the mean over the reads.
        #[test]
        fn the_pieces_read_most_often() {
            let start = Instant::now();
            let piece = |reads: u32, ms: u64| Piece {
                reads,
                first: start,
                last: start + std::time::Duration::from_millis(ms),
                went: Went { pages: vec![1], at: 0, offset: 0, len: 1, let_go: (0, 0), behind: 0 },
                fates: [[0; FATES]; 2],
            };
            let mut pieces = HashMap::new();
            pieces.insert((1, 0, 10), piece(1, 0));
            pieces.insert((1, 10, 10), piece(5, 400));
            pieces.insert((2, 0, 10), piece(9, 1600));
            pieces.insert((2, 10, 10), piece(2, 30));
            let worst = worst(&pieces, 2);
            assert_eq!(worst.len(), 2);
            assert_eq!((worst[0].0, worst[0].1, worst[0].2), ((2, 0, 10), 9, 200));
            assert_eq!((worst[1].0, worst[1].1, worst[1].2), ((1, 10, 10), 5, 100));
        }
    }
}

/// A worker: runs the next read of the most deserving queue.
fn work(scheduler: &'static Scheduler) {
    let mut lanes = scheduler.lock();
    loop {
        let Some(job) = lanes.start() else {
            lanes = scheduler.work.wait(lanes).unwrap_or_else(|e| e.into_inner());
            continue;
        };
        drop(lanes);
        let started = std::time::Instant::now();
        let traced = Traced::start(&job);
        let reading = victory_gpu::timeline::span("streaming: a request");
        let result = execute(&job.request);
        reading.end();
        walls_request(&job.request, &result, started);
        stream_log::request(&job, started, &result);
        if result.is_ok() {
            again::done(&job.request);
        }
        if let Some(traced) = traced {
            traced.end(&job, &result);
        }
        lanes = scheduler.lock();
        lanes.finish(&job, result);
        lanes.count(&job, started);
        if std::mem::take(&mut lanes.starved) {
            scheduler.work.notify_all();
        }
        scheduler.finished.notify_all();
    }
}

/// BCPack block references summed up over about a minute.
static REFERENCES: Mutex<([u64; 3], Option<std::time::Instant>)> = Mutex::new(([0; 3], None));

/// Once a minute an info line: how many of the BCPack blocks decoded took
/// their reference from the format's dictionary (and not from the stream).
fn log_references(now: std::time::Instant) {
    let counted = bcpack::take_references();
    let mut sum = REFERENCES.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    for (total, n) in sum.0.iter_mut().zip(counted) {
        *total += n;
    }
    let since = *sum.1.get_or_insert(now);
    if since.elapsed().as_secs() < 60 {
        return;
    }
    let [none, history, dictionary] = sum.0;
    let all = (none + history + dictionary).max(1);
    tracing::info!(
        none,
        history,
        dictionary,
        "dstorage: BCPack references in the last {:.0} s, {:.3} % from the dictionaries",
        since.elapsed().as_secs_f64(),
        dictionary as f64 * 100.0 / all as f64
    );
    *sum = ([0; 3], None);
}

impl Lanes {
    /// Counts a finished request; every 5 s a debug line sums them up.
    fn count(&mut self, job: &Job, started: std::time::Instant) {
        let (requests, bytes, busy) = &mut self.done;
        *requests += 1;
        *bytes += u64::from(job.request.destination_size);
        *busy += started.elapsed();
        if job.request.options & BCPACK != 0 {
            self.bcpack.0 += u64::from(job.request.destination_size);
            self.bcpack.1 += started.elapsed();
        }
        let since = *self.since.get_or_insert(started);
        let elapsed = since.elapsed();
        if elapsed.as_secs() >= 5 {
            let waiting: usize = self.lanes.values().map(|l| l.reads.len()).sum();
            let reading = READING.swap(0, Ordering::Relaxed) as f64 / 1e9;
            tracing::debug!(
                requests = *requests,
                mb_per_s = format_args!("{:.1}", *bytes as f64 / elapsed.as_secs_f64() / 1e6),
                busy_workers = format_args!("{:.2}", busy.as_secs_f64() / elapsed.as_secs_f64()),
                reading_workers = format_args!("{:.2}", reading / elapsed.as_secs_f64()),
                staging_waits = std::mem::take(&mut self.refused),
                bcpack_mb = self.bcpack.0 / 1_000_000,
                bcpack_workers = format_args!("{:.2}", self.bcpack.1.as_secs_f64() / elapsed.as_secs_f64()),
                waiting,
                "dstorage: last {:.1} s",
                elapsed.as_secs_f64()
            );
            let [staged,bytes,prepare,publish,max_publish]=STAGE51_STAGE.each_ref().map(|v|v.load(Ordering::Relaxed));
            if staged!=0 {
                tracing::info!(staged,output_mib=bytes>>20,prepare_ms=prepare/1_000_000,
                    publication_ms=publish/1_000_000,max_publication_us=max_publish/1000,
                    "stage51 staged page streaming (cumulative worker time)");
            }
            if stage52_direct_scatter() {
                let [publications,contiguous,scattered,avoided]=STAGE52_SCATTER.each_ref().map(|v|v.load(Ordering::Relaxed));
                tracing::info!(publications,contiguous,scattered,scratch_mib_avoided=avoided>>20,
                    "stage52 direct staged publication (cumulative)");
            }
            stage54_decode_cache::log();
            log_references(started);
            self.done = Default::default();
            self.bcpack = Default::default();
            self.since = None;
        }
    }

    /// Starts the next read of the class with the least virtual time, from
    /// its lane that has started the fewest bytes, if the staging buffer
    /// has room for it (or nothing else holds any).
    fn start(&mut self) -> Option<Job> {
        let busy = || self.lanes.iter().filter(|(_, l)| !l.reads.is_empty());
        let (_, class) = busy().map(|(_, l)| (self.clock[l.class], l.class)).min()?;
        let (_, _, id) = busy()
            .filter(|(_, l)| l.class == class)
            .filter_map(|(&id, l)| Some((l.clock, l.reads.front()?.0, id)))
            .min()?;
        let lane = self.lanes.get_mut(&id)?;
        let &(seq, Read { request, note }) = lane.reads.front()?;
        let staging = staging_bytes(&request);
        if self.staged > 0 && self.staged + staging > self.staging {
            self.starved = true;
            self.refused += 1;
            return None;
        }
        lane.reads.pop_front();
        lane.running.insert(seq);
        self.staged += staging;
        let size = u64::from(request.destination_size.max(request.source_size)).max(1);
        self.now = self.clock[class];
        self.clock[class] += size * COST[class];
        self.lane_now[class] = lane.clock;
        lane.clock += size;
        Some(Job {
            lane: id,
            seq,
            request,
            note,
            staging,
        })
    }

    fn finish(&mut self, job: &Job, result: Result<(), HRESULT>) {
        self.staged -= job.staging;
        if let Some(lane) = self.lanes.get_mut(&job.lane) {
            lane.running.remove(&job.seq);
            if let Err(hr) = result {
                stream_log::refused("read");
                lane.failures.insert(job.seq, hr);
            }
            lane.flush();
        }
    }

    /// Moves a queue's enqueued commands to the workers; `early` when the
    /// title has not asked for it ([`queue`]).
    fn submit(&mut self, id: u64, early: bool) {
        let Some(class) = self.lanes.get(&id).map(|l| l.class) else {
            return;
        };
        // A class that had nothing waiting starts from now, not from the
        // credit it left behind.
        if !self
            .lanes
            .values()
            .any(|l| l.class == class && !l.reads.is_empty())
        {
            self.clock[class] = self.clock[class].max(self.now);
        }
        let Some(lane) = self.lanes.get_mut(&id) else {
            return;
        };
        if lane.reads.is_empty() {
            lane.clock = lane.clock.max(self.lane_now[class]);
        }
        trace_batch(id, &lane.unsubmitted, early);
        for command in std::mem::take(&mut lane.unsubmitted) {
            let seq = self.next_seq;
            self.next_seq += 1;
            match command {
                Command::Read(mut read) => {
                    read.note.submitted(&read.request, early);
                    lane.reads.push_back((seq, read));
                }
                Command::Status(status) => lane.statuses.push_back((seq, status)),
            }
        }
        lane.flush();
    }
}

impl Lane {
    fn new(priority: i8, capacity: u16) -> Lane {
        Lane {
            class: priority.clamp(-1, 1).wrapping_add(1) as usize,
            capacity: usize::from(capacity),
            clock: 0,
            unsubmitted: Vec::new(),
            reads: VecDeque::new(),
            statuses: VecDeque::new(),
            running: BTreeSet::new(),
            failures: BTreeMap::new(),
            closed: false,
        }
    }

    /// Requests and status entries held, submitted or not.
    fn entries(&self) -> usize {
        self.unsubmitted.len() + self.reads.len() + self.statuses.len() + self.running.len()
    }

    /// Writes the status entries whose earlier reads have all finished.
    fn flush(&mut self) {
        while let Some(&(seq, _)) = self.statuses.front() {
            let waiting = self.reads.front().map(|r| r.0);
            if waiting.into_iter().chain(self.running.first().copied()).any(|s| s < seq) {
                return;
            }
            let Some((_, status)) = self.statuses.pop_front() else {
                return;
            };
            let later = self.failures.split_off(&seq);
            let first = std::mem::replace(&mut self.failures, later)
                .into_values()
                .next();
            if stream_log::on() {
                let at = stream_log::now();
                stream_log::line(format_args!("S\t{:x}\t{seq}\t{}\t{at}", status.array as usize, status.enqueued));
                status.written().store(at, Ordering::Relaxed);
            }
            status
                .entry()
                .store(first.unwrap_or(S_OK), Ordering::Release);
        }
    }
}

// Decode/read outside the physical destination mapping. Limit extra live
// storage to small file-backed page requests, charged to the existing lane
// staging budget. Never cache file or destination contents across requests.
fn stage51_page_stage(request: &Request) -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_STAGE51_PAGE_STAGE").is_some_and(|v|v=="1"))
        && request.options & PAGE_DESTINATION != 0
        && request.options & MEMORY_SOURCE == 0
        && request.destination_size <= 1<<20
        && request.source_size <= 1<<20
        && request.intermediate_size <= 1<<20
}
fn stage52_direct_scatter() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_STAGE52_DIRECT_SCATTER").is_some_and(|v|v=="1"))
}
// Bounded, exact-input cache for the final decode of small staged file
// requests. No file identity or destination mapping is trusted as a proof:
// always read the current input and compare its bytes, even after a hash hit.
// BCPack tables are immutable for the life of the process.
mod stage54_decode_cache {
    use super::*;
    const SHARDS: usize = 8;
    const PER_SHARD: usize = 1 << 20;
    const MAX_PIECE: usize = 128 << 10;
    const MAX_ENTRIES: usize = 64;
    // eligible lookups, hits, missed/busy, inserts, evictions, decoded bytes
    // avoided, lookup ns, and insertion ns.
    static STATS: [AtomicU64; 8] = [const {AtomicU64::new(0)};8];
    #[derive(Clone, Copy, PartialEq, Eq)]
    pub(super) struct Key { hash: [u8;32], bc: u8, len: usize }
    struct Entry { key: Key, source: Vec<u8>, output: Arc<Vec<u8>>, charge: usize }
    #[derive(Default)]
    struct Cache { entries: VecDeque<Entry>, bytes: usize }
    static CACHE: [Mutex<Cache>;SHARDS] = [const {Mutex::new(Cache { entries: VecDeque::new(), bytes:0 })};SHARDS];

    pub(super) fn on() -> bool {
        static ON: OnceLock<bool> = OnceLock::new();
        *ON.get_or_init(|| std::env::var_os("VICTORY_STAGE54_DECODE_CACHE").is_some_and(|v|v=="1"))
    }
    fn eligible(source: usize, len: usize) -> bool {
        source != 0 && len != 0 && source.checked_add(len).is_some_and(|n|n<=MAX_PIECE)
    }
    fn key(bc: u8, source: &[u8], len: usize) -> Key {
        Key { hash: *blake3::hash(source).as_bytes(), bc, len }
    }
    fn shard(key: Key) -> usize { usize::from(key.hash[0]) % SHARDS }
    impl Cache {
        fn get(&mut self, key: Key, source: &[u8]) -> Option<Arc<Vec<u8>>> {
            let at=self.entries.iter().position(|e|e.key==key && e.source.as_slice()==source)?;
            let entry=self.entries.remove(at)?;
            let result=Arc::clone(&entry.output);
            self.entries.push_back(entry);
            Some(result)
        }
        fn insert(&mut self, key: Key, source: &[u8], output: Arc<Vec<u8>>) -> usize {
            if self.entries.iter().any(|e|e.key==key && e.source.as_slice()==source) { return 0; }
            let source=source.to_vec();
            // Count real Vec capacities and a conservative metadata allowance.
            let charge=source.capacity().saturating_add(output.capacity()).saturating_add(128);
            if charge>PER_SHARD { return 0; }
            let mut evicted=0;
            while self.bytes+charge>PER_SHARD || self.entries.len()>=MAX_ENTRIES {
                let Some(old)=self.entries.pop_front() else {break};
                self.bytes-=old.charge;
                evicted+=1;
            }
            self.bytes+=charge;
            self.entries.push_back(Entry{key,source,output,charge});
            evicted
        }
    }
    pub(super) fn lookup(bc: u8, source: &[u8], len: usize) -> Option<(Key,Option<Arc<Vec<u8>>>)> {
        if !on() || !eligible(source.len(),len) {return None;}
        let began=std::time::Instant::now();
        let key=key(bc,source,len);
        let hit=CACHE[shard(key)].try_lock().ok().and_then(|mut c|c.get(key,source));
        STATS[0].fetch_add(1,Ordering::Relaxed);
        STATS[if hit.is_some(){1}else{2}].fetch_add(1,Ordering::Relaxed);
        if let Some(bytes)=&hit {STATS[5].fetch_add(bytes.len() as u64,Ordering::Relaxed);}
        STATS[6].fetch_add(began.elapsed().as_nanos() as u64,Ordering::Relaxed);
        Some((key,hit))
    }
    pub(super) fn remember(key:Key,source:&[u8],output:Arc<Vec<u8>>) {
        let began=std::time::Instant::now();
        if let Ok(mut c)=CACHE[shard(key)].try_lock() {
            let evicted=c.insert(key,source,output);
            STATS[3].fetch_add(1,Ordering::Relaxed);
            STATS[4].fetch_add(evicted as u64,Ordering::Relaxed);
        }
        STATS[7].fetch_add(began.elapsed().as_nanos() as u64,Ordering::Relaxed);
    }
    pub(super) fn log() {
        if !on(){return;}
        let [lookups,hits,misses,inserts,evicted,bytes,lookup_ns,insert_ns]=STATS.each_ref().map(|v|v.load(Ordering::Relaxed));
        tracing::info!(lookups,hits,misses,insert_attempts=inserts,evicted,decoded_mib_avoided=bytes>>20,
            lookup_ms=lookup_ns/1_000_000,insert_ms=insert_ns/1_000_000,
            "stage54 exact staged decode cache (cumulative)");
    }
    #[cfg(test)]
    pub(super) fn hits() -> u64 { STATS[1].load(Ordering::Relaxed) }
    #[cfg(test)]
    #[test]
    fn stage54_decode_cache_exact_input_and_bounded() {
        let mut c=Cache::default();
        let k=key(7,b"source",64);
        let bytes=Arc::new(vec![9;64]);
        c.insert(k,b"source",Arc::clone(&bytes));
        assert_eq!(c.get(k,b"source").unwrap().as_slice(),bytes.as_slice());
        assert!(c.get(k,b"Source").is_none()); // simulated digest collision
        assert!(c.get(key(6,b"source",64),b"source").is_none());
        assert!(c.get(key(7,b"source",65),b"source").is_none());
        for i in 0u16..1000 {
            let source=i.to_le_bytes();
            c.insert(key(7,&source,65536),&source,Arc::new(vec![i as u8;65536]));
            assert!(c.bytes<=PER_SHARD && c.entries.len()<=MAX_ENTRIES);
        }
        assert!(c.get(k,b"source").is_none());
        assert!(!eligible(1<<20,64));
        assert!(eligible(32768,65536));
    }
}

// Page publications, contiguous, scattered, redundant scratch bytes avoided.
static STAGE52_SCATTER: [AtomicU64;4] = [const {AtomicU64::new(0)};4];

// The decoder already owns the finished bytes. For scattered destinations
// do not allocate a second zeroed output buffer and copy into it before
// write_physical. Keep the same page-list recheck, short-output and retry
// semantics as into_destination/into_pages.
fn stage52_publish_pages(request:&Request,len:usize,bytes:&[u8])->Result<(),HRESULT> {
    debug_assert!(request.options & PAGE_DESTINATION != 0 && bytes.len()<=len);
    let offset=(request.page_offset & 0xffff) as usize;
    let list=request.destination.cast();
    let mut pages=page_list(list,offset,len);
    for _ in 0..3 {
        let _span=victory_gpu::timeline::span("streaming: physical destination");
        STAGE52_SCATTER[0].fetch_add(1,Ordering::Relaxed);
        if let Some(mut window)=super::xmem::page_window(&pages,offset,len) {
            window.bytes()[..bytes.len()].copy_from_slice(bytes);
            super::xmem::pages_written(&pages,offset,len);
            STAGE52_SCATTER[1].fetch_add(1,Ordering::Relaxed);
        } else {
            write_scattered(&pages,offset,len,bytes)?;
            STAGE52_SCATTER[2].fetch_add(1,Ordering::Relaxed);
            STAGE52_SCATTER[3].fetch_add(len as u64,Ordering::Relaxed);
        }
        let now=read_list(list,offset,len);
        if now==pages || !super::xmem::pages_known(&now,offset,len) {break;}
        tracing::warn!(list=format_args!("{list:p}"),offset,len,
            first=pages.first(),first_now=now.first(),
            "dstorage: a destination's page list changed during the write; written to its new pages too");
        pages=now;
    }
    Ok(())
}

// Successful staged requests, output bytes, time preparing and publishing,
// longest publication. Counts are cumulative, time is aggregate workers.
static STAGE51_STAGE: [AtomicU64;5]=[const {AtomicU64::new(0)};5];
fn stage51_publish(request:&Request,len:usize,bytes:&[u8],started:std::time::Instant)->Result<(),HRESULT> {
    STAGE51_STAGE[2].fetch_add(started.elapsed().as_nanos() as u64,Ordering::Relaxed);
    let began=std::time::Instant::now();
    let span=victory_gpu::timeline::span("streaming: staged publication");
    // Preserve the original destination length and number of bytes written,
    // including a short zlib output, and re-evaluate changed page lists.
    let result=if stage52_direct_scatter() {
        stage52_publish_pages(request,len,bytes)
    } else {
        into_destination(request,len,|out| {
            out[..bytes.len()].copy_from_slice(bytes);Ok(bytes.len())
        })
    };
    span.end();
    let ns=began.elapsed().as_nanos() as u64;
    STAGE51_STAGE[3].fetch_add(ns,Ordering::Relaxed);
    STAGE51_STAGE[4].fetch_max(ns,Ordering::Relaxed);
    if result.is_ok() {
        STAGE51_STAGE[0].fetch_add(1,Ordering::Relaxed);
        STAGE51_STAGE[1].fetch_add(bytes.len() as u64,Ordering::Relaxed);
    }
    result
}

/// Staging bytes a request holds while it runs: what it buffers between
/// the file and the destination. Raw reads go straight to their
/// destination, memory sources need none (as on the console).
fn staging_bytes(request: &Request) -> u64 {
    let buffered = request.options & (ZLIB | BCPACK | PAGE_DESTINATION) != 0;
    if stage51_page_stage(request) {
        // Input, intermediate (if any), decoded output plus worst-case
        // scatter scratch; the same scheduler still admits a large request alone.
        u64::from(request.source_size)+u64::from(request.intermediate_size)
            +if stage52_direct_scatter() {u64::from(request.destination_size)} else {2*u64::from(request.destination_size)}
    } else if buffered && request.options & MEMORY_SOURCE == 0 {
        u64::from(request.source_size)
    } else {
        0
    }
}

/// Ends a queue: what was not started is dropped, and this waits for the
/// reads already running (they write title memory).
fn close_lane(id: u64) {
    let Some(scheduler) = scheduler() else {
        return;
    };
    let mut lanes = scheduler.lock();
    let Some(lane) = lanes.lanes.get_mut(&id) else {
        return;
    };
    lane.closed = true;
    lane.unsubmitted.clear();
    lane.reads.clear();
    lane.statuses.clear(); // releases their arrays
    while lanes.lanes.get(&id).is_some_and(|l| !l.running.is_empty()) {
        lanes = scheduler
            .finished
            .wait(lanes)
            .unwrap_or_else(|e| e.into_inner());
    }
    lanes.lanes.remove(&id);
    scheduler.finished.notify_all();
}

/// A read request as the title builds it, 0x48 bytes.
#[repr(C)]
#[derive(Clone, Copy)]
struct Request {
    options: u64,
    /// An address, or with `PAGE_DESTINATION` an array of 64 KiB page
    /// numbers.
    destination: *mut c_void,
    /// With `PAGE_DESTINATION`, the low 16 bits are where in the first page
    /// the destination starts.
    page_offset: u64,
    destination_size: u32,
    /// Our file object, or with `MEMORY_SOURCE` an address.
    source: *const c_void,
    offset: u64,
    source_size: u32,
    /// Compressed size between two decompression stages; unused here.
    intermediate_size: u32,
    /// Matched by cancellation; the title leaves it 0.
    tag: u64,
    name: *const c_char,
}

// Request options.
/// Inflate zlib (RFC 1950) data.
const ZLIB: u64 = 1;
/// Bits 1-4: decode BCPack data of this BC format number (0: none).
const BCPACK: u64 = 0xf << 1;
const PAGE_DESTINATION: u64 = 1 << 21;
const MEMORY_SOURCE: u64 = 1 << 22;
// Bits 5-20 select a further transform, bit 23 a source in physical pages;
// The title's packages need neither, so requests with them fail.

const PAGE: usize = 64 * 1024;

enum Command {
    Read(Read),
    Status(Status),
}

/// An enqueued request, and what the trace knows of it.
#[derive(Clone, Copy)]
struct Read {
    request: Request,
    note: Note,
}

/// The streaming trace (`VICTORY_DSTORAGE_TRACE`): 0 or unset: off; 1: a
/// line for every batch, and for every request whose page list, or whose
/// pages' mapping, changed when it should not have, or whose bytes another
/// running request writes too; 2: a line for every request.
fn trace() -> u8 {
    static ON: OnceLock<u8> = OnceLock::new();
    *ON.get_or_init(|| {
        std::env::var("VICTORY_DSTORAGE_TRACE").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(0)
    })
}

/// When a request was enqueued and submitted, and what its page list held
/// then (a hash; 0 without a list). Only filled in for the trace, but for
/// `early`.
#[derive(Clone, Copy, Default)]
struct Note {
    enqueued: Option<std::time::Instant>,
    at_enqueue: u64,
    submitted: Option<std::time::Instant>,
    at_submit: u64,
    /// Started before the title's submit.
    early: bool,
}

impl Note {
    fn enqueued(request: &Request) -> Note {
        match trace() {
            0 if stream_log::on() => Note { enqueued: Some(std::time::Instant::now()), ..Note::default() },
            0 => Note::default(),
            _ => Note {
                enqueued: Some(std::time::Instant::now()),
                at_enqueue: list_hash(request),
                ..Note::default()
            },
        }
    }

    fn submitted(&mut self, request: &Request, early: bool) {
        self.early = early;
        if trace() > 0 || stream_log::on() {
            self.submitted = Some(std::time::Instant::now());
        }
        if trace() > 0 {
            self.at_submit = list_hash(request);
        }
    }
}

/// A hash of the page numbers a request's list holds now; 0 without one.
fn list_hash(request: &Request) -> u64 {
    list_of(request).map_or(0, |pages| {
        // FNV-1a; never 0.
        pages.iter().fold(0xcbf2_9ce4_8422_2325_u64, |h, &p| (h ^ p as u64).wrapping_mul(0x100_0000_01b3)) | 1
    })
}

/// The page numbers a request's list holds now.
fn list_of(request: &Request) -> Option<Vec<usize>> {
    (request.options & PAGE_DESTINATION != 0 && !request.destination.is_null()).then(|| {
        let (offset, len) = Traced::bytes(request);
        read_list(request.destination.cast(), offset, len)
    })
}

/// The trace's line for a batch: how much of it goes to pages, and how many
/// of those lists the title filled in since it enqueued them (its protocol:
/// most of them; a batch started `early` runs on what they held before).
fn trace_batch(queue: u64, commands: &[Command], early: bool) {
    if trace() == 0 {
        return;
    }
    let reads = || {
        commands.iter().filter_map(|c| match c {
            Command::Read(read) => Some(read),
            Command::Status(_) => None,
        })
    };
    let (mut to_pages, mut filled, mut empty) = (0, 0, 0);
    for read in reads().filter(|r| r.request.options & PAGE_DESTINATION != 0) {
        to_pages += 1;
        filled += usize::from(list_hash(&read.request) != read.note.at_enqueue);
        empty += usize::from(list_of(&read.request).is_some_and(|l| l.contains(&0)));
    }
    tracing::info!(
        queue,
        early,
        commands = commands.len(),
        to_pages,
        lists_filled_since_enqueued = filled,
        lists_not_filled = empty,
        oldest_ms = reads().next().and_then(|r| r.note.enqueued).map_or(0, |t| t.elapsed().as_millis() as u64),
        "dstorage trace: a batch"
    );
}

/// The bytes of pages that running requests write, for the trace: by page
/// number, the request and its bytes in the page.
type Writers = HashMap<usize, Vec<(u64, usize, usize)>>;
static WRITERS: Mutex<Option<Writers>> = Mutex::new(None);

/// A running request in the trace.
struct Traced {
    pages: Vec<usize>,
    at_start: u64,
    shown: Vec<(usize, usize)>,
}

impl Traced {
    fn start(job: &Job) -> Option<Traced> {
        if trace() == 0 {
            return None;
        }
        let at_start = list_hash(&job.request);
        let pages = list_of(&job.request).unwrap_or_default();
        let (offset, len) = Traced::bytes(&job.request);
        {
            let mut writers = WRITERS.lock().unwrap_or_else(|e| e.into_inner());
            let writers = writers.get_or_insert_with(Writers::new);
            for (i, &page) in pages.iter().enumerate().filter(|(_, p)| **p != 0) {
                let from = offset.max(i * PAGE) - i * PAGE;
                let to = (offset + len).min((i + 1) * PAGE) - i * PAGE;
                let others = writers.entry(page).or_default();
                for &(other, a, b) in others.iter().filter(|&&(_, a, b)| a < to && from < b) {
                    tracing::warn!(
                        page,
                        from,
                        to,
                        seq = job.seq,
                        other,
                        other_from = a,
                        other_to = b,
                        "dstorage trace: two running requests write the same bytes of a page"
                    );
                }
                others.push((job.seq, from, to));
            }
        }
        let shown = super::xmem::pages_shown(&pages, offset, len);
        Some(Traced { pages, at_start, shown })
    }

    /// Where in its first page a request's destination starts, and its size.
    fn bytes(request: &Request) -> (usize, usize) {
        ((request.page_offset & 0xffff) as usize, request.destination_size as usize)
    }

    fn end(self, job: &Job, result: &Result<(), HRESULT>) {
        let (offset, len) = Traced::bytes(&job.request);
        let at_end = list_hash(&job.request);
        let moved = super::xmem::pages_shown(&self.pages, offset, len) != self.shown;
        {
            let mut writers = WRITERS.lock().unwrap_or_else(|e| e.into_inner());
            let writers = writers.get_or_insert_with(Writers::new);
            for page in &self.pages {
                if let Some(others) = writers.get_mut(page) {
                    others.retain(|w| w.0 != job.seq);
                    if others.is_empty() {
                        writers.remove(page);
                    }
                }
            }
        }
        let note = &job.note;
        // A request of the title's submit: its list is filled in by then,
        // and stays.
        let late = note.at_submit != self.at_start || self.at_start != at_end;
        if trace() < 2 && !late && !moved && !note.early && result.is_ok() {
            return;
        }
        let since = |t: Option<std::time::Instant>| t.map_or(0, |t| t.elapsed().as_millis() as u64);
        tracing::info!(
            seq = job.seq,
            queue = job.lane,
            early = note.early,
            list = format_args!("{:p}", job.request.destination),
            page_offset = job.request.page_offset,
            size = len,
            enqueued_ms_ago = since(note.enqueued),
            submitted_ms_ago = since(note.submitted),
            at_enqueue = format_args!("{:016x}", note.at_enqueue),
            at_submit = format_args!("{:016x}", note.at_submit),
            at_start = format_args!("{:016x}", self.at_start),
            at_end = format_args!("{at_end:016x}"),
            list_changed_late = late,
            mapping_changed = moved,
            first_page = self.pages.first().copied().unwrap_or(0),
            ok = result.is_ok(),
            "dstorage trace: a request"
        );
    }
}

/// A status entry to write, holding a reference on its array.
struct Status {
    array: Array,
    index: u32,
    /// For the log.
    enqueued: u64,
}

impl Drop for Status {
    fn drop(&mut self) {
        release(self.array);
    }
}

impl Status {
    fn entry(&self) -> &AtomicI32 {
        // SAFETY: we hold a reference; the index was checked when enqueued.
        &unsafe { &*self.array }.state.entries[self.index as usize]
    }

    fn written(&self) -> &AtomicU64 {
        // SAFETY: as above.
        &unsafe { &*self.array }.state.written[self.index as usize]
    }
}

extern "system" fn enqueue_request(this: QueueRef, request: *const Request) {
    // SAFETY: the title passes its request (null tolerated).
    let Some(&request) = (unsafe { request.as_ref() }) else {
        return;
    };
    let note = Note::enqueued(&request);
    queue(this, Command::Read(Read { request, note }));
}

extern "system" fn enqueue_status(this: QueueRef, array: Array, index: u32) {
    // SAFETY: the title passes an array we created (null tolerated).
    let Some(entries) = (unsafe { array.as_ref() }).map(|a| &a.state.entries) else {
        return;
    };
    let Some(entry) = entries.get(index as usize) else {
        tracing::warn!(index, "dstorage: status entry out of range");
        return;
    };
    entry.store(E_PENDING, Ordering::Release);
    add_ref_instance(array);
    let enqueued = stream_log::now();
    queue(this, Command::Status(Status { array, index, enqueued }));
}

/// Whether a queue submits itself once half of it is enqueued
/// (`VICTORY_DSTORAGE_HALF=1`), as DirectStorage for the PC does and as ours
/// did. The title's batches (up to 4,095 requests, in queues of 4,159) hold
/// more than half now and then, and it maps the pages they go to and fills
/// in their page lists in its own submit, after it has enqueued them all
/// (the batch's mapping list first, which writes the page lists; then the
/// status entry; then our submit). So 2,079 requests, three or four times a load, ran on lists of
/// page 0, or, worse, of the pages the addresses had shown before: their
/// data went into whatever those pages belonged to by then, and the pages it
/// was for stayed as they were.
fn half_submits() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_DSTORAGE_HALF").is_some_and(|v| v == "1"))
}

/// Adds a command to the queue; blocks while the queue is full. A queue
/// that is full of commands nobody submitted submits itself, since nothing
/// else could make room.
fn queue(this: QueueRef, command: Command) {
    // SAFETY: a queue we created and the title still holds.
    let id = unsafe { &*this }.state.id;
    let Some(scheduler) = scheduler() else {
        return;
    };
    let mut lanes = scheduler.lock();
    loop {
        let Some(lane) = lanes.lanes.get(&id).filter(|l| !l.closed) else {
            return; // closed: dropped (a status releases its array)
        };
        // One slot stays free, as the console's count of empty slots says.
        if lane.entries() + 1 < lane.capacity.max(2) {
            break;
        }
        if !lane.unsubmitted.is_empty() && lane.reads.is_empty() && lane.running.is_empty() {
            tracing::warn!(
                queue = id,
                commands = lane.unsubmitted.len(),
                "dstorage: a queue full of commands that are not submitted submits itself"
            );
            lanes.submit(id, true);
            scheduler.work.notify_all();
            continue;
        }
        lanes = scheduler
            .finished
            .wait(lanes)
            .unwrap_or_else(|e| e.into_inner());
    }
    let Some(lane) = lanes.lanes.get_mut(&id) else {
        return;
    };
    lane.unsubmitted.push(command);
    if half_submits() && lane.unsubmitted.len() >= (lane.capacity / 2).max(1) {
        lanes.submit(id, true);
        scheduler.work.notify_all();
    }
}

/// The title's submit, where its page lists become valid ([`half_submits`]):
/// the pages are mapped just before, also those under addresses without a
/// list (memory only the CPU sees).
extern "system" fn submit(this: QueueRef) {
    let _called = victory_gpu::timeline::span("the title's DirectStorage Submit");
    // SAFETY: as above.
    let id = unsafe { &*this }.state.id;
    let Some(scheduler) = scheduler() else {
        return;
    };
    let mut lanes = scheduler.lock();
    let pending = lanes.lanes.get(&id).map_or(0, |l| l.unsubmitted.len());
    tracing::debug!(commands = pending, "dstorage: submit");
    lanes.submit(id, false);
    scheduler.work.notify_all();
}

/// Ends the queue whatever its reference count: what was not started never
/// completes, and this returns once the reads already running have
/// finished. The title calls this, not `Release`.
extern "system" fn close(this: QueueRef) {
    // SAFETY: as above.
    close_lane(unsafe { &*this }.state.id);
}

/// Reads, inflates and/or unpacks, and writes one request.
fn execute(request: &Request) -> Result<(), HRESULT> {
    let options = request.options;
    let fail = |hr: HRESULT, why: &str| {
        tracing::warn!(
            options = format_args!("{options:#x}"),
            offset = request.offset,
            source_size = request.source_size,
            destination_size = request.destination_size,
            intermediate_size = request.intermediate_size,
            tag = request.tag,
            name = text(request.name),
            hr = format_args!("{:#010x}", hr as u32),
            "dstorage: request failed: {why}"
        );
        hr
    };
    if options & !(ZLIB | BCPACK | PAGE_DESTINATION | MEMORY_SOURCE) != 0 {
        return Err(fail(E_NOTIMPL, "unsupported options"));
    }
    if request.source.is_null() || request.destination.is_null() {
        return Err(fail(E_INVALIDARG, "no source or destination"));
    }
    if same::holds(request) {
        return Ok(());
    }
    let done = execute_inner(request, options, &fail);
    if done.is_ok() {
        same::wrote(request);
    }
    done
}

/// [`execute`] once it is known the request must run.
fn execute_inner(request: &Request, options: u64, fail: &dyn Fn(HRESULT, &str) -> HRESULT) -> Result<(), HRESULT> {
    let bc = ((options & BCPACK) >> 1) as u8;
    let size = request.destination_size as usize;
    if options & (ZLIB | BCPACK) == 0 {
        if request.source_size > request.destination_size {
            return Err(fail(E_INVALIDARG, "source larger than destination"));
        }
        let size = request.source_size as usize;
        if stage51_page_stage(request) {
            let began=std::time::Instant::now();
            let mut bytes=vec![0;size];
            read_into(request,&mut bytes).map_err(|hr|fail(hr,"staged raw read"))?;
            return stage51_publish(request,size,&bytes,began).map_err(|hr|fail(hr,"staged raw publication"));
        }
        return into_destination(request, size, |out| read_into(request, out).map(|()| size))
            .map_err(|hr| fail(hr, "copying"));
    }
    let tables = if bc != 0 {
        match bcpack_tables() {
            Ok(tables) => Some(tables),
            // No table file: the destination gets flat blocks of its kind
            // rather than keeping whatever its pages held.
            Err(_) if neutral::on() => {
                into_destination(request, size, |out| {
                    neutral::fill(bc, out);
                    Ok(out.len())
                })
                .map_err(|hr| fail(hr, "writing neutral blocks"))?;
                neutral::note(size);
                return Ok(());
            }
            Err(hr) => return Err(hr),
        }
    } else {
        None
    };
    let stage_began=stage51_page_stage(request).then(std::time::Instant::now);
    let source = read_source(request).map_err(|hr| fail(hr, "reading the source"))?;
    // The console's order: zlib first, then BCPack.
    let source = if bc != 0 && options & ZLIB != 0 {
        let mut packed = vec![0; request.intermediate_size as usize];
        let n = inflate(&source, &mut packed).map_err(|hr| fail(hr, "zlib"))?;
        packed.truncate(n);
        Cow::Owned(packed)
    } else {
        source
    };
    if bc != 0 {
        sample(bc, size, &source);
    }
    let decode=|out:&mut [u8]| {
        let _span=victory_gpu::timeline::span("streaming: decode output");
        match tables {
            Some(tables) => bcpack::decode(bc,&source,out,tables).map(|()|out.len())
                .map_err(|e|fail(INVALID_DATA,&e.to_string())),
            None => inflate(&source,out).inspect(|&n|short_output(request,n,out.len()))
                .map_err(|hr|fail(hr,"zlib")),
        }
    };
    if let Some(began)=stage_began {
        match stage54_decode_cache::lookup(bc,&source,size) {
            Some((_,Some(decoded))) => {
                if bc==0 {short_output(request,decoded.len(),size);}
                stage51_publish(request,size,&decoded,began)?;
            }
            Some((key,None)) => {
                let mut decoded=vec![0;size];
                let written=decode(&mut decoded)?;
                decoded.truncate(written);
                let decoded=Arc::new(decoded);
                stage54_decode_cache::remember(key,&source,Arc::clone(&decoded));
                stage51_publish(request,size,&decoded,began)?;
            }
            None => {
                let mut decoded=vec![0;size];
                let written=decode(&mut decoded)?;
                stage51_publish(request,size,&decoded[..written],began)?;
            }
        }
    } else {
        into_destination(request,size,decode)?;
    }
    tracing::trace!(
        options = format_args!("{options:#x}"),
        offset = request.offset,
        size,
        "dstorage: request done"
    );
    Ok(())
}

/// `VICTORY_DSTORAGE_SAME=1` (off): a request for a piece read before, into
/// the same destination, whose bytes there still hash to what the read before
/// left, completes at once without reading or inflating anything. The result
/// is byte for byte what the read would write. A title may read a fixed set of
/// pieces again every streaming cycle (44 % of the bytes read in one run,
/// 2026-12-02), most into pages that held them all the while.
///
/// Guards: the same file (its identity of this open: a reused object address
/// or handle never matches, and a file's entries go when it is closed), offset,
/// sizes and options; the same destination
/// (the same address, or the same page numbers and offset in the first); none
/// of those pages stopped being shown at an address since the read before
/// (xmem's let-go counts, kept with this on); no copy of ours on the card
/// that holds it was ever written by shaders or may be written now
/// (`victory_gpu::card_may_have_written`); a destination that one view
/// shows (pages of one run) or an address; and its bytes hashing (BLAKE3) to
/// what the read before left. A piece is hashed from its second read on: a
/// first read is only noted. A line every 10 s: requests and bytes skipped,
/// repeats run anyway (by reason), and the hashing's cost.
mod same {
    use super::*;
    use std::collections::HashMap;
    use std::sync::atomic::AtomicU64;

    pub(super) fn on() -> bool {
        static ON: OnceLock<bool> = OnceLock::new();
        *ON.get_or_init(|| {
            let on = std::env::var_os("VICTORY_DSTORAGE_SAME").is_some_and(|v| v == "1");
            if on {
                super::super::xmem::count_let_go();
                tracing::info!("dstorage: a repeat into a destination that holds what it would get completes at once (VICTORY_DSTORAGE_SAME=1)");
            }
            on
        })
    }

    /// The file's identity ([`File::identity`]), offset, source and
    /// destination sizes, options.
    type Key = (u64, u64, u32, u32, u64);

    /// What a destination held after the read before.
    struct Left {
        /// The address, or the page numbers and the offset in the first.
        to: To,
        /// Let-go counts of its pages then (`xmem::pages_let_go`).
        let_go: (u64, u32),
        /// BLAKE3 of its bytes; `None` until the piece's second read.
        hash: Option<[u8; 32]>,
    }

    #[derive(PartialEq, Eq, Clone)]
    enum To {
        Address(usize),
        Pages(Vec<usize>, usize),
    }

    static LEFT: Mutex<Option<HashMap<Key, Left>>> = Mutex::new(None);
    /// Requests skipped, bytes skipped, repeats run (destination changed,
    /// its pages let go, bytes differ, not one view), hashing nanoseconds,
    /// repeats run as the card may have written there.
    static COUNTS: [AtomicU64; 8] = [const { AtomicU64::new(0) }; 8];

    /// Whether the card may have written the destination in a copy of ours
    /// (`victory_gpu::card_may_have_written`): title memory then need not
    /// hold what the card has, and the read's write would have made the
    /// copy be taken again from title memory.
    fn card_wrote(to: &To, len: usize) -> bool {
        match to {
            To::Address(at) => victory_gpu::card_may_have_written(*at as u64, len as u64),
            To::Pages(pages, offset) => super::super::xmem::shown_at(pages, *offset, len)
                .iter()
                .any(|&(at, bytes)| victory_gpu::card_may_have_written(at as u64, bytes as u64)),
        }
    }

    fn key(r: &Request) -> Key {
        // SAFETY: a file object we created (not a memory source: the
        // callers return before); the title keeps it open until completion.
        let identity = unsafe { &*r.source.cast::<Instance<File>>() }.state.identity;
        key_of(identity, r)
    }

    fn key_of(identity: u64, r: &Request) -> Key {
        (identity, r.offset, r.source_size, r.destination_size, r.options)
    }

    /// The file whose identity is `identity` is closed: its entries go
    /// (another open, even of the same path, has its own identity).
    pub(super) fn closed(identity: u64) {
        if !on() {
            return;
        }
        if let Some(map) = LEFT.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
            map.retain(|k, _| k.0 != identity);
        }
    }

    /// The bytes a request writes.
    fn len(r: &Request) -> usize {
        if r.options & (ZLIB | BCPACK) == 0 { r.source_size as usize } else { r.destination_size as usize }
    }

    fn to(r: &Request) -> Option<To> {
        if r.options & PAGE_DESTINATION == 0 {
            return Some(To::Address(r.destination as usize));
        }
        list_of(r).map(|pages| To::Pages(pages, (r.page_offset & 0xffff) as usize))
    }

    fn let_go(to: &To, len: usize) -> (u64, u32) {
        match to {
            To::Address(at) => {
                let (n, emptied, _) = super::super::xmem::address_let_go(*at, len);
                (n, emptied)
            }
            To::Pages(pages, offset) => super::super::xmem::pages_let_go(pages, *offset, len),
        }
    }

    /// BLAKE3 of the destination's bytes, if one view shows them.
    fn hash(to: &To, len: usize) -> Option<[u8; 32]> {
        let started = std::time::Instant::now();
        let hash = match to {
            // SAFETY: the title's destination of `len` bytes, mapped while
            // the request is its (it reads it only after completion).
            To::Address(at) => Some(*blake3::hash(unsafe { std::slice::from_raw_parts(*at as *const u8, len) }).as_bytes()),
            To::Pages(pages, offset) => {
                super::super::xmem::page_window(pages, *offset, len).map(|mut w| *blake3::hash(w.bytes()).as_bytes())
            }
        };
        COUNTS[6].fetch_add(started.elapsed().as_nanos() as u64, Ordering::Relaxed);
        hash
    }

    /// Whether `r`'s destination holds what it would get: then it is done.
    pub(super) fn holds(r: &Request) -> bool {
        if !on() || r.options & MEMORY_SOURCE != 0 {
            return false;
        }
        let len = len(r);
        let Some(to) = to(r) else { return false };
        let (left_to, left_let_go, left_hash) = {
            let left = LEFT.lock().unwrap_or_else(|e| e.into_inner());
            match left.as_ref().and_then(|m| m.get(&key(r))) {
                Some(l) => (l.to.clone(), l.let_go, l.hash),
                None => return false,
            }
        };
        let why = if left_to != to {
            2
        } else if let_go(&to, len) != left_let_go {
            3
        } else if card_wrote(&to, len) {
            7
        } else if let Some(want) = left_hash {
            match hash(&to, len) {
                Some(now) if now == want => {
                    COUNTS[0].fetch_add(1, Ordering::Relaxed);
                    COUNTS[1].fetch_add(len as u64, Ordering::Relaxed);
                    line();
                    return true;
                }
                Some(_) => 4,
                None => 5,
            }
        } else {
            // Its second read: run, and hashed after.
            return false;
        };
        COUNTS[why].fetch_add(1, Ordering::Relaxed);
        line();
        false
    }

    /// `r` has written its destination.
    pub(super) fn wrote(r: &Request) {
        if !on() || r.options & MEMORY_SOURCE != 0 {
            return;
        }
        let len = len(r);
        let Some(to) = to(r) else { return };
        let k = key(r);
        let seen = LEFT.lock().unwrap_or_else(|e| e.into_inner()).as_ref().is_some_and(|m| m.contains_key(&k));
        // A first read is only noted; from the second its bytes are hashed.
        let hash = if seen { hash(&to, len) } else { None };
        let let_go = let_go(&to, len);
        let mut left = LEFT.lock().unwrap_or_else(|e| e.into_inner());
        let map = left.get_or_insert_with(HashMap::new);
        if map.len() >= 1 << 18 && !map.contains_key(&k) {
            map.retain(|_, l| l.hash.is_some());
            if map.len() >= 1 << 18 {
                map.clear();
            }
        }
        map.insert(k, Left { to, let_go, hash });
    }

    #[cfg(test)]
    pub(super) fn noted(identity: u64) -> usize {
        LEFT.lock().unwrap_or_else(|e| e.into_inner()).as_ref().map_or(0, |m| m.keys().filter(|k| k.0 == identity).count())
    }

    #[cfg(test)]
    pub(super) fn note_for_test(identity: u64, r: &Request) {
        let mut left = LEFT.lock().unwrap_or_else(|e| e.into_inner());
        left.get_or_insert_with(HashMap::new).insert(key_of(identity, r), Left { to: To::Address(r.destination as usize), let_go: (0, 0), hash: None });
    }

    fn line() {
        static SAID: AtomicU64 = AtomicU64::new(0);
        let now = stream_log::now();
        let said = SAID.load(Ordering::Relaxed);
        if now < said + 10_000 || SAID.compare_exchange(said, now, Ordering::Relaxed, Ordering::Relaxed).is_err() {
            return;
        }
        let c = COUNTS.each_ref().map(|n| n.load(Ordering::Relaxed));
        tracing::info!(
            "dstorage: repeats into a destination holding what they would get (VICTORY_DSTORAGE_SAME), since the start: {} completed at once ({} MB not read); run anyway: {} to another destination, {} whose pages were let go, {} the card may have written, {} whose bytes differ, {} not shown by one view; hashing {} ms in all",
            c[0],
            c[1] >> 20,
            c[2],
            c[3],
            c[7],
            c[4],
            c[5],
            c[6] / 1_000_000
        );
    }
}

#[cfg(test)]
mod same_tests {
    use super::*;

    /// A file opened again, at the same object address or not, never matches
    /// what an earlier open noted: each open has its own identity, and a
    /// closed file's entries go.
    #[test]
    fn a_reused_file_object_does_not_match_the_old_file() {
        let path = std::env::temp_dir().join(format!("victory-same-{}.bin", std::process::id()));
        std::fs::write(&path, b"first contents").unwrap();
        let open = || std::fs::File::open(&path).unwrap();
        let name = path.to_string_lossy().to_string();
        let first = file_identity(&name, &open());
        let again = file_identity(&name, &open());
        assert_ne!(first, again, "two opens of one path have two identities");
        let mut out = [0u8; 16];
        let request = Request {
            options: 0,
            destination: out.as_mut_ptr().cast(),
            page_offset: 0,
            destination_size: 16,
            source: std::ptr::null(),
            offset: 0,
            source_size: 14,
            intermediate_size: 0,
            tag: 0,
            name: std::ptr::null(),
        };
        same::note_for_test(first, &request);
        assert_eq!(same::noted(first), 1);
        assert_eq!(same::noted(again), 0, "the later open does not see the earlier one's entry");
        // Closed: its entries go (with the switch on; noted directly here).
        if same::on() {
            same::closed(first);
            assert_eq!(same::noted(first), 0);
        }
        let _ = std::fs::remove_file(&path);
    }
}

/// A zlib request whose stream ended short of its destination: the rest of
/// the destination keeps what it held, and the request reports success. Said
/// for the first 32 (file, offset, bytes), then counted, a line every 10 s
/// while any come. (The title reads some pieces again every streaming cycle
/// though each read succeeds, 2026-12-02: a destination it finds incomplete
/// would be one reason.)
fn short_output(request: &Request, written: usize, len: usize) {
    use std::sync::atomic::AtomicU64;
    if written >= len {
        return;
    }
    static SHORT: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
    static SAID: AtomicU64 = AtomicU64::new(0);
    let n = SHORT[0].fetch_add(1, Ordering::Relaxed) + 1;
    SHORT[1].fetch_add((len - written) as u64, Ordering::Relaxed);
    if n <= 32 {
        tracing::warn!(
            file = format_args!("{:x}", request.source as usize),
            offset = request.offset,
            source_size = request.source_size,
            destination_size = len,
            written,
            "dstorage: a zlib stream ended short of its destination (the rest keeps what it held)"
        );
    }
    let now = stream_log::now();
    let said = SAID.load(Ordering::Relaxed);
    if now >= said + 10_000 && SAID.compare_exchange(said, now, Ordering::Relaxed, Ordering::Relaxed).is_ok() {
        tracing::info!(
            requests = n,
            mb_missing = SHORT[1].load(Ordering::Relaxed) >> 20,
            "dstorage: zlib streams ended short of their destination, since the start"
        );
    }
}

/// Inflates a zlib stream into `out`, returning the bytes written. A stream
/// that ends short of `out` passes: the title's chunks fill it exactly, and
/// nothing says that is required.
fn inflate(source: &[u8], out: &mut [u8]) -> Result<usize, HRESULT> {
    thread_local! {
        static INFLATE: std::cell::RefCell<zlib_rs::Inflate> =
            std::cell::RefCell::new(zlib_rs::Inflate::new(true, 15));
    }
    INFLATE.with_borrow_mut(|state| {
        state.reset(true);
        // `Inflate::decompress` cannot distinguish a valid empty stream from
        // an insufficient buffer when `avail_out == 0`, so use a 1-byte scratch
        // destination and verify `written <= out_len` afterward.
        let out_len = out.len();
        let mut scratch = [0u8; 1];
        let dest = if out_len == 0 { &mut scratch[..] } else { out };
        let (mut in_pos, mut out_pos) = (0usize, 0usize);
        let status = loop {
            match state.decompress(
                &source[in_pos..],
                &mut dest[out_pos..],
                zlib_rs::InflateFlush::NoFlush,
            ) {
                Ok(zlib_rs::Status::StreamEnd) => break Ok(zlib_rs::Status::StreamEnd),
                Ok(zlib_rs::Status::Ok) => {
                    let next_in = state.total_in() as usize;
                    let next_out = state.total_out() as usize;
                    if next_in == in_pos && next_out == out_pos {
                        break Ok(zlib_rs::Status::BufError);
                    }
                    in_pos = next_in;
                    out_pos = next_out;
                }
                other => break other,
            }
        };
        let written = state.total_out() as usize;
        match status {
            Ok(zlib_rs::Status::StreamEnd) if written <= out_len => Ok(written),
            other => {
                tracing::debug!(?other, "dstorage: zlib stream");
                Err(INVALID_DATA)
            }
        }
    })
}

/// `VICTORY_BCPACK_SAMPLES=<folder>` (off by default): the run's first BCPack
/// streams as the title packed them, each saved as `bc<N>-<bytes out>-<n>.bin`
/// in the folder (refused inside a source tree), up to 256 MiB in all. For
/// studying the format's tables on the user's own copy; nothing leaves the PC.
fn sample(bc: u8, size: usize, source: &[u8]) {
    static DIR: OnceLock<Option<std::path::PathBuf>> = OnceLock::new();
    static TAKEN: AtomicU64 = AtomicU64::new(0);
    static COUNT: AtomicU32 = AtomicU32::new(0);
    const LIMIT: u64 = 256 << 20;
    let dir = DIR.get_or_init(|| {
        let dir = std::path::PathBuf::from(std::env::var_os("VICTORY_BCPACK_SAMPLES")?);
        if let Err(e) = victory_core::ensure_outside_repo(&dir) {
            tracing::warn!("dstorage: VICTORY_BCPACK_SAMPLES refused: {e}");
            return None;
        }
        if let Err(e) = std::fs::create_dir_all(&dir) {
            tracing::warn!("dstorage: VICTORY_BCPACK_SAMPLES: {}: {e}", dir.display());
            return None;
        }
        tracing::info!("dstorage: BCPack streams saved to {} (up to 256 MiB)", dir.display());
        Some(dir)
    });
    let Some(dir) = dir else { return };
    let len = source.len() as u64;
    if TAKEN.fetch_add(len, Ordering::Relaxed) + len > LIMIT {
        return;
    }
    let n = COUNT.fetch_add(1, Ordering::Relaxed);
    let path = dir.join(format!("bc{bc}-{size}-{n:06}.bin"));
    if let Err(e) = std::fs::write(&path, source) {
        tracing::debug!("dstorage: {}: {e}", path.display());
    }
}

/// The BCPack format's constant tables, parsed once for the process. If
/// they do not parse every BCPack request is filled with neutral blocks
/// ([`neutral`]), or fails with `VICTORY_BCPACK_NEUTRAL=0`: one warning,
/// then debug.
fn bcpack_tables() -> Result<&'static Tables, HRESULT> {
    static TABLES: OnceLock<Result<Tables, String>> = OnceLock::new();
    static WARNED: AtomicBool = AtomicBool::new(false);
    match TABLES.get_or_init(load_bcpack_tables) {
        Ok(tables) => Ok(tables),
        Err(why) if !WARNED.swap(true, Ordering::Relaxed) => {
            if neutral::on() {
                tracing::warn!(
                    "dstorage: BCPack textures are filled with flat grey blocks: {why}. Keep bcpack-tables.bin beside the title profile, \
                     or load the profile again from the launcher (VICTORY_BCPACK_NEUTRAL=0: such requests fail instead)"
                );
            } else {
                tracing::warn!("dstorage: BCPack requests fail: {why} (more at debug)");
            }
            Err(E_NOTIMPL)
        }
        Err(_) => {
            tracing::debug!("dstorage: BCPack request failed: no tables");
            Err(E_NOTIMPL)
        }
    }
}

/// Without a BCPack table file (`VICTORY_BCPACK_NEUTRAL`, on; `0`: the
/// request fails as before, and its destination keeps whatever its pages
/// held: black, or another texture's bytes), a BCPack request completes
/// with flat blocks of its BC kind: mid grey and opaque for colour (BC1,
/// BC3, BC7), 0.5 for one or two channels (BC4; BC5, a flat normal), 0.5
/// for HDR colour (BC6H). Counted; a line at most once a minute.
mod neutral {
    use std::sync::OnceLock;
    use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

    pub(super) fn on() -> bool {
        static ON: OnceLock<bool> = OnceLock::new();
        *ON.get_or_init(|| std::env::var_os("VICTORY_BCPACK_NEUTRAL").is_none_or(|v| v != "0"))
    }

    /// `bits` bits of `value` at bit `at` of a block (bit 0 = the first
    /// byte's lowest).
    fn put(block: &mut [u8; 16], at: usize, bits: usize, value: u32) {
        for i in 0..bits {
            if (value >> i) & 1 != 0 {
                block[(at + i) / 8] |= 1 << ((at + i) % 8);
            }
        }
    }

    /// One flat block of BC kind `bc`, and its size (8 or 16 bytes).
    pub(super) fn block(bc: u8) -> ([u8; 16], usize) {
        // BC1 colour: both endpoints 565 mid grey (16, 32, 16), every index 0.
        const GREY: [u8; 8] = [0x10, 0x84, 0x10, 0x84, 0, 0, 0, 0];
        // BC4 channel: both endpoints 128, every index 0.
        const HALF: [u8; 8] = [0x80, 0x80, 0, 0, 0, 0, 0, 0];
        let mut b = [0u8; 16];
        match bc {
            1 => {
                b[..8].copy_from_slice(&GREY);
                (b, 8)
            }
            4 => {
                b[..8].copy_from_slice(&HALF);
                (b, 8)
            }
            3 => {
                b[..8].copy_from_slice(&[0xff, 0xff, 0, 0, 0, 0, 0, 0]);
                b[8..].copy_from_slice(&GREY);
                (b, 16)
            }
            5 => {
                b[..8].copy_from_slice(&HALF);
                b[8..].copy_from_slice(&HALF);
                (b, 16)
            }
            6 => {
                // Mode 11 (one region, plain 10-bit endpoints): every
                // channel of both endpoints 462, which comes out as half
                // 0.5 (unsigned). Every index 0.
                put(&mut b, 0, 5, 0b00011);
                for at in [5, 15, 25, 35, 45, 55] {
                    put(&mut b, at, 10, 462);
                }
                (b, 16)
            }
            7 => {
                // Mode 6 (one subset, 7-bit RGBA endpoints and a p-bit each):
                // colour (64 << 1) | 1 = 129, alpha (127 << 1) | 1 = 255. Every index 0.
                put(&mut b, 0, 7, 1 << 6);
                for at in [7, 14, 21, 28, 35, 42] {
                    put(&mut b, at, 7, 64);
                }
                put(&mut b, 49, 7, 127);
                put(&mut b, 56, 7, 127);
                put(&mut b, 63, 1, 1);
                put(&mut b, 64, 1, 1);
                (b, 16)
            }
            _ => (b, 16),
        }
    }

    /// Fills `out` with flat blocks of kind `bc`; a tail shorter than a block is zeroed.
    pub(super) fn fill(bc: u8, out: &mut [u8]) {
        let (b, n) = block(bc);
        let mut chunks = out.chunks_exact_mut(n);
        for chunk in &mut chunks {
            chunk.copy_from_slice(&b[..n]);
        }
        chunks.into_remainder().fill(0);
    }

    static FILLS: AtomicU64 = AtomicU64::new(0);
    static BYTES: AtomicU64 = AtomicU64::new(0);
    /// Seconds since the first fill at the last line, plus one (0: none yet).
    static SAID: AtomicU64 = AtomicU64::new(0);

    /// Counts a filled request; a line at most once a minute.
    pub(super) fn note(bytes: usize) {
        static START: OnceLock<std::time::Instant> = OnceLock::new();
        let n = FILLS.fetch_add(1, Relaxed) + 1;
        let total = BYTES.fetch_add(bytes as u64, Relaxed) + bytes as u64;
        let now = START.get_or_init(std::time::Instant::now).elapsed().as_secs() + 1;
        let said = SAID.load(Relaxed);
        if (said == 0 || now >= said + 60) && SAID.compare_exchange(said, now, Relaxed, Relaxed).is_ok() {
            tracing::warn!(
                requests = n,
                mib = total / (1 << 20),
                "dstorage: BCPack requests filled with flat grey blocks so far (no BCPack table file)"
            );
        }
    }
}

/// The BCPack table file's bytes for the run, or why there are none: given
/// once at start ([`give_bcpack_tables`]), before the title runs.
static GIVEN_TABLES: OnceLock<Result<Vec<u8>, String>> = OnceLock::new();

/// Gives the run its BCPack table file (the format's constants, not part of
/// this repository): the title profile's `bcpack` table or the file
/// `VICTORY_BCPACK_TABLES` names, as the caller found it; or why there is
/// none, said at the first BCPack request. Once, at start.
pub fn give_bcpack_tables(tables: Result<Vec<u8>, String>) {
    match &tables {
        Ok(bytes) => tracing::info!("dstorage: a BCPack table file was given ({} bytes)", bytes.len()),
        Err(why) => tracing::info!("dstorage: {why}"),
    }
    let _ = GIVEN_TABLES.set(tables);
}

/// The tables given at start ([`give_bcpack_tables`]).
#[cfg(not(test))]
fn load_bcpack_tables() -> Result<Tables, String> {
    match GIVEN_TABLES.get() {
        Some(Ok(bytes)) => Tables::parse(bytes).map_err(|e| format!("the BCPack table file does not parse: {e}")),
        Some(Err(why)) => Err(why.clone()),
        None => Err("no BCPack table file was given".into()),
    }
}

/// Tests decode streams made against tables of their own, from this folder.
#[cfg(test)]
static BCPACK_DIR: OnceLock<std::path::PathBuf> = OnceLock::new();

#[cfg(test)]
fn use_bcpack_tables(dir: std::path::PathBuf) {
    let _ = BCPACK_DIR.set(dir);
}

#[cfg(test)]
fn load_bcpack_tables() -> Result<Tables, String> {
    let dir = BCPACK_DIR.get().ok_or("no folder set for the test tables")?;
    let bytes = std::fs::read(dir.join("tables.bin")).map_err(|e| e.to_string())?;
    Tables::parse(&bytes).map_err(|e| e.to_string())
}

/// A compressed request's source: borrowed from memory, or read from the
/// file.
fn read_source(request: &Request) -> Result<Cow<'static, [u8]>, HRESULT> {
    let size = request.source_size as usize;
    if request.options & MEMORY_SOURCE != 0 {
        // SAFETY: the title's source holds `size` bytes until completion.
        let bytes = unsafe { std::slice::from_raw_parts(request.source.cast(), size) };
        return Ok(Cow::Borrowed(bytes));
    }
    let mut bytes = vec![0; size];
    read_into(request, &mut bytes)?;
    Ok(Cow::Owned(bytes))
}

/// Nanoseconds workers spent reading files, for the debug summary.
static READING: AtomicU64 = AtomicU64::new(0);

/// How often a read the host refuses is tried again (about 0.25 s in all).
const READ_RETRIES: u32 = 8;

/// Fills `out` (the source size) from the request's file or memory.
fn read_into(request: &Request, out: &mut [u8]) -> Result<(), HRESULT> {
    if request.options & MEMORY_SOURCE != 0 {
        // SAFETY: the title's source holds `out.len()` bytes until completion.
        out.copy_from_slice(unsafe { std::slice::from_raw_parts(request.source.cast(), out.len()) });
        return Ok(());
    }
    // SAFETY: a file object we created; the title keeps it open.
    let files = &unsafe { &*request.source.cast::<Instance<File>>() }
        .state
        .files;
    let _span=victory_gpu::timeline::span("streaming: file read");
    let started = std::time::Instant::now();
    let (mut done, mut tries) = (0, 0);
    let result = loop {
        if done == out.len() {
            break Ok(());
        }
        let error = match files.read_at(&mut out[done..], request.offset + done as u64) {
            Ok(0) => break Err(END_OF_FILE),
            Ok(n) => {
                done += n;
                continue;
            }
            Err(error) => error,
        };
        // Title memory the GPU side guards again in the moment between our
        // opening it and the kernel's write fails the read (and a busy host
        // can refuse one): opened again and tried again, since the title
        // never learns of a failed read.
        tracing::warn!(
            %error,
            offset = request.offset,
            size = out.len(),
            done,
            tries,
            "dstorage: a read of the file failed"
        );
        if tries == READ_RETRIES {
            break Err(from_win32(&error));
        }
        std::thread::sleep(std::time::Duration::from_millis(1 << tries));
        tries += 1;
        victory_gpu::kernel_will_write(out.as_ptr() as usize + done, out.len() - done);
    };
    READING.fetch_add(started.elapsed().as_nanos() as u64, Ordering::Relaxed);
    result
}

/// Runs `fill` on the destination's first `len` bytes; `fill` returns how
/// many it produced. GPU-visible destinations are host memory like the
/// rest (GPU address = CPU address), so an address is written in place;
/// physical pages are too when they are consecutive pages of one
/// allocation, and otherwise go through a buffer.
fn into_destination(
    request: &Request,
    len: usize,
    mut fill: impl FnMut(&mut [u8]) -> Result<usize, HRESULT>,
) -> Result<(), HRESULT> {
    if request.options & PAGE_DESTINATION == 0 {
        // Raw reads land through the kernel, which does not fault into the
        // GPU side's guard on title buffers; open them first, and until the
        // bytes are there.
        let writing = victory_gpu::kernel_writing(request.destination as usize, len);
        // SAFETY: the title's destination holds `destination_size` bytes, at
        // least `len`, and nothing else writes it until completion.
        let out = unsafe { std::slice::from_raw_parts_mut(request.destination.cast::<u8>(), len) };
        let filled = fill(out).map(drop);
        drop(writing);
        // Again now that the bytes are there: a texture looked at in between
        // was uploaded without them (`xmem::pages_written`).
        if super::xmem::stream_notice() {
            victory_gpu::kernel_will_write(request.destination as usize, len);
        } else {
            victory_gpu::title_memory_written(request.destination as usize, len, false);
        }
        return filled;
    }
    let offset = (request.page_offset & 0xffff) as usize;
    let list = request.destination.cast();
    let mut pages = page_list(list, offset, len);
    // The title sees its destination through the pages its list names: if
    // it names others by the time the data is written, they get it as well.
    // (Said aloud: by the title's protocol a submitted request's list stays
    // as it is.)
    for _ in 0..3 {
        into_pages(&pages, offset, len, &mut fill)?;
        let now = read_list(list, offset, len);
        if now == pages || !super::xmem::pages_known(&now, offset, len) {
            break;
        }
        tracing::warn!(
            list = format_args!("{list:p}"),
            offset,
            len,
            first = pages.first(),
            first_now = now.first(),
            "dstorage: a destination's page list changed during the write; written to its new pages too"
        );
        pages = now;
    }
    Ok(())
}

/// Runs `fill` on `len` bytes of `pages`, from `offset` into the first.
fn into_pages(
    pages: &[usize],
    offset: usize,
    len: usize,
    mut fill: impl FnMut(&mut [u8]) -> Result<usize, HRESULT>,
) -> Result<(), HRESULT> {
    let _span=victory_gpu::timeline::span("streaming: physical destination");
    // Consecutive pages of one allocation (the usual case): written in
    // place through one view.
    if let Some(mut window) = super::xmem::page_window(pages, offset, len) {
        let filled = fill(window.bytes()).map(drop);
        super::xmem::pages_written(pages, offset, len);
        return filled;
    }
    let mut data = vec![0; len];
    let n = fill(&mut data)?;
    write_scattered(pages,offset,len,&data[..n])
}

fn write_scattered(pages:&[usize],offset:usize,len:usize,data:&[u8])->Result<(),HRESULT> {
    let n=data.len();
    // A page the title has just made, or a view the host refuses for a moment (commit
    // or address space short while a load maps many at once), can come right a little
    // later: tried again before the request fails (`VICTORY_DSTORAGE_RETRIES`, default 12,
    // about 1.5 s in all).
    static RETRIES: std::sync::OnceLock<u32> = std::sync::OnceLock::new();
    let retries = *RETRIES.get_or_init(|| {
        std::env::var("VICTORY_DSTORAGE_RETRIES").ok().and_then(|v| v.parse().ok()).unwrap_or(12)
    });
    let mut written = super::xmem::write_physical(pages, offset, data);
    let mut tries = 0;
    while !written && tries < retries {
        std::thread::sleep(std::time::Duration::from_millis((2u64 << tries.min(6)).min(128)));
        tries += 1;
        written = super::xmem::write_physical(pages, offset, data);
    }
    if written {
        super::xmem::pages_written(pages, offset, n);
        if tries > 0 {
            tracing::info!(offset, len, tries, "dstorage: a destination's physical pages written after a retry");
        }
        Ok(())
    } else {
        let known = super::xmem::pages_known(pages, offset, len);
        tracing::warn!(known, last_error = std::io::Error::last_os_error().raw_os_error(), "dstorage: retries used up");
        // Said aloud: the title never reads a request's result
        // (it only polls for completion), so a destination left unwritten
        // is a model or texture that silently holds whatever its pages
        // held before.
        tracing::warn!(
            offset,
            len,
            pages = pages.len(),
            "dstorage: a destination's physical pages could not be written (unknown page or a host failure); its request fails"
        );
        Err(E_INVALIDARG)
    }
}

/// The page numbers `list` holds now, one per 64 KiB of destination.
fn read_list(list: *const usize, offset: usize, len: usize) -> Vec<usize> {
    (0..(offset + len).div_ceil(PAGE))
        // SAFETY: the title passes a page number per 64 KiB of
        // destination, which holds at least `len` bytes from `offset`;
        // it may be writing them.
        .map(|i| unsafe { list.add(i).read_volatile() })
        .collect()
}

/// The request's page numbers. A list is the part of the title's own page
/// table (one number per 64 KiB of its address range) that describes the
/// destination, filled in when the title submits the batch, so it is valid
/// here. It is only ever overwritten: an address the title unmapped keeps
/// the number of the page it had, which the title maps elsewhere soon after,
/// so a number the title owns says nothing about whether it is the right
/// one ([`half_submits`]). Page 0 does (an address never mapped yet): a list
/// with a page the title does not own is read again for a while, up to
/// 1.5 s; what it holds then is used as it is.
fn page_list(list: *const usize, offset: usize, len: usize) -> Vec<usize> {
    let mut pages = read_list(list, offset, len);
    if super::xmem::pages_known(&pages, offset, len) {
        return pages;
    }
    // Timed from here: what took long before was the lock on the page table
    // (which the title's mapping calls hold), not the list.
    let started = std::time::Instant::now();
    let mut known = false;
    while !known && started.elapsed().as_millis() < 1500 {
        std::thread::sleep(std::time::Duration::from_millis(1));
        pages = read_list(list, offset, len);
        known = super::xmem::pages_known(&pages, offset, len);
    }
    tracing::warn!(
        ms = started.elapsed().as_millis() as u64,
        known,
        "dstorage: a destination's page list was not filled in yet"
    );
    pages
}

/// Slots by the 2020 order, which the argument shapes at
/// the title's call sites match (0x18, 0x20, 0x30 and 0x40 are called).
static QUEUE_VTABLE: Methods<12> = Methods([
    missing::<0> as *const (),
    add_ref_instance::<Queue> as *const (),
    release::<Queue> as *const (),
    enqueue_request as *const (), // 0x18
    enqueue_status as *const (),  // 0x20
    missing::<5> as *const (),    // 0x28 (2020: fence signal)
    submit as *const (),          // 0x30
    missing::<7> as *const (),    // 0x38 (2020: cancel by tag)
    close as *const (),           // 0x40
    missing::<9> as *const (),    // 0x48 (2020: error event)
    missing::<10> as *const (),   // 0x50 (2020: error record)
    missing::<11> as *const (),   // 0x58 (2020: queue info)
]);

pub(crate) fn module() -> HleModule {
    HleModule {
        name: "dstorage",
        dlls: &["xcrdapi.dll"],
        exports: vec![hle_export!(DStorageGetFactory)],
    }
}

#[cfg(test)]
mod tests {
    use std::os::windows::ffi::OsStrExt;
    use std::time::{Duration, Instant};

    use super::*;
    use crate::modules::xgameruntime::method;

    fn call<F: Copy>(object: *mut c_void, slot: usize) -> F {
        // SAFETY: every object here starts with the runtime header.
        method(unsafe { &*object.cast::<Object>() }, slot)
    }

    fn factory() -> *mut c_void {
        let mut factory = std::ptr::null_mut();
        assert_eq!(DStorageGetFactory(&FACTORY, &mut factory), S_OK);
        factory
    }

    fn open(path: &std::path::Path) -> *mut c_void {
        let wide: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
        let open: extern "system" fn(*mut c_void, *const u16, *const Guid, Out) -> HRESULT =
            call(factory(), 0x20);
        let mut file = std::ptr::null_mut();
        assert_eq!(
            open(factory(), wide.as_ptr(), std::ptr::null(), &mut file),
            S_OK
        );
        file
    }

    fn status_array(capacity: u32) -> *mut c_void {
        let create: extern "system" fn(
            *mut c_void,
            u32,
            *const c_char,
            *const Guid,
            Out,
        ) -> HRESULT = call(factory(), 0x28);
        let mut array = std::ptr::null_mut();
        let name = c"test".as_ptr();
        assert_eq!(
            create(factory(), capacity, name, std::ptr::null(), &mut array),
            S_OK
        );
        array
    }

    fn new_queue(source_type: u64) -> *mut c_void {
        let create: extern "system" fn(*mut c_void, *const QueueDesc, *const Guid, Out) -> HRESULT =
            call(factory(), 0x50);
        let desc = QueueDesc {
            source_type,
            capacity: 0x80,
            priority: 0,
            name: c"test".as_ptr(),
            unknown: 1,
        };
        let mut queue = std::ptr::null_mut();
        assert_eq!(create(factory(), &desc, std::ptr::null(), &mut queue), S_OK);
        queue
    }

    fn request(
        options: u64,
        destination: *mut c_void,
        destination_size: usize,
        source: *const c_void,
        offset: u64,
        source_size: usize,
    ) -> Request {
        Request {
            options,
            destination,
            page_offset: 0,
            destination_size: destination_size as u32,
            source,
            offset,
            source_size: source_size as u32,
            intermediate_size: 0,
            tag: 0,
            name: std::ptr::null(),
        }
    }

    fn enqueue(queue: *mut c_void, request: &Request) {
        let f: extern "system" fn(*mut c_void, *const Request) = call(queue, 0x18);
        f(queue, request);
    }

    fn enqueue_status(queue: *mut c_void, array: *mut c_void, index: u32) {
        let f: extern "system" fn(*mut c_void, *mut c_void, u32) = call(queue, 0x20);
        f(queue, array, index);
    }

    fn void(object: *mut c_void, slot: usize) {
        let f: extern "system" fn(*mut c_void) = call(object, slot);
        f(object);
    }

    fn result(array: *mut c_void, index: u32) -> HRESULT {
        let f: extern "system" fn(*mut c_void, u32) -> HRESULT = call(array, 0x20);
        f(array, index)
    }

    /// Polls as the title does, then returns the entry's result.
    fn wait(array: *mut c_void, index: u32) -> HRESULT {
        let done: extern "system" fn(*mut c_void, u32) -> bool = call(array, 0x18);
        let start = Instant::now();
        while !done(array, index) {
            assert!(start.elapsed() < Duration::from_secs(10), "never completed");
            std::thread::sleep(Duration::from_millis(1));
        }
        result(array, index)
    }

    fn file_with(bytes: &[u8]) -> (tempfile::TempDir, *mut c_void) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("data.bin");
        std::fs::write(&path, bytes).unwrap();
        let file = open(&path);
        (dir, file)
    }

    fn pattern(n: usize) -> Vec<u8> {
        (0..n).map(|i| (i * 7 + i / 251) as u8).collect()
    }

    #[test]
    fn request_layout_is_the_titles() {
        assert_eq!(size_of::<Request>(), 0x48);
        assert_eq!(std::mem::offset_of!(Request, destination_size), 0x18);
        assert_eq!(std::mem::offset_of!(Request, source), 0x20);
        assert_eq!(std::mem::offset_of!(Request, source_size), 0x30);
        assert_eq!(std::mem::offset_of!(Request, name), 0x40);
        assert_eq!(std::mem::offset_of!(QueueDesc, unknown), 0x18);
    }

    fn compress_zlib(plain: &[u8]) -> Vec<u8> {
        let mut buf = vec![0u8; zlib_rs::compress_bound(plain.len())];
        let (packed, rc) =
            zlib_rs::compress_slice(&mut buf, plain, zlib_rs::DeflateConfig::new(6));
        assert_eq!(rc, zlib_rs::ReturnCode::Ok);
        packed.to_vec()
    }

    #[test]
    fn raw_and_zlib_reads_from_a_file() {
        let plain = pattern(300_000);
        let packed = compress_zlib(&plain);
        let mut contents = plain.clone();
        contents.extend_from_slice(&packed);
        let (_dir, file) = file_with(&contents);
        let (queue, array) = (new_queue(0), status_array(1));

        let mut raw = vec![0u8; 1000];
        let mut inflated = vec![0u8; plain.len()];
        let at = |b: &mut Vec<u8>| b.as_mut_ptr().cast();
        enqueue(queue, &request(0, at(&mut raw), 1000, file, 5000, 1000));
        let offset = plain.len() as u64;
        let zlib = request(
            ZLIB,
            at(&mut inflated),
            plain.len(),
            file,
            offset,
            packed.len(),
        );
        enqueue(queue, &zlib);
        enqueue_status(queue, array, 0);
        assert_eq!(result(array, 0), E_PENDING, "pending until done");
        void(queue, 0x30);
        assert_eq!(wait(array, 0), S_OK);
        assert_eq!(raw, plain[5000..6000]);
        assert_eq!(inflated, plain);
        void(queue, 0x40);
    }

    #[test]
    fn memory_sources_inflate_too() {
        let plain = pattern(70_000);
        let packed = compress_zlib(&plain);
        let (queue, array) = (new_queue(1), status_array(1));
        let mut out = vec![0u8; plain.len()];
        let options = ZLIB | MEMORY_SOURCE;
        let r = request(
            options,
            out.as_mut_ptr().cast(),
            out.len(),
            packed.as_ptr().cast(),
            0,
            packed.len(),
        );
        enqueue(queue, &r);
        enqueue_status(queue, array, 0);
        void(queue, 0x30);
        assert_eq!(wait(array, 0), S_OK);
        assert_eq!(out, plain);
    }

    #[test]
    fn statuses_complete_in_order_with_the_first_failure() {
        let contents = pattern(4096);
        let (_dir, file) = file_with(&contents);
        let (queue, array) = (new_queue(0), status_array(3));
        // Requests in flight together run in any order, so none of them
        // shares a destination (failed ones leave theirs undefined).
        let mut buffers = [[0u8; 16]; 5];
        let [failed, failed_too, out, other, bcpack] = buffers.each_mut().map(|b| b.as_mut_ptr().cast());

        // Segment 0: a read past the end, then a bad stream; the first wins.
        enqueue(queue, &request(0, failed, 16, file, 4090, 16));
        enqueue(queue, &request(ZLIB, failed_too, 16, file, 0, 16));
        enqueue_status(queue, array, 0);
        // Segment 1: two reads.
        enqueue(queue, &request(0, other, 16, file, 0, 16));
        enqueue(queue, &request(0, out, 16, file, 100, 16));
        enqueue_status(queue, array, 1);
        void(queue, 0x30);
        // Segment 2: a BCPack request (BC7) whose stream is empty fails.
        with_test_tables();
        enqueue(queue, &request(7 << 1, bcpack, 16, file, 0, 0));
        enqueue_status(queue, array, 2);
        void(queue, 0x30);

        assert_eq!(wait(array, 2), INVALID_DATA);
        assert_eq!(result(array, 0), END_OF_FILE);
        assert_eq!(result(array, 1), S_OK);
        assert_eq!(buffers[2], contents[100..116]);
        assert_eq!(buffers[3], contents[..16]);
    }

    #[test]
    fn half_a_queue_waits_for_the_submit() {
        use crate::modules::xmem;
        // Two pages the title owns: the one its list still names from
        // earlier, and the one it maps for this batch when it submits.
        let mut pages = [0usize; 2];
        let mut n = 2;
        assert_eq!(xmem::XMemAllocatePhysicalPages(0, &mut n, pages.as_mut_ptr()), 1);
        let [stale, right] = pages;
        let plain = pattern(64);
        let mut list = [stale];
        let (queue, array) = (new_queue(1), status_array(1));
        // More than half of the queue's 128.
        for i in 0..100 {
            let mut r = request(
                PAGE_DESTINATION | MEMORY_SOURCE,
                list.as_mut_ptr().cast(),
                plain.len(),
                plain.as_ptr().cast(),
                0,
                plain.len(),
            );
            r.page_offset = i * 64;
            enqueue(queue, &r);
        }
        std::thread::sleep(Duration::from_millis(50));
        // SAFETY: our own list, which a worker may be reading.
        unsafe { std::ptr::write_volatile(list.as_mut_ptr(), right) };
        enqueue_status(queue, array, 0);
        void(queue, 0x30);
        assert_eq!(wait(array, 0), S_OK);
        let bytes = |page: usize| -> Vec<u8> {
            xmem::page_window(&[page], 0, 6400).unwrap().bytes().to_vec()
        };
        assert!(bytes(stale) == [0; 6400], "written to the page the list named before");
        assert!(bytes(right) == plain.repeat(100), "not written to the page the list names");
    }

    #[test]
    fn a_full_queue_submits_itself() {
        let (_dir, file) = file_with(&pattern(64));
        let create: extern "system" fn(*mut c_void, *const QueueDesc, *const Guid, Out) -> HRESULT =
            call(factory(), 0x50);
        let desc = QueueDesc {
            source_type: 0,
            capacity: 4,
            priority: 1,
            name: c"small".as_ptr(),
            unknown: 1,
        };
        let mut queue = std::ptr::null_mut();
        assert_eq!(create(factory(), &desc, std::ptr::null(), &mut queue), S_OK);
        let array = status_array(1);
        let mut outs = [[0u8; 16]; 4];
        for out in &mut outs[..2] {
            enqueue(queue, &request(0, out.as_mut_ptr().cast(), 16, file, 8, 16));
        }
        enqueue_status(queue, array, 0);
        std::thread::sleep(Duration::from_millis(20));
        assert_eq!(result(array, 0), E_PENDING, "three of four: not submitted");
        // One more than fits: would wait for good.
        for out in &mut outs[2..] {
            enqueue(queue, &request(0, out.as_mut_ptr().cast(), 16, file, 8, 16));
        }
        assert_eq!(wait(array, 0), S_OK);
        void(queue, 0x40);
        assert!(outs[..2].iter().all(|out| out[..] == pattern(64)[8..24]));
    }

    #[test]
    fn a_list_that_changes_during_the_write_has_its_new_pages_written() {
        use crate::modules::xmem;
        let mut pages = [0usize; 4];
        let mut n = 4;
        assert_eq!(xmem::XMemAllocatePhysicalPages(0, &mut n, pages.as_mut_ptr()), 1);
        // In place (consecutive pages) and through a buffer.
        for old in [[pages[0], pages[1]], [pages[1], pages[0]]] {
            let new = [pages[3], pages[2]];
            let mut list = old;
            let at = list.as_mut_ptr();
            let len = PAGE + 100;
            let r = request(PAGE_DESTINATION, at.cast(), len, std::ptr::null(), 0, len);
            let mut runs = 0;
            let written = into_destination(&r, len, |out| {
                runs += 1;
                out.fill(0xa5);
                // SAFETY: our own list.
                unsafe { at.cast::<[usize; 2]>().write_volatile(new) };
                Ok(out.len())
            });
            assert_eq!((written, runs), (Ok(()), 2));
            assert!(xmem::page_window(&new[..1], 0, PAGE).unwrap().bytes().iter().all(|&b| b == 0xa5));
            assert!(xmem::page_window(&new[1..], 0, 100).unwrap().bytes().iter().all(|&b| b == 0xa5));
            for page in new {
                xmem::page_window(&[page], 0, PAGE).unwrap().bytes().fill(0);
            }
        }
    }

    #[test]
    fn a_read_into_memory_guarded_for_a_moment_is_tried_again() {
        use windows_sys::Win32::System::Memory::{
            MEM_COMMIT, MEM_RESERVE, PAGE_READWRITE, PAGE_READONLY, VirtualAlloc, VirtualProtect,
        };
        let plain = pattern(3 * 4096);
        let (_dir, file) = file_with(&plain);
        // SAFETY: a fresh allocation; its middle page is read-only until the
        // thread opens it, as a guard of the GPU side's would be.
        let at = unsafe {
            VirtualAlloc(std::ptr::null(), plain.len(), MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE)
        } as usize;
        assert_ne!(at, 0);
        let protect = move |to| {
            let mut old = 0;
            // SAFETY: as above.
            unsafe { VirtualProtect((at + 4096) as *const _, 4096, to, &mut old) }
        };
        assert_ne!(protect(PAGE_READONLY), 0);
        let opener = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(20));
            protect(PAGE_READWRITE)
        });
        let r = request(0, at as *mut c_void, plain.len(), file, 0, plain.len());
        assert_eq!(execute(&r), Ok(()));
        assert_ne!(opener.join().unwrap(), 0);
        // SAFETY: as above, all of it readable.
        assert_eq!(unsafe { std::slice::from_raw_parts(at as *const u8, plain.len()) }, plain);
    }

    /// What ways of reading a file give, at `VICTORY_BENCH_FILE` (a file of
    /// the title's, only read): 24 threads, requests of 48 KiB at random,
    /// first from places nobody read lately, then the same once more.
    /// `VICTORY_BENCH_FILE=... cargo test --release -p victory-hle --lib
    /// read_bench -- --ignored --nocapture`
    #[test]
    #[ignore = "a benchmark"]
    fn read_bench() {
        const THREADS: usize = 24;
        const SIZE: usize = 48 << 10;
        const READS: usize = 12_000;
        let path = std::env::var("VICTORY_BENCH_FILE").expect("VICTORY_BENCH_FILE");
        let len = std::fs::metadata(&path).unwrap().len();
        let mut seed = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos() as u64 | 1;
        let mut random = move || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        for round in 0..2 {
            for mode in [Io::One, Io::Handles, Io::Overlapped, Io::Direct] {
                let file = Files::open_for_test(&path, mode);
                let at: Vec<u64> = (0..READS).map(|_| (random() % (len - SIZE as u64)) & !15).collect();
                for pass in ["cold", "again"] {
                    let next = std::sync::atomic::AtomicUsize::new(0);
                    let busy = AtomicU64::new(0);
                    let start = Instant::now();
                    std::thread::scope(|s| {
                        for _ in 0..THREADS {
                            s.spawn(|| {
                                let mut out = vec![0u8; SIZE];
                                while let Some(&at) = at.get(next.fetch_add(1, Ordering::Relaxed)) {
                                    let began = Instant::now();
                                    let mut done = 0;
                                    while done < SIZE {
                                        done += file.read_at(&mut out[done..], at + done as u64).unwrap();
                                    }
                                    busy.fetch_add(began.elapsed().as_micros() as u64, Ordering::Relaxed);
                                }
                            });
                        }
                    });
                    let took = start.elapsed().as_secs_f64();
                    println!(
                        "{round} {mode:?} {pass}: {:.0} MB/s, {:.2} ms a read",
                        (READS * SIZE) as f64 / took / 1e6,
                        busy.load(Ordering::Relaxed) as f64 / READS as f64 / 1e3
                    );
                }
            }
        }
    }

    /// Every way of reading a file gives its bytes, also past its end.
    #[test]
    fn every_way_of_reading_gives_the_same_bytes() {
        let plain = pattern(300_001);
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("data.bin");
        std::fs::write(&path, &plain).unwrap();
        for mode in [Io::One, Io::Handles, Io::Overlapped, Io::Direct] {
            let file = Files::open_for_test(path.to_str().unwrap(), mode);
            for (at, len) in [(0, 4096), (1, 100), (4095, 2), (8192, 200_000), (12_345, 250_000), (299_990, 11), (300_000, 1)] {
                let mut out = vec![0u8; len];
                let mut done = 0;
                while done < len {
                    let n = file.read_at(&mut out[done..], (at + done) as u64).unwrap();
                    assert_ne!(n, 0, "{mode:?} {at} {len}");
                    done += n;
                }
                assert!(out == plain[at..at + len], "{mode:?} {at} {len}");
            }
            let mut out = [0u8; 16];
            assert_eq!(file.read_at(&mut out, 299_999).unwrap(), 2, "{mode:?}");
            assert_eq!(file.read_at(&mut out, 300_001).unwrap(), 0, "{mode:?}");
            assert_eq!(file.read_at(&mut out, 400_000).unwrap(), 0, "{mode:?}");
        }
    }

    /// Lanes without workers: what `start` picks, and when statuses land.
    fn lanes(staging: u64) -> Lanes {
        Lanes {
            lanes: HashMap::new(),
            next_id: 0,
            next_seq: 0,
            staged: 0,
            staging,
            starved: false,
            clock: [0; 3],
            now: 0,
            lane_now: [0; 3],
            done: Default::default(),
            refused: 0,
            bcpack: Default::default(),
            since: None,
        }
    }

    fn read(lanes: &mut Lanes, id: u64, options: u64, size: u32) {
        let mut r = request(options, std::ptr::null_mut(), 0, std::ptr::null(), 0, 0);
        (r.destination_size, r.source_size) = (size, size);
        let lane = lanes.lanes.get_mut(&id).unwrap();
        let note = Note::default();
        lane.unsubmitted.push(Command::Read(Read { request: r, note }));
    }

    #[test]
    fn priorities_share_by_bytes_about_tenfold() {
        let mut l = lanes(STAGING);
        l.lanes.insert(0, Lane::new(0, 4096));
        l.lanes.insert(1, Lane::new(1, 4096));
        l.lanes.insert(2, Lane::new(2, 4096)); // real-time: as high
        for _ in 0..400 {
            for id in 0..3 {
                read(&mut l, id, 0, 4096);
            }
        }
        (0..3).for_each(|id| l.submit(id, false));
        let mut started = [0u32; 3];
        for _ in 0..330 {
            let job = l.start().unwrap();
            started[job.lane as usize] += 1;
            l.finish(&job, Ok(()));
        }
        // Normal gets about a tenth of what high and real-time get together.
        assert_eq!(started[1] + started[2], 300, "{started:?}");
        assert_eq!(started[0], 30, "{started:?}");
        assert!(started[1].abs_diff(started[2]) <= 1, "{started:?}");
    }

    #[test]
    fn staging_bounds_compressed_bytes_in_flight() {
        let mut l = lanes(100);
        l.lanes.insert(0, Lane::new(0, 64));
        read(&mut l, 0, ZLIB, 60);
        read(&mut l, 0, ZLIB, 60);
        read(&mut l, 0, 0, 1000); // raw: straight to its destination
        l.submit(0, false);
        let first = l.start().unwrap();
        assert!(l.start().is_none(), "60 + 60 > 100");
        l.finish(&first, Ok(()));
        let second = l.start().unwrap();
        let raw = l.start().unwrap();
        assert_eq!((second.staging, raw.staging), (60, 0));
        // Alone, a request larger than the buffer still runs.
        read(&mut l, 0, ZLIB, 500);
        l.submit(0, false);
        assert!(l.start().is_none());
        l.finish(&second, Ok(()));
        assert!(l.start().is_some());
    }

    #[test]
    fn a_status_waits_for_every_earlier_read() {
        let mut l = lanes(STAGING);
        l.lanes.insert(0, Lane::new(0, 64));
        let array = status_array(2).cast::<Instance<StatusArray>>();
        let status = |index| {
            add_ref_instance(array);
            Command::Status(Status { array, index, enqueued: 0 })
        };
        read(&mut l, 0, 0, 16);
        read(&mut l, 0, 0, 16);
        l.lanes.get_mut(&0).unwrap().unsubmitted.push(status(0));
        read(&mut l, 0, 0, 16);
        l.lanes.get_mut(&0).unwrap().unsubmitted.push(status(1));
        // SAFETY: an array we created.
        for entry in unsafe { &(*array).state.entries }.iter() {
            entry.store(E_PENDING, Ordering::Release);
        }
        l.submit(0, false);
        let jobs: Vec<Job> = (0..3).map(|_| l.start().unwrap()).collect();
        // The last read and the first finish; the second then fails.
        l.finish(&jobs[2], Ok(()));
        l.finish(&jobs[0], Ok(()));
        let results = || (result(array.cast(), 0), result(array.cast(), 1));
        assert_eq!(results(), (E_PENDING, E_PENDING));
        l.finish(&jobs[1], Err(INVALID_DATA));
        assert_eq!(results(), (INVALID_DATA, S_OK));
    }

    #[test]
    fn zlib_then_bcpack() {
        with_test_tables();
        let packed = compress_zlib(&BC4_STREAM);
        let (_dir, file) = file_with(&packed);
        let (queue, array) = (new_queue(0), status_array(1));
        let mut out = [0u8; 16];
        let options = ZLIB | 4 << 1;
        let mut r = request(options, out.as_mut_ptr().cast(), 16, file, 0, packed.len());
        r.intermediate_size = BC4_STREAM.len() as u32;
        enqueue(queue, &r);
        enqueue_status(queue, array, 0);
        void(queue, 0x30);
        assert_eq!(wait(array, 0), S_OK);
        assert_eq!(out, bc4_blocks());
    }

    /// BCPack tables we made (uniform models; BC4 index pairs: low 3 bits,
    /// next 3 bits), in a folder kept for the test process.
    fn with_test_tables() {
        static DIR: OnceLock<()> = OnceLock::new();
        DIR.get_or_init(|| {
            let mut t = Vec::new();
            for m in 0..128 {
                let g = m / 16;
                for b in 0..9 {
                    let f: u16 = if b < g + 2 { 1 << (15 - g) } else { 0 };
                    t.extend_from_slice(&f.to_le_bytes());
                }
            }
            t.extend([0; 256 + 64 + 256]);
            t.extend((0..64u8).map(|v| (v & 7) | (v >> 3) << 4));
            t.resize(bcpack::TABLES_SIZE, 0);
            let dir = tempfile::tempdir().unwrap().keep();
            std::fs::write(dir.join("tables.bin"), t).unwrap();
            use_bcpack_tables(dir);
        });
    }

    /// Two BC4 blocks from the format's test encoder: endpoints 10, -3 with
    /// indices p -> p & 7, then the same block plus 1 everywhere.
    const BC4_STREAM: [u8; 88] = [
        0, 0, 0, 0, 0, 0, 0, 0, 5, 5, 5, 5, 4, 4, 4, 4, 1, 1, 1, 1, 0x10, 0x10, 0x10, 0x10, 2, 1,
        0, 0, 0, 0, 0, 0, 0, 0, 0x14, 5, 0x20, 0x68, 0xb0, 0xf8, 3, 3, 2, 2, 0x24, 0x24, 0x24,
        0x24, 2, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 4, 4, 4, 4, 0x10, 0x10, 0x10, 0x10, 0, 0, 0, 0,
        0x20, 0x68, 0xb0, 0xf8, 0x24, 0x24, 0x24, 0x24, 0, 0, 0, 0, 0, 0, 0, 0,
    ];

    /// What `BC4_STREAM` unpacks to.
    fn bc4_blocks() -> [u8; 16] {
        let code = [0u64, 2, 3, 4, 5, 6, 7, 1];
        let block = |e0: u64, e1: u64, add: usize| {
            let bits = (0..16).fold(0, |a, p| a | code[(p + add) & 7] << (16 + 3 * p));
            (e0 | e1 << 8 | bits).to_le_bytes()
        };
        let mut out = [0; 16];
        out[..8].copy_from_slice(&block(138, 125, 0));
        out[8..].copy_from_slice(&block(139, 126, 1));
        out
    }

    #[test]
    fn bcpack_requests_unpack_into_the_destination() {
        with_test_tables();
        let mut contents = pattern(100);
        contents.extend_from_slice(&BC4_STREAM);
        let (_dir, file) = file_with(&contents);
        let (queue, array) = (new_queue(0), status_array(1));
        let mut out = [0u8; 16];
        enqueue(queue, &request(4 << 1, out.as_mut_ptr().cast(), 16, file, 100, 88));
        enqueue_status(queue, array, 0);
        void(queue, 0x30);
        assert_eq!(wait(array, 0), S_OK);
        assert_eq!(out, bc4_blocks());
    }

    #[test]
    fn a_closed_queue_completes_nothing() {
        let (_dir, file) = file_with(&pattern(64));
        let (queue, array) = (new_queue(0), status_array(1));
        let mut out = [0u8; 16];
        enqueue(queue, &request(0, out.as_mut_ptr().cast(), 16, file, 0, 16));
        enqueue_status(queue, array, 0);
        void(queue, 0x40);
        void(queue, 0x30);
        std::thread::sleep(Duration::from_millis(50));
        assert_eq!(result(array, 0), E_PENDING);
        assert_eq!(out, [0; 16]);
    }

    #[test]
    fn physical_page_destinations() {
        use crate::modules::xmem;
        let mut pages = [0usize; 2];
        let mut n = 2;
        assert_eq!(
            xmem::XMemAllocatePhysicalPages(0, &mut n, pages.as_mut_ptr()),
            1
        );
        // Where the title would see them: a reservation of 64 KiB pages.
        let mapped = xmem::XMemVirtualAlloc(
            std::ptr::null_mut(),
            2 * PAGE,
            0x2000 | 0x2040_0000, // reserve, 64 KiB pages
            0,
            0x04,
        );
        assert!(!mapped.is_null());
        assert_eq!(
            xmem::XMemMapPhysicalPages(mapped, 2, pages.as_ptr()),
            mapped
        );

        let plain = pattern(100);
        let (queue, array) = (new_queue(1), status_array(1));
        let mut r = request(
            PAGE_DESTINATION | MEMORY_SOURCE,
            pages.as_mut_ptr().cast(),
            plain.len(),
            plain.as_ptr().cast(),
            0,
            plain.len(),
        );
        r.page_offset = (PAGE - 40) as u64; // across the page boundary
        enqueue(queue, &r);
        enqueue_status(queue, array, 0);
        void(queue, 0x30);
        assert_eq!(wait(array, 0), S_OK);
        // SAFETY: both pages are mapped read-write.
        let seen = unsafe { std::slice::from_raw_parts(mapped.cast::<u8>().add(PAGE - 40), 100) };
        assert_eq!(seen, plain);
    }
    #[test]
    fn zlib_into_pages_in_place_and_across_allocations() {
        use crate::modules::xmem;
        let allocate = |n: usize| {
            let (mut pages, mut given) = (vec![0usize; n], n);
            assert_eq!(
                xmem::XMemAllocatePhysicalPages(0, &mut given, pages.as_mut_ptr()),
                1
            );
            pages
        };
        let (a, b) = (allocate(3), allocate(1));
        let plain = pattern(2 * PAGE + 100);
        let packed = compress_zlib(&plain);
        // One allocation's pages in order (one window), then pages of two
        // (through a buffer), both from 50 bytes into the first.
        let mut destinations = [a.clone(), vec![a[0], a[1], b[0]]];
        let (queue, array) = (new_queue(1), status_array(1));
        for pages in &mut destinations {
            let mut r = request(
                ZLIB | PAGE_DESTINATION | MEMORY_SOURCE,
                pages.as_mut_ptr().cast(),
                plain.len(),
                packed.as_ptr().cast(),
                0,
                packed.len(),
            );
            r.page_offset = 50;
            enqueue(queue, &r);
        }
        enqueue_status(queue, array, 0);
        void(queue, 0x30);
        assert_eq!(wait(array, 0), S_OK);
        for pages in &destinations {
            let mapped = xmem::XMemVirtualAlloc(
                std::ptr::null_mut(),
                3 * PAGE,
                0x2000 | 0x2040_0000, // reserve, 64 KiB pages
                0,
                0x04,
            );
            assert!(!mapped.is_null());
            assert_eq!(
                xmem::XMemMapPhysicalPages(mapped, 3, pages.as_ptr()),
                mapped
            );
            // SAFETY: all three pages are mapped read-write.
            let seen = unsafe { std::slice::from_raw_parts(mapped.cast::<u8>(), 3 * PAGE) };
            assert!(seen[..50].iter().all(|&b| b == 0));
            assert_eq!(seen[50..50 + plain.len()], plain);
            assert_eq!(
                xmem::XMemMapPhysicalPages(mapped, 3, std::ptr::null()),
                mapped
            );
        }
        assert_eq!(xmem::XMemFreePhysicalPages(3, a.as_ptr()), 1);
        assert_eq!(xmem::XMemFreePhysicalPages(1, b.as_ptr()), 1);
    }

    #[test]
    fn stage51_file_pages_raw_and_zlib() {
        use crate::modules::xmem;
        let allocate=|n:usize| {
            let mut pages=vec![0usize;n];let mut count=n;
            assert_eq!(xmem::XMemAllocatePhysicalPages(0,&mut count,pages.as_mut_ptr()),1);
            pages
        };
        let a=allocate(3);let b=allocate(1);
        let plain=pattern(2*PAGE+100);let packed=compress_zlib(&plain);
        let raw:Vec<u8>=plain.iter().map(|b|b^0x55).collect();
        let mut file_bytes=raw.clone();file_bytes.extend_from_slice(&packed);
        let (_dir,file)=file_with(&file_bytes);
        let mut lists=[a.clone(),vec![a[0],a[1],b[0]]];
        for pages in &mut lists {
            for (options,offset,source_size) in [(PAGE_DESTINATION,0,plain.len()),(PAGE_DESTINATION|ZLIB,plain.len() as u64,packed.len())] {
                let expected=if options&ZLIB!=0 {&plain} else {&raw};
                // Zlib is deliberately ten bytes short: leave the tail intact.
                let dest_len=plain.len()+if options&ZLIB!=0 {10}else{0};
                let mut r=request(options,pages.as_mut_ptr().cast(),dest_len,file,offset,source_size);
                r.page_offset=50;
                assert_eq!(execute(&r),Ok(()));
                let mapped=xmem::XMemVirtualAlloc(std::ptr::null_mut(),3*PAGE,0x2000|0x2040_0000,0,0x04);
                assert!(!mapped.is_null());
                assert_eq!(xmem::XMemMapPhysicalPages(mapped,3,pages.as_ptr()),mapped);
                let seen=unsafe {std::slice::from_raw_parts(mapped.cast::<u8>(),3*PAGE)};
                assert_eq!(&seen[50..50+plain.len()],expected.as_slice());
                assert!(seen[..50].iter().all(|&b|b==0));
                assert!(seen[50+plain.len()..].iter().all(|&b|b==0));
                assert_eq!(xmem::XMemMapPhysicalPages(mapped,3,std::ptr::null()),mapped);
            }
        }
        assert_eq!(xmem::XMemFreePhysicalPages(3,a.as_ptr()),1);
        assert_eq!(xmem::XMemFreePhysicalPages(1,b.as_ptr()),1);
        let staged=STAGE51_STAGE[0].load(Ordering::Relaxed);
        println!("STAGE51_STREAM,staged={staged},verified_bytes={}",plain.len()*4);
        if std::env::var_os("VICTORY_STAGE51_PAGE_STAGE").is_some_and(|v|v=="1") {assert_eq!(staged,4);}
        if stage52_direct_scatter() && std::env::var_os("VICTORY_STAGE51_PAGE_STAGE").is_some_and(|v|v=="1") {
            let [pubs,contiguous,scattered,avoided]=STAGE52_SCATTER.each_ref().map(|v|v.load(Ordering::Relaxed));
            assert_eq!(pubs,4);
            assert_eq!(contiguous+scattered,4);
            assert!(scattered>=2);
            assert!(avoided>=2*plain.len() as u64+10);
            println!("STAGE52_STREAM,publications={pubs},contiguous={contiguous},scattered={scattered},scratch_bytes_avoided={avoided}");
        }
    }

    #[test]
    fn stage54_cached_zlib_republishes_and_preserves_tails() {
        use crate::modules::xmem;
        assert!(stage54_decode_cache::on(), "set VICTORY_STAGE54_DECODE_CACHE=1");
        let plain=pattern(PAGE/2);
        let packed=compress_zlib(&plain);
        let (_dir,file)=file_with(&packed);
        let mut page=0usize;
        let mut count=1usize;
        assert_eq!(xmem::XMemAllocatePhysicalPages(0,&mut count,&mut page),1);
        let mapped=xmem::XMemVirtualAlloc(std::ptr::null_mut(),PAGE,0x2000|0x2040_0000,0,0x04);
        assert!(!mapped.is_null());
        let mut r=request(PAGE_DESTINATION|ZLIB,(&mut page as *mut usize).cast(),plain.len()+10,file,0,packed.len());
        r.page_offset=50;
        assert!(stage51_page_stage(&r));
        let before=stage54_decode_cache::hits();
        for fill in [0x5au8,0xa5u8] {
            assert_eq!(xmem::XMemMapPhysicalPages(mapped,1,&page),mapped);
            unsafe {mapped.cast::<u8>().write_bytes(fill,PAGE);}
            assert_eq!(xmem::XMemMapPhysicalPages(mapped,1,std::ptr::null()),mapped);
            assert_eq!(execute(&r),Ok(()));
            assert_eq!(xmem::XMemMapPhysicalPages(mapped,1,&page),mapped);
            let seen=unsafe {std::slice::from_raw_parts(mapped.cast::<u8>(),PAGE)};
            assert_eq!(&seen[50..50+plain.len()],plain.as_slice());
            assert!(seen[..50].iter().all(|&b|b==fill));
            assert!(seen[50+plain.len()..].iter().all(|&b|b==fill));
            assert_eq!(xmem::XMemMapPhysicalPages(mapped,1,std::ptr::null()),mapped);
        }
        assert_eq!(xmem::XMemFreePhysicalPages(1,&page),1);
        assert_eq!(stage54_decode_cache::hits(),before+1);
        stage54_decode_cache::log();
    }

    #[test]
    fn zlib_inflate_handles_short_exact_empty_and_bad_streams() {
        let plain = pattern(65_537);
        let packed = compress_zlib(&plain);

        // Exact fit.
        let mut exact = vec![0u8; plain.len()];
        assert_eq!(inflate(&packed, &mut exact), Ok(plain.len()));
        assert_eq!(exact, plain);

        // Short stream into a larger buffer passes and returns bytes written;
        // guard bytes outside the slice passed to `inflate` stay untouched.
        let mut larger = vec![0xAA; plain.len() + 64];
        assert_eq!(
            inflate(&packed, &mut larger[..plain.len() + 32]),
            Ok(plain.len())
        );
        assert_eq!(&larger[..plain.len()], &plain[..]);
        assert!(larger[plain.len() + 32..].iter().all(|&b| b == 0xAA));

        // Empty valid stream passes for empty or non-empty destinations.
        let empty = compress_zlib(&[]);
        assert_eq!(inflate(&empty, &mut []), Ok(0));
        let mut scratch = [0x55u8; 4];
        assert_eq!(inflate(&empty, &mut scratch), Ok(0));

        // Oversized stream (destination too small, including empty) fails.
        let mut small = vec![0u8; plain.len() - 1];
        assert_eq!(inflate(&packed, &mut small), Err(INVALID_DATA));
        assert_eq!(inflate(&packed, &mut []), Err(INVALID_DATA));

        // Truncated stream (missing trailer or payload bytes) fails.
        let mut out = vec![0u8; plain.len()];
        assert_eq!(
            inflate(&packed[..packed.len() - 1], &mut out),
            Err(INVALID_DATA)
        );
        assert_eq!(
            inflate(&packed[..packed.len() / 2], &mut out),
            Err(INVALID_DATA)
        );
        assert_eq!(inflate(&[], &mut out), Err(INVALID_DATA));

        // Corrupt Adler-32 trailer fails.
        let mut bad_adler = packed.clone();
        *bad_adler.last_mut().unwrap() ^= 1;
        assert_eq!(inflate(&bad_adler, &mut out), Err(INVALID_DATA));

        // Corrupt header/payload fails, and subsequent valid inflate on the
        // same thread still succeeds (verifies thread-local state reset).
        let mut bad_body = packed.clone();
        bad_body[2] ^= 0xFF;
        assert_eq!(inflate(&bad_body, &mut out), Err(INVALID_DATA));
        assert_eq!(inflate(&packed, &mut out), Ok(plain.len()));
        assert_eq!(out, plain);
    }

    /// Reads `bits` bits at bit `at` of a block, as a BC6H/BC7 decoder does.
    fn get(block: &[u8], at: usize, bits: usize) -> u64 {
        (0..bits).map(|i| u64::from((block[(at + i) / 8] >> ((at + i) % 8)) & 1) << i).sum()
    }

    #[test]
    fn neutral_blocks_are_flat_mid_values_of_each_kind() {
        // BC1 (and BC3's colour half): both endpoints 565 grey, indices 0.
        let (b, n) = neutral::block(1);
        assert_eq!(n, 8);
        let c0 = u16::from_le_bytes([b[0], b[1]]);
        assert_eq!((c0 >> 11, (c0 >> 5) & 63, c0 & 31), (16, 32, 16));
        assert_eq!(&b[4..8], &[0; 4]);
        // BC3: opaque alpha, the same colour.
        let (b3, n) = neutral::block(3);
        assert_eq!((n, b3[0], b3[1]), (16, 255, 255));
        assert_eq!(&b3[8..], &b[..8]);
        // BC4 and BC5: 128 per channel.
        assert_eq!(neutral::block(4).0[..2], [128, 128]);
        let (b5, n) = neutral::block(5);
        assert_eq!((n, b5[0], b5[8]), (16, 128, 128));
        // BC6H mode 11: plain 10-bit endpoints of 462, which an unsigned
        // decoder unquantizes to ((462 << 16) + 0x8000) >> 10 and finishes
        // as (x * 31) >> 6: half 0x3801, about 0.5.
        let (b6, _) = neutral::block(6);
        assert_eq!(get(&b6, 0, 2), 0b11);
        assert_eq!(get(&b6, 0, 5), 0b00011);
        for at in [5, 15, 25, 35, 45, 55] {
            assert_eq!(get(&b6, at, 10), 462);
        }
        let unquantized = ((462u64 << 16) + 0x8000) >> 10;
        assert_eq!((unquantized * 31) >> 6, 0x3801);
        assert_eq!(get(&b6, 65, 63), 0);
        // BC7 mode 6: the mode is the lowest set bit; endpoints (e << 1) | p.
        let (b7, _) = neutral::block(7);
        assert_eq!(b7[0].trailing_zeros(), 6);
        let p0 = get(&b7, 63, 1);
        assert_eq!((get(&b7, 7, 7) << 1) | p0, 129);
        assert_eq!((get(&b7, 49, 7) << 1) | p0, 255);
        assert_eq!(get(&b7, 65, 63), 0);
        // A tail shorter than a block is zeroed.
        let mut out = vec![0xaa; 20];
        neutral::fill(1, &mut out);
        assert_eq!(&out[..8], &b[..8]);
        assert_eq!(&out[8..16], &b[..8]);
        assert_eq!(&out[16..], &[0; 4]);
    }
}
