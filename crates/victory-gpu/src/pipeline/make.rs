//! Host pipelines are made by workers, not by the title thread that first
//! records a draw with them. Translating a shader and the host driver's
//! compile take from milliseconds to seconds each (structurisation of the
//! biggest compute programs ~0.4 s, some driver compiles 3.4 s), and
//! the title's first world frame wants over 1,200 new pipelines: made
//! on its recording threads, that frame took more than 30 s and the
//! title's GPU watchdog ended the run (decision 0007, "Pipelines made off
//! the title's threads").
//!
//! A first use queues the pipeline and waits for it within a budget per
//! frame, so the cheap ones (menus, one-off passes such as a colour-grading
//! bake) are there at once as before; past the budget a draw or dispatch
//! whose pipeline is not ready is dropped, as an untranslated one is.
//!
//! The default budget is 500 ms per title frame, shared by every thread
//! (`VICTORY_PIPELINE_WAIT_MS`), as in 0.8.2. At 100 ms more draws were
//! dropped while being made than at 500; with every draw waiting up to 10 s
//! (`VICTORY_PIPELINE_WAIT_ALL=1`, on by default in 0.8.3) a cold cache held
//! frames for seconds, for minutes on end. Passes over the screen (no vertex
//! input, no depth) have workers and a longer budget of their own
//! ([`screen_budget`]): the title fills its lighting tables with such draws
//! once, at the world's first frame, and behind a world's worth of pipelines
//! they were dropped; that run had no lamps and no diffuse light to its end
//! (Belobug 18e57db8 found the same).
//!
//! A pipeline waited for goes to the front of the workers' queue. One whose
//! wait ran out unmade is not waited for again: its draws are dropped until
//! a worker has made it, rather than holding frame after frame
//! (`VICTORY_PIPELINE_REWAIT=1`: waited for again, as before). All waits of
//! a frame together are capped ([`frame_cap`]); a line says when a frame was
//! held 5 s and 15 s, and every 10 s a line sums the waits.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock, Weak};
use std::time::{Duration, Instant};

use super::Shader;
use super::host::{GraphicsState, HostPipeline};

/// What a host pipeline is made from, and the host pipeline once made.
pub(crate) struct Pending {
    shaders: Vec<Arc<Shader>>,
    pub(crate) graphics: Option<Box<GraphicsState>>,
    queue_state: AtomicU8,
    /// Taken by a worker from [`Queue::slow`].
    was_slow: AtomicBool,
    made: OnceLock<Option<HostPipeline>>,
    // Serializes experimental discardable warmups with synchronous callers.
    make_gate: Mutex<()>,
    completion: Completion,
    /// What identifies it across runs (shader containers and state), and
    /// whether a draw or dispatch has requested it yet.
    key: String,
    used: AtomicBool,
    /// A pass over the screen ([`GraphicsState::screen_pass`]) or a confirmed
    /// opening-scene / bake producer that must never sit behind cold RT shaders.
    screen: bool,
    /// Confirmed first-scene / bake producer prepared early even on a cold cache.
    scene_input: bool,
    /// A program of the faces' blend-shape map (the title profile's `face_shapes`): the title
    /// dispatches it once per head, so it is made at its first use, waited for whole, rather
    /// than let a frame's wait budget run out on it (which lost the face for the scene).
    face_shapes: bool,
    /// Why this pipeline is intentionally skipped (e.g. RT resolve without BVH).
    left_out: Option<&'static str>,
    /// A wait for it ran out before it was made: not waited for again ([`wait`]).
    timed_out: AtomicBool,
    /// Moved to the front of the queue once already ([`hurry`]).
    hurried: AtomicBool,
}

fn named(shaders: &[Arc<Shader>], name: crate::ambient::Name) -> bool {
    shaders.iter().any(|s| s.stage == "compute" && crate::ambient::holds(&s.container, name))
}

/// Whether `shaders` hold a compute program the title profile names for
/// `role` ([`crate::title::name`]; none without one).
fn named_role(shaders: &[Arc<Shader>], role: &str) -> bool {
    crate::title::name(role).is_some_and(|name| named(shaders, name))
}

/// Shader hashes whose pipelines are left out in every build: those of the
/// title profile's `leave_out` role (not with `VICTORY_LEAVE_OUT_PROFILE=0`, to
/// run them without another profile), those of its `water.leave_out` role with
/// `VICTORY_WATER_LEAVE_OUT=1`, and those named in `VICTORY_LEAVE_OUT=<16 hex
/// digits>[,..]` (`VICTORY_SKIP_PIPELINES` does the same in diagnostics builds
/// only). A program a 32-lane host runs only through waves that meet by
/// spinning took 11.85 ms of the card a frame in a timing run (2026-11-26).
fn leave_out() -> &'static [String] {
    static HASHES: OnceLock<Vec<String>> = OnceLock::new();
    HASHES.get_or_init(|| {
        let mut all: Vec<String> = std::env::var("VICTORY_LEAVE_OUT")
            .unwrap_or_default()
            .split(',')
            .map(|h| h.trim().to_ascii_lowercase())
            .filter(|h| h.len() == 16 && h.bytes().all(|b| b.is_ascii_hexdigit()))
            .collect();
        if std::env::var_os("VICTORY_LEAVE_OUT_PROFILE").is_none_or(|v| v != "0") {
            all.extend(crate::title::hashes("leave_out").iter().cloned());
        }
        if std::env::var_os("VICTORY_WATER_LEAVE_OUT").is_some_and(|v| v == "1") {
            all.extend(crate::title::hashes("water.leave_out").iter().cloned());
        }
        all.sort();
        all.dedup();
        // What the profile's pipeline roles hold, said once: an empty role's rule names no
        // pipeline (0.8.3 said nothing, and a run without a profile looked the same in the
        // log as one with it).
        let n = |role: &str| crate::title::hashes(role).len() + usize::from(crate::title::name(role).is_some());
        let profile = victory_profile::get().is_some();
        tracing::info!(
            profile,
            left_out = all.len(),
            profile_left_out = n("leave_out"),
            rt_resolve = n("rt_resolve"),
            scene_input = n("scene_input"),
            bake = n("bake"),
            "pipelines named for leaving out, hit resolves, first-scene inputs and bakes (0: that role is empty, its rule names no pipeline)"
        );
        if all.is_empty() && !profile {
            tracing::warn!(
                "no pipeline is left out by name: no title profile is loaded and VICTORY_LEAVE_OUT is not set (the launcher sets it to the two costliest without a profile)"
            );
        }
        all
    })
}

fn left_out(shaders: &[Arc<Shader>]) -> Option<&'static str> {
    if !leave_out().is_empty() && shaders.iter().any(|s| leave_out().contains(&s.hash)) {
        return Some("named in VICTORY_LEAVE_OUT or the title profile, left out");
    }
    static SKIP_RT_RESOLVE: OnceLock<bool> = OnceLock::new();
    let skip_rt = *SKIP_RT_RESOLVE.get_or_init(|| {
        let builder = std::env::var_os("VICTORY_BVH_BUILDER").is_some_and(|v| v == "1");
        if builder {
            return false;
        }
        // Without BVH, ~1,000 hit-resolve shaders shade no hits while
        // clogging the cold compiler queue; skip unless VICTORY_RT_RESOLVE=1.
        std::env::var_os("VICTORY_RT_RESOLVE").is_none_or(|v| v == "0")
    });
    if skip_rt && named_role(shaders, "rt_resolve") {
        return Some("shades ray-tracing hits without BVH, left out");
    }
    if skip_rt && walks_left_out() && shaders.iter().any(|s| s.walks_structures()) {
        let n = WALKS_LEFT_OUT.fetch_add(1, Ordering::Relaxed) + 1;
        if n <= 3 || n.is_power_of_two() {
            tracing::info!(
                pipelines = n,
                hashes = %shaders.iter().map(|s| s.hash.as_str()).collect::<Vec<_>>().join(","),
                "a compute pipeline that walks ray-tracing structures is left out: none is built"
            );
        }
        return Some("walks ray-tracing structures while none is built, left out");
    }
    // The screen probes' ray activation runs without the structure builder
    // too: left out, the probes kept stale values and surfaces lit mostly by
    // them took a magenta or violet cast (papers on a wall, irises), at no
    // frame-rate gain (bisected and measured by a tester, issue #2 of the
    // public repository, 2026-11-27). `VICTORY_ACTIVATE_RAYS=0`: left out,
    // as before.
    static SKIP_ACTIVATE_RAYS: OnceLock<bool> = OnceLock::new();
    let skip_activate =
        *SKIP_ACTIVATE_RAYS.get_or_init(|| std::env::var_os("VICTORY_ACTIVATE_RAYS").is_some_and(|v| v == "0"));
    if skip_activate && named_role(shaders, "probe_ray_activation") {
        return Some("ray activation shader without BVH, left out");
    }
    None
}

/// Pipelines left out by [`walks_left_out`]'s rule since the start.
static WALKS_LEFT_OUT: AtomicU64 = AtomicU64::new(0);

/// Whether compute programs that walk ray-tracing structures
/// ([`Shader::walks_structures`]) are left out while none is built: when no
/// title profile names the hit-resolve programs (its `rt_resolve` role), a
/// rule that names no title stands in for it. Asked only while the builder
/// is off and `VICTORY_RT_RESOLVE` is not 1 (see [`left_out`]); not with
/// hardware ray tracing asked for (`VICTORY_HW_RT=1`: the host builds the
/// structures), nor with `VICTORY_RT_WALKS=1`. Such a program finds nothing
/// in memory no builder wrote, and ends every walk at its first node
/// (`victory_shader::bvh::user_node`). v0.8.2 left out some 700 hit-resolve
/// dispatches a frame by name; 0.8.3 without a profile none, and their
/// pipelines joined the cold compile queue.
/// Said once.
fn walks_left_out() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let profile_names_them = crate::title::name("rt_resolve").is_some() || !crate::title::hashes("rt_resolve").is_empty();
        let asked = std::env::var_os("VICTORY_RT_WALKS").is_some_and(|v| v == "1");
        let on = !profile_names_them && !crate::hwrt::asked() && !asked;
        tracing::info!(
            on,
            profile_names_them,
            "compute programs that walk ray-tracing structures: left out while none is built, unless the title profile names the hit resolves (VICTORY_RT_WALKS=1 runs them)"
        );
        on
    })
}

/// Confirmed first-scene producers (the title profile's `scene_input` role)
/// and the bake's pixel shaders (`bake`, or a bake's shape drawn with it this
/// run: `Shader::mark_bake`). Prepare these at creation even on a cold launch
/// so first scenes and bakes never miss their first frame.
fn scene_input(shaders: &[Arc<Shader>]) -> bool {
    shaders.iter().any(|s| {
        crate::title::plays(&s.hash, "scene_input") || crate::title::plays(&s.hash, "bake") || s.shape_bake()
    })
}

// SAFETY: D3D12 objects are free-threaded; the graphics state (whose input
// elements point into its own names) is only read after creation.
unsafe impl Send for Pending {}
// SAFETY: as above.
unsafe impl Sync for Pending {}

impl Pending {
    pub(crate) fn new(shaders: Vec<Arc<Shader>>, graphics: Option<Box<GraphicsState>>) -> Pending {
        let mut key = blake3::Hasher::new();
        for s in &shaders {
            key.update(s.stage.as_bytes());
            key.update(s.hash.as_bytes());
        }
        key.update(graphics.as_ref().map(|g| g.describe()).unwrap_or_default().as_bytes());
        let face_shapes = face_shapes_first_use() && shaders.iter().any(|s| crate::title::plays(&s.hash, "face_shapes"));
        let scene_input = face_shapes || scene_input(&shaders);
        let screen = (graphics.as_ref().is_some_and(|g| g.screen_pass())
            && shaders.iter().all(|s| s.stage != "mesh"))
            || scene_input;
        let key = key.finalize().to_hex()[..32].to_owned();
        let left_out = left_out(&shaders).or_else(|| super::library::bad(&key).then_some("named in warm-bad.txt, left out"));
        Pending {
            screen,
            scene_input,
            face_shapes,
            left_out,
            shaders,
            graphics,
            queue_state: AtomicU8::new(NOT_QUEUED),
            was_slow: AtomicBool::new(false),
            made: OnceLock::new(),
            make_gate: Mutex::new(()),
            completion: Completion::default(),
            key,
            used: AtomicBool::new(false),
            timed_out: AtomicBool::new(false),
            hurried: AtomicBool::new(false),
        }
    }

    fn discard_warm(&self) -> bool {
        self.graphics.is_some() && !self.screen && !self.scene_input
            && !self.used.load(Ordering::Relaxed)
            && self.queue_state.load(Ordering::Relaxed) == MAKING
    }

    pub(super) fn key(&self) -> &str {
        &self.key
    }

    fn make(&self) {
        if stage63_on() { self.make_stock(None); } else { self.make_impl(false); }
    }

    fn make_worker(self: &Arc<Self>) {
        if stage63_on() { self.make_stock(Some(self)); } else { self.make_impl(true); }
    }

    // Only unasked, ordinary graphics pipelines enter reclaimable stock.
    // A first ask and all stock transitions share QUEUE; the immutable
    // published result can still be borrowed by existing recording code.
    fn make_stock(&self, owner: Option<&Arc<Self>>) {
        let _making = self.make_gate.lock().unwrap_or_else(|e| e.into_inner());
        if self.made.get().is_some() { return; }
        if owner.is_none() {
            let mut q = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
            if q.promote_stock(self) {
                drop(q);
                self.completion.notify();
                return;
            }
        }
        if owner.is_some() && self.graphics.is_some() && !self.screen && !self.scene_input {
            let room = stage63_room();
            let q = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
            if self.discard_warm() && (!room || q.stock.len() >= stage63_limit()) {
                self.queue_state.store(NOT_QUEUED, Ordering::Relaxed);
                STOCK_DEFERRED.fetch_add(1, Ordering::Relaxed);
                return;
            }
        }
        let began = Instant::now();
        let made = HostPipeline::new(&self.shaders, self.graphics.as_deref());
        super::library::note_time(&self.key, began.elapsed().as_millis() as u64);
        // Do not acquire the history or memory-policy locks under QUEUE.
        let retain = owner.is_some() && self.graphics.is_some() && !self.screen
            && stage63_room() && super::library::recently_used(&self.key, stage63_runs());
        let mut q = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(owner) = owner {
            if made.is_some() && self.discard_warm() {
                if retain && !STOCK_LOW.load(Ordering::Relaxed) && q.stock.len() < stage63_limit() {
                    q.stock.push(Arc::downgrade(owner), made.expect("checked successful creation"));
                    STOCK_HELD.fetch_add(1, Ordering::Relaxed);
                    STOCK_PEAK.fetch_max(q.stock.len() as u64, Ordering::Relaxed);
                } else {
                    self.queue_state.store(NOT_QUEUED, Ordering::Relaxed);
                    STOCK_RELEASED.fetch_add(1, Ordering::Relaxed);
                    drop(q);
                    drop(made); // Driver destruction must not hold the queue lock.
                }
                return;
            }
        }
        // Compute, screen/bake, requested graphics, and creation failures
        // retain the old permanent publication contract.
        let _ = self.made.set(made);
        drop(q);
        self.completion.notify();
    }

    fn make_impl(&self, worker: bool) {
        if lazy_pso() {
            let _making = self.make_gate.lock().unwrap_or_else(|e| e.into_inner());
            if self.made.get().is_some() { return; }
            let began = Instant::now();
            super::blob_cache::begin();
            let made = HostPipeline::new(&self.shaders, self.graphics.as_deref());
            super::library::note_time(&self.key, began.elapsed().as_millis() as u64);
            if worker && made.is_some() && super::blob_cache::durable() {
                // A first request and this decision share the queue lock.
                // An ask before this decision keeps the PSO; one after it
                // sees NOT_QUEUED and queues a new creation. Never discard
                // compute, screen, first-scene or previously requested work.
                let queue = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
                if self.discard_warm() {
                    self.queue_state.store(NOT_QUEUED, Ordering::Relaxed);
                    drop(queue);
                    drop(made);
                    let n = RELEASED_WARM.fetch_add(1, Ordering::Relaxed) + 1;
                    if n.is_power_of_two() {
                        tracing::info!(released = n, "stage46 unrequested warm PSOs released (cumulative)");
                    }
                    return;
                }
            }
            let _ = self.made.set(made);
            self.completion.notify();
            return;
        }
        let mut published = false;
        self.made.get_or_init(|| {
            let began = Instant::now();
            let made = HostPipeline::new(&self.shaders, self.graphics.as_deref());
            super::library::note_time(&self.key, began.elapsed().as_millis() as u64);
            published = true;
            made
        });
        if published {
            self.completion.notify();
        }
    }
}

// Larp's drawn-pipeline residency idea, adapted to Foxhound's aged key
// list. Unlike a permanently published warm PSO, this stock can be freed
// after the commit guard trips. No raw COM pointers escape the stock.
static STOCK_HELD: AtomicU64 = AtomicU64::new(0);
static STOCK_PROMOTED: AtomicU64 = AtomicU64::new(0);
static STOCK_DEFERRED: AtomicU64 = AtomicU64::new(0);
static STOCK_RELEASED: AtomicU64 = AtomicU64::new(0);
static STOCK_EVICTED: AtomicU64 = AtomicU64::new(0);
static STOCK_PEAK: AtomicU64 = AtomicU64::new(0);

fn stage63_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("VICTORY_STAGE63_HOT_PSO"))
        && !super::library::offline_warming()
}

fn stage63_limit() -> usize {
    static LIMIT: OnceLock<usize> = OnceLock::new();
    *LIMIT.get_or_init(|| std::env::var("VICTORY_STAGE63_HOT_LIMIT").ok()
        .and_then(|v| v.parse::<usize>().ok()).unwrap_or(1024).min(8192))
}

fn stage63_runs() -> u32 {
    static RUNS: OnceLock<u32> = OnceLock::new();
    *RUNS.get_or_init(|| std::env::var("VICTORY_STAGE63_HOT_RUNS").ok()
        .and_then(|v| v.parse::<u32>().ok()).unwrap_or(2).clamp(1, 32))
}

fn stock_room(headroom: Option<(u64, u64)>, was_low: bool) -> bool {
    // Reopen above a higher threshold so a fluctuating budget does not
    // repeatedly discard and refill stock. Use current OS commit, not
    // speculative pagefile growth. Unknown headroom fails closed.
    headroom.is_some_and(|(commit, physical)| {
        commit >= (if was_low { 5_u64 << 30 } else { 4_u64 << 30 })
            && physical >= (if was_low { 1536_u64 << 20 } else { 1024_u64 << 20 })
    })
}

static STOCK_LOW: AtomicBool = AtomicBool::new(false);
fn stage63_room() -> bool {
    let headroom = crate::residency::pipeline_stock_headroom();
    let was_low = STOCK_LOW.fetch_update(Ordering::Relaxed, Ordering::Relaxed,
        |was| Some(!stock_room(headroom, was))).expect("update always returns Some");
    let room = stock_room(headroom, was_low);
    if was_low != !room {
        let (commit, physical) = headroom.unwrap_or((0, 0));
        tracing::info!(room, commit_mib = commit >> 20, physical_mib = physical >> 20,
            "stage63 speculative pipeline pressure changed");
    }
    room
}

// Weak owner identity prevents address reuse until the entry is removed.
// Generic payload permits lifetime/queue tests without a D3D12 device.
struct WarmStock<T> { entries: Vec<(Weak<Pending>, T)> }
impl<T> WarmStock<T> {
    const fn new() -> Self { Self { entries: Vec::new() } }
    fn len(&self) -> usize { self.entries.len() }
    fn push(&mut self, p: Weak<Pending>, value: T) { self.entries.push((p, value)); }
    fn take(&mut self, p: &Pending) -> Option<T> {
        let at = self.entries.iter().position(|(owner, _)| std::ptr::eq(owner.as_ptr(), p))?;
        Some(self.entries.swap_remove(at).1)
    }
    // Caller owns QUEUE, which serializes first use, worker publication,
    // eviction, and requeue. Return payloads for destruction outside it.
    fn evict(&mut self, pressure: bool) -> Vec<T> {
        let mut removed = Vec::new();
        let mut i = 0;
        while i < self.entries.len() {
            if pressure || self.entries[i].0.strong_count() == 0 {
                let (owner, value) = self.entries.swap_remove(i);
                if let Some(p) = owner.upgrade() {
                    debug_assert!(p.discard_warm());
                    p.queue_state.store(NOT_QUEUED, Ordering::Relaxed);
                }
                removed.push(value);
            } else { i += 1; }
        }
        removed
    }
}

fn trim_stock() {
    let pressure = !stage63_room();
    let (removed, held) = {
        let mut q = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
        let removed = q.stock.evict(pressure);
        (removed, q.stock.len())
    };
    let n = removed.len() as u64;
    drop(removed);
    STOCK_EVICTED.fetch_add(n, Ordering::Relaxed);
    static LAST: AtomicU64 = AtomicU64::new(u64::MAX);
    let total = STOCK_HELD.load(Ordering::Relaxed) + STOCK_DEFERRED.load(Ordering::Relaxed)
        + STOCK_RELEASED.load(Ordering::Relaxed) + STOCK_PROMOTED.load(Ordering::Relaxed)
        + STOCK_EVICTED.load(Ordering::Relaxed);
    if LAST.swap(total, Ordering::Relaxed) != total {
        tracing::info!(held, peak = STOCK_PEAK.load(Ordering::Relaxed),
            stocked = STOCK_HELD.load(Ordering::Relaxed), promoted = STOCK_PROMOTED.load(Ordering::Relaxed),
            deferred = STOCK_DEFERRED.load(Ordering::Relaxed), released = STOCK_RELEASED.load(Ordering::Relaxed),
            evicted = STOCK_EVICTED.load(Ordering::Relaxed), pressure, "stage63 hot pipeline stock");
    }
}

fn start_stock_monitor() -> bool {
    static RUNNING: OnceLock<bool> = OnceLock::new();
    *RUNNING.get_or_init(|| {
        tracing::info!(limit = stage63_limit(), recent_runs = stage63_runs(),
            "stage63 hot pipeline stock enabled (4 GiB commit / 1 GiB physical floors)");
        std::thread::Builder::new().name("victory-pso-stock".into()).spawn(|| {
            use windows::Win32::System::Threading::*;
            // SAFETY: only this maintenance thread's priority is changed.
            unsafe { let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL); }
            loop {
                std::thread::sleep(Duration::from_millis(250));
                trim_stock();
            }
        }).map(|_| true).unwrap_or_else(|e| {
            tracing::warn!(error = %e, "stage63 pipeline monitor unavailable; using host sweep");
            false
        })
    })
}

pub(super) fn trim_stock_fallback() {
    if stage63_on() && !start_stock_monitor() { trim_stock(); }
}

static RELEASED_WARM: AtomicU64 = AtomicU64::new(0);
fn lazy_pso() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| super::blob_cache::enabled()
        && std::env::var_os("VICTORY_STAGE46_LAZY_PSO").is_some_and(|v| v == "1"))
}

/// Why a pipeline has no host pipeline (diagnostics): left out on purpose
/// ([`left_out`]), its shaders that do not translate, else "refused" or
/// "being made"; `None` if it has one. (A pipeline left out is never made:
/// it was counted as "being made" in every frame, some 630 indirect
/// ray-tracing resolves a frame in gameplay, while no pipeline was queued.)
pub(crate) fn missing(p: &Pending) -> Option<String> {
    if let Some(why) = p.left_out {
        return Some(format!("left out on purpose: {why}"));
    }
    match p.made.get() {
        Some(Some(_)) => None,
        None => Some("being made".into()),
        Some(None) => {
            let failed: Vec<String> = p
                .shaders
                .iter()
                .filter(|s| matches!(s.translated.get(), Some(None)))
                .map(|s| format!("{} {}", s.stage, s.hash))
                .collect();
            Some(if failed.is_empty() {
                format!("refused by the driver: {}", hashes(p))
            } else {
                format!("does not translate: {}", failed.join(" + "))
            })
        }
    }
}

/// The hashes of the shaders `p` is made of.
pub(crate) fn hashes(p: &Pending) -> String {
    let hashes: Vec<&str> = p.shaders.iter().map(|s| s.hash.as_str()).collect();
    hashes.join("+")
}

/// Only wakes waiters for the pipeline that published a result.
/// The result itself (a PSO or a refusal) still lives in `made`.
#[derive(Default)]
struct Completion {
    lock: Mutex<()>,
    done: Condvar,
    #[cfg(test)]
    notifications: AtomicU64,
}

impl Completion {
    /// Called after publication. Serializes with the predicate check
    /// immediately before a waiter releases this lock and sleeps.
    fn notify(&self) {
        let _held = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        #[cfg(test)]
        self.notifications.fetch_add(1, Ordering::Relaxed);
        self.done.notify_all();
    }

    fn wait(&self, started: Instant, budget: Duration, mut made: impl FnMut() -> bool) {
        let mut held = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        while !made() {
            let rest = budget.saturating_sub(started.elapsed());
            if rest.is_zero() {
                break;
            }
            held = self.done.wait_timeout(held, rest).unwrap_or_else(|e| e.into_inner()).0;
        }
    }
}

/// Waiting allowed per title frame, over all threads (`VICTORY_PIPELINE_WAIT_MS`,
/// 500, as in 0.8.2; 0.8.3 had 100).
fn wait_budget() -> Duration {
    static BUDGET: OnceLock<Duration> = OnceLock::new();
    *BUDGET.get_or_init(|| {
        let millis = std::env::var("VICTORY_PIPELINE_WAIT_MS")
            .ok()
            .and_then(|value| value.trim().parse::<u64>().ok())
            .unwrap_or(500);
        tracing::info!(
            millis,
            wait_all = wait_all(),
            rewait = rewait(),
            frame_cap_ms = frame_cap().as_millis() as u64,
            "host pipeline wait budget per frame (VICTORY_PIPELINE_WAIT_MS)"
        );
        Duration::from_millis(millis)
    })
}

/// All pipeline waits of one title frame together, over every budget and
/// thread (`VICTORY_PIPELINE_FRAME_CAP_MS`, 10 s; 0: no cap). The budgets
/// stacked: a frame could be held 10 s for passes over the screen and 10 s
/// more for compute, near the title's 30 s watchdog.
fn frame_cap() -> Duration {
    static CAP: OnceLock<Duration> = OnceLock::new();
    *CAP.get_or_init(|| {
        let millis = std::env::var("VICTORY_PIPELINE_FRAME_CAP_MS").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(10_000);
        Duration::from_millis(if millis == 0 { u64::MAX / 2 } else { millis })
    })
}

/// Whether a pipeline whose wait ran out unmade is waited for again in later
/// frames (`VICTORY_PIPELINE_REWAIT=1`; off: its draws drop until it is made).
fn rewait() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_PIPELINE_REWAIT").is_some_and(|v| v == "1"))
}

/// A wait shorter than this that ends unmade does not count as running out
/// (it had only the end of a budget others had spent).
const TIMED_OUT_MIN: Duration = Duration::from_millis(100);

/// The waits of a frame over every budget ([`frame_cap`]), and the lines at
/// 5 s and 15 s.
mod frame_total {
    use std::sync::Mutex;
    use std::time::Duration;

    /// One frame's waits: the frame, what is spent or taken of it, and the
    /// lines said of it.
    pub(super) struct Total {
        frame: u64,
        spent: Duration,
        said: u8,
    }

    impl Total {
        pub(super) const fn new() -> Self {
            Self { frame: u64::MAX, spent: Duration::ZERO, said: 0 }
        }

        /// Takes up to `want` of what frame `frame` has left under `cap`.
        pub(super) fn reserve(&mut self, frame: u64, want: Duration, cap: Duration) -> Duration {
            if self.frame != frame {
                *self = Self { frame, ..Self::new() };
            }
            let left = cap.saturating_sub(self.spent).min(want);
            self.spent += left;
            left
        }

        /// Gives back what was taken and not waited; the marks (5 s, 15 s)
        /// the frame's waits passed now.
        pub(super) fn give_back(&mut self, frame: u64, taken: Duration, waited: Duration) -> Vec<u64> {
            if self.frame != frame {
                return Vec::new();
            }
            self.spent = self.spent.saturating_sub(taken.saturating_sub(waited));
            let mut passed = Vec::new();
            for (i, mark) in [5u64, 15].into_iter().enumerate() {
                let bit = 1u8 << i;
                if self.spent >= Duration::from_secs(mark) && self.said & bit == 0 {
                    self.said |= bit;
                    passed.push(mark);
                }
            }
            passed
        }
    }

    static TOTAL: Mutex<Total> = Mutex::new(Total::new());

    /// Takes up to `want` of what frame `frame` has left under the cap.
    pub(super) fn reserve(frame: u64, want: Duration) -> Duration {
        TOTAL.lock().unwrap_or_else(|e| e.into_inner()).reserve(frame, want, super::frame_cap())
    }

    /// Gives back what was taken and not waited; says when the frame's
    /// waits pass 5 s and 15 s. The sum is over every thread that waits
    /// for the frame, with what the others hold now, so it is not how long
    /// the frame took.
    pub(super) fn give_back(frame: u64, taken: Duration, waited: Duration) {
        let passed = TOTAL.lock().unwrap_or_else(|e| e.into_inner()).give_back(frame, taken, waited);
        for secs in passed {
            tracing::warn!(
                frame,
                secs,
                waiting = super::WAITING.load(std::sync::atomic::Ordering::Relaxed),
                "pipeline waits charged to one frame add up to this long: summed over every thread that waited for it, and \
                 what threads waiting now have set aside, so more than the frame took (the frame-time lines say that); \
                 VICTORY_PIPELINE_FRAME_CAP_MS caps the sum"
            );
        }
    }
}

/// Waits summed over 10 s, in one line.
mod wait_stats {
    use std::sync::OnceLock;
    use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
    use std::time::{Duration, Instant};

    static WAITS: AtomicU64 = AtomicU64::new(0);
    static WAITED_US: AtomicU64 = AtomicU64::new(0);
    static RAN_OUT: AtomicU64 = AtomicU64::new(0);
    static NOT_AGAIN: AtomicU64 = AtomicU64::new(0);
    pub(super) static HURRIED: AtomicU64 = AtomicU64::new(0);
    /// Seconds since the first note at the last line, plus one (0: none yet).
    static SAID: AtomicU64 = AtomicU64::new(0);

    pub(super) fn waited(waited: Duration, ran_out: bool) {
        WAITS.fetch_add(1, Relaxed);
        WAITED_US.fetch_add(waited.as_micros() as u64, Relaxed);
        if ran_out {
            RAN_OUT.fetch_add(1, Relaxed);
        }
        maybe_say();
    }

    /// A draw of a pipeline whose wait ran out, not waited for again.
    pub(super) fn not_again() {
        NOT_AGAIN.fetch_add(1, Relaxed);
        maybe_say();
    }

    fn maybe_say() {
        static START: OnceLock<Instant> = OnceLock::new();
        let now = START.get_or_init(Instant::now).elapsed().as_secs() + 1;
        let said = SAID.load(Relaxed);
        if (said != 0 && now < said + 10) || SAID.compare_exchange(said, now, Relaxed, Relaxed).is_err() {
            return;
        }
        let waits = WAITS.swap(0, Relaxed);
        let ms = WAITED_US.swap(0, Relaxed) / 1000;
        let ran_out = RAN_OUT.swap(0, Relaxed);
        let not_again = NOT_AGAIN.swap(0, Relaxed);
        let hurried = HURRIED.swap(0, Relaxed);
        if waits + not_again > 0 {
            tracing::info!(
                waits,
                ms,
                ran_out,
                not_waited_again = not_again,
                moved_to_front = hurried,
                waiting = super::WAITING.load(Relaxed),
                "pipeline waits since the last such line"
            );
        }
    }
}

/// As [`wait_budget`], for passes over the screen (`VICTORY_SCREEN_WAIT_MS`,
/// 10 s; 0: like the others). Below the title's 30 s watchdog.
fn screen_budget() -> Duration {
    static BUDGET: OnceLock<Duration> = OnceLock::new();
    *BUDGET.get_or_init(|| {
        let millis = std::env::var("VICTORY_SCREEN_WAIT_MS").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(10_000);
        Duration::from_millis(millis)
    })
}

/// As [`screen_budget`], for compute pipelines in the first frames of the world and for the
/// program that makes the faces' shape map (`VICTORY_COMPUTE_WAIT_MS`, 10 s; 0: as any other
/// pipeline, in [`wait_budget`]). A once-only compute pass dropped on its first dispatch loses
/// its output for the session: the faces' shape map is made once, so a face drawn without it
/// stays wrong. Other compute pipelines wait at most [`COMPUTE_LATE_MS`] a frame in this
/// budget, so that a slow one in play makes a short hitch, not a long one. After
/// VIctory-Belobug-AMD 803a301c (eikkapine).
fn compute_budget() -> Duration {
    static BUDGET: OnceLock<Duration> = OnceLock::new();
    *BUDGET.get_or_init(|| {
        let millis = std::env::var("VICTORY_COMPUTE_WAIT_MS").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(10_000);
        tracing::info!(millis, "compute pipelines wait in a budget of their own (VICTORY_COMPUTE_WAIT_MS; 0: as the others)");
        Duration::from_millis(millis)
    })
}

/// The most a compute pipeline that is not a once-only one waits a frame in [`compute_budget`].
const COMPUTE_LATE_MS: u64 = 400;

/// The frames in which every compute pipeline is a once-only one (the world's first frames make
/// what later frames read): from the start, and from the world's first frame ([`world_frame`]).
const COMPUTE_EARLY_FRAMES: u64 = 180;

/// New pipelines asked for in one frame that mark the world's first frame (it asks for over a
/// thousand; menus and loading screens for a few dozen).
const WORLD_BURST: u64 = 64;

/// The first frame that asked for [`WORLD_BURST`] new pipelines, or `u64::MAX`. The frame count
/// runs from the start of the process, so a window of the first frames counted from there had
/// passed long before the world's first frame.
static WORLD_FRAME: AtomicU64 = AtomicU64::new(u64::MAX);
static ASKED_FRAME: AtomicU64 = AtomicU64::new(u64::MAX);
static ASKED_IN_FRAME: AtomicU64 = AtomicU64::new(0);

/// A draw or dispatch in frame `frame` asked for a pipeline not asked for before.
fn note_asked(frame: u64) {
    if ASKED_FRAME.swap(frame, Ordering::Relaxed) != frame {
        ASKED_IN_FRAME.store(0, Ordering::Relaxed);
    }
    if ASKED_IN_FRAME.fetch_add(1, Ordering::Relaxed) + 1 == WORLD_BURST
        && WORLD_FRAME.compare_exchange(u64::MAX, frame, Ordering::Relaxed, Ordering::Relaxed).is_ok()
    {
        tracing::info!(
            frame,
            "the first frame to ask for {WORLD_BURST} new pipelines: compute pipelines asked for in the next {COMPUTE_EARLY_FRAMES} frames wait as once-only ones"
        );
    }
}

/// Whether compute pipelines asked for in frame `frame` are once-only ones ([`COMPUTE_EARLY_FRAMES`]).
fn early_window(frame: u64) -> bool {
    in_window(frame, WORLD_FRAME.load(Ordering::Relaxed))
}

/// [`early_window`] with the world's first frame `world`.
fn in_window(frame: u64, world: u64) -> bool {
    frame < COMPUTE_EARLY_FRAMES || (frame >= world && frame - world < COMPUTE_EARLY_FRAMES)
}

/// `VICTORY_PIPELINE_WAIT_ALL=1` (off, as in 0.8.2; on by default in 0.8.3): every draw waits
/// for its pipeline up to [`screen_budget`] a frame (10 s, shared by all such draws, in a budget
/// apart from the passes over the screen), instead of being dropped once the frame's half second
/// is spent. A draw dropped is missing from the picture until a worker has made its pipeline; a
/// draw waited for holds the frame. On a cold cache that held frames for seconds for minutes
/// (0.1-0.4 fps). After VIctory-NVIDIA 9c2fd42f (trustno1-coder).
fn wait_all() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_PIPELINE_WAIT_ALL").is_some_and(|v| v == "1"))
}

/// How long the faces' blend-shape map pipelines are waited for at their first use
/// (`VICTORY_FACE_SHAPES_WAIT_MS`, 10 s): made by a worker at the front of the queue, not on the
/// title's recording thread with no end.
fn face_shapes_budget() -> Duration {
    static BUDGET: OnceLock<Duration> = OnceLock::new();
    *BUDGET.get_or_init(|| {
        Duration::from_millis(std::env::var("VICTORY_FACE_SHAPES_WAIT_MS").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(10_000))
    })
}

/// Whether passes over the screen go before the others.
fn screens_first() -> bool {
    !screen_budget().is_zero()
}

/// Pipelines queued and not made yet.
static WAITING: AtomicU64 = AtomicU64::new(0);

/// Draws and dispatches (direct and indirect) asked of a pipeline left out on
/// purpose ([`left_out`]), since the last [`take_left_out`].
static LEFT_OUT: AtomicU64 = AtomicU64::new(0);

/// See [`LEFT_OUT`] (for the frame line).
pub(crate) fn take_left_out() -> u64 {
    LEFT_OUT.swap(0, Ordering::Relaxed)
}

/// Pipelines queued and not made yet (for the frame line).
pub(crate) fn waiting() -> u64 {
    WAITING.load(Ordering::Relaxed)
}

/// The host pipeline if it is made (or is made within the frame's budget);
/// queues it on first use.
pub(crate) fn ready(p: &Arc<Pending>) -> Option<&HostPipeline> {
    if p.left_out.is_some() {
        LEFT_OUT.fetch_add(1, Ordering::Relaxed);
        return None;
    }
    // A still-pending pipeline was requested by the title too. Prewarm it
    // on the next launch, even if this run never got to use it.
    if !p.used.load(Ordering::Relaxed) {
        let first = if stage63_on() {
            let mut q = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
            let first = !p.used.swap(true, Ordering::Relaxed);
            let promoted = first && q.promote_stock(p);
            drop(q);
            if promoted { p.completion.notify(); }
            first
        } else if lazy_pso() {
            let _queue = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
            !p.used.swap(true, Ordering::Relaxed)
        } else {
            !p.used.swap(true, Ordering::Relaxed)
        };
        if first { super::library::note_used(&p.key); }
    }
    if p.made.get().is_none() {
        let frame = crate::frame::current();
        if p.queue_state.load(Ordering::Relaxed) < REQUESTED {
            note_asked(frame);
        }
        if p.face_shapes {
            face_shapes_wait(p);
        } else {
            start(p, REQUESTED);
            wait(p, frame);
        }
    }
    p.made.get()?.as_ref()
}

/// A faces' blend-shape map pipeline at its first use: made by a worker at the front of the
/// queue and waited for whole, whatever the frame's budget, up to [`face_shapes_budget`].
fn face_shapes_wait(p: &Arc<Pending>) {
    if p.timed_out.load(Ordering::Relaxed) && !rewait() {
        wait_stats::not_again();
        return;
    }
    start(p, REQUESTED);
    hurry(p);
    let started = Instant::now();
    p.completion.wait(started, face_shapes_budget(), || p.made.get().is_some());
    let waited = started.elapsed();
    let made = p.made.get().is_some();
    if !made {
        p.timed_out.store(true, Ordering::Relaxed);
    }
    if waited >= Duration::from_millis(100) || !made {
        tracing::info!(
            ms = waited.as_millis() as u64,
            made,
            shaders = %hashes(p),
            "a face-shape pipeline was waited for at its first use (VICTORY_FACE_SHAPES_WAIT_MS)"
        );
    }
    wait_stats::waited(waited, !made);
}

/// Moves `p` to the front of its queue, once: a draw waits for it now, while
/// those queued before it may be asked for by nobody.
fn hurry(p: &Pending) {
    if p.queue_state.load(Ordering::Relaxed) != REQUESTED || p.hurried.swap(true, Ordering::Relaxed) {
        return;
    }
    if QUEUE.lock().unwrap_or_else(|e| e.into_inner()).hurry(p) {
        wait_stats::HURRIED.fetch_add(1, Ordering::Relaxed);
    }
}

/// Whether the faces' blend-shape map pipelines are made at their first use, waited for whole
/// (on; `VICTORY_FACE_SHAPES_FIRST_USE=0`: within the frame's wait budget, as other pipelines).
/// After pull request 378 (Excaliburcccc; head scheduling after deynesdev/Protonida c9bfaa7e and
/// kibagami-nc).
fn face_shapes_first_use() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_FACE_SHAPES_FIRST_USE").is_none_or(|v| v != "0"))
}

/// Makes `p` on this thread if it is not made yet (waiting for a worker
/// that is making it); whether it has a host pipeline.
pub(crate) fn now(p: &Arc<Pending>) -> bool {
    if p.left_out.is_some() {
        return false;
    }
    p.make();
    p.made.get().is_some_and(|made| made.is_some())
}

/// At the title's creation of a pipeline: starts it at once if an earlier
/// run drew with it (during loading, so the world's first frames find it),
/// or if it is a confirmed opening-scene / bake producer.
pub(crate) fn early(p: &Arc<Pending>) {
    if p.left_out.is_some() {
        return;
    }
    if !p.shaders.is_empty() && (p.scene_input || super::library::wanted_early(&p.key)) {
        if stage63_on() && p.graphics.is_some() && !p.screen && !p.scene_input {
            let _ = start_stock_monitor();
            // Explicit EARLY_ALL still permits bounded disk warming, within
            // the pressure and stock guards. Otherwise skip stale history.
            if !super::library::early_all() && !super::library::recently_used(&p.key, stage63_runs()) {
                STOCK_DEFERRED.fetch_add(1, Ordering::Relaxed);
                return;
            }
        }
        super::library::EARLY.fetch_add(1, Ordering::Relaxed);
        start(p, if p.scene_input { REQUESTED } else { EARLY });
    }
}

/// Whether the frame's budget is one for all threads together: a thread
/// that waits takes what is left of it and gives back what it did not
/// use. Counted only when a wait had ended, the budget was one per thread:
/// each of the title's five recording threads began its first wait of a
/// frame with nothing counted yet and waited the whole half second, 2.5 s
/// of waiting in every frame in which pipelines were being made (runs
/// 34-49: "2504 ms waiting for pipelines" in each such frame).
/// On by default; `VICTORY_PIPELINE_WAIT_SHARED=0` counts as before.
fn shared_budget() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_PIPELINE_WAIT_SHARED").is_none_or(|v| v != "0"))
}

/// Which budget a wait for `p` in frame `frame` is taken from: 0 the others
/// ([`wait_budget`]), 1 passes over the screen ([`screen_budget`]), 2
/// compute ([`compute_budget`]), 3 other draws with `VICTORY_PIPELINE_WAIT_ALL=1`;
/// the budget, and whether it is a once-only compute pass.
fn bucket(p: &Pending, frame: u64) -> (usize, Duration, bool) {
    let compute = p.graphics.is_none() && !p.shaders.is_empty() && !compute_budget().is_zero();
    let screen = !compute && p.screen && screens_first();
    let all = !compute && !screen && p.graphics.is_some() && wait_all() && screens_first();
    // (A once-only compute pass keeps the whole of its own budget, not shared with others:
    // first-scene producers, the faces' shape map, and any in the world's first frames.)
    let once = compute
        && (p.scene_input || early_window(frame) || p.shaders.iter().any(|s| crate::title::plays(&s.hash, "face_shapes")));
    if compute {
        (2, if once { compute_budget() } else { compute_budget().min(Duration::from_millis(COMPUTE_LATE_MS)) }, once)
    } else if screen {
        (1, screen_budget(), false)
    } else if all {
        (3, screen_budget(), false)
    } else {
        (0, wait_budget(), false)
    }
}

/// Waits for `p` while frame `frame` has budget left.
fn wait(p: &Pending, frame: u64) {
    if p.timed_out.load(Ordering::Relaxed) && !rewait() {
        wait_stats::not_again();
        return;
    }
    let (bucket, budget, once) = bucket(p, frame);
    let (compute, screen) = (bucket == 2, bucket == 1);
    if budget.is_zero() {
        return;
    }
    // The frame the budget belongs to, and what was waited of it (or is
    // taken by a thread waiting now), per [`bucket`].
    static SPENT: [Mutex<(u64, Duration)>; 4] = [const { Mutex::new((u64::MAX, Duration::ZERO)) }; 4];
    let spent_of = &SPENT[bucket];
    let shared = !once && shared_budget();
    let left = {
        let mut spent = spent_of.lock().unwrap_or_else(|e| e.into_inner());
        if spent.0 != frame {
            *spent = (frame, Duration::ZERO);
        }
        let left = frame_total::reserve(frame, budget.saturating_sub(spent.1));
        if shared {
            spent.1 += left;
        }
        left
    };
    if left.is_zero() {
        return;
    }
    hurry(p);
    let started = Instant::now();
    p.completion.wait(started, left, || p.made.get().is_some());
    let waited = started.elapsed().min(left);
    let ran_out = p.made.get().is_none() && waited >= TIMED_OUT_MIN;
    if ran_out {
        p.timed_out.store(true, Ordering::Relaxed);
    }
    frame_total::give_back(frame, left, waited);
    wait_stats::waited(waited, ran_out);
    crate::list::thin::waited(waited.as_micros() as u64);
    if compute && waited > Duration::from_millis(100) {
        tracing::info!(
            ms = waited.as_millis() as u64,
            made = p.made.get().is_some(),
            once,
            shaders = ?p.shaders,
            "a compute dispatch waited for its host pipeline (VICTORY_COMPUTE_WAIT_MS=0: as the others)"
        );
    }
    if screen && waited > Duration::from_millis(500) {
        tracing::info!(
            ms = waited.as_millis() as u64,
            made = p.made.get().is_some(),
            shaders = ?p.shaders,
            "a pass over the screen was waited for (VICTORY_SCREEN_WAIT_MS=0: dropped past half a second a frame)"
        );
    }
    if bucket == 3 && waited > Duration::from_millis(500) {
        tracing::info!(
            ms = waited.as_millis() as u64,
            made = p.made.get().is_some(),
            shaders = ?p.shaders,
            "a draw was waited for past half a second (VICTORY_PIPELINE_WAIT_ALL=1)"
        );
    }
    {
        let mut spent = spent_of.lock().unwrap_or_else(|e| e.into_inner());
        // A frame that began meanwhile has its own budget.
        if spent.0 == frame {
            if shared {
                spent.1 = spent.1.saturating_sub(left - waited);
            } else {
                spent.1 += waited;
            }
        }
    }
    #[cfg(feature = "diagnostics")]
    crate::copystat::add(
        crate::copystat::C::PipelineWaitUs,
        started.elapsed().as_micros() as u64,
    );
}

const NOT_QUEUED: u8 = 0;
const EARLY: u8 = 1;
const REQUESTED: u8 = 2;
const MAKING: u8 = 3;

/// How many workers may make pipelines at once that are known to take long
/// and that no draw has asked for: a quarter of them. On a fresh cache (a
/// change of the translator or the driver) the early list begins with
/// programs that take tens of seconds each: all 16 workers were in them
/// through the whole of the title's loading, 97 pipelines made in 20 s, and
/// the first minute and a half of the world ran at 0.5 to 1.6 s a frame,
/// dropping up to 2,900 draws a frame (run shaders-1).
/// `VICTORY_PIPELINE_SLOW=0`: in the order the title creates them, as before.
fn slow_limit() -> usize {
    static LIMIT: OnceLock<usize> = OnceLock::new();
    *LIMIT.get_or_init(|| {
        if std::env::var_os("VICTORY_PIPELINE_SLOW").is_some_and(|v| v == "0") {
            usize::MAX
        } else {
            (worker_count(None, std::thread::available_parallelism().map_or(2, |n| n.get())) / 4).max(1)
        }
    })
}

struct Queue {
    /// Requested passes over the screen: before all others, and the only ones
    /// [`SCREEN_WORKERS`] take.
    screen: VecDeque<Arc<Pending>>,
    early: VecDeque<Arc<Pending>>,
    /// Those of the early ones known to take long, and how many of them are
    /// being made ([`slow_limit`]).
    slow: VecDeque<Arc<Pending>>,
    slow_now: usize,
    requested: VecDeque<Arc<Pending>>,
    stock: WarmStock<HostPipeline>,
}

impl Queue {
    const fn new() -> Self {
        Self {
            screen: VecDeque::new(),
            early: VecDeque::new(),
            slow: VecDeque::new(),
            slow_now: 0,
            requested: VecDeque::new(),
            stock: WarmStock::new(),
        }
    }

    fn promote_stock(&mut self, p: &Pending) -> bool {
        let Some(made) = self.stock.take(p) else { return false; };
        // All Stage 63 publication shares this queue lock. Once published,
        // it is never evicted: draw code borrows the immutable OnceLock.
        debug_assert!(p.made.get().is_none());
        let _ = p.made.set(Some(made));
        STOCK_PROMOTED.fetch_add(1, Ordering::Relaxed);
        true
    }

    /// Queues an unrequested pipeline or promotes one queued at creation.
    /// Returns whether it is new to the queue, or `None` if nothing changed.
    fn push(&mut self, p: &Arc<Pending>, priority: u8) -> Option<bool> {
        self.push_as(p, priority, slow_limit() != usize::MAX && super::library::slow(&p.key))
    }

    fn push_as(&mut self, p: &Arc<Pending>, priority: u8, slow: bool) -> Option<bool> {
        let prev = p.queue_state.load(Ordering::Relaxed);
        if prev >= priority {
            return None;
        }
        p.queue_state.store(priority, Ordering::Relaxed);
        if priority == REQUESTED && p.screen && screens_first() {
            self.screen.push_back(p.clone());
        } else if priority == REQUESTED {
            self.requested.push_back(p.clone());
        } else if slow {
            self.slow.push_back(p.clone());
        } else {
            self.early.push_back(p.clone());
        }
        Some(prev == NOT_QUEUED)
    }

    /// Moves `p` to the front of the list it waits in; whether it moved.
    fn hurry(&mut self, p: &Pending) -> bool {
        for list in [&mut self.screen, &mut self.requested] {
            if let Some(at) = list.iter().position(|q| std::ptr::eq(Arc::as_ptr(q), p)) {
                if at == 0 {
                    return false;
                }
                if let Some(q) = list.remove(at) {
                    list.push_front(q);
                    return true;
                }
            }
        }
        false
    }

    // One of the existing screen workers can also serve requested compute
    // jobs. Never consume speculative work here: keep capacity available for
    // a gameplay dispatch even while all general workers are compiling.
    fn pop_compute_lane(&mut self) -> Option<Arc<Pending>> {
        let p = self.screen.pop_front().or_else(|| {
            let at = self.requested.iter().position(|p| p.graphics.is_none())?;
            self.requested.remove(at)
        })?;
        p.queue_state.store(MAKING, Ordering::Relaxed);
        Some(p)
    }

    fn pop(&mut self, screens_only: bool, slow_limit: usize) -> Option<Arc<Pending>> {
        // An early entry can have been promoted and claimed already.
        let unclaimed = |list: &mut VecDeque<Arc<Pending>>| {
            std::iter::from_fn(|| list.pop_front()).find(|p| p.queue_state.load(Ordering::Relaxed) == EARLY)
        };
        let mut p = self.screen.pop_front();
        if p.is_none() && !screens_only {
            p = self.requested.pop_front().or_else(|| unclaimed(&mut self.early));
            if p.is_none() && self.slow_now < slow_limit {
                p = unclaimed(&mut self.slow);
                if let Some(p) = &p {
                    p.was_slow.store(true, Ordering::Relaxed);
                    self.slow_now += 1;
                }
            }
        }
        let p = p?;
        p.queue_state.store(MAKING, Ordering::Relaxed);
        Some(p)
    }
}

static QUEUE: Mutex<Queue> = Mutex::new(Queue::new());
static AVAILABLE: Condvar = Condvar::new();

/// Start or promote work for a draw without waiting behind the entire early
/// list. Queue changes and worker claims happen under the same lock.
fn start(p: &Arc<Pending>, priority: u8) {
    if p.queue_state.load(Ordering::Relaxed) >= priority {
        return;
    }
    if !workers() {
        if p.queue_state.swap(MAKING, Ordering::Relaxed) == NOT_QUEUED {
            p.make();
        }
        return;
    }
    let mut queue = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(new) = queue.push(p, priority) {
        if new {
            PEAK.fetch_max(WAITING.fetch_add(1, Ordering::Relaxed) + 1, Ordering::Relaxed);
        }
        // (One woken could be a worker that takes passes over the screen
        // alone: it would leave the pipeline to nobody.)
        AVAILABLE.notify_all();
    }
}

/// Workers that make passes over the screen alone, besides the others.
const SCREEN_WORKERS: usize = 2;

fn next(screens_only: bool, compute_lane: bool) -> Arc<Pending> {
    let mut queue = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
    loop {
        let job = if compute_lane { queue.pop_compute_lane() } else { queue.pop(screens_only, slow_limit()) };
        if let Some(p) = job {
            return p;
        }
        queue = AVAILABLE.wait(queue).unwrap_or_else(|e| e.into_inner());
    }
}

/// How many workers make pipelines: `asked` (`VICTORY_PIPELINE_WORKERS`, 1 to
/// 64), else two thirds of the logical processors, 2 to 16. They run below the
/// title's own threads, and a cold cache queues hundreds at once.
fn worker_count(asked: Option<usize>, processors: usize) -> usize {
    worker_count_for(asked, processors, false)
}

fn worker_count_for(asked: Option<usize>, processors: usize, limited_ram: bool) -> usize {
    match asked {
        Some(n) => n.clamp(1, 64),
        None if limited_ram => (processors * 3 / 4).clamp(2, 8),
        None => (processors * 2 / 3).clamp(2, 16),
    }
}

/// Starts the workers ([`worker_count`]) on first use.
fn workers() -> bool {
    static RUNNING: OnceLock<bool> = OnceLock::new();
    *RUNNING.get_or_init(|| {
        let mut running = false;
        let workers = worker_count_for(
            std::env::var("VICTORY_PIPELINE_WORKERS")
                .ok()
                .and_then(|v| v.trim().parse().ok()),
            std::thread::available_parallelism().map_or(2, |n| n.get()),
            crate::residency::limited_host_ram(),
        );
        let screens = if screens_first() { SCREEN_WORKERS } else { 0 };
        let reserve = crate::switch::on("VICTORY_STAGE40_COMPUTE_LANE");
        let priority_boost = crate::switch::on("VICTORY_STAGE40_PIPELINE_PRIORITY");
        // Prefer sharing the second screen lane; otherwise reserve one of
        // at least two general workers. Never add threads or eliminate the
        // last general worker or the last dedicated screen worker.
        let lane = if reserve && screens >= 2 { Some(workers + screens - 1) }
            else if reserve && screens == 0 && workers >= 2 { Some(workers - 1) }
            else { None };
        tracing::info!(workers, screens, compute_lane = ?lane, priority_boost, "pipeline workers");
        for i in 0..workers + screens {
            let screens_only = i >= workers;
            let compute_lane = lane == Some(i);
            let spawned = std::thread::Builder::new()
                .name(format!("victory-pipelines-{i}"))
                .spawn(move || {
                    // Below the title's own threads (loading, recording),
                    // and the streaming one, which is below normal itself
                    // (`VICTORY_PIPELINE_LOWEST=0`: level with it, as before).
                    let lowest = !screens_only && std::env::var_os("VICTORY_PIPELINE_LOWEST").is_none_or(|v| v != "0");
                    use windows::Win32::System::Threading::*;
                    let mut priority = if lowest { THREAD_PRIORITY_LOWEST } else { THREAD_PRIORITY_BELOW_NORMAL };
                    // SAFETY: a plain call on our own thread.
                    unsafe { let _ = SetThreadPriority(GetCurrentThread(), priority); }
                    loop {
                        let p = next(screens_only, compute_lane);
                        if priority_boost && lowest {
                            let wanted = if p.used.load(Ordering::Relaxed) || p.scene_input || compute_lane {
                                THREAD_PRIORITY_BELOW_NORMAL
                            } else { THREAD_PRIORITY_LOWEST };
                            if wanted != priority {
                                // SAFETY: changes only the priority of our own worker.
                                unsafe { let _ = SetThreadPriority(GetCurrentThread(), wanted); }
                                priority = wanted;
                            }
                        }
                        if compute_lane && !p.screen {
                            static CLAIMED: AtomicU64 = AtomicU64::new(0);
                            let n = CLAIMED.fetch_add(1, Ordering::Relaxed) + 1;
                            if n.is_power_of_two() {
                                tracing::info!(jobs = n, "stage40 requested compute lane claims (cumulative)");
                            }
                        }
                        let was_slow = p.was_slow.swap(false, Ordering::Relaxed);
                        p.make_worker();
                        if was_slow {
                            let mut queue = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
                            queue.slow_now -= 1;
                            AVAILABLE.notify_all();
                        }
                        if WAITING.fetch_sub(1, Ordering::Relaxed) == 1 {
                            drained();
                        } else {
                            super::library::save_while_busy();
                        }
                    }
                });
            if let Err(e) = spawned {
                tracing::warn!(error = %e, "no pipeline worker");
            } else {
                running = true;
            }
        }
        running
    })
}

/// The most pipelines waiting at once since the workers last ran out.
static PEAK: AtomicU64 = AtomicU64::new(0);

/// The workers ran out of work: logged after a batch of 10 or more, and
/// the cache saved (at most every 20 s).
fn drained() {
    use super::library::{EARLY, LOADED, MADE};
    if PEAK.swap(0, Ordering::Relaxed) >= 10 {
        tracing::info!(
            made = MADE.load(Ordering::Relaxed),
            loaded = LOADED.load(Ordering::Relaxed),
            started_early = EARLY.load(Ordering::Relaxed),
            "host pipelines all made"
        );
    }
    super::library::save(false);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn completing_another_pipeline_does_not_notify_this_waiter() {
        let wanted = Pending::new(Vec::new(), None);
        let other = Pending::new(Vec::new(), None);
        let (entered, waiting) = std::sync::mpsc::channel();
        let (finished, results) = std::sync::mpsc::channel();
        std::thread::scope(|s| {
            let wanted = &wanted;
            s.spawn(move || {
                let mut entered = Some(entered);
                wanted.completion.wait(Instant::now(), Duration::from_secs(5), || {
                    if let Some(entered) = entered.take() {
                        entered.send(()).unwrap();
                    }
                    wanted.made.get().is_some()
                });
                finished.send(wanted.made.get().is_some()).unwrap();
            });
            waiting.recv_timeout(Duration::from_secs(2)).unwrap();
            // The waiter has released the exact lock at least once.
            drop(wanted.completion.lock.lock().unwrap());
            other.make();
            other.make();
            assert_eq!(other.completion.notifications.load(Ordering::Relaxed), 1);
            assert_eq!(wanted.completion.notifications.load(Ordering::Relaxed), 0);
            wanted.make();
            assert!(results.recv_timeout(Duration::from_secs(2)).unwrap());
            assert_eq!(wanted.completion.notifications.load(Ordering::Relaxed), 1);
        });
    }

    #[test]
    fn pipeline_completion_observes_preexisting_result_and_keeps_timeout() {
        let p = Pending::new(Vec::new(), None);
        let began = Instant::now();
        let budget = Duration::from_millis(10);
        p.completion.wait(began, budget, || p.made.get().is_some());
        assert!(p.made.get().is_none() && began.elapsed() >= budget);
        p.make();
        let mut calls = 0;
        p.completion.wait(Instant::now(), budget, || {
            calls += 1;
            p.made.get().is_some()
        });
        assert_eq!(calls, 1);
        assert!(matches!(p.made.get(), Some(None)));
    }

    #[test]
    fn worker_count_follows_the_processors_and_the_switch() {
        assert_eq!(worker_count(None, 1), 2);
        assert_eq!(worker_count(None, 24), 16);
        assert_eq!(worker_count(None, 64), 16);
        assert_eq!(worker_count(Some(0), 24), 1);
        assert_eq!(worker_count(Some(20), 24), 20);
        assert_eq!(worker_count_for(None, 8, true), 6);
        assert_eq!(worker_count_for(None, 16, true), 8);
        assert_eq!(worker_count_for(None, 24, true), 8);
        assert_eq!(worker_count_for(Some(12), 8, true), 12);
    }

    /// A first use queues the pipeline and, within the budget, gets the
    /// worker's answer (here: no host pipeline for no shaders).
    #[test]
    fn first_use_is_made_by_a_worker() {
        let p = Arc::new(Pending::new(Vec::new(), None));
        assert!(ready(&p).is_none());
        assert_ne!(p.queue_state.load(Ordering::Relaxed), NOT_QUEUED);
        let started = Instant::now();
        while p.made.get().is_none() && started.elapsed() < Duration::from_secs(10) {
            std::thread::yield_now();
        }
        assert!(matches!(p.made.get(), Some(None)));
    }

    /// A pipeline left out on purpose (a ray-tracing resolve without the structure builder)
    /// is never queued, so never made: it is counted as left out, and named so, not as
    /// "being made" (some 630 indirect dispatches a frame were, in every gameplay frame).
    #[test]
    fn pipelines_left_out_are_counted_and_never_queued() {
        let mut p = Pending::new(Vec::new(), None);
        p.left_out = Some("shades ray-tracing hits without BVH, left out");
        let p = Arc::new(p);
        let before = LEFT_OUT.load(Ordering::Relaxed);
        assert!(ready(&p).is_none());
        assert!(ready(&p).is_none());
        assert!(!now(&p));
        assert_eq!(p.queue_state.load(Ordering::Relaxed), NOT_QUEUED);
        assert!(p.made.get().is_none());
        assert!(LEFT_OUT.load(Ordering::Relaxed) >= before + 2);
        #[cfg(feature = "diagnostics")]
        assert_eq!(
            missing(&p).as_deref(),
            Some("left out on purpose: shades ray-tracing hits without BVH, left out")
        );
    }

    #[test]
    fn pending_pipeline_is_recorded_for_the_next_launch() {
        let mut p = Pending::new(Vec::new(), None);
        p.key = "pending-pipeline-test".to_owned();
        // Simulate a worker that has taken the job but cannot finish it yet.
        p.queue_state.store(MAKING, Ordering::Relaxed);
        let p = Arc::new(p);

        assert!(!super::super::library::wanted_early(&p.key));
        assert!(ready(&p).is_none());
        assert!(p.made.get().is_none());
        assert!(super::super::library::wanted_early(&p.key));
    }

    #[test]
    fn draws_promote_early_pipelines_without_claiming_them_twice() {
        let earlier = Arc::new(Pending::new(Vec::new(), None));
        let promoted = Arc::new(Pending::new(Vec::new(), None));
        let requested = Arc::new(Pending::new(Vec::new(), None));
        let mut queue = Queue::new();

        assert_eq!(queue.push(&earlier, EARLY), Some(true));
        assert_eq!(queue.push(&promoted, EARLY), Some(true));
        assert_eq!(queue.push(&requested, REQUESTED), Some(true));
        assert_eq!(queue.push(&promoted, REQUESTED), Some(false));
        assert_eq!(queue.push(&promoted, REQUESTED), None);

        assert!(Arc::ptr_eq(&queue.pop(false, 1).unwrap(), &requested));
        assert!(Arc::ptr_eq(&queue.pop(false, 1).unwrap(), &promoted));
        assert_eq!(queue.push(&promoted, REQUESTED), None);
        assert!(Arc::ptr_eq(&queue.pop(false, 1).unwrap(), &earlier));
        assert!(queue.pop(false, 1).is_none());
    }

    #[test]
    fn stage63_stock_pressure_hysteresis() {
        let gib = 1_u64 << 30;
        assert!(!stock_room(None, false));
        assert!(!stock_room(Some((4*gib-1, 2*gib)), false));
        assert!(!stock_room(Some((8*gib, gib-1)), false));
        assert!(stock_room(Some((4*gib, gib)), false));
        assert!(!stock_room(Some((4*gib, 2*gib)), true));
        assert!(!stock_room(Some((5*gib, gib)), true));
        assert!(stock_room(Some((5*gib, 2*gib)), true));
    }

    #[test]
    fn stage63_stock_eviction_and_first_ask_requeue() {
        let pending = || {
            let mut p = Pending::new(Vec::new(), Some(Box::new(GraphicsState::default())));
            p.screen = false;
            p.scene_input = false;
            p.queue_state.store(MAKING, Ordering::Relaxed);
            Arc::new(p)
        };
        let a = pending(); let b = pending(); let expired = pending();
        let mut stock = WarmStock::new();
        stock.push(Arc::downgrade(&a), 1);
        stock.push(Arc::downgrade(&b), 2);
        stock.push(Arc::downgrade(&expired), 3);
        drop(expired);
        assert_eq!(stock.evict(false), vec![3]);
        assert_eq!(stock.take(&a), Some(1));
        a.used.store(true, Ordering::Relaxed);
        assert_eq!(stock.evict(true), vec![2]);
        assert_eq!(a.queue_state.load(Ordering::Relaxed), MAKING);
        assert_eq!(b.queue_state.load(Ordering::Relaxed), NOT_QUEUED);
        let mut queue = Queue::new();
        assert_eq!(queue.push_as(&b, REQUESTED, false), Some(true));
        assert!(Arc::ptr_eq(&queue.pop(false, 1).unwrap(), &b));
        assert_eq!(stock.len(), 0);
    }

    #[test]
    fn stage46_warm_release_only_unrequested_graphics() {
        let mut p = Pending::new(Vec::new(), Some(Box::new(GraphicsState::default())));
        p.screen = false;
        p.scene_input = false;
        p.queue_state.store(MAKING, Ordering::Relaxed);
        assert!(p.discard_warm());
        p.used.store(true, Ordering::Relaxed);
        assert!(!p.discard_warm());
        p.used.store(false, Ordering::Relaxed);
        p.screen = true;
        assert!(!p.discard_warm());
        p.screen = false;
        p.scene_input = true;
        assert!(!p.discard_warm());
        p.scene_input = false;
        p.queue_state.store(NOT_QUEUED, Ordering::Relaxed);
        assert!(!p.discard_warm());
        let p = Arc::new(p);
        let mut queue = Queue::new();
        assert_eq!(queue.push_as(&p, REQUESTED, false), Some(true));
        assert!(Arc::ptr_eq(&p, &queue.pop(false, 1).unwrap()));
        let compute = Pending::new(Vec::new(), None);
        compute.queue_state.store(MAKING, Ordering::Relaxed);
        assert!(!compute.discard_warm());
    }

    #[test]
    fn stage40_reserved_lane_preserves_screen_priority_and_never_takes_early_work() {
        let early = Arc::new(Pending::new(Vec::new(), None));
        let promoted = Arc::new(Pending::new(Vec::new(), None));
        let screen = Arc::new(Pending::new(Vec::new(), None));
        let mut queue = Queue::new();
        assert_eq!(queue.push_as(&early, EARLY, false), Some(true));
        assert_eq!(queue.push_as(&promoted, EARLY, true), Some(true));
        assert!(queue.pop_compute_lane().is_none());
        assert_eq!(queue.push_as(&promoted, REQUESTED, true), Some(false));
        screen.queue_state.store(REQUESTED, Ordering::Relaxed);
        queue.screen.push_back(screen.clone());
        assert!(Arc::ptr_eq(&queue.pop_compute_lane().unwrap(), &screen));
        assert!(Arc::ptr_eq(&queue.pop_compute_lane().unwrap(), &promoted));
        assert!(queue.pop_compute_lane().is_none());
        assert!(Arc::ptr_eq(&queue.pop(false, 1).unwrap(), &early));
        assert!(queue.pop(false, 1).is_none());
    }

    #[test]
    fn pipelines_known_to_take_long_leave_workers_for_the_others() {
        let new = || Arc::new(Pending::new(Vec::new(), None));
        let (long, longer, asked, quick) = (new(), new(), new(), new());
        let mut queue = Queue::new();
        for p in [&long, &longer, &asked] {
            assert_eq!(queue.push_as(p, EARLY, true), Some(true));
        }
        assert_eq!(queue.push_as(&quick, EARLY, false), Some(true));
        // The quick one first, then one long one at a time; one a draw asks
        // for waits for nobody.
        assert!(Arc::ptr_eq(&queue.pop(false, 1).unwrap(), &quick));
        assert!(Arc::ptr_eq(&queue.pop(false, 1).unwrap(), &long));
        assert!(queue.pop(false, 1).is_none());
        assert_eq!(queue.push_as(&asked, REQUESTED, true), Some(false));
        assert!(Arc::ptr_eq(&queue.pop(false, 1).unwrap(), &asked));
        assert!(!asked.was_slow.load(Ordering::Relaxed));
        assert!(queue.pop(false, 1).is_none());
        queue.slow_now -= 1;
        assert!(Arc::ptr_eq(&queue.pop(false, 1).unwrap(), &longer));
        assert!(queue.pop(false, 1).is_none());
    }

    /// The defaults are 0.8.2's: half a second a frame, draws not waited for
    /// in the screen budget.
    #[test]
    fn the_wait_defaults_are_half_a_second_and_no_wait_all() {
        if std::env::var_os("VICTORY_PIPELINE_WAIT_MS").is_none() {
            assert_eq!(wait_budget(), Duration::from_millis(500));
        }
        if std::env::var_os("VICTORY_PIPELINE_WAIT_ALL").is_none() {
            assert!(!wait_all());
            // A draw that is not a pass over the screen waits in the ordinary budget.
            let p = Pending::new(Vec::new(), None);
            assert_eq!(bucket(&p, u64::MAX - 100).0, 0);
        }
    }

    /// A pipeline whose wait ran out unmade is not waited for again.
    #[test]
    fn a_pipeline_whose_wait_ran_out_is_not_waited_for_again() {
        if std::env::var_os("VICTORY_PIPELINE_REWAIT").is_some() || std::env::var_os("VICTORY_PIPELINE_WAIT_MS").is_some() {
            return;
        }
        let p = Pending::new(Vec::new(), None);
        // A worker has it and never finishes.
        p.queue_state.store(MAKING, Ordering::Relaxed);
        let began = Instant::now();
        wait(&p, u64::MAX - 20);
        assert!(began.elapsed() >= TIMED_OUT_MIN);
        assert!(p.timed_out.load(Ordering::Relaxed));
        let again = Instant::now();
        wait(&p, u64::MAX - 19);
        assert!(again.elapsed() < Duration::from_millis(50));
    }

    /// The waits of one frame share one cap over every budget; what a wait did
    /// not use is given back.
    #[test]
    fn a_frames_waits_are_capped_together() {
        let s = Duration::from_secs;
        let cap = s(10);
        let mut total = frame_total::Total::new();
        let first = total.reserve(7, s(8), cap);
        assert_eq!(first, s(8));
        assert_eq!(total.reserve(7, s(8), cap), s(2));
        // 9 s of 10 waited: the 5 s mark is passed once.
        assert_eq!(total.give_back(7, first, s(7)), vec![5]);
        assert_eq!(total.reserve(7, s(8), cap), s(1));
        assert!(total.give_back(7, s(1), s(0)).is_empty());
        // Another frame starts with all of it.
        assert_eq!(total.reserve(8, s(3), cap), s(3));
        if std::env::var_os("VICTORY_PIPELINE_FRAME_CAP_MS").is_none() {
            assert_eq!(frame_cap(), s(10));
        }
    }

    /// A pipeline a draw waits for goes to the front of its list.
    #[test]
    fn a_waited_pipeline_goes_to_the_front() {
        let new = || Arc::new(Pending::new(Vec::new(), None));
        let (a, b, c) = (new(), new(), new());
        let mut queue = Queue::new();
        for p in [&a, &b, &c] {
            assert_eq!(queue.push(p, REQUESTED), Some(true));
        }
        assert!(queue.hurry(&c));
        assert!(!queue.hurry(&c));
        assert!(Arc::ptr_eq(&queue.pop(false, 1).unwrap(), &c));
        assert!(Arc::ptr_eq(&queue.pop(false, 1).unwrap(), &a));
        assert!(Arc::ptr_eq(&queue.pop(false, 1).unwrap(), &b));
    }

    /// Compute pipelines asked for in the first frames of the process, and in
    /// those from the world's first frame on, are once-only ones.
    #[test]
    fn the_early_window_counts_from_the_worlds_first_frame() {
        assert!(in_window(10, u64::MAX));
        assert!(!in_window(5_000, u64::MAX));
        assert!(in_window(5_000, 4_900));
        assert!(!in_window(5_100, 4_900));
        assert!(!in_window(4_800, 4_900));
    }

    /// Passes over the screen go before all others, and workers of their own
    /// take nothing else.
    #[test]
    fn passes_over_the_screen_go_first() {
        let of = |screen| {
            let mut p = Pending::new(Vec::new(), None);
            p.screen = screen;
            Arc::new(p)
        };
        let (world, screen) = (of(false), of(true));
        let mut queue = Queue::new();
        assert_eq!(queue.push(&world, REQUESTED), Some(true));
        assert_eq!(queue.push(&screen, REQUESTED), Some(true));
        assert!(Arc::ptr_eq(&queue.pop(true, 1).unwrap(), &screen));
        assert!(queue.pop(true, 1).is_none());
        assert!(Arc::ptr_eq(&queue.pop(false, 1).unwrap(), &world));
    }
}
