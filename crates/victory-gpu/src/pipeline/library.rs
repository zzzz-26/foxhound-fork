//! Compiled host pipelines kept on disk, and the title pipelines worth
//! starting early (decision 0007, "Pipeline cache").
//!
//! 1. Every host pipeline goes into the host's pipeline library, named by
//!    a hash of all that its host description holds (the translated
//!    shaders' code, which changes when a translation does, our root
//!    signature, the graphics state). The library is saved under the cache
//!    folder; the host refuses a library of another adapter or driver, and
//!    an entry whose description differs, so neither is ever used.
//! 2. The title pipelines a run drew or dispatched with are listed by a key
//!    known when the title creates them (their shader containers and
//!    graphics state); the next run hands those to the workers at
//!    creation, during loading.
//!
//! Library calls overlap: the host documents the library as safe to use
//! from several threads ("The pipeline library is thread-safe to use, and
//! will internally synchronize as necessary", `CreatePipelineLibrary`,
//! Thread Safety), with one exception kept here: two loads of the same
//! pipeline are made one after the other ([`same_name`]). Under one lock of
//! ours for every call, the eight workers made pipelines one at a time:
//! 87 to 96 of 110 looks at each worker found it waiting for that lock
//! (one run), and an earlier run's 2,300 pipelines, all in the library, were
//! still being loaded 46 s into play.
//! `VICTORY_LIBRARY_LOCK=1`: one call at a time, as before.
//!
//! The library's file is mapped, not read into memory ([`Blob`]): the host
//! keeps pointing into the bytes it was made from for as long as it lives,
//! and read into a buffer they were 1,352 MB of the process's own memory
//! for the whole run (run 60), all of it in physical memory. Mapped, the
//! pages are the file's: only those the host reads are in memory, and the
//! system can drop them without writing them anywhere. A save writes the
//! new library through a mapping of the new file in the same way (a buffer
//! of the library's size was made, filled and written out at each save).
//! `VICTORY_LIBRARY_MAP=0`: read and written through buffers, as before.
//!
//! The mapped file's handle stays open for as long as the mapping lives
//! ([`holds`]). A save renames the new library over the file this run has
//! mapped, and with the handle closed Windows then gives up the old file's
//! contents: every page of the mapping that is not in memory at that
//! moment, or leaves memory later (the trim below, or Windows taking pages
//! back), reads as zeros from then on. The host's library reads such pages
//! as stored pipelines; the driver, handed a pipeline of zeros, removes the
//! device with DXGI_ERROR_DRIVER_INTERNAL_ERROR (runs 72, 73 and 82, each
//! within 5 ms of the first library call after a save and a trim; and the
//! library run 77 saved from such pages was refused by run 78). Measured
//! with a 64 MB file written past the system's cache, mapped and replaced:
//! 16,352 of 16,384 pages read zeros with the handle closed, none with it
//! open (the test below). `VICTORY_LIBRARY_HANDLE=0`: closed, as before.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard, OnceLock, RwLock};

use windows::Win32::Graphics::Direct3D12::*;
use windows::core::{HSTRING, Interface, PCWSTR};

static DIR: OnceLock<PathBuf> = OnceLock::new();
static WARMING: AtomicBool = AtomicBool::new(false);

/// Keeps the pipeline library and the early list in `dir` from now on.
pub fn use_pipeline_cache(dir: PathBuf) {
    let _ = DIR.set(dir);
}

/// The folder the library is kept in.
pub(super) fn folder() -> Option<PathBuf> {
    DIR.get().cloned()
}

/// Host pipelines created, loaded from the library, and title pipelines
/// started at creation, since the start.
pub(crate) static MADE: AtomicU64 = AtomicU64::new(0);
pub(crate) static LOADED: AtomicU64 = AtomicU64::new(0);
pub(crate) static EARLY: AtomicU64 = AtomicU64::new(0);
pub(super) static SAMPLER_BYPASS: AtomicU64 = AtomicU64::new(0);
pub(super) static REFUSED: AtomicU64 = AtomicU64::new(0);
/// For the memory lines: the bytes of the library's file, kept in memory
/// while the library lives, and the bytes the last save wrote (a buffer of
/// that size is made, filled and written every time pipelines were added,
/// at most every 20 s).
pub(crate) static BLOB: AtomicU64 = AtomicU64::new(0);
pub(crate) static SAVED: AtomicU64 = AtomicU64::new(0);

/// Whether the library's file is mapped ([`Blob`]) and saved through a
/// mapping. On by default; `VICTORY_LIBRARY_MAP=0` uses buffers, as before.
fn mapped() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_LIBRARY_MAP").is_none_or(|v| v != "0"))
}

/// Whether the mapped library file's handle is kept open while it is
/// mapped (see the module's notes: without it a save in the same run turns
/// the mapping's pages into zeros as they leave memory). On by default;
/// `VICTORY_LIBRARY_HANDLE=0` closes it after mapping, as before.
fn holds() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_LIBRARY_HANDLE").is_none_or(|v| v != "0"))
}

/// A whole file mapped into memory: read-only (the library's file) or
/// writable (the file a save fills). Unmapped when dropped.
struct Mapped {
    at: windows_sys::Win32::System::Memory::MEMORY_MAPPED_VIEW_ADDRESS,
    len: usize,
    /// The file, for a mapping made by [`Mapped::open`] ([`holds`]): open
    /// until after the view is unmapped, so that the file a rename took
    /// the name from keeps its contents for the view.
    _file: Option<std::fs::File>,
}

impl Mapped {
    /// Maps `file` (`len` bytes, not zero) for reading, or for reading and
    /// writing.
    fn map(file: &std::fs::File, len: usize, write: bool) -> Option<Mapped> {
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::Foundation::CloseHandle;
        use windows_sys::Win32::System::Memory::{
            CreateFileMappingW, FILE_MAP_READ, FILE_MAP_WRITE, MapViewOfFile, PAGE_READONLY, PAGE_READWRITE,
        };
        if len == 0 {
            return None;
        }
        // SAFETY: a file we hold open; the view keeps the file's pages
        // after the mapping object and the file are closed.
        let at = unsafe {
            let mapping = CreateFileMappingW(
                file.as_raw_handle(),
                std::ptr::null(),
                if write { PAGE_READWRITE } else { PAGE_READONLY },
                0,
                0,
                std::ptr::null(),
            );
            if mapping.is_null() {
                return None;
            }
            let at = MapViewOfFile(mapping, if write { FILE_MAP_WRITE } else { FILE_MAP_READ }, 0, 0, 0);
            CloseHandle(mapping);
            at
        };
        (!at.Value.is_null()).then_some(Mapped { at, len, _file: None })
    }

    /// The file at `path`, mapped for reading; `None` if it is not there,
    /// is empty or cannot be mapped.
    fn open(path: &std::path::Path) -> Option<Mapped> {
        Mapped::open_holding(path, holds())
    }

    /// As [`Mapped::open`]; `hold` says whether the file stays open with
    /// the mapping.
    fn open_holding(path: &std::path::Path, hold: bool) -> Option<Mapped> {
        // Opened as the standard library opens a file to read: others may
        // read, write, rename and delete it meanwhile, so a save still
        // renames the new library over this one.
        let file = std::fs::File::open(path).ok()?;
        let len = usize::try_from(file.metadata().ok()?.len()).ok()?;
        let mut mapped = Mapped::map(&file, len, false)?;
        if hold {
            mapped._file = Some(file);
        }
        Some(mapped)
    }

    /// A new file of `len` bytes at `path` (replacing what is there),
    /// mapped for writing.
    fn create(path: &std::path::Path, len: usize) -> Option<Mapped> {
        let file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(true)
            .open(path)
            .ok()?;
        file.set_len(len as u64).ok()?;
        Mapped::map(&file, len, true)
    }

    fn bytes(&self) -> &[u8] {
        // SAFETY: the view holds `len` readable bytes until dropped.
        unsafe { std::slice::from_raw_parts(self.at.Value.cast(), self.len) }
    }

    /// Only for a view made by [`Mapped::create`].
    fn bytes_mut(&mut self) -> &mut [u8] {
        // SAFETY: a writable view of `len` bytes, ours alone.
        unsafe { std::slice::from_raw_parts_mut(self.at.Value.cast(), self.len) }
    }
}

impl Drop for Mapped {
    fn drop(&mut self) {
        // SAFETY: our view.
        unsafe { windows_sys::Win32::System::Memory::UnmapViewOfFile(self.at) };
    }
}

/// The bytes a library is made from: the host reads them for as long as
/// the library lives, so they are kept beside it.
enum Blob {
    /// No file (an empty library).
    None,
    /// The file read into memory (`VICTORY_LIBRARY_MAP=0`, tests, or a file
    /// that could not be mapped).
    Held(Vec<u8>),
    /// The file itself, mapped.
    Mapped(Mapped),
}

impl Blob {
    /// The library file in `dir`: a library a save left beside it
    /// ([`NEXT_FILE`]) takes its place first.
    fn of(dir: &std::path::Path) -> Blob {
        let path = dir.join(LIBRARY_FILE);
        let next = dir.join(NEXT_FILE);
        let path = if next.exists() && std::fs::rename(&next, &path).is_err() {
            tracing::warn!("the host pipeline library saved last could not take the old one's place");
            next
        } else {
            path
        };
        if mapped()
            && let Some(file) = Mapped::open(&path)
        {
            return Blob::Mapped(file);
        }
        match std::fs::read(&path) {
            Ok(bytes) if !bytes.is_empty() => Blob::Held(bytes),
            _ => Blob::None,
        }
    }

    fn bytes(&self) -> &[u8] {
        match self {
            Blob::None => &[],
            Blob::Held(bytes) => bytes,
            Blob::Mapped(file) => file.bytes(),
        }
    }
}

/// The mapped library file's view (address, bytes; 0: not mapped), when a
/// pipeline was last loaded from the library (`crate::host::now_ms`), and
/// whether the view's pages were let go since ([`trim`]).
static VIEW: [std::sync::atomic::AtomicUsize; 2] = [const { std::sync::atomic::AtomicUsize::new(0) }; 2];
static LOADED_AT: AtomicU64 = AtomicU64::new(0);
static TRIMMED: AtomicBool = AtomicBool::new(false);
/// The bytes of the view let go so far, for the memory line.
pub(crate) static TRIMMED_BYTES: AtomicU64 = AtomicU64::new(0);
/// When the view's pages were last let go (`crate::host::now_ms`), and how
/// often and when a save of this run last renamed a new library over the
/// mapped file: for [`removal_note`].
static TRIMMED_AT: AtomicU64 = AtomicU64::new(0);
static REPLACED: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// The library calls running now: thread, what (load, make, store,
/// serialise), the pipeline, and since when (`crate::host::now_us`).
static CALLS: Mutex<Vec<(u32, &'static str, String, u64)>> = Mutex::new(Vec::new());

thread_local! {
    /// The pipeline this thread is making (its shaders), for [`CALLS`].
    static LABEL: std::cell::RefCell<String> = const { std::cell::RefCell::new(String::new()) };
    /// Whether the pipeline this thread makes has static samplers
    /// ([`with_static_samplers`]).
    static STATIC_SAMPLERS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// The pipelines this thread makes while the guard lives have static
/// samplers (`samplers`): they are made, never loaded from or stored in the
/// library, unless `VICTORY_LIBRARY_STATIC_SAMPLERS=1`.
///
/// Why: the card's driver (NVIDIA) keeps static samplers in a
/// table of its own and puts their places in that table into the compiled
/// pipeline. A pipeline loaded from the library in another process keeps the
/// places of the process that stored it; where that process made other
/// static samplers first, they are other samplers. Measured
/// (`examples/lut3d_probe.rs`): a pipeline whose root signature has a point,
/// a linear and a trilinear sampler, stored, then loaded in a process that
/// made ten other static samplers before its own, sampled a 3D table
/// through the linear one unfiltered (every result a table entry); made in
/// that process instead, filtered. In the title, the final composite loaded so
/// read its colour-grading tables unfiltered: posterized light in steps of
/// 0.44 stops with green and magenta fringes (2026-11-26 runs; made in the
/// run, the image was smooth). Every loaded pipeline with static samplers
/// may read through another one's: other filters, address modes, levels
/// and comparisons.
/// shortcut: they are compiled every run (the driver's own cache on disk
/// makes that quick); a fixed order of static samplers made before any
/// pipeline would let the library keep them again.
pub(crate) fn with_static_samplers(samplers: bool) -> StaticSamplers {
    StaticSamplers(STATIC_SAMPLERS.replace(samplers && !static_samplers_kept()))
}

/// While it lives, the pipelines this thread makes skip the library if they
/// have static samplers ([`with_static_samplers`]); the setting before it
/// comes back when it is dropped.
pub(crate) struct StaticSamplers(bool);

impl Drop for StaticSamplers {
    fn drop(&mut self) {
        STATIC_SAMPLERS.set(self.0);
    }
}

/// `VICTORY_LIBRARY_STATIC_SAMPLERS=1`: pipelines with static samplers are
/// loaded from and stored in the library too, as before.
fn static_samplers_kept() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        std::env::var_os("VICTORY_LIBRARY_STATIC_SAMPLERS").is_some_and(|v| v == "1")
    })
}

/// Preserve the established static-sampler safeguard in the experimental cache.
/// The offline warm tool still uses its original pipeline library.
fn blob_mode() -> bool {
    super::blob_cache::enabled() && !WARMING.load(Ordering::Relaxed) && !static_samplers_kept()
}
pub(super) fn blob_allowed() -> bool {
    blob_mode() && !STATIC_SAMPLERS.get()
}

/// Names the pipeline this thread makes next.
pub(crate) fn label(text: String) {
    LABEL.with(|l| *l.borrow_mut() = text);
}

/// A library call of this thread, listed in [`CALLS`] until dropped.
struct Call(u32, u64);

fn call(what: &'static str, name: &str) -> Call {
    let (thread, since) = (crate::host::thread_id(), crate::host::now_us());
    let label = LABEL.with(|l| l.borrow().clone());
    CALLS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .push((thread, what, format!("{name} {label}"), since));
    Call(thread, since)
}

impl Drop for Call {
    fn drop(&mut self) {
        CALLS
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .retain(|c| (c.0, c.3) != (self.0, self.1));
    }
}

/// For the report when the host device is removed: the library calls
/// running at that moment, whether this run replaced the mapped file and
/// let its pages go, and how many pages of the mapping read as zeros now.
/// A library holds no page of zeros (the 259 MB one of run 83 has no run of
/// 2,048 zero bytes): each such page is one whose contents were lost (see
/// the module's notes), and a pipeline stored there is what the driver was
/// handed.
pub(crate) fn removal_note() -> String {
    use std::fmt::Write;
    let now = crate::host::now_us();
    let mut text = String::from("pipeline library: ");
    {
        let calls = CALLS.lock().unwrap_or_else(|e| e.into_inner());
        if calls.is_empty() {
            text.push_str("no call running");
        }
        for (i, (thread, what, name, since)) in calls.iter().enumerate() {
            let _ = write!(
                text,
                "{}{what} of {name} running for {:.1} ms on thread {thread}",
                if i == 0 { "" } else { ", " },
                now.saturating_sub(*since) as f64 / 1000.0
            );
        }
    }
    let (at, len) = (VIEW[0].load(Ordering::Relaxed), VIEW[1].load(Ordering::Relaxed));
    if at == 0 {
        text.push_str("; its file is not mapped");
        return text;
    }
    let ago = |ms: u64| crate::host::now_ms().saturating_sub(ms) as f64 / 1000.0;
    let _ = write!(
        text,
        "; its file is mapped ({len} bytes), the handle {}",
        if holds() { "kept open" } else { "closed (VICTORY_LIBRARY_HANDLE=0)" }
    );
    match REPLACED[0].load(Ordering::Relaxed) {
        0 => text.push_str("; this run has not replaced the file"),
        n => {
            let _ = write!(
                text,
                "; this run replaced the file under the mapping {n} times, last {:.1} s ago",
                ago(REPLACED[1].load(Ordering::Relaxed))
            );
        }
    }
    if TRIMMED_BYTES.load(Ordering::Relaxed) > 0 {
        let _ = write!(text, "; its pages were last let go {:.1} s ago", ago(TRIMMED_AT.load(Ordering::Relaxed)));
    }
    // Within two seconds: pages not in memory come from the disk.
    let started = std::time::Instant::now();
    // SAFETY: the view lives as long as the library, which is never dropped.
    let bytes = unsafe { std::slice::from_raw_parts(at as *const u8, len) };
    let (mut zero, mut looked, mut first) = (0u64, 0u64, None);
    for (n, page) in bytes.chunks(4096).enumerate() {
        if n % 4096 == 0 && started.elapsed() > std::time::Duration::from_secs(2) {
            break;
        }
        looked += 1;
        if page.iter().all(|&b| b == 0) {
            zero += 1;
            if first.is_none() {
                first = Some(n);
            }
        }
    }
    let _ = write!(text, "; {zero} of the {looked} pages looked at read as zeros now");
    if let Some(first) = first {
        let _ = write!(text, " (the first is page {first}): the library's contents were lost there");
    }
    text
}

/// Lets the mapped library file's pages go from the process's memory once
/// no pipeline has been loaded for ten seconds. The host reads nearly the
/// whole file while the early pipelines load (run 65: all 1,490 MB of it
/// were in the process's memory a minute in, and 1,300 MB still at the
/// end, on a PC with 2 GB free); after that it reads the file again only
/// when a new pipeline loads. Pages let go stay in Windows' file cache
/// while nothing else wants the memory, and come back on the next read.
/// Called once a second by the sweep; does its work on a thread of its own
/// (hundreds of thousands of pages), once after each burst of loads.
/// `VICTORY_LIBRARY_TRIM=0`: the pages stay until Windows takes them.
pub(crate) fn trim() {
    static ON: OnceLock<bool> = OnceLock::new();
    let (at, len) = (VIEW[0].load(Ordering::Relaxed), VIEW[1].load(Ordering::Relaxed));
    if at == 0
        || TRIMMED.load(Ordering::Relaxed)
        || !*ON.get_or_init(|| std::env::var_os("VICTORY_LIBRARY_TRIM").is_none_or(|v| v != "0"))
    {
        return;
    }
    let quiet_ms = crate::host::ram_idle_ms(crate::host::available_physical_ram());
    if crate::host::now_ms() < LOADED_AT.load(Ordering::Relaxed) + quiet_ms
        || TRIMMED.swap(true, Ordering::Relaxed)
    {
        return;
    }
    let work = move || {
        // SAFETY: the view lives as long as the library, which is never
        // dropped. Unlocking pages that are not locked fails, as expected,
        // and takes them out of the working set: the documented way to let
        // pages of a mapped file go.
        unsafe { windows_sys::Win32::System::Memory::VirtualUnlock(at as *const _, len) };
        TRIMMED_BYTES.fetch_add(len as u64, Ordering::Relaxed);
        TRIMMED_AT.store(crate::host::now_ms(), Ordering::Relaxed);
        crate::host::trail(|| format!("pipeline library: the mapped file's pages let go from memory ({len} bytes)"));
    };
    if std::thread::Builder::new().name("victory-library-trim".into()).spawn(work).is_err() {
        TRIMMED.store(false, Ordering::Relaxed);
    }
}

struct Library {
    library: ID3D12PipelineLibrary1,
    /// The blob the library was made from: it must outlive the library.
    _blob: Blob,
    /// Pipelines stored since the last save.
    added: AtomicU64,
    /// Stores share it and a save takes it alone: the size the library
    /// asks for must still be its size when it is written out.
    saving: RwLock<()>,
    /// A rebuild ([`rebuild`]): the new library every pipeline this run
    /// loads or makes is stored in, and what saves write instead.
    fresh: Option<ID3D12PipelineLibrary1>,
    /// Pipelines stored in what is saved, for [`COUNT_FILE`].
    entries: AtomicU64,
}

impl Library {
    /// What is stored in and saved: the new library of a rebuild, or this one.
    fn kept(&self) -> &ID3D12PipelineLibrary1 {
        self.fresh.as_ref().unwrap_or(&self.library)
    }
}

// SAFETY: D3D12 objects are free-threaded, and the library synchronises
// its own calls (see the module's notes); what it does not, two loads of
// one name, is serialised by `same_name`.
unsafe impl Send for Library {}
// SAFETY: as above; the other fields are an atomic and a lock.
unsafe impl Sync for Library {}

/// Held by a load of the pipeline named `name`: loads of the same name
/// wait for each other (the host's one exception to the library's thread
/// safety: such a load may change that pipeline's entry). Names share 64
/// locks, so two different names seldom wait.
fn same_name(name: &str) -> MutexGuard<'static, ()> {
    static LOADING: [Mutex<()>; 64] = [const { Mutex::new(()) }; 64];
    let at = name.bytes().fold(0usize, |h, b| h.wrapping_mul(31).wrapping_add(usize::from(b)));
    LOADING[at % LOADING.len()].lock().unwrap_or_else(|e| e.into_inner())
}

/// With `VICTORY_LIBRARY_LOCK=1`: held by every library call, as before.
fn one_call() -> Option<MutexGuard<'static, ()>> {
    static ON: OnceLock<bool> = OnceLock::new();
    static CALLING: Mutex<()> = Mutex::new(());
    ON.get_or_init(|| std::env::var_os("VICTORY_LIBRARY_LOCK").is_some_and(|v| v == "1"))
        .then(|| CALLING.lock().unwrap_or_else(|e| e.into_inner()))
}

const LIBRARY_FILE: &str = "host-pipelines.bin";
/// A saved library that could not replace [`LIBRARY_FILE`] while this run
/// had it mapped (a system that refuses to replace a mapped file): the next
/// start renames it over the library first ([`Blob::of`]).
const NEXT_FILE: &str = "host-pipelines.next";
/// The title pipelines to start early, one key a line, as 0.8.2 reads it: kept beside
/// [`EARLY_RUNS_FILE`] so that a 0.8.2 started on the same cache folder still finds them (0.8.3
/// wrote "key run" lines here, which 0.8.2 matched to no pipeline).
const EARLY_FILE: &str = "early-pipelines.txt";
/// The same list with each key's last run ("key run"), read first ([`used`]).
const EARLY_RUNS_FILE: &str = "early-pipelines-runs.txt";
/// Title pipelines listed for an early start, at most.
const EARLY_MAX: usize = 100_000;

// A library is loaded once and saved as a whole. Hold the file open without
// sharing from before the load until process exit so a second writer cannot
// replace it with an older copy. Windows releases the handle after a crash.
fn claim_cache(dir: &std::path::Path) -> std::io::Result<std::fs::File> {
    use std::os::windows::fs::OpenOptionsExt;

    std::fs::create_dir_all(dir)?;
    std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .share_mode(0)
        .open(dir.join("host-pipelines.lock"))
}

fn library() -> Option<&'static Library> {
    static LIBRARY: OnceLock<Option<Library>> = OnceLock::new();
    static WRITER: OnceLock<std::fs::File> = OnceLock::new();
    LIBRARY
        .get_or_init(|| {
            let device = crate::host::host()?.device.cast::<ID3D12Device1>().ok()?;
            let blob = if let Some(dir) = DIR.get() {
                match claim_cache(dir) {
                    Ok(handle) => {
                        let _ = WRITER.set(handle);
                        Blob::of(dir)
                    }
                    Err(error) => {
                        tracing::warn!(%error, "host pipeline cache unavailable; using native creation");
                        return None;
                    }
                }
            } else {
                Blob::None
            };
            let library = open(&device, blob);
            if library.is_none() {
                tracing::warn!("no host pipeline library: pipelines are not kept");
            }
            library
        })
        .as_ref()
}

pub(super) fn prepare_warm(dir: PathBuf) -> std::io::Result<()> {
    WARMING.store(true, Ordering::Relaxed);
    use_pipeline_cache(dir);
    library()
        .map(|_| ())
        .ok_or_else(|| std::io::Error::other("host pipeline library unavailable (check the device and cache folder)"))
}

pub(super) fn save_warm() -> std::io::Result<usize> {
    let (Some(dir), Some(library)) = (DIR.get(), library()) else {
        return Err(std::io::Error::other("host pipeline library unavailable"));
    };
    persist(dir, library)
}

/// The library in `blob`, or an empty one if the host rejects the blob (an
/// adapter or driver change, damage).
fn open(device: &ID3D12Device1, blob: Blob) -> Option<Library> {
    let make = |bytes: &[u8]| -> windows::core::Result<ID3D12PipelineLibrary1> {
        // SAFETY: the bytes outlive the library (kept beside it).
        unsafe {
            device.CreatePipelineLibrary::<ID3D12PipelineLibrary>(bytes)?.cast()
        }
    };
    if !blob.bytes().is_empty() {
        match make(blob.bytes()) {
            Ok(library) => {
                let bytes = blob.bytes().len();
                BLOB.store(bytes as u64, Ordering::Relaxed);
                tracing::info!(bytes, mapped = matches!(blob, Blob::Mapped(_)), "host pipeline library loaded");
                if let Blob::Mapped(file) = &blob {
                    VIEW[1].store(file.len, Ordering::Relaxed);
                    VIEW[0].store(file.at.Value as usize, Ordering::Relaxed);
                    LOADED_AT.store(crate::host::now_ms(), Ordering::Relaxed);
                }
                let (entries, used) = DIR.get().map_or((0, 0), |d| read_counts(d));
                // A library with no count beside it: one an earlier version saved (0.8.2 wrote
                // none), whose entries are for that version's translations.
                let uncounted = DIR.get().is_some_and(|d| !d.join(COUNT_FILE).exists()).then_some(bytes as u64);
                let fresh = (!WARMING.load(Ordering::Relaxed) && rebuild(entries, used, uncounted)).then(|| empty_library(device).ok()).flatten();
                if fresh.is_some() {
                    tracing::info!(
                        file_mb = bytes >> 20,
                        entries,
                        used_last_run = used,
                        "host pipeline library rebuilt this run: what this run loads or makes goes into a new library, saved in the old one's place (VICTORY_LIBRARY_REBUILD: 1 this run, 0 never)"
                    );
                }
                return Some(Library {
                    library,
                    _blob: blob,
                    added: AtomicU64::new(0),
                    saving: RwLock::new(()),
                    // A rebuild counts its own stores from nothing.
                    entries: AtomicU64::new(if fresh.is_some() { 0 } else { entries }),
                    fresh,
                });
            }
            Err(e) => tracing::info!(error = %e, "host pipeline library rejected; starting an empty one"),
        }
    } else {
        tracing::info!("no host pipeline library yet; starting an empty one");
    }
    // The rejected bytes are let go (a mapped file is unmapped) before the
    // empty library is made: nothing reads them any more.
    drop(blob);
    // Canonical VIctory #1722 (ee84a448): vkd3d-proton rejects the
    // non-null dangling pointer of an empty Rust slice with E_INVALIDARG.
    let library = match empty_library(device) {
        Ok(library) => library,
        Err(e) => {
            tracing::info!(error = %e, "empty host pipeline library refused");
            return None;
        }
    };
    Some(Library {
        library,
        _blob: Blob::None,
        added: AtomicU64::new(0),
        saving: RwLock::new(()),
        fresh: None,
        entries: AtomicU64::new(0),
    })
}

/// A new empty library.
fn empty_library(device: &ID3D12Device1) -> windows::core::Result<ID3D12PipelineLibrary1> {
    // Canonical VIctory #1722 (ee84a448): vkd3d-proton rejects the
    // non-null dangling pointer of an empty Rust slice with E_INVALIDARG.
    let mut out = std::ptr::null_mut();
    // SAFETY: null plus zero length requests a new empty library; a
    // successful call transfers one owned COM reference into `out`.
    unsafe {
        (Interface::vtable(device).CreatePipelineLibrary)(
            Interface::as_raw(device),
            std::ptr::null(),
            0,
            &ID3D12PipelineLibrary::IID,
            &mut out,
        )
        .ok()?;
        ID3D12PipelineLibrary::from_raw(out).cast()
    }
}

/// Beside the library: how many pipelines were stored in it (since this
/// count began), and how many the last run that saved it loaded or made.
const COUNT_FILE: &str = "host-pipelines.count";

/// [`COUNT_FILE`]'s two numbers; zeros when there is none.
fn read_counts(dir: &std::path::Path) -> (u64, u64) {
    let text = std::fs::read_to_string(dir.join(COUNT_FILE)).unwrap_or_default();
    let mut words = text.split_whitespace().filter_map(|w| w.parse::<u64>().ok());
    (words.next().unwrap_or(0), words.next().unwrap_or(0))
}

/// Whether this run builds a new library of the pipelines it loads or makes
/// and saves that in the old one's place (`VICTORY_LIBRARY_REBUILD`: `1` this
/// run, `0` never; unset: when the library holds at least [`REBUILD_RATIO`]
/// times the pipelines the last run used, and at least [`REBUILD_LEAST`]; or
/// when it has no counts beside it (`uncounted`: its size) and is at least
/// [`UNCOUNTED_LEAST`] bytes: one carried over from an earlier version was
/// never rebuilt, its count starting from what the first run added).
///
/// Why: the library is only ever added to. A host description that changes
/// (a translator update, another switch) is a new name, and the old entry
/// stays; places not visited for months stay. Every start maps the whole file
/// and every save writes it all again (#164: slower with each launch, until
/// the caches are rebuilt). An entry cannot be taken out of a library, so the
/// way to drop what is not used is a library of what is.
///
/// What it costs: the run that rebuilds keeps a copy of every pipeline it
/// uses in memory until it saves, and a pipeline of a place it did not visit
/// is compiled again when that place is visited (the driver's own cache
/// usually has it).
fn rebuild(entries: u64, used: u64, uncounted: Option<u64>) -> bool {
    static ASKED: OnceLock<Option<bool>> = OnceLock::new();
    match *ASKED.get_or_init(|| match std::env::var("VICTORY_LIBRARY_REBUILD").as_deref().map(str::trim) {
        Ok("1") => Some(true),
        Ok("0") => Some(false),
        _ => None,
    }) {
        Some(asked) => asked,
        None => rebuild_by_counts(entries, used) || uncounted.is_some_and(|bytes| bytes >= UNCOUNTED_LEAST),
    }
}

/// A library without counts this large is rebuilt ([`rebuild`]).
const UNCOUNTED_LEAST: u64 = 64 << 20;

/// The library holds this many times what a run uses before it is rebuilt.
const REBUILD_RATIO: u64 = 2;
/// ... and at least this many pipelines.
const REBUILD_LEAST: u64 = 2000;

fn rebuild_by_counts(entries: u64, used: u64) -> bool {
    used > 0 && entries >= REBUILD_LEAST && entries >= used.saturating_mul(REBUILD_RATIO)
}

/// A pipeline's name in the library: the hash of what its host
/// description holds.
pub(crate) fn name(kind: &str, root: &[u8], code: &[&[u8]], state: &str) -> String {
    let parts = [kind.as_bytes(), root].into_iter().chain(code.iter().copied()).chain([state.as_bytes()]);
    // One contiguous input lets BLAKE3 hash multiple short shader chunks in
    // parallel. Keep the original streaming path for large pipeline descriptions.
    let size = parts.clone().try_fold(0usize, |n, p| n.checked_add(8)?.checked_add(p.len()));
    let mut hash = blake3::Hasher::new();
    if let Some(size) = size.filter(|&n| n <= 8 * blake3::CHUNK_LEN) {
        let mut frame = Vec::with_capacity(size);
        for part in parts {
            frame.extend_from_slice(&(part.len() as u64).to_le_bytes());
            frame.extend_from_slice(part);
        }
        hash.update(&frame);
    } else {
        for part in parts {
            hash.update(&(part.len() as u64).to_le_bytes());
            hash.update(part);
        }
    }
    hash.finalize().to_hex()[..32].to_owned()
}

/// The pipeline named `name`: loaded from the library by `load` if it is
/// there with the same description, else made by `create` and stored.
pub(crate) fn pipeline(
    name: &str,
    load: impl FnOnce(&ID3D12PipelineLibrary1, PCWSTR) -> windows::core::Result<ID3D12PipelineState>,
    create: impl FnOnce() -> windows::core::Result<ID3D12PipelineState>,
) -> windows::core::Result<ID3D12PipelineState> {
    let library = if STATIC_SAMPLERS.get() {
        SAMPLER_BYPASS.fetch_add(1, Ordering::Relaxed);
        None
    } else {
        library()
    };
    let Some(library) = library else {
        let pso = create()?;
        MADE.fetch_add(1, Ordering::Relaxed);
        return Ok(pso);
    };
    let wide = HSTRING::from(name);
    let began = std::time::Instant::now();
    let loaded = {
        let _all = one_call();
        let _one = same_name(name);
        let _call = call("load", name);
        load(&library.library, PCWSTR(wide.as_ptr()))
    };
    // The load read the library's file (see `trim`).
    LOADED_AT.store(crate::host::now_ms(), Ordering::Relaxed);
    TRIMMED.store(false, Ordering::Relaxed);
    let refused = match loaded {
        Ok(pso) => {
            LOADED.fetch_add(1, Ordering::Relaxed);
            // A rebuild keeps what this run loads (`rebuild`).
            if let Some(fresh) = &library.fresh {
                let _all = one_call();
                let _stores = library.saving.read().unwrap_or_else(|e| e.into_inner());
                let _call = call("store", name);
                // SAFETY: a live pipeline; a name stored already is refused,
                // which leaves the new library as it was.
                if unsafe { fresh.StorePipeline(PCWSTR(wide.as_ptr()), &pso) }.is_ok() {
                    library.added.fetch_add(1, Ordering::Relaxed);
                    library.entries.fetch_add(1, Ordering::Relaxed);
                }
            }
            crate::host::trail(|| {
                let label = LABEL.with(|l| l.borrow().clone());
                format!("pipeline library: loaded {label} in {:.1} ms", began.elapsed().as_secs_f64() * 1e3)
            });
            return Ok(pso);
        }
        Err(e) => e,
    };
    REFUSED.fetch_add(1, Ordering::Relaxed);
    // Compiled outside any lock: compiles take up to seconds.
    let pso = {
        let _call = call("make", name);
        create()?
    };
    MADE.fetch_add(1, Ordering::Relaxed);
    crate::host::trail(|| {
        let label = LABEL.with(|l| l.borrow().clone());
        format!(
            "pipeline library: made {label} in {:.1} ms (the library did not load it: {refused})",
            began.elapsed().as_secs_f64() * 1e3
        )
    });
    let _all = one_call();
    let _stores = library.saving.read().unwrap_or_else(|e| e.into_inner());
    let _call = call("store", name);
    // SAFETY: a live pipeline; a name already stored (a description that
    // differs) is refused, which leaves the library as it was.
    if unsafe { library.kept().StorePipeline(PCWSTR(wide.as_ptr()), &pso) }.is_ok() {
        library.added.fetch_add(1, Ordering::Relaxed);
        library.entries.fetch_add(1, Ordering::Relaxed);
    }
    Ok(pso)
}

/// As [`save`], from a worker while more pipelines are still queued.
///
/// Every save serialises the whole library (over a gigabyte once it is warm)
/// and, while it does, holds off every store; in the middle of a burst of new
/// pipelines (a new area, a heavy scene) that is exactly when the title is
/// waiting on them, and the write competes with texture streaming for the
/// disk. Saves in a burst are kept to one every `VICTORY_LIBRARY_SAVE_BUSY_S`
/// seconds (default 180; 20 as before); the save when the queue runs dry and
/// the one at exit are as they were.
pub(crate) fn save_while_busy() {
    static LAST: Mutex<Option<std::time::Instant>> = Mutex::new(None);
    static EVERY: OnceLock<std::time::Duration> = OnceLock::new();
    let every = *EVERY.get_or_init(|| {
        let secs = std::env::var("VICTORY_LIBRARY_SAVE_BUSY_S").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(180);
        std::time::Duration::from_secs(secs)
    });
    {
        let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
        match *last {
            // The first busy save of the run waits a full interval too.
            None => {
                *last = Some(std::time::Instant::now());
                return;
            }
            Some(t) if t.elapsed() < every => return,
            _ => *last = Some(std::time::Instant::now()),
        }
    }
    save(false);
}

/// Writes the library and the early list if pipelines were added since the
/// last save and `SAVE_EVERY` has passed (or `now`).
///
/// Under host memory pressure ([`crate::residency::pressured`]) the interval
/// is `SAVE_EVERY_PRESSURED` instead: the serialised library (over a gigabyte
/// once warm) is written through the PC's memory, and on a 32 GB PC that ran
/// pressured for a whole session (log of 2026-11-27, commit headroom 3.4 GB)
/// those pages pushed the title's own out, and its threads stalled on page
/// faults. The save at exit (`now`) is unchanged, so nothing made is lost
/// unless the process ends without one.
pub(crate) fn save(now: bool) {
    static LAST: Mutex<Option<std::time::Instant>> = Mutex::new(None);
    const SAVE_EVERY: std::time::Duration = std::time::Duration::from_secs(20);
    const SAVE_EVERY_PRESSURED: std::time::Duration = std::time::Duration::from_secs(600);
    let Some(dir) = DIR.get() else { return };
    // Per-PSO mode still saves usage/slow lists, but does not instantiate
    // the monolithic library just to do that. Retain the existing lock.
    static BLOB_WRITER: OnceLock<Option<std::fs::File>> = OnceLock::new();
    let library = if blob_mode() {
        if BLOB_WRITER.get_or_init(|| claim_cache(dir).ok()).is_none() { return; }
        None
    } else {
        let Some(library) = library() else { return };
        Some(library)
    };
    {
        let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
        let every = if crate::residency::pressured() { SAVE_EVERY_PRESSURED } else { SAVE_EVERY };
        if !now && last.is_some_and(|t| t.elapsed() < every) {
            return;
        }
        *last = Some(std::time::Instant::now());
    }
    if let Err(e) = std::fs::create_dir_all(dir) {
        tracing::warn!(error = %e, "host pipeline library not saved");
        return;
    }
    let bytes = match library.map_or(Ok(0), |library| persist(dir, library)) {
        Ok(bytes) => bytes,
        Err(error) => {
            tracing::warn!(%error, "host pipeline library not saved");
            return;
        }
    };
    if !USED_CHANGED.swap(false, Ordering::Relaxed) && bytes == 0 {
        return;
    }
    // Through `used`: a process that asked for none yet (`victory shaders`)
    // must not write the earlier runs' list over with nothing.
    // (Of the keys, those asked for lately: `keep_runs`.)
    let used: Vec<String> = used().as_ref().map(|u| kept_lines(u, keep_runs())).unwrap_or_default();
    if let Some(library) = library.filter(|_| bytes > 0) {
        // In place unless the system refused and the new one waits beside it.
        let in_place = !dir.join(NEXT_FILE).exists();
        if in_place && VIEW[0].load(Ordering::Relaxed) != 0 {
            REPLACED[1].store(crate::host::now_ms(), Ordering::Relaxed);
            REPLACED[0].fetch_add(1, Ordering::Relaxed);
        }
        crate::host::trail(|| {
            format!(
                "pipeline library: saved {bytes} bytes, {}",
                if in_place { "renamed over the library's file" } else { "left beside the library's file for the next start" }
            )
        });
        // What the saved library holds and what this run used, for the next
        // start's choice whether to rebuild (`rebuild`).
        let used = MADE.load(Ordering::Relaxed) + LOADED.load(Ordering::Relaxed);
        let entries = library.entries.load(Ordering::Relaxed);
        let _ = write_atomically(&dir.join(COUNT_FILE), format!("{entries} {used}").as_bytes());
        if library.fresh.is_some() {
            tracing::info!(
                before_mb = BLOB.load(Ordering::Relaxed) >> 20,
                after_mb = bytes >> 20,
                entries,
                "host pipeline library rebuilt: the file before and after (VICTORY_LIBRARY_REBUILD)"
            );
        }
    }
    let slow: Vec<String> = slow_ones().iter().flatten().map(|(key, ms)| format!("{key} {ms}")).collect();
    let written = write_atomically(&dir.join(SLOW_FILE), slow.join("\n").as_bytes())
        .and_then(|()| write_atomically(&dir.join(EARLY_RUNS_FILE), used.join("\n").as_bytes()))
        .and_then(|()| {
            let keys: Vec<&str> = used.iter().filter_map(|line| line.split(' ').next()).collect();
            write_atomically(&dir.join(EARLY_FILE), keys.join("\n").as_bytes())
        });
    match written {
        Ok(()) => tracing::info!(
            bytes,
            early = used.len(),
            made = MADE.load(Ordering::Relaxed),
            loaded = LOADED.load(Ordering::Relaxed),
            sampler_bypass = SAMPLER_BYPASS.load(Ordering::Relaxed),
            library_refused = REFUSED.load(Ordering::Relaxed),
            started_early = EARLY.load(Ordering::Relaxed),
            "host pipeline library saved"
        ),
        Err(e) => {
            USED_CHANGED.store(true, Ordering::Relaxed);
            tracing::warn!(error = %e, "pipeline usage lists not saved");
        }
    }
}

/// Saves just the native library. Warm runs must leave the gameplay usage
/// lists alone. Keep the staging file and replacement under the same lock.
fn persist(dir: &std::path::Path, library: &Library) -> std::io::Result<usize> {
    let _all = one_call();
    let _alone = library.saving.write().unwrap_or_else(|e| e.into_inner());
    if library.added.load(Ordering::Relaxed) == 0 {
        return Ok(0);
    }
    // SAFETY: the library is live and stores are blocked while it is saved.
    let kept = library.kept();
    let size = unsafe { kept.GetSerializedSize() };
    let _call = call("serialise", "the whole library");
    let tmp = dir.join(LIBRARY_FILE).with_extension("tmp");
    if let Err(error) = serialise(kept, &tmp, size).and_then(|()| replace_library(dir, &tmp)) {
        let _ = std::fs::remove_file(&tmp);
        return Err(error);
    }
    library.added.store(0, Ordering::Relaxed);
    SAVED.store(size as u64, Ordering::Relaxed);
    Ok(size)
}

/// Writes the library's `size` serialised bytes to the file `tmp`: through
/// a mapping of that file, so that the bytes are the file's pages and not
/// 1.3 GB more of the process's own memory for the seconds a save takes;
/// through a buffer where the file cannot be mapped (and with
/// `VICTORY_LIBRARY_MAP=0`).
fn serialise(library: &ID3D12PipelineLibrary1, tmp: &std::path::Path, size: usize) -> std::io::Result<()> {
    let failed = |e: windows::core::Error| std::io::Error::other(e.to_string());
    if mapped()
        && let Some(mut file) = Mapped::create(tmp, size)
    {
        // SAFETY: a buffer of the size the library asks for.
        return unsafe { library.Serialize(file.bytes_mut()) }.map_err(failed);
    }
    let mut bytes = vec![0u8; size];
    // SAFETY: a buffer of the size the library asks for.
    unsafe { library.Serialize(&mut bytes) }.map_err(failed)?;
    std::fs::write(tmp, &bytes)
}

/// Renames the written library `tmp` over the library's file in `dir`. This
/// run may have that file mapped: Windows 11 replaces a mapped file, and
/// the mapping goes on reading the old one for as long as a handle on it
/// is open ([`holds`]; with none, only the pages in memory at that moment
/// stay: the rest read as zeros). Where a system refuses, the new library
/// is left beside it as [`NEXT_FILE`] for the next start.
fn replace_library(dir: &std::path::Path, tmp: &std::path::Path) -> std::io::Result<()> {
    let next = dir.join(NEXT_FILE);
    if next.exists() {
        return std::fs::rename(tmp, next);
    }
    std::fs::rename(tmp, dir.join(LIBRARY_FILE)).or_else(|_| std::fs::rename(tmp, next))
}

/// Writes `bytes` to a temporary file beside `path`, then renames it over
/// `path`: a reader never sees a part. Serialised so concurrent worker and
/// shutdown saves do not race on the same staging file or target rename.
fn write_atomically(path: &std::path::Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::sync::atomic::AtomicU64;
    static WRITING: Mutex<()> = Mutex::new(());
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let _guard = WRITING.lock().unwrap_or_else(|e| e.into_inner());
    let n = NEXT.fetch_add(1, Ordering::Relaxed);
    let mut name = path.file_name().unwrap_or_default().to_os_string();
    name.push(format!(".tmp-{}-{n}", std::process::id()));
    let tmp = path.with_file_name(name);
    let res = std::fs::write(&tmp, bytes).and_then(|()| std::fs::rename(&tmp, path));
    if res.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    res
}

/// How long each title pipeline that took long to make took, in ms (beside
/// the early list; a key may be there more than once).
const SLOW_FILE: &str = "slow-pipelines.txt";
/// A pipeline that takes this long is one ([`slow`]).
pub(crate) const SLOW_MS: u64 = 1000;
static SLOW: Mutex<Option<std::collections::HashMap<String, u64>>> = Mutex::new(None);

fn slow_ones() -> std::sync::MutexGuard<'static, Option<std::collections::HashMap<String, u64>>> {
    let mut slow = SLOW.lock().unwrap_or_else(|e| e.into_inner());
    if slow.is_none() {
        let listed = DIR.get().and_then(|d| std::fs::read_to_string(d.join(SLOW_FILE)).ok()).unwrap_or_default();
        *slow = Some(
            listed
                .lines()
                .filter_map(|l| l.split_once(' '))
                .filter_map(|(key, ms)| Some((key.to_owned(), ms.parse().ok()?)))
                .collect(),
        );
    }
    slow
}

/// Whether making the title pipeline with `key` took [`SLOW_MS`] in this or
/// an earlier run.
pub(crate) fn slow(key: &str) -> bool {
    slow_ones().as_ref().is_some_and(|s| s.contains_key(key))
}

/// Pipelines that hung or ended `victory warm`'s worker process (`warm-bad.txt`).
const BAD_FILE: &str = "warm-bad.txt";

/// Whether the pipeline `key` is named in [`BAD_FILE`] under this translator and driver
/// (`known::fingerprint`, which `victory warm` writes at the end of each line) as one the
/// compiler hung on, or as ending the warm worker twice: such a pipeline is left out of live
/// compilation too, which has no watchdog, so a compiler that hung on it would hold its worker
/// for good. One other failure (a worker ended once, for whatever reason) only makes warm-up skip
/// it; in play it is made as any other. Lines of another translator or driver, or without a
/// fingerprint, leave the pipeline to be tried again. Said once with the count; deleting the file
/// tries them all again. `VICTORY_WARM_BAD_SKIP=0`: none left out. After pull request 412 by
/// kwaadrat.
pub(crate) fn bad(key: &str) -> bool {
    static BAD: OnceLock<std::collections::HashSet<String>> = OnceLock::new();
    BAD.get_or_init(|| {
        if std::env::var_os("VICTORY_WARM_BAD_SKIP").is_some_and(|v| v == "0") {
            return Default::default();
        }
        let listed = DIR.get().and_then(|d| std::fs::read_to_string(d.join(BAD_FILE)).ok()).unwrap_or_default();
        let set = bad_under(&listed, &super::known::fingerprint());
        if !set.is_empty() {
            tracing::info!(
                "{} pipelines named in {BAD_FILE} under this translator and driver are left out (they hung or ended the warm pass's worker); delete the file to try them again (VICTORY_WARM_BAD_SKIP=0: none left out)",
                set.len()
            );
        }
        set
    })
    .contains(key)
}

/// The keys of `listed` ([`BAD_FILE`]'s lines: key, reason, `fingerprint=<f>` last) written under
/// `fingerprint` that a compiler hung on (the reason starts `hung`), or that are named twice.
pub fn bad_under(listed: &str, fingerprint: &str) -> std::collections::HashSet<String> {
    let mark = format!("fingerprint={fingerprint}");
    let mut seen: std::collections::HashMap<&str, (bool, u32)> = std::collections::HashMap::new();
    for line in listed.lines().filter(|l| l.split_whitespace().last() == Some(mark.as_str())) {
        let mut words = line.split_whitespace();
        let Some(key) = words.next() else { continue };
        let hung = words.next() == Some("hung");
        let entry = seen.entry(key).or_default();
        entry.0 |= hung;
        entry.1 += 1;
    }
    seen.into_iter().filter(|(_, (hung, n))| *hung || *n >= 2).map(|(key, _)| key.to_owned()).collect()
}

#[cfg(test)]
mod bad_tests {
    /// Only lines of this fingerprint count; older lines and lines without one leave the pipeline
    /// to be tried again.
    #[test]
    fn only_this_fingerprints_lines_leave_a_pipeline_out() {
        let listed = "aa11 hung for 120 s fingerprint=f00d
bb22 ended the worker fingerprint=beef
cc33 hung

";
        let set = super::bad_under(listed, "f00d");
        assert!(set.contains("aa11"));
        assert!(!set.contains("bb22") && !set.contains("cc33"));
        assert_eq!(set.len(), 1);
    }

    /// A worker that ended once on a pipeline leaves it to be made in play; twice, it is left out.
    #[test]
    fn one_other_failure_does_not_leave_a_pipeline_out() {
        let once = "dd44 exit code: 0xc0000005 fingerprint=f00d\n";
        assert!(super::bad_under(once, "f00d").is_empty());
        let twice = format!("{once}{once}");
        assert!(super::bad_under(&twice, "f00d").contains("dd44"));
    }
}

/// The title pipeline with `key` took `ms` to make.
pub(crate) fn note_time(key: &str, ms: u64) {
    if ms < SLOW_MS {
        return;
    }
    let mut slow = slow_ones();
    let known = slow.get_or_insert_default().entry(key.to_owned()).or_insert(0);
    if ms > *known {
        *known = ms;
        // With the next save of the early list.
        USED_CHANGED.store(true, Ordering::Relaxed);
    }
}

/// Title pipeline keys requested by draws or dispatches, each with the last
/// run that asked for it ([`Used`]).
static USED: Mutex<Option<Used>> = Mutex::new(None);
static USED_CHANGED: AtomicBool = AtomicBool::new(false);

/// The early list as this run keeps it: this run's number (one more than the
/// highest in the file), and each key with the last run that asked for it.
struct Used {
    run: u32,
    keys: HashMap<String, u32>,
}

/// Runs a key stays in the early list after the last one that asked for it
/// (`VICTORY_EARLY_KEEP_RUNS`; 0: for good, as before).
///
/// Why: the list only ever grew. Every place ever visited added its
/// pipelines, and each start makes all of them while the title loads and
/// keeps them, so every launch started more than the one before; the list,
/// with what it costs, went back only when the cache was emptied (#164:
/// "slower with each launch, until the caches are rebuilt").
fn keep_runs() -> u32 {
    static RUNS: OnceLock<u32> = OnceLock::new();
    *RUNS.get_or_init(|| std::env::var("VICTORY_EARLY_KEEP_RUNS").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(5))
}

/// The lines of an early list: `key run`, or `key` alone (a list of an
/// earlier build: run 0). This run's number is one more than the highest.
fn parse_used(listed: &str) -> Used {
    let mut keys = HashMap::new();
    let mut highest: u32 = 0;
    for line in listed.lines().map(str::trim).filter(|l| !l.is_empty()) {
        let (key, run) = match line.split_once(' ') {
            Some((key, run)) => (key, run.trim().parse().unwrap_or(0)),
            None => (line, 0),
        };
        highest = highest.max(run);
        let at = keys.entry(key.to_owned()).or_insert(run);
        *at = (*at).max(run);
    }
    Used { run: highest.saturating_add(1), keys }
}

/// The lines to write: the keys asked for within the last [`keep_runs`] runs
/// (this one counted), each with its run.
fn kept_lines(used: &Used, keep: u32) -> Vec<String> {
    let mut lines: Vec<String> = used
        .keys
        .iter()
        .filter(|&(_, &run)| keep == 0 || used.run - run.min(used.run) < keep)
        .map(|(key, run)| format!("{key} {run}"))
        .collect();
    lines.sort_unstable();
    lines
}

/// Whether no title pipeline was listed to start early when the list was
/// first read: a first start, or the first after the cache was emptied.
static COLD: OnceLock<bool> = OnceLock::new();

/// A first start ([`COLD`]): every pipeline a place draws with is made when
/// a draw first wants it.
pub(crate) fn cold_start() -> bool {
    COLD.get().copied().unwrap_or(false)
}

fn used() -> std::sync::MutexGuard<'static, Option<Used>> {
    let mut used = USED.lock().unwrap_or_else(|e| e.into_inner());
    if used.is_none() {
        // The list with runs; without it (the first start of this version on the folder) the
        // plain one an earlier version wrote, whose keys still start early. That start is
        // counted as a first start all the same ([`cold_start`]): every host pipeline is made
        // again for this version's translations, and the first-start hold applies.
        let runs = DIR.get().and_then(|d| std::fs::read_to_string(d.join(EARLY_RUNS_FILE)).ok());
        let upgraded = runs.is_none();
        let listed = runs
            .or_else(|| DIR.get().and_then(|d| std::fs::read_to_string(d.join(EARLY_FILE)).ok()))
            .unwrap_or_default();
        let list = parse_used(&listed);
        let keep = keep_runs();
        let kept = list.keys.values().filter(|&&run| keep == 0 || list.run - run.min(list.run) <= keep).count();
        tracing::info!(
            pipelines = list.keys.len(),
            asked_for_lately = kept,
            run = list.run,
            keep_runs = keep,
            first_of_this_version = upgraded && !list.keys.is_empty(),
            "title pipelines to start early (VICTORY_EARLY_KEEP_RUNS: runs a pipeline no run asks for stays listed)"
        );
        let _ = COLD.set(list.keys.is_empty() || upgraded);
        *used = Some(list);
    }
    used
}

/// Whether the title pipeline with `key` was requested in this or an earlier run.
///
/// `VICTORY_EARLY_ALL=1`: every title pipeline is started at creation,
/// requested before or not, so that the driver's own cache holds it for
/// later runs.
pub(super) fn early_all() -> bool {
    static ALL: OnceLock<bool> = OnceLock::new();
    *ALL.get_or_init(|| std::env::var_os("VICTORY_EARLY_ALL").is_some_and(|v| v == "1"))
}

pub(super) fn offline_warming() -> bool { WARMING.load(Ordering::Relaxed) }

/// Only actual requests from recent runs qualify; EARLY_ALL is not usage.
pub(super) fn recently_used(key: &str, runs: u32) -> bool {
    used().as_ref().is_some_and(|s| s.keys.get(key).is_some_and(|&at|
        s.run.saturating_sub(at) <= runs))
}

pub(crate) fn wanted_early(key: &str) -> bool {
    if early_all() {
        return true;
    }
    used().as_ref().is_some_and(|s| s.keys.contains_key(key))
}

/// A draw or dispatch requested the title pipeline with `key`: listed, or
/// marked as asked for by this run.
pub(crate) fn note_used(key: &str) {
    let mut used = used();
    let list = used.get_or_insert_with(|| Used { run: 1, keys: HashMap::new() });
    let run = list.run;
    let full = list.keys.len() >= EARLY_MAX;
    match list.keys.get_mut(key) {
        Some(at) if *at < run => {
            *at = run;
            USED_CHANGED.store(true, Ordering::Relaxed);
        }
        Some(_) => {}
        None if !full => {
            list.keys.insert(key.to_owned(), run);
            USED_CHANGED.store(true, Ordering::Relaxed);
        }
        None => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An early list of an earlier build (keys alone) counts as run 0; a key
    /// no run asked for within the runs kept is left out when written, one
    /// asked for again is kept with this run's number.
    #[test]
    fn the_early_list_forgets_pipelines_no_run_asks_for() {
        let old = parse_used("a\nb\n\n");
        assert_eq!(old.run, 1);
        assert_eq!(old.keys.get("a"), Some(&0));
        let mut list = parse_used("a 3\nb 9\nc 10\nc 7\n");
        assert_eq!(list.run, 11);
        assert_eq!(list.keys.get("c"), Some(&10));
        list.keys.insert("a".into(), list.run);
        assert_eq!(kept_lines(&list, 5), ["a 11", "b 9", "c 10"]);
        assert_eq!(kept_lines(&list, 2), ["a 11", "c 10"]);
        assert_eq!(kept_lines(&list, 0).len(), 3);
    }

    /// A library is rebuilt when it holds at least twice what the last run
    /// used, and enough pipelines for it to matter; not without counts.
    #[test]
    fn a_library_far_larger_than_a_run_uses_is_rebuilt() {
        assert!(!rebuild_by_counts(0, 0));
        assert!(!rebuild_by_counts(50_000, 0), "no run counted yet");
        assert!(!rebuild_by_counts(1_999, 100), "too few to matter");
        assert!(rebuild_by_counts(4_000, 2_000));
        assert!(!rebuild_by_counts(3_999, 2_000));
        let dir = std::env::temp_dir().join(format!("library-counts-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        assert_eq!(read_counts(&dir), (0, 0));
        std::fs::write(dir.join(COUNT_FILE), "8123 2500").unwrap();
        assert_eq!(read_counts(&dir), (8123, 2500));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn stage46_static_sampler_scope_preserves_bypass() {
        if static_samplers_kept() { return; }
        let _guard = with_static_samplers(true);
        assert!(!blob_allowed());
        assert!(STATIC_SAMPLERS.get());
    }

    #[test]
    fn library_names_preserve_the_length_framing_at_the_buffer_limit() {
        // One compute stage plus four u64 lengths and the seven-byte kind.
        const OVERHEAD: usize = 4 * 8 + 7;
        for size in [8191, 8192, 8193] {
            let shader = vec![0x5a; size - OVERHEAD];
            let mut expected = blake3::Hasher::new();
            for part in [b"compute".as_slice(), &[], shader.as_slice(), &[]] {
                expected.update(&(part.len() as u64).to_le_bytes());
                expected.update(part);
            }
            assert_eq!(name("compute", &[], &[&shader], ""), expected.finalize().to_hex()[..32]);
        }
    }

    #[test]
    fn names_change_with_what_goes_into_the_pipeline() {
        let a = name("graphics", b"root", &[b"vs", b"ps"], "state");
        // A name from the previous writer must still load from disk.
        assert_eq!(a, "9402d2bc73e94e1548e2a550a55f878f");
        assert_ne!(a, name("graphics", b"root", &[b"vs", b"ps2"], "state"));
        assert_ne!(a, name("graphics", b"root", &[b"vs", b"ps"], "state2"));
        assert_ne!(a, name("graphics", b"root2", &[b"vs", b"ps"], "state"));
        assert_ne!(a, name("mesh", b"root", &[b"vs", b"ps"], "state"));
        // Parts do not run into each other.
        assert_ne!(a, name("graphics", b"root", &[b"vsp", b"s"], "state"));
    }

    /// A pipeline with static samplers is made, not looked up in the library
    /// (with or without a host); the guard gives the setting back.
    #[test]
    fn pipelines_with_static_samplers_skip_the_library() {
        let looked = std::cell::Cell::new(false);
        {
            let _guard = with_static_samplers(true);
            let made = pipeline(
                "with static samplers",
                |_, _| {
                    looked.set(true);
                    Err(windows::core::Error::empty())
                },
                || Err(windows::core::Error::empty()),
            );
            assert!(made.is_err());
            assert!(!looked.get(), "the library was asked");
            {
                let _inner = with_static_samplers(false);
                assert!(!STATIC_SAMPLERS.get());
            }
            assert!(STATIC_SAMPLERS.get());
        }
        assert!(!STATIC_SAMPLERS.get());
    }

    #[test]
    fn a_rejected_blob_gives_an_empty_library() {
        let Some(device) = crate::host::host().and_then(|h| h.device.cast::<ID3D12Device1>().ok()) else {
            return; // no host GPU here
        };
        for blob in [Blob::None, Blob::Held(b"not a pipeline library".repeat(16))] {
            let library = open(&device, blob).expect("an empty library");
            // SAFETY: queries and serialization on a live library into its
            // exact-sized destination.
            let size = unsafe { library.library.GetSerializedSize() };
            assert!(size > 0);
            assert!(matches!(library._blob, Blob::None));
            let mut bytes = vec![0; size];
            unsafe { library.library.Serialize(&mut bytes) }.expect("serialize");
            let reopened = open(&device, Blob::Held(bytes)).expect("reopen");
            assert!(matches!(reopened._blob, Blob::Held(_)), "serialized blob was rejected");
        }
    }

    /// A mapped file reads as the file's bytes, a file written through a
    /// mapping holds what was written, and the library's file can be
    /// replaced while it is mapped (or the new one waits as the next).
    #[test]
    fn the_library_file_is_mapped_and_replaced() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(LIBRARY_FILE);
        assert!(matches!(Blob::of(dir.path()), Blob::None), "no file yet");
        std::fs::write(&path, b"").unwrap();
        assert!(matches!(Blob::of(dir.path()), Blob::None), "an empty file");
        let old: Vec<u8> = (0..200_000u32).map(|i| i as u8).collect();
        std::fs::write(&path, &old).unwrap();
        let blob = Blob::of(dir.path());
        assert!(matches!(blob, Blob::Mapped(_)) || !mapped());
        assert_eq!(blob.bytes(), &old[..]);
        // A save while the old file is mapped.
        let tmp = path.with_extension("tmp");
        let new: Vec<u8> = (0..300_000u32).map(|i| (i * 7) as u8).collect();
        {
            let mut file = Mapped::create(&tmp, new.len()).expect("a new file, mapped");
            file.bytes_mut().copy_from_slice(&new);
        }
        assert_eq!(std::fs::read(&tmp).unwrap(), new);
        replace_library(dir.path(), &tmp).unwrap();
        assert!(!tmp.exists());
        // The mapping still reads the old library.
        assert_eq!(blob.bytes(), &old[..]);
        drop(blob);
        // The next start reads the new one, wherever the save left it.
        assert_eq!(Blob::of(dir.path()).bytes(), &new[..]);
        assert!(!dir.path().join(NEXT_FILE).exists());
    }

    #[test]
    fn the_cache_writer_releases_its_claim_when_the_handle_closes() {
        let dir = tempfile::tempdir().unwrap();
        let writer = claim_cache(dir.path()).unwrap();
        assert!(claim_cache(dir.path()).is_err());
        drop(writer);
        assert!(claim_cache(dir.path()).is_ok());
    }

    #[test]
    fn a_save_replaces_the_pending_snapshot_if_one_exists() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(LIBRARY_FILE);
        let pending = dir.path().join(NEXT_FILE);
        let tmp = path.with_extension("tmp");
        std::fs::write(&path, b"original").unwrap();
        std::fs::write(&pending, b"pending").unwrap();
        std::fs::write(&tmp, b"latest").unwrap();
        replace_library(dir.path(), &tmp).unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"original");
        assert_eq!(std::fs::read(&pending).unwrap(), b"latest");
        assert_eq!(Blob::of(dir.path()).bytes(), b"latest");
    }

    /// The bytes at `at` of the pattern the test below writes.
    fn pattern(at: usize, out: &mut [u8]) {
        for (i, word) in out.chunks_exact_mut(4).enumerate() {
            let v = ((at / 4 + i) as u32).wrapping_mul(2_654_435_761).wrapping_add(1);
            word.copy_from_slice(&v.to_le_bytes());
        }
    }

    /// A file of `len` bytes (whole MiB) of [`pattern`], written past the
    /// system's cache: none of its pages is in memory afterwards. False
    /// where the folder's file system does not take such writes.
    fn write_uncached(path: &std::path::Path, len: usize) -> bool {
        use std::io::Write;
        use std::os::windows::fs::OpenOptionsExt;
        // FILE_FLAG_NO_BUFFERING | FILE_FLAG_WRITE_THROUGH
        const UNCACHED: u32 = 0x2000_0000 | 0x8000_0000;
        const CHUNK: usize = 1 << 20;
        let Ok(mut file) = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .custom_flags(UNCACHED)
            .open(path)
        else {
            return false;
        };
        // Such writes want a buffer on a sector boundary.
        let mut store = vec![0u8; CHUNK + 4096];
        let start = store.as_ptr().align_offset(4096);
        for at in (0..len).step_by(CHUNK) {
            let chunk = &mut store[start..start + CHUNK];
            pattern(at, chunk);
            if file.write_all(chunk).is_err() {
                return false;
            }
        }
        true
    }

    /// The device loss of runs 72, 73 and 82: the library's file is
    /// replaced while it is mapped, and pages of the mapping that were not
    /// in memory then are read afterwards (in the runs: pages the trim let
    /// go and Windows gave to something else). With the file's handle kept
    /// open they still read as the old file. (With it closed, as before,
    /// all but the first few read as zeros on the PC this was found on.)
    #[test]
    fn a_replaced_library_file_still_reads_from_the_disk() {
        const LEN: usize = 8 << 20;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(LIBRARY_FILE);
        if !write_uncached(&path, LEN) {
            return; // no uncached writes here: nothing to show
        }
        let mapped = Mapped::open_holding(&path, true).expect("the file, mapped");
        // A save: the new library, renamed over the mapped one.
        let tmp = path.with_extension("tmp");
        {
            let mut file = Mapped::create(&tmp, LEN).expect("a new file, mapped");
            file.bytes_mut().fill(0xEE);
        }
        replace_library(dir.path(), &tmp).unwrap();
        // Every page of the old mapping, read for the first time now.
        let mut expected = vec![0u8; 4096];
        for (page, bytes) in mapped.bytes().chunks(4096).enumerate() {
            pattern(page * 4096, &mut expected);
            assert!(bytes == &expected[..], "page {page} of the replaced library no longer reads as the old file");
        }
    }

    #[test]
    fn concurrent_write_atomically_never_fails_or_truncates() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("host-pipelines.bin");
        let threads: Vec<_> = (0..4)
            .map(|t| {
                let target = target.clone();
                std::thread::spawn(move || {
                    let payload = vec![b'a' + t as u8; 4096];
                    for _ in 0..30 {
                        write_atomically(&target, &payload).unwrap();
                    }
                })
            })
            .collect();
        for t in threads {
            t.join().unwrap();
        }
        let final_bytes = std::fs::read(&target).unwrap();
        assert_eq!(final_bytes.len(), 4096);
        assert!(final_bytes.iter().all(|&b| b == final_bytes[0]));
    }
}
