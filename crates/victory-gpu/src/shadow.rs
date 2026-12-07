//! Host copies of title buffers (decision 0007, step 3 and "Copies of title
//! memory"). Title buffers are title memory, which the host GPU cannot
//! read, so a buffer a draw uses gets a persistent host buffer of its size
//! on first use (system memory shaders may also write), and the ranges each
//! submission reads (vertex, index and constant data, buffer views) are
//! brought up to date from title memory before it runs: the 64 KiB pages
//! the title wrote since they were last copied ([`crate::watch`]: write
//! watching, or read-only guards on physical-page views), all of it where
//! neither works. A title GPU address inside the buffer is the same offset
//! in its copy. Ranges shaders write go back to title memory after the
//! submission ([`Shadow::gpu_writes`]).
//!
//! shortcut: only the ranges draws are known to read are brought up to
//! date (vertex and index buffer views, constant buffers in tables, root
//! descriptors, buffer views in tables); buffers read through directly
//! indexed heaps keep what their first use copied.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU8, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, RwLock};

use windows::Win32::Graphics::Direct3D12::ID3D12Resource;

use crate::host::{HostList, host};
use crate::watch::PAGE;

mod unwatched;
mod ownership_audit;
pub(crate) fn stage35_ownership_on() -> bool { ownership_audit::on() }
pub(crate) fn stage35_ownership_log() { ownership_audit::log(); }
pub(crate) use unwatched::{enabled as unwatched_diff_enabled, line as unwatched_diff_line};

struct Copied {
    pages: Vec<u64>,
    /// Number of entries in `pages` still equal to `0` (never copied whole).
    unfilled: usize,
    /// Two ranges of title memory taken whole, the last one and the longest,
    /// and the asking after which each was ([`Shadow::copy_stale`]). A page
    /// a range holds in part cannot say so in `pages`.
    ranged: [(usize, usize, u64); 2],
    // A previous exact clean-range proof, with the journal mutation serial.
    // Never used without repeating the pending-write and publication checks.
    proof: Option<(usize, usize, u64)>,
    // Cached lower bounds on the actual per-page stamps, not the two
    // partial-range certificates. None is invalidated/recomputed lazily.
    stage49_floors: Vec<Option<u64>>,
}

impl Copied {
    fn mark_page(&mut self, idx: usize, now: u64) {
        if let Some(at) = self.pages.get_mut(idx) {
            if *at == 0 && now != 0 {
                self.unfilled = self.unfilled.saturating_sub(1);
            } else if *at != 0 && now == 0 {
                self.unfilled += 1;
            }
            if let Some(floor) = self.stage49_floors.get_mut(idx / STAGE49_FLOOR_PAGES) {
                if let Some(min) = *floor {
                    if now < min { *floor = Some(now); }
                    else if *at == min && now > min { *floor = None; }
                }
            }
            *at = now;
        }
    }
    // The whole-region minimum may be lower than the exact range minimum;
    // that only loses filtering opportunities. Never infer an unfilled
    // page from a missing journal entry.
    fn stage49_floor(&mut self, first: usize, last: usize) -> u64 {
        if first >= last || last > self.pages.len() || last-first < 256 { return 0; }
        if self.stage49_floors.is_empty() {
            self.stage49_floors.resize(self.pages.len().div_ceil(STAGE49_FLOOR_PAGES),None);
        }
        let mut min = u64::MAX;
        for region in first/STAGE49_FLOOR_PAGES..=(last-1)/STAGE49_FLOOR_PAGES {
            let floor = match self.stage49_floors[region] {
                Some(floor) => floor,
                None => {
                    let lo=region*STAGE49_FLOOR_PAGES;
                    let hi=(lo+STAGE49_FLOOR_PAGES).min(self.pages.len());
                    let floor=self.pages[lo..hi].iter().copied().min().unwrap_or(0);
                    self.stage49_floors[region]=Some(floor);
                    floor
                }
            };
            min=min.min(floor);
            if min==0 { break; }
        }
        min
    }
}
const STAGE49_FLOOR_PAGES: usize = 64;
fn stage49_pending_sparse() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("VICTORY_STAGE49_PENDING_SPARSE"))
}
// Queries, filtered answers, certificate retries, pages not visited.
static STAGE49_PENDING: [AtomicU64;4] = [const { AtomicU64::new(0) };4];
fn stage49_floor_for(copied: &mut Copied, base: usize, a: usize, e: usize) -> u64 {
    if !stage49_pending_sparse() { return 0; }
    let Some(first)=(a/PAGE).checked_sub(base) else { return 0; };
    let Some(last)=e.div_ceil(PAGE).checked_sub(base) else { return 0; };
    copied.stage49_floor(first,last)
}
fn stage49_stale_filtered(base: usize, pages: &[u64], first: usize, last: usize, written: &[(usize,u64)]) -> Vec<usize> {
    // Only legal after a nonzero per-page floor has been revalidated.
    written.iter().filter_map(|&(p,w)| (p>=first && p<last && p>=base
        && pages.get(p-base).is_some_and(|&at| w>at)).then_some(p)).collect()
}

fn stage41_sparse_refresh() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("VICTORY_STAGE41_SPARSE_REFRESH"))
}
// Successful filtered plans, proof retries, sparse plans, pages not visited.
pub(crate) static STAGE41_REFRESH: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

/// The page loop used by both the dense and sparse refresh paths. The latter
/// is legal only when every requested byte has a previous copy; missing
/// journal entries cannot require a first fill in that case.
fn stale_runs(copied: &mut Copied, start: usize, end: usize, from: usize, to: usize,
    now: u64, ranged: u64, written: &[(usize, u64)], sparse: bool)
    -> (Vec<(usize, usize, Taken)>, Vec<(usize, u64)>) {
    let base = start / PAGE;
    let first = from / PAGE;
    let last = (to - 1) / PAGE;
    let mut runs: Vec<(usize, usize, Taken)> = Vec::new();
    let mut again_at = Vec::new();
    let mut visit = |page: usize, write: u64| {
        let taken = copied.pages[page - base].max(ranged);
        if taken != 0 && write <= taken { return; }
        if (page * PAGE).max(start) >= from && ((page + 1) * PAGE).min(end) <= to {
            copied.mark_page(page - base, now);
        }
        let kind = if taken == 0 { Taken::Never } else { Taken::Pages };
        if taken != 0 { again_at.push((page, taken)); }
        let lo = (page * PAGE).max(from);
        let hi = ((page + 1) * PAGE).min(to);
        if let Some(tail) = runs.last_mut() && tail.1 == lo && tail.2 == kind {
            tail.1 = hi;
        } else {
            runs.push((lo, hi, kind));
        }
    };
    if sparse {
        for &(page, write) in written {
            if page >= first && page <= last { visit(page, write); }
        }
    } else {
        let mut writes = written.iter().peekable();
        for page in first..=last {
            let write = match writes.peek() {
                Some(&&(p, w)) if p == page => { writes.next(); w }
                _ => 0,
            };
            visit(page, write);
        }
    }
    (runs, again_at)
}

#[cfg(test)]
#[test]
fn stage41_sparse_refresh_matches_dense_for_partial_and_complete_ranges() {
    let make = |pages: Vec<u64>| Copied { unfilled: pages.iter().filter(|&&v| v == 0).count(), pages,
        ranged: [(0, 0, 0); 2], proof: None, stage49_floors: Vec::new() };
    let start = 3 * PAGE + 17;
    let end = 10 * PAGE - 23;
    for (pages, ranged) in [(vec![4, 6, 5, 3, 5, 7, 2], 0), (vec![0, 6, 0, 3, 0, 7, 0], 5)] {
        let written = [(3, 7), (4, 6), (6, 9), (7, 8), (9, 3)];
        for (from, to) in [(start, end), (start + 13, end - 9), (4 * PAGE, 8 * PAGE)] {
            let mut a = make(pages.clone());
            let mut b = make(pages.clone());
            let expected = stale_runs(&mut a, start, end, from, to, 12, ranged,
                &written.iter().copied().filter(|&(p, _)| p >= from / PAGE && p < to.div_ceil(PAGE)).collect::<Vec<_>>(), false);
            let actual = stale_runs(&mut b, start, end, from, to, 12, ranged, &written, true);
            assert_eq!(actual, expected);
            assert_eq!(a.pages, b.pages);
            assert_eq!(a.unfilled, b.unfilled);
        }
    }
    // A never-filled page without a range certificate must still be copied.
    let mut a = make(vec![0; 7]);
    assert_eq!(stale_runs(&mut a, start, end, start, end, 12, 0, &[], false).0,
        vec![(start, end, Taken::Never)]);
}

/// A title buffer's host copy.
pub(crate) struct Shadow {
    /// Title memory's pages of 4 KiB (from the one `start` lies in on), a bit
    /// each, that what shaders wrote was put into since a refresh last looked
    /// at them ([`Shadow::take_landed`]); empty until then.
    landings: Mutex<Vec<u64>>,
    /// Whether any is.
    landing: std::sync::atomic::AtomicBool,
    /// The bytes of `buffer`, once asked.
    width: std::sync::OnceLock<u64>,
    root_flags: std::sync::OnceLock<i32>,
    hash_pc_backing: std::sync::OnceLock<bool>,
    pub(crate) buffer: ID3D12Resource,
    data: *mut u8,
    gpu: u64,
    /// Where the title buffer starts and how long it is.
    start: u64,
    len: u64,
    /// Per page of title memory from `start`'s on: the write-watch asking
    /// after which it was last copied (0: never), plus two ranges taken whole.
    copied: Mutex<Copied>,
    // Host-side content version for bounded producer certificates.
    final68_revision: AtomicU64,
    /// Lock-free lower bound on all entries of `copied.pages` once `copied.unfilled == 0`
    /// (`0` while any page has never been copied whole).
    min_taken: AtomicU64,
    /// Whether the memory is write-watched: unknown, yes, no.
    watched: AtomicU8,
    /// Whether a full, immutable upload has established the GPU copy.
    unwatched_baseline: unwatched::Baseline,
    /// Ranges shaders of a submission not yet copied back may be writing:
    /// title memory there is older than the copy.
    pending: Mutex<Vec<(usize, usize)>>,
    /// Lock-free fast-path mirror of `!pending.is_empty()`, updated under `pending`'s lock.
    has_pending: std::sync::atomic::AtomicBool,
    /// With [`relay`]: how many submissions not yet copied back declared
    /// each range of `pending` ([`Flights`]). Locked inside `pending`'s
    /// lock.
    flights: Mutex<Flights>,
    /// The copy's bytes before the submission ran, for the ranges its
    /// shaders write (`pending`), each at its offset in the copy: what the
    /// GPU wrote differs. Room for the whole copy; only those ranges' bytes
    /// are set (and read).
    before: Mutex<Option<Snapshot>>,
    /// Held shared while pieces of the copy are landed (`crate::land`), each
    /// its own bytes of it on several threads, and alone while title bytes
    /// go in under shader writes ([`Shadow::merge_under_writes`]), which
    /// takes `before`'s lock too. Taken ahead of that one.
    merging: RwLock<()>,
    /// With snapshots kept ([`keeps`]): which 64 KiB pieces of the snapshot
    /// hold the copy's bytes as they are now, and whether the snapshot is
    /// counted in [`KEPT_BYTES`].
    kept: Mutex<(Vec<bool>, bool)>,
    /// When the copy was last asked for (`crate::host::moment`): a window
    /// outside buffers nothing asked for in a while, and nothing holds, is
    /// let go ([`let_go_idle`]).
    used: AtomicU64,
    /// The lowest and highest title address asked for in the copy (a
    /// window is 4 MiB whatever was asked: measured for the memory line).
    asked: [AtomicU64; 2],
    /// Asks for the copy that gave no length (root views: they read from
    /// their address to the copy's end, whatever lies there).
    unsized_asks: AtomicU64,
    /// Whether shaders were ever declared to write it.
    written: std::sync::atomic::AtomicBool,
    // Lifetime write provenance for the addressed-store bitmap. 0 none,
    // 1 addressed only, 2 ordinary/unknown; never goes backwards.
    addressed_writes: AtomicU8,
    /// A number no other copy has had. Its address is no name for a copy:
    /// one let go and another made may share it.
    id: u64,
    /// With [`cards`], for a big title buffer: `buffer` is in the card's
    /// own memory, and this is the rest of the copy.
    card: Option<Card>,
    /// A window of title memory outside buffers, not a title buffer's copy.
    window: bool,
    /// An ordinary window whose shader-facing side was allocated in a DEFAULT heap.
    loose_local: bool,
    /// A by-address arena's local side, charged separately from ordinary windows.
    address_local: bool,
    /// Of a copy with two sides: only the dwords the title changed go up,
    /// as with [`send_changed`] ([`by_address`]).
    changes_only: std::sync::atomic::AtomicBool,
    /// Marked by [`Shadow::keep_card_words`]: shaders' writes in it are left
    /// on the card, and it goes up by changed dwords on their account.
    words_kept: std::sync::atomic::AtomicBool,
    /// The write watch's last asking when the copy was marked ([`Shadow::words_kept`]; 0 for a
    /// copy never marked). A page taken at or before it comes back as [`Taken::Compared`] the
    /// first time: the first answer for it after the marking may name it written whole (the
    /// guard's first answer after the kernel's watch), so it goes up by the dwords that changed,
    /// not whole as a reset. Taken again, it follows the reset rule.
    kept_at: AtomicU64,
    /// Whether its title memory is write-combined ([`Shadow::write_combined`]):
    /// 0 not known yet, 1 no, 2 yes.
    wc: AtomicU8,
    /// A window in card memory the CPU maps ([`window_mapped_for`]).
    mapped: bool,
    /// With `crate::inplace`: not a copy at all. `buffer` is placed in a
    /// heap opened on the title memory itself, so shaders read and write
    /// the title's own bytes and nothing is copied either way. The heap,
    /// and the bytes from the buffer's first byte to `start` (the heap
    /// begins on a 64 KiB line; a title buffer need not).
    place: Option<(windows::Win32::Graphics::Direct3D12::ID3D12Heap, u64)>,
    // Stage55: device-local feed, not a CPU mapping. The bias preserves the
    // logical bounds of nested registered buffers sharing one native resource.
    fed_bias: Option<u64>,
    fed_root: bool,
    // Stage65 standalone device-local buffer, not a global heap feed.
    native65: bool,
    /// With [`windows_tiled`], of a one-sided window: `buffer` is a reserved
    /// buffer, `data` is null, and its pages get tiles as they are filled
    /// ([`Shadow::ensure_page`], [`Shadow::cpu_at`]).
    tiled: Option<Tiled>,
}

/// What a copy in the card's memory ([`cards`]) has beside the buffer
/// shaders see.
struct Card {
    /// The CPU's side, in the PC's memory: what `data` maps. Title memory
    /// is copied into it as into any copy, and what changed in it goes to
    /// the card's side before the next submission.
    staging: ID3D12Resource,
    /// The card side's bytes as they were when the submission's shaders
    /// started, in the card's memory too, with its cached GPU virtual address:
    /// set once when shader writes are first declared for the copy, and
    /// compared with the card's side on the card after each submission that
    /// declares some.
    before: std::sync::OnceLock<(ID3D12Resource, u64)>,
    /// Serializes one-time creation of `before` in [`Shadow::card_make_before`].
    before_lock: Mutex<()>,
    // Queue-ordered hashes whose baseline has actually been requested.
    hash_known: Mutex<Vec<bool>>,
    /// Offsets of the copy whose bytes changed on the CPU's side and have
    /// not gone to the card's side yet.
    dirty: Mutex<Vec<(usize, usize)>>,
    /// With [`relay`]: the offsets that went from `dirty` to the card's
    /// side, each with the number of the send that took it
    /// ([`card_dirty`]), kept until a fetch sent after it has been merged.
    /// Locked inside `dirty`'s lock.
    sent: Mutex<SentRuns>,
    /// Whether something was put into `dirty` since it was last taken.
    touched: std::sync::atomic::AtomicBool,
    /// The copy itself, set once it is in an `Arc` ([`carded`]): put on
    /// [`TOUCHED`] when `touched` is set.
    me: std::sync::OnceLock<std::sync::Weak<Shadow>>,
    /// The buffers' bytes (the title buffer's, rounded up to 64 KiB).
    size: u64,
}

/// Whether the host copies of big title buffers are in the card's own
/// memory (on by default since run 75 showed it holds: the BVH skinning
/// list went from 50.5 to 4.5 ms on the card; `VICTORY_CARD_BUFFERS=0`
/// keeps every copy in the PC's memory, as before. Read when a copy is
/// made, so it takes a fresh start).
///
/// Every host copy was a buffer in the PC's memory that the card reads
/// and writes over the bus, so that our code can fill it and compare it.
/// The title's shaders read almost all their buffer data from a few big
/// title buffers (in the gameplay frame of run 69, 190-330 MB of distinct
/// ranges of the 174 MB heap per list against 0-13 MB elsewhere), and a
/// skinning dispatch of ONE group of 32 threads took 1.8 ms on the card
/// (run 70): the time of some 170 loads one after the other, not of the
/// arithmetic.
///
/// With the switch, a title buffer of [`card_limits`]' size or more has two
/// sides. Shaders see `Shadow::buffer`, in the card's memory. The CPU's
/// side (`Card::staging`, what `Shadow::data` maps) takes title memory as
/// before, and the ranges that changed in it are copied to the card's side
/// before each submission (`Host::card_before`). What shaders wrote is
/// found on the card: after the submission's lists a compute pass of ours
/// compares each declared range, by 64 KiB piece, with the card side's
/// bytes from before (`Card::before`), and only the pieces that differ are
/// fetched and merged into title memory, byte by byte as
/// [`Shadow::copy_back`] does (`Host::card_back`, [`Shadow::card_merge`]).
/// No snapshot is taken and nothing is compared on the CPU for such a copy.
///
/// What it assumes is what [`keeps`] assumes: shaders write a copy only in
/// ranges declared as written. A write outside them is seen by later
/// shaders, as before, and goes back to the title the next time a declared
/// range holds its piece (before: never).
pub(crate) fn cards() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_CARD_BUFFERS").is_none_or(|v| v != "0"))
}

/// Default `(min_mb, max_mb)` for [`card_limits`] chosen from the adapter's
/// local VRAM budget (`DXGI_QUERY_VIDEO_MEMORY_INFO.Budget`), in bytes.
///
/// - Unknown (`None`, e.g. WARP): `(16, 512)` MiB.
/// - `<= 12 GiB` (8â€“12 GB cards, whose WDDM budget is below 12 GiB): 16 MiB,
///   and 18% of the budget between 512 and 2048 MiB. At 512 an RTX 4070
///   SUPER (budget 11,229 MB) kept 592 MB of copies on the card and 5.7 GB in
///   the PC's memory, which its shaders read over the bus: the first scene
///   heavy scene's six heaviest compute passes took 42, 32, 27, 22, 19 and 19 ms
///   and the card was 97% busy at 3 fps; at 2048 (1,979 MB on the card) the
///   three heaviest took 0.19, 0.25 and 0.41 ms, all of the title's commands
///   27-44 ms a frame, and the release build ran gameplay at 21-25 fps
///   (2026-11-26, three runs).
/// - `> 12 GiB` and `< 20 GiB` (16 GB cards, whose WDDM budget is typically
///   ~13.5â€“15.2 GiB): `(4, 2048)` MiB.
/// - `>= 20 GiB` (24â€“32+ GB cards): `(1, (budget_mb / 4).min(8192))` MiB,
///   capping at 25% of local budget (at most 8 GiB) so "before" twins (up to 2x)
///   still leave headroom for textures and render targets.
fn default_card_limits_mb(local_vram_budget: Option<u64>) -> (u64, u64) {
    let Some(budget_bytes) = local_vram_budget else {
        return (16, 512);
    };
    let budget_mb = budget_bytes >> 20;
    const TWELVE_GIB_MB: u64 = 12 * 1024;
    const TWENTY_GIB_MB: u64 = 20 * 1024;
    if budget_mb <= TWELVE_GIB_MB {
        (16, (budget_mb * 18 / 100).clamp(512, 2048))
    } else if budget_mb < TWENTY_GIB_MB {
        (4, 2048)
    } else {
        (1, (budget_mb / 4).min(8192))
    }
}

/// Resolve `(min_bytes, max_bytes)` from the adapter's local VRAM budget and
/// optional explicit MiB overrides from `VICTORY_CARD_BUFFERS_MIN_MB` /
/// `VICTORY_CARD_BUFFERS_MB`.
fn resolve_card_limits(
    local_vram_budget: Option<u64>,
    min_mb_override: Option<u64>,
    max_mb_override: Option<u64>,
) -> (u64, u64) {
    const MIB: u64 = 1 << 20;
    let (default_min_mb, default_max_mb) = default_card_limits_mb(local_vram_budget);
    let min_bytes = min_mb_override.unwrap_or(default_min_mb).saturating_mul(MIB).max(MIB);
    let max_bytes = max_mb_override.unwrap_or(default_max_mb).saturating_mul(MIB);
    (min_bytes, max_bytes)
}

/// The smallest title buffer whose copy goes to the card's memory, and the
/// most bytes of such copies (their "before" twins not counted: a copy
/// shaders write takes its size twice), both in bytes:
/// `VICTORY_CARD_BUFFERS_MIN_MB` and `VICTORY_CARD_BUFFERS_MB`.
/// Defaults scale with the adapter's local VRAM budget (16 MiB / 512 MiB on
/// `<= 12 GiB` budgets, 4 MiB / 2048 MiB on 16 GB cards, 1 MiB / up to 8192 MiB
/// on `>= 20 GiB` budgets), and explicit env vars always override.
fn card_limits() -> (u64, u64) {
    static LIMITS: std::sync::OnceLock<(u64, u64)> = std::sync::OnceLock::new();
    *LIMITS.get_or_init(|| {
        let env_mb = |name: &str| std::env::var(name).ok().and_then(|v| v.trim().parse::<u64>().ok());
        let vram_budget = crate::host::host().and_then(|h| h.video_memory()).map(|[budget, ..]| budget);
        let (mut min_bytes, max_bytes) = resolve_card_limits(
            vram_budget,
            env_mb("VICTORY_CARD_BUFFERS_MIN_MB"),
            env_mb("VICTORY_CARD_BUFFERS_MB"),
        );
        // `VICTORY_CARD_BUFFERS_MIN_KB` (after fxceless c36971b2) says the
        // least size in KiB, so that it can go under 1 MiB: 64 is every title
        // buffer. Copies under 1 MiB are nearly all there are and few bytes;
        // in the PC's memory every load, store and atomic a shader does on
        // them crosses the bus.
        if let Some(kib) = std::env::var("VICTORY_CARD_BUFFERS_MIN_KB").ok().and_then(|v| v.trim().parse::<u64>().ok())
            && kib > 0
        {
            min_bytes = kib << 10;
        }
        if card_all() {
            min_bytes = 0;
        }
        tracing::info!(
            vram_budget_mb = vram_budget.map(|b| b >> 20),
            card_buffers_min_kb = min_bytes >> 10,
            card_buffers_max_mb = max_bytes >> 20,
            "card buffer limits"
        );
        (min_bytes, max_bytes)
    })
}

/// Bytes alive of copies' card sides, and of their "before" twins.
static CARD_BYTES: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// For the memory by holder (`crate::host::prof`): bytes alive of copies'
/// card sides, of their hashes, of windows' card sides, and of windows in
/// card memory the CPU maps.
pub(crate) fn card_parts() -> [u64; 4] {
    [
        CARD_BYTES[0].load(Ordering::Relaxed),
        CARD_BYTES[1].load(Ordering::Relaxed),
        WINDOW_CARD_BYTES.load(Ordering::Relaxed),
        WINDOW_MAPPED_BYTES.load(Ordering::Relaxed),
    ]
}

/// Whether the texture queue leaves room on the card for the card copies
/// of title buffers that are not made yet
/// (`VICTORY_CARD_ROOM_FOR_BUFFERS=1`; off by default).
///
/// The copies are made in one burst when the world loads (run 189: 94 of
/// its 95 within two seconds, right before the first world frame), and
/// [`card_for`] makes one only while the card is under eight tenths of its
/// budget. That held as long as the textures picked by index filled the
/// card after the burst. Since the texture queue keeps packed neighbours
/// (52b8060) it fills the card while the world loads: 85% and more at the
/// burst in runs 190 to 192, so one copy of 95 was made, the CPU looked
/// for shader writes in 600 to 720 MB a frame where it had been 30, and
/// the frame went from about 240 to 370-470 ms.
///
/// With the switch, the texture queue's rule (`resource::room`) counts the
/// part of [`card_limits`]' second number that no copy has taken yet as
/// used, and a copy may be made up to nine tenths of the budget: the room
/// it takes was kept for it. After the burst what is kept is what the
/// burst left of the limit (87 MB of 1,024 in run 189).
///
/// On by default from the build after run 199
/// (`VICTORY_CARD_ROOM_FOR_BUFFERS=0`: off, as before). Run 193 had it on and still made 31 copies of 95: the copies
/// and the world's render targets (+1,603 MB) arrive in the same first
/// world frame and raced for the 448 MB left under the line, and a copy
/// turned down is not asked for again (`lookup` asks once), while its room
/// went on being kept (616 MB to the end of the run). So now: the texture
/// queue also keeps room for the targets (`resource::targets_room_kept`),
/// a copy is made up to 97 hundredths of the budget (its room was kept),
/// and the room of a copy turned down is given up ([`CARD_REFUSED`]).
fn card_room_kept_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_CARD_ROOM_FOR_BUFFERS").is_none_or(|v| v != "0"))
}

/// Title buffers big enough for a copy in the card's memory that were
/// turned down for want of room, since the start, and their bytes: their
/// copies stay in the PC's memory for as long as the title keeps the
/// buffers, so no room is kept for them any more.
static CARD_REFUSED: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// The bytes of the card's memory the texture queue leaves free for card
/// copies of title buffers not made yet ([`card_room_kept_on`]): 0 with
/// the switch off or without card copies.
pub(crate) fn card_room_kept() -> u64 {
    if !card_room_kept_on() || !cards() {
        return 0;
    }
    // Not more than such copies came to in any session, whatever they may
    // come to: on a card of 24 GB a quarter of its budget was kept for them,
    // 5 GB that never came (941 MB in 97 copies after fifteen minutes), and
    // no texture was made any more with 5 GB of the card free (session
    // play-1125-0127: 1,453 passes refused, the ground and people black).
    // Keep the historical 1 GiB default. An explicit larger reservation lets
    // a measured workload prioritize shader buffers over indexed textures.
    // This is a planning reservation, not a WDDM residency reservation.
    static RESERVE: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    let reserve = *RESERVE.get_or_init(|| {
        let mb = std::env::var("VICTORY_CARD_RESERVE_MB")
            .ok()
            .and_then(|v| v.trim().parse::<u64>().ok())
            .unwrap_or(1024);
        let bytes = mb.saturating_mul(1 << 20).min(card_limits().1);
        tracing::info!(reserve_mb = bytes >> 20, "room reserved in texture admission for future card buffers (VICTORY_CARD_RESERVE_MB)");
        bytes
    });
    reserve.saturating_sub(CARD_BYTES[0].load(Ordering::Relaxed).saturating_add(CARD_REFUSED[1].load(Ordering::Relaxed)))
}

/// The copies in the card's memory.
static CARDED: Mutex<Vec<std::sync::Weak<Shadow>>> = Mutex::new(Vec::new());

/// The copies in the card's memory whose `touched` was set since
/// [`card_dirty`] last took them (a copy may be on it twice). Before, each
/// submission looked at every copy (some 3,900 in the first gameplay area,
/// about 28 submissions a frame) to find the few dozen with changes.
static TOUCHED: Mutex<Vec<std::sync::Weak<Shadow>>> = Mutex::new(Vec::new());

/// `shadow`, just made with a card side, is noted among the copies in the
/// card's memory; the copies let go are dropped from the list once it has
/// doubled since that was last done.
fn carded(shadow: &Arc<Shadow>) {
    static KEPT: AtomicUsize = AtomicUsize::new(0);
    let Some(card) = &shadow.card else {
        return;
    };
    let _ = card.me.set(Arc::downgrade(shadow));
    let mut carded = CARDED.lock().unwrap_or_else(|e| e.into_inner());
    carded.push(Arc::downgrade(shadow));
    if carded.len() >= 2 * KEPT.load(Ordering::Relaxed).max(1024) {
        carded.retain(|weak| weak.strong_count() > 0);
        KEPT.store(carded.len(), Ordering::Relaxed);
    }
}

/// Since the last frame line: bytes copied to card sides and the ranges
/// they were; pieces compared on the card, pieces fetched and their
/// bytes; the waits for the card the fetches added and their microseconds.
pub(crate) static CARD_STATS: [AtomicU64; 7] = [const { AtomicU64::new(0) }; 7];

pub(crate) fn live_span_bytes() -> u64 {
    CARD_BYTES[0].load(Ordering::Relaxed)
        + WINDOW_CARD_BYTES.load(Ordering::Relaxed)
        + WINDOW_MAPPED_BYTES.load(Ordering::Relaxed)
}

/// [`CARD_STATS`], taken; then the copies in the card's memory, their
/// bytes and their "before" twins' bytes.
pub(crate) fn card_stats() -> [u64; 10] {
    let mut out = [0u64; 10];
    for (i, stat) in CARD_STATS.iter().enumerate() {
        out[i] = stat.swap(0, Ordering::Relaxed);
    }
    out[7] = CARDED.lock().unwrap_or_else(|e| e.into_inner()).iter().filter(|w| w.strong_count() > 0).count() as u64;
    out[8] = CARD_BYTES[0].load(Ordering::Relaxed)
        + WINDOW_CARD_BYTES.load(Ordering::Relaxed)
        + WINDOW_MAPPED_BYTES.load(Ordering::Relaxed);
    out[9] = CARD_BYTES[1].load(Ordering::Relaxed);
    out
}

/// Bytes alive in the card's memory of copies and windows, and of their
/// "before" twins ([`card_stats`] without taking the per-frame counts).
pub(crate) fn card_stats_alive() -> [u64; 2] {
    [
        CARD_BYTES[0].load(Ordering::Relaxed) + WINDOW_CARD_BYTES.load(Ordering::Relaxed) + WINDOW_MAPPED_BYTES.load(Ordering::Relaxed),
        CARD_BYTES[1].load(Ordering::Relaxed),
    ]
}

/// The bytes of the hashes kept on the card for a copy of `size` bytes: 16
/// for each 64 KiB piece (a copy that does not start on a piece boundary
/// has one piece more).
pub(crate) fn card_hash_bytes(size: u64) -> u64 {
    (size / PIECE as u64 + 2) * 16
}

/// A buffer of `size` bytes in the card's memory for a title buffer's
/// copy, if the copy is to be there: [`cards`] is on, the size is within
/// [`card_limits`] and below 1 GiB (the compare counts in 32 bits), and the
/// host has what it takes (`Host::card_ready`).
fn card_for(size: u64) -> Option<ID3D12Resource> {
    let there = card_room_for(size);
    if there.is_some() || !card_all() || size >= 1 << 30 {
        return there;
    }
    // Two sides all the same, the card's in the PC's memory.
    let host = host()?;
    if !cards() || !host.card_ready() {
        return None;
    }
    let (buffer, _) = host.shared_buffer(size)?;
    CARD_BYTES[0].fetch_add(size, Ordering::Relaxed);
    Some(buffer)
}

/// Whether every title buffer's copy has two sides, however small
/// (`VICTORY_CARD_ALL=1`; off by default).
///
/// A copy with one side, in the PC's memory, is what the card reads while
/// our refreshes write it: a submission that is prepared changes it under
/// the ones in the air ahead of it. The title's CPU does not write what they
/// still read, but its own buffer copies are done by us at preparing
/// (`crate::host::send` has the order of those right for copies with two
/// sides), and so are the bytes put in beside shaders' writes.
fn card_all() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_CARD_ALL").is_some_and(|v| v == "1"))
}

/// [`card_for`] in the card's own memory.
fn card_room_for(size: u64) -> Option<ID3D12Resource> {
    if !cards() {
        return None;
    }
    let (least, most) = card_limits();
    if size < least || size >= 1 << 30 {
        return None;
    }
    let host = host()?;
    if !host.card_ready() {
        return None;
    }
    crate::ahead::want_card();
    // Only while the card has room: with this copy on it, a fifth of the
    // budget the system gives us must still be free. Copies are made when
    // the world loads, before the textures fill the card; the texture
    // queue's own rule (`resource::room`: nine tenths of the budget) counts
    // them, so the card's use stays where it was and the textures' share
    // shrinks by the copies' bytes, at most `card_limits`' second number.
    // (With `card_room_kept_on` the texture queue kept this copy's room
    // free, and the copy may go up to the queue's own line.)
    let hundredths = if card_room_kept_on() { 97 } else { 80 };
    if let Some([budget, used, ..]) = host.video_memory()
        && used + size > budget / 100 * hundredths
    {
        // Said, with the numbers it was decided by: run 193 made 31 copies
        // of 95 and no line named the others. The first 64, then every
        // 32nd.
        let n = CARD_REFUSED[0].fetch_add(1, Ordering::Relaxed) + 1;
        let bytes = CARD_REFUSED[1].fetch_add(size, Ordering::Relaxed) + size;
        if n <= 64 || n.is_multiple_of(32) {
            tracing::info!(
                "no card copy for a title buffer of {} KiB: the card has {} MB in use of a budget of {} MB and a copy is made up to \
                 {} MB; the copies made hold {} MB of at most {} MB; {} buffers turned down so far ({} MB), frame {}",
                size >> 10,
                used >> 20,
                budget >> 20,
                (budget / 100 * hundredths) >> 20,
                CARD_BYTES[0].load(Ordering::Relaxed) >> 20,
                most >> 20,
                n,
                bytes >> 20,
                crate::frame::current()
            );
        }
        return None;
    }
    if CARD_BYTES[0].fetch_add(size, Ordering::Relaxed) + size > most {
        CARD_BYTES[0].fetch_sub(size, Ordering::Relaxed);
        return None;
    }
    // (one made ahead, if it is of that size and one is in store: `crate::ahead`)
    let ahead = if size == crate::ahead::SIZE { crate::ahead::card() } else { None };
    let buffer = ahead.or_else(|| {
        crate::residency::reserve_growth(crate::memory_admission::GrowthKind::Local, size, true)?
            .make(|| host.uav_buffer(size))
    });
    if buffer.is_none() {
        CARD_BYTES[0].fetch_sub(size, Ordering::Relaxed);
    }
    buffer
}

/// The most bytes of windows outside buffers whose copies go to the card's
/// memory (`VICTORY_CARD_WINDOWS_MB`; 0, the default, none).
///
/// Windows are two thirds of the PC memory the card shares (run 104: 861
/// windows, 3,552 MB of 5,400), and every draw that takes vertices, indices
/// or constants from the title's own allocator reads them over the bus.
/// Shaders write none of them (run 91: "0.0 MB compared in 0 ranges of
/// windows"), so a window on the card needs only what a card copy has
/// already: the CPU's side takes title memory as before, and what changed
/// in it goes up before each submission. No hashes, no compare, no fetch,
/// unless a shader does declare a write to it one day.
///
/// A window goes to the card while there is room under this number and
/// while a fifth of the card's budget is free, as title buffers do
/// (`card_for`): textures keep their room, and once they have filled the
/// card later windows stay where they are. The CPU's side stays in the PC's
/// memory, so the memory shared with the card does not shrink by this
/// alone; what moves is what shaders read.
///
/// Unset, it follows the card's budget ([`default_window_card_mb`]).
fn window_card_most() -> u64 {
    static MOST: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *MOST.get_or_init(|| {
        let asked = std::env::var("VICTORY_CARD_WINDOWS_MB").ok().and_then(|v| v.trim().parse::<u64>().ok());
        let budget = || crate::host::host().and_then(|h| h.video_memory()).map(|[budget, ..]| budget);
        let mb = asked.unwrap_or_else(|| default_window_card_mb(budget()));
        tracing::info!(window_card_mb = mb, asked = asked.is_some(), "card room for windows");
        mb << 20
    })
}

/// The default of [`window_card_most`], in MiB, from the card's budget in
/// bytes: none when it is not known; 9% of it, at most 1024 MiB, from 8 GiB
/// on. 1024 on a 12 GB RTX card (budget 11,229 MB), with the copies of title
/// buffers at 2048 ([`default_card_limits_mb`]), moved the reads of the
/// title's allocator off the bus: the release build's gameplay went from
/// 3 to 21-25 fps (2026-11-26).
///
/// From a budget of 6.5 GiB on: an 8 GB card's budget is 7.1 to 7.3 GB, under
/// the 8 GiB this began at, so on those cards (#414, #440, #441) every window
/// stayed in the PC's memory and shaders read the title's allocator over the
/// bus. A window still goes to the card only while a fifth of the budget is
/// free.
fn default_window_card_mb(local_vram_budget: Option<u64>) -> u64 {
    match local_vram_budget.map(|b| b >> 20) {
        Some(mb) if mb >= 6 * 1024 + 512 => (mb * 9 / 100).min(1024),
        _ => 0,
    }
}

/// Bytes alive of windows' card sides ([`window_card_most`]).
static WINDOW_CARD_BYTES: AtomicU64 = AtomicU64::new(0);
static ADDRESS_LOCAL_BYTES: AtomicU64 = AtomicU64::new(0);
// WINDOW_CARD_BYTES also includes address-memory arenas and optional nonlocal
// twins. Those must not consume the independent ordinary-window allowance.
static LOOSE_LOCAL_BYTES: AtomicU64 = AtomicU64::new(0);
static LOOSE_LOCAL_REFUSED: AtomicU64 = AtomicU64::new(0);
// Byte totals of the same refused requests, classified at the decision point.
static LOOSE_REFUSED_BUDGET: AtomicU64 = AtomicU64::new(0);
static LOOSE_REFUSED_ALLOWANCE: AtomicU64 = AtomicU64::new(0);
static LOOSE_REFUSED_DRIVER: AtomicU64 = AtomicU64::new(0);

pub(crate) fn window_refusal_stats() -> [u64; 3] {
    [LOOSE_REFUSED_BUDGET.load(Ordering::Relaxed),
     LOOSE_REFUSED_ALLOWANCE.load(Ordering::Relaxed),
     LOOSE_REFUSED_DRIVER.load(Ordering::Relaxed)]
}

fn separate_window_budget() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("VICTORY_WINDOW_SEPARATE_BUDGET"))
}

fn window_room_percent() -> u64 {
    static PERCENT: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *PERCENT.get_or_init(|| std::env::var("VICTORY_WINDOW_ROOM_PERCENT").ok()
        .and_then(|v| v.trim().parse::<u64>().ok()).unwrap_or(80).clamp(80, 92))
}

/// Temporary room for local ordinary windows during loading. Never reserves
/// more than their allowance, and never keeps room indefinitely for a scene
/// that does not create windows. This is policy headroom, not a DXGI reservation.
pub(crate) fn window_room_kept() -> u64 {
    static SETTINGS: std::sync::OnceLock<(u64, u64)> = std::sync::OnceLock::new();
    let (reserve, until) = *SETTINGS.get_or_init(|| {
        let read = |name: &str| std::env::var(name).ok().and_then(|v| v.trim().parse::<u64>().ok());
        (read("VICTORY_WINDOW_RESERVE_MB").unwrap_or(0).min(2048) << 20,
         read("VICTORY_WINDOW_RESERVE_MS").unwrap_or(120_000).min(600_000))
    });
    if reserve == 0 || !cards() || !separate_window_budget() { return 0; }
    crate::memory_admission::window_reserve(reserve, window_card_most(),
        LOOSE_LOCAL_BYTES.load(Ordering::Relaxed), crate::host::now_ms(), until)
}

/// Requested heap placement, not physical residency; the WDDM may page it.
pub(crate) fn window_placement_stats() -> [u64; 4] {
    [LOOSE_LOCAL_BYTES.load(Ordering::Relaxed), WINDOW_CARD_BYTES.load(Ordering::Relaxed),
     WINDOW_MAPPED_BYTES.load(Ordering::Relaxed), LOOSE_LOCAL_REFUSED.load(Ordering::Relaxed)]
}

/// A buffer in the card's memory for a window of `size` bytes, if it is to
/// be there ([`window_card_most`]).
fn window_card_for(size: u64) -> Option<(ID3D12Resource, bool)> {
    let there = window_room_for(size);
    if there.is_some() || !windows_own() || !cards() {
        return there.map(|buffer| (buffer, true));
    }
    // Two sides all the same, the card's in the PC's memory.
    let host = host()?;
    if !host.card_ready() {
        return None;
    }
    let (buffer, _) = host.shared_buffer(size)?;
    WINDOW_CARD_BYTES.fetch_add(size, Ordering::Relaxed);
    Some((buffer, false))
}

/// The most bytes of windows outside buffers that lie in the card's memory
/// and are filled by the CPU through the bus (`VICTORY_WINDOWS_BAR_MB`; 0, the
/// default, none): one buffer (`D3D12_HEAP_TYPE_GPU_UPLOAD`), no CPU's side, no
/// copy to send and no list of changes, unlike [`window_card_most`]. The CPU
/// only writes them, as no shader is declared to write a window; if one were,
/// its snapshot and compare would read through the bus, right but slow. In a
/// captured frame the lists take 26 ms of the card instead of 29, the frame 32
/// instead of 36; filling them costs the CPU what it did.
///
/// Windows go there while a fifth of the card's budget is free, as with
/// [`window_room_for`], which this comes before.
fn window_mapped_most() -> u64 {
    static MOST: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *MOST.get_or_init(|| {
        std::env::var("VICTORY_WINDOWS_BAR_MB").ok().and_then(|v| v.trim().parse::<u64>().ok()).unwrap_or(0) << 20
    })
}

/// `VICTORY_WINDOWS_BAR_FROM_BUDGET=1` (off): the room for windows in card
/// memory the CPU maps is sized from the card's budget as well as from
/// `VICTORY_WINDOWS_BAR_MB`: at most a quarter of the budget, and at most
/// what is left of four fifths of it beside everything else of ours in use
/// on the card. Without it the room is `VICTORY_WINDOWS_BAR_MB` alone and
/// the budget is weighed only by the window's own length when it is
/// admitted: tiled windows admitted while the card is still empty take
/// their tiles later, past the budget (a 6 GB budget at 7.2 GB in use with
/// 1.5 GB of such tiles). Read once.
fn bar_from_budget() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var_os("VICTORY_WINDOWS_BAR_FROM_BUDGET").is_some_and(|v| v == "1");
        if on {
            tracing::info!(
                "the room for windows in card memory the CPU maps is sized from the card's budget too \
                 (VICTORY_WINDOWS_BAR_FROM_BUDGET=1): a quarter of it at most, and what is left of four fifths of it"
            );
        }
        on
    })
}

/// Since the start: windows in card memory the CPU maps refused because the
/// room from the budget ([`bar_from_budget`]) was smaller than
/// `VICTORY_WINDOWS_BAR_MB`'s; the room at the last look (bytes).
static BAR_BUDGET: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// The room for windows in card memory the CPU maps now: `most`
/// (`VICTORY_WINDOWS_BAR_MB`), and with [`bar_from_budget`] no more than
/// [`bar_room_of`] gives for the card's `budget` and what is `used` of it.
fn window_mapped_room(most: u64, video: impl FnOnce() -> Option<[u64; 4]>) -> u64 {
    if !bar_from_budget() {
        return most;
    }
    let Some([budget, used, ..]) = video() else {
        return most;
    };
    let room = bar_room_of(most, budget, used, WINDOW_MAPPED_BYTES.load(Ordering::Relaxed));
    BAR_BUDGET[1].store(room, Ordering::Relaxed);
    room
}

/// [`bar_from_budget`]'s room: `most`, a quarter of `budget`, and four
/// fifths of `budget` less what is `used` of it by other than such windows
/// (`windows`: theirs, inside `used`), the least of the three.
fn bar_room_of(most: u64, budget: u64, used: u64, windows: u64) -> u64 {
    let others = used.saturating_sub(windows);
    most.min(budget / 4).min((budget / 10 * 8).saturating_sub(others))
}

/// The bytes of tiles held by tiled windows in card memory the CPU maps
/// (inside the card copies of title buffers and windows: for the memory line).
pub(crate) fn mapped_window_tiles() -> u64 {
    TILED[1][2].load(Ordering::Relaxed)
}

/// Bytes alive of windows in card memory the CPU maps: the whole length of
/// a window made in one piece, and of a tiled one ([`windows_tiled`]) the
/// tiles it holds, never its length nor the room kept for it
/// ([`MAPPED_RESERVED`]). So it is card memory in use, as the memory lines
/// and [`card_stats`] count it.
static WINDOW_MAPPED_BYTES: AtomicU64 = AtomicU64::new(0);

/// A buffer for a window of `size` bytes in card memory the CPU maps, if it is
/// to be there ([`window_mapped_most`]).
fn window_mapped_for(size: u64) -> Option<(ID3D12Resource, *mut u8)> {
    let most = window_mapped_most();
    if most == 0 {
        return None;
    }
    let host = host()?;
    if let Some([budget, used, ..]) = host.video_memory()
        && used + size > budget / 10 * 8
    {
        return None;
    }
    let _growth = crate::residency::reserve_growth(crate::memory_admission::GrowthKind::Local, size, true)?;
    let room = window_mapped_room(most, || host.video_memory());
    let alive = WINDOW_MAPPED_BYTES.fetch_add(size, Ordering::Relaxed) + size;
    if alive > room {
        WINDOW_MAPPED_BYTES.fetch_sub(size, Ordering::Relaxed);
        if alive <= most {
            BAR_BUDGET[0].fetch_add(1, Ordering::Relaxed);
        }
        return None;
    }
    let made = _growth.make(|| host.mapped_card_buffer(size, true));
    if made.is_none() {
        WINDOW_MAPPED_BYTES.fetch_sub(size, Ordering::Relaxed);
    }
    made
}

/// Whether windows outside buffers have two sides too, so that submissions
/// in the air read the bytes they were prepared with (`VICTORY_WINDOWS_OWN=1`;
/// off by default: it takes the windows' bytes again, 3.3 GB in capture
/// replay2, and what changes in them under submissions in the air is what the
/// title's CPU writes, which it does not while they read it).
fn windows_own() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_WINDOWS_OWN").is_some_and(|v| v == "1"))
}

/// [`window_card_for`] in the card's own memory.
fn window_room_for(size: u64) -> Option<ID3D12Resource> {
    let most = window_card_most();
    if most == 0 || !cards() {
        return None;
    }
    let host = host()?;
    if !host.card_ready() {
        return None;
    }
    if let Some([budget, used, ..]) = host.video_memory()
        && !crate::memory_admission::window_fits(budget, used, size, window_room_percent())
    {
        LOOSE_LOCAL_REFUSED.fetch_add(size, Ordering::Relaxed);
        LOOSE_REFUSED_BUDGET.fetch_add(size, Ordering::Relaxed);
        return None;
    }
    // Charge both ledgers on success, only the selected one for admission.
    // Ordinary windows are created under LOOSE's write lock; the combined
    // counter also has independent arena writers, as before.
    let (limit, other) = if separate_window_budget() {
        (&LOOSE_LOCAL_BYTES, &WINDOW_CARD_BYTES)
    } else {
        (&WINDOW_CARD_BYTES, &LOOSE_LOCAL_BYTES)
    };
    use crate::memory_admission::CardRefusal;
    let Some(_growth) = crate::residency::reserve_growth(crate::memory_admission::GrowthKind::Local, size, true) else {
        LOOSE_LOCAL_REFUSED.fetch_add(size, Ordering::Relaxed);
        LOOSE_REFUSED_BUDGET.fetch_add(size, Ordering::Relaxed);
        return None;
    };
    match crate::memory_admission::try_card_reason(limit, size, most, || _growth.make(|| host.uav_buffer(size))) {
        Ok(buffer) => {
            other.fetch_add(size, Ordering::Relaxed);
            Some(buffer)
        }
        Err(reason) => {
            LOOSE_LOCAL_REFUSED.fetch_add(size, Ordering::Relaxed);
            match reason {
                CardRefusal::Allowance => &LOOSE_REFUSED_ALLOWANCE,
                CardRefusal::Allocation => &LOOSE_REFUSED_DRIVER,
            }.fetch_add(size, Ordering::Relaxed);
            None
        }
    }
}

/// Whether one-sided windows (plain ones in the PC's memory, and those in
/// card memory the CPU maps) are reserved buffers whose 64 KiB pages are
/// given tiles of memory as they are filled (`VICTORY_WINDOWS_TILED=1`; off
/// by default; `crate::tilepool`). A window holds memory only for the pages
/// copied into or written by shaders; a page never given a tile reads
/// zeros. Never for windows in place nor for windows with two sides. Read
/// once.
pub(crate) fn windows_tiled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_WINDOWS_TILED").is_some_and(|v| v == "1"))
}

// The plain sparse experiment is distinct from the historical mapped
// experiment. Keep committed mapped/local windows as the first choices.
fn stage50_plain_sparse() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("VICTORY_STAGE50_PLAIN_SPARSE")) && windows_tiled()
}

// Initial admission is deliberately bounded: a fully named window has
// little sparse upside, and a large request can cause a heap creation storm.
// An unsized root asks for one byte here; its actual read/write ranges
// are admitted later, before submission. This is not a shader-access proof.
fn stage50_initial_pages(start: u64, len: u64, address: u64, end: u64) -> Option<std::ops::Range<usize>> {
    if len == 0 || len > 16<<20 || !start.is_multiple_of(TILE as u64) || !len.is_multiple_of(TILE as u64) { return None; }
    if address < start || end <= address || end > start.checked_add(len)? { return None; }
    let first = ((address-start)/(TILE as u64)) as usize;
    let last = ((end-start).div_ceil(TILE as u64)) as usize;
    let pages = len as usize/TILE;
    (last-first <= 128 && (last-first)*4 <= pages*3).then_some(first..last)
}

// Candidates, successful sparse owners, initial fallback, transactions,
// admitted pages, failed transactions. Never report nominal VA as residency.
static STAGE50_SPARSE: [AtomicU64;6] = [const { AtomicU64::new(0) };6];

/// A page of a tiled window, and the tile it is given (as `crate::watch::PAGE`
/// and [`PIECE`]: a page of title memory, a piece of the compare and a tile
/// are the same 64 KiB of a window, which starts on a 64 KiB line).
const TILE: usize = crate::tilepool::TILE as usize;

const _: () = assert!(TILE == PAGE && TILE == PIECE);

/// What a page without a tile reads.
static ZEROS: [u8; TILE] = [0; TILE];

/// The pages of a tiled window ([`windows_tiled`]).
struct Tiled {
    kind: crate::tilepool::Kind,
    /// Per page, its tile once it has one.
    tiles: Mutex<Vec<Option<crate::tilepool::Tile>>>,
    /// Per page, its tile's 64 KiB as the CPU reaches them (null: no tile),
    /// set under the lock of `tiles` and read without it.
    cpu: Vec<std::sync::atomic::AtomicPtr<u8>>,
    /// Pages whose tile could not be had (each time).
    failed: AtomicU64,
    /// Of a window in card memory the CPU maps: the room kept for it while
    /// it is young ([`Reserve`]).
    reserve: Option<Arc<Reserve>>,
}

impl Tiled {
    fn new(kind: crate::tilepool::Kind, len: u64, reserve: Option<Arc<Reserve>>) -> Tiled {
        let pages = len as usize / TILE;
        Tiled {
            kind,
            tiles: Mutex::new((0..pages).map(|_| None).collect()),
            cpu: (0..pages).map(|_| std::sync::atomic::AtomicPtr::new(std::ptr::null_mut())).collect(),
            failed: AtomicU64::new(0),
            reserve,
        }
    }
}

/// The room under `VICTORY_WINDOWS_BAR_MB` kept for a tiled window in card
/// memory the CPU maps that was admitted less than [`RESERVE_AGE`] ago: a
/// window is filled mostly right after it is made, and if only the tiles
/// held were counted, many windows admitted at once would all fit and then
/// fill far past the limit. Each tile the window takes uses up a tile of
/// what is kept; what is left once it is old enough is given back
/// ([`release_reserves`]), or when it goes.
struct Reserve {
    /// Bytes kept and not used up yet, also counted in [`MAPPED_RESERVED`].
    left: AtomicU64,
    /// When the window was admitted.
    since: std::time::Instant,
}

impl Reserve {
    /// A tile of `bytes` was taken: up to that much of what is kept is used
    /// up (never below none), and no longer counted as kept.
    fn use_up(&self, bytes: u64) {
        let was = self.left.fetch_update(Ordering::Relaxed, Ordering::Relaxed, |left| Some(left.saturating_sub(bytes)));
        let used = was.unwrap_or(0).min(bytes);
        MAPPED_RESERVED.fetch_sub(used, Ordering::Relaxed);
    }

    /// What is left is no longer kept; its bytes are returned.
    fn give_back(&self) -> u64 {
        let left = self.left.swap(0, Ordering::Relaxed);
        MAPPED_RESERVED.fetch_sub(left, Ordering::Relaxed);
        left
    }
}

/// How long a tiled window in card memory the CPU maps keeps the room
/// kept for it ([`Reserve`]).
const RESERVE_AGE: std::time::Duration = std::time::Duration::from_secs(10);

/// Bytes kept, and not used up yet, for the young tiled windows in card
/// memory the CPU maps ([`Reserve`]). Counted only when a window is
/// admitted, not as card memory in use.
static MAPPED_RESERVED: AtomicU64 = AtomicU64::new(0);

/// The young tiled windows in card memory the CPU maps, by what is kept for
/// them ([`release_reserves`]).
static YOUNG: Mutex<Vec<Arc<Reserve>>> = Mutex::new(Vec::new());

/// Since the start: rooms kept for young windows given back at
/// [`RESERVE_AGE`] with bytes still left, and those bytes; windows refused
/// card memory the CPU maps when tiled (the card's budget or the room).
static RESERVE_STATS: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

/// The share of its length kept for a young tiled window in card memory the
/// CPU maps, in percent (`VICTORY_WINDOWS_TILED_RESERVE_PERCENT`; 75 by
/// default, held to 25..=100). Read once.
fn reserve_percent() -> u64 {
    static PERCENT: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *PERCENT.get_or_init(|| {
        std::env::var("VICTORY_WINDOWS_TILED_RESERVE_PERCENT")
            .ok()
            .and_then(|v| v.trim().parse::<u64>().ok())
            .unwrap_or(75)
            .clamp(25, 100)
    })
}

/// The bytes kept for a young tiled window of `len` bytes: its share
/// ([`reserve_percent`]), rounded up to whole tiles (never more than `len`,
/// which is whole tiles).
fn reserve_share(len: u64) -> u64 {
    let tile = TILE as u64;
    (len * reserve_percent()).div_ceil(100).div_ceil(tile) * tile
}

/// Once a second (`let_go_idle`): what is still kept for tiled windows
/// admitted [`RESERVE_AGE`] ago or longer is given back (counted), and the
/// windows gone since are dropped from [`YOUNG`] (theirs was given back as
/// they went).
fn release_reserves() {
    if !windows_tiled() {
        return;
    }
    let now = std::time::Instant::now();
    let mut young = YOUNG.lock().unwrap_or_else(|e| e.into_inner());
    young.retain(|reserve| {
        if Arc::strong_count(reserve) == 1 {
            return false;
        }
        if now.duration_since(reserve.since) < RESERVE_AGE {
            return true;
        }
        let left = reserve.give_back();
        if left > 0 {
            RESERVE_STATS[0].fetch_add(1, Ordering::Relaxed);
            RESERVE_STATS[1].fetch_add(left, Ordering::Relaxed);
        }
        false
    });
}

/// [`TILED`]'s place for `kind`.
fn tiled_at(kind: crate::tilepool::Kind) -> usize {
    usize::from(kind == crate::tilepool::Kind::Mapped)
}

/// Of the tiled windows alive, plain and mapped: how many, the bytes of
/// their length, the bytes of their tiles.
static TILED: [[AtomicU64; 3]; 2] = [const { [const { AtomicU64::new(0) }; 3] }; 2];

/// Since the start: pages of tiled windows whose tile could not be had
/// (each time, for any reason); pages that got their tile for shader writes
/// (a declared range's pages that had none); pages shaders were declared to
/// write that could not have one, so their writes were dropped.
static TILED_PAGES: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

/// Since the last frame-rate line, the refreshes of title buffers' copies by
/// the way they went: [0] the write watch or the guards named what changed
/// (`take_all`), [1] the copy's two sides compared for what changed (memory
/// that is not watched), [2] copied whole; each the refreshes, the bytes
/// looked at, the bytes copied and the microseconds of all threads. Log
/// only: what the frame line's "copies" are made of.
pub(crate) static REFRESH_PATHS: [[AtomicU64; 4]; 3] = [const { [const { AtomicU64::new(0) }; 4] }; 3];

/// Whether refreshes by the write watch or the guards count, before they
/// copy, how many of the bytes they copy changed (`VICTORY_COPY_CHANGED=1`;
/// off: it reads every byte copied twice). For telling stale runs, copied
/// whole for a write anywhere in them, from changed bytes.
pub(crate) fn copy_changed() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_COPY_CHANGED").is_some_and(|v| v == "1"))
}

/// Since the last frame-rate line, with [`copy_changed`]: bytes of the runs
/// about to be copied looked at, and of them those in 64-byte lines that differ.
pub(crate) static COPY_CHANGED: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// Since the last frame-rate line: the write watch's answers asked by
/// refreshes and their microseconds (the cost a newly watched reservation
/// adds); since the start: copies marked not watched for good (they are
/// copied whole from then on). Log only.
pub(crate) static WATCH_ASKED: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

/// Since the start: reservations at an address of the title's own given a
/// write watch (`VICTORY_WATCH_ALL_RESERVES`), their MB, and those refused
/// with it (made again without).
pub(crate) static RESERVES_WATCHED: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

/// A reservation of `bytes` at the title's own address was given a write
/// watch (`ok`), or was refused with it and made without.
pub fn reserve_watched(bytes: u64, ok: bool) {
    if ok {
        RESERVES_WATCHED[0].fetch_add(1, Ordering::Relaxed);
        RESERVES_WATCHED[1].fetch_add(bytes, Ordering::Relaxed);
    } else {
        RESERVES_WATCHED[2].fetch_add(1, Ordering::Relaxed);
        static SAID: std::sync::Once = std::sync::Once::new();
        SAID.call_once(|| tracing::warn!(bytes, "a reservation was refused with a write watch: made without it (VICTORY_WATCH_ALL_RESERVES)"));
    }
}

/// With [`windows_tiled`]: a buffer for a window of `size` bytes in card
/// memory the CPU maps, reserved (its pages get tiles of
/// `crate::tilepool::Kind::Mapped` as they are filled), if it is to be
/// there, with the room kept for it while it is young ([`Reserve`]).
///
/// The card's budget is weighed as [`window_mapped_for`] weighs it, by the
/// whole length. Against `VICTORY_WINDOWS_BAR_MB` what counts is the tiles
/// such windows hold (and the whole windows: [`WINDOW_MAPPED_BYTES`]) and
/// the room still kept for young ones ([`MAPPED_RESERVED`]), and the window
/// is admitted only if its own share ([`reserve_share`]) fits beside them.
/// Its length itself is not counted: its tiles are, as it takes them.
///
/// `Err(true)`: admitted, but no reserved buffer could be made (the caller
/// asks for a whole one instead); `Err(false)`: refused, or no room for
/// such windows at all.
fn window_mapped_tiled(size: u64) -> Result<(ID3D12Resource, Arc<Reserve>), bool> {
    let most = window_mapped_most();
    if most == 0 {
        return Err(false);
    }
    let Some(host) = host() else {
        return Err(false);
    };
    if let Some([budget, used, ..]) = host.video_memory()
        && used + size > budget / 10 * 8
    {
        RESERVE_STATS[2].fetch_add(1, Ordering::Relaxed);
        return Err(false);
    }
    let share = reserve_share(size);
    let room = window_mapped_room(most, || host.video_memory());
    let kept = MAPPED_RESERVED.fetch_add(share, Ordering::Relaxed) + share;
    let alive = WINDOW_MAPPED_BYTES.load(Ordering::Relaxed) + kept;
    if alive > room {
        MAPPED_RESERVED.fetch_sub(share, Ordering::Relaxed);
        RESERVE_STATS[2].fetch_add(1, Ordering::Relaxed);
        if alive <= most {
            BAR_BUDGET[0].fetch_add(1, Ordering::Relaxed);
        }
        return Err(false);
    }
    let Some(buffer) = crate::tilepool::reserved_buffer(size) else {
        MAPPED_RESERVED.fetch_sub(share, Ordering::Relaxed);
        return Err(true);
    };
    let reserve = Arc::new(Reserve {
        left: AtomicU64::new(share),
        since: std::time::Instant::now(),
    });
    YOUNG.lock().unwrap_or_else(|e| e.into_inner()).push(reserve.clone());
    Ok((buffer, reserve))
}

/// The first tiled window: said once, with which kinds can be had.
fn tiled_first() {
    static SAID: std::sync::Once = std::sync::Once::new();
    SAID.call_once(|| {
        tracing::info!(
            "tiled windows: on, plain usable={} mapped usable={} (VICTORY_WINDOWS_TILED)",
            crate::tilepool::usable(crate::tilepool::Kind::Plain),
            crate::tilepool::usable(crate::tilepool::Kind::Mapped),
        );
    });
}

/// For the memory lines, with [`windows_tiled`] (none without): the pool's
/// line (`crate::tilepool::line`), then per kind the tiled windows alive,
/// the MB of their length and of their tiles; the room under
/// `VICTORY_WINDOWS_BAR_MB` (the MB of tiles held by mapped windows, the MB
/// still kept for young ones, the room itself, the rooms kept given back at
/// [`RESERVE_AGE`] and their MB, the windows refused); the pages whose tile
/// could not be had, the pages given tiles for shader writes, and the pages
/// shaders write whose writes were dropped for want of a tile.
pub(crate) fn tiled_line() -> Option<String> {
    if !windows_tiled() {
        return None;
    }
    let get = |a: &AtomicU64| a.load(Ordering::Relaxed);
    let kind = |i: usize| format!("{} ({} MB long, {} MB of tiles)", get(&TILED[i][0]), get(&TILED[i][1]) >> 20, get(&TILED[i][2]) >> 20);
    Some(format!(
        "{}; tiled windows: plain {}, mapped {}; room for mapped windows: {} MB of tiles held, {} MB kept for windows younger \
         than {} s, of {} MB (VICTORY_WINDOWS_BAR_MB); kept room given back: {} ({} MB); mapped windows refused: {}; pages whose \
         tile could not be had: {}; pages given tiles for shader writes: {}; shader-written pages without a tile (writes dropped): {}; \
         room from the card's budget (VICTORY_WINDOWS_BAR_FROM_BUDGET): {} MB at the last look, windows refused for it {}",
        crate::tilepool::line(),
        kind(0),
        kind(1),
        get(&TILED[1][2]) >> 20,
        get(&MAPPED_RESERVED) >> 20,
        RESERVE_AGE.as_secs(),
        window_mapped_most() >> 20,
        get(&RESERVE_STATS[0]),
        get(&RESERVE_STATS[1]) >> 20,
        get(&RESERVE_STATS[2]),
        get(&TILED_PAGES[0]),
        get(&TILED_PAGES[1]),
        get(&TILED_PAGES[2]),
        if bar_from_budget() { get(&BAR_BUDGET[1]) >> 20 } else { window_mapped_most() >> 20 },
        get(&BAR_BUDGET[0]),
    ))
}

/// What went up, by send: its number, and the offsets, in order and joined
/// (a refresh sends thousands of runs of a few words).
#[derive(Default)]
struct SentRuns(Vec<(u64, Vec<(usize, usize)>)>);

impl SentRuns {
    #[cfg(test)]
    fn note(&mut self, number: u64, ranges: Vec<(usize, usize)>) {
        self.note_joined(number, joined(ranges));
    }

    /// `ranges` are in order and joined.
    fn note_joined(&mut self, number: u64, ranges: Vec<(usize, usize)>) {
        if ranges.is_empty() {
            return;
        }
        match self.0.iter_mut().find(|s| s.0 == number) {
            Some((_, all)) => *all = crate::hot_ranges::merge_joined(std::mem::take(all), ranges),
            None => self.0.push((number, ranges)),
        }
    }

    /// Sends up to `number` are of no use any more.
    fn forget(&mut self, number: u64) {
        self.0.retain(|s| s.0 > number);
    }

    /// Adds to `out` what sends after `number` took of `[from, to)`.
    fn near(&self, number: u64, from: usize, to: usize, out: &mut Vec<(usize, usize)>) {
        for (_, ranges) in self.0.iter().filter(|s| s.0 > number) {
            let first = ranges.partition_point(|r| r.1 <= from);
            out.extend(ranges[first..].iter().take_while(|r| r.0 < to).copied());
        }
    }

    #[cfg(test)]
    fn of(all: &[(usize, usize, u64)]) -> SentRuns {
        let mut sent = SentRuns::default();
        for &(a, b, number) in all {
            sent.note(number, vec![(a, b)]);
        }
        sent
    }
}

/// The copies in the card's memory whose CPU side changed since they were
/// last asked: each with the changed offsets, in order and joined where
/// they touch. The ranges are taken: the caller copies them to the card's
/// side (`Host::card_before`).
///
/// With [`relay`], `sent_as` is the number of the send that takes them
/// (`crate::host`'s order of the queue): each range is noted with it, in
/// the same lock that took it, so that a merge of pieces fetched before
/// that send knows the card did not hold these bytes yet
/// ([`Shadow::card_merge_relay`]). Notes of sends that every fetch still to
/// be merged came after are dropped.
pub(crate) fn card_dirty(sent_as: u64) -> Vec<(Arc<Shadow>, Vec<(usize, usize)>)> {
    let mut out: Vec<(Arc<Shadow>, Vec<(usize, usize)>)> = Vec::new();
    let mut touched = std::mem::take(&mut *TOUCHED.lock().unwrap_or_else(|e| e.into_inner()));
    touched.sort_unstable_by_key(|weak| weak.as_ptr() as usize);
    touched.dedup_by(|a, b| a.ptr_eq(b));
    let fetched = RELAY_FETCHED.load(Ordering::Acquire);
    for weak in touched {
        let Some(shadow) = weak.upgrade() else {
            continue;
        };
        let ranges = shadow
            .card
            .as_ref()
            .filter(|c| c.touched.swap(false, Ordering::AcqRel))
            .map(|c| {
                let mut dirty = c.dirty.lock().unwrap_or_else(|e| e.into_inner());
                let ranges = joined(std::mem::take(&mut *dirty));
                if relay() {
                    let mut sent = c.sent.lock().unwrap_or_else(|e| e.into_inner());
                    sent.forget(fetched);
                    sent.note_joined(sent_as, ranges.clone());
                }
                ranges
            })
            .unwrap_or_default();
        if !ranges.is_empty() {
            // Outside dirty/sent locks. The observation never authorizes a skip.
            if ownership_audit::on() && relay() {
                for &(a, b) in &ranges {
                    ownership_audit::scheduled(shadow.id, shadow.start as usize + a, shadow.start as usize + b, sent_as);
                }
            }
            out.push((shadow, ranges));
        }
    }
    out
}

/// Diagnostics (`crate::host::upcheck`, nothing in the air): copies whose
/// pages the write watch and the guards hold for unchanged since they were
/// taken, compared with title memory, `most` bytes a call in turn. `say` gets
/// the copy, the title address of a page that is not the same, the words that
/// differ and the first of them (its address, the copy's value, title
/// memory's). Returns the bytes compared.
pub(crate) fn stale_pages(most: usize, say: &mut dyn FnMut(&Shadow, usize, usize, (usize, u32, u32))) -> usize {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let mut all: Vec<Arc<Shadow>> = buffers_read().values().filter_map(|e| e.shadow.clone()).collect();
    all.extend(LOOSE.write().unwrap_or_else(|e| e.into_inner()).values().cloned());
    all.retain(|s| !s.in_place() && s.watched.load(Ordering::Relaxed) == 1);
    all.sort_by_key(|s| s.id);
    let next = NEXT.load(Ordering::Relaxed);
    let turn = all.partition_point(|s| s.id < next);
    let mut done = 0;
    let mut title = vec![0u8; PAGE];
    for shadow in all[turn..].iter().chain(&all[..turn]) {
        if done >= most {
            NEXT.store(shadow.id, Ordering::Relaxed);
            break;
        }
        let (start, end) = (shadow.start as usize, (shadow.start + shadow.len) as usize);
        // (What it finds written stays noted for the next refresh.)
        let Some((_, written)) = crate::watch::writes(start, end, true) else {
            continue;
        };
        let written: std::collections::HashMap<usize, u64> = written.into_iter().collect();
        let copied = shadow.copied.lock().unwrap_or_else(|e| e.into_inner()).pages.clone();
        for (i, &at) in copied.iter().enumerate() {
            let page = start / PAGE + i;
            if at == 0 || written.get(&page).is_some_and(|&w| w > at) {
                continue;
            }
            let (lo, hi) = ((page * PAGE).max(start), ((page + 1) * PAGE).min(end));
            let title = &mut title[..hi - lo];
            if !crate::host::read_into(lo as *const u8, title) {
                continue;
            }
            done += hi - lo;
            // SAFETY: inside the mapping (of a tiled window: inside the
            // page's tile, or zeros), as `lo..hi` lies in one page; nothing
            // is in the air and the submission lock is held.
            let held = unsafe { std::slice::from_raw_parts(shadow.held_at(lo - start), hi - lo) };
            if held == title {
                continue;
            }
            let word = |b: &[u8], k: usize| u32::from_le_bytes([b[k], b[k + 1], b[k + 2], b[k + 3]]);
            let differ: Vec<usize> = (0..(hi - lo) & !3).step_by(4).filter(|&k| word(held, k) != word(title, k)).collect();
            // Written meanwhile: not stale, and the next refresh sees it.
            let again = crate::watch::writes(lo, hi, true).is_none_or(|(_, w)| w.iter().any(|&(p, w)| p == page && w > at));
            if let Some(&k) = differ.first()
                && !again
            {
                say(shadow, lo, differ.len(), (lo + k, word(held, k), word(title, k)));
            }
        }
    }
    done
}

/// Diagnostics (`VICTORY_WATCH_BYTES=<bytes>[,<bytes>]`, hex with `0x` or decimal): for every copy of a title
/// buffer of exactly one of these lengths, the first 128 bytes of title memory and of the copy's CPU side, as
/// words and as floats, whenever either changed since the last look. Written to follow two small buffers the
/// title's CPU code and its shaders share (one capture, 2026-11-29): the table of 384 light colours and
/// strengths (0x1800 bytes) that scales what emissive surfaces show, whose entry for a small display surface held
/// 0.55 where sunlit entries hold thousands, and the 32 bytes the exposure pass stores from a pixel shader.
#[cfg(feature = "diagnostics")]
pub(crate) fn watched_lengths() -> Vec<String> {
    static LENGTHS: std::sync::OnceLock<Vec<u64>> = std::sync::OnceLock::new();
    let lengths = LENGTHS.get_or_init(|| {
        std::env::var("VICTORY_WATCH_BYTES")
            .map(|v| {
                v.split(',')
                    .filter_map(|n| {
                        let n = n.trim();
                        n.strip_prefix("0x").map_or_else(|| n.parse().ok(), |h| u64::from_str_radix(h, 16).ok())
                    })
                    .collect()
            })
            .unwrap_or_default()
    });
    if lengths.is_empty() {
        return Vec::new();
    }
    static SEEN: Mutex<Option<std::collections::HashMap<u64, (Vec<u8>, Vec<u8>)>>> = Mutex::new(None);
    let mut all: Vec<Arc<Shadow>> = buffers_read().values().filter_map(|e| e.shadow.clone()).collect();
    all.extend(LOOSE.read().unwrap_or_else(|e| e.into_inner()).values().cloned());
    // (A tiled window has no one mapping; its first 128 bytes lie in its
    // first page, read through it below.)
    all.retain(|s| lengths.contains(&s.len) && !s.in_place() && (!s.data.is_null() || s.tiled.is_some()));
    all.sort_by_key(|s| s.start);
    all.dedup_by_key(|s| s.start);
    let mut seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
    let seen = seen.get_or_insert_with(Default::default);
    let mut lines = Vec::new();
    for s in all.iter().take(24) {
        let n = (s.len as usize).min(128);
        let mut title = vec![0u8; n];
        if !crate::host::read_into(s.start as *const u8, &mut title) {
            continue;
        }
        // SAFETY: inside the copy's mapping (`n` is at most its length, and at most 128 bytes,
        // inside a tiled window's first page or zeros); read only, and a torn read of bytes a
        // refresh is writing is no harm to a diagnostic.
        let copy = unsafe { std::slice::from_raw_parts(s.held_at(0), n) }.to_vec();
        if seen.get(&s.start).is_some_and(|(t, c)| *t == title && *c == copy) {
            continue;
        }
        let show = |b: &[u8]| {
            b.chunks_exact(4)
                .map(|w| {
                    let w = u32::from_le_bytes([w[0], w[1], w[2], w[3]]);
                    let f = f32::from_bits(w);
                    if w == 0 {
                        "0".to_owned()
                    } else if f.is_finite() && (1e-6..1e9).contains(&f.abs()) {
                        format!("{f:.4}")
                    } else {
                        format!("{w:#x}")
                    }
                })
                .collect::<Vec<_>>()
                .join(" ")
        };
        lines.push(format!(
            "watched copy {:#x}+{:#x} ({}{}): title memory [{}]{}",
            s.start,
            s.len,
            if s.carded() {
                "on the card"
            } else if s.tiled.is_some() {
                "tiled"
            } else {
                "in PC memory"
            },
            if s.writes_pending() { ", shader writes pending" } else { "" },
            show(&title),
            if title == copy { "; the copy holds the same".to_owned() } else { format!("; THE COPY HOLDS [{}]", show(&copy)) }
        ));
        seen.insert(s.start, (title, copy));
    }
    lines
}

/// Copies of memory (from, to, bytes: apart), on several threads if they are
/// many.
#[allow(dead_code)]
pub(crate) fn copy_all(copies: Vec<(usize, usize, usize)>) {
    let bytes: usize = copies.iter().map(|c| c.2).sum();
    if bytes > 4 << 20 {
        wide(copy_jobs(copies));
        return;
    }
    for (src, dst, len) in copies {
        // SAFETY: the caller's ranges.
        unsafe { std::ptr::copy_nonoverlapping(src as *const u8, dst as *mut u8, len) };
    }
}

/// A title buffer copy was done on the CPU into `[dst, dst + len)`: all of it
/// goes up to the copies in the card's memory that hold it, whether their
/// CPU side held the same before or not. Left out is what shaders in the air
/// may be writing (such a copy waits for them, or is done on the card).
pub(crate) fn send_copied(dst: usize, len: usize) {
    for shadow in carded_copies() {
        let (start, end) = (shadow.start as usize, (shadow.start + shadow.len) as usize);
        let (from, to) = (dst.max(start), (dst + len).min(end));
        if from >= to {
            continue;
        }
        // The authoritative declarations are ordered by PR #108. Calculate
        // gaps under the lock, but do not hold it while copying.
        let gaps = {
            let pending = shadow.pending.lock().unwrap_or_else(|e| e.into_inner());
            crate::write_ranges::uncovered(from, to, pending.iter().copied())
        };
        for (a, b) in gaps {
            shadow.copy(a, b);
        }
    }
}

/// The copies in the card's memory (diagnostics: `crate::host::upcheck`).
pub(crate) fn carded_copies() -> Vec<Arc<Shadow>> {
    CARDED.lock().unwrap_or_else(|e| e.into_inner()).iter().filter_map(std::sync::Weak::upgrade).collect()
}

/// Ranges in order, those that overlap or touch as one.
fn joined(mut ranges: Vec<(usize, usize)>) -> Vec<(usize, usize)> {
    // (The sort that finds what is in order already: they come as a few
    // stretches of tens of thousands in order, put behind one another.)
    ranges.sort();
    crate::hot_ranges::coalesce_sorted(ranges)
}

/// Runs of pieces to hash again (`Host::card_before`), those that overlap
/// or touch as one, in order: every piece of `runs` is in the result once
/// and no other piece is. Ranges sent up lie close together (514 a frame
/// for 87 MB in run 102), and each had a pass of its own over its pieces,
/// so a piece that held several ranges was hashed once for each.
pub(crate) fn joined_piece_runs(mut runs: Vec<CardSpan>) -> Vec<CardSpan> {
    runs.sort_unstable_by_key(|r| r.first);
    let mut out: Vec<CardSpan> = Vec::new();
    for run in runs {
        match out.last_mut() {
            Some(last) if run.first <= last.first + last.pieces => {
                last.pieces = last.pieces.max(run.first + run.pieces - last.first);
                last.to = last.to.max(run.to);
            }
            _ => out.push(run),
        }
    }
    out
}

// Every newly declared piece gets its pre-submission baseline, and every
// upload into an already-initialized piece updates it. Never compare an
// uninitialized hash. Merge overlapping work even if it came from both.
fn lazy_hash_selection(known: &mut [bool], requested: &[CardSpan], uploads: &[CardSpan]) -> Vec<CardSpan> {
    let mut runs = Vec::new();
    for (wanted, spans) in [(true,requested),(false,uploads)] {
        for span in spans {
            let mut first = None;
            let end = (span.first + span.pieces).min(known.len() as u32);
            for p in span.first..end {
                let k = &mut known[p as usize];
                let hash = if wanted { let new = !*k; *k = true; new } else { *k };
                if hash { first.get_or_insert(p); }
                else if let Some(a) = first.take() { runs.push(CardSpan { first:a,pieces:p-a,..*span }); }
            }
            if let Some(a) = first { runs.push(CardSpan { first:a,pieces:end-a,..*span }); }
        }
    }
    joined_piece_runs(runs)
}

#[test]
fn stage16_lazy_baselines() {
    let span = |first,pieces| CardSpan { first,pieces,from:first*65536,to:(first+pieces)*65536,skew:0 };
    let mut known = [false,true,false,false,false];
    let runs = lazy_hash_selection(&mut known,&[span(2,2)],&[span(0,3)]);
    let pieces: Vec<_> = runs.iter().flat_map(|r| r.first..r.first+r.pieces).collect();
    assert_eq!(pieces,vec![1,2,3]);
    assert_eq!(known,[false,true,true,true,false]);
    assert!(lazy_hash_selection(&mut known,&[span(2,2)],&[]).is_empty());
}

/// A declared range of a copy in the card's memory, as the compare on the
/// card takes it: its offsets in the copy, its first 64 KiB piece (pieces
/// are cut at multiples of 64 KiB of title memory; piece 0 holds offset
/// 0), how many pieces hold it, and where the copy starts in piece 0.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct CardSpan {
    pub(crate) from: u32,
    pub(crate) to: u32,
    pub(crate) first: u32,
    pub(crate) pieces: u32,
    pub(crate) skew: u32,
}

/// [`CardSpan`] for offsets `[from, to)` (`from < to`) of a copy of title
/// memory from `start` on.
fn card_span_of(start: usize, from: usize, to: usize) -> CardSpan {
    let pieces = pieces_of(start, from, to);
    CardSpan {
        from: from as u32,
        to: to as u32,
        first: pieces.start as u32,
        pieces: pieces.len() as u32,
        skew: (start % PIECE) as u32,
    }
}

/// The offsets of piece `i` of `span` that lie in the span, for a copy of
/// `len` bytes of title memory from `start` on: what is fetched and merged
/// of a piece the compare found differing.
fn card_piece_of(start: usize, len: usize, span: &CardSpan, i: u32) -> (usize, usize) {
    let (lo, hi) = piece_at(start, len, (span.first + i) as usize);
    (lo.max(span.from as usize), hi.min(span.to as usize))
}

/// The offsets [`Shadow::card_hashed`] gives, for a card's buffer of `size`
/// bytes for title memory from `start` on.
fn card_hashed_of(start: usize, size: usize, piece: usize) -> (usize, usize) {
    let (lo, hi) = piece_at(start, size, piece);
    (lo & !15, hi.next_multiple_of(16))
}

/// Pieces of `ranges` as sorted disjoint runs (`from`/`to` are piece-aligned
/// bounds, unused by sync rehash passes): the bitset join the batched passes'
/// [`joined_piece_runs`] is checked against.
#[cfg(test)]
fn card_piece_runs_of(start: usize, len: usize, ranges: &[(usize, usize)]) -> Vec<CardSpan> {
    if ranges.is_empty() || len == 0 {
        return Vec::new();
    }
    let first_base = start / PIECE;
    let total_pieces = (start + len - 1) / PIECE - first_base + 1;
    let words = total_pieces.div_ceil(64);
    let mut bits = vec![0u64; words];
    for &(a, b) in ranges {
        let to = b.min(len);
        if to == 0 {
            continue;
        }
        let from = a.min(to - 1);
        let p0 = (start + from) / PIECE - first_base;
        let p1 = (start + to - 1) / PIECE - first_base;
        if p0 == p1 {
            bits[p0 / 64] |= 1u64 << (p0 & 63);
        } else {
            let w0 = p0 / 64;
            let w1 = p1 / 64;
            if w0 == w1 {
                let count = p1 - p0 + 1;
                let mask = if count == 64 { u64::MAX } else { ((1u64 << count) - 1) << (p0 & 63) };
                bits[w0] |= mask;
            } else {
                bits[w0] |= u64::MAX << (p0 & 63);
                for w in &mut bits[w0 + 1..w1] {
                    *w = u64::MAX;
                }
                let tail = (p1 & 63) + 1;
                bits[w1] |= if tail == 64 { u64::MAX } else { (1u64 << tail) - 1 };
            }
        }
    }
    let skew = (start % PIECE) as u32;
    let mut out = Vec::new();
    let mut run_start: Option<usize> = None;
    let emit = |out: &mut Vec<CardSpan>, s: usize, end: usize| {
        let (lo, _) = piece_at(start, len, s);
        let (_, hi) = piece_at(start, len, end - 1);
        out.push(CardSpan {
            from: lo as u32,
            to: hi as u32,
            first: s as u32,
            pieces: (end - s) as u32,
            skew,
        });
    };
    for (wi, &word) in bits.iter().enumerate() {
        let base = wi * 64;
        if word == 0 {
            if let Some(s) = run_start.take() {
                emit(&mut out, s, base);
            }
            continue;
        }
        if word == u64::MAX {
            if run_start.is_none() {
                run_start = Some(base);
            }
            continue;
        }
        let mut rem = word;
        while rem != 0 {
            let tz = rem.trailing_zeros() as usize;
            let ones = (rem >> tz).trailing_ones() as usize;
            let seg_lo = base + tz;
            let seg_hi = seg_lo + ones;
            match run_start {
                Some(s) if seg_lo == base => {
                    if seg_hi < base + 64 {
                        emit(&mut out, s, seg_hi);
                        run_start = None;
                    }
                }
                Some(s) => {
                    emit(&mut out, s, base);
                    if seg_hi == base + 64 {
                        run_start = Some(seg_lo);
                    } else {
                        emit(&mut out, seg_lo, seg_hi);
                        run_start = None;
                    }
                }
                None => {
                    if seg_hi == base + 64 {
                        run_start = Some(seg_lo);
                    } else {
                        emit(&mut out, seg_lo, seg_hi);
                    }
                }
            }
            if tz + ones >= 64 {
                break;
            }
            rem &= u64::MAX << (tz + ones);
        }
    }
    if let Some(s) = run_start {
        emit(&mut out, s, total_pieces);
    }
    out
}

#[cfg(test)]
mod bar_room_tests {
    use super::bar_room_of;

    /// The room from the budget: the least of the asked room, a quarter of the budget, and what is
    /// left of four fifths of it beside the others in use (the windows' own bytes not counted
    /// twice).
    #[test]
    fn bar_room_goes_by_the_budget() {
        const MB: u64 = 1 << 20;
        // A 6 GB budget, 4 GB in use of which 1 GB the windows': 4.8 - 3 = 1.8 GB left, a quarter 1.5 GB.
        assert_eq!(bar_room_of(2048 * MB, 6144 * MB, 4096 * MB, 1024 * MB), 1536 * MB);
        // The same card fuller: 4.8 GB - 4.5 GB others = 0.3 GB.
        assert_eq!(bar_room_of(2048 * MB, 6144 * MB, 5632 * MB, 1024 * MB), 6144 * MB / 10 * 8 - 4608 * MB);
        // Others past four fifths: no room.
        assert_eq!(bar_room_of(2048 * MB, 6144 * MB, 6000 * MB, 0), 0);
        // A 12 GB card with room: the asked 3 GB is held to a quarter of 11,229 MB.
        assert_eq!(bar_room_of(3072 * MB, 11229 * MB, 4000 * MB, 0), 11229 * MB / 4);
        // Asked less than all: the asked.
        assert_eq!(bar_room_of(1024 * MB, 11229 * MB, 4000 * MB, 0), 1024 * MB);
    }
}

#[cfg(test)]
mod guard_tests {
    use super::{GUARD_EVERY, guard_picks};

    /// The guard keeps one range in 64 whole, the first among them, and no two in a row.
    #[test]
    fn the_guard_keeps_one_range_in_sixty_four() {
        let kept: Vec<u64> = (0..256).filter(|&n| guard_picks(n)).collect();
        assert_eq!(kept, vec![0, 64, 128, 192]);
        assert_eq!(GUARD_EVERY, 64);
    }
}

#[cfg(test)]
mod stream_tests {
    use super::{WINDOW, stream_len};

    /// A stream reaches to the next texture, 64 KiB at least and never past its cell; with no
    /// texture there it is an ask without a length.
    #[test]
    fn a_stream_reaches_to_the_next_texture() {
        let at = 5 * WINDOW + 0x3000;
        let limit = 6 * WINDOW;
        let next = |n: Option<u64>| {
            move |a: u64, l: u64| {
                assert_eq!((a, l), (at, limit));
                n
            }
        };
        assert_eq!(stream_len(at, next(Some(at + 0x2_0000))), Some(0x2_0000));
        assert_eq!(stream_len(at, next(Some(at + 0x100))), Some(64 << 10), "64 KiB at least");
        assert_eq!(stream_len(at, next(None)), None);
        let near = 6 * WINDOW - 0x1000;
        assert_eq!(stream_len(near, |_, l| Some(l - 0x800)), Some(0x1000), "not past the cell");
    }
}

#[cfg(test)]
mod card_tests {
    use super::{CardSpan, PIECE, card_hashed_of, card_piece_of, card_piece_runs_of, card_span_of, joined, joined_piece_runs};

    #[test]
    fn card_piece_runs_bitset_matches_joined_piece_runs() {
        let check = |start: usize, len: usize, ranges: &[(usize, usize)]| {
            let want: Vec<(u32, u32)> = joined_piece_runs(
                ranges
                    .iter()
                    .filter_map(|&(a, b)| {
                        let to = b.min(len);
                        (to > 0).then(|| card_span_of(start, a.min(to - 1), to))
                    })
                    .collect(),
            )
            .into_iter()
            .map(|s| (s.first, s.pieces))
            .collect();
            let got: Vec<(u32, u32)> = card_piece_runs_of(start, len, ranges)
                .into_iter()
                .map(|s| (s.first, s.pieces))
                .collect();
            assert_eq!(got, want, "start={start:#x} len={len:#x} ranges={ranges:?}");
        };

        let start = 0x1000_1234usize;
        let len = PIECE * 200 + 777;
        check(
            start,
            len,
            &[
                (0, 16),
                (PIECE * 63 - 10, PIECE * 65 + 20),
                (PIECE * 66, PIECE * 135),
                (PIECE * 199, len + 1024),
                (PIECE * 3, PIECE * 3 + 4),
                (PIECE * 4, PIECE * 4 + 4),
                (PIECE * 3 + 12, PIECE * 3 + 16),
            ],
        );
        assert!(card_piece_runs_of(start, len, &[]).is_empty());
        assert!(card_piece_runs_of(start, 0, &[(0, 16)]).is_empty());
        assert!(card_piece_runs_of(start, len, &[(0, 0), (16, 0)]).is_empty());

        // `skew == 0`, `total_pieces % 64 == 0` with last bit set, full 64-bit
        // single-word run (`count == 64`), and odd `a >= b` / `a >= len` inputs.
        check(0x2000_0000, PIECE * 128, &[(0, PIECE * 64), (PIECE * 127, PIECE * 128)]);
        check(0x2000_0000, PIECE * 64, &[(0, PIECE * 64)]);
        check(0x2000_0000, PIECE * 64, &[(PIECE * 10, PIECE * 5), (PIECE * 90, PIECE * 99), (0, 0)]);

        // Fixed-seed randomized parity against `card_span_of` + `joined_piece_runs`.
        let mut rng = 0x9e37_79b9_7f4a_7c15u64;
        let mut next = || {
            rng ^= rng << 13;
            rng ^= rng >> 7;
            rng ^= rng << 17;
            rng as usize
        };
        for &(s, l) in &[
            (0x1000_0000usize, PIECE * 64),
            (0x1000_0000, PIECE * 128),
            (0x1000_1234, PIECE * 127 + 1),
            (0x1000_fff0, PIECE * 193 + 33),
            (0x0, PIECE * 3),
        ] {
            for _ in 0..32 {
                let n = next() % 24;
                let mut ranges = Vec::with_capacity(n);
                for _ in 0..n {
                    let a = next() % (l + PIECE * 2);
                    let b = match next() % 6 {
                        0 => a.saturating_add(next() % (PIECE * 80) + 1),
                        1 => next() % (l + PIECE * 2) + 1,
                        _ => a.saturating_add(next() % (PIECE * 3) + 1),
                    };
                    ranges.push((a, b));
                }
                check(s, l, &ranges);
            }
        }
    }

    /// Joined runs hold every piece of the runs given, once, and no other.
    #[test]
    fn piece_runs_join_without_losing_or_adding_pieces() {
        let run = |first: u32, pieces: u32| CardSpan {
            from: first * 65536,
            to: (first + pieces) * 65536,
            first,
            pieces,
            skew: 7,
        };
        let runs = vec![run(40, 1), run(3, 2), run(4, 1), run(5, 3), run(40, 1), run(9, 1), run(41, 2), run(100, 1)];
        let mut wanted: Vec<u32> = runs.iter().flat_map(|r| r.first..r.first + r.pieces).collect();
        wanted.sort_unstable();
        wanted.dedup();
        let joined = joined_piece_runs(runs);
        let got: Vec<u32> = joined.iter().flat_map(|r| r.first..r.first + r.pieces).collect();
        assert_eq!(got, wanted);
        assert_eq!(joined.iter().map(|r| (r.first, r.pieces)).collect::<Vec<_>>(), [(3, 5), (9, 1), (40, 3), (100, 1)]);
        assert!(joined.iter().all(|r| r.skew == 7));
        assert!(joined_piece_runs(Vec::new()).is_empty());
    }

    /// The offsets the compare's shader takes for a piece (`CARD_COMPARE`
    /// in host.rs), before it widens them to 16 bytes.
    fn shader_piece(span: &CardSpan, i: u32) -> (u32, u32) {
        let piece = span.first + i;
        let lo = piece * 65536;
        let lo = if lo > span.skew { lo - span.skew } else { 0 };
        let hi = (piece + 1) * 65536 - span.skew;
        (lo.max(span.from), hi.min(span.to))
    }

    /// The pieces of a span cover it without gaps, and the shader's
    /// arithmetic names the same bytes as ours.
    #[test]
    fn the_shader_and_the_merge_cut_the_same_pieces() {
        for start in [0usize, 4096, PIECE - 16, PIECE, 3 * PIECE + 0x1f00, 0xd_b790_df00] {
            let len = 5 * PIECE + 4096;
            for (from, to) in [(0, len), (0, 1), (16, PIECE), (PIECE - 4, PIECE + 4), (2 * PIECE, len), (12345, 4 * PIECE + 7)] {
                let span = card_span_of(start, from, to);
                let mut at = from;
                for i in 0..span.pieces {
                    let (lo, hi) = card_piece_of(start, len, &span, i);
                    assert_eq!(lo, at, "{start:#x} {from} {to} piece {i}");
                    assert!(hi > lo && hi - lo <= PIECE);
                    assert_eq!(shader_piece(&span, i), (lo as u32, hi as u32), "{start:#x} {from} {to} piece {i}");
                    at = hi;
                }
                assert_eq!(at, to, "{start:#x} {from} {to}");
            }
        }
    }

    /// Changed ranges are joined where they overlap or touch, and only there.
    /// What is fetched of a piece to hash it is what the shader hashes.
    #[test]
    fn a_piece_is_hashed_here_as_on_the_card() {
        for start in [0usize, 0x10_0000, 0xd_5edb_c780, 0x12_3456_7008] {
            for size in [1usize << 16, 5 << 16, 0x20_0000] {
                let span = card_span_of(start, 0, size);
                for i in 0..span.pieces {
                    // As `CARD_COMPARE` has it.
                    let (piece, skew, size) = (span.first + i, span.skew, size as u32);
                    let lo = (piece * 65536).saturating_sub(skew);
                    let hi = ((piece + 1) * 65536 - skew).min(size);
                    let shader = (lo & !15, (hi + 15) & !15);
                    let here = card_hashed_of(start, size as usize, piece as usize);
                    assert_eq!((here.0 as u32, here.1 as u32), shader, "start {start:#x} size {size:#x} piece {piece}");
                }
            }
        }
    }

    #[test]
    fn ranges_join_where_they_touch() {
        assert_eq!(joined(vec![(8, 12), (0, 4), (4, 6), (10, 20), (30, 31)]), [(0, 6), (8, 20), (30, 31)]);
        assert!(joined(Vec::new()).is_empty());
    }
}

/// Whether the copy-back of what shaders wrote runs on a thread of its own,
/// beside the submitting thread and outside the submission lock
/// (`VICTORY_RELAY=1` or `2`; off by default; not with kept snapshots,
/// [`keeps`]). `crate::host::relay` says what it does; here it changes
/// what a copy keeps:
///
/// - the ranges shaders may be writing are counted per submission
///   ([`Flights`]): a range two flights declared stays closed to refreshes
///   until both have been copied back;
/// - the merge of what the card wrote never stores into memory the card
///   may be writing ([`merge_piece`]): what it learns goes into title
///   memory and into the copy's reference (the snapshot, or the CPU's side
///   of a copy in the card's memory), under that reference's lock;
/// - what goes up to a copy in the card's memory is numbered
///   ([`card_dirty`]), so that a merge can tell the title's bytes the card
///   had not received from bytes the card wrote.
pub(crate) fn relay() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    // On by default (stage 2, `crate::host::relay_exact`); `VICTORY_RELAY=0`
    // turns it off, `=1` asks for the first stage.
    // The crate's own tests run without it unless they ask: several of
    // them look at title memory right after a submission, which the
    // relay's landing thread may still be writing.
    *ON.get_or_init(|| std::env::var("VICTORY_RELAY").map_or(!cfg!(test), |v| v == "1" || v == "2") && !keeps())
}

/// The submission being prepared (its number among those started): what
/// [`Shadow::writing`] counts a declared range for ([`Flights`]).
static PREPARED: AtomicU64 = AtomicU64::new(0);

/// A submission's preparing begins (`crate::host`, under the submission
/// lock).
pub(crate) fn preparing(number: u64) {
    PREPARED.store(number, Ordering::Relaxed);
}

/// With [`relay`]: the number of the last send of changed ranges to the
/// card (`crate::host`'s order of the queue) that every fetch still to be
/// merged came after. Notes of sends up to it are of no use any more.
static RELAY_FETCHED: AtomicU64 = AtomicU64::new(0);

/// A fetch sent after send `number` is the oldest one that may still be
/// merged ([`RELAY_FETCHED`]).
pub(crate) fn relay_fetched(number: u64) {
    RELAY_FETCHED.fetch_max(number, Ordering::AcqRel);
}

/// With [`relay`]: how many submissions that are not copied back yet
/// declared each range shaders may be writing (range, count, the last
/// submission that declared it).
///
/// Without it a range declared by two flights was one entry, and the end
/// of the first flight's copy-back removed it while the second was still
/// writing: the next refresh would have put title bytes over what the
/// second flight's shaders were writing.
#[derive(Default)]
struct Flights(std::collections::HashMap<(usize, usize), (u32, u64)>);

impl Flights {
    /// Submission `number` declares `range`: counted once for it, however
    /// often it declares it.
    fn declare(&mut self, range: (usize, usize), number: u64) {
        let f = self.0.entry(range).or_insert((0, number));
        if f.0 == 0 || f.1 != number {
            *f = (f.0 + 1, number);
        }
    }

    /// One submission that declared `ranges` (each once) is copied back:
    /// the ranges no other submission still holds, in order.
    fn done(&mut self, ranges: &[(usize, usize)]) -> Vec<(usize, usize)> {
        let mut free = Vec::new();
        for range in ranges {
            match self.0.get_mut(range) {
                Some(f) if f.0 > 1 => f.0 -= 1,
                Some(_) => {
                    self.0.remove(range);
                    free.push(*range);
                }
                // Not counted (declared before anything counted): free.
                None => free.push(*range),
            }
        }
        free.sort_unstable();
        free
    }
}

/// The relay's merge of a stretch of a copy ([`relay`]). `now` is what the
/// card's memory holds, read once; `held` is the copy's reference for the
/// stretch (its snapshot, or the CPU's side of a copy in the card's
/// memory): what the card's memory held when it was last looked at;
/// `title` is title memory as just read. Every byte the card changed
/// (`now` differs from `held`) goes into `title` and into `held`; every
/// other byte of both stays as it is, so a byte the title wrote and the
/// card did not keeps the title's value. Whether `title` changed.
///
/// Nothing is stored into `now`'s source: the card may be writing it for a
/// later flight at this moment, and a store there, even of the value just
/// read, could undo that write. (The merge of a waited-for submission
/// stores every byte of a differing stretch back into the copy.)
fn merge_piece(now: &[u8], held: &mut [u8], title: &mut [u8]) -> bool {
    let mut differs = 0u8;
    for ((n, h), t) in now.iter().zip(held.iter_mut()).zip(title.iter_mut()) {
        let wrote = if *n != *h { 0xffu8 } else { 0 };
        let merged = (*t & !wrote) | (*n & wrote);
        differs |= merged ^ *t;
        *t = merged;
        *h = (*h & !wrote) | (*n & wrote);
    }
    differs != 0
}

/// `[from, to)` without the ranges of `skip`, in order.
fn outside(from: usize, to: usize, mut skip: Vec<(usize, usize)>) -> Vec<(usize, usize)> {
    skip.sort_unstable();
    let mut out = Vec::new();
    let mut at = from;
    for (a, b) in skip {
        if b <= at {
            continue;
        }
        if a >= to {
            break;
        }
        if a > at {
            out.push((at, a));
        }
        at = at.max(b);
    }
    if at < to {
        out.push((at, to));
    }
    out
}

/// `[from, to)` without the sorted, non-overlapping ranges of `skip`, written
/// into `out` as offsets relative to `from`.
fn outside_sorted_into(from: usize, to: usize, skip: &[(usize, usize)], out: &mut Vec<(usize, usize)>) {
    out.clear();
    let mut at = from;
    let first = skip.partition_point(|&(_, b)| b <= from);
    for &(a, b) in &skip[first..] {
        if a >= to {
            break;
        }
        if a > at {
            out.push((at - from, a - from));
        }
        at = at.max(b);
    }
    if at < to {
        out.push((at - from, to - from));
    }
}

fn push_dirty_runs(dirty: &mut Vec<(usize, usize)>, runs: impl IntoIterator<Item = (usize, usize)>) {
    for (from, to) in runs {
        if from >= to {
            continue;
        }
        match dirty.last_mut() {
            Some(last) if from <= last.1 && to >= last.0 => *last = (last.0.min(from), last.1.max(to)),
            _ => dirty.push((from, to)),
        }
    }
}

#[cfg(test)]
mod relay_tests {
    use super::{Flights, changed_runs, joined, merge_piece, outside, outside_sorted_into, push_dirty_runs};

    #[test]
    fn outside_sorted_into_matches_outside() {
        let raw = vec![(150, 200), (50, 120), (110, 140), (260, 300), (20, 40)];
        let sorted = joined(raw.clone());
        let mut out = Vec::new();
        for (from, to) in [(0, 320), (40, 260), (100, 210), (140, 150), (300, 400)] {
            outside_sorted_into(from, to, &sorted, &mut out);
            let expected: Vec<(usize, usize)> = outside(from, to, raw.clone())
                .into_iter()
                .map(|(a, b)| (a - from, b - from))
                .collect();
            assert_eq!(out, expected, "range {from}..{to}");
        }
        outside_sorted_into(64, 128, &[], &mut out);
        assert_eq!(out, vec![(0, 64)]);
    }

    #[test]
    fn push_dirty_runs_coalesces_adjacent_and_overlapping_ranges() {
        let mut dirty = Vec::new();
        push_dirty_runs(&mut dirty, [(10, 20), (20, 30), (25, 40), (50, 50), (60, 70), (55, 65)]);
        assert_eq!(dirty, vec![(10, 40), (55, 70)]);
    }

    /// A range two flights declared is free only when both are done, in
    /// either order; a submission that declares it many times counts once.
    #[test]
    fn a_range_stays_closed_until_every_flight_that_declared_it_is_done() {
        let (a, b) = ((0x1000, 0x2000), (0x1800, 0x3000));
        let mut flights = Flights::default();
        for _ in 0..3 {
            flights.declare(a, 7);
        }
        flights.declare(b, 7);
        flights.declare(a, 8);
        // Flight 7 lands: `a` is still flight 8's, `b` was only flight 7's.
        assert_eq!(flights.done(&[a, b]), vec![b]);
        // Declared again meanwhile by a third.
        flights.declare(a, 9);
        assert_eq!(flights.done(&[a]), vec![]);
        assert_eq!(flights.done(&[a]), vec![a]);
        assert!(flights.0.is_empty());
        // The later flight first: the same.
        flights.declare(a, 1);
        flights.declare(a, 2);
        assert_eq!(flights.done(&[a]), vec![]);
        assert_eq!(flights.done(&[a]), vec![a]);
        // A range never counted is free at once.
        assert_eq!(flights.done(&[b]), vec![b]);
    }

    /// The merge moves exactly the bytes the card changed, into title
    /// memory and into the reference, and stores nothing else.
    #[test]
    fn the_merge_stores_only_what_the_card_changed() {
        let held0: Vec<u8> = (0..200u32).map(|i| (i * 5 + 1) as u8).collect();
        let mut now = held0.clone();
        for at in [0usize, 3, 4, 5, 64, 199] {
            now[at] ^= 0x33;
        }
        // The title wrote other bytes meanwhile, and one the card wrote too.
        let mut title = held0.clone();
        for at in [1usize, 5, 100] {
            title[at] = 0xee;
        }
        let title0 = title.clone();
        let mut held = held0.clone();
        assert!(merge_piece(&now, &mut held, &mut title));
        for at in 0..200 {
            if now[at] != held0[at] {
                assert_eq!((title[at], held[at]), (now[at], now[at]), "the card's byte at {at}");
            } else {
                assert_eq!((title[at], held[at]), (title0[at], held0[at]), "untouched at {at}");
            }
        }
        // Again with nothing new: nothing changes and nothing is reported.
        let (title1, held1) = (title.clone(), held.clone());
        assert!(!merge_piece(&now, &mut held, &mut title));
        assert_eq!((title, held), (title1, held1));
    }

    #[test]
    fn ranges_are_cut_out() {
        assert_eq!(outside(10, 50, vec![]), vec![(10, 50)]);
        assert_eq!(outside(10, 50, vec![(0, 10), (50, 60)]), vec![(10, 50)]);
        assert_eq!(outside(10, 50, vec![(30, 35), (0, 12), (34, 40), (48, 99)]), vec![(12, 30), (40, 48)]);
        assert_eq!(outside(10, 50, vec![(0, 99)]), vec![]);
    }

    /// A model of a copy in the PC's memory under the relay: the card
    /// writes `copy` directly; `snap` is the snapshot; `title` is title
    /// memory. Flight A and flight B declare overlapping ranges and both
    /// are in the air; the title's CPU writes in between and its bytes are
    /// put in beside the flights' (`merge_under_writes`: into the copy and
    /// the snapshot); A lands while B is still writing; then B lands.
    #[test]
    fn two_flights_overlapping_ranges_and_a_cpu_write_in_between() {
        const N: usize = 64;
        let base: Vec<u8> = (0..N as u32).map(|i| i as u8).collect();
        let (mut copy, mut title) = (base.clone(), base.clone());
        // A declares [0, 40), B declares [24, 64): each byte's snapshot is
        // taken when the first range that holds it is declared.
        let (a, b) = ((0usize, 40usize), (24usize, 64usize));
        let mut snap = base.clone();
        // The card runs A: writes 4..12 and 30..34.
        for at in (4..12).chain(30..34) {
            copy[at] = 0xa0;
        }
        // The title's CPU writes 8..10 (over A's bytes), 20 and 50, after
        // A's refresh: the next submission's preparing finds them against
        // the snapshot and puts them in, into the copy and the snapshot.
        for at in [8usize, 9, 20, 50] {
            title[at] = 0x77;
        }
        for (at, n) in changed_runs(&title, &snap) {
            copy[at..at + n].copy_from_slice(&title[at..at + n]);
            snap[at..at + n].copy_from_slice(&title[at..at + n]);
        }
        // The card starts B: it has written 32..36 so far, over A's 32..34.
        for at in 32..36 {
            copy[at] = 0xb0;
        }
        // A lands (B still on the card): its range is merged. The copy is
        // read once and not written.
        let seen = copy.clone();
        {
            let mut t = title[a.0..a.1].to_vec();
            assert!(merge_piece(&seen[a.0..a.1], &mut snap[a.0..a.1], &mut t));
            title[a.0..a.1].copy_from_slice(&t);
        }
        assert_eq!(copy, seen, "the merge stores nothing into the copy");
        // A's bytes are in title memory, except where the title wrote
        // after A's shaders did (8, 9: the title's); B's first bytes came
        // along; nothing of B's range beyond A's was touched.
        for at in (4..8).chain(10..12).chain(30..32) {
            assert_eq!(title[at], 0xa0, "A's byte at {at}");
        }
        assert_eq!((title[8], title[9], title[20], title[50]), (0x77, 0x77, 0x77, 0x77));
        for at in 32..36 {
            assert_eq!(title[at], 0xb0, "B's byte so far at {at}");
        }
        // The card finishes B: 36..44.
        for at in 36..44 {
            copy[at] = 0xb1;
        }
        // The title's CPU writes 40 after B's shader did: found against
        // the snapshot at the next preparing, which is before B lands.
        title[40] = 0x55;
        for (at, n) in changed_runs(&title[b.0..b.1], &snap[b.0..b.1]) {
            let at = at + b.0;
            copy[at..at + n].copy_from_slice(&title[at..at + n]);
            snap[at..at + n].copy_from_slice(&title[at..at + n]);
        }
        // B lands.
        let seen = copy.clone();
        {
            let mut t = title[b.0..b.1].to_vec();
            assert!(merge_piece(&seen[b.0..b.1], &mut snap[b.0..b.1], &mut t));
            title[b.0..b.1].copy_from_slice(&t);
        }
        // B's results are there, never replaced by A's older ones.
        for at in 32..36 {
            assert_eq!(title[at], 0xb0);
        }
        for at in (36..40).chain(41..44) {
            assert_eq!(title[at], 0xb1, "B's byte at {at}");
        }
        assert_eq!(title[40], 0x55, "the title wrote it last");
        // In the declared ranges the copy, the snapshot and title memory
        // now agree byte for byte: nothing is left to hand back, and
        // nothing was lost.
        assert_eq!(copy[a.0..b.1], title[a.0..b.1]);
        assert_eq!(snap[a.0..b.1], title[a.0..b.1]);
        // A third merge finds nothing.
        let mut t = title.clone();
        assert!(!merge_piece(&copy, &mut snap, &mut t));
    }

    /// A model of a copy in the card's memory under the relay: `card` is
    /// the card's side, `cpu` the CPU's side, `title` title memory. The
    /// title's changed bytes go into the CPU's side at once and up to the
    /// card with a later send; pieces fetched before that send must not
    /// take the card's older bytes there for something the card wrote.
    #[test]
    fn title_bytes_not_yet_on_the_card_are_not_taken_for_shader_writes() {
        const N: usize = 48;
        let base: Vec<u8> = (0..N as u32).map(|i| (i + 100) as u8).collect();
        let (mut card, mut cpu, mut title) = (base.clone(), base.clone(), base.clone());
        // Flight A's shaders write 10..14 on the card.
        for at in 10..14 {
            card[at] = 0xa0;
        }
        // The title's CPU writes 12 (over A's) and 30; the preparing of
        // the next submission puts both into the CPU's side and notes them
        // to go up (send 5). They are not on the card yet.
        title[12] = 0x77;
        title[30] = 0x78;
        let mut noted = Vec::new();
        for (at, n) in changed_runs(&title, &cpu) {
            cpu[at..at + n].copy_from_slice(&title[at..at + n]);
            noted.push((at, at + n, 5u64));
        }
        // A's pieces are fetched after send 4, before send 5: the fetch
        // holds A's bytes and the card's old bytes at 12 and 30.
        let fetched = card.clone();
        let fetched_after = 4u64;
        // Send 5 goes up behind it.
        for &(a, b, _) in &noted {
            card[a..b].copy_from_slice(&cpu[a..b]);
        }
        // The merge leaves out what went up after the fetch.
        let skip: Vec<(usize, usize)> = noted.iter().filter(|s| s.2 > fetched_after).map(|s| (s.0, s.1)).collect();
        let mut changed = false;
        for (a, b) in outside(0, N, skip) {
            let mut t = title[a..b].to_vec();
            changed |= merge_piece(&fetched[a..b], &mut cpu[a..b], &mut t);
            title[a..b].copy_from_slice(&t);
        }
        assert!(changed);
        // A's bytes arrived; the title's two writes stand, in title memory
        // and on both sides of the copy.
        for at in [10usize, 11, 13] {
            assert_eq!((title[at], cpu[at]), (0xa0, 0xa0));
        }
        assert_eq!((title[12], cpu[12], card[12]), (0x77, 0x77, 0x77));
        assert_eq!((title[30], cpu[30], card[30]), (0x78, 0x78, 0x78));
        assert_eq!(card, cpu);
        assert_eq!(card, title);
        // Without the leaving out, the card's old byte at 30 would have
        // been taken for a shader write and put over the title's.
        let mut wrong_title = title.clone();
        let mut wrong_cpu = cpu.clone();
        merge_piece(&fetched, &mut wrong_cpu, &mut wrong_title);
        assert_eq!(wrong_title[30], base[30]);
    }
}

// A snapshot is indexed by the original buffer offsets. Reserve the virtual
// span but commit only 64 KiB pieces containing declared writes. Pointers
// passed to the wide copy and relay workers never move. No decommit while
// any declared range is live, and no shader write is omitted.
const SNAP_GRANULE: usize = 64 << 10;
static SPARSE_RESERVED: AtomicU64 = AtomicU64::new(0);
static SPARSE_COMMITTED: AtomicU64 = AtomicU64::new(0);
static SPARSE_MADE: AtomicU64 = AtomicU64::new(0);
static SPARSE_COMMIT_PEAK: AtomicU64 = AtomicU64::new(0);

fn sparse_snapshots() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("VICTORY_SNAPSHOT_SPARSE")) && !keeps()
}

fn demand_snapshots() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("VICTORY_SNAPSHOT_DEMAND")) && !keeps()
}

fn snapshot_demand(n: usize, parts: &[(usize,usize)]) -> bool {
    if n < 4*SNAP_GRANULE { return false; }
    let mut pages = 0usize;
    let mut reached = 0usize;
    // Parts from write_ranges::uncovered are sorted and disjoint.
    for &(a,b) in parts {
        if a >= b { continue; }
        let first = a / SNAP_GRANULE;
        let last = b.div_ceil(SNAP_GRANULE);
        pages += last.saturating_sub(first.max(reached));
        reached = reached.max(last);
    }
    pages <= n.div_ceil(SNAP_GRANULE) / 2
}

struct SparseSnapshot {
    at: usize,
    bytes: usize,
    committed: Vec<bool>,
}

impl SparseSnapshot {
    fn new(n: usize) -> Option<Self> {
        use windows_sys::Win32::System::Memory::{VirtualAlloc, MEM_RESERVE, PAGE_READWRITE};
        let bytes = n.checked_next_multiple_of(SNAP_GRANULE)?;
        let at = unsafe { VirtualAlloc(std::ptr::null(), bytes, MEM_RESERVE, PAGE_READWRITE) } as usize;
        if at == 0 { return None; }
        SPARSE_RESERVED.fetch_add(bytes as u64, Ordering::Relaxed);
        SPARSE_MADE.fetch_add(1, Ordering::Relaxed);
        Some(Self { at, bytes, committed: vec![false; bytes / SNAP_GRANULE] })
    }

    // Called with the snapshot lock held, before a pointer to these bytes
    // is published. No operation moves, frees or decommits existing pages.
    fn commit(&mut self, from: usize, to: usize) -> bool {
        use windows_sys::Win32::System::Memory::{VirtualAlloc, MEM_COMMIT, PAGE_READWRITE};
        if from >= to { return true; }
        assert!(to <= self.bytes);
        let end = to.div_ceil(SNAP_GRANULE);
        let mut i = from / SNAP_GRANULE;
        while i < end {
            if self.committed[i] { i += 1; continue; }
            let first = i;
            while i < end && !self.committed[i] { i += 1; }
            let len = (i - first) * SNAP_GRANULE;
            let at = self.at + first * SNAP_GRANULE;
            if unsafe { VirtualAlloc(at as *const _, len, MEM_COMMIT, PAGE_READWRITE) } as usize != at {
                return false;
            }
            self.committed[first..i].fill(true);
            let live = SPARSE_COMMITTED.fetch_add(len as u64, Ordering::Relaxed) + len as u64;
            SPARSE_COMMIT_PEAK.fetch_max(live, Ordering::Relaxed);
        }
        true
    }
}

impl Drop for SparseSnapshot {
    fn drop(&mut self) {
        use windows_sys::Win32::System::Memory::{VirtualFree, MEM_RELEASE};
        // The last declared range was retired, so no worker uses the span.
        if unsafe { VirtualFree(self.at as *mut _, 0, MEM_RELEASE) } != 0 {
            SPARSE_RESERVED.fetch_sub(self.bytes as u64, Ordering::Relaxed);
            let bytes = self.committed.iter().filter(|&&v| v).count() * SNAP_GRANULE;
            SPARSE_COMMITTED.fetch_sub(bytes as u64, Ordering::Relaxed);
        }
    }
}

enum Snapshot {
    Heap(Vec<u8>),
    Sparse(SparseSnapshot),
}

impl Snapshot {
    fn new(n: usize, parts: &[(usize,usize)]) -> Self {
        if (sparse_snapshots() && n >= 8 << 20 || demand_snapshots() && snapshot_demand(n,parts))
            && let Some(s) = SparseSnapshot::new(n) {
            return Self::Sparse(s);
        }
        Self::Heap(pooled(n))
    }
    fn as_ptr(&self) -> *const u8 {
        match self { Self::Heap(v) => v.as_ptr(), Self::Sparse(s) => s.at as *const u8 }
    }
    fn as_mut_ptr(&mut self) -> *mut u8 {
        match self { Self::Heap(v) => v.as_mut_ptr(), Self::Sparse(s) => s.at as *mut u8 }
    }
    fn commit(&mut self, from: usize, to: usize) {
        if let Self::Sparse(s) = self && !s.commit(from, to) {
            // A snapshot is essential, not speculative. Match Vec's OOM
            // behavior instead of silently skipping a required snapshot
            // or moving pointers already published to another worker.
            tracing::error!(from, to, "sparse snapshot commitment failed");
            std::alloc::handle_alloc_error(std::alloc::Layout::from_size_align(to - from, 1).unwrap());
        }
    }
    fn recycle(self) {
        if let Self::Heap(v) = self { give_back(v); }
    }
}

pub(crate) fn sparse_snapshot_stats() -> [u64; 4] {
    [SPARSE_RESERVED.load(Ordering::Relaxed), SPARSE_COMMITTED.load(Ordering::Relaxed), SPARSE_MADE.load(Ordering::Relaxed), SPARSE_COMMIT_PEAK.load(Ordering::Relaxed)]
}

#[cfg(test)]
#[test]
fn stage8_sparse_snapshot_commits_only_requested_granules() {
    let mut s = SparseSnapshot::new(8 << 20).expect("reserve address space");
    assert!(s.commit(12, 200));
    assert!(s.commit(128, 256));
    assert!(s.commit(3 * SNAP_GRANULE + 8, 4 * SNAP_GRANULE + 1));
    assert_eq!(s.committed.iter().filter(|&&v| v).count(), 3);
    let at = s.at;
    unsafe { (at as *mut u8).add(12).write(51); }
    assert!(s.commit(SNAP_GRANULE, 2 * SNAP_GRANULE));
    assert_eq!(s.at, at);
    assert_eq!(unsafe { (s.at as *const u8).add(12).read() }, 51);
}

/// Snapshot memory kept for reuse (already touched, so no page faults).
static POOL: Mutex<crate::idle_pool::Pool<Vec<u8>>> = Mutex::new(crate::idle_pool::Pool::new());

/// An empty buffer with room for `n` bytes, from the pool if it has one
/// of about that size: a small copy's snapshot took the 174 MB buffer kept
/// for the big heap's, which then got another, until eight of them were
/// reserved (1.4 GB in run 24).
fn pooled(n: usize) -> Vec<u8> {
    let most = n.saturating_mul(4).max(1 << 20);
    let found = POOL.lock().unwrap_or_else(|e| e.into_inner()).best_fit_bounded(n as u64, most as u64);
    // Allocation can fault or enter the heap: never hold the cache lock there.
    let mut v = found.unwrap_or_else(|| Vec::with_capacity(n));
    v.clear();
    v
}

/// How many snapshot buffers are kept (`VICTORY_SNAPSHOT_POOL`; `8`: as
/// before).
///
/// A frame gives some 330 ranges of copies in the PC's memory to shaders, and
/// most are of copies of their own; with two or three frames in the air eight
/// buffers were the eight largest, and every other snapshot was memory fresh
/// from the kernel and given back to it: 11 % of the submitting thread in the
/// opening (profile cpu-1: `NtAllocateVirtualMemory` under
/// [`Shadow::writing`]), and the page faults of filling it.
fn snapshots_kept() -> usize {
    static MOST: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *MOST.get_or_init(|| std::env::var("VICTORY_SNAPSHOT_POOL").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(1024))
}

/// The bytes the snapshot pool keeps: 512 MiB, 128 MiB on a PC of 32 GiB or
/// less (`residency::limited_host_ram`), 16 MiB when commit is close to
/// running out (`residency::commit_close`; not merely under "host memory
/// pressure", which a 32 GB PC is in for all of play, while without the
/// pool fresh buffers cost 11 % of the submitting thread) and none when it
/// is critically short; `VICTORY_SNAPSHOT_POOL_MB` sets the first two.
/// After MiniVI 7c3b0ea63 (Androtim), GPL-3.0.
fn snapshot_pool_bytes(limited_ram: bool, pressured: bool, critical: bool, asked_mb: Option<u64>) -> usize {
    if critical {
        return 0;
    }
    let usual = match asked_mb {
        Some(mb) => usize::try_from(mb << 20).unwrap_or(usize::MAX),
        None if limited_ram => 128 << 20,
        None => 512 << 20,
    };
    if pressured { usual.min(16 << 20) } else { usual }
}

/// [`snapshot_pool_bytes`] now.
fn snapshot_pool_cap() -> usize {
    static ASKED: std::sync::OnceLock<Option<u64>> = std::sync::OnceLock::new();
    let asked = *ASKED.get_or_init(|| std::env::var("VICTORY_SNAPSHOT_POOL_MB").ok().and_then(|v| v.trim().parse().ok()));
    snapshot_pool_bytes(
        crate::residency::limited_host_ram(),
        crate::residency::commit_close(),
        crate::residency::critical_commit(),
        asked,
    )
}

/// The snapshot pool down to [`snapshot_pool_cap`], with the host sweep
/// under memory pressure: the largest kept, as [`give_back`] keeps them.
pub(crate) fn trim_snapshot_pool() {
    let cap = snapshot_pool_cap();
    let count = if cap == 0 { 0 } else { snapshots_kept() };
    let gone = POOL.lock().unwrap_or_else(|e| e.into_inner()).keep_largest(count, cap as u64);
    let bytes = gone.iter().map(|v| v.capacity() as u64).sum();
    crate::idle_release::release(gone, bytes);
}

/// Returns a snapshot buffer to the pool: at most [`snapshots_kept`] kept,
/// the largest, and of those the largest one and the next ones up to
/// [`snapshot_pool_cap`] bytes in all (none when that is 0).
fn give_back(v: Vec<u8>) {
    let cap = snapshot_pool_cap();
    if cap == 0 { return; }
    let (rejected, gone) = {
        let mut pool = POOL.lock().unwrap_or_else(|e| e.into_inner());
        let bytes = v.capacity() as u64;
        let rejected = pool.put(v, bytes, crate::host::coarse_ms(), usize::MAX, u64::MAX);
        (rejected, pool.keep_largest(snapshots_kept(), cap as u64))
    };
    drop((rejected, gone));
}

pub(crate) fn trim_idle_snapshots() {
    if !crate::idle_pool::trimming() { return; }
    let pressure = crate::residency::pressured();
    let gone = POOL.try_lock().ok().map(|mut pool|
        pool.trim(crate::host::coarse_ms(), pressure, if pressure { 0 } else { 2 }));
    let bytes = gone.as_ref().map_or(0, |v| v.iter().map(|v| v.capacity() as u64).sum());
    crate::idle_release::release(gone, bytes);
}

const NOT_WATCHED: u8 = 2;
/// Watched, not by the kernel but by the guards, when last asked about.
const GUARDED: u8 = 3;

// Fixed-size equality compiles to two SIMD comparisons on Windows x64.
// Only the first or last unequal chunk needs a byte-wise search.
const DIFF_CHUNK: usize = 32;

/// Where `a` and `b` first differ within their common length.
fn first_difference(a: &[u8], b: &[u8]) -> Option<usize> {
    let len = a.len().min(b.len());
    let (a_chunks, a_tail) = a[..len].as_chunks::<DIFF_CHUNK>();
    let (b_chunks, b_tail) = b[..len].as_chunks::<DIFF_CHUNK>();
    let (offset, a, b) = match a_chunks.iter().zip(b_chunks).position(|(x, y)| x != y) {
        Some(i) => (i * DIFF_CHUNK, &a_chunks[i][..], &b_chunks[i][..]),
        None => (len - a_tail.len(), a_tail, b_tail),
    };
    a.iter().zip(b).position(|(x, y)| x != y).map(|i| offset + i)
}

/// Where `a` and `b` last differ within their common length.
fn last_difference(a: &[u8], b: &[u8]) -> Option<usize> {
    let len = a.len().min(b.len());
    let (a_chunks, a_tail) = a[..len].as_chunks::<DIFF_CHUNK>();
    let (b_chunks, b_tail) = b[..len].as_chunks::<DIFF_CHUNK>();
    if let Some(i) = a_tail.iter().zip(b_tail).rposition(|(x, y)| x != y) {
        return Some(len - a_tail.len() + i);
    }
    let chunk = a_chunks.iter().zip(b_chunks).rposition(|(x, y)| x != y)?;
    a_chunks[chunk]
        .iter()
        .zip(&b_chunks[chunk])
        .rposition(|(x, y)| x != y)
        .map(|i| chunk * DIFF_CHUNK + i)
}

#[cfg(test)]
mod difference_tests {
    use super::{first_difference, last_difference};

    /// The chunk searches agree with a byte-wise scan across chunk boundaries.
    #[test]
    fn differences_are_found_as_byte_by_byte() {
        let base: Vec<u8> = (0..98u32).map(|i| (i * 7 + 3) as u8).collect();
        for len in [0, 1, 31, 32, 33, 63, 64, 65, 97] {
            let a = &base[1..1 + len];
            let same = a.to_vec();
            assert_eq!(first_difference(&same, a), None);
            assert_eq!(last_difference(&same, a), None);
            for at in 0..len {
                for other in at..len {
                    let mut b = a.to_vec();
                    b[at] ^= 0x80;
                    b[other] ^= 0x01;
                    let first = a.iter().zip(&b).position(|(x, y)| x != y);
                    let last = a.iter().zip(&b).rposition(|(x, y)| x != y);
                    assert_eq!(first_difference(a, &b), first, "{len} {at} {other}");
                    assert_eq!(last_difference(a, &b), last, "{len} {at} {other}");
                }
            }
        }
    }

    #[test]
    fn differences_ignore_bytes_past_the_shorter_slice() {
        let a = [0; 65];
        let mut b = [0; 67];
        b[65] = 1;
        assert_eq!(first_difference(&a, &b), None);
        assert_eq!(last_difference(&b, &a), None);
        b[32] = 1;
        b[64] = 1;
        assert_eq!(first_difference(&b, &a), Some(32));
        assert_eq!(last_difference(&a, &b), Some(64));
    }
}

/// The unit shader writes are looked for and put back in.
const PIECE: usize = 64 << 10;

/// Calls `f` with `[from, to)` cut at multiples of [`PIECE`].
fn for_pieces_of(from: usize, to: usize, mut f: impl FnMut(usize, usize)) {
    let mut at = from;
    while at < to {
        let next = ((at / PIECE + 1) * PIECE).min(to);
        f(at, next);
        at = next;
    }
}

/// Copies `len` bytes, on several threads if they are many: a snapshot of
/// the world's big heap is 100-170 MB per submission, 2-4 GB a frame, and
/// one thread copies some 8 GB/s.
///
/// # Safety
/// Both ranges are valid for `len` bytes and do not overlap.
unsafe fn copy_wide(src: *const u8, dst: *mut u8, len: usize) {
    const PER_THREAD: usize = 16 << 20;
    let threads = (len / PER_THREAD).clamp(1, 6);
    if threads == 1 {
        // SAFETY: the caller's.
        unsafe { std::ptr::copy_nonoverlapping(src, dst, len) };
        return;
    }
    let (src, dst, each) = (src as usize, dst as usize, len.div_ceil(threads));
    std::thread::scope(|s| {
        for i in 0..threads {
            let at = (i * each).min(len);
            let n = each.min(len - at);
            s.spawn(move || {
                // SAFETY: a part of the caller's ranges.
                unsafe { std::ptr::copy_nonoverlapping((src + at) as *const u8, (dst + at) as *mut u8, n) };
            });
        }
    });
}

/// Whether the snapshots of a submission's shader-written ranges, and the
/// compare that finds what the shaders wrote, run on several threads
/// across ranges (`VICTORY_WIDE_BACK=1`; off by default).
///
/// Both ran range by range on the submitting thread, a range on several
/// threads only if it was 16 MiB or more. The ranges left on the CPU's side
/// since the big buffers went to the card are small and many: in run 86,
/// 7,024 declared ranges a frame, 375 MB of them compared after the card
/// ran in 563 pieces of work, none of 16 MiB: 51 ms a frame of snapshots
/// and 35 ms of comparing, one thread, bound by one core's memory speed.
///
/// With the switch a submission's snapshots are noted as it is prepared
/// and taken together when its refreshes are done, just before it goes to
/// the card ([`take_snapshots`]), and the compares of everything declared
/// run together after the card ([`find_all`]), both cut into pieces of
/// work of about 1 MiB for a few threads that are kept ([`wide`]). The
/// bytes taken and the bytes compared are the same ones: a range's bytes
/// cannot change between the moment it is declared and the end of the
/// preparing (a declared range is left alone by every refresh, the title's
/// own copies write title memory and not the copy, and the card runs the
/// lists only afterwards).
pub(crate) fn wide_back() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    // On by default; `VICTORY_WIDE_BACK=0` turns it off.
    *ON.get_or_init(|| std::env::var_os("VICTORY_WIDE_BACK").is_none_or(|v| v != "0"))
}

type Job = Box<dyn FnOnce() + Send>;

/// Threads kept for [`wide`]: what they are to do, and the word that there
/// is something.
struct Workers {
    jobs: Mutex<std::collections::VecDeque<Job>>,
    more: std::sync::Condvar,
    /// How many jobs there are, for [`spin`].
    there: std::sync::atomic::AtomicUsize,
    /// How many [`Hot`] stand: while one does, an idle helper waits awake
    /// ([`passes_hot_us`]).
    hot: AtomicUsize,
    /// [`now_us`] of the last job begun or ended, or of the last [`hot`].
    busy_at: AtomicU64,
}

/// Microseconds since the first call (for [`Workers::busy_at`]).
fn now_us() -> u64 {
    static BASE: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    BASE.get_or_init(std::time::Instant::now).elapsed().as_micros() as u64
}

static HOT_US: AtomicU64 = AtomicU64::new(u64::MAX);

/// `VICTORY_PASSES_HOT` (read here; microseconds, `0` by default: off, as
/// before): while a submission is prepared ([`hot`], from its start to its
/// end) the helpers are woken at its start, and an idle one waits awake for
/// the next pass instead of sleeping, up to this long after the last work
/// or the start, giving way to other threads of its core now and then
/// (`yield_now`). A pass then finds them awake, and the waking at the start
/// overlaps the submission's asking and planning. Only when work starts
/// changes, not what is done nor by whom it may be done.
///
/// Measured in the title with `1` (the helpers woken at each submission's
/// start, back asleep soon after; RTX 4090, Ryzen 9 7950X3D, DLSS Quality,
/// the walking route through a water scene at the 30 fps cap): the
/// longest frame walking went from 525 to 145 ms, 29.1 to 29.3 fps. Longer
/// values keep cores spinning: in `wide_tests::pass_overhead` 2000 (with the
/// submitting thread also waiting awake at the join) cut a pass's cost
/// beyond its work from 18 to 3 us on an idle machine, but with more
/// threads busy than cores (40 on 32) it grew from 28 to 119 us, the
/// spinning helpers taking the cores the submitting thread and the title
/// need.
pub(crate) fn passes_hot_us() -> u64 {
    let v = HOT_US.load(Ordering::Relaxed);
    if v != u64::MAX {
        return v;
    }
    let v = std::env::var("VICTORY_PASSES_HOT").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(0);
    HOT_US.store(v, Ordering::Relaxed);
    v
}

/// Tests and benchmarks: [`passes_hot_us`] (`None`: as the environment
/// says).
#[cfg(test)]
pub(crate) fn set_passes_hot(hot: Option<u64>) {
    HOT_US.store(hot.unwrap_or(u64::MAX), Ordering::Relaxed);
}

/// While held, the helpers of [`wide`] are kept awake ([`passes_hot_us`]).
pub(crate) struct Hot(bool);

/// Keeps the helpers awake for a while ([`passes_hot_us`]): taken where a
/// submission's preparing begins, dropped where it ends.
pub(crate) fn hot() -> Hot {
    if passes_hot_us() == 0 {
        return Hot(false);
    }
    let workers = workers();
    workers.busy_at.store(now_us(), Ordering::Relaxed);
    if workers.hot.fetch_add(1, Ordering::AcqRel) == 0 {
        // Woken now, they are awake when the first pass comes.
        let _queue = workers.jobs.lock().unwrap_or_else(|e| e.into_inner());
        workers.more.notify_all();
    }
    Hot(true)
}

impl Drop for Hot {
    fn drop(&mut self) {
        if self.0 {
            workers().hot.fetch_sub(1, Ordering::AcqRel);
        }
    }
}

/// With [`hot`]: whether an idle helper is to stay awake.
fn stay_awake(workers: &Workers) -> bool {
    let most = passes_hot_us();
    most != 0
        && workers.hot.load(Ordering::Acquire) > 0
        && now_us().saturating_sub(workers.busy_at.load(Ordering::Relaxed)) < most
}

/// Waits awake until `there` says so, `VICTORY_WIDE_SPIN` microseconds at
/// most (0, the default: not at all): asleep, a thread is woken in 50 us and
/// more, 95 times a frame.
fn spin(there: impl Fn() -> bool) {
    static MOST: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    let most = *MOST.get_or_init(|| std::env::var("VICTORY_WIDE_SPIN").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(0));
    if most == 0 {
        return;
    }
    let began = std::time::Instant::now();
    while !there() && (began.elapsed().as_micros() as u64) < most {
        for _ in 0..16 {
            std::hint::spin_loop();
        }
    }
}

/// How many threads are kept for [`wide`]: three eighths of the logical processors, 2 to 8
/// (`VICTORY_WIDE_THREADS=<n>`, 1 to 32, in its place). A quarter of them, 2 to 6, until
/// 2026-11-27: on 16 logical processors 4 threads; with 8, the heavy scenes measured had 13
/// seconds of 256 at 40 ms a frame or more in place of 28, and the stretch in which a scene
/// streams in 38.9 ms a frame in place of 41.6 (runs v5q, v6q; gameplay not measured, the
/// title's own threads want processors there, hence 6 of 16).
fn wide_threads() -> usize {
    // Worked out once: `available_parallelism` asks Windows each time (the process's affinity), and
    // this is asked several times a batch of refreshes, thousands a frame: 0.6 % of the submitting
    // thread's time (RTX 4070, Ryzen 5 5600X, 2026-11-30).
    static THREADS: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *THREADS.get_or_init(|| {
        let asked = std::env::var("VICTORY_WIDE_THREADS").ok().and_then(|v| v.trim().parse::<usize>().ok()).map(|n| n.clamp(1, 32));
        if let Some(n) = asked {
            tracing::info!(n, "threads kept for refreshes on several threads (VICTORY_WIDE_THREADS)");
        }
        asked.unwrap_or_else(|| std::thread::available_parallelism().map_or(4, |n| n.get() * 3 / 8).clamp(2, 8))
    })
}

fn workers() -> &'static Workers {
    static WORKERS: std::sync::OnceLock<Workers> = std::sync::OnceLock::new();
    static STARTED: std::sync::Once = std::sync::Once::new();
    let workers = WORKERS.get_or_init(|| Workers {
        jobs: Mutex::new(std::collections::VecDeque::new()),
        more: std::sync::Condvar::new(),
        there: std::sync::atomic::AtomicUsize::new(0),
        hot: AtomicUsize::new(0),
        busy_at: AtomicU64::new(0),
    });
    STARTED.call_once(|| {
        for i in 0..wide_threads() {
            let _ = std::thread::Builder::new().name(format!("victory-wide-{i}")).spawn(move || {
                crate::cores::keep_helper_on_fast_cores("victory-wide");
                let workers = WORKERS.get().expect("made above");
                loop {
                    let job = 'found: loop {
                        // A little while awake first: the next work comes
                        // within microseconds more often than not.
                        spin(|| workers.there.load(Ordering::Acquire) > 0);
                        // While a submission is prepared: awake until work
                        // comes (`passes_hot_us`).
                        let mut turns = 0u32;
                        while workers.there.load(Ordering::Acquire) == 0 && stay_awake(workers) {
                            for _ in 0..32 {
                                std::hint::spin_loop();
                            }
                            turns = turns.wrapping_add(1);
                            if turns.is_multiple_of(16) {
                                std::thread::yield_now();
                            }
                        }
                        let mut jobs = workers.jobs.lock().unwrap_or_else(|e| e.into_inner());
                        if let Some(job) = jobs.pop_front() {
                            workers.there.fetch_sub(1, Ordering::AcqRel);
                            break 'found job;
                        }
                        if stay_awake(workers) {
                            continue;
                        }
                        jobs = workers.more.wait(jobs).unwrap_or_else(|e| e.into_inner());
                        if let Some(job) = jobs.pop_front() {
                            workers.there.fetch_sub(1, Ordering::AcqRel);
                            break 'found job;
                        }
                        // (Woken by `hot`, or for a job another took.)
                    };
                    workers.busy_at.store(now_us(), Ordering::Relaxed);
                    let _working = crate::timeline::span("a job for another thread");
                    job();
                    workers.busy_at.store(now_us(), Ordering::Relaxed);
                }
            });
        }
    });
    workers
}

/// Runs `jobs` on the kept threads and on this one, and returns when all
/// of them are done. The jobs copy and compare memory; one that panics is
/// counted done and said.
fn wide(jobs: Vec<Job>) {
    if jobs.len() < 2 {
        for job in jobs {
            job();
        }
        return;
    }
    let workers = workers();
    let _wide = crate::timeline::span("work spread over threads");
    // Helpers woken: one for each job beyond the one this thread takes
    // first, at most all of them. All were woken for every call (4 for 2
    // jobs), and those that found nothing went back to sleep; a helper busy
    // meanwhile looks at the queue before it sleeps again, and this thread
    // takes what nobody took.
    let wake = (jobs.len() - 1).min(wide_threads());
    let left = Arc::new((Mutex::new(jobs.len()), std::sync::Condvar::new()));
    {
        let mut queue = workers.jobs.lock().unwrap_or_else(|e| e.into_inner());
        for job in jobs {
            let left = left.clone();
            workers.there.fetch_add(1, Ordering::AcqRel);
            queue.push_back(Box::new(move || {
                // A job that panics is counted done all the same: on a kept
                // thread the count stayed above zero for good, and the
                // thread that waits below holds the submission's lock (a
                // picture that stands still). Its work is left undone, and
                // said.
                if let Err(payload) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(job)) {
                    let what = payload
                        .downcast_ref::<&str>()
                        .map(|s| (*s).to_string())
                        .or_else(|| payload.downcast_ref::<String>().cloned())
                        .unwrap_or_default();
                    tracing::error!(what, "a job spread over threads panicked: its work is left undone");
                }
                let mut n = left.0.lock().unwrap_or_else(|e| e.into_inner());
                *n -= 1;
                if *n == 0 {
                    left.1.notify_all();
                }
            }));
        }
    }
    if wake >= wide_threads() {
        workers.more.notify_all();
    } else {
        (0..wake).for_each(|_| workers.more.notify_one());
    }
    loop {
        let job = workers.jobs.lock().unwrap_or_else(|e| e.into_inner()).pop_front();
        match job {
            Some(job) => {
                workers.there.fetch_sub(1, Ordering::AcqRel);
                job()
            }
            None => break,
        }
    }
    spin(|| left.0.try_lock().is_ok_and(|n| *n == 0));
    let mut n = left.0.lock().unwrap_or_else(|e| e.into_inner());
    while *n > 0 {
        n = left.1.wait(n).unwrap_or_else(|e| e.into_inner());
    }
}

/// [`wide`], for the host's own work on host copies (a submission's
/// refreshes, the merge of what shaders wrote to card copies).
pub(crate) fn wide_run(jobs: Vec<Box<dyn FnOnce() + Send>>) {
    wide(jobs);
}

/// Runs `here` on this thread and `there` beside it on a kept thread, if one
/// takes it before `here` is done (else here, after `here`); returns when
/// both are done. Unlike [`wide`], this thread runs only its own two jobs: it
/// takes nothing else from the kept threads' queue. For the asking thread,
/// which in 0.8.3 drained other callers' refreshes and merges while the
/// submitting thread waited for its asking alone.
pub(crate) fn beside(here: impl FnOnce(), there: Box<dyn FnOnce() + Send>) {
    let slot: Arc<Mutex<Option<Job>>> = Arc::new(Mutex::new(Some(there)));
    let done = Arc::new((Mutex::new(false), std::sync::Condvar::new()));
    {
        let workers = workers();
        let (slot, done) = (slot.clone(), done.clone());
        workers.there.fetch_add(1, Ordering::AcqRel);
        workers.jobs.lock().unwrap_or_else(|e| e.into_inner()).push_back(Box::new(move || {
            let job = slot.lock().unwrap_or_else(|e| e.into_inner()).take();
            let Some(job) = job else {
                // Taken back by its caller.
                return;
            };
            if std::panic::catch_unwind(std::panic::AssertUnwindSafe(job)).is_err() {
                tracing::error!("a job beside the asking panicked: its work is left undone");
            }
            *done.0.lock().unwrap_or_else(|e| e.into_inner()) = true;
            done.1.notify_all();
        }));
        workers.more.notify_one();
    }
    here();
    let mine = slot.lock().unwrap_or_else(|e| e.into_inner()).take();
    match mine {
        Some(job) => job(),
        None => {
            let mut d = done.0.lock().unwrap_or_else(|e| e.into_inner());
            while !*d {
                d = done.1.wait(d).unwrap_or_else(|e| e.into_inner());
            }
        }
    }
}

/// Calls `work` with every number under `n`, on the kept threads and on
/// this one, the next number to whichever is free: for thousands of small
/// pieces of work, where a job each ([`wide`]) is mostly the jobs' queue.
pub(crate) fn wide_each(n: usize, work: impl Fn(usize) + Send + Sync + 'static) {
    let next = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let work = Arc::new(work);
    let threads = (wide_threads() + 1).min(n);
    let jobs = (0..threads)
        .map(|_| {
            let (next, work) = (next.clone(), work.clone());
            Box::new(move || {
                loop {
                    let i = next.fetch_add(1, Ordering::Relaxed);
                    if i >= n {
                        break;
                    }
                    work(i);
                }
            }) as Job
        })
        .collect();
    wide(jobs);
}

/// Calls `first` on `0..first_n` (one item per claim) and `second` on
/// `0..second_n` in slices of `chunk`, across the kept threads and this one.
pub(crate) fn wide_chunks(
    first_n: usize,
    first: impl Fn(usize) + Send + Sync + 'static,
    second_n: usize,
    chunk: usize,
    second: impl Fn(usize, usize) + Send + Sync + 'static,
) {
    let chunk = chunk.max(1);
    let jobs_needed = first_n + second_n.div_ceil(chunk);
    if jobs_needed == 0 {
        return;
    }
    let next_first = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let next_second = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let first = Arc::new(first);
    let second = Arc::new(second);
    let threads = (wide_threads() + 1).min(jobs_needed);
    let jobs = (0..threads)
        .map(|_| {
            let (next_first, next_second) = (next_first.clone(), next_second.clone());
            let (first, second) = (first.clone(), second.clone());
            Box::new(move || {
                loop {
                    let i = next_first.fetch_add(1, Ordering::Relaxed);
                    if i >= first_n {
                        break;
                    }
                    first(i);
                }
                loop {
                    let start = next_second.fetch_add(chunk, Ordering::Relaxed);
                    if start >= second_n {
                        break;
                    }
                    second(start, (start + chunk).min(second_n));
                }
            }) as Job
        })
        .collect();
    wide(jobs);
}

/// About this many bytes to a piece of work for [`wide`].
const WIDE_JOB: usize = 1 << 20;

/// With [`wide_back`]: the snapshots noted while a submission is prepared
/// (from, to, bytes), taken by [`take_snapshots`].
static SNAPS: Mutex<Vec<(usize, usize, usize)>> = Mutex::new(Vec::new());

/// With [`wide_back`], when a submission's refreshes are done and before
/// its lists go to the card: takes the snapshots [`Shadow::writing`] noted.
/// Nothing to do without the switch.
pub(crate) fn take_snapshots() {
    let snaps = std::mem::take(&mut *SNAPS.lock().unwrap_or_else(|e| e.into_inner()));
    if snaps.is_empty() {
        return;
    }
    wide(copy_jobs(snaps));
}

/// `copies` (from, to, bytes) as pieces of work of about [`WIDE_JOB`]
/// bytes each: long ones cut, short ones together.
fn copy_jobs(copies: Vec<(usize, usize, usize)>) -> Vec<Job> {
    let mut jobs: Vec<Job> = Vec::new();
    let mut group: Vec<(usize, usize, usize)> = Vec::new();
    let mut bytes = 0;
    let flush = |group: &mut Vec<(usize, usize, usize)>, jobs: &mut Vec<Job>| {
        let group = std::mem::take(group);
        if !group.is_empty() {
            jobs.push(Box::new(move || {
                for (src, dst, len) in group {
                    // SAFETY: the caller's ranges: a host copy's mapping and
                    // its snapshot, which do not overlap.
                    unsafe { std::ptr::copy_nonoverlapping(src as *const u8, dst as *mut u8, len) };
                }
            }));
        }
    };
    for (src, dst, len) in copies {
        let mut at = 0;
        while at < len {
            let n = (WIDE_JOB - bytes).min(len - at);
            group.push((src + at, dst + at, n));
            at += n;
            bytes += n;
            if bytes >= WIDE_JOB {
                flush(&mut group, &mut jobs);
                bytes = 0;
            }
        }
    }
    flush(&mut group, &mut jobs);
    jobs
}

/// With [`wide_back`]: for each of `work` (a copy not in the card's memory
/// and a range `[address, end)` its shaders may have written, declared and
/// not yet done), the 64 KiB pieces that differ from the snapshot, as
/// [`Shadow::copy_back_with`] takes them; found on several threads.
pub(crate) fn find_all(work: &[(Arc<Shadow>, usize, usize)]) -> Vec<Vec<(usize, usize)>> {
    // A tiled window has no one base address for the jobs: noted here
    // (which, where its snapshot is, offsets) and looked through below,
    // page by page.
    let mut tiled: Vec<(usize, usize, usize, usize)> = Vec::new();
    let scans = work
        .iter()
        .enumerate()
        .map(|(which, (shadow, address, end))| {
            let (from, to) = shadow.inside(*address, end.saturating_sub(*address));
            // The snapshot's memory stays until the range is done with
            // (`copy_back_done`), which comes after this.
            match shadow.before.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
                Some(before) if shadow.tiled.is_some() => {
                    tiled.push((which, before.as_ptr() as usize, from, to));
                    (0, 0, 0, 0, 0)
                }
                Some(before) => (shadow.data as usize, before.as_ptr() as usize, shadow.start as usize, from, to),
                None => (0, 0, 0, 0, 0),
            }
        })
        .collect();
    let mut found = find_pieces(scans);
    for (which, before, from, to) in tiled {
        if from < to {
            // SAFETY: the snapshot holds the copy's bytes at the copy's
            // offsets for every declared range (`writing`), and stays until
            // the range is done with, which comes after this.
            let before = unsafe { std::slice::from_raw_parts((before + from) as *const u8, to - from) };
            found[which] = work[which].0.differing(from, to, before);
        }
    }
    found
}

/// For each of `scans` (where a copy's bytes are, where its snapshot's
/// are, the title address the copy starts at, offsets from and to): the
/// 64 KiB pieces (cut at multiples of 64 KiB of title memory, as
/// [`Shadow::differing`] cuts them) of `[from, to)` whose bytes differ, as
/// (offset, bytes) in order. On several threads ([`wide`]), in pieces of
/// work of about [`WIDE_JOB`] bytes that hold whole pieces.
fn find_pieces(scans: Vec<(usize, usize, usize, usize, usize)>) -> Vec<Vec<(usize, usize)>> {
    // What a job finds: (which scan, its place among that scan's jobs, the
    // pieces).
    type Found = Vec<(usize, usize, Vec<(usize, usize)>)>;
    // A job's part of a scan: the scan, then which and place.
    type Part = (usize, usize, usize, usize, usize, usize, usize);
    let found: Arc<Mutex<Found>> = Arc::default();
    let mut jobs: Vec<Job> = Vec::new();
    let mut group: Vec<Part> = Vec::new();
    let mut bytes = 0;
    let flush = |group: &mut Vec<Part>, jobs: &mut Vec<Job>| {
        let group = std::mem::take(group);
        if group.is_empty() {
            return;
        }
        let found = found.clone();
        jobs.push(Box::new(move || {
            let mut mine: Found = Vec::with_capacity(group.len());
            for (data, before, start, from, to, which, place) in group {
                let mut pieces = Vec::new();
                let mut at = from;
                while at < to {
                    let n = (PIECE - (start + at) % PIECE).min(to - at);
                    // SAFETY: inside the copy's mapping and its snapshot
                    // (which holds the copy's bytes at the copy's offsets);
                    // nothing writes either while a submission's results
                    // are compared.
                    let (now, old) = unsafe {
                        (
                            std::slice::from_raw_parts((data + at) as *const u8, n),
                            std::slice::from_raw_parts((before + at) as *const u8, n),
                        )
                    };
                    if now != old {
                        pieces.push((at, n));
                    }
                    at += n;
                }
                mine.push((which, place, pieces));
            }
            found.lock().unwrap_or_else(|e| e.into_inner()).extend(mine);
        }));
    };
    let count = scans.len();
    for (which, (data, before, start, from, to)) in scans.into_iter().enumerate() {
        let (mut at, mut place) = (from, 0);
        while at < to {
            // Cut where pieces end, so that every job sees whole pieces.
            let room = (WIDE_JOB - bytes).max(PIECE);
            let mut next = (at + room).min(to);
            if next < to {
                next -= (start + next) % PIECE;
                if next <= at {
                    next = (at + PIECE - (start + at) % PIECE).min(to);
                }
            }
            group.push((data, before, start, at, next, which, place));
            bytes += next - at;
            place += 1;
            at = next;
            if bytes >= WIDE_JOB {
                flush(&mut group, &mut jobs);
                bytes = 0;
            }
        }
    }
    flush(&mut group, &mut jobs);
    wide(jobs);
    let mut found = std::mem::take(&mut *found.lock().unwrap_or_else(|e| e.into_inner()));
    found.sort_unstable_by_key(|f| (f.0, f.1));
    let mut out = vec![Vec::new(); count];
    for (which, _, pieces) in found {
        out[which].extend(pieces);
    }
    out
}

/// Since the last frame-rate line, of the shader-written ranges looked for
/// on the CPU (copies not in the card's memory): bytes snapshotted in
/// windows outside buffers and in title buffers' copies; bytes compared in
/// windows, in buffers' copies, and of those in copies of 1 MiB or more;
/// ranges compared in windows and in buffers' copies.
static BACK_CLASS: [AtomicU64; 7] = [const { AtomicU64::new(0) }; 7];

/// For the frame-rate line: where the CPU's search for shader writes goes
/// (per frame). A copy of a title buffer can go to the card's memory,
/// where the card does the search (`VICTORY_CARD_BUFFERS_MIN_MB`); a
/// window outside buffers cannot as the code stands.
pub(crate) fn back_line(frames: f64) {
    let c: Vec<f64> = BACK_CLASS.iter().map(|c| c.swap(0, Ordering::Relaxed) as f64 / frames).collect();
    if c.iter().all(|&v| v == 0.0) {
        return;
    }
    let mb = |v: f64| v / (1 << 20) as f64;
    tracing::info!(
        "shader writes looked for on the CPU per frame: {:.1} MB compared in {:.0} ranges of windows outside buffers ({:.1} MB \
         snapshotted), {:.1} MB in {:.0} ranges of title buffers' copies ({:.1} MB snapshotted), of them {:.1} MB in copies \
         of 1 MiB or more (VICTORY_CARD_BUFFERS_MIN_MB=1 would have the card look there)",
        mb(c[2]),
        c[5],
        mb(c[0]),
        mb(c[3]),
        c[6],
        mb(c[1]),
        mb(c[4]),
    );
}

#[cfg(test)]
mod wide_tests {
    use super::{Job, PIECE, WIDE_JOB, beside, copy_jobs, find_pieces, wide};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// Both of `beside`'s jobs are done when it returns, whether a kept thread
    /// took the second or this thread did after the first; a job another
    /// caller queued meanwhile is not this thread's to run.
    #[test]
    fn beside_runs_its_two_jobs_and_no_other() {
        for _ in 0..200 {
            let done = Arc::new(AtomicUsize::new(0));
            let (a, b) = (done.clone(), done.clone());
            beside(move || {
                a.fetch_add(1, Ordering::SeqCst);
            }, Box::new(move || {
                b.fetch_add(10, Ordering::SeqCst);
            }));
            assert_eq!(done.load(Ordering::SeqCst), 11);
        }
        // A slow second job: taken by a kept thread or here, still done on return.
        let done = Arc::new(AtomicUsize::new(0));
        let b = done.clone();
        beside(|| {}, Box::new(move || {
            std::thread::sleep(std::time::Duration::from_millis(5));
            b.fetch_add(1, Ordering::SeqCst);
        }));
        assert_eq!(done.load(Ordering::SeqCst), 1);
    }

    /// Waits awake `us` microseconds.
    fn busy(us: u64) {
        let began = std::time::Instant::now();
        while (began.elapsed().as_micros() as u64) < us {
            std::hint::spin_loop();
        }
    }

    /// What a pass costs beyond its work (`VICTORY_PASSES_HOT`): passes of
    /// as many pieces as there are threads, each 20 us of work, with 300 us
    /// of the submitting thread's own work between them (as between a
    /// submission's passes), as before (the helpers asleep between passes)
    /// and with the helpers kept awake. Run with `cargo test --release -p
    /// victory-gpu -- --ignored --nocapture pass_overhead`.
    #[test]
    #[ignore = "benchmark"]
    fn pass_overhead() {
        const WORK: u64 = 20;
        const PASSES: usize = 400;
        let pieces = super::wide_threads() + 1;
        // `VICTORY_BENCH_LOAD=n`: n threads busy beside, as the title's are.
        let load: usize = std::env::var("VICTORY_BENCH_LOAD").ok().and_then(|v| v.parse().ok()).unwrap_or(0);
        let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let busy_threads: Vec<_> = (0..load)
            .map(|_| {
                let stop = stop.clone();
                std::thread::spawn(move || {
                    let mut x = 0u64;
                    while !stop.load(Ordering::Relaxed) {
                        for i in 0..10_000u64 {
                            x = std::hint::black_box(x.wrapping_mul(31).wrapping_add(i));
                        }
                    }
                })
            })
            .collect();
        for (name, hot) in [("as before", 0), ("helpers hot", 2000)] {
            super::set_passes_hot(Some(hot));
            let _hot = super::hot();
            let mut took: Vec<f64> = Vec::with_capacity(PASSES);
            for _ in 0..PASSES {
                busy(300);
                let began = std::time::Instant::now();
                super::wide_each(pieces, |_| busy(WORK));
                took.push(began.elapsed().as_secs_f64() * 1e6 - WORK as f64);
            }
            took.sort_by(f64::total_cmp);
            let mean = took.iter().sum::<f64>() / PASSES as f64;
            println!(
                "{name} ({load} threads busy beside): {pieces} pieces of {WORK} us on {} threads and this one: beyond the work \
                 {mean:.1} us a pass in the mean, median {:.1}, p90 {:.1}; for 24 passes {:.2} ms",
                super::wide_threads(),
                took[PASSES / 2],
                took[PASSES * 9 / 10],
                mean * 24.0 / 1000.0
            );
        }
        super::set_passes_hot(None);
        stop.store(true, Ordering::Relaxed);
        busy_threads.into_iter().for_each(|t| t.join().unwrap());
    }

    /// With the helpers kept awake ([`super::hot`]), every job still runs
    /// once, and `wide` returns only when all have.
    #[test]
    fn hot_helpers_run_every_job() {
        super::set_passes_hot(Some(2000));
        let hot = super::hot();
        for n in [2usize, 3, 7, 40, 1000] {
            let done = Arc::new(AtomicUsize::new(0));
            let seen = done.clone();
            super::wide_each(n, move |_| {
                seen.fetch_add(1, Ordering::Relaxed);
            });
            assert_eq!(done.load(Ordering::Relaxed), n);
        }
        drop(hot);
        super::set_passes_hot(None);
    }

    /// Every job runs once, however many there are, and `wide` returns
    /// only when all have.
    #[test]
    fn all_jobs_run_before_wide_returns() {
        for n in [0usize, 1, 2, 7, 300] {
            let ran = Arc::new(AtomicUsize::new(0));
            let jobs: Vec<Job> = (0..n)
                .map(|i| {
                    let ran = ran.clone();
                    Box::new(move || {
                        ran.fetch_add(i + 1, Ordering::Relaxed);
                    }) as Job
                })
                .collect();
            wide(jobs);
            assert_eq!(ran.load(Ordering::Relaxed), n * (n + 1) / 2, "{n} jobs");
        }
    }

    /// Copies cut into jobs copy every byte once: long ones, short ones
    /// and empty ones.
    #[test]
    fn copies_cut_into_jobs_copy_the_same_bytes() {
        let len = 3 * WIDE_JOB + 12345;
        let src: Vec<u8> = (0..len).map(|i| (i * 31 + i / 977) as u8).collect();
        let mut dst = vec![0u8; len];
        let (s, d) = (src.as_ptr() as usize, dst.as_mut_ptr() as usize);
        // Ranges of the buffer, each to the same offsets of the other.
        let cuts = [0, 1, 1, 4096, 70_000, WIDE_JOB + 3, 2 * WIDE_JOB + 3, 2 * WIDE_JOB + 9, len];
        let copies: Vec<(usize, usize, usize)> = cuts.windows(2).map(|w| (s + w[0], d + w[0], w[1] - w[0])).collect();
        let jobs = copy_jobs(copies);
        assert!(jobs.len() >= 3);
        wide(jobs);
        assert!(src == dst);
    }

    /// The pieces found on several threads are the ones a walk piece by
    /// piece finds, for copies that start anywhere in a 64 KiB piece of
    /// title memory and ranges that start and end anywhere.
    #[test]
    fn pieces_found_wide_are_those_found_one_by_one() {
        let len = 5 * WIDE_JOB / 2 + 777;
        let old: Vec<u8> = (0..len).map(|i| (i * 7 + i / 513) as u8).collect();
        let mut now = old.clone();
        // Changes: single bytes at piece edges, a run across two pieces,
        // the last byte, and nothing in between.
        for at in [0usize, 1, PIECE - 1, PIECE, 3 * PIECE + 5, WIDE_JOB - 1, WIDE_JOB, WIDE_JOB + PIECE / 2, 2 * WIDE_JOB + 9, len - 1] {
            now[at] ^= 0x5a;
        }
        for byte in &mut now[9 * PIECE - 40..9 * PIECE + 40] {
            *byte ^= 0x01;
        }
        let (data, before) = (now.as_ptr() as usize, old.as_ptr() as usize);
        let mut scans = Vec::new();
        let mut wanted = Vec::new();
        for start in [0usize, 4096, PIECE - 16, 0xd_b790_df00] {
            for (from, to) in [(0, len), (0, 1), (1, 2), (PIECE - 1, PIECE + 1), (3 * PIECE, 3 * PIECE), (12345, len - 1), (WIDE_JOB - 3, 2 * WIDE_JOB + 10)] {
                scans.push((data, before, start, from, to));
                let mut pieces = Vec::new();
                let mut at = from;
                while at < to {
                    let n = (PIECE - (start + at) % PIECE).min(to - at);
                    if now[at..at + n] != old[at..at + n] {
                        pieces.push((at, n));
                    }
                    at += n;
                }
                wanted.push(pieces);
            }
        }
        // A scan of nothing (a range whose snapshot is gone).
        scans.push((0, 0, 0, 0, 0));
        wanted.push(Vec::new());
        assert_eq!(find_pieces(scans), wanted);
    }
}

/// What [`Shadow::copy_back`] does with a piece that differs from the
/// snapshot: `host` is the copy's bytes there, `old` the snapshot's. From
/// the first byte that differs to the last, title memory is read into
/// `title` (scratch, sized to that stretch) by `read` (the stretch's offset
/// in the piece, where to), the GPU's bytes are put in and `host` takes the
/// result. The stretch's offset in the piece and its length if that changed
/// title memory; none if nothing differs or title memory is not there.
/// `runs` takes the runs of the stretch (offsets into `title`, lengths)
/// whose bytes are the GPU's and differ from the title's as read: only
/// those are to be written, so a title write that lands between the read
/// and the write elsewhere in the stretch stays (upstream VIctory #2009).
/// `mask` is scratch.
fn back_piece(
    host: &mut [u8],
    old: &[u8],
    title: &mut Vec<u8>,
    mask: &mut Vec<u8>,
    runs: &mut Vec<(usize, usize)>,
    read: impl FnOnce(usize, &mut [u8]) -> bool,
) -> Option<(usize, usize)> {
    runs.clear();
    // From the first byte that differs to the last: title memory is read
    // and written there only (a shader that sets a few words of a piece
    // cost a read, a walk and a write of all 64 KiB of it).
    let first = first_difference(host, old)?;
    let last = last_difference(host, old).unwrap_or(first);
    let n = last + 1 - first;
    let (host, old) = (&mut host[first..=last], &old[first..=last]);
    title.clear();
    title.resize(n, 0);
    if !read(first, title) {
        return None;
    }
    // Title memory with the GPU's bytes put in; the copy takes the title's
    // bytes in turn.
    // Without a branch, so the loop runs many bytes at a time: the GPU's
    // byte where the copy's byte is not what it was before the submission
    // and the title left its byte as it was, else the title's. (With the
    // two searches above this was 44 ms a frame for 970 pieces.)
    // Where the shader and the title both changed a byte while the GPU ran,
    // the title's stays: the shader computed its byte from the copy's older
    // data (one cleared a bit of a record the title had already replaced,
    // and copying it back broke the title's object: an access violation
    // through 0xffffffff00000000; PalmVIDev e0b70476, VIctory f39c6c2).
    mask.clear();
    mask.resize(n, 0);
    let mut differs = 0u8;
    for (((t, h), o), m) in title.iter_mut().zip(host.iter_mut()).zip(old).zip(mask.iter_mut()) {
        let gpu = if (*h != *o) & (*t == *o) { 0xffu8 } else { 0 };
        let merged = (*t & !gpu) | (*h & gpu);
        *m = merged ^ *t;
        differs |= *m;
        *t = merged;
        *h = merged;
    }
    if differs == 0 {
        return None;
    }
    let mut i = 0;
    while i < n {
        while i < n && mask[i] == 0 {
            i += 1;
        }
        let start = i;
        while i < n && mask[i] != 0 {
            i += 1;
        }
        if i > start {
            runs.push((start, i - start));
        }
    }
    Some((first, n))
}

/// Since the last frame-rate line, of [`Shadow::merge_under_writes`]: pages
/// compared, changed runs put in, and their bytes.
static MERGED: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

/// Why [`Shadow::merge_under_writes`] last left the caller to wait.
static STALE_WHY: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

fn note_stale(why: usize) {
    STALE_WHY.store(why, Ordering::Relaxed);
}

/// [`STALE_WHY`] in words (diagnostics).
#[cfg(feature = "diagnostics")]
pub(crate) fn stale_why() -> &'static str {
    const WHY: [&str; 4] = [
        "the memory is not watched",
        "the journal does not say what was written",
        "more changed runs than a submission sends up",
        "no snapshot",
    ];
    WHY[STALE_WHY.load(Ordering::Relaxed).min(3)]
}

/// [`MERGED`], taken.
pub(crate) fn merged_stats() -> [u64; 3] {
    [0, 1, 2].map(|i| MERGED[i].swap(0, Ordering::Relaxed))
}

/// The runs of bytes where `now` differs from `was` (of one length), as
/// (offset, bytes) in order: every differing byte is in a run and no equal
/// byte is.
fn changed_runs(now: &[u8], was: &[u8]) -> Vec<(usize, usize)> {
    let n = now.len().min(was.len());
    let mut runs = Vec::new();
    let mut i = 0;
    while i < n {
        // Equal bytes, many at a time while they last (a page looked at
        // under a flight's writes hardly ever differs at all).
        while i + 512 <= n && now[i..i + 512] == was[i..i + 512] {
            i += 512;
        }
        while i + 8 <= n && now[i..i + 8] == was[i..i + 8] {
            i += 8;
        }
        while i < n && now[i] == was[i] {
            i += 1;
        }
        if i >= n {
            break;
        }
        let first = i;
        while i < n && now[i] != was[i] {
            i += 1;
        }
        runs.push((first, i - first));
    }
    runs
}

/// The kernel's page.
const KERNEL_PAGE: usize = 4096;

/// Whether a refresh looks if what counts as written is only what a landing
/// put there, and then sends nothing of it up (`VICTORY_LAND_ECHO=0`: it copies
/// and sends it, as before).
///
/// What shaders wrote comes down, goes into title memory and into the CPU's
/// side of the copy alike. In memory the kernel watches that is a write like
/// any other (it cannot be told as the guards' blocks can, `crate::land`), and
/// the next refresh of it copied the pages and sent them up again: in an interior scene
/// 14.4 MB a frame of one copy of 90 MB whose 263 pieces were all fetched and
/// all sent, 28 of 72 MB over the bus in all (run submit-2). Only pages a
/// landing was noted in are compared, 4 KiB at a time: a page that is not the
/// same goes up whole, as before, and so does every other.
fn land_echo() -> bool {
    crate::toggled!("VICTORY_LAND_ECHO")
}

/// Since the last frame-rate line: bytes found to be a landing's alone, and
/// bytes a landing was noted in that were the title's too.
pub(crate) static ECHO: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// Title memory the title asked for write-combined (the console's 0x400
/// protection bit), as `[start, end)` ([`title_memory_write_combined`]).
static WRITE_COMBINED: RwLock<Vec<(u64, u64)>> = RwLock::new(Vec::new());

/// The title asked for `[at, at + len)` write-combined: its CPU writes the
/// memory and does not read it (reads of such memory are uncached on the
/// console, the GDK's read-back memory is cacheable).
pub fn title_memory_write_combined(at: usize, len: usize) {
    if len == 0 {
        return;
    }
    let mut all = WRITE_COMBINED.write().unwrap_or_else(|e| e.into_inner());
    all.push((at as u64, (at + len) as u64));
}

/// The title let go of `[at, at + len)` (`len` 0: of the allocation at `at`):
/// write-combined regions in it are forgotten.
pub(crate) fn write_combined_freed(at: usize, len: usize) {
    let (at, end) = (at as u64, at.saturating_add(len) as u64);
    let mut all = WRITE_COMBINED.write().unwrap_or_else(|e| e.into_inner());
    all.retain(|&(from, to)| {
        if len == 0 {
            from != at
        } else {
            to <= at || from >= end
        }
    });
}

/// Whether all of `[start, start + len)` lies in write-combined title memory
/// (in one region the title asked for so: regions are hundreds of MB to GB).
fn is_write_combined(start: u64, len: u64) -> bool {
    let all = WRITE_COMBINED.read().unwrap_or_else(|e| e.into_inner());
    all.iter()
        .any(|&(from, to)| from <= start && start + len <= to)
}

/// Whether what shaders write into copies in the card's memory of
/// write-combined title memory stays on the card and is not compared,
/// fetched and merged into title memory (`VICTORY_WC_NO_BACK=1`; off by
/// default: an experiment).
///
/// The write-back of shader writes (`Shadow::gpu_writes`: hashes after
/// sends, compare passes after the lists, fetches of the pieces that differ
/// and their merge into title memory) keeps title memory the newest for the
/// title's CPU. Of what the gameplay frame compared (one
/// run), seven of the eight largest ranges, about 360 of
/// 730 MB a frame, lie in the title's write-combined memory (protection
/// 0x2404: 2.2 and 3.2 GB), and 36 MB a frame of it came back.
///
/// What it risks, and why it may hold:
/// - The title's CPU reading what shaders wrote there reads older bytes.
///   Write-combined memory is what the CPU writes and the GPU reads; read
///   back it is uncached on the console too, and results the CPU reads go
///   to cacheable memory.
/// - A page the CPU writes goes up whole from title memory (as before) and
///   so takes back what shaders wrote in the same 4 KiB page since: mixed
///   pages lose the shaders' bytes (with the write-back they were in title
///   memory). Not the dwords alone (`send_changed`): the title writing a
///   value it wrote before (a counter set to 0 again) would not go up.
/// - Another host copy of the same bytes (a texture placed there) does not
///   see what shaders wrote through title memory.
fn wc_no_back() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_WC_NO_BACK").is_some_and(|v| v == "1"))
}

/// The smallest copy whose shader writes [`wc_no_back`] leaves on the card,
/// in bytes (`VICTORY_WC_NO_BACK_MIN_KB`, 0 unset: all). With every copy
/// left, heavy scenes went near black on a 12 GB RTX card (one run,
/// 2026-11-26: small results the title reads back, such as exposure, came
/// back stale) while most of the saving is in a few ranges of hundreds of MB.
fn wc_no_back_min() -> u64 {
    static MIN: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *MIN.get_or_init(|| {
        std::env::var("VICTORY_WC_NO_BACK_MIN_KB").ok().and_then(|v| v.trim().parse::<u64>().ok()).unwrap_or(0) * 1024
    })
}

/// Bytes shaders were declared to write in write-combined copies and that
/// were left on the card ([`wc_no_back`]), since the last frame-rate line.
pub(crate) static WC_LEFT: AtomicU64 = AtomicU64::new(0);

/// Title memory the title asked for with a read-only GPU protection
/// (`PAGE_GRAPHICS_READONLY`, `_EXECUTE` or `_EXECUTE_READ`, and neither
/// `PAGE_GRAPHICS_READWRITE` nor `_EXECUTE_READWRITE`), as sorted, disjoint
/// `[start, end)` intervals ([`title_memory_gpu_readonly`]).
///
/// On the console shaders cannot store to such pages. A title may still
/// place one buffer over neighbouring regions of different GPU protections
/// (memory its CPU fills next to memory shaders write) and bind one raw
/// unordered-access view over all of it. Taking the read-only parts out of
/// what shaders are declared to write ([`Shadow::shader_writes`]) spares
/// them the snapshot, the compare and the wait before the title's CPU
/// writes them again.
static GPU_READONLY: RwLock<Vec<(u64, u64)>> = RwLock::new(Vec::new());

/// The lowest start and highest end in [`GPU_READONLY`] (both 0 when it is
/// empty): most declared ranges miss them all without taking the lock.
static GPU_READONLY_BOUNDS: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

fn gpu_readonly_bounds(all: &[(u64, u64)]) {
    let (lo, hi) = match (all.first(), all.last()) {
        (Some(&(lo, _)), Some(&(_, hi))) => (lo, hi),
        _ => (0, 0),
    };
    GPU_READONLY_BOUNDS[0].store(lo, Ordering::Relaxed);
    GPU_READONLY_BOUNDS[1].store(hi, Ordering::Relaxed);
}

/// Whether what shaders are declared to write leaves out title memory with a
/// read-only GPU protection (`VICTORY_GPU_RO_SKIP`; on, `0` turns it off).
/// Not with [`gpu_ro_check`], which keeps the whole ranges to check them.
/// On by default: ranges declared written there made submissions wait for
/// flights that cannot write them (a copy at its place read behind them,
/// about one wait a frame), and [`gpu_ro_guard`] watches the skip.
///
/// Only where the title's own `VirtualProtect` is seen
/// (`VICTORY_SOFT_VIEWS`, which the launcher and the play script set): a
/// later change of a range's GPU protection is known only through it, and
/// without it a range made writable would stay read-only in the books.
pub(crate) fn gpu_ro_skip() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let asked = !gpu_ro_check() && on_unless_zero("VICTORY_GPU_RO_SKIP");
        let seen = std::env::var_os("VICTORY_SOFT_VIEWS").is_some_and(|v| v != "0");
        if asked && !seen {
            tracing::info!(
                "the skip of read-only GPU memory is off: the title's changes of protection are seen only with VICTORY_SOFT_VIEWS"
            );
        }
        asked && seen
    })
}

/// Whether switch `name` is on: unset or anything but `0`.
fn on_unless_zero(name: &str) -> bool {
    std::env::var_os(name).is_none_or(|v| v != "0")
}

/// Whether the compare of copies in the card's memory warns of changed
/// pieces in title memory with a read-only GPU protection
/// (`VICTORY_GPU_RO_CHECK=1`; off): a check that [`gpu_ro_skip`] leaves out
/// nothing shaders wrote.
pub(crate) fn gpu_ro_check() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_GPU_RO_CHECK").is_some_and(|v| v == "1"))
}

/// Whether GPU protections the title asks for are noted at all: with either
/// switch. Without them nothing is noted and nothing changes.
pub fn gpu_readonly_noted() -> bool {
    gpu_ro_skip() || gpu_ro_check()
}

/// `VICTORY_GPU_RO_GUARD` (on with [`gpu_ro_skip`], `0` turns it off): one declared
/// range in [`GUARD_EVERY`] that touches read-only memory is kept whole, and
/// the compare after its submission is looked at as [`gpu_ro_check`] looks
/// at it. A changed piece wholly inside read-only memory turns the skip off
/// for the rest of the run ([`gpu_ro_guard_trip`]), with one warning: only a
/// range kept whole declares such a piece (the skipped ones never do), so a
/// change there is a shader write into read-only memory. A changed piece that
/// straddles read-only and writable memory (pieces are 64 KiB) is counted
/// apart and does not trip it: its writable part may be what changed.
/// Submissions recorded before a trip keep what they left out: the guard
/// bounds the loss, it cannot undo it. Read once.
pub(crate) fn gpu_ro_guard() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| gpu_ro_skip() && on_unless_zero("VICTORY_GPU_RO_GUARD"))
}

/// [`gpu_ro_guard`]: one range in this many is kept whole.
const GUARD_EVERY: u64 = 64;

/// [`gpu_ro_guard`] found a changed piece in read-only memory: the skip is off
/// for the rest of the run.
static GUARD_TRIPPED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Since the start: ranges touching read-only memory seen by [`gpu_ro_guard`],
/// those of them kept whole, the guard's trips (0 or 1), changed pieces that
/// straddle read-only and writable memory (not trips), and ranges kept whole
/// whose compare was looked at (the only ones checked: a range kept whole
/// that the card did not compare is fetched whole, and nothing looks at it).
pub(crate) static GUARD_STATS: [AtomicU64; 5] = [const { AtomicU64::new(0) }; 5];

/// [`gpu_ro_guard`]: a range kept whole whose compare was looked at.
pub(crate) fn gpu_ro_guard_compared() {
    GUARD_STATS[4].fetch_add(1, Ordering::Relaxed);
}

/// [`gpu_ro_guard`]: a changed piece that straddles read-only and writable
/// memory (counted, no trip).
pub(crate) fn gpu_ro_guard_straddle() {
    GUARD_STATS[3].fetch_add(1, Ordering::Relaxed);
}

/// Whether the skip acts now: [`gpu_ro_skip`], and not turned off by
/// [`gpu_ro_guard`].
fn gpu_ro_skip_now() -> bool {
    gpu_ro_skip() && !GUARD_TRIPPED.load(Ordering::Relaxed)
}

/// Whether the compare after a submission is looked at for changed pieces in
/// read-only memory: [`gpu_ro_check`], or [`gpu_ro_guard`] until it trips.
pub(crate) fn gpu_ro_looked_at() -> bool {
    gpu_ro_check() || gpu_ro_guard() && !GUARD_TRIPPED.load(Ordering::Relaxed)
}

/// A changed piece in read-only memory was found with [`gpu_ro_guard`] on:
/// the skip is off for the rest of the run. True the first time (the caller
/// warns once).
pub(crate) fn gpu_ro_guard_trip() -> bool {
    if gpu_ro_check() || !gpu_ro_guard() {
        return false;
    }
    let first = !GUARD_TRIPPED.swap(true, Ordering::Relaxed);
    if first {
        GUARD_STATS[2].fetch_add(1, Ordering::Relaxed);
    }
    first
}

/// [`gpu_ro_guard`]'s choice for a declared range that touches read-only
/// memory: true for one in [`GUARD_EVERY`] (kept whole).
fn guard_keeps_whole() -> bool {
    if !gpu_ro_guard() {
        return false;
    }
    let seen = GUARD_STATS[0].fetch_add(1, Ordering::Relaxed);
    let keep = guard_picks(seen);
    if keep {
        GUARD_STATS[1].fetch_add(1, Ordering::Relaxed);
    }
    keep
}

/// Whether the `seen`-th range (from 0) is one [`gpu_ro_guard`] keeps whole.
fn guard_picks(seen: u64) -> bool {
    seen.is_multiple_of(GUARD_EVERY)
}

/// Bytes shaders were declared to write that [`gpu_ro_skip`] left out, since
/// the last frame-rate line.
pub(crate) static GPU_RO_LEFT: AtomicU64 = AtomicU64::new(0);

/// The title asked for `[at, at + len)` with a read-only GPU protection.
pub fn title_memory_gpu_readonly(at: usize, len: usize) {
    if len == 0 || !gpu_readonly_noted() {
        return;
    }
    let Some(end) = (at as u64).checked_add(len as u64) else {
        return;
    };
    let (mut from, mut to) = (at as u64, end);
    let mut all = GPU_READONLY.write().unwrap_or_else(|e| e.into_inner());
    let mut merged = Vec::with_capacity(all.len() + 1);
    let mut placed = false;
    for &(a, b) in all.iter() {
        if b < from {
            merged.push((a, b));
        } else if a > to {
            if !placed {
                merged.push((from, to));
                placed = true;
            }
            merged.push((a, b));
        } else {
            // Touching or overlapping: one interval.
            from = from.min(a);
            to = to.max(b);
        }
    }
    if !placed {
        merged.push((from, to));
    }
    *all = merged;
    gpu_readonly_bounds(&all);
    let n = all.len();
    drop(all);
    static NOTED: AtomicU64 = AtomicU64::new(0);
    let times = NOTED.fetch_add(1, Ordering::Relaxed) + 1;
    if times.is_power_of_two() {
        tracing::info!(
            "title memory with a read-only GPU protection noted {times} times, last {at:#x}+{len:#x}; {n} regions now"
        );
    }
}

/// The title asked for `[at, at + len)` with a writable GPU protection (or
/// let it go): read-only intervals in it are cut out.
pub fn title_memory_gpu_writable(at: usize, len: usize) {
    if len == 0 || !gpu_readonly_noted() {
        return;
    }
    let start = at as u64;
    cut_gpu_readonly(start, start.saturating_add(len as u64));
}

/// Cuts `[start, end)` out of the read-only intervals.
fn cut_gpu_readonly(start: u64, end: u64) {
    if end <= start
        || GPU_READONLY_BOUNDS[1].load(Ordering::Relaxed) <= start
        || GPU_READONLY_BOUNDS[0].load(Ordering::Relaxed) >= end
    {
        return;
    }
    let mut all = GPU_READONLY.write().unwrap_or_else(|e| e.into_inner());
    let mut next = Vec::with_capacity(all.len() + 1);
    for &(a, b) in all.iter() {
        if b <= start || a >= end {
            next.push((a, b));
        } else {
            if a < start {
                next.push((a, start));
            }
            if b > end {
                next.push((end, b));
            }
        }
    }
    *all = next;
    gpu_readonly_bounds(&all);
}

/// The title let go of `[at, at + len)`: read-only GPU intervals in it are
/// forgotten. (`len` 0: the allocation at `at`, whose end the caller could
/// not find. Neighbouring allocations were merged into one interval when
/// noted, so the interval holding `at` is cut from `at` to its end: too
/// much cut only declares more written, never less.)
pub(crate) fn gpu_readonly_freed(at: usize, len: usize) {
    if !gpu_readonly_noted() {
        return;
    }
    let start = at as u64;
    if GPU_READONLY_BOUNDS[1].load(Ordering::Relaxed) <= start {
        return;
    }
    let end = if len != 0 {
        start.saturating_add(len as u64)
    } else {
        let all = GPU_READONLY.read().unwrap_or_else(|e| e.into_inner());
        let i = all.partition_point(|&(_, b)| b <= start);
        match all.get(i) {
            Some(&(a, b)) if a <= start => b,
            _ => return,
        }
    };
    cut_gpu_readonly(start, end);
}

/// Whether `[start, start + len)` overlaps title memory with a read-only GPU
/// protection.
pub(crate) fn overlaps_gpu_readonly(start: u64, len: u64) -> bool {
    let end = start.saturating_add(len);
    if len == 0
        || GPU_READONLY_BOUNDS[1].load(Ordering::Relaxed) <= start
        || GPU_READONLY_BOUNDS[0].load(Ordering::Relaxed) >= end
    {
        return false;
    }
    let all = GPU_READONLY.read().unwrap_or_else(|e| e.into_inner());
    let i = all.partition_point(|&(_, b)| b <= start);
    all.get(i).is_some_and(|&(a, _)| a < end)
}

/// Whether all of `[start, start + len)` lies in read-only GPU intervals
/// ([`gpu_ro_guard`]'s trip: a piece no skipped range declares).
pub(crate) fn within_gpu_readonly(start: u64, len: u64) -> bool {
    gpu_writable_parts(start, len).is_some_and(|parts| parts.is_empty())
}

/// The parts of `[start, start + len)` shaders may write: `None` when no
/// read-only GPU interval overlaps it (nothing to cut), else what is left
/// (empty when all of it is read-only).
fn gpu_writable_parts(start: u64, len: u64) -> Option<Vec<(u64, u64)>> {
    let end = start.saturating_add(len);
    if len == 0
        || GPU_READONLY_BOUNDS[1].load(Ordering::Relaxed) <= start
        || GPU_READONLY_BOUNDS[0].load(Ordering::Relaxed) >= end
    {
        return None;
    }
    let all = GPU_READONLY.read().unwrap_or_else(|e| e.into_inner());
    let mut i = all.partition_point(|&(_, b)| b <= start);
    if all.get(i).is_none_or(|&(a, _)| a >= end) {
        return None;
    }
    let mut out = Vec::new();
    let mut cursor = start;
    while let Some(&(a, b)) = all.get(i) {
        if a >= end {
            break;
        }
        if a > cursor {
            out.push((cursor, a));
        }
        cursor = cursor.max(b.min(end));
        if cursor >= end {
            break;
        }
        i += 1;
    }
    if cursor < end {
        out.push((cursor, end));
    }
    Some(out)
}

/// Whether a copy in the card's memory that holds what shaders wrote and
/// title memory never got is refreshed by the dwords the title changed and
/// no others, from its first such write on (`VICTORY_CARD_WORDS_KEPT=1`;
/// off). Such copies are those of [`wc_no_back`], and those a compare found
/// written through views nobody declared (`crate::picked`).
///
/// Why: a page the title writes goes up whole from title memory, and takes
/// back what shaders wrote in the same 4 KiB since ([`wc_no_back`]'s second
/// risk). A word a shader wrote once and the title never touched reads as
/// what title memory holds there, mostly 0, from the first write of the
/// title's beside it. By dwords ([`send_changed`], for these copies alone)
/// only what the title changed goes up, and the shader's word stays.
///
/// What it gets wrong, and why it is a switch: a word the title sets to the
/// same value again after a shader changed it (a count the title puts back
/// to 0 every frame and a shader counts up) does not go up, since title
/// memory held that value before; whole pages get that one right. Neither
/// rule knows who wrote last. [`send_changed`] for every copy lost a room's
/// light and its geometry once.
///
/// `1`: copies under [`WORDS_KEPT_LARGEST`] alone; `2`: every such copy. The
/// largest copy written so is a heap of the title's that skinning passes
/// write through one view with no known bound: the counter case above would
/// show on characters there, worse than what it cures.
fn card_words_kept(len: u64) -> bool {
    static ON: std::sync::OnceLock<u8> = std::sync::OnceLock::new();
    match *ON.get_or_init(|| match std::env::var("VICTORY_CARD_WORDS_KEPT").as_deref().map(str::trim) {
        Ok("1") => 1,
        Ok("2") => 2,
        _ => 0,
    }) {
        1 => len < WORDS_KEPT_LARGEST,
        2 => true,
        _ => false,
    }
}

/// The size from which a copy is left out by `VICTORY_CARD_WORDS_KEPT=1`.
const WORDS_KEPT_LARGEST: u64 = 128 << 20;

/// Copies marked by [`Shadow::keep_card_words`] since the start; and since
/// the last frame-rate line, of the pages taken into them: bytes compared,
/// bytes to go up, and parts the title wrote with no dword changed, sent
/// whole ([`resent_whole`]).
pub(crate) static WORDS_KEPT: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

/// Of a copy marked by [`Shadow::keep_card_words`]: a part the title wrote
/// (a kernel page of 4 KiB, or more where the kernel does not say which:
/// views guarded by the layer) in which no dword differs from the CPU's
/// side is the title writing back
/// the values it had, a reset (a count put back to 0 that a shader counts
/// up on the card). Such a part goes up whole, as without the mark: the
/// reset reaches the card, and the shader's words beside it are lost there
/// as before. Parts with a dword changed go by their dwords alone. Only of
/// a part taken before and written since (`known`): one never taken (as
/// the first and last pages of a copy that begins or ends inside a page
/// stay at every refresh) is not known to be written at all, and sent
/// whole it would put title memory over the card's words at every refresh.
/// Of a run to take into a copy: never held by the copy; held, and written
/// since as far as whole 64 KiB pages tell (memory the layer guards itself,
/// or pages the kernel's journal noted whole); or held, and written since in
/// the 4 KiB parts the kernel named, which the run is cut to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Taken {
    Never,
    Pages,
    Parts,
    /// Held before, but this asking's answer of what was written is not to be trusted for
    /// resets (a marked copy's page back for the first time, [`Shadow::kept_at`]): compared by dwords, no
    /// part sent whole for being written with what it held.
    Compared,
}

impl Taken {
    fn known(self) -> bool {
        self != Taken::Never
    }

    /// The unit a reset is decided over ([`resent_whole`]): a written part
    /// with no dword changed goes up whole. Only where the kernel named the
    /// parts written is that a 4 KiB part; elsewhere the parts of a page
    /// not written read as unchanged too, and the page decides.
    fn reset_unit(self) -> usize {
        if self == Taken::Parts { KERNEL_PAGE } else { PAGE }
    }
}

fn resent_whole(words_kept: bool, whole: bool, known: bool, changed: usize) -> bool {
    words_kept && !whole && known && changed == 0
}

/// Whether a page taken into a copy in the card's memory goes up whole: one
/// never taken before, of a copy no shader's write was declared for, that is
/// not marked to keep the card's words (its two sides began as zeros alike,
/// and what a shader wrote there since is on the card alone).
fn goes_whole(known: bool, declared: bool, words_kept: bool) -> bool {
    !known && !declared && !words_kept
}

/// Whether a title buffer in write-combined memory gets one copy, in card
/// memory the CPU maps (`D3D12_HEAP_TYPE_GPU_UPLOAD`: a resizable BAR, a
/// 12 GB RTX card can have a 16 GiB one) instead of two sides
/// (`VICTORY_WC_BAR=1`; off by default: an experiment).
///
/// Refreshes write title memory into the mapping through the bus (as they
/// write a CPU's side now); shaders read and write the card's memory; there
/// is no CPU's side, no send of what changed (a copy on the card before each
/// submission), no hashes and no compare, and what shaders write stays
/// there as with [`wc_no_back`], whose risks it takes: the CPU reading the
/// mapping would cross the bus a few bytes at a time, so nothing of ours
/// reads it for shader writes. A refresh writes whole pages, so a page the
/// title writes takes back what shaders wrote in it.
///
/// What it costs: the same card memory as the card's side of a copy with
/// two sides, counted with them ([`card_limits`]) and made only while a
/// fifth of the budget is free; the PC's memory of the CPU's side is saved.
/// Copies already made, or turned down for room, keep their two sides or
/// stay in the PC's memory.
fn wc_bar() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_WC_BAR").is_some_and(|v| v == "1"))
}

/// The fewest bytes of a title buffer that [`wc_bar`] maps on the card
/// (`VICTORY_WC_BAR_MIN_KB`; 0 unless given: every size, as before).
///
/// What shaders write in such a copy stays on the card: the title never
/// reads it back, and a refresh writes whole pages from title memory over
/// it. [`wc_no_back`] with no minimum gave near-black heavy scenes (small
/// results the title reads back, such as exposure, came back stale), with
/// 1,024 KB a clean picture ([`wc_no_back_min`]); `WC_BAR` had no minimum
/// (one run, 2026-11-28: flicker, texture faults, broken faces). A
/// clean picture with the same minimum says that was the cause, not the
/// order of fences (title fences are set only once the host's work before
/// them has landed: `crate::host::late_signal`).
fn wc_bar_min() -> u64 {
    static MIN: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *MIN.get_or_init(|| std::env::var("VICTORY_WC_BAR_MIN_KB").ok().and_then(|v| v.trim().parse::<u64>().ok()).unwrap_or(0) << 10)
}

/// A buffer of `size` bytes in card memory the CPU maps, for [`wc_bar`],
/// counted with the card sides of copies ([`card_limits`]).
fn wc_mapped_for(size: u64) -> Option<(ID3D12Resource, *mut u8)> {
    let (_, most) = card_limits();
    if size >= 1 << 30 {
        return None;
    }
    let host = host()?;
    if let Some([budget, used, ..]) = host.video_memory()
        && used + size > budget / 10 * 8
    {
        return None;
    }
    if CARD_BYTES[0].fetch_add(size, Ordering::Relaxed) + size > most {
        CARD_BYTES[0].fetch_sub(size, Ordering::Relaxed);
        return None;
    }
    let made = host.mapped_card_buffer(size, true);
    if made.is_none() {
        CARD_BYTES[0].fetch_sub(size, Ordering::Relaxed);
    }
    made
}

/// Whether a refresh of a copy in the card's memory takes, and sends up,
/// the dwords that title memory changed and no others
/// (`VICTORY_SEND_CHANGED=1`; off: the 64 KiB pages written since it last
/// took them, whole). Off since run tile1-0: the room lost its indirect light
/// and geometry exploded; run bis1-0, the same but for this, was right.
///
/// A page that counts as written is mostly not the title's doing, or not all
/// of it: a word the title wrote, and around it what shaders wrote and the
/// title never touched; or only what the relay put into title memory, which
/// the card and the CPU's side hold already ([`Shadow::card_merge_relay`]).
/// Sent up whole, such a page goes over whatever the card holds there that
/// did not come back yet, or never will (a write through a view nobody
/// declared): what stood on the card, newer, was gone.
///
/// What it rests on: the CPU's side is what the card's side was last known
/// to hold, for every range no shader may be writing (no refresh touches
/// the others). So a dword goes up only if title memory holds another value
/// of it than the CPU's side, which then holds it too; title memory is read
/// once, what is compared is what is stored and sent. Dwords, not bytes:
/// no shader writes less, and the title's bytes beside a changed one in its
/// dword are those the CPU's side holds.
///
/// A page never taken goes up whole as long as no shader's write was ever
/// declared for the copy. After that it is compared as any other: the CPU's
/// side and the card's began as zeros, both.
///
/// What it cannot know: that the title wrote a value over the same value.
/// Where a shader wrote in between, through a view nobody declared, the
/// shader's stays.
fn send_changed() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        #[cfg(feature = "diagnostics")]
        if crate::copystat::mode() != 0 {
            return false;
        }
        std::env::var_os("VICTORY_SEND_CHANGED").is_some_and(|v| v != "0")
    })
}

/// Since the last frame-rate line, of pages taken into copies in the
/// card's memory ([`send_changed`]): bytes compared, those of pages that
/// held the same, bytes to go up, and the runs they are.
static SEND: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

/// [`SEND`], taken.
#[cfg(feature = "diagnostics")]
pub(crate) fn send_stats() -> [u64; 4] {
    [0, 1, 2, 3].map(|i| SEND[i].swap(0, Ordering::Relaxed))
}

/// Whether what shaders wrote goes into title memory run by run
/// ([`put_changed`]; on by default, `VICTORY_EXACT_BACK=0` writes the whole
/// stretch from the first changed byte to the last, as before).
pub(crate) fn exact_back() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_EXACT_BACK").is_none_or(|v| v != "0"))
}

/// Since the last frame-rate line: pieces put back by [`put_changed`], the
/// writes they took, the bytes written, and the pieces whose runs were
/// joined over bytes that had not changed.
pub(crate) static PUT: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

/// The dwords (of title memory from `at` on) where `merged` differs from
/// `title`, as (offset, bytes) in order, joined where at most `gap` bytes
/// lie between.
fn dword_runs(at: usize, title: &[u8], merged: &[u8], gap: usize) -> Vec<(usize, usize)> {
    let mut runs: Vec<(usize, usize)> = Vec::new();
    for (from, n) in changed_runs(merged, title) {
        // Shaders write dwords: the whole of each.
        let lo = ((at + from) & !3).max(at) - at;
        let hi = ((at + from + n + 3) & !3).min(at + title.len()) - at;
        match runs.last_mut() {
            Some((a, len)) if lo <= *a + *len + gap => *len = (*len).max(hi - *a),
            _ => runs.push((lo, hi - lo)),
        }
    }
    runs
}

/// [`dword_runs`] with no gap, the fast way where it can be: a frame compares
/// 12 MB this way and finds 80,000 runs.
fn word_runs(at: usize, title: &[u8], held: &[u8]) -> Vec<(usize, usize)> {
    let mut runs = Vec::new();
    word_runs_into(at, title, held, &mut runs);
    runs
}

/// Like [`word_runs`], reusing `runs` across pages.
fn word_runs_into(at: usize, title: &[u8], held: &[u8], runs: &mut Vec<(usize, usize)>) {
    runs.clear();
    #[cfg(target_arch = "x86_64")]
    if at.is_multiple_of(4) && title.len().is_multiple_of(4) && title.len() == held.len() && std::arch::is_x86_feature_detected!("avx2") {
        // SAFETY: the processor has AVX2, and the lengths are the same.
        unsafe { word_runs_avx2_into(title, held, runs) };
        return;
    }
    *runs = dword_runs(at, title, held, 0);
}

/// # Safety
/// AVX2, and two slices of one length, whole words.
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn word_runs_avx2_into(title: &[u8], held: &[u8], runs: &mut Vec<(usize, usize)>) {
    use std::arch::x86_64::*;
    runs.clear();
    let mut push = |from: usize, len: usize| match runs.last_mut() {
        Some((a, n)) if *a + *n == from => *n += len,
        _ => {
            if runs.is_empty() && runs.capacity() < 128 {
                runs.reserve(128);
            }
            runs.push((from, len));
        }
    };
    let n = title.len();
    let mut i = 0;
    while i + 256 <= n {
        let mut differ = 0u64;
        for k in 0..8 {
            // SAFETY: inside both slices (`i + 256 <= n`).
            let same = unsafe {
                _mm256_cmpeq_epi32(
                    _mm256_loadu_si256(title.as_ptr().add(i + 32 * k).cast()),
                    _mm256_loadu_si256(held.as_ptr().add(i + 32 * k).cast()),
                )
            };
            differ |= u64::from(!_mm256_movemask_ps(_mm256_castsi256_ps(same)) as u8) << (8 * k);
        }
        while differ != 0 {
            let first = differ.trailing_zeros();
            let count = (differ >> first).trailing_ones();
            push(i + 4 * first as usize, 4 * count as usize);
            if first + count >= 64 {
                break;
            }
            differ &= u64::MAX << (first + count);
        }
        i += 256;
    }
    while i + 4 <= n {
        if title[i..i + 4] != held[i..i + 4] {
            push(i, 4);
        }
        i += 4;
    }
}

/// Whether the pages of [`Shadow::merge_under_writes`] are compared on several
/// threads (`VICTORY_UNDER_WIDE=0`: on the submitting one).
fn under_wide() -> bool {
    crate::toggled!("VICTORY_UNDER_WIDE")
}

/// What shaders wrote goes into title memory from `at` on: `title` is what
/// was read there, `merged` the same with their bytes put in. Only the
/// dwords that differ are written. The whole stretch from the first changed
/// byte to the last was: between the read and the write the title's own
/// threads, or data streamed in, may have written the bytes between (a heap
/// holds what shaders write beside what the CPU does), and those writes were
/// undone. Beside running title threads (the relay) that is a piece of
/// memory going back in time now and then: runs pool1, blame1 and seriess2
/// ended in the title decoding garbage.
///
/// shortcut: a piece with very many runs has them joined over small gaps,
/// where the old race is left.
fn put_changed(at: usize, title: &[u8], merged: &[u8]) -> usize {
    crate::watch::landing(at, title.len());
    if !exact_back() {
        crate::host::write_mapped(at as *mut u8, merged.as_ptr(), merged.len());
        return merged.len();
    }
    if crate::safecopy::on() {
        PUT[0].fetch_add(1, Ordering::Relaxed);
        PUT[2].fetch_add(merged.len() as u64, Ordering::Relaxed);
        let since = crate::watch::changes();
        // SAFETY: title memory; a page of it that is not there fails the
        // put, and the rest is put page by page.
        if unsafe { crate::safecopy::put_changed(at as *mut u8, title, merged) } {
            return merged.len();
        }
        let mut from = 0;
        while from < merged.len() {
            let n = (4096 - (at + from) % 4096).min(merged.len() - from);
            let (was, now) = (&title[from..from + n], &merged[from..from + n]);
            // SAFETY: as above.
            let put = || unsafe { crate::safecopy::put_changed((at + from) as *mut u8, was, now) };
            // A page that is away only while the runtime changes a mapping
            // beside it gets its bytes when that is done.
            if !put() && !crate::watch::again_after_change(since, put) {
                crate::watch::lost("what shaders wrote", at + from, n);
            }
            from += n;
        }
        return merged.len();
    }
    let mut runs = word_runs(at, title, merged);
    if runs.len() > 64 {
        runs = dword_runs(at, title, merged, 32);
        PUT[3].fetch_add(1, Ordering::Relaxed);
    }
    let mut written = 0;
    for &(from, n) in &runs {
        crate::host::write_mapped((at + from) as *mut u8, merged[from..].as_ptr(), n);
        written += n;
    }
    PUT[0].fetch_add(1, Ordering::Relaxed);
    PUT[1].fetch_add(runs.len() as u64, Ordering::Relaxed);
    PUT[2].fetch_add(written as u64, Ordering::Relaxed);
    written
}

/// For `crate::land`'s measurement: a piece as [`Shadow::card_merge_relay`]
/// lands it without `VICTORY_LAND`: `n` bytes at `now`, `held` what the CPU's
/// side held, both the caller's alone.
#[cfg(test)]
pub(crate) fn land_as_before(start: usize, now: usize, held: usize, n: usize, title: &mut Vec<u8>) {
    // SAFETY: the caller's.
    let (gpu, held) = unsafe { (std::slice::from_raw_parts(now as *const u8, n), std::slice::from_raw_parts_mut(held as *mut u8, n)) };
    let Some(first) = first_difference(gpu, held) else {
        return;
    };
    let last = last_difference(gpu, held).unwrap_or(first);
    let n = last + 1 - first;
    title.clear();
    title.resize(n, 0);
    assert!(crate::host::read_into((start + first) as *const u8, title));
    let was = title.clone();
    if merge_piece(&gpu[first..=last], &mut held[first..=last], title) {
        put_changed(start + first, &was, title);
    }
}

#[cfg(test)]
mod merge_tests {
    use super::{PIECE, back_piece, changed_runs, dword_runs, put_changed, word_runs};

    /// A piece put back takes the GPU's bytes where the copy changed and
    /// the title's everywhere else, reads and writes title memory only from
    /// the first change to the last, and its scratch holds that stretch and
    /// no more: not the 64 KiB per range it once was.
    #[test]
    fn a_piece_put_back_reads_only_its_stretch() {
        let old: Vec<u8> = (0..PIECE).map(|i| (i * 7 + i / 251) as u8).collect();
        // The title wrote 7 and 40,000 since the snapshot; the GPU wrote 5,
        // 9 and 40,000 (the GPU's byte wins where both wrote).
        let mut title_memory = old.clone();
        title_memory[7] ^= 0x11;
        title_memory[40_000] ^= 0x22;
        let mut host = old.clone();
        for at in [5, 9] {
            host[at] ^= 0x33;
        }
        let gpu = host.clone();
        let mut scratch = Vec::new();
        let (mut mask, mut runs) = (Vec::new(), Vec::new());
        let mut asked = None;
        let read = |first: usize, into: &mut [u8]| {
            asked = Some((first, into.len()));
            into.copy_from_slice(&title_memory[first..first + into.len()]);
            true
        };
        assert_eq!(back_piece(&mut host, &old, &mut scratch, &mut mask, &mut runs, read), Some((5, 5)));
        assert_eq!(asked, Some((5, 5)));
        let mut wanted = title_memory[5..10].to_vec();
        wanted[0] = gpu[5];
        wanted[4] = gpu[9];
        assert_eq!(scratch, wanted);
        assert_eq!(host[5..10], wanted);
        // Only the GPU's two bytes are written back (upstream #2009).
        assert_eq!(runs, [(0, 1), (4, 1)]);
        // The copy outside the stretch is left as it was.
        assert!(host[..5] == gpu[..5] && host[10..] == gpu[10..]);
        assert!(scratch.capacity() < PIECE / 2, "scratch of {} bytes for a stretch of 5", scratch.capacity());

        // Nothing differs: title memory is not read.
        let mut same = old.clone();
        assert_eq!(back_piece(&mut same, &old, &mut scratch, &mut mask, &mut runs, |_, _| unreachable!()), None);
        // Title memory not there: nothing to write, the copy unchanged.
        let mut host = gpu.clone();
        assert_eq!(back_piece(&mut host, &old, &mut scratch, &mut mask, &mut runs, |_, _| false), None);
        assert!(host == gpu);
        // The GPU wrote what the title holds already: nothing to write.
        let mut title_memory = old.clone();
        title_memory[5] = gpu[5];
        title_memory[9] = gpu[9];
        let mut host = gpu.clone();
        let read = |first: usize, into: &mut [u8]| {
            into.copy_from_slice(&title_memory[first..first + into.len()]);
            true
        };
        assert_eq!(back_piece(&mut host, &old, &mut scratch, &mut mask, &mut runs, read), None);
        // A whole piece changed: the scratch grows to it.
        let mut host: Vec<u8> = old.iter().map(|b| !b).collect();
        assert_eq!(back_piece(&mut host, &old, &mut scratch, &mut mask, &mut runs, |_, into| into.len() == PIECE), Some((0, PIECE)));
        assert_eq!(scratch.len(), PIECE);
    }

    /// A byte the shader and the title both changed while the GPU ran keeps
    /// the title's (the shader computed it from the copy's older data); a
    /// byte only the shader changed goes back, and only such bytes are in
    /// the runs to write (PalmVIDev e0b70476, upstream #2009).
    #[test]
    fn a_byte_both_changed_keeps_the_titles_and_only_gpu_bytes_are_written() {
        let old = vec![1u8, 2, 3, 4, 5, 6];
        let mut host = old.clone();
        host[1] = 20; // the GPU alone
        host[3] = 40; // both
        host[4] = 50; // the GPU alone
        let mut title_memory = old.clone();
        title_memory[3] = 44;
        title_memory[5] = 66; // the title alone
        let (mut scratch, mut mask, mut runs) = (Vec::new(), Vec::new(), Vec::new());
        let read = |first: usize, into: &mut [u8]| {
            into.copy_from_slice(&title_memory[first..first + into.len()]);
            true
        };
        assert_eq!(back_piece(&mut host, &old, &mut scratch, &mut mask, &mut runs, read), Some((1, 4)));
        assert_eq!(scratch, [20, 3, 44, 50], "the title's byte where both changed");
        assert_eq!(host[1..5], [20, 3, 44, 50], "the copy takes the result");
        assert_eq!(runs, [(0, 1), (3, 1)], "the GPU's bytes only");
    }


    /// What shaders wrote reaches a page that is away only while the runtime
    /// changes a mapping; a page that stays away loses it, and nothing else.
    #[test]
    fn a_put_waits_for_a_change_of_mapping() {
        use windows_sys::Win32::System::Memory::{
            MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_NOACCESS, PAGE_READWRITE, VirtualAlloc, VirtualFree,
        };
        // SAFETY: a reservation of ours, nothing of it committed.
        let at = unsafe { VirtualAlloc(std::ptr::null(), 1 << 16, MEM_RESERVE, PAGE_NOACCESS) } as usize;
        assert_ne!(at, 0);
        put_changed(at, &[0; 64], &[3; 64]);
        let (began, wait) = std::sync::mpsc::channel();
        let change = std::thread::spawn(move || {
            let _changing = crate::watch::title_memory_remapping();
            began.send(()).unwrap();
            std::thread::sleep(std::time::Duration::from_millis(50));
            // SAFETY: the reservation's first page.
            assert!(!unsafe { VirtualAlloc(at as _, 4096, MEM_COMMIT, PAGE_READWRITE) }.is_null());
        });
        wait.recv().unwrap();
        put_changed(at, &[0; 64], &[1; 64]);
        change.join().unwrap();
        // SAFETY: committed by now.
        assert_eq!(unsafe { std::slice::from_raw_parts(at as *const u8, 64) }, [1; 64]);
        // SAFETY: our reservation.
        unsafe { VirtualFree(at as _, 0, MEM_RELEASE) };
    }

    /// Whole dwords around every changed byte and no other, whatever the
    /// alignment; small gaps joined only when asked.
    #[test]
    fn dword_runs_hold_the_dwords_that_changed() {
        let title: Vec<u8> = (0..200u32).map(|i| (i * 7 + 3) as u8).collect();
        for at in [0x1000usize, 0x1001, 0x1002, 0x1003] {
            for changes in [vec![0], vec![199], vec![5, 6], vec![8, 12, 40, 41, 43, 120]] {
                let mut merged = title.clone();
                for &c in &changes {
                    merged[c] ^= 0x55;
                }
                let runs = dword_runs(at, &title, &merged, 0);
                let held: Vec<usize> = runs.iter().flat_map(|&(a, n)| a..a + n).collect();
                let mut expect: Vec<usize> = (0..200).filter(|i| changes.iter().any(|c| (at + c) / 4 == (at + i) / 4)).collect();
                expect.dedup();
                assert_eq!(held, expect, "{at:#x} {changes:?}");
                let joined = dword_runs(at, &title, &merged, 32);
                assert!(joined.len() <= runs.len());
                assert!(runs.iter().all(|r| joined.iter().any(|j| j.0 <= r.0 && r.0 + r.1 <= j.0 + j.1)));
            }
        }
        assert!(dword_runs(0, &title, &title, 0).is_empty());
    }

    /// The runs hold exactly the bytes that differ: putting them into the
    /// old bytes gives the new ones, and no run holds an equal byte.
    /// What looking at a page that did not change costs, against the look
    /// eight bytes at a time that it was (a frame has some 250 of them, on
    /// the submitting thread). Run with `--ignored --nocapture`.
    #[test]
    #[ignore]
    fn runs_of_equal_pages() {
        let (a, b) = (vec![7u8; 64 << 10], vec![7u8; 64 << 10]);
        let eights = || {
            let (now, was) = (std::hint::black_box(&a), std::hint::black_box(&b));
            let mut i = 0;
            while i + 8 <= now.len() && now[i..i + 8] == was[i..i + 8] {
                i += 8;
            }
            std::hint::black_box(i);
        };
        let best = |f: &dyn Fn()| {
            (0..500)
                .map(|_| {
                    let t = std::time::Instant::now();
                    f();
                    t.elapsed().as_secs_f64() * 1e6
                })
                .fold(f64::MAX, f64::min)
        };
        let runs = || drop(std::hint::black_box(changed_runs(std::hint::black_box(&a), std::hint::black_box(&b))));
        println!("64 KiB that are the same: {:.1} us by eights, {:.1} us now", best(&eights), best(&runs));
    }

    #[test]
    fn word_runs_are_the_dword_runs() {
        let mut seed = 7u32;
        let mut random = move || {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            seed >> 8
        };
        for round in 0..200 {
            let n = 4 * (random() as usize % 400);
            let was: Vec<u8> = (0..n).map(|_| random() as u8).collect();
            let mut now = was.clone();
            for _ in 0..random() % 200 {
                if n == 0 {
                    break;
                }
                let at = random() as usize % n;
                let len = (random() as usize % 24).min(n - at);
                for b in &mut now[at..at + len] {
                    *b = random() as u8;
                }
            }
            assert_eq!(word_runs(0x1000, &now, &was), dword_runs(0x1000, &now, &was, 0), "round {round}");
        }
    }

    #[test]
    fn changed_runs_are_exactly_the_bytes_that_differ() {
        let was: Vec<u8> = (0..300u32).map(|i| (i * 13 + 5) as u8).collect();
        for changes in [vec![], vec![0], vec![299], vec![7, 8, 9], vec![7, 9], vec![15, 16, 17, 23, 24, 64, 65, 66, 67, 68, 69, 70, 71, 72, 298, 299]] {
            let mut now = was.clone();
            for &at in &changes {
                now[at] ^= 0x41;
            }
            let runs = changed_runs(&now, &was);
            let mut put = was.clone();
            let mut held = Vec::new();
            for &(at, n) in &runs {
                assert!(n > 0);
                put[at..at + n].copy_from_slice(&now[at..at + n]);
                held.extend(at..at + n);
            }
            assert_eq!(put, now, "{changes:?}");
            assert_eq!(held, changes, "{changes:?}");
            // Runs do not touch: two that did would be one.
            assert!(runs.windows(2).all(|w| w[0].0 + w[0].1 < w[1].0), "{changes:?}");
        }
        assert!(changed_runs(&[], &[]).is_empty());
    }
}

/// Host copies alive (also those only a list, a descriptor pass or a
/// snapshot still holds) and the bytes of title memory they copy.
static LIVE: [std::sync::atomic::AtomicU64; 2] = [const { std::sync::atomic::AtomicU64::new(0) }; 2];

// Active during the independent decommit or allocation-aware native trial;
// detached list/slot references remain visible after leaving the table.
static STAGE65_LIVE_SHADOWS:Mutex<BTreeMap<(u64,u64),usize>>=Mutex::new(BTreeMap::new());
fn stage65_track_shadow(a:u64,n:u64)->bool{
    crate::lifecycle64::decommit_on() || (crate::wc65::resolver_on() && crate::lifecycle64::wc_intersects(a as usize,n as usize))
}
fn stage65_shadow_born(a:u64,n:u64){if stage65_track_shadow(a,n){
    let mut m=STAGE65_LIVE_SHADOWS.lock().unwrap_or_else(|e|e.into_inner());*m.entry((a,n)).or_default()+=1;
}}
fn stage65_shadow_gone(a:u64,n:u64){if stage65_track_shadow(a,n){
    let mut m=STAGE65_LIVE_SHADOWS.lock().unwrap_or_else(|e|e.into_inner());
    if let Some(count)=m.get_mut(&(a,n)){*count-=1;if *count==0{m.remove(&(a,n));}}
}}
impl Drop for Shadow {
    fn drop(&mut self) {
        stage65_shadow_gone(self.start,self.len);
        if self.native65 {
            CARD_BYTES[0].fetch_sub(self.len.next_multiple_of(1<<16),Ordering::Relaxed);
            LIVE[0].fetch_sub(1,Ordering::Relaxed);LIVE[1].fetch_sub(self.len,Ordering::Relaxed);
            crate::wc65::dropped(self.len);return;
        }
        if self.fed_bias.is_some() {
            if self.fed_root {
                CARD_BYTES[0].fetch_sub(self.len,Ordering::Relaxed);
                LIVE[0].fetch_sub(1,Ordering::Relaxed); LIVE[1].fetch_sub(self.len,Ordering::Relaxed);
            }
            return;
        }
        if self.place.is_some() {
            // Never counted with the copies (`Shadow::placed`).
            crate::inplace::gone(self.window, self.len);
            return;
        }
        LIVE[0].fetch_sub(1, Ordering::Relaxed);
        LIVE[1].fetch_sub(self.len, Ordering::Relaxed);
        if self.kept.get_mut().unwrap_or_else(|e| e.into_inner()).1 {
            KEPT_BYTES.fetch_sub(self.len, Ordering::Relaxed);
        }
        // (A tiled window counts its tiles, not its length.)
        let mut tiled_window = false;
        if let Some(tiled) = self.tiled.take() {
            tiled_window = true;
            // Retain the physical tiles until the mapping queue confirms
            // the unmap itself. A pending map can hold a resource even if
            // no descriptor does, so never rely on its COM refcount.
            let at = tiled_at(tiled.kind);
            let mapped = tiled.kind == crate::tilepool::Kind::Mapped;
            TILED[at][0].fetch_sub(1, Ordering::Relaxed);
            TILED[at][1].fetch_sub(self.len, Ordering::Relaxed);
            for (page, tile) in tiled.tiles.into_inner().unwrap_or_else(|e| e.into_inner()).into_iter().enumerate() {
                let Some(tile) = tile else {
                    continue;
                };
                TILED[at][2].fetch_sub(TILE as u64, Ordering::Relaxed);
                if mapped {
                    WINDOW_MAPPED_BYTES.fetch_sub(TILE as u64, Ordering::Relaxed);
                }
                crate::tilepool::queue_return(&self.buffer, page as u32, tile);
            }
            // What is still kept for it, if it goes while young.
            if let Some(reserve) = &tiled.reserve {
                reserve.give_back();
            }
        }
        let window = self.window;
        if self.mapped && window {
            // (A tiled window's tiles were taken off above.)
            if !tiled_window {
                WINDOW_MAPPED_BYTES.fetch_sub(self.len, Ordering::Relaxed);
            }
        } else if self.mapped {
            // A write-combined buffer's (`wc_bar`), counted with card sides.
            CARD_BYTES[0].fetch_sub(self.width(), Ordering::Relaxed);
        }
        if let Some(card) = &mut self.card {
            if window {
                if self.loose_local { LOOSE_LOCAL_BYTES.fetch_sub(card.size, Ordering::Relaxed); }
                if self.address_local { ADDRESS_LOCAL_BYTES.fetch_sub(card.size, Ordering::Relaxed); }
                WINDOW_CARD_BYTES.fetch_sub(card.size, Ordering::Relaxed);
            } else {
                CARD_BYTES[0].fetch_sub(card.size, Ordering::Relaxed);
            }
            if card.before.get_mut().is_some() {
                CARD_BYTES[1].fetch_sub(card_hash_bytes(card.size), Ordering::Relaxed);
            }
        }
    }
}

/// Whether a copy's snapshot is kept from one submission to the next and
/// only the pieces that changed in between are taken again
/// (`VICTORY_KEEP_SNAPSHOTS=1`; off by default).
///
/// A snapshot is the copy's bytes before a submission, to find what its
/// shaders wrote. Taken anew for every submission it is 1,050 MB of copying
/// a frame (72-86 ms in gameplay, runs 61 and 62) for buffers of which
/// 100 MB changed. Kept, a piece of it is taken again only after something
/// changed the copy there: a refresh from title memory ([`Shadow::copy`]),
/// shader writes found after a submission, or the bytes put back then
/// ([`Shadow::copy_back`]).
///
/// What it assumes, and why it is not on by default: that nothing else
/// writes a copy. A shader that writes a buffer through a view we did not
/// declare as written (we declare the unordered-access views of shaders
/// that can store) changes the copy unseen; with a fresh snapshot that
/// write is simply never put back, with a kept one it would be taken for a
/// write of a later submission and put back then, over whatever the title
/// wrote there since.
fn keeps() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_KEEP_SNAPSHOTS").is_some_and(|v| v == "1"))
}

/// Bytes of the snapshots kept, and the most that may be.
static KEPT_BYTES: AtomicU64 = AtomicU64::new(0);
/// `VICTORY_KEEP_SNAPSHOTS_MB`, 256 unless set (it was 768: run 80, with
/// kept snapshots beside copies in the card's memory, ran the PC out of
/// memory in 27 s; kept snapshots are the PC's memory, all of it resident).
fn kept_most() -> u64 {
    static MOST: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *MOST.get_or_init(|| {
        std::env::var("VICTORY_KEEP_SNAPSHOTS_MB").ok().and_then(|v| v.trim().parse::<u64>().ok()).unwrap_or(256) << 20
    })
}

/// The 64 KiB pieces, cut at multiples of 64 KiB of title memory, that
/// hold offsets `[from, to)` of a copy of memory from `start` on
/// (`from < to`); piece 0 holds offset 0.
fn pieces_of(start: usize, from: usize, to: usize) -> std::ops::Range<usize> {
    let first = start / PIECE;
    (start + from) / PIECE - first..(start + to - 1) / PIECE - first + 1
}

/// The offsets that piece `piece` holds of a copy of `len` bytes of memory
/// from `start` on.
fn piece_at(start: usize, len: usize, piece: usize) -> (usize, usize) {
    let first = start / PIECE;
    let lo = ((first + piece) * PIECE).saturating_sub(start);
    let hi = ((first + piece + 1) * PIECE - start).min(len);
    (lo, hi)
}

#[cfg(test)]
mod piece_tests {
    use super::{PIECE, piece_at, pieces_of};

    /// The pieces cover a copy without gaps, each cut where the compare
    /// cuts (at multiples of 64 KiB of title memory).
    #[test]
    fn pieces_cover_the_copy_as_the_compare_cuts_it() {
        for start in [0usize, 1, 4096, PIECE - 1, PIECE, PIECE + 77, 5 * PIECE + 12345] {
            for len in [1usize, 100, PIECE - 1, PIECE, PIECE + 1, 3 * PIECE + 500] {
                let count = pieces_of(start, 0, len).end;
                let mut at = 0;
                for piece in 0..count {
                    let (lo, hi) = piece_at(start, len, piece);
                    assert_eq!(lo, at, "{start} {len} {piece}");
                    // As `Shadow::differing` cuts: to the next multiple.
                    let n = (PIECE - (start + at) % PIECE).min(len - at);
                    assert_eq!(hi, at + n, "{start} {len} {piece}");
                    assert_eq!(pieces_of(start, lo, hi), piece..piece + 1);
                    assert_eq!(pieces_of(start, hi - 1, hi), piece..piece + 1);
                    at = hi;
                }
                assert_eq!(at, len, "{start} {len}");
                assert_eq!(pieces_of(start, 0, len), 0..count);
            }
        }
    }
}

/// The pages of `[a, e)` (title addresses, `a < e`) that a copy whose
/// first page is `base` must take from title memory before it holds the
/// title's bytes: those it never took (`copied` 0), whether or not the
/// title wrote them since tracking began, and those `written` (as
/// `crate::watch::writes` gives it, by page in order) shows written after
/// the copy took them. As [`Shadow::copy_stale`] decides it.
///
/// [`Shadow::stale_under_writes`] and [`Shadow::merge_under_writes`] looked
/// at `written` alone, so a page of a range shaders may be writing that the
/// copy never took, and the title had not written lately, was neither
/// merged nor a reason to settle; the refresh leaves such ranges alone, and
/// shaders read zeros there (fxceless/victory-fork#206: missing geometry
/// with `VICTORY_LATE_WAIT`/`VICTORY_RELAY`).
fn stale_pages_in(base: usize, copied: &[u64], a: usize, e: usize, written: &[(usize, u64)]) -> Vec<usize> {
    static MERGE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    if *MERGE.get_or_init(|| crate::switch::on("VICTORY_STALE_PAGE_MERGE")) {
        crate::hot_ranges::collect_stale_pages_merge(base, copied, a / PAGE, e.div_ceil(PAGE), written)
    } else {
        crate::hot_ranges::collect_stale_pages(base, copied, a / PAGE, e.div_ceil(PAGE), written)
    }
}

/// `runs` (from, to, whether the copy held it before), cut in those of pages
/// held before (`pages`: page number and asking, in order) to the parts of
/// each page that were written since (`parts`: a bit for each 4 KiB).
/// `runs` with what they hold of `pages` (in order) told as [`Taken::Compared`]: the known runs
/// cut at those pages' bounds.
fn compared_before(runs: Vec<(usize, usize, Taken)>, pages: &[usize]) -> Vec<(usize, usize, Taken)> {
    let mut out: Vec<(usize, usize, Taken)> = Vec::with_capacity(runs.len() + 2 * pages.len());
    let mut push = |a: usize, b: usize, kind: Taken| {
        if a >= b {
            return;
        }
        match out.last_mut() {
            Some((_, end, last)) if *end == a && *last == kind => *end = b,
            _ => out.push((a, b, kind)),
        }
    };
    for (from, to, taken) in runs {
        if !taken.known() {
            push(from, to, taken);
            continue;
        }
        let mut at = from;
        while at < to {
            let page = at / PAGE;
            let next = ((page + 1) * PAGE).min(to);
            let kind = if pages.binary_search(&page).is_ok() { Taken::Compared } else { taken };
            push(at, next, kind);
            at = next;
        }
    }
    out
}

fn by_parts(runs: Vec<(usize, usize, Taken)>, pages: &[(usize, u64)], parts: &[u16]) -> Vec<(usize, usize, Taken)> {
    const PART: usize = PAGE / 16;
    if parts.iter().all(|&p| p == u16::MAX) {
        return runs;
    }
    let mut out: Vec<(usize, usize, Taken)> = Vec::with_capacity(runs.len() + pages.len());
    let mut pages = pages.iter().zip(parts).peekable();
    for (from, to, taken) in runs {
        if !taken.known() {
            out.push((from, to, taken));
            continue;
        }
        while let Some((&(page, _), &parts)) = pages.next_if(|((page, _), _)| page * PAGE < to) {
            // A page the journal knows only whole stays whole, and decides
            // a reset as a page.
            let kind = if parts == u16::MAX { Taken::Pages } else { Taken::Parts };
            for k in (0..16).filter(|k| parts >> k & 1 != 0) {
                let (a, b) = ((page * PAGE + k * PART).max(from), (page * PAGE + (k + 1) * PART).min(to));
                if a >= b {
                    continue;
                }
                match out.last_mut() {
                    Some((_, end, last)) if *end == a && *last == kind => *end = b,
                    _ => out.push((a, b, kind)),
                }
            }
        }
    }
    out
}

#[cfg(test)]
mod landing_tests {
    use super::{KERNEL_PAGE, Shadow};

    /// A page that only a landing wrote is not sent up again; one the title
    /// wrote too is, and so is every page no landing was noted in.
    #[test]
    fn what_a_landing_wrote_is_not_sent_up_again() {
        const PAGES: usize = 6;
        let room = vec![7u8; (PAGES + 1) * KERNEL_PAGE];
        let title = room.as_ptr() as usize;
        let title = title.next_multiple_of(KERNEL_PAGE);
        let mut side = vec![7u8; PAGES * KERNEL_PAGE];
        let copy = Shadow::unbacked(title as u64, side.as_mut_ptr(), side.len() as u64, true);
        let write = |page: usize| {
            // SAFETY: in `room`.
            unsafe { ((title + page * KERNEL_PAGE + 9) as *mut u8).write_volatile(8) }
        };
        let page = |from: usize, to: usize| (title + from * KERNEL_PAGE, title + to * KERNEL_PAGE);
        copy.note_landing(KERNEL_PAGE, 4 * KERNEL_PAGE);
        // Page 2: the title's too.
        write(2);
        let (from, to) = page(0, 6);
        copy.take_landed(from, to);
        let mut dirty = copy.take_dirty();
        dirty.sort_unstable();
        let part = |a: usize, b: usize| (a * KERNEL_PAGE, b * KERNEL_PAGE);
        assert_eq!(super::joined(dirty), [part(0, 1), part(2, 3), part(4, 6)]);
        assert_eq!(side[2 * KERNEL_PAGE + 9], 8);
        // Looked at: from here on as any other.
        let (from, to) = page(1, 2);
        copy.take_landed(from, to);
        assert_eq!(copy.take_dirty(), [part(1, 2)]);
        // In part: looked at again when the rest is.
        copy.note_landing(3 * KERNEL_PAGE, 3 * KERNEL_PAGE + 1);
        let (from, to) = page(3, 4);
        copy.take_landed(from, from + 100);
        copy.take_landed(from, to);
        assert_eq!(copy.take_dirty(), []);
        drop(room);
    }
}

#[cfg(test)]
mod parts_tests {
    use super::{PAGE, Taken, by_parts};

    #[test]
    fn runs_are_cut_to_the_parts_written() {
        const P: usize = PAGE / 16;
        let at = |page: usize, part: usize| page * PAGE + part * P;
        // Pages 10 and 11 again (from the middle of 10's part 1 on), 12
        // never taken, 14 again.
        let runs = vec![
            (at(10, 1) + 100, at(12, 0), Taken::Pages),
            (at(12, 0), at(13, 0), Taken::Never),
            (at(14, 0), at(14, 9) + 7, Taken::Pages),
        ];
        let pages = [(10, 5), (11, 5), (14, 6)];
        assert_eq!(by_parts(runs.clone(), &pages, &[u16::MAX; 3]), runs);
        assert_eq!(
            by_parts(runs.clone(), &pages, &[0b1000_0000_0000_0011, 0b11, 0b10_0000_0000]),
            [
                (at(10, 1) + 100, at(10, 2), Taken::Parts),
                (at(10, 15), at(11, 2), Taken::Parts),
                (at(12, 0), at(13, 0), Taken::Never),
                (at(14, 9), at(14, 9) + 7, Taken::Parts),
            ]
        );
        // A page known only whole beside one with parts: it stays whole and
        // decides as a page.
        assert_eq!(
            by_parts(runs, &pages, &[u16::MAX, 0b11, u16::MAX]),
            [
                (at(10, 1) + 100, at(11, 0), Taken::Pages),
                (at(11, 0), at(11, 2), Taken::Parts),
                (at(12, 0), at(13, 0), Taken::Never),
                (at(14, 0), at(14, 9) + 7, Taken::Pages),
            ]
        );
    }
}

#[cfg(test)]
mod by_address_card_tests {
    use super::*;

    /// The card's bytes of copies by address count what is there: a copy
    /// refused at the limit or not made adds nothing, and one that goes
    /// gives its bytes back, so the limit is on what is alive, not on all
    /// that was ever placed.
    #[test]
    fn the_count_is_of_copies_alive() {
        let used = AtomicU64::new(0);
        let most = 100;
        assert_eq!(reserve_card(&used, 60, most, || Some(())), Some(()));
        assert_eq!(used.load(Ordering::Relaxed), 60);
        // Over the limit: refused, and not counted.
        assert_eq!(reserve_card(&used, 60, most, || Some(())), None);
        assert_eq!(used.load(Ordering::Relaxed), 60);
        // Within it, but no buffer made: not counted.
        assert_eq!(reserve_card(&used, 30, most, || None::<()>), None);
        assert_eq!(used.load(Ordering::Relaxed), 60);
        // The first copy goes (as `Shadow::drop` does): room again.
        used.fetch_sub(60, Ordering::Relaxed);
        assert_eq!(reserve_card(&used, 100, most, || Some(())), Some(()));
        assert_eq!(used.load(Ordering::Relaxed), 100);
    }
}

#[cfg(test)]
mod stale_tests {
    use super::*;

    /// A marked copy (CARD_WORDS_KEPT) of two parts the kernel named, one
    /// with a changed dword and one written with what it held: the second
    /// goes up whole, the first by its dword (`Taken::Parts`). Over the same
    /// bytes as one whole page (`Taken::Pages`, parts not known), the page
    /// has a changed dword and goes by it: the reset beside it does not go up.
    #[cfg(windows)]
    #[test]
    fn a_reset_in_a_kernel_part_goes_up_whole() {
        use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc};
        for kind in [Taken::Parts, Taken::Pages] {
            // SAFETY: plain allocations.
            let (region, data) = unsafe {
                (
                    VirtualAlloc(std::ptr::null(), 4 * PAGE, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE) as usize,
                    VirtualAlloc(std::ptr::null(), 4 * PAGE, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE).cast::<u8>(),
                )
            };
            let copy = Shadow::unbacked(region as u64, data, (4 * PAGE) as u64, true);
            copy.update(region, 4 * PAGE);
            copy.take_dirty();
            copy.mark_card_words_kept();
            // SAFETY (all): the test's own memory.
            unsafe {
                ((region + 2 * PAGE + 136) as *mut u32).write_volatile(9);
                ((region + 2 * PAGE + KERNEL_PAGE + 8) as *mut u32).write_volatile(0);
            }
            let to = if kind == Taken::Parts { region + 2 * PAGE + 2 * KERNEL_PAGE } else { region + 3 * PAGE };
            copy.take(region + 2 * PAGE, to, kind);
            let sent = copy.take_dirty();
            let covers = |a: usize, b: usize| sent.iter().any(|&(x, y)| x <= a && b <= y);
            assert!(covers(2 * PAGE + 136, 2 * PAGE + 140), "{kind:?}: the changed dword ({sent:?})");
            assert!(!covers(2 * PAGE, 2 * PAGE + KERNEL_PAGE), "{kind:?}: not its part whole ({sent:?})");
            let reset = covers(2 * PAGE + KERNEL_PAGE, 2 * PAGE + 2 * KERNEL_PAGE);
            assert_eq!(reset, kind == Taken::Parts, "{kind:?}: the reset's part whole only where the kernel named it ({sent:?})");
            drop(copy);
            // SAFETY: our own allocations, nothing refers to them now.
            unsafe {
                windows_sys::Win32::System::Memory::VirtualFree(region as *mut _, 0, windows_sys::Win32::System::Memory::MEM_RELEASE);
                windows_sys::Win32::System::Memory::VirtualFree(data.cast(), 0, windows_sys::Win32::System::Memory::MEM_RELEASE);
            }
        }
    }

    /// A marked copy's first asking after it was marked may name every page written (the
    /// guard's first answer after the kernel's watch): its pages go up by the dwords that
    /// changed, not whole for being "written" with what they held, which put the title's bytes
    /// over what shaders wrote on the card (fix/kept-first-answer). The next asking's resets go
    /// up whole again.
    #[cfg(windows)]
    #[test]
    fn a_marked_copys_first_asking_sends_no_page_whole() {
        let _one = crate::watch::test_books::one_at_a_time();
        use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc};
        const MEM_WRITE_WATCH: u32 = 0x20_0000;
        // SAFETY: plain allocations.
        let (region, data) = unsafe {
            (
                VirtualAlloc(std::ptr::null(), 4 * PAGE, MEM_RESERVE | MEM_COMMIT | MEM_WRITE_WATCH, PAGE_READWRITE) as usize,
                VirtualAlloc(std::ptr::null(), 4 * PAGE, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE).cast::<u8>(),
            )
        };
        let copy = Shadow::unbacked(region as u64, data, (4 * PAGE) as u64, true);
        copy.update(region, 4 * PAGE);
        copy.take_dirty();
        copy.mark_card_words_kept();
        // SAFETY: the test's own memory.
        unsafe { ((region + 2 * PAGE + 136) as *mut u32).write_volatile(9) };
        copy.update(region, 4 * PAGE);
        let sent = copy.take_dirty();
        let covers = |a: usize, b: usize| sent.iter().any(|&(x, y)| x <= a && b <= y);
        assert!(covers(2 * PAGE + 136, 2 * PAGE + 140), "the changed dword ({sent:?})");
        for page in [0, 1, 3] {
            assert!(!covers(page * PAGE, page * PAGE + 4), "page {page} unchanged: nothing of it ({sent:?})");
        }
        assert!(!covers(2 * PAGE, 2 * PAGE + KERNEL_PAGE), "not the changed page's part whole ({sent:?})");
    }

    /// The same per page: two ranges of one marked copy refreshed at different askings each go
    /// up by their changed dwords the first time, none of their unchanged pages whole.
    #[cfg(windows)]
    #[test]
    fn ranges_of_a_marked_copy_asked_apart_send_no_page_whole() {
        let _one = crate::watch::test_books::one_at_a_time();
        use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc};
        const MEM_WRITE_WATCH: u32 = 0x20_0000;
        // SAFETY: plain allocations.
        let (region, data) = unsafe {
            (
                VirtualAlloc(std::ptr::null(), 4 * PAGE, MEM_RESERVE | MEM_COMMIT | MEM_WRITE_WATCH, PAGE_READWRITE) as usize,
                VirtualAlloc(std::ptr::null(), 4 * PAGE, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE).cast::<u8>(),
            )
        };
        let copy = Shadow::unbacked(region as u64, data, (4 * PAGE) as u64, true);
        copy.update(region, 4 * PAGE);
        copy.take_dirty();
        copy.mark_card_words_kept();
        let check = |sent: &[(usize, usize)], changed: usize, unchanged: usize, what: &str| {
            let covers = |a: usize, b: usize| sent.iter().any(|&(x, y)| x <= a && b <= y);
            assert!(covers(changed, changed + 4), "{what}: the changed dword ({sent:?})");
            assert!(!covers(unchanged, unchanged + 4), "{what}: nothing of the unchanged page ({sent:?})");
        };
        // SAFETY (both): the test's own memory.
        unsafe { ((region + 136) as *mut u32).write_volatile(9) };
        copy.update(region, 2 * PAGE);
        check(&copy.take_dirty(), 136, PAGE, "the first range");
        unsafe { ((region + 3 * PAGE + 64) as *mut u32).write_volatile(7) };
        copy.update(region + 2 * PAGE, 2 * PAGE);
        check(&copy.take_dirty(), 3 * PAGE + 64, 2 * PAGE, "the second range, a later asking");
    }

    #[test]
    fn pages_taken_before_marking_are_compared() {
        let at = |page: usize| page * PAGE;
        let runs = vec![(at(4), at(8), Taken::Pages), (at(8), at(9), Taken::Never), (at(9), at(10), Taken::Parts)];
        assert_eq!(
            compared_before(runs, &[5, 6, 9]),
            [
                (at(4), at(5), Taken::Pages),
                (at(5), at(7), Taken::Compared),
                (at(7), at(8), Taken::Pages),
                (at(8), at(9), Taken::Never),
                (at(9), at(10), Taken::Compared),
            ]
        );
    }

    #[test]
    fn pages_never_taken_are_stale_written_or_not() {
        let base = 0x100;
        let copied = [5, 0, 5, 5];
        let at = |page: usize| page * PAGE;
        // Page 0x101 was never taken; page 0x102 was written after it was
        // taken, page 0x103 before.
        let written = [(0x102, 6), (0x103, 4)];
        assert_eq!(stale_pages_in(base, &copied, at(0x100), at(0x104), &written), [0x101, 0x102]);
        // Part of a page counts as the page; pages outside the copy do not.
        assert_eq!(stale_pages_in(base, &copied, at(0x101) + 8, at(0x101) + 16, &[]), [0x101]);
        assert!(stale_pages_in(base, &copied, at(0x104), at(0x106), &[(0x104, 9)]).is_empty());
    }
}

static VERSION_CHECKS: AtomicU64 = AtomicU64::new(0);
static VERSION_HITS: AtomicU64 = AtomicU64::new(0);

pub(crate) fn log_stage10() {
    if stage50_plain_sparse() {
        let [candidates,owners,initial_fallback,transactions,pages,failed]=STAGE50_SPARSE.each_ref().map(|n|n.load(Ordering::Relaxed));
        let [queued,signalled,recycled]=crate::tilepool::stage50_retire_stats();
        tracing::info!(candidates,owners,initial_fallback,transactions,pages,failed,
            virtual_mib=TILED[0][1].load(Ordering::Relaxed)>>20,
            mapped_mib=TILED[0][2].load(Ordering::Relaxed)>>20,
            queued,signalled,recycled,"stage50 sparse plain window admission (cumulative; virtual and mapped are live)");
    }
    if stage49_pending_sparse() {
        let [queries,filtered,retries,omitted_pages]=STAGE49_PENDING.each_ref().map(|v|v.load(Ordering::Relaxed));
        tracing::info!(queries,filtered,retries,omitted_pages,"stage49 pending-write version floors (cumulative)");
    }
    if stage49_card_window_alias() || stage49_registered_alias() {
        let [window_aliases,window_bytes]=STAGE49_ALIAS.each_ref().map(|v|v.load(Ordering::Relaxed));
        let [registered_aliases,registered_bytes]=STAGE49_REGISTERED.each_ref().map(|v|v.load(Ordering::Relaxed));
        tracing::info!(window_aliases,window_bytes,registered_aliases,registered_bytes,"stage49 canonical owner reuse (cumulative nominal bytes, not physical residency)");
    }
    if root_cbv_demand() {
        let [reused,made,overlap_fallback,scratch] = ROOT_DEMAND.each_ref().map(|n|n.swap(0,Ordering::Relaxed));
        tracing::info!(reused,made_kib=made>>10,overlap_fallback,scratch,"stage14 root constant backing");
    }
    if crate::watch::version_refresh() {
        tracing::info!(checks = VERSION_CHECKS.swap(0, Ordering::Relaxed),
            proof_hits = VERSION_HITS.swap(0, Ordering::Relaxed), "stage10 refresh versions");
    }
    if adaptive_windows() || canonical_windows() || crate::switch::on("VICTORY_WINDOW_CENSUS") {
        let map = LOOSE.read().unwrap_or_else(|e| e.into_inner());
        let capacity: u64 = map.values().map(|s| s.len).sum();
        let coverage = cover(map.keys().copied());
        let unsized_bytes: u64 = map.values().filter(|s| s.unsized_asks.load(Ordering::Relaxed) != 0).map(|s| s.len).sum();
        let nonlocal: u64 = map.values().filter(|s| !s.mapped && !s.loose_local && s.place.is_none()).map(|s| s.len).sum();
        tracing::info!(windows = map.len(), capacity_mib = capacity >> 20, unique_mib = coverage >> 20,
            overlap_mib = capacity.saturating_sub(coverage) >> 20,
            unsized_mib = unsized_bytes >> 20, nonlocal_mib = nonlocal >> 20,
            live_shadow_logical_mib = LIVE[1].load(Ordering::Relaxed) >> 20,
            title_card_side_mib = CARD_BYTES[0].load(Ordering::Relaxed) >> 20,
            window_and_address_side_mib = WINDOW_CARD_BYTES.load(Ordering::Relaxed) >> 20,
            address_local_side_mib = ADDRESS_LOCAL_BYTES.load(Ordering::Relaxed) >> 20,
            "stage10 adaptive windows");
        if canonical_windows() {
            tracing::info!(aliases = map.aliases.len(),
                alias_hits = CANONICAL_HITS.swap(0, Ordering::Relaxed),
                aliases_made = CANONICAL_MADE.swap(0, Ordering::Relaxed),
                transient_hits = CANONICAL_TRANSIENT.swap(0, Ordering::Relaxed),
                avoided_nominal_mib = CANONICAL_AVOIDED.swap(0, Ordering::Relaxed) >> 20,
                bounded_lookups = BOUNDED_VIEWS.swap(0, Ordering::Relaxed),
                "stage11 canonical windows");
        }
    }
}

/// Copies of windows outside buffers let go since the start, and their
/// bytes.
static LET_GO: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

/// For the memory line: the windows let go since the start and their
/// bytes, and of the bytes of the windows alive, how many lie between the
/// lowest and the highest address ever asked for in each.
#[cfg(feature = "diagnostics")]
pub(crate) fn windows() -> [u64; 3] {
    let asked: u64 = {
        let loose = LOOSE.write().unwrap_or_else(|e| e.into_inner());
        loose
            .values()
            .map(|s| {
                let low = s.asked[0].load(Ordering::Relaxed);
                let high = s.asked[1].load(Ordering::Relaxed);
                high.saturating_sub(low)
            })
            .sum()
    };
    [LET_GO[0].load(Ordering::Relaxed), LET_GO[1].load(Ordering::Relaxed), asked]
}

/// For the memory line, of the windows alive: the bytes of their pages
/// ever copied from title memory (the rest of each window is memory the
/// host zeroed and nothing read: what a window made no bigger than what is
/// read would not hold); the windows a descriptor slot shows and their
/// bytes (they stay until the title writes the slot again); the windows a
/// list or a pass over the heap holds and their bytes; the windows asked
/// for without a length (root views, which keep the 4 MiB grid) and their
/// bytes; and the window grid in bytes ([`window`]).
#[cfg(feature = "diagnostics")]
pub(crate) fn window_use() -> [u64; 8] {
    let mut out = [0u64; 8];
    let loose = LOOSE.write().unwrap_or_else(|e| e.into_inner());
    for s in loose.values() {
        let copied = s.copied.lock().unwrap_or_else(|e| e.into_inner());
        let pages = copied.pages.iter().filter(|&&at| at != 0).count() as u64;
        out[0] += (pages * PAGE as u64).min(s.len);
        if crate::host::references(&s.buffer) > 1 {
            out[1] += 1;
            out[2] += s.len;
        }
        if Arc::strong_count(s) > 1 {
            out[3] += 1;
            out[4] += s.len;
        }
        if s.unsized_asks.load(Ordering::Relaxed) > 0 {
            out[5] += 1;
            out[6] += s.len;
        }
    }
    out[7] = window();
    out
}

/// How long a window nothing asked for is kept at most, in milliseconds
/// (`VICTORY_CARD_WINDOW_IDLE_MS`; unset: as the PC's free memory says, up to
/// minutes). Each byte of one in the card's memory is video memory and as
/// much of the PC's commit: another port of this layer held about 1 GB of
/// windows not asked for in a minute, and let them go after 30 s with the
/// frame rate the same. After VIctory-Belobug-AMD 2dc89daf (eikkapine).
fn card_window_idle_ms() -> Option<u64> {
    static MS: std::sync::OnceLock<Option<u64>> = std::sync::OnceLock::new();
    *MS.get_or_init(|| {
        std::env::var("VICTORY_CARD_WINDOW_IDLE_MS").ok().and_then(|v| v.trim().parse::<u64>().ok()).map(|ms| ms.max(2_000))
    })
}

/// Lets go of the copies of windows outside buffers that nothing names any
/// more. They were never freed, and the world's streaming keeps asking for
/// new ones: 648 windows (2.8 GB) when the heavy scene began, 974 (4.3 GB)
/// eight minutes later (run 24). A window goes when
/// - only the table of windows holds its copy: no list not yet reset reads
///   or writes it, no pass over the heap keeps its range, no submission is
///   comparing it;
/// - only the copy holds its host buffer: no descriptor slot views it (a
///   slot keeps the buffer it views, `HostHeap::kept`), so no draw can read
///   it through a slot made earlier;
/// - nothing asked for it for `IDLE_MS` and `IDLE_FRAMES` frames.
///
/// The next read of that memory makes a new copy and copies the window
/// again. Called before a submission starts, by the thread that submits.
pub(crate) fn let_go_idle() {
    const IDLE_FRAMES: u64 = 4;
    // Tiled windows: the room kept for those no longer young is given back.
    release_reserves();
    trim_exact_pool(crate::residency::pressured());
    reclaim_registered();
    let gone: Vec<Arc<Shadow>> = {
        // Held from the look to the removal: `loose` hands a copy out
        // under the same lock, so none is handed out in between.
        let mut map = LOOSE.write().unwrap_or_else(|e| e.into_inner());
        if map.is_empty() {
            return;
        }
        let idle_ms = crate::host::ram_idle_ms(crate::host::available_physical_ram());
        let idle_ms = card_window_idle_ms().map_or(idle_ms, |ms| idle_ms.min(ms));
        let is_idle = |s: &Arc<Shadow>| {
            Arc::strong_count(s) == 1
                && crate::host::long_ago(s.used.load(Ordering::Relaxed), idle_ms, IDLE_FRAMES)
                && crate::host::references(&s.buffer) == 1
        };
        let mut idle: Vec<(u64, u64)> = map
            .iter()
            .filter(|(_, s)| is_idle(s))
            .map(|(key, _)| *key)
            .collect();
        if root_owner_on() && !idle.is_empty() {
            // No invalidation on an empty sweep. Before any removal, stop
            // old weak-cache answers and repeat the reference/age proof.
            LOOSE_CHANGED.fetch_add(1, Ordering::SeqCst);
            idle.retain(|key| map.get(key).is_some_and(is_idle));
        }
        let gone = idle.into_iter().filter_map(|key| map.remove(&key)).collect();
        map.prune_aliases();
        gone
    };
    if !gone.is_empty() {
        let (went, bytes) = (gone.len(), gone.iter().map(|s| s.len).sum::<u64>());
        crate::host::trail(|| {
            format!("sweep: {went} host copies of windows of title memory let go ({} KiB), held by no list and no slot", bytes >> 10)
        });
    }
    for shadow in gone {
        LET_GO[0].fetch_add(1, Ordering::Relaxed);
        LET_GO[1].fetch_add(shadow.len, Ordering::Relaxed);
        // Nothing runs now and nothing names it: freed at once unless a
        // submission is running after all.
        crate::host::retire(shadow);
    }
}

/// For the release line of the PC's memory: host copies of title memory alive and the bytes of
/// title memory they copy, and the snapshot buffers kept for reuse with the bytes they reserve.
pub(crate) fn copies_alive() -> [u64; 4] {
    let (kept, kept_bytes) = {
        let pool = POOL.lock().unwrap_or_else(|e| e.into_inner());
        { let stats = pool.stats(); (stats[0], stats[1]) }
    };
    [LIVE[0].load(Ordering::Relaxed), LIVE[1].load(Ordering::Relaxed), kept, kept_bytes]
}

/// For the memory line: host copies alive and their bytes, of them the
/// windows of memory outside buffers and their bytes, and the snapshot
/// buffers kept for reuse and the bytes they reserve.
#[cfg(feature = "diagnostics")]
pub(crate) fn memory() -> [u64; 6] {
    let (windows, window_bytes) = {
        let loose = LOOSE.write().unwrap_or_else(|e| e.into_inner());
        // Each copy once: a window may stand under several keys.
        let mut seen = std::collections::HashSet::new();
        let bytes: u64 = loose
            .values()
            .filter(|s| seen.insert(Arc::as_ptr(s) as usize))
            .map(|s| s.len)
            .sum();
        (seen.len() as u64, bytes)
    };
    let (kept, kept_bytes) = {
        let pool = POOL.lock().unwrap_or_else(|e| e.into_inner());
        { let stats = pool.stats(); (stats[0], stats[1]) }
    };
    [
        LIVE[0].load(Ordering::Relaxed),
        LIVE[1].load(Ordering::Relaxed),
        windows,
        window_bytes,
        kept,
        kept_bytes,
    ]
}

// SAFETY: D3D12 resources are free-threaded; `data` is a persistent mapping
// written only on the submitting thread (and the threads it waits for); a
// tiled window's tiles are handed out under its lock and their mappings
// live while the tiles do.
unsafe impl Send for Shadow {}
// SAFETY: as above.
unsafe impl Sync for Shadow {}

// Stage 43 measurements: shared WRITE_BACK is not faster with folded
// hashing. Restrict automatic selection to positively identified upload
// heaps only, never custom, unknown or GPU_UPLOAD heaps.
fn stage44_upload_hash_only() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("VICTORY_STAGE44_UPLOAD_HASH_ONLY"))
}
fn hash_backing_eligible(props: windows::Win32::Graphics::Direct3D12::D3D12_HEAP_PROPERTIES, upload_only: bool) -> bool {
    use windows::Win32::Graphics::Direct3D12::*;
    props.Type == D3D12_HEAP_TYPE_UPLOAD ||
        (!upload_only && props.Type == D3D12_HEAP_TYPE_CUSTOM && props.MemoryPoolPreference == D3D12_MEMORY_POOL_L0 &&
        (props.CPUPageProperty == D3D12_CPU_PAGE_PROPERTY_WRITE_COMBINE ||
         props.CPUPageProperty == D3D12_CPU_PAGE_PROPERTY_WRITE_BACK))
}

#[cfg(test)]
#[test]
fn stage44_hash_backing_distinguishes_upload_and_writeback() {
    use windows::Win32::Graphics::Direct3D12::*;
    let upload = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_UPLOAD, ..Default::default() };
    let mut custom = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_CUSTOM,
        MemoryPoolPreference: D3D12_MEMORY_POOL_L0, CPUPageProperty: D3D12_CPU_PAGE_PROPERTY_WRITE_BACK, ..Default::default() };
    assert!(hash_backing_eligible(upload, true));
    assert!(hash_backing_eligible(custom, false));
    assert!(!hash_backing_eligible(custom, true));
    custom.CPUPageProperty = D3D12_CPU_PAGE_PROPERTY_WRITE_COMBINE;
    assert!(hash_backing_eligible(custom, false));
    assert!(!hash_backing_eligible(custom, true));
    custom.MemoryPoolPreference = D3D12_MEMORY_POOL_L1;
    assert!(!hash_backing_eligible(custom, true));
    for kind in [D3D12_HEAP_TYPE_DEFAULT, D3D12_HEAP_TYPE_GPU_UPLOAD, D3D12_HEAP_TYPE_READBACK] {
        assert!(!hash_backing_eligible(D3D12_HEAP_PROPERTIES { Type: kind, ..Default::default() }, true));
    }
}

impl Shadow {
    /// The host GPU address of a title address inside the buffer.
    pub(crate) fn gpu(&self, address: u64) -> u64 {
        self.gpu + (address - self.start)
    }

    /// Cached GPU virtual address of `self.buffer`.
    #[inline]
    pub(crate) fn buffer_gpu(&self) -> u64 {
        self.gpu
    }

    /// Only positively identified CPU-visible L0 heaps use the alternate
    /// compare geometry. Reserved or unknown heaps keep the original PSO.
    pub(crate) fn hash_pc_backing(&self) -> bool {
        *self.hash_pc_backing.get_or_init(|| {
            use windows::Win32::Graphics::Direct3D12::*;
            let mut props = D3D12_HEAP_PROPERTIES::default();
            // SAFETY: live immutable resource and a sized output structure.
            let known = unsafe { self.buffer.GetHeapProperties(Some(&raw mut props), None) }.is_ok();
            known && hash_backing_eligible(props, stage44_upload_hash_only())
        })
    }

    /// Native buffer base, not the biased start of title bytes in a placed
    /// buffer. All Shadow constructors retain the immutable GPU address.
    pub(crate) fn root_resource_gpu(&self) -> u64 {
        if root_owner_on() {
            self.gpu - self.fed_bias.unwrap_or_else(|| self.place.as_ref().map_or(0, |(_, bias)| *bias))
        } else {
            // SAFETY: the resource is alive with this shadow.
            unsafe { self.buffer.GetGPUVirtualAddress() }
        }
    }

    pub(crate) fn root_resource_flags(&self) -> i32 {
        let ask = || {
            // SAFETY: live immutable resource description.
            unsafe { self.buffer.GetDesc() }.Flags.0
        };
        if root_owner_on() { *self.root_flags.get_or_init(ask) } else { ask() }
    }

    /// The title memory the copy is of: its start and length.
    pub(crate) fn span(&self) -> (u64, u64) {
        (self.start, self.len)
    }

    /// The offset of a title address in the copy, if it lies in it.
    pub(crate) fn offset_in(&self, address: u64) -> Option<u64> {
        address.checked_sub(self.start).filter(|&at| at < self.len)
    }

    /// Bytes from a title address to the buffer's end.
    pub(crate) fn left(&self, address: u64) -> u64 {
        (self.start + self.len).saturating_sub(address)
    }

    /// Whether the memory behind the copy turned out not to be write-watched:
    /// every refresh then copies its whole range.
    pub(crate) fn unwatched(&self) -> bool {
        self.watched.load(Ordering::Relaxed) == NOT_WATCHED
    }

    /// Whether a submission asks the kernel about the copy's ranges ahead:
    /// not of memory that is not watched, nor of view memory, which the
    /// kernel would refuse (and with it the ranges asked about together).
    /// Whether its memory is view memory it guards ([`crate::watch::guard_ahead`] takes it).
    pub(crate) fn guarded_copy(&self) -> bool {
        self.watched.load(Ordering::Relaxed) == GUARDED
    }

    pub(crate) fn asked_ahead(&self) -> bool {
        if self.fed()||self.native65{return false;}
        let watched = self.watched.load(Ordering::Relaxed);
        watched != NOT_WATCHED && (watched != GUARDED || !crate::watch::light())
    }

    /// The copy's own number (see the field).
    pub(crate) fn id(&self) -> u64 {
        self.id
    }

    /// Whether it is no copy but title memory in place (`crate::inplace`).
    pub(crate) fn in_place(&self) -> bool {
        self.place.is_some() || self.fed_bias.is_some() || self.native65
    }

    /// Offset of a title address from the buffer's start.
    pub(crate) fn offset(&self, address: u64) -> u64 {
        address - self.start + self.fed_bias.unwrap_or_else(|| self.place.as_ref().map_or(0, |place| place.1))
    }

    /// Title memory `[start, start + len)` in place: `placed` is a buffer
    /// over it in a heap opened on it. Shaped as a copy so that everything
    /// that binds, views or keeps a copy works on it unchanged; what
    /// copies does nothing ([`Shadow::update`], [`Shadow::gpu_writes`]).
    fn placed(placed: crate::inplace::Placed, start: u64, len: u64, window: bool) -> Shadow {
        crate::host::name(&placed.buffer, || format!("title memory {start:#x}+{len:#x} in place"));
        let mut shadow = Shadow::new(placed.buffer, start as *mut u8, placed.gpu, start, len);
        // Not a copy: not counted with them, and nothing asks what the
        // title wrote there.
        LIVE[0].fetch_sub(1, Ordering::Relaxed);
        LIVE[1].fetch_sub(len, Ordering::Relaxed);
        *shadow.watched.get_mut() = NOT_WATCHED;
        shadow.window = window;
        shadow.width=std::sync::OnceLock::from(placed.logical_width);
        shadow.place = Some((placed.heap, placed.bias));
        shadow
    }

    pub(crate) fn fed(&self)->bool {self.fed_bias.is_some()}

    fn fed_root(start:u64,len:u64)->Option<Arc<Self>> {
        // Use the existing local-memory admission and budget accounting.
        let buffer=card_room_for(len)?;
        let gpu=unsafe{buffer.GetGPUVirtualAddress()};
        let mut shadow=Self::new(buffer,std::ptr::null_mut(),gpu,start,len);
        shadow.fed_bias=Some(0);shadow.fed_root=true;
        *shadow.watched.get_mut()=NOT_WATCHED;
        *shadow.written.get_mut()=true;
        Some(Arc::new(shadow))
    }

    fn fed_view(owner:&Arc<Self>,start:u64,len:u64)->Arc<Self> {
        if owner.span()==(start,len){return owner.clone();}
        let bias=owner.offset(start);
        let mut shadow=Self::new(owner.buffer.clone(),std::ptr::null_mut(),owner.gpu(start),start,len);
        shadow.fed_bias=Some(bias); *shadow.watched.get_mut()=NOT_WATCHED;
        *shadow.written.get_mut()=true;
        // Logical aliases are not additional physical allocations.
        LIVE[0].fetch_sub(1,Ordering::Relaxed);LIVE[1].fetch_sub(len,Ordering::Relaxed);
        Arc::new(shadow)
    }

    /// Brings `len` bytes at `address` up to date when `list` is submitted,
    /// and keeps the copy alive until the list is reset.
    pub(crate) fn refresh(self: &Arc<Self>, list: &HostList, address: u64, len: u64) {
        if self.fed(){ return; } // global owner retained for the run; feed is sent before the lists.
        self.touch_registered();
        let len = len.min(self.start + self.len - address);
        list.defer_refresh(self, address as usize, len as usize);
    }

    // Only record additional touches for registered buffer copies while
    // the new retirement policy is enabled. A per-frame timestamp is enough.
    fn touch_registered(&self) {
        if !self.window && registered_reclaim_on() {
            let last = self.used.load(Ordering::Relaxed);
            if last >> 32 == crate::frame::current() { return; }
            let now = crate::host::moment();
            if last < now {
                self.used.fetch_max(now, Ordering::Relaxed);
            }
        }
    }

    /// The bytes of the host buffer.
    pub(crate) fn width(&self) -> u64 {
        // SAFETY: a live buffer.
        *self.width.get_or_init(|| unsafe { self.buffer.GetDesc() }.Width)
    }

    fn new(buffer: ID3D12Resource, data: *mut u8, gpu: u64, start: u64, len: u64) -> Shadow {
        stage65_shadow_born(start,len);
        let pages = (start + len).div_ceil(PAGE as u64) - start / PAGE as u64;
        LIVE[0].fetch_add(1, Ordering::Relaxed);
        LIVE[1].fetch_add(len, Ordering::Relaxed);
        Shadow {
            landings: Mutex::default(),
            landing: Default::default(),
            width: Default::default(),
            root_flags: Default::default(),
            hash_pc_backing: Default::default(),
            buffer,
            data,
            gpu,
            start,
            len,
            copied: Mutex::new(Copied { pages: vec![0; pages as usize], ranged: [(0, 0, 0); 2], proof: None, unfilled: pages as usize, stage49_floors: Vec::new() }),
            final68_revision: AtomicU64::new(1),
            min_taken: AtomicU64::new(0),
            watched: AtomicU8::new(0),
            unwatched_baseline: Default::default(),
            pending: Mutex::default(),
            has_pending: std::sync::atomic::AtomicBool::new(false),
            flights: Mutex::default(),
            before: Mutex::default(),
            merging: RwLock::default(),
            kept: Mutex::default(),
            used: AtomicU64::new(crate::host::moment()),
            asked: [AtomicU64::new(u64::MAX), AtomicU64::new(0)],
            unsized_asks: AtomicU64::new(0),
            written: Default::default(),
            addressed_writes: AtomicU8::new(0),
            id: {
                static NEXT: AtomicU64 = AtomicU64::new(1);
                NEXT.fetch_add(1, Ordering::Relaxed)
            },
            card: None,
            window: false,
            loose_local: false,
            address_local: false,
            changes_only: Default::default(),
            words_kept: Default::default(),
            kept_at: AtomicU64::new(0),
            wc: AtomicU8::new(0),
            mapped: false,
            place: None,
            fed_bias: None,
            fed_root: false,
            native65: false,
            tiled: None,
        }
    }

    /// `[address, address + len)` cut to the buffer, as offsets in the copy.
    fn inside(&self, address: usize, len: usize) -> (usize, usize) {
        let (start, end) = (self.start as usize, (self.start + self.len) as usize);
        let from = address.clamp(start, end);
        (from - start, (address + len).clamp(from, end) - start)
    }

    /// Shaders of `list` may write `[address, address + len)` of the copy
    /// (unordered access): after the list's submission has run, the range
    /// is copied back into title memory, where the title reads it; until
    /// then no refresh copies title memory over it. Call after the
    /// [`Shadow::refresh`] that gives the shaders the title's data.
    ///
    /// shortcut: what shaders wrote is found by keeping the range's bytes
    /// before the submission (a copy per declared range and submission);
    /// a GPU-side dirty mask would save that if big ranges make it slow.
    fn writes_stay_on_card(&self) -> bool {
        (self.card.is_some() && wc_no_back() && self.len >= wc_no_back_min() || self.mapped && !self.window)
            && self.write_combined()
    }

    pub(crate) fn gpu_writes(self: &Arc<Self>, list: &HostList, address: u64, len: u64) {
        self.addressed_writes.store(2,Ordering::Relaxed);
        self.gpu_writes_inner(list,address,len,"explicit copy");
    }
    pub(crate) fn gpu_writes_addressed(self:&Arc<Self>,list:&HostList,address:u64,len:u64) {
        self.addressed_writes.fetch_max(1,Ordering::Relaxed);
        self.gpu_writes_inner(list,address,len,"addressed write");
    }
    pub(crate) fn addressed_dirty_base(&self) -> Option<u32> {
        if self.addressed_writes.load(Ordering::Acquire)!=1 || self.changes_only.load(Ordering::Relaxed)
            || crate::picked::on() || self.start.checked_add(self.len)? > (1u64<<37) { return None; }
        Some((self.start>>16) as u32)
    }
    fn gpu_writes_inner(self:&Arc<Self>,list:&HostList,address:u64,len:u64,source:&'static str) {
        crate::lifecycle64::invalidate(address as usize,len as usize);
        if self.native65 {
            self.written.store(true,Ordering::Relaxed);
            list.defer_refresh(self,address as usize,len.min(self.left(address)) as usize);
            list.note_unbacked_gpu_write(address,len.min(self.left(address)));
            return;
        }
        if self.fed(){
            let len=len.min(self.left(address));
            crate::heapfeed::gpu_write(address,len,source);
            list.note_unbacked_gpu_write(address,len);
            return;
        }
        // In place the shaders write title memory itself: no snapshot, no
        // compare, nothing to copy back, and no wait on its account.
        // shortcut: another host copy of the same bytes (a title buffer
        // inside this one with a copy of its own, a texture in it) is not
        // told: the card's writes are not seen by write watching.
        if self.place.is_some() {
            list.note_unbacked_gpu_write(address, len.min(self.left(address)));
            return;
        }
        // Write-combined title memory, which the title's CPU does not read
        // (`VICTORY_WC_NO_BACK`, and always for `VICTORY_WC_BAR`'s copies,
        // which the CPU would read through the bus): what shaders write stays
        // on the card.
        if self.writes_stay_on_card() {
            self.written.store(true, Ordering::Relaxed);
            list.note_unbacked_gpu_write(address, len.min(self.left(address)));
            WC_LEFT.fetch_add(len.min(self.left(address)), Ordering::Relaxed);
            self.keep_card_words();
            return;
        }
        self.written.store(true, Ordering::Relaxed);
        let len = len.min(self.left(address));
        list.defer_gpu_write(self, address as usize, len as usize);
    }

    /// A forwarded fill must have the same bytes as a normal CPU read after
    /// its wait, not a GPU-only value intentionally absent from title RAM.
    pub(crate) fn forward_source_ok(&self) -> bool {
        !self.in_place() && !self.mapped && !self.write_combined()
    }

    /// A private, ordered GPU snapshot need not equal the CPU's title bytes.
    /// Only detached, non-mapped, non-tiled two-sided local resources qualify for the new
    /// domain. The list must independently prove the placed producer and
    /// invalidate snapshots on every known or unknown write.
    pub(crate) fn native_snapshot_source_ok(&self) -> bool {
        !self.in_place() && !self.mapped && self.tiled.is_none() && self.card.is_some()
    }

    /// Shaders of `list` may write `[address, address + len)` of the copy
    /// through an unordered-access view: [`Shadow::gpu_writes`] for the parts
    /// whose GPU protection lets shaders write, with [`gpu_ro_skip`]. Without
    /// it, and for ranges that miss read-only memory, the whole range as
    /// before. (Copies the host records itself go to `gpu_writes` directly;
    /// so do copies in place and those whose writes stay on the card, which
    /// keep nothing to compare.)
    pub(crate) fn shader_writes(self: &Arc<Self>, list: &HostList, address: u64, len: u64) {
        // Classify the original descriptor extent here, before any GPU-read-
        // only subtraction. Only sized UAV declarations get this exception.
        // Never infer a shorter actual descriptor from the backing or from
        // the conservative write coverage reported after that subtraction.
        if self.fed() && self.offset_in(address).is_some() && len<=self.left(address)
            && crate::heapfeed::mixed_uav(address,len) {
            self.addressed_writes.store(2,Ordering::Relaxed);
            list.note_unbacked_gpu_write(address,len);
            return;
        }
        self.shader_writes_kind(list, address, len, false, "sized UAV");
    }

    pub(crate) fn shader_writes_addressed(self: &Arc<Self>, list: &HostList, address: u64, len: u64) {
        self.shader_writes_kind(list, address, len, true, "addressed shader write");
    }

    pub(crate) fn shader_writes_root(self: &Arc<Self>, list: &HostList, address: u64, len: u64) {
        self.shader_writes_kind(list, address, len, false, "root UAV");
    }

    fn shader_writes_kind(self: &Arc<Self>, list: &HostList, address: u64, len: u64, addressed: bool, source: &'static str) {
        let write = |address, len| {
            if self.fed() {
                if addressed { self.addressed_writes.fetch_max(1,Ordering::Relaxed); }
                else { self.addressed_writes.store(2,Ordering::Relaxed); }
                self.gpu_writes_inner(list,address,len,source);
            } else if addressed { self.gpu_writes_addressed(list, address, len); }
            else { self.gpu_writes(list, address, len); }
        };
        if self.fed(){
            // A read-only GPU protection is existing positive proof; do not
            // treat the whole conservative UAV extent as a write where it is
            // read-only. All remaining declared writes must be GPU-owned.
            let len=len.min(self.left(address));
            match gpu_writable_parts(address,len){
                Some(parts)=>{for (a,b) in parts {write(a,b-a);}},
                None=>write(address,len),
            }
            return;
        }
        // Only copies in the card's memory with a twin to compare against: the
        // compare after the submission is the only place the guard looks. A
        // copy in PC memory is handed back by pieces nothing compares, so a
        // write the skip left out there would never be seen.
        if !gpu_ro_skip_now()
            || self.place.is_some()
            || self.writes_stay_on_card()
            || self.card.is_none()
            || !self.card_has_before()
        {
            return write(address, len);
        }
        let len = len.min(self.left(address));
        let Some(parts) = gpu_writable_parts(address, len) else {
            return write(address, len);
        };
        // `VICTORY_GPU_RO_GUARD`: one such range in 64 whole, for the compare.
        if guard_keeps_whole() {
            return write(address, len);
        }
        let kept: u64 = parts.iter().map(|&(a, b)| b - a).sum();
        GPU_RO_LEFT.fetch_add(len - kept, Ordering::Relaxed);
        for (a, b) in parts {
            write(a, b - a);
        }
    }

    /// Whether all of the copy's title memory was asked for write-combined
    /// ([`title_memory_write_combined`]); found once.
    fn write_combined(&self) -> bool {
        // 0 unknown, 1 no, 2 yes.
        match self.wc.load(Ordering::Relaxed) {
            1 => false,
            2 => true,
            _ => {
                let wc = is_write_combined(self.start, self.len);
                self.wc.store(if wc { 2 } else { 1 }, Ordering::Relaxed);
                if wc {
                    tracing::info!(
                        start = format_args!("{:#x}", self.start),
                        len = format_args!("{:#x}", self.len),
                        "write-combined title memory: what shaders write in its copy is not copied back (VICTORY_WC_NO_BACK)"
                    );
                }
                wc
            }
        }
    }

    /// At submission, after the range's refresh: a submitted list's shaders
    /// write this range. Its bytes are kept to tell later what the GPU wrote:
    /// one snapshot per copy and submission, each byte taken once, when the
    /// first range holding it is declared (the world declares overlapping
    /// views of its 174 MB heap dozens of times, from different offsets: a
    /// snapshot grown to cover each was copied whole every time), in reused
    /// memory (fresh snapshots cost ~2.3 million page faults per world
    /// frame).
    pub(crate) fn writing(&self, address: usize, len: usize) {
        if crate::final68::enabled(){crate::lifecycle64::invalidate(address,len);self.final68_revision.fetch_add(1,Ordering::Release);}
        if self.in_place() {
            return;
        }
        if unwatched::candidate_size(self.len) && unwatched::enabled() {
            self.unwatched_baseline.exclude();
        }
        let range = (address, address + len);
        let mut pending = self.pending.lock().unwrap_or_else(|e| e.into_inner());
        // With the copy-back on its own thread: counted for this submission
        // (once), whether or not an earlier one still holds the range.
        if relay() {
            self.flights.lock().unwrap_or_else(|e| e.into_inner()).declare(range, PREPARED.load(Ordering::Relaxed));
        }
        // Dispatches declare the same ranges thousands of times.
        let insert = match pending.binary_search(&range) {
            Ok(_) => return,
            Err(index) => index,
        };
        // In the card's memory: no snapshot. What shaders wrote is found on
        // the card (`Host::card_before` reads the declared ranges from the
        // lists).
        if self.card.is_some() {
            pending.insert(insert, range);
            self.has_pending.store(true, Ordering::Release);
            return;
        }
        // A tiled window: every page of the range gets its tile now, before
        // the lists go to the card (a shader's write to a page without a tile
        // is dropped).
        if self.tiled.is_some() {
            self.tiled_written(address, len);
        }
        // The parts no declared range holds yet: their bytes are taken now,
        // just after the range's refresh (a part declared earlier has not
        // been refreshed since, and keeps the bytes taken then).
        let (from, to) = self.inside(address, len);
        let parts = crate::write_ranges::uncovered(from, to,
            pending.iter().map(|&(a, e)| self.inside(a, e - a)));
        pending.insert(insert, range);
        self.has_pending.store(true, Ordering::Release);
        if parts.is_empty() { return; }
        let taken: usize = parts.iter().map(|&(from, to)| to.saturating_sub(from)).sum();
        BACK_CLASS[usize::from(!self.window)].fetch_add(taken as u64, Ordering::Relaxed);
        let total = self.len as usize;
        let mut before = self.before.lock().unwrap_or_else(|e| e.into_inner());
        let snapshot = before.get_or_insert_with(|| Snapshot::new(total,&parts));
        for &(from, to) in &parts { snapshot.commit(from, to); }
        if keeps() {
            // Piece by piece, and only the pieces not known current. A
            // piece the part holds whole is current from now on; of a
            // piece it holds partly only the part's bytes are taken, as
            // without the switch, and it is taken again next time (the
            // rest of it may belong to a range declared earlier, whose
            // bytes stay as they were taken).
            let mut kept = self.kept.lock().unwrap_or_else(|e| e.into_inner());
            if kept.0.is_empty() {
                kept.0 = vec![false; self.pieces(0, total.max(1)).end];
            }
            for (from, to) in parts {
                if from >= to {
                    continue;
                }
                for piece in self.pieces(from, to) {
                    if kept.0[piece] {
                        continue;
                    }
                    let (lo, hi) = self.piece(piece);
                    let whole = from <= lo && hi <= to;
                    let (lo, hi) = (lo.max(from), hi.min(to));
                    // SAFETY: as below; `hi <= total`.
                    unsafe {
                        self.read_copy(lo, snapshot.as_mut_ptr().add(lo), hi - lo);
                    }
                    kept.0[piece] = whole;
                }
            }
            return;
        }
        if wide_back() {
            // Noted, and taken with the submission's other snapshots when
            // its refreshes are done (`take_snapshots`): the range is
            // declared from here on, so nothing changes its bytes before
            // then. The snapshot's memory stays where it is until the
            // range is done with (`copy_back_done`).
            let mut snaps = SNAPS.lock().unwrap_or_else(|e| e.into_inner());
            let (data, snapshot) = (self.data as usize, snapshot.as_mut_ptr() as usize);
            if self.tiled.is_some() {
                // Page by page, from each page's tile (its pages got theirs
                // above, and keep them while the window lives) or zeros.
                for (from, to) in parts {
                    for_pieces_of(from, to, |a, b| snaps.push((self.held_at(a) as usize, snapshot + a, b - a)));
                }
                return;
            }
            snaps.extend(parts.into_iter().filter(|&(from, to)| from < to).map(|(from, to)| (data + from, snapshot + from, to - from)));
            return;
        }
        for (from, to) in parts {
            if from < to && self.tiled.is_some() {
                // SAFETY: the copy and the snapshot's allocation (`pooled`)
                // both hold `total` bytes, `to <= total`, and they lie apart.
                unsafe { self.read_copy(from, snapshot.as_mut_ptr().add(from), to - from) };
            } else if from < to {
                // SAFETY: the copy's mapping and the snapshot's allocation
                // (`pooled`) both hold `total` bytes, and `to <= total`.
                unsafe {
                    copy_wide(self.data.add(from), snapshot.as_mut_ptr().add(from), to - from);
                }
            }
        }
    }

    /// After the submission ran: copies the bytes its shaders wrote back
    /// into title memory (unmapped pages left alone), and only those: the
    /// title's threads write the same buffers while the GPU runs (its
    /// command memory shares the big GPU heap with what shaders write), and
    /// putting back the copy's older bytes there broke the title's own
    /// records (a fence list read as -1). Returns the bytes
    /// written. The range must lie in ranges declared with
    /// [`Shadow::writing`] and not yet done: `Host::execute` passes the
    /// union of a submission's ranges, each byte once, then calls
    /// [`Shadow::copy_back_done`].
    pub(crate) fn copy_back(&self, address: usize, len: usize) -> usize {
        self.copy_back_with(address, len, None)
    }

    /// [`Shadow::copy_back`]; `found`, if given, is the pieces of the range
    /// that differ from the snapshot, found beforehand ([`find_all`]).
    pub(crate) fn copy_back_with(&self, address: usize, len: usize, found: Option<Vec<(usize, usize)>>) -> usize {
        if self.in_place() {
            return 0;
        }
        let snapshot = self.before.lock().unwrap_or_else(|e| e.into_inner());
        let mut written = 0;
        let (from, to) = self.inside(address, len);
        let start = self.start as usize;
        self.compared(from, to);
        if let Some(before) = &*snapshot
            && from < to
        {
            // SAFETY: `writing` set the snapshot's bytes of every declared
            // range, at the copy's offsets.
            let before = unsafe { std::slice::from_raw_parts(before.as_ptr().add(from), to - from) };
            // By 64 KiB piece: the copy compared with its bytes before the
            // submission (on several threads: gigabytes a frame, bound by
            // memory speed), title memory read only where the GPU wrote.
            #[cfg(feature = "diagnostics")]
            let scanning = std::time::Instant::now();
            let differing = match found {
                Some(found) => found,
                None => self.differing(from, to, before),
            };
            #[cfg(feature = "diagnostics")]
            let syncing = {
                use crate::copystat::{C, add};
                add(C::BackScanUs, scanning.elapsed().as_micros() as u64);
                add(C::BackDiffer, differing.len() as u64);
                std::time::Instant::now()
            };
            // Where the copy changes (the GPU wrote, and below the title's
            // bytes come in), a kept snapshot is no longer current.
            for &(at, n) in &differing {
                self.changed(at, at + n);
            }
            // Sized to each stretch read (`back_piece`): a zeroed 64 KiB per
            // range, most of whose ranges differ nowhere, was most of the
            // work for small ranges.
            let (mut title, mut mask, mut runs) = (Vec::new(), Vec::new(), Vec::new());
            for (at, n) in differing {
                // A tiled window's piece lies in one page; one without a tile
                // holds no shader's write (it reads zeros, as its snapshot).
                let Some(at_cpu) = self.cpu_at(at) else {
                    continue;
                };
                // SAFETY: inside the mapping (of a tiled window: inside the
                // page's tile); only the submitting thread writes it.
                let host = unsafe { std::slice::from_raw_parts_mut(at_cpu, n) };
                let old = &before[at - from..at - from + n];
                let read = |first: usize, title: &mut [u8]| crate::host::read_into((start + at + first) as *const u8, title);
                let Some((first, n)) = back_piece(host, old, &mut title, &mut mask, &mut runs, read) else {
                    continue;
                };
                // Title memory as read, beside it with the card's bytes put
                // in: only the dwords that differ are written.
                let was: Vec<u8> = title.iter().zip(&mask).map(|(now, changed)| now ^ changed).collect();
                if !runs.is_empty() {
                    written += put_changed(start + at + first, &was[..n], &title[..n]);
                }
            }
            // Our write shows as a title write at the copy's next refresh,
            // which copies those pages once more (some dozens of MB a
            // frame). Asking about the whole range here, to note them
            // current, cost more: 19-31 askings a frame over 110-174 MB of
            // view memory, each a walk of its guards.
            #[cfg(feature = "diagnostics")]
            crate::copystat::add(crate::copystat::C::BackSyncUs, syncing.elapsed().as_micros() as u64);
        }
        written
    }

    /// Offsets `[from, to)` of the copy are compared with the snapshot: for
    /// the frame line's counts.
    fn compared(&self, from: usize, to: usize) {
        #[cfg(feature = "diagnostics")]
        crate::copystat::add(crate::copystat::C::BackCompared, (to - from) as u64);
        let (bytes, ranges) = if self.window { (2, 5) } else { (3, 6) };
        BACK_CLASS[bytes].fetch_add((to - from) as u64, Ordering::Relaxed);
        BACK_CLASS[ranges].fetch_add(1, Ordering::Relaxed);
        if !self.window && self.len >= 1 << 20 {
            BACK_CLASS[4].fetch_add((to - from) as u64, Ordering::Relaxed);
        }
    }

    /// [`relay`]: the declared range `[address, address + len)` of a copy
    /// in the PC's memory is about to be looked through
    /// (`crate::shadow::find_all`) by the thread that settles: counted as
    /// [`Shadow::copy_back_with`] counts it.
    pub(crate) fn relay_compared(&self, address: usize, len: usize) {
        let (from, to) = self.inside(address, len);
        self.compared(from, to);
    }

    /// [`relay`], for a copy in the PC's memory: offsets `[at, at + n)`
    /// are a 64 KiB piece of a declared range that differed from the
    /// snapshot when it was looked through. What the card wrote there
    /// since the snapshot was last brought up goes into title memory, from
    /// the first to the last such byte, and into the snapshot, so that the
    /// next flight's merge finds only what the card writes from now on.
    /// The copy is read once and never written: a later flight's shaders
    /// may be writing it at this moment. Under the snapshot's lock, which
    /// [`Shadow::merge_under_writes`] holds while it reads title memory
    /// and puts the title's bytes into the copy and the snapshot: the two
    /// never see each other half done. `now` and `title` are scratch
    /// memory. Returns the bytes written to title memory.
    pub(crate) fn relay_merge(&self, at: usize, n: usize, now: &mut Vec<u8>, title: &mut Vec<u8>) -> usize {
        let start = self.start as usize;
        if self.card.is_some() || n == 0 || at + n > self.len as usize {
            return 0;
        }
        let mut snapshot = self.before.lock().unwrap_or_else(|e| e.into_inner());
        let Some(before) = snapshot.as_mut() else {
            return 0;
        };
        now.clear();
        now.reserve(n);
        // SAFETY: inside the copy's mapping (checked above), read into
        // room just reserved; the card may write the mapping meanwhile, and
        // each byte read is one it held at some moment.
        unsafe {
            self.read_copy(at, now.as_mut_ptr(), n);
            now.set_len(n);
        }
        // SAFETY: the snapshot's allocation holds the copy's length
        // (`writing`), and these offsets are in a range declared and not
        // done with, whose bytes it holds; nothing else touches them
        // without the lock held here.
        let held = unsafe { std::slice::from_raw_parts_mut(before.as_mut_ptr().add(at), n) };
        let Some(first) = first_difference(now, held) else {
            return 0;
        };
        let last = last_difference(now, held).unwrap_or(first);
        let (at, n) = (at + first, last + 1 - first);
        let (now, held) = (&now[first..=last], &mut held[first..=last]);
        title.clear();
        title.resize(n, 0);
        // Title memory not there: looked at again when the next flight
        // that declared the range lands (the snapshot stays as it is).
        if !crate::host::read_into((start + at) as *const u8, title) {
            return 0;
        }
        let was = title.clone();
        if !merge_piece(now, held, title) {
            return 0;
        }
        put_changed(start + at, &was, title)
    }

    /// The 64 KiB pieces (cut at multiples of 64 KiB of title memory) of
    /// `[from, to)` of the copy that differ from `before` (the bytes from
    /// `from` on), as (offset, bytes) in order; compared on several threads
    /// when the range is big.
    fn differing(&self, from: usize, to: usize, before: &[u8]) -> Vec<(usize, usize)> {
        let (start, data) = (self.start as usize, self.data as usize);
        let tiled = self.tiled.is_some();
        let scan = |a: usize, b: usize| -> Vec<(usize, usize)> {
            let mut found = Vec::new();
            let mut at = a;
            while at < b {
                let n = (PIECE - (start + at) % PIECE).min(b - at);
                // A tiled window's piece lies in one page (it starts on a
                // 64 KiB line): from its tile, or zeros.
                let host = if tiled { self.held_at(at) } else { (data + at) as *const u8 };
                // SAFETY: inside the mapping, which nothing writes while a
                // submission's results are compared.
                let host = unsafe { std::slice::from_raw_parts(host, n) };
                if host != &before[at - from..at - from + n] {
                    found.push((at, n));
                }
                at += n;
            }
            found
        };
        const PER_THREAD: usize = 16 << 20;
        let threads = ((to - from) / PER_THREAD).clamp(1, 8);
        if threads == 1 {
            return scan(from, to);
        }
        // Cut on piece boundaries, so that every thread sees whole pieces.
        let cut = |i: usize| {
            if i == threads {
                return to;
            }
            let at = from + (to - from) / threads * i;
            (at - (start + at) % PIECE).max(from)
        };
        let scan = &scan;
        std::thread::scope(|s| {
            let parts: Vec<_> = (0..threads)
                .map(|i| {
                    let (a, b) = (cut(i), cut(i + 1));
                    s.spawn(move || scan(a, b))
                })
                .collect();
            parts
                .into_iter()
                .flat_map(|part| match part.join() {
                    Ok(found) => found,
                    Err(panic) => std::panic::resume_unwind(panic),
                })
                .collect()
        })
    }

    /// After [`Shadow::copy_back`] of a submission's ranges: every submitted
    /// step that declared one of `ranges` (`(address, end)`, as declared) is
    /// done with it (one submission runs at a time), and the snapshot with
    /// the last range.
    ///
    /// With [`relay`] several submissions may hold a range: `ranges` are
    /// those of one of them (each once), and a range is done with when the
    /// last submission that declared it is ([`Flights`]).
    pub(crate) fn copy_back_done(&self, ranges: &[(usize, usize)]) {
        if self.in_place() {
            return;
        }
        let mut pending = self.pending.lock().unwrap_or_else(|e| e.into_inner());
        if relay() {
            let free = self.flights.lock().unwrap_or_else(|e| e.into_inner()).done(ranges);
            crate::write_ranges::retire(&mut pending, &free);
        } else {
            crate::write_ranges::retire(&mut pending, ranges);
        }
        self.has_pending.store(!pending.is_empty(), Ordering::Release);
        if !pending.is_empty() || self.card.is_some() {
            return;
        }
        if keeps() {
            // Kept for the next submission, if it is worth it (a megabyte
            // or more) and there is room.
            let mut kept = self.kept.lock().unwrap_or_else(|e| e.into_inner());
            if !kept.1 && self.len >= 1 << 20 {
                if KEPT_BYTES.fetch_add(self.len, Ordering::Relaxed) + self.len <= kept_most() {
                    kept.1 = true;
                } else {
                    KEPT_BYTES.fetch_sub(self.len, Ordering::Relaxed);
                }
            }
            if kept.1 {
                return;
            }
            // Given back: nothing of it is current next time. (The lock
            // on the pieces ends here: `copy_back` takes it while it holds
            // the snapshot's.)
            kept.0.clear();
        }
        if let Some(bytes) = self.before.lock().unwrap_or_else(|e| e.into_inner()).take() {
            bytes.recycle();
        }
    }

    /// The 64 KiB pieces (cut at multiples of 64 KiB of title memory, as
    /// [`Shadow::differing`] cuts them) that hold offsets `[from, to)` of
    /// the copy; `from < to`.
    fn pieces(&self, from: usize, to: usize) -> std::ops::Range<usize> {
        pieces_of(self.start as usize, from, to)
    }

    /// The offsets in the copy that piece `piece` holds.
    fn piece(&self, piece: usize) -> (usize, usize) {
        piece_at(self.start as usize, self.len as usize, piece)
    }

    /// The copy's bytes at offsets `[from, to)` change: a kept snapshot is
    /// not current there any more.
    fn changed(&self, from: usize, to: usize) {
        if from<to && crate::final68::enabled(){self.final68_revision.fetch_add(1,Ordering::Release);}
        if !keeps() || from >= to {
            return;
        }
        let mut kept = self.kept.lock().unwrap_or_else(|e| e.into_inner());
        if kept.0.is_empty() {
            return;
        }
        for piece in self.pieces(from, to) {
            kept.0[piece] = false;
        }
    }

    /// Marks kept snapshot pieces dirty for a batch of `(offset, len)` runs
    /// relative to `base` under a single lock acquisition.
    fn changed_runs(&self, base: usize, runs: &[(usize, usize)]) {
        if !runs.is_empty() && crate::final68::enabled(){self.final68_revision.fetch_add(1,Ordering::Release);}
        if !keeps() || runs.is_empty() {
            return;
        }
        let mut kept = self.kept.lock().unwrap_or_else(|e| e.into_inner());
        if kept.0.is_empty() {
            return;
        }
        for &(a, len) in runs {
            if len > 0 {
                for piece in self.pieces(base + a, base + a + len) {
                    kept.0[piece] = false;
                }
            }
        }
    }

    /// Whether shaders of a submission not yet copied back may be writing
    /// the copy.
    pub(crate) fn writes_pending(&self) -> bool {
        self.has_pending.load(Ordering::Acquire)
    }

    /// Whether one of those submissions may be writing in title memory
    /// `[from, to)`.
    pub(crate) fn writes_pending_in(&self, from: usize, to: usize) -> bool {
        self.has_pending.load(Ordering::Acquire)
            && self.pending.lock().unwrap_or_else(|e| e.into_inner()).iter().take_while(|&&(a, _)| a < to).any(|&(_, e)| e > from)
    }

    /// Whether [`Shadow::update`] of `[address, address + len)` would leave
    /// title bytes behind: a range shaders may be writing holds a page the
    /// title wrote since the copy last took it. The answer comes from the
    /// write-watch journal alone, as the submission's one asking left it
    /// (`crate::watch::asked`); where the journal cannot say (memory not
    /// write-watched, a range not asked about) it is yes. A page the copy
    /// never took whole counts as written if the title ever wrote it.
    ///
    /// For submissions sent to the card without a wait
    /// (`crate::host::late`): the ranges are those of flights in the air,
    /// which are then settled before this refresh.
    pub(crate) fn stale_under_writes(&self, address: usize, len: usize) -> bool {
        let (start, end) = (self.start as usize, (self.start + self.len) as usize);
        let (from, to) = (address.max(start), (address + len).min(end));
        if from >= to {
            return false;
        }
        let busy: Vec<(usize, usize)> = self
            .pending
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .take_while(|&&(a, _)| a < to)
            .filter(|&&(_, e)| e > from)
            .map(|&(a, e)| (a.max(from), e.min(to)))
            .collect();
        if busy.is_empty() {
            return false;
        }
        if self.watched.load(Ordering::Relaxed) == NOT_WATCHED {
            return true;
        }
        let base = start / PAGE;
        let mut written = crate::submission_batch::JournalScratch::take();
        if stage49_pending_sparse() && busy.iter().any(|&(a,e)| e.div_ceil(PAGE).saturating_sub(a/PAGE)>=256) {
            return busy.into_iter().any(|(a,e)| {
                let mut copied=self.copied.lock().unwrap_or_else(|e|e.into_inner());
                let after = stage49_floor_for(&mut copied,base,a,e);
                if after==0 { return match crate::watch::asked_into(a,e,&mut written) {
                    Some(_) => crate::hot_ranges::stale_pages(base,&copied.pages,a/PAGE,e.div_ceil(PAGE),&written).next().is_some(),
                    None => true,
                }; }
                drop(copied);
                STAGE49_PENDING[0].fetch_add(1,Ordering::Relaxed);
                if crate::watch::asked_into_after(a,e,after,&mut written).is_none() { return true; }
                let mut copied=self.copied.lock().unwrap_or_else(|e|e.into_inner());
                if after!=0 {
                    if stage49_floor_for(&mut copied,base,a,e)<after {
                        STAGE49_PENDING[2].fetch_add(1,Ordering::Relaxed);
                        return true; // caller settles/merges as before
                    }
                    STAGE49_PENDING[1].fetch_add(1,Ordering::Relaxed);
                    STAGE49_PENDING[3].fetch_add((e.div_ceil(PAGE)-a/PAGE).saturating_sub(written.len()) as u64,Ordering::Relaxed);
                    return written.iter().any(|&(p,w)|p>=base && copied.pages.get(p-base).is_some_and(|&at|w>at));
                }
                crate::hot_ranges::stale_pages(base,&copied.pages,a/PAGE,e.div_ceil(PAGE),&written).next().is_some()
            });
        }
        let copied = self.copied.lock().unwrap_or_else(|e| e.into_inner());
        busy.into_iter().any(|(a, e)| match crate::watch::asked_into(a, e, &mut written) {
            Some(_) => crate::hot_ranges::stale_pages(base, &copied.pages, a / PAGE, e.div_ceil(PAGE), &written).next().is_some(),
            None => true,
        })
    }

    /// Where [`Shadow::stale_under_writes`] says yes: puts the bytes the
    /// title changed into the copy, in the ranges shaders may be writing,
    /// and only those bytes, so that what the shaders write beside them
    /// stays (`crate::host::late_exact`). For each page of such a range
    /// that the title wrote since the copy last took it, title memory as
    /// it is now is compared with what the copy held when the range was
    /// given to the shaders: the copy's CPU side for a copy in the card's
    /// memory (the changed runs go up before the next submission, each a
    /// copy of its own bytes, `runs_left` of them at most), the snapshot
    /// for the others (the changed bytes go into the copy and into the
    /// snapshot, so the compare after the card ran takes them for the
    /// title's and not the shaders').
    ///
    /// Whether the caller must still settle the flights: the journal
    /// cannot say what was written, a snapshot is missing, or `runs_left`
    /// ran out. Pages done before that stay done.
    pub(crate) fn merge_under_writes(&self, address: usize, len: usize, runs_left: &mut usize) -> bool {
        let (start, end) = (self.start as usize, (self.start + self.len) as usize);
        let (from, to) = (address.max(start), (address + len).min(end));
        if from >= to {
            return false;
        }
        let busy: Vec<(usize, usize)> = self
            .pending
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .take_while(|&&(a, _)| a < to)
            .filter(|&&(_, e)| e > from)
            .map(|&(a, e)| (a.max(from), e.min(to)))
            .collect();
        if busy.is_empty() {
            return false;
        }
        if self.watched.load(Ordering::Relaxed) == NOT_WATCHED {
            note_stale(0);
            return true;
        }
        // The declared ranges overlap (views of the title's whole heap from
        // dozens of offsets): as one range each page is asked about and
        // compared once. Every byte of it is in a declared range, and of a
        // copy in the PC's memory in the snapshot.
        // Clipping keeps the starts ordered (ties need not be ordered by end).
        let busy = if crate::watch::light() { crate::hot_ranges::coalesce_sorted(busy) } else { busy };
        let base = start / PAGE;
        let mut written = crate::submission_batch::JournalScratch::take();
        for (a, e) in busy {
            // As the refresh itself asks (`update_free`): the journal if
            // the submission's asking covered the range, else the kernel,
            // else the guards. The journal alone said nothing for copies
            // of view memory, which is guarded and not write-watched, and
            // those were all of run 99's cases: the flights were settled
            // 4-5 times a frame for "0 pages looked at".
            let after = if stage49_pending_sparse() {
                STAGE49_PENDING[0].fetch_add(1,Ordering::Relaxed);
                stage49_floor_for(&mut self.copied.lock().unwrap_or_else(|e|e.into_inner()),base,a,e)
            } else { 0 };
            let Some(mut now) = crate::watch::writes_into_after(a, e, true, after, &mut written) else {
                note_stale(1);
                return true;
            };
            let stale: Vec<usize> = {
                let mut copied = self.copied.lock().unwrap_or_else(|e| e.into_inner());
                if after != 0 && stage49_floor_for(&mut copied,base,a,e)>=after {
                    STAGE49_PENDING[1].fetch_add(1,Ordering::Relaxed);
                    STAGE49_PENDING[3].fetch_add((e.div_ceil(PAGE)-a/PAGE).saturating_sub(written.len()) as u64,Ordering::Relaxed);
                    stage49_stale_filtered(base,&copied.pages,a/PAGE,e.div_ceil(PAGE),&written)
                } else {
                    if after!=0 {
                        STAGE49_PENDING[2].fetch_add(1,Ordering::Relaxed);
                        drop(copied);
                        let Some(full) = crate::watch::writes_into(a,e,true,&mut written) else { note_stale(1); return true; };
                        now=full;
                        copied=self.copied.lock().unwrap_or_else(|e|e.into_inner());
                    }
                    stale_pages_in(base, &copied.pages, a, e, &written)
                }
            };
            if stale.is_empty() {
                continue;
            }
            // The lock of the copy's reference (the snapshot, or the
            // CPU's side of a copy in the card's memory), from before
            // title memory is read until the title's bytes are in: with
            // the copy-back on its own thread ([`relay`]) that thread
            // puts what the card wrote into title memory and into the
            // reference under the same lock, and a page read before
            // such a merge and compared after it would take the card's
            // bytes for the title's.
            let merging = self.merging.write().unwrap_or_else(|e| e.into_inner());
            let mut before = self.before.lock().unwrap_or_else(|e| e.into_inner());
            let held = if self.card.is_some() {
                // (A window with two sides is never tiled.)
                debug_assert!(self.tiled.is_none());
                self.data as usize
            } else {
                before.as_mut().map_or(0, |snapshot| snapshot.as_mut_ptr() as usize)
            };
            if held == 0 {
                note_stale(3);
                return true;
            }
            // A page's part in the range, compared and put in: the runs it
            // changed; unread if the page is not there (left as it is, and
            // looked at again next time), or over if it had too many.
            enum PageMerge {
                Unread,
                Over,
                Merged(Vec<(usize, usize)>, u64),
            }
            struct UnderSlots(Vec<std::cell::UnsafeCell<PageMerge>>);
            // SAFETY: each worker writes exclusively to its own index `i`.
            unsafe impl Sync for UnderSlots {}
            impl UnderSlots {
                unsafe fn write(&self, index: usize, value: PageMerge) {
                    // SAFETY: caller guarantees exclusive access to `index`.
                    unsafe { *self.0[index].get() = value };
                }
            }
            let left = std::sync::atomic::AtomicI64::new(*runs_left as i64);
            let over = std::sync::atomic::AtomicBool::new(false);
            let done = UnderSlots((0..stale.len()).map(|_| std::cell::UnsafeCell::new(PageMerge::Unread)).collect());
            let page_of = |i: usize| -> (usize, usize) { ((stale[i] * PAGE).max(a), ((stale[i] + 1) * PAGE).min(e)) };
            let one = |i: usize| {
                let (lo, hi) = page_of(i);
                if lo < hi && !over.load(Ordering::Relaxed) {
                    // SAFETY: the reference holds the copy's bytes at the
                    // copy's offsets, and these are in a declared range; the
                    // locks held above keep out what else writes them, and
                    // no two pages are the same.
                    let outcome = match unsafe { self.merge_page_under_writes(lo, hi - lo, held as *mut u8, &left) } {
                        Ok(Some((runs, bytes))) => PageMerge::Merged(runs, bytes),
                        Ok(None) => PageMerge::Unread,
                        Err(()) => {
                            over.store(true, Ordering::Relaxed);
                            PageMerge::Over
                        }
                    };
                    // SAFETY: index `i` is written exclusively by this worker.
                    unsafe { done.write(i, outcome) };
                }
            };
            // (Not on the threads of `wide`: the thread that waits there
            // takes whatever work comes, and a landing's takes the lock.)
            if stale.len() > 2 && under_wide() {
                let _stage = crate::timeline::span("under: merging stale pages");
                crate::land::each_under(stale.len(), &one);
            } else {
                (0..stale.len()).for_each(one);
            }
            *runs_left = left.into_inner().max(0) as usize;
            let done: Vec<PageMerge> = done.0.into_iter().map(std::cell::UnsafeCell::into_inner).collect();
            let mut total_runs = 0usize;
            for entry in &done {
                if let PageMerge::Merged(runs, _) = entry {
                    total_runs += runs.len();
                }
            }
            if total_runs > 0
                && let Some(card) = &self.card
            {
                let mut dirty = card.dirty.lock().unwrap_or_else(|e| e.into_inner());
                dirty.reserve(total_runs);
                for (i, entry) in done.iter().enumerate() {
                    let PageMerge::Merged(runs, _) = entry else {
                        continue;
                    };
                    if runs.is_empty() {
                        continue;
                    }
                    let lo = (stale[i] * PAGE).max(a);
                    let base_off = lo - start;
                    push_dirty_runs(&mut dirty, runs.iter().map(|&(r, m)| (base_off + r, base_off + r + m)));
                }
                // (Under the lock: what takes the list sees it or finds it set.)
                if !card.touched.swap(true, Ordering::AcqRel)
                    && let Some(me) = card.me.get()
                {
                    TOUCHED.lock().unwrap_or_else(|e| e.into_inner()).push(me.clone());
                }
            }
            drop(before);
            drop(merging);
            let mut pages_read = 0u64;
            let mut total_bytes = 0u64;
            {
                let mut copied = self.copied.lock().unwrap_or_else(|e| e.into_inner());
                copied.proof = None;
                for (i, entry) in done.iter().enumerate() {
                    match entry {
                        PageMerge::Unread => continue,
                        PageMerge::Over => {
                            pages_read += 1;
                            continue;
                        }
                        PageMerge::Merged(_, bytes) => {
                            pages_read += 1;
                            total_bytes += *bytes;
                        }
                    }
                    let (lo, hi) = ((stale[i] * PAGE).max(a), ((stale[i] + 1) * PAGE).min(e));
                    // Taken, if the range holds all of the page that is in the
                    // copy; else the rest of it is the refresh's, which notes
                    // only whole pages, and the page is looked at again.
                    if lo < hi && (stale[i] * PAGE).max(start) >= a && ((stale[i] + 1) * PAGE).min(end) <= e {
                        copied.mark_page(stale[i] - base, now);
                    }
                }
                self.sync_min_taken(&copied);
            }
            if pages_read > 0 {
                MERGED[0].fetch_add(pages_read, Ordering::Relaxed);
            }
            if total_runs > 0 {
                MERGED[1].fetch_add(total_runs as u64, Ordering::Relaxed);
            }
            if total_bytes > 0 {
                MERGED[2].fetch_add(total_bytes, Ordering::Relaxed);
            }
            drop(done);
            if over.into_inner() {
                note_stale(2);
                return true;
            }
        }
        false
    }

    /// Of [`Shadow::merge_under_writes`]: title memory `[lo, lo + n)`, in one
    /// page, compared with the reference, which begins at `held`, and put in.
    /// The runs that changed and their total bytes, none if it cannot be read,
    /// and an error if there were more to copy one by one than `left`.
    ///
    /// # Safety
    /// The reference holds the copy's length, and nothing else writes these
    /// bytes of it during the call.
    unsafe fn merge_page_under_writes(
        &self,
        lo: usize,
        n: usize,
        held: *mut u8,
        left: &std::sync::atomic::AtomicI64,
    ) -> Result<Option<(Vec<(usize, usize)>, u64)>, ()> {
        thread_local! {
            static TITLE: std::cell::RefCell<Vec<u8>> = const { std::cell::RefCell::new(Vec::new()) };
        }
        TITLE.with_borrow_mut(|title| {
            title.resize(PAGE, 0);
            let title = &mut title[..n];
            if !crate::host::read_into(lo as *const u8, title) {
                return Ok(None);
            }
            let at = lo - self.start as usize;
            // SAFETY: the caller's.
            let held = unsafe { std::slice::from_raw_parts_mut(held.add(at), n) };
            if self.card.is_some() {
                // Whole words go up as pairs, all of them in one
                // dispatch: only what is a copy of its own counts.
                let words_under = crate::host::words_under();
                let runs = if words_under { word_runs(lo, title, held) } else { changed_runs(title, held) };
                let copies = if words_under {
                    runs.iter().filter(|&&(r, m)| !crate::host::goes_as_words(at + r, m)).count() as i64
                } else {
                    runs.len() as i64
                };
                if copies > 0 && left.fetch_sub(copies, Ordering::Relaxed) < copies {
                    return Err(());
                }
                let was = (!runs.is_empty() && crate::host::upcheck::on()).then(|| held.to_vec());
                let mut bytes = 0u64;
                for &(r, m) in &runs {
                    held[r..r + m].copy_from_slice(&title[r..r + m]);
                    bytes += m as u64;
                }
                if let Some(was) = was {
                    // What goes up is the runs alone: the words between them
                    // are not sent, and are not looked at.
                    crate::host::upcheck::note_runs(self.id, at, &was, held, &runs, "dwords under shader writes");
                }
                return Ok(Some((runs, bytes)));
            }
            // Where the copy's bytes are: of a tiled window, in its page's
            // tile, given now if it has none (the range lies in one page);
            // a page that cannot have one is left unread, and looked at
            // again next time.
            let copy = if self.tiled.is_some() {
                match self.ensure_page(at / TILE) {
                    Some(tile) => tile.wrapping_add(at % TILE),
                    None => return Ok(None),
                }
            } else {
                self.data.wrapping_add(at)
            };
            let runs = changed_runs(title, held);
            let mut bytes = 0u64;
            for &(r, m) in &runs {
                // SAFETY: inside the copy's mapping (of a tiled window:
                // inside the page's tile). The card may be writing the copy
                // beside these bytes; they are written here and nothing
                // around them.
                unsafe { std::ptr::copy_nonoverlapping(title.as_ptr().add(r), copy.add(r), m) };
                held[r..r + m].copy_from_slice(&title[r..r + m]);
                bytes += m as u64;
            }
            Ok(Some((runs, bytes)))
        })
    }

    /// At submission: copies what changed of `[address, address + len)`
    /// since it was last copied (all of it if the memory is not
    /// write-watched). Returns the bytes copied.
    pub(crate) fn update(&self, address: usize, len: usize) -> usize {
        // In place: the card reads title memory itself.
        if self.in_place() {
            return 0;
        }
        let (start, end) = (self.start as usize, (self.start + self.len) as usize);
        let (from, to) = (address.max(start), (address + len).min(end));
        if from >= to {
            return 0;
        }
        if self.has_pending.load(Ordering::Acquire) {
            let busy = {
                let pending = self.pending.lock().unwrap_or_else(|e| e.into_inner());
                crate::hot_ranges::overlapping(&pending, from, to)
            };
            if !busy.is_empty() {
                // Around ranges shaders are writing: the gaps, each as below
                // (in the world most submissions have such ranges; copying the
                // gaps whole cost ~1 s per frame).
                // Filtering the sorted declarations preserves their order.
                let (mut at, mut bytes) = (from, 0);
                for (a, e) in busy {
                    if a > at {
                        bytes += self.update_free(at, a);
                    }
                    at = at.max(e);
                }
                if at < to {
                    bytes += self.update_free(at, to);
                }
                return bytes;
            }
        }
        self.update_free(from, to)
    }

    /// Whether [`Shadow::update`] of `[address, address + len)` would copy
    /// nothing, and knows it without asking anything
    /// (`crate::watch::nothing_new`). `false` if it would have to ask.
    pub(crate) fn nothing_new(&self, address: usize, len: usize) -> bool {
        self.nothing_new_in(&crate::watch::read_journal(), address, len)
    }

    fn sync_min_taken(&self, copied: &Copied) {
        if copied.unfilled == 0 && (self.min_taken.load(Ordering::Relaxed) == 0 || copied.pages.len() <= 64) {
            let min = copied.pages.iter().copied().min().unwrap_or(0);
            if min != 0 {
                self.min_taken.store(min, Ordering::Release);
            }
        }
    }

    /// [`Shadow::nothing_new`] using an already held [`crate::watch::JournalRead`].
    pub(crate) fn nothing_new_in(&self, j: &crate::watch::JournalRead, address: usize, len: usize) -> bool {
        if self.in_place() {
            return true;
        }
        let (start, end) = (self.start as usize, (self.start + self.len) as usize);
        let (from, to) = (address.max(start), (address + len).min(end));
        if from >= to {
            return true;
        }
        if !matches!(self.watched.load(Ordering::Relaxed), 1 | GUARDED) {
            return false;
        }
        // Around ranges shaders are writing the refresh asks gap by gap.
        if self.has_pending.load(Ordering::Acquire)
            && self.pending.lock().unwrap_or_else(|e| e.into_inner()).iter().take_while(|&&(a, _)| a < to).any(|&(_, e)| e > from)
        {
            return false;
        }
        let min_taken = self.min_taken.load(Ordering::Acquire);
        if min_taken != 0 && crate::watch::nothing_new_min(j, from, to, min_taken) {
            return true;
        }
        let mut copied = self.copied.lock().unwrap_or_else(|e| e.into_inner());
        let versioned = crate::watch::version_refresh() && to.div_ceil(PAGE) - from / PAGE >= 5;
        let certified = versioned && copied.proof.is_some_and(|(a, b, version)| {
            a <= from && to <= b && crate::watch::refresh_proof(j, from, to, version)
        });
        let same = certified || crate::watch::nothing_new_in(j, from, to, start / PAGE, &copied.pages, Self::ranged_in(&copied.ranged, from, to), copied.unfilled == 0);
        if versioned {
            VERSION_CHECKS.fetch_add(1, Ordering::Relaxed);
            if certified {
                VERSION_HITS.fetch_add(1, Ordering::Relaxed);
            } else if same {
                copied.proof = Some((from, to, crate::watch::refresh_version(j)));
            }
        }
        #[cfg(feature = "diagnostics")]
        if same {
            use crate::copystat::{C, add};
            add(C::Checked, (to - from) as u64);
            add(C::Unchanged, (to - from) as u64);
        }
        same
    }

    /// The latest asking after which a range that holds `[from, to)` was
    /// taken whole (0: none is known). The caller holds `copied`'s lock.
    fn ranged_in(ranged: &[(usize, usize, u64); 2], from: usize, to: usize) -> u64 {
        ranged.iter().filter(|r| r.0 <= from && to <= r.1).map(|r| r.2).max().unwrap_or(0)
    }

    /// [`Shadow::update`] of `[from, to)` (inside the buffer) where no
    /// shader writes.
    fn update_free(&self, from: usize, to: usize) -> usize {
        crate::lifecycle64::refresh(from,to);
        // Producer certificates are local to a backing identity and only
        // apply to a fully contained, read-only interval. Never suppress a
        // card upload, pending write, readback, or a resource's first fill.
        if !crate::final68::enabled() || !self.final68_candidate(from,to){
            return self.update_free_legacy(from,to);
        }
        let Some(token)=crate::final68::token(from,to) else{return self.update_free_legacy(from,to);};
        let proof=self.final68_proof(from,to,token);
        let had=crate::final68::held(proof);
        let mut checked=false;
        if had {
            if crate::final68::hit(proof){
                if !crate::final68::audit_room(to-from){return self.update_free_legacy(from,to);}
                checked=true;
                let equal=self.final68_compare(from,to);
                if !self.final68_valid(proof){
                    crate::final68::forget(proof);return self.update_free_legacy(from,to);
                }
                crate::final68::compared(to-from,equal,true);
                if !equal {
                    crate::final68::forget(proof);
                    // Audit mode never substitutes for the legacy refresh.
                    // In skip mode an actual mismatch is a correctness stop,
                    // not permission to quietly continue with old GPU data.
                    if crate::final68::skip(){crate::host::fail(format_args!("stage68 finality mismatch at {from:#x}+{:#x}, class {}, generation {}; disable VICTORY_STAGE68_FINALS_SKIP",to-from,token.class,token.generation));}
                    tracing::warn!(address=format_args!("{from:#x}"),bytes=to-from,class=token.class,generation=token.generation,"stage68 proposed skip rejected by byte audit");
                    crate::lifecycle64::invalidate(from,to-from);
                    return self.update_free_legacy(from,to);
                }
            }
            if crate::final68::skip() && self.final68_valid(proof){
                crate::final68::skipped(to-from);
                return 0;
            }
        }
        let copied=self.update_free_legacy(from,to);
        let after=self.final68_proof(from,to,token);
        // Never certify a failed or incomplete legacy fill. Compare against
        // the actual resident bytes once; no extra persistent byte copy.
        if self.final68_valid(after) {
            if had && checked && proof==after {
                // The audit just verified this exact backing revision.
                crate::final68::remember(after);
            } else if crate::final68::audit_room(to-from) {
                let equal=self.final68_compare(from,to);
                crate::final68::compared(to-from,equal,false);
                if equal && self.final68_valid(after){crate::final68::remember(after);crate::final68::seeded();}
                else if !equal{crate::final68::forget(after);}
            }
        }
        copied
    }

    fn final68_candidate(&self,from:usize,to:usize)->bool{
        (4096..=(8<<20)).contains(&to.saturating_sub(from)) && !self.in_place() && !self.written()
            && !self.has_pending.load(Ordering::Acquire) && !self.mapped
            && !self.changes_only.load(Ordering::Relaxed) && !self.words_kept.load(Ordering::Relaxed)
            && !crate::host::upcheck::on()
    }
    fn final68_proof(&self,from:usize,to:usize,token:crate::final68::Token)->crate::final68::Proof{
        crate::final68::Proof{id:self.id,revision:self.final68_revision.load(Ordering::Acquire),epoch:crate::final68::epoch(),from,to,token}
    }
    fn final68_valid(&self,p:crate::final68::Proof)->bool{
        self.final68_candidate(p.from,p.to) && self.final68_proof(p.from,p.to,p.token)==p
            && crate::final68::token(p.from,p.to)==Some(p.token)
            && self.final68_proof(p.from,p.to,p.token)==p
    }
    fn final68_compare(&self,from:usize,to:usize)->bool{
        const CHUNK:usize=64<<10;
        thread_local!{static SCRATCH:std::cell::RefCell<Vec<u8>>=const{std::cell::RefCell::new(Vec::new())};}
        SCRATCH.with_borrow_mut(|scratch|{
            scratch.resize(CHUNK,0);
            let mut at=from;
            while at<to{
                let offset=at-self.start as usize;
                let n=(to-at).min(CHUNK).min(TILE-offset%TILE);
                let Some(held)=self.cpu_at(offset).filter(|p|!p.is_null()) else{return false;};
                if !crate::host::read_into(at as *const u8,&mut scratch[..n]){return false;}
                // As with ordinary refreshes, these are disjoint ranges of
                // the backing, and the owner retains every populated tile.
                let resident=unsafe{std::slice::from_raw_parts(held.cast_const(),n)};
                if resident!=&scratch[..n]{return false;}
                at+=n;
            }
            true
        })
    }

    fn update_free_legacy(&self, from: usize, to: usize) -> usize {
        let began = std::time::Instant::now();
        // (Which way the range was refreshed, for [`REFRESH_PATHS`].)
        let tally = |path: usize, copied: usize| {
            let p = &REFRESH_PATHS[path];
            p[0].fetch_add(1, Ordering::Relaxed);
            p[1].fetch_add((to - from) as u64, Ordering::Relaxed);
            p[2].fetch_add(copied as u64, Ordering::Relaxed);
            p[3].fetch_add(began.elapsed().as_micros() as u64, Ordering::Relaxed);
            copied
        };
        thread_local! {
            static WRITTEN: std::cell::RefCell<Vec<(usize, u64)>> = const { std::cell::RefCell::new(Vec::new()) };
        }
        if self.watched.load(Ordering::Relaxed) != NOT_WATCHED {
            let planned = WRITTEN.with_borrow_mut(|written| {
                // Snapshot the existing exact-range certificate without holding
                // the copied lock across a journal/guard query (lock order).
                let after = if stage41_sparse_refresh() && crate::watch::light()
                    && to.div_ceil(PAGE) - from / PAGE >= 32 {
                    let copied = self.copied.lock().unwrap_or_else(|e| e.into_inner());
                    Self::ranged_in(&copied.ranged, from, to)
                } else { 0 };
                let ask = |after, written: &mut Vec<(usize, u64)>| {
                    let asking = std::time::Instant::now();
                    let answer = crate::watch::writes_into_after(from, to, true, after, written);
                    WATCH_ASKED[0].fetch_add(1, Ordering::Relaxed);
                    WATCH_ASKED[1].fetch_add(asking.elapsed().as_micros() as u64, Ordering::Relaxed);
                    answer
                };
                let now = ask(after, written)?;
                let guarded = self.watched.load(Ordering::Relaxed) == GUARDED || crate::watch::guarded(from, to);
                self.watched.store(if guarded { GUARDED } else { 1 }, Ordering::Relaxed);
                if let Some(runs) = self.plan_stale(from, to, now, written, after) {
                    if after != 0 { STAGE41_REFRESH[0].fetch_add(1, Ordering::Relaxed); }
                    return Some(runs);
                }
                // A concurrent failed tile or changed range invalidated the
                // certificate. Re-ask without filtering; no copy marks changed.
                STAGE41_REFRESH[1].fetch_add(1, Ordering::Relaxed);
                let now = ask(0, written)?;
                self.plan_stale(from, to, now, written, 0)
            });
            if let Some(runs) = planned {
                if copy_changed() {
                    self.count_changed(&runs);
                }
                let copied = self.take_all(runs);
                self.refresh_check(from, to);
                #[cfg(feature = "diagnostics")]
                {
                    use crate::copystat::{C, add};
                    add(C::Checked, (to - from) as u64);
                    add(C::Unchanged, (to - from).saturating_sub(copied) as u64);
                }
                return tally(0, copied);
            }
            self.watched.store(NOT_WATCHED, Ordering::Relaxed);
            WATCH_ASKED[2].fetch_add(1, Ordering::Relaxed);
        }
        if let Some(copied) = self.refresh_unwatched_diff(from, to) {
            return tally(1, copied);
        }
        #[cfg(feature = "diagnostics")]
        crate::copystat::add(crate::copystat::C::WholeBytes, (to - from) as u64);
        #[cfg(feature = "diagnostics")]
        let started = std::time::Instant::now();
        self.copy(from, to);
        #[cfg(feature = "diagnostics")]
        crate::copystat::whole(from, to - from, started.elapsed().as_micros() as u64);
        tally(2, to - from)
    }

    /// [`copy_changed`]: of the runs a refresh is about to copy, the bytes in
    /// 64-byte lines that differ between title memory and the copy.
    fn count_changed(&self, runs: &[(usize, usize, Taken)]) {
        const LINE: usize = 64;
        const CHUNK: usize = 4096;
        let start = self.start as usize;
        let mut title = [0u8; CHUNK];
        let (mut looked, mut changed) = (0u64, 0u64);
        for &(from, to, _) in runs {
            let mut at = from;
            while at < to {
                let n = CHUNK.min(to - at);
                let n = if self.tiled.is_some() { n.min(TILE - (at - start) % TILE) } else { n };
                if crate::host::read_into(at as *const u8, &mut title[..n]) {
                    // SAFETY: the runs lie inside the buffer (`update`), so these bytes are inside
                    // the copy's mapping, as in `refresh_check`.
                    let copy = unsafe { std::slice::from_raw_parts(self.held_at(at - start), n) };
                    looked += n as u64;
                    changed += title[..n].chunks(LINE).zip(copy.chunks(LINE)).filter(|(a, b)| a != b).map(|(a, _)| a.len() as u64).sum::<u64>();
                }
                at += n;
            }
        }
        COPY_CHANGED[0].fetch_add(looked, Ordering::Relaxed);
        COPY_CHANGED[1].fetch_add(changed, Ordering::Relaxed);
    }

    /// Diagnostic (`VICTORY_REFRESH_CHECK=1`; off by default): after a
    /// refresh of `[from, to)` that trusted the write watch or the guards,
    /// the first 256 bytes of every 64 KiB block of it are read from title
    /// memory and compared with the copy. A block that differs on three
    /// refreshes in a row was changed with nothing to tell of it (a write
    /// through another view of its pages, as DirectStorage's page
    /// destinations make) and the card reads old bytes there: said with
    /// the copy and the address. One that differs once is a write of the
    /// title's that arrived between the refresh and the look.
    fn refresh_check(&self, from: usize, to: usize) {
        static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        if !*ON.get_or_init(|| std::env::var_os("VICTORY_REFRESH_CHECK").is_some_and(|v| v == "1")) {
            return;
        }
        const SAMPLE: usize = 256;
        // Blocks found differing: how many refreshes in a row.
        static DIFFERING: Mutex<Option<std::collections::HashMap<usize, u32>>> = Mutex::new(None);
        static SAID: AtomicU64 = AtomicU64::new(0);
        let start = self.start as usize;
        let mut title = [0u8; SAMPLE];
        let mut at = from;
        while at < to {
            let n = SAMPLE.min(to - at);
            // A tiled window is read page by page: the sample stops at its
            // page's end.
            let n = if self.tiled.is_some() { n.min(TILE - (at - start) % TILE) } else { n };
            if crate::host::read_into(at as *const u8, &mut title[..n]) {
                // SAFETY: `[from, to)` lies inside the buffer (`update`),
                // so these bytes are inside the copy's mapping (of a tiled
                // window: inside one page's tile, or zeros).
                let copy = unsafe { std::slice::from_raw_parts(self.held_at(at - start), n) };
                let mut map = DIFFERING.lock().unwrap_or_else(|e| e.into_inner());
                let map = map.get_or_insert_with(Default::default);
                if copy == &title[..n] {
                    map.remove(&at);
                } else {
                    let times = map.entry(at).or_insert(0);
                    *times += 1;
                    if *times == 3 {
                        let said = SAID.fetch_add(1, Ordering::Relaxed) + 1;
                        if said <= 64 || said.is_power_of_two() {
                            tracing::warn!(
                                said,
                                copy = self.id,
                                copy_start = format_args!("{start:#x}"),
                                copy_bytes = self.len,
                                address = format_args!("{at:#x}"),
                                refreshed = format_args!("{from:#x}..{to:#x}"),
                                on_the_card = self.card.is_some(),
                                window = self.window,
                                "a host copy of title memory is stale after its refresh, three times in a row: the memory changed with nothing to tell of it (VICTORY_REFRESH_CHECK=1)"
                            );
                        }
                    }
                }
            }
            // The first bytes of the next 64 KiB block.
            at = (at / PAGE + 1) * PAGE;
        }
    }

    /// Computes stale sub-runs of `[from, to)` written after their last copy
    /// (`written`: last writes by page, in page order; `now`: this asking) and
    /// marks whole taken pages up to date. Runs are returned so `WRITTEN` and
    /// `PARTS` borrows are dropped before [`Self::take_all`].
    fn plan_stale(&self, from: usize, to: usize, now: u64, written: &[(usize, u64)], filtered_after: u64) -> Option<Vec<(usize, usize, Taken)>> {
        thread_local! {
            static PARTS: std::cell::RefCell<Vec<u16>> = const { std::cell::RefCell::new(Vec::new()) };
        }
        let mut copied = self.copied.lock().unwrap_or_else(|e| e.into_inner());
        let ranged = if crate::watch::light() { Self::ranged_in(&copied.ranged, from, to) } else { 0 };
        if filtered_after != 0 && ranged < filtered_after { return None; }
        copied.proof = None;
        let pages = to.div_ceil(PAGE) - from / PAGE;
        let sparse = stage41_sparse_refresh() && (ranged != 0 || copied.unfilled == 0) && written.len() < pages;
        let (runs, again_at) = stale_runs(&mut copied, self.start as usize, (self.start + self.len) as usize,
            from, to, now, ranged, written, sparse);
        if sparse {
            STAGE41_REFRESH[2].fetch_add(1, Ordering::Relaxed);
            STAGE41_REFRESH[3].fetch_add((pages - written.len()) as u64, Ordering::Relaxed);
        }
        if crate::watch::light() {
            // All of the range is in the copy as of this asking.
            copied.ranged[0] = (from, to, now);
            if to - from >= copied.ranged[1].1 - copied.ranged[1].0 {
                copied.ranged[1] = (from, to, now);
            }
        }
        self.sync_min_taken(&copied);
        drop(copied);
        // Of a marked copy, the pages taken before the marking, back for the first time since:
        // compared by dwords (fix/kept-first-answer).
        let kept_at = if self.words_kept.load(Ordering::Relaxed) { self.kept_at.load(Ordering::Relaxed) } else { 0 };
        let before: Vec<usize> = again_at.iter().filter(|&&(_, taken)| taken <= kept_at).map(|&(page, _)| page).collect();
        Some(if again_at.is_empty() {
            runs
        } else {
            let runs = PARTS.with_borrow_mut(|parts| {
                crate::watch::parts_written_into(&again_at, parts);
                by_parts(runs, &again_at, parts)
            });
            if before.is_empty() { runs } else { compared_before(runs, &before) }
        })
    }

    /// [`Shadow::take`] of `runs` (from, to, known), on several threads if
    /// they are long: the big heap's copy has some 4 MB of them in each of
    /// 14 refreshes a frame, on one thread while the others had nothing.
    fn take_all(&self, runs: Vec<(usize, usize, Taken)>) -> usize {
        const LONG: usize = 1 << 20;
        const PART: usize = 256 << 10;
        let bytes = runs.iter().map(|r| r.1 - r.0).sum();
        if bytes < LONG || !crate::watch::light() {
            for (from, to, known) in runs {
                self.take(from, to, known);
            }
            return bytes;
        }
        let mut parts = Vec::with_capacity(bytes / PART + runs.len());
        for (from, to, known) in runs {
            let mut at = from;
            while at < to {
                // Whole pages to a part.
                let next = ((at / PAGE) * PAGE + PART).min(to);
                parts.push((at, next, known));
                at = next;
            }
        }
        let this = std::ptr::from_ref(self) as usize;
        wide_each(parts.len(), move |i| {
            // SAFETY: `wide_each` returns when every part is done, before
            // the borrow of `self` ends. The parts lie apart.
            let this = unsafe { &*(this as *const Shadow) };
            let (from, to, known) = parts[i];
            this.take(from, to, known);
        });
        bytes
    }

    /// What shaders wrote in `[from, to)` (offsets) was put into title memory.
    fn note_landing(&self, from: usize, to: usize) {
        let first = self.start as usize / KERNEL_PAGE;
        let pages = (self.start as usize + from) / KERNEL_PAGE - first..(self.start as usize + to).div_ceil(KERNEL_PAGE) - first;
        let mut bits = self.landings.lock().unwrap_or_else(|e| e.into_inner());
        if bits.is_empty() {
            let all = (self.start + self.len).div_ceil(KERNEL_PAGE as u64) as usize - first;
            bits.resize(all.div_ceil(64), 0);
        }
        for page in pages {
            bits[page / 64] |= 1 << (page % 64);
        }
        self.landing.store(true, Ordering::Release);
    }

    /// [`Shadow::take`] of `[from, to)`, which the copy held before and which
    /// is written since: where it may be only the landing that wrote it, the
    /// 4 KiB that title memory and the CPU's side have alike are left as they
    /// are, and nothing of them is sent ([`land_echo`]).
    fn take_landed(&self, from: usize, to: usize) -> usize {
        thread_local! {
            static TITLE: std::cell::RefCell<Vec<u8>> = const { std::cell::RefCell::new(Vec::new()) };
        }
        // (Only of copies with two sides, which are never tiled: `take`.)
        debug_assert!(self.tiled.is_none());
        let start = self.start as usize;
        let first = start / KERNEL_PAGE;
        // Runs of pages noted, and not noted (any more).
        let mut runs: Vec<(usize, usize, bool)> = Vec::new();
        {
            let mut bits = self.landings.lock().unwrap_or_else(|e| e.into_inner());
            let mut at = from;
            while at < to {
                let next = ((at / KERNEL_PAGE + 1) * KERNEL_PAGE).min(to);
                let page = at / KERNEL_PAGE - first;
                let noted = bits.get(page / 64).is_some_and(|word| word >> (page % 64) & 1 != 0);
                // (A page looked at in part is looked at again.)
                if noted && next - at == KERNEL_PAGE {
                    bits[page / 64] &= !(1 << (page % 64));
                }
                match runs.last_mut() {
                    Some(last) if last.2 == noted && next - last.0 <= PAGE => last.1 = next,
                    _ => runs.push((at, next, noted)),
                }
                at = next;
            }
        }
        TITLE.with_borrow_mut(|title| {
            for (from, to, noted) in runs {
                if !noted {
                    self.copy(from, to);
                    continue;
                }
                title.resize(to - from, 0);
                // (Pages that are not there read as zeros.)
                crate::host::copy_mapped(title.as_mut_ptr(), from as *const u8, to - from, false);
                let mut at = from;
                while at < to {
                    let next = ((at / KERNEL_PAGE + 1) * KERNEL_PAGE).min(to);
                    let title = &title[at - from..next - from];
                    // SAFETY: inside the mapping of the copy's CPU side, which
                    // nothing else reads or writes there: no shader's range
                    // holds it, and the parts of a refresh lie apart.
                    let held = unsafe { std::slice::from_raw_parts_mut(self.data.add(at - start), next - at) };
                    if title == held {
                        ECHO[0].fetch_add((next - at) as u64, Ordering::Relaxed);
                    } else {
                        ECHO[1].fetch_add((next - at) as u64, Ordering::Relaxed);
                        held.copy_from_slice(title);
                        self.changed(at - start, next - start);
                        self.card_changed(at - start, next - start);
                    }
                    at = next;
                }
            }
        });
        to - from
    }

    /// Copies title memory `[from, to)` (inside the buffer) into the copy;
    /// `known`: the copy held it before ([`send_changed`]).
    fn take(&self, from: usize, to: usize, taken: Taken) -> usize {
        let known = taken.known();
        thread_local! {
            /// A page of title memory, as read.
            static TITLE: std::cell::RefCell<Vec<u8>> = const { std::cell::RefCell::new(Vec::new()) };
            static RUNS: std::cell::RefCell<Vec<(usize, usize)>> = const { std::cell::RefCell::new(Vec::new()) };
        }
        let Some(card) = self.card.as_ref().filter(|_| self.changes_only.load(Ordering::Relaxed) || send_changed()) else {
            if known && self.card.is_some() && self.landing.load(Ordering::Acquire) && land_echo() && !crate::host::upcheck::on() {
                return self.take_landed(from, to);
            }
            return self.copy(from, to);
        };
        // (A copy with two sides is never tiled.)
        debug_assert!(self.tiled.is_none());
        let words_kept = self.words_kept.load(Ordering::Relaxed);
        let whole = goes_whole(known, card.before.get().is_some(), words_kept);
        let start = self.start as usize;
        let mut stat_checked = 0u64;
        let mut stat_unchanged = 0u64;
        let mut stat_copied = 0u64;
        let mut stat_runs = 0u64;
        TITLE.with_borrow_mut(|title| {
            RUNS.with_borrow_mut(|runs| {
                title.resize(PAGE, 0);
                let mut at = from;
                while at < to {
                    let n = (PAGE - at % PAGE).min(to - at);
                    let title = &mut title[..n];
                    // (Pages that are not there read as zeros.)
                    crate::host::copy_mapped(title.as_mut_ptr(), at as *const u8, n, false);
                    // SAFETY: inside the mapping of the copy's CPU side, which
                    // nothing else reads or writes there (the card copies from
                    // it): no shader's range holds it, and the parts of a
                    // refresh lie apart.
                    let held = unsafe { std::slice::from_raw_parts_mut(self.data.add(at - start), n) };
                    let was = crate::host::upcheck::on().then(|| held.to_vec());
                    if whole {
                        runs.clear();
                        runs.push((0, n));
                    } else {
                        word_runs_into(at, held, title, runs);
                        // Part by part where the kernel named the 4 KiB parts
                        // written (the run is cut to them), else page by page
                        // ([`Taken::reset_unit`]): one written with no dword
                        // changed goes up whole.
                        if words_kept && known && taken != Taken::Compared {
                            let unit = taken.reset_unit();
                            let mut whole_parts: Vec<(usize, usize)> = Vec::new();
                            let mut p = at;
                            while p < at + n {
                                let q = ((p / unit + 1) * unit).min(at + n);
                                let (a, b) = (p - at, q - at);
                                let changed = runs.iter().filter(|&&(r, len)| r < b && a < r + len).count();
                                if resent_whole(words_kept, whole, known, changed) {
                                    whole_parts.push((a, b - a));
                                }
                                p = q;
                            }
                            if !whole_parts.is_empty() {
                                WORDS_KEPT[3].fetch_add(whole_parts.len() as u64, Ordering::Relaxed);
                                runs.extend(whole_parts);
                                runs.sort_unstable();
                            }
                        }
                    }
                    for &(a, len) in runs.iter() {
                        held[a..a + len].copy_from_slice(&title[a..a + len]);
                    }
                    self.changed_runs(at - start, runs);
                    self.card_changed_runs(runs.iter().map(|&(a, len)| (at - start + a, at - start + a + len)));
                    if let Some(was) = was {
                        // What goes up: the runs alone (a page taken whole is
                        // one run).
                        let path = if whole { "a page never taken, whole" } else { "dwords the title changed" };
                        crate::host::upcheck::note_runs(self.id, at - start, &was, held, runs, path);
                    }
                    stat_checked += n as u64;
                    if runs.is_empty() {
                        stat_unchanged += n as u64;
                    } else {
                        stat_copied += runs.iter().map(|r| r.1 as u64).sum::<u64>();
                        stat_runs += runs.len() as u64;
                    }
                    at += n;
                }
            });
        });
        if words_kept {
            WORDS_KEPT[1].fetch_add(stat_checked, Ordering::Relaxed);
            WORDS_KEPT[2].fetch_add(stat_copied, Ordering::Relaxed);
        }
        SEND[0].fetch_add(stat_checked, Ordering::Relaxed);
        if stat_unchanged > 0 {
            SEND[1].fetch_add(stat_unchanged, Ordering::Relaxed);
        }
        if stat_copied > 0 {
            SEND[2].fetch_add(stat_copied, Ordering::Relaxed);
            SEND[3].fetch_add(stat_runs, Ordering::Relaxed);
        }
        to - from
    }

    /// Copies title memory `[from, to)`, cut to the buffer, into the copy.
    fn copy(&self, from: usize, to: usize) -> usize {
        let (start, end) = (self.start as usize, (self.start + self.len) as usize);
        let (from, to) = (from.max(start), to.min(end));
        if self.tiled.is_some() {
            self.copy_tiled(from, to);
            // After the bytes are in: a snapshot taken meanwhile is not current.
            self.changed(from - start, to - start);
            return to - from;
        }
        // SAFETY: inside the mapping (`from` and `to` are within the buffer).
        let at = unsafe { self.data.add(from - start) };
        if self.card.is_some() && from < to && crate::host::upcheck::on() {
            for_pieces_of(from - start, to - start, |a, b| {
                let was = self.card_held(a, b - a);
                // SAFETY: inside the mapping, as above.
                crate::host::copy_mapped(unsafe { self.data.add(a) }, (start + a) as *const u8, b - a, false);
                crate::host::upcheck::note(self.id, a, &was, &self.card_held(a, b - a), "a range copied whole");
            });
        } else {
            crate::host::copy_mapped(at, from as *const u8, to - from, false);
        }
        // After the bytes are in: a snapshot taken meanwhile is not current.
        self.changed(from - start, to - start);
        self.card_changed(from - start, to - start);
        to - from
    }

    /// Where the CPU reaches offset `offset` of the copy: of a tiled window
    /// ([`windows_tiled`]) inside its page's tile, valid to the page's end,
    /// and none if the page has no tile (it reads zeros); of any other copy
    /// inside its mapping. The caller keeps `offset` inside the copy.
    fn cpu_at(&self, offset: usize) -> Option<*mut u8> {
        if self.native65{crate::wc65::stop("unexpected CPU mapping",self.start+offset as u64,1);}
        if self.fed(){crate::heapfeed::stop("unexpected CPU access to native feed backing",self.start+offset as u64,1);}
        let Some(tiled) = &self.tiled else {
            return Some(self.data.wrapping_add(offset));
        };
        let tile = tiled.cpu.get(offset / TILE)?.load(Ordering::Acquire);
        (!tile.is_null()).then(|| tile.wrapping_add(offset % TILE))
    }

    /// [`Shadow::cpu_at`] for reading: zeros where a tiled window's page has
    /// no tile. Of a tiled window, valid to the end of the page.
    fn held_at(&self, offset: usize) -> *const u8 {
        match self.cpu_at(offset) {
            Some(at) => at.cast_const(),
            None => ZEROS.as_ptr().wrapping_add(offset % TILE),
        }
    }

    /// Of a tiled window: page `page` gets a tile if it has none, and the
    /// tile's 64 KiB as the CPU reaches them are returned (where the page's
    /// bytes are written). Several threads may ask for the same page at
    /// once (the parts of a refresh): the first takes the tile under the
    /// lock, the others find it. The tile's mapping into the buffer is only
    /// asked for here (`crate::tilepool::queue_map`); the thread that
    /// submits issues it before the next lists go to the queue
    /// (`crate::tilepool::map_pending`), and the CPU may write the tile
    /// before that. None if this is no tiled window, or if the page has no
    /// tile and none could be had (counted; it reads zeros).
    fn ensure_page(&self, page: usize) -> Option<*mut u8> {
        let result = self.ensure_page_new(page).map(|(at, _)| at);
        if result.is_none() && stage50_plain_sparse() {
            // A stable GPU address has already escaped. There is no safe
            // replacement at this point; do not silently discard a write.
            crate::host::fail(format_args!("stage50 sparse page admission failed after binding: {:#x}, page {page}",self.start));
        }
        result
    }

    // Reserve every missing page before publishing any new mapping, while
    // the tile table excludes other admissions to this owner. The lock is
    // not taken on the common already-populated path. All tile pointers
    // remain valid until the shadow dies.
    fn stage50_admit_pages(&self, range: std::ops::Range<usize>) -> Option<usize> {
        self.stage51_admit_pages_with(range,crate::tilepool::reserve_tiles)
    }

    #[cfg(test)]
    fn stage50_admit_pages_with(&self, range: std::ops::Range<usize>, mut take: impl FnMut(crate::tilepool::Kind) -> Option<crate::tilepool::Tile>) -> Option<usize> {
        self.stage51_admit_pages_with(range,|kind,n|crate::tilepool::stage45_reserve_all(n,||take(kind),crate::tilepool::return_unpublished))
    }

    fn stage51_admit_pages_with(&self, range: std::ops::Range<usize>, reserve: impl FnOnce(crate::tilepool::Kind,usize) -> Option<Vec<crate::tilepool::Tile>>) -> Option<usize> {
        let tiled = self.tiled.as_ref()?;
        if range.start > range.end || range.end > tiled.cpu.len() { return None; }
        if range.clone().all(|page| !tiled.cpu[page].load(Ordering::Acquire).is_null()) { return Some(0); }
        let mut slots = tiled.tiles.lock().unwrap_or_else(|e|e.into_inner());
        let missing: Vec<_> = range.filter(|&page|slots[page].is_none()).collect();
        if missing.is_empty() { return Some(0); }
        STAGE50_SPARSE[3].fetch_add(1,Ordering::Relaxed);
        let Some(new) = reserve(tiled.kind,missing.len()) else {
            tiled.failed.fetch_add(missing.len() as u64,Ordering::Relaxed);
            TILED_PAGES[0].fetch_add(missing.len() as u64,Ordering::Relaxed);
            STAGE50_SPARSE[5].fetch_add(1,Ordering::Relaxed);
            return None;
        };
        crate::tilepool::queue_maps(&self.buffer,missing.iter().zip(&new).map(|(&page,tile)|(page as u32,tile)));
        let count=missing.len();
        for (page,tile) in missing.into_iter().zip(new) {
            let ptr=tile.cpu();
            slots[page]=Some(tile);
            tiled.cpu[page].store(ptr,Ordering::Release);
        }
        let bytes=count as u64*TILE as u64;
        TILED[tiled_at(tiled.kind)][2].fetch_add(bytes,Ordering::Relaxed);
        if tiled.kind==crate::tilepool::Kind::Mapped {
            WINDOW_MAPPED_BYTES.fetch_add(bytes,Ordering::Relaxed);
            if let Some(reserve)=&tiled.reserve { reserve.use_up(bytes); }
        }
        STAGE50_SPARSE[4].fetch_add(count as u64,Ordering::Relaxed);
        Some(count)
    }

    /// [`Shadow::ensure_page`], and whether the tile was taken by this call
    /// (not had already).
    fn ensure_page_new(&self, page: usize) -> Option<(*mut u8, bool)> {
        let tiled = self.tiled.as_ref()?;
        let cpu = tiled.cpu.get(page)?;
        let there = cpu.load(Ordering::Acquire);
        if !there.is_null() {
            return Some((there, false));
        }
        if stage50_plain_sparse() {
            let n=self.stage50_admit_pages(page..page+1)?;
            return Some((cpu.load(Ordering::Acquire), n!=0));
        }
        let mut tiles = tiled.tiles.lock().unwrap_or_else(|e| e.into_inner());
        let slot = tiles.get_mut(page)?;
        if let Some(tile) = slot {
            return Some((tile.cpu(), false));
        }
        let Some(tile) = crate::tilepool::take(tiled.kind) else {
            tiled.failed.fetch_add(1, Ordering::Relaxed);
            TILED_PAGES[0].fetch_add(1, Ordering::Relaxed);
            return None;
        };
        crate::tilepool::queue_map(&self.buffer, page as u32, Some(&tile));
        let at = tile.cpu();
        *slot = Some(tile);
        cpu.store(at, Ordering::Release);
        TILED[tiled_at(tiled.kind)][2].fetch_add(TILE as u64, Ordering::Relaxed);
        // A tile in card memory the CPU maps is card memory in use, and
        // counts under `VICTORY_WINDOWS_BAR_MB` from now; it uses up as much
        // of what was kept for the window, if anything is left.
        if tiled.kind == crate::tilepool::Kind::Mapped {
            WINDOW_MAPPED_BYTES.fetch_add(TILE as u64, Ordering::Relaxed);
            if let Some(reserve) = &tiled.reserve {
                reserve.use_up(TILE as u64);
            }
        }
        Some((at, true))
    }

    /// Of a tiled window: page `page` could not have a tile, so the bytes
    /// of title memory meant for it were left out. What says it was copied
    /// is undone, so that the next refresh tries it again: its mark in
    /// `copied` (and the count of pages never copied), the ranges taken
    /// whole that hold any of it, and `min_taken`.
    fn page_failed(&self, page: usize) {
        if crate::final68::enabled(){self.final68_revision.fetch_add(1,Ordering::Release);}
        let start = self.start as usize;
        let (lo, hi) = (start + page * TILE, start + (page + 1) * TILE);
        let mut copied = self.copied.lock().unwrap_or_else(|e| e.into_inner());
        let copied = &mut *copied;
        // (`copied.pages` counts pages from the one `start` lies in, which
        // is page 0 of a tiled window.)
        copied.mark_page(page,0);
        for range in &mut copied.ranged {
            if range.0 < hi && lo < range.1 {
                *range = (0, 0, 0);
            }
        }
        self.min_taken.store(0, Ordering::Release);
    }

    /// [`Shadow::copy`] of title memory `[from, to)` (inside the buffer) into
    /// a tiled window, page by page: each page gets its tile first
    /// ([`Shadow::ensure_page`]); a page that cannot have one is left out
    /// and tried again at the next refresh ([`Shadow::page_failed`]).
    fn copy_tiled(&self, from: usize, to: usize) {
        let start = self.start as usize;
        if stage50_plain_sparse() && from<to && self.stage50_admit_pages((from-start)/TILE..(to-start).div_ceil(TILE)).is_none() {
            crate::host::fail(format_args!("stage50 sparse refresh admission failed after binding: {:#x}, {from:#x}..{to:#x}",self.start));
        }
        let mut at = from;
        while at < to {
            let offset = at - start;
            let n = (TILE - offset % TILE).min(to - at);
            match self.ensure_page(offset / TILE) {
                // SAFETY: `n` bytes from the offset in the page stay inside
                // the tile's 64 KiB.
                Some(tile) => crate::host::copy_mapped(unsafe { tile.add(offset % TILE) }, at as *const u8, n, false),
                None => self.page_failed(offset / TILE),
            }
            at += n;
        }
    }

    /// Copies `n` bytes of the copy from offset `at` to `to`: of a tiled
    /// window page by page, zeros where a page has no tile.
    ///
    /// # Safety
    /// `[at, at + n)` lies inside the copy, `to` holds `n` bytes, and the
    /// two do not overlap.
    unsafe fn read_copy(&self, at: usize, to: *mut u8, n: usize) {
        if self.native65{crate::wc65::stop("unexpected CPU copy",self.start+at as u64,n as u64);}
        if self.fed(){crate::heapfeed::stop("unexpected CPU copy from feed backing",self.start+at as u64,n as u64);}
        if self.tiled.is_none() {
            // SAFETY: the caller's.
            unsafe { std::ptr::copy_nonoverlapping(self.data.add(at), to, n) };
            return;
        }
        for_pieces_of(at, at + n, |a, b| {
            // SAFETY: the caller's; a piece lies in one page, as a tiled
            // window starts on a 64 KiB line.
            unsafe { std::ptr::copy_nonoverlapping(self.held_at(a), to.add(a - at), b - a) };
        });
    }

    /// Of a tiled window, at submission ([`Shadow::writing`]): shaders write
    /// `[address, address + len)`, so each of its pages gets its tile before
    /// the lists go to the card (a write to a page without one is dropped).
    /// Counted for the memory line, and said the first time.
    fn tiled_written(&self, address: usize, len: usize) {
        let (from, to) = self.inside(address, len);
        if from >= to {
            return;
        }
        if stage50_plain_sparse() {
            let n=self.stage50_admit_pages(from/TILE..to.div_ceil(TILE)).unwrap_or_else(||
                crate::host::fail(format_args!("stage50 sparse GPU-write admission failed after binding: {:#x}, {from:#x}..{to:#x}",self.start)));
            TILED_PAGES[1].fetch_add(n as u64,Ordering::Relaxed);
            return;
        }
        static SAID: std::sync::Once = std::sync::Once::new();
        SAID.call_once(|| {
            tracing::warn!(
                "shaders write a tiled window (VICTORY_WINDOWS_TILED): its pages get tiles before the lists run, and what they \
                 wrote is looked for page by page"
            );
        });
        for page in from / TILE..=(to - 1) / TILE {
            match self.ensure_page_new(page) {
                // Counted only when the page got its tile now.
                Some((_, true)) => {
                    TILED_PAGES[1].fetch_add(1, Ordering::Relaxed);
                }
                Some((_, false)) => {}
                // No tile: unlike a page a refresh leaves out, which the
                // next refresh fills, what the shaders write to it is lost
                // (it reads zeros). Counted apart, and said once.
                None => {
                    TILED_PAGES[2].fetch_add(1, Ordering::Relaxed);
                    static LOST: std::sync::Once = std::sync::Once::new();
                    LOST.call_once(|| {
                        tracing::warn!(
                            "shader writes to a tiled page without a tile: dropped (VICTORY_WINDOWS_TILED; no tile could be had)"
                        );
                    });
                }
            }
        }
    }

    /// Whether shaders read and write this copy in the card's own memory
    /// ([`cards`]).
    pub(crate) fn carded(&self) -> bool {
        self.card.is_some()
    }

    /// Shaders store in it what is not declared: from here on only the dwords
    /// the title changes go up ([`by_address`]).
    pub(crate) fn keep_stores(&self) {
        self.changes_only.store(true, Ordering::Relaxed);
    }

    /// What shaders write in it is left on the card, or was found written
    /// through a view nobody declared: with [`card_words_kept`], a copy in
    /// the card's memory goes up by the dwords the title changes from here
    /// on, as with [`Shadow::keep_stores`]; counted once.
    pub(crate) fn keep_card_words(&self) {
        if self.card.is_some() && card_words_kept(self.len) && !self.words_kept.swap(true, Ordering::Relaxed) {
            self.kept_at.store(crate::watch::last_asking(), Ordering::Relaxed);
            self.changes_only.store(true, Ordering::Relaxed);
            WORDS_KEPT[0].fetch_add(1, Ordering::Relaxed);
        }
    }

    /// Offsets `[from, to)` go up again whole, as the CPU's side has them.
    pub(crate) fn resend(&self, from: usize, to: usize) {
        self.card_changed(from, to);
    }

    /// The CPU side's bytes at offsets `[from, to)` changed: they go to the
    /// card's side before the next submission.
    fn card_changed(&self, from: usize, to: usize) {
        self.card_changed_runs(std::iter::once((from, to)));
    }

    /// [`Shadow::card_changed`] of each of `runs`.
    fn card_changed_runs(&self, runs: impl Iterator<Item = (usize, usize)>) {
        let Some(card) = &self.card else {
            return;
        };
        let mut runs = runs.filter(|r| r.0 < r.1).peekable();
        if runs.peek().is_none() {
            return;
        }
        let mut dirty = card.dirty.lock().unwrap_or_else(|e| e.into_inner());
        push_dirty_runs(&mut dirty, runs);
        // (Under the lock: what takes the list sees it or finds it set.)
        if !card.touched.swap(true, Ordering::AcqRel)
            && let Some(me) = card.me.get()
        {
            TOUCHED.lock().unwrap_or_else(|e| e.into_inner()).push(me.clone());
        }
    }

    /// Whether shaders were ever declared to write it.
    pub(crate) fn written(&self) -> bool {
        self.written.load(Ordering::Relaxed)
    }

    /// `bytes` were put into title memory at `address`, and the submission
    /// being prepared copies the same to the copy at that copy's place in its
    /// list: the reference (the CPU's side of a copy in the card's memory, the
    /// snapshot) takes them and nothing is sent. What the card makes of them
    /// is then what differs from them when the submission has run. The range
    /// is declared written by it, and its sends are taken.
    pub(crate) fn placed_copy(&self, address: usize, bytes: &[u8]) {
        let (from, to) = self.inside(address, bytes.len());
        if self.native65 && from<to{crate::wc65::stop("unexpected placed CPU copy",address as u64,bytes.len() as u64);}
        if from >= to || self.in_place() {
            return;
        }
        if unwatched::candidate_size(self.len) && unwatched::enabled() {
            self.unwatched_baseline.exclude();
        }
        let bytes = &bytes[self.start as usize + from - address..][..to - from];
        let _merging = self.merging.write().unwrap_or_else(|e| e.into_inner());
        if self.card.is_some() {
            // (A copy with two sides is never tiled.)
            debug_assert!(self.tiled.is_none());
            // SAFETY: inside the mapping of the CPU's side, in a range no
            // refresh writes; the lock keeps the landing out.
            unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), self.data.add(from), bytes.len()) };
        } else if let Some(snapshot) = self.before.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
            snapshot.commit(from, to);
            // SAFETY: the snapshot's allocation holds the copy's length.
            unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), snapshot.as_mut_ptr().add(from), bytes.len()) };
        }
        self.changed(from, to);
    }

    /// Of a copy in the card's memory: where its CPU side is.
    pub(crate) fn card_data(&self) -> *const u8 {
        // (A copy with two sides is never tiled.)
        debug_assert!(self.tiled.is_none());
        self.data
    }

    /// Diagnostics: of a copy in the card's memory, what its CPU side holds
    /// at offsets `[at, at + len)` (cut to the copy).
    pub(crate) fn card_held(&self, at: usize, len: usize) -> Vec<u8> {
        let to = (at + len).min(self.len as usize);
        if self.card.is_none() || at >= to {
            return Vec::new();
        }
        // SAFETY: inside the mapping; the caller holds the submission lock,
        // under which it is written but for what is being landed.
        unsafe { std::slice::from_raw_parts(self.data.add(at).cast_const(), to - at) }.to_vec()
    }

    /// Diagnostics: the offsets whose bytes have not gone to the card's side
    /// yet.
    pub(crate) fn card_dirty_now(&self) -> Vec<(usize, usize)> {
        self.card.as_ref().map_or_else(Vec::new, |c| c.dirty.lock().unwrap_or_else(|e| e.into_inner()).clone())
    }

    /// Of a copy in the card's memory: the CPU's side (PC memory), the
    /// card side's bytes from before if made yet, and their size.
    pub(crate) fn card_sides(&self) -> Option<(&ID3D12Resource, Option<&ID3D12Resource>, u64)> {
        let card = self.card.as_ref()?;
        let before = card.before.get().map(|(b, _)| b);
        Some((&card.staging, before, card.size))
    }

    /// Lock-free check for whether this card copy has its hash-comparison
    /// `before` buffer created.
    #[inline]
    pub(crate) fn card_has_before(&self) -> bool {
        self.card.as_ref().is_some_and(|c| c.before.get().is_some())
    }

    /// Lock-free cached GPU virtual address of this card copy's `before`
    /// hash buffer, if created.
    #[inline]
    pub(crate) fn card_before_gpu(&self) -> Option<u64> {
        self.card.as_ref()?.before.get().map(|&(_, gpu)| gpu)
    }

    /// Queue-ordered selective initialization and update of hash baselines.
    /// A page's first declared write needs a baseline, but pages that never
    /// have declared writes need none. Subsequent uploads update only known
    /// baselines. No picked-write discovery may use this policy.
    pub(crate) fn card_hash_needs_baseline(&self, ranges:&[(usize,usize)]) -> bool {
        let Some(card) = &self.card else { return false; };
        if card.before.get().is_none() { return false; }
        let known = card.hash_known.lock().unwrap_or_else(|e|e.into_inner());
        ranges.iter().filter_map(|&(a,b)|self.card_span(a,b)).any(|r|
            known.get(r.first as usize..(r.first+r.pieces) as usize).is_none_or(|p|p.iter().any(|b| !*b)))
    }
    pub(crate) fn lazy_hash_runs(&self, requested: &[(usize,usize)], uploads: &[(usize,usize)]) -> Vec<CardSpan> {
        let Some(card) = &self.card else { return Vec::new(); };
        if card.before.get().is_none() { return Vec::new(); }
        let whole = self.card_run(0, usize::MAX);
        let mut known = card.hash_known.lock().unwrap_or_else(|e|e.into_inner());
        known.resize(whole.pieces as usize,false);
        let requested = joined_piece_runs(requested.iter().filter_map(|&(a,b)|self.card_span(a,b)).collect());
        let uploads = joined_piece_runs(uploads.iter().filter(|&&(a,b)| a<b).map(|&(a,b)|self.card_run(a,b)).collect());
        let runs = lazy_hash_selection(&mut known, &requested, &uploads);
        runs
    }

    /// Shader writes are declared for a copy in the card's memory: makes
    /// its "before" twin with `make` (bytes to buffer) if it has none.
    /// Whether one was made now: the caller fills it, whole, from the
    /// card's side before the submission's lists run. Without one (no
    /// memory) every piece of a declared range is fetched.
    pub(crate) fn card_make_before(&self, make: impl FnOnce(u64) -> Option<ID3D12Resource>) -> bool {
        let Some(card) = &self.card else {
            return false;
        };
        if card.before.get().is_some() {
            return false;
        }
        let _lock = card.before_lock.lock().unwrap_or_else(|e| e.into_inner());
        if card.before.get().is_some() {
            return false;
        }
        let Some(buf) = make(card.size) else {
            return false;
        };
        // SAFETY: `buf` is a live D3D12 buffer created by `make`.
        let gpu = unsafe { buf.GetGPUVirtualAddress() };
        let _ = card.before.set((buf, gpu));
        CARD_BYTES[1].fetch_add(card_hash_bytes(card.size), Ordering::Relaxed);
        true
    }

    /// The declared range `[address, end)` as the compare on the card
    /// takes it; `None` if none of it lies in the copy.
    pub(crate) fn card_span(&self, address: usize, end: usize) -> Option<CardSpan> {
        let (from, to) = self.inside(address, end.saturating_sub(address));
        (from < to).then(|| card_span_of(self.start as usize, from, to))
    }

    /// The pieces that hold offsets `[from, to)` of the copy (cut to it),
    /// as the card's hashing takes them.
    pub(crate) fn card_run(&self, from: usize, to: usize) -> CardSpan {
        let to = to.min(self.len as usize);
        card_span_of(self.start as usize, from.min(to.saturating_sub(1)), to)
    }

    /// The offsets of piece `i` of `span` that lie in the span.
    pub(crate) fn card_piece(&self, span: &CardSpan, i: u32) -> (usize, usize) {
        card_piece_of(self.start as usize, self.len as usize, span, i)
    }

    /// The piece that holds offset `at`.
    pub(crate) fn card_piece_of(&self, at: usize) -> u32 {
        self.pieces(at, at + 1).start as u32
    }

    /// The offsets the compare on the card hashes of a piece: what lies of
    /// it in the card's buffer (which may be longer than the copy), widened
    /// to 16 bytes.
    pub(crate) fn card_hashed(&self, piece: u32) -> (usize, usize) {
        let size = self.card_hash_size() as usize;
        card_hashed_of(self.start as usize, size, piece as usize)
    }

    /// The bytes of the copy the card's hashes cover: the title buffer's own,
    /// rounded up to the hash's 16-byte step. The card's buffer is the title
    /// buffer rounded up to 64 KiB, of which a title buffer of 288 bytes can
    /// give nothing back but those (after fxceless c36971b2).
    /// `VICTORY_CARD_HASH_LEN=0`: the whole buffer.
    pub(crate) fn card_hash_size(&self) -> u64 {
        static OWN: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        let size = self.card.as_ref().map_or(self.len, |c| c.size);
        if *OWN.get_or_init(|| std::env::var_os("VICTORY_CARD_HASH_LEN").is_none_or(|v| v != "0")) {
            self.len.next_multiple_of(16).min(size)
        } else {
            size
        }
    }

    /// The walls trace (`crate::host::walls_trace`): a piece of `fetched`
    /// bytes of this copy came back from the card and `written` of them
    /// went into title memory. Summed per buffer and logged once a frame:
    /// which shader-written buffers the title's CPU could see fresh in
    /// that frame, and how much of each changed.
    pub(crate) fn walls_merged(&self, fetched: usize, written: usize) {
        if !crate::host::walls_trace() {
            return;
        }
        static SEEN: Mutex<(u64, BTreeMap<u64, (u64, u32, u64, u64)>)> = Mutex::new((0, BTreeMap::new()));
        let frame = crate::frame::current();
        let mut seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
        if seen.0 != frame {
            let buffers: Vec<String> = seen
                .1
                .iter()
                .map(|(at, v)| format!("{at:#x}+{:#x}: {} pieces, {} fetched, {} written", v.0, v.1, v.2, v.3))
                .take(32)
                .collect();
            if !buffers.is_empty() {
                tracing::info!(
                    frame = seen.0,
                    count = seen.1.len(),
                    buffers = ?buffers,
                    "walls trace: shader-written card buffers merged into title memory in this frame"
                );
            }
            seen.1.clear();
            seen.0 = frame;
        }
        let entry = seen.1.entry(self.start).or_insert((self.len, 0, 0, 0));
        entry.1 += 1;
        entry.2 += fetched as u64;
        entry.3 += written as u64;
    }

    /// After a submission, for a copy in the card's memory: `gpu` is what
    /// the card's side holds at offset `at` on, in a piece the compare
    /// found differing. The bytes shaders wrote (those that differ from the
    /// CPU's side, which is what the card's side held when they started)
    /// go into title memory, from the first to the last of them, as
    /// [`Shadow::copy_back`] puts them; the CPU's side takes the result and
    /// sends it up before the next submission. `title` is scratch memory.
    /// Returns the bytes written to title memory.
    pub(crate) fn card_merge(&self, at: usize, gpu: &[u8], title: &mut Vec<u8>) -> usize {
        let start = self.start as usize;
        if self.card.is_none() || at + gpu.len() > self.len as usize {
            return 0;
        }
        // SAFETY: inside the mapping (checked above); only the submitting
        // thread writes it.
        let old = unsafe { std::slice::from_raw_parts_mut(self.data.add(at), gpu.len()) };
        let Some(first) = first_difference(gpu, old) else {
            return 0;
        };
        let last = last_difference(gpu, old).unwrap_or(first);
        let (at, n) = (at + first, last + 1 - first);
        let (gpu, old) = (&gpu[first..=last], &mut old[first..=last]);
        title.clear();
        title.resize(n, 0);
        let mut written = 0;
        if crate::host::read_into((start + at) as *const u8, title) {
            // The stretch as read: what the card did not change is the
            // title's, and may have been written again since.
            // As in `copy_back`: the card's byte where it is not what it
            // was before the submission, else the title's.
            let mut differs = 0u8;
            let was = title.clone();
            for ((t, g), o) in title.iter_mut().zip(gpu).zip(old.iter_mut()) {
                let wrote = if *g != *o { 0xffu8 } else { 0 };
                let merged = (*t & !wrote) | (*g & wrote);
                differs |= merged ^ *t;
                *t = merged;
                *o = merged;
            }
            if differs != 0 {
                written = put_changed(start + at, &was, title);
            }
        } else {
            // Title memory is not mapped there: the copy keeps what the
            // card wrote, as before.
            old.copy_from_slice(gpu);
        }
        // The card's side and its "before" take the result.
        self.card_changed(at, at + n);
        written
    }

    /// [`relay`], for a copy in the card's memory: `gpu` is what the
    /// card's side held at offset `at` on when a fetch sent after send
    /// `fetched_after` (`crate::host`'s order of the queue) ran, in a piece
    /// the compare found differing. The bytes that differ from the CPU's
    /// side are what shaders wrote; they go into title memory, from the
    /// first to the last of them, and into the CPU's side. Nothing is sent
    /// up afterwards (the card holds these bytes or newer ones: sending
    /// them up could undo a later flight's write), and the title's other
    /// bytes are left to the refresh.
    ///
    /// Left out: bytes of the CPU's side that hold title bytes the card
    /// had not received when the fetch ran, those still to go up and those
    /// that went up with a later send. There the card's side is the older
    /// one, and taking it for a shader's write would put it over what the
    /// title wrote. Under the CPU side's lock (the snapshot's, which such
    /// a copy has no other use for), as [`Shadow::merge_under_writes`].
    /// `title` is scratch memory. Returns the bytes written to title
    /// memory.
    pub(crate) fn card_merge_relay(&self, at: usize, gpu: &[u8], fetched_after: u64, title: &mut Vec<u8>) -> usize {
        let start = self.start as usize;
        let Some(card) = &self.card else {
            return 0;
        };
        if at + gpu.len() > self.len as usize {
            return 0;
        }
        let _side = self.before.lock().unwrap_or_else(|e| e.into_inner());
        // SAFETY: inside the mapping (checked above). The offsets are in a
        // range declared and not done with, which no refresh writes; what
        // does write it (the title's bytes put in under shader writes)
        // holds the lock held here.
        let held = unsafe { std::slice::from_raw_parts_mut(self.data.add(at), gpu.len()) };
        let Some(first) = first_difference(gpu, held) else {
            return 0;
        };
        let last = last_difference(gpu, held).unwrap_or(first);
        let (at, n) = (at + first, last + 1 - first);
        let (gpu, held) = (&gpu[first..=last], &mut held[first..=last]);
        let skip: Vec<(usize, usize)> = {
            let dirty = card.dirty.lock().unwrap_or_else(|e| e.into_inner());
            let sent = card.sent.lock().unwrap_or_else(|e| e.into_inner());
            let mut skip: Vec<(usize, usize)> = dirty.iter().copied().filter(|&(a, b)| a < at + n && b > at).collect();
            sent.near(fetched_after, at, at + n, &mut skip);
            skip
        };
        title.clear();
        title.resize(n, 0);
        let mapped = crate::host::read_into((start + at) as *const u8, title);
        let was = title.clone();
        let mut changed = false;
        for (a, b) in outside(at, at + n, skip) {
            let (a, b) = (a - at, b - at);
            // Title memory that is not mapped: the CPU's side keeps what
            // the card wrote, as before; `title` is scratch then.
            changed |= merge_piece(&gpu[a..b], &mut held[a..b], &mut title[a..b]);
        }
        if !mapped || !changed {
            return 0;
        }
        put_changed(start + at, &was, title)
    }
}

/// For tests: copies with no host buffer behind them.
#[cfg(test)]
impl Shadow {
    /// A copy at `data` of title memory `[start, start + len)`, with a card
    /// side if `card`. It is never let go: there is no buffer to release.
    pub(crate) fn unbacked(start: u64, data: *mut u8, len: u64, card: bool) -> Arc<Shadow> {
        // SAFETY: an interface pointer nothing calls.
        let none = || unsafe { std::mem::transmute::<usize, ID3D12Resource>(8) };
        let mut shadow = Shadow::new(none(), data, 0, start, len);
        if card {
            shadow.card = Some(Card {
                staging: none(),
                before: std::sync::OnceLock::new(),
                before_lock: Mutex::new(()),
                hash_known: Mutex::default(),
                dirty: Mutex::default(),
                sent: Mutex::default(),
                touched: Default::default(),
                me: std::sync::OnceLock::new(),
                size: len.next_multiple_of(PIECE as u64),
            });
        }
        let shadow = Arc::new(shadow);
        std::mem::forget(shadow.clone());
        shadow
    }

    /// What shaders wrote goes into title memory ([`put_changed`]).
    pub(crate) fn put(at: usize, title: &[u8], merged: &[u8]) {
        put_changed(at, title, merged);
    }

    /// What is to go up to the card, noted as sent with `number`, as
    /// [`card_dirty`] does; notes of sends up to `merged` go.
    pub(crate) fn send_up(&self, number: u64, merged: u64) -> Vec<(usize, usize)> {
        let card = self.card.as_ref().unwrap();
        let mut dirty = card.dirty.lock().unwrap();
        let ranges = std::mem::take(&mut *dirty);
        let mut sent = card.sent.lock().unwrap();
        sent.forget(merged);
        sent.note(number, ranges.clone());
        ranges
    }

    /// Marked as [`Shadow::keep_card_words`] marks it, whatever the switch
    /// says.
    pub(crate) fn mark_card_words_kept(&self) {
        if !self.words_kept.swap(true, Ordering::Relaxed) {
            self.kept_at.store(crate::watch::last_asking(), Ordering::Relaxed);
        }
        self.changes_only.store(true, Ordering::Relaxed);
    }

    /// What is to go up to the card, taken.
    pub(crate) fn take_dirty(&self) -> Vec<(usize, usize)> {
        std::mem::take(&mut *self.card.as_ref().unwrap().dirty.lock().unwrap())
    }
}

impl Shadow {
    /// [`Shadow::card_merge_relay`] of several pieces, each within one
    /// 64 KiB block of title memory: from and to (offsets in the copy), and
    /// where the fetched bytes are. On any thread: several may land pieces
    /// of one copy, no two the same bytes. Returns the bytes put into title
    /// memory.
    ///
    /// What is left out is as there, asked once for all of them: the notes
    /// of bytes that went up (or are to go up) behind the fetch only move
    /// from `dirty` to `sent`, with a later number, and grow only by
    /// [`Shadow::merge_under_writes`], which the lock held here keeps out.
    ///
    /// # Safety
    /// The third of each piece is the address of its bytes, which stay as
    /// they are during the call.
    pub(crate) unsafe fn land_card(&self, pieces: &[(usize, usize, usize)], fetched_after: u64, notes: &mut crate::land::Notes) -> u64 {
        let Some(card) = &self.card else {
            return 0;
        };
        let waiting = std::time::Instant::now();
        let _merging = self.merging.read().unwrap_or_else(|e| e.into_inner());
        crate::land::spent(crate::land::stat::LOCK, waiting);
        let (from, to) = pieces.iter().fold((usize::MAX, 0), |(a, b), p| (a.min(p.0), b.max(p.1)));
        let skip: Vec<(usize, usize)> = {
            let dirty = card.dirty.lock().unwrap_or_else(|e| e.into_inner());
            let sent = card.sent.lock().unwrap_or_else(|e| e.into_inner());
            let mut skip: Vec<(usize, usize)> = dirty.iter().copied().filter(|&(a, b)| a < to && b > from).collect();
            sent.near(fetched_after, from, to, &mut skip);
            skip
        };
        let skip = if skip.is_empty() { skip } else { joined(skip) };
        let mut parts: Vec<(usize, usize)> = Vec::new();
        let mut put = 0;
        for &(lo, hi, now) in pieces {
            if lo >= hi || hi > self.len as usize {
                continue;
            }
            let slice: &[(usize, usize)] = if skip.is_empty() {
                &[(0, hi - lo)]
            } else {
                outside_sorted_into(lo, hi, &skip, &mut parts);
                &parts
            };
            // SAFETY: inside the mapping (checked above), in a range
            // declared and not done with, which no refresh writes; the
            // title's bytes are kept out by the lock; the caller's.
            // Where title memory is not mapped the CPU's side keeps what
            // the card wrote, as before.
            let merged =
                unsafe { crate::land::piece(self.start as usize + lo, now as *const u8, self.data.add(lo), slice, true, notes, self) };
            self.walls_merged(hi - lo, merged as usize);
            if merged > 0 {
                self.note_landing(lo, hi);
                if ownership_audit::on() {
                    ownership_audit::published(self.id, self.start as usize + lo, self.start as usize + hi, merged, fetched_after);
                }
            }
            put += merged;
        }
        put
    }

    /// [`Shadow::relay_merge`] of a piece `[at, at + n)` (within one 64 KiB
    /// block of title memory) of a copy in the PC's memory; on any thread,
    /// as [`Shadow::land_card`]. The copy is read once and never written.
    /// Returns the bytes put into title memory.
    pub(crate) fn land_back(&self, at: usize, n: usize, notes: &mut crate::land::Notes) -> u64 {
        if self.card.is_some() || n == 0 || at + n > self.len as usize {
            return 0;
        }
        let waiting = std::time::Instant::now();
        let _merging = self.merging.read().unwrap_or_else(|e| e.into_inner());
        crate::land::spent(crate::land::stat::LOCK, waiting);
        // The snapshot's memory stays where it is until the range is done
        // with (`copy_back_done`), which comes after this.
        let Some(held) = self.before.lock().unwrap_or_else(|e| e.into_inner()).as_mut().map(Snapshot::as_mut_ptr) else {
            return 0;
        };
        // SAFETY: inside the copy's mapping (checked above), which only the
        // card writes there, and inside the snapshot's allocation, which
        // holds the copy's length (`writing`): these offsets are in a range
        // declared and not done with, whose bytes it holds, and the lock
        // keeps out what else writes them. Title memory that is not there
        // is looked at again when the next flight that declared the range
        // lands.
        // (Of a tiled window the piece lies in one page: read from its tile,
        // or zeros, which is also what its snapshot holds there.)
        unsafe { crate::land::piece(self.start as usize + at, self.held_at(at), held.add(at), &[(0, n)], false, notes, self) }
    }

    /// What shaders wrote in 64 KiB block `block` (of title memory) of this
    /// copy was put into title memory beside the guard, which was noted as a
    /// write with number `now`, `before` the number of the block's last write
    /// before. If the copy held title memory's bytes of the block ahead of
    /// that it holds them still, and is noted to ([`crate::land`] says why);
    /// whether it was.
    ///
    /// That it did: it took the whole block after that write, and no other
    /// came that is not noted yet. Looked at after the note, whatever comes
    /// later has a number above it: a write of the title's takes the block's
    /// bit, until an asking has noted it.
    pub(crate) fn landed(&self, block: usize, before: u64, now: u64) -> bool {
        let Some(page) = block.checked_sub(self.start as usize / PAGE) else {
            return false;
        };
        let mut copied = self.copied.lock().unwrap_or_else(|e| e.into_inner());
        copied.proof = None;
        let Some(at) = copied.pages.get_mut(page) else {
            return false;
        };
        let held = *at != 0 && *at >= before && crate::watch::block_published(block);
        if held {
            let next = (*at).max(now);
            copied.mark_page(page,next);
            self.sync_min_taken(&copied);
        }
        held
    }
}

#[cfg(test)]
mod land_tests {
    use super::{Card, PIECE, Shadow};
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

    /// A copy in the card's memory of title memory at `title` (its card side
    /// is never looked at here), all bytes 0 on the CPU's side.
    fn copy_of(title: usize, len: usize) -> Option<Shadow> {
        let (buffer, data) = crate::host::host()?.shared_buffer(len as u64)?;
        // SAFETY: the mapping, `len` bytes.
        unsafe { std::ptr::write_bytes(data, 0, len) };
        let mut shadow = Shadow::new(buffer.clone(), data, 0, title as u64, len as u64);
        shadow.card = Some(Card {
            staging: buffer,
            before: std::sync::OnceLock::new(),
            before_lock: Mutex::new(()),
            hash_known: Mutex::default(),
            dirty: Mutex::default(),
            sent: Mutex::default(),
                touched: Default::default(),
                me: std::sync::OnceLock::new(),
            size: len as u64,
        });
        Some(shadow)
    }

    /// Memory that stays (`crate::watch` knows its addresses): private, or a
    /// view noted as the runtime notes the title's.
    fn memory(len: usize, view: bool) -> usize {
        use windows_sys::Win32::System::Memory as mem;
        // SAFETY: plain allocations of our own.
        unsafe {
            if !view {
                return mem::VirtualAlloc(std::ptr::null(), len, mem::MEM_RESERVE | mem::MEM_COMMIT, mem::PAGE_READWRITE) as usize;
            }
            let section = mem::CreateFileMappingW(-1isize as _, std::ptr::null(), mem::PAGE_READWRITE, 0, len as u32, std::ptr::null());
            let at = mem::MapViewOfFile(section, mem::FILE_MAP_WRITE, 0, 0, len).Value as usize;
            crate::inplace::title_memory_section(section as usize, len as u64, true);
            crate::title_memory_remapped(at, len);
            crate::inplace::title_memory_view(at, len, section as usize, 0);
            at
        }
    }

    fn random(seed: &mut u64) -> usize {
        *seed ^= *seed << 13;
        *seed ^= *seed >> 7;
        *seed ^= *seed << 17;
        (*seed >> 8) as usize
    }

    /// [`Shadow::land_card`] leaves title memory and the CPU's side as
    /// [`Shadow::card_merge_relay`] does, with title bytes that went up
    /// behind the fetch, or have not gone up, left out.
    #[test]
    fn pieces_land_as_the_merge_one_by_one_lands_them() {
        assert!(crate::safecopy::on());
        const LEN: usize = 3 * PIECE;
        let mut seed = 0x1234_5678_9abcu64;
        for view in [false, true] {
            let (a, b) = (memory(LEN, view), memory(LEN, view));
            let (Some(one), Some(many)) = (copy_of(a, LEN), copy_of(b, LEN)) else {
                return; // no host GPU
            };
            // SAFETY: the two memories and the two mappings.
            let bytes = |at: usize| unsafe { std::slice::from_raw_parts_mut(at as *mut u8, LEN) };
            for round in 0..40u32 {
                let base: Vec<u8> = (0..LEN).map(|_| random(&mut seed) as u8).collect();
                let (mut held, mut title, mut now) = (base.clone(), base.clone(), base);
                let (mut dirty, mut sent) = (Vec::new(), Vec::new());
                for k in 0..120 {
                    let at = random(&mut seed) % LEN / 4 * 4;
                    let n = (random(&mut seed) % 900 / 4 * 4).min(LEN - at);
                    match k % 4 {
                        0 | 1 => now[at..at + n].fill(random(&mut seed) as u8),
                        2 => title[at..at + n].fill(random(&mut seed) as u8),
                        // Title bytes put into the CPU's side meanwhile.
                        _ => {
                            let byte = random(&mut seed) as u8;
                            held[at..at + n].fill(byte);
                            title[at..at + n].fill(byte);
                            if k % 8 == 3 {
                                dirty.push((at, at + n));
                            } else {
                                sent.push((at, at + n, u64::from(round % 3) + (k as u64 / 16)));
                            }
                        }
                    }
                }
                let after = 4u64;
                for (shadow, at) in [(&one, a), (&many, b)] {
                    crate::watch::writing(at, LEN);
                    bytes(at).copy_from_slice(&title);
                    bytes(shadow.data as usize).copy_from_slice(&held);
                    let card = shadow.card.as_ref().expect("made with one");
                    *card.dirty.lock().unwrap() = dirty.clone();
                    *card.sent.lock().unwrap() = super::SentRuns::of(&sent);
                }
                let pieces: Vec<(usize, usize)> = (0..3).map(|p| (p * PIECE + 16, (p + 1) * PIECE - 4)).collect();
                let mut scratch = Vec::new();
                for &(lo, hi) in &pieces {
                    one.card_merge_relay(lo, &now[lo..hi], after, &mut scratch);
                }
                let addressed: Vec<(usize, usize, usize)> =
                    pieces.iter().map(|&(lo, hi)| (lo, hi, now.as_ptr() as usize + lo)).collect();
                let mut notes = crate::land::Notes::default();
                // SAFETY: the fetched bytes are `now`'s.
                unsafe { many.land_card(&addressed, after, &mut notes) };
                notes.flush();
                assert!(bytes(a) == bytes(b), "title memory, round {round}");
                assert!(bytes(one.data as usize) == bytes(many.data as usize), "the CPU's side, round {round}");
            }
        }
    }

    /// Landings of one copy on several threads, the title writing dwords of
    /// the same blocks, and the title's bytes put into the CPU's side under
    /// the shaders' writes ([`Shadow::merge_under_writes`]), all at once. The
    /// card has never received the title's bytes: what is fetched holds older
    /// ones there, which must not be taken for shaders' writes.
    #[test]
    fn landings_and_title_bytes_going_in_keep_each_others_bytes() {
        assert!(crate::safecopy::on());
        const BLOCKS: usize = 16;
        const LEN: usize = BLOCKS * PIECE;
        let title = memory(LEN, true);
        let Some(shadow) = copy_of(title, LEN) else {
            return; // no host GPU
        };
        shadow.pending.lock().unwrap().push((title, title + LEN));
        shadow.has_pending.store(true, Ordering::Release);
        // SAFETY: committed, aligned; touched as atomics or by the landing's
        // stores of whole dwords.
        let dword = |i: usize| unsafe { &*((title + i * 4) as *const AtomicU32) };
        let stop = AtomicBool::new(false);
        std::thread::scope(|s| {
            let writer = s.spawn(|| {
                let mut value = 1u32;
                while !stop.load(Ordering::Relaxed) {
                    for i in (1..LEN / 4).step_by(4 * 331) {
                        assert_eq!(dword(i).swap(value, Ordering::Relaxed), value - 1, "dword {i}: undone");
                    }
                    value += 1;
                    std::thread::sleep(std::time::Duration::from_micros(200));
                }
                value - 1
            });
            s.spawn(|| {
                while !stop.load(Ordering::Relaxed) {
                    let mut runs = usize::MAX;
                    assert!(!shadow.merge_under_writes(title, LEN, &mut runs));
                    // Sent up, as the preparing of a submission would: noted
                    // with a number behind the fetches'.
                    let card = shadow.card.as_ref().expect("made with one");
                    let mut dirty = card.dirty.lock().unwrap();
                    let mut sent = card.sent.lock().unwrap();
                    sent.note(9, std::mem::take(&mut *dirty));
                }
            });
            let mut now = vec![0u8; LEN];
            for round in 1..200u32 {
                for block in (0..BLOCKS).filter(|b| !(*b as u32 * 5 + round).is_multiple_of(3)) {
                    for i in (block * PIECE / 4 + 3..(block + 1) * PIECE / 4).step_by(4) {
                        now[i * 4..i * 4 + 4].copy_from_slice(&(round << 20 | i as u32).to_le_bytes());
                    }
                }
                let at = now.as_ptr() as usize;
                crate::land::each(BLOCKS, &|b| {
                    let mut notes = crate::land::Notes::default();
                    let (lo, hi) = (b * PIECE, (b + 1) * PIECE);
                    // SAFETY: the fetched bytes are `now`'s; each block once.
                    unsafe { shadow.land_card(&[(lo, hi, at + lo)], 8, &mut notes) };
                    notes.flush();
                });
                for i in (3..LEN / 4).step_by(4 * 53) {
                    let expect = u32::from_le_bytes(now[i * 4..i * 4 + 4].try_into().expect("four"));
                    assert_eq!(dword(i).load(Ordering::Relaxed), expect, "round {round} dword {i}");
                }
            }
            stop.store(true, Ordering::Relaxed);
            let last = writer.join().expect("nothing undone");
            assert!((1..LEN / 4).step_by(4 * 331).all(|i| dword(i).load(Ordering::Relaxed) == last));
        });
    }
}

struct Entry {
    end: u64,
    shadow: Option<Arc<Shadow>>,
}

/// Title buffers by (start address, resource), with their copy once made.
///
/// Read by every view a draw names, on all recording threads at once, and
/// written when a buffer comes, goes or gets its copy: readers share it.
static BUFFERS: std::sync::RwLock<BTreeMap<(u64, usize), Entry>> = std::sync::RwLock::new(BTreeMap::new());

fn buffers() -> std::sync::RwLockWriteGuard<'static, BTreeMap<(u64, usize), Entry>> {
    let map = BUFFERS.write().unwrap_or_else(|e| e.into_inner());
    // What threads remember of it ([`FOUND`]) is of before.
    BUFFERS_CHANGED.fetch_add(1, Ordering::SeqCst);
    map
}

fn stage49_registered_alias() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("VICTORY_STAGE49_REGISTERED_ALIAS"))
}
static STAGE49_REGISTERED: [AtomicU64;2] = [const { AtomicU64::new(0) };2];
fn registered_reclaim_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("VICTORY_REGISTERED_SHADOW_RECLAIM"))
}

// Free unused read-only copies, not the title's buffer registration. They
// are lazily materialized on the next lookup. Written, GPU-authoritative,
// mapped and in-place buffers must not lose their contents. With the
// expanded policy, never-written two-sided copies may also be retired.
// Only run under pressure; bound each sweep and continue from the last key.
fn reclaim_registered() {
    if !registered_reclaim_on() || !crate::residency::pressured() { return; }
    const SCAN: usize = 4096;
    const LIMIT: u64 = 128 << 20;
    static CURSOR: Mutex<Option<(u64,usize)>> = Mutex::new(None);
    let mut cursor = CURSOR.lock().unwrap_or_else(|e|e.into_inner());
    let mut gone = Vec::new();
    let mut bytes = 0u64;
    let mut checked = 0usize;
    let mut last = None;
    let mut refused = [0usize; 7];
    let mut two_sided = 0usize;
    static EXPANDED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    let expanded = *EXPANDED.get_or_init(|| crate::switch::on("VICTORY_REGISTERED_RECLAIM_EXPANDED"));
    {
        // Invalidates the weak thread-local answers before checking the
        // strong counts. An in-flight lookup either holds a reference or
        // sees the new generation and discards its old answer.
        let mut map = buffers();
        use std::ops::Bound::{Excluded, Unbounded};
        let first = cursor.map_or(Unbounded, Excluded);
        for (&key, entry) in map.range_mut((first,Unbounded)).take(SCAN) {
            checked += 1;
            last = Some(key);
            let Some(s) = entry.shadow.as_ref() else { refused[0]+=1; continue; };
            if s.window || s.in_place() || s.mapped || s.changes_only.load(Ordering::Relaxed) {
                refused[1]+=1; continue;
            }
            if s.written() || s.has_pending.load(Ordering::Acquire) { refused[2]+=1; continue; }
            if !crate::host::long_ago(s.used.load(Ordering::Relaxed),if expanded { 4000 } else { 10_000 },8) {
                refused[3]+=1; continue;
            }
            if Arc::strong_count(s) != 1 { refused[4]+=1; continue; }
            if crate::host::references(&s.buffer) != 1 { refused[5]+=1; continue; }
            if let Some(card) = &s.card {
                // Two-sided backing can be remade only if there are no
                // known writes, no hash history, no queued sends, and no
                // other references. Do not interfere with picked writes.
                if !expanded || crate::picked::on() || card.before.get().is_some()
                    || card.touched.load(Ordering::Acquire)
                    || !card.dirty.lock().unwrap_or_else(|e|e.into_inner()).is_empty()
                    || !card.sent.lock().unwrap_or_else(|e|e.into_inner()).0.is_empty()
                    || crate::host::references(&card.staging) != 1 { refused[6]+=1; continue; }
            }
            let size = s.len.next_multiple_of(1 << 16).saturating_mul(if s.card.is_some() {2} else {1});
            if size > LIMIT.saturating_sub(bytes) { continue; }
            bytes += size;
            two_sided += usize::from(s.card.is_some());
            gone.push(entry.shadow.take().expect("checked"));
            if bytes >= LIMIT { break; }
        }
    }
    *cursor = if checked == SCAN || bytes >= LIMIT { last } else { None };
    drop(cursor);
    if checked != 0 {
        tracing::info!(checked, reclaimed=gone.len(), logical_mib=bytes>>20, "stage15 idle registered shadows");
        if expanded { tracing::info!(two_sided, empty=refused[0],kind=refused[1],written_or_pending=refused[2],recent=refused[3],arc_held=refused[4],com_held=refused[5],card_held=refused[6],"stage16 registered shadow census"); }
    }
    for s in gone { crate::host::retire(s); }
}

/// How often [`BUFFERS`] was taken to be changed.
static BUFFERS_CHANGED: AtomicU64 = AtomicU64::new(1);

/// Answers a thread remembers.
const FOUND_MOST: usize = 1024;

/// An ask (address, bytes), the count of changes it was answered at, and the
/// answer.
type Found = (u64, u64, u64, std::sync::Weak<Shadow>);

thread_local! {
    /// The last answers of [`lookup`] out of [`BUFFERS`], by a hash of the
    /// ask: the same buffers are asked about draw after draw, from five
    /// threads, each time through the map's lock and a dozen of its nodes
    /// (7 % of the recording threads' time, profile waits-1).
    static FOUND: std::cell::RefCell<Vec<Found>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// Whether [`FOUND`] is kept (`VICTORY_QUICK_FIND=0`: not).
fn quick_find() -> bool {
    crate::toggled!("VICTORY_QUICK_FIND")
}

fn found_at(address: u64, len: u64) -> usize {
    let h = (address ^ len.rotate_left(32)).wrapping_mul(0x9E37_79B9_7F4A_7C15);
    (h >> 54) as usize % FOUND_MOST
}

/// What this thread remembers of an ask, if nothing changed since.
fn found(address: u64, len: u64) -> Option<Arc<Shadow>> {
    let changed = BUFFERS_CHANGED.load(Ordering::SeqCst);
    let shadow = FOUND.with(|f| {
        let f = f.borrow();
        let (a, n, at, shadow) = f.get(found_at(address, len))?;
        ((*a, *n, *at) == (address, len, changed)).then(|| shadow.upgrade()).flatten()
    })?;
    // Whoever takes the map to let a copy go that nobody holds finds it held
    // now, or had counted before: then it is not handed out.
    std::sync::atomic::fence(Ordering::SeqCst);
    (BUFFERS_CHANGED.load(Ordering::SeqCst) == changed).then_some(shadow)
}

/// Remembers an answer given while `changed` was the count.
fn remember(address: u64, len: u64, changed: u64, shadow: &Arc<Shadow>) {
    FOUND.with(|f| {
        let mut f = f.borrow_mut();
        if f.is_empty() {
            f.resize_with(FOUND_MOST, || (0, 0, 0, std::sync::Weak::new()));
        }
        f[found_at(address, len)] = (address, len, changed, Arc::downgrade(shadow));
    });
}

fn buffers_read() -> std::sync::RwLockReadGuard<'static, BTreeMap<(u64, usize), Entry>> {
    BUFFERS.read().unwrap_or_else(|e| e.into_inner())
}

/// A title buffer exists at `start` (`len` bytes).
pub(crate) fn register(resource: usize, start: u64, len: u64) {
    let mut map=buffers();
    if crate::wc65::overlap(start,len){crate::wc65::stop("overlapping buffer registration",start,len);}
    crate::wc65::registered(resource,start,len);
    crate::final68::invalidate(start as usize,len as usize);
    if crate::heapfeed::overlaps(start,len) && crate::heapfeed::holding(start,len).is_none(){crate::heapfeed::stop("partially overlapping registered buffer",start,len);}
    map.insert(
        (start, resource),
        Entry {
            end: start + len,
            shadow: None,
        },
    );
}

/// The title released it; lists that still hold its copy keep it alive.
pub(crate) fn unregister(resource: usize, start: u64) {
    let mut map=buffers();
    if let Some(e)=map.get(&(start,resource)) && crate::heapfeed::candidate(start,e.end-start) && crate::heapfeed::overlaps(start,e.end-start){crate::heapfeed::stop("canonical root released",start,e.end-start);}
    let gone=map.remove(&(start, resource));
    crate::wc65::unregister(resource,start);drop(map);
    if crate::final68::enabled() && let Some(e)=gone.as_ref(){crate::lifecycle64::invalidate(start as usize,e.end.saturating_sub(start) as usize);}
    if let Some(s)=gone.and_then(|e|e.shadow).filter(|s|s.native65){crate::host::retire(s);}
}

/// The title buffer holding `address`, as (start, length), without making
/// its copy (diagnostics: which buffer a dropped program's root view names).
#[cfg(feature = "diagnostics")]
pub(crate) fn extent(address: u64) -> Option<(u64, u64)> {
    buffers_read()
        .range(..=(address, usize::MAX))
        .rev()
        .take(64)
        .find(|(_, e)| e.end > address)
        .map(|(k, e)| (k.0, e.end - k.0))
}

/// Title memory `[at, at + len)` is about to show something else or be
/// given up: what is in place there (`crate::inplace`) is taken out of the
/// tables, so that the next ask makes a copy or opens the memory anew, and
/// goes when no list and no slot holds it any more. Returns how many.
pub(crate) fn in_place_let_go(at: u64, len: u64) -> u64 {
    let end = at.saturating_add(len);
    let mut gone: Vec<Arc<Shadow>> = Vec::new();
    {
        let mut map = LOOSE.write().unwrap_or_else(|e| e.into_inner());
        if root_owner_on() { LOOSE_CHANGED.fetch_add(1, Ordering::SeqCst); }
        let keys: Vec<(u64, u64)> = map
            .range((at.saturating_sub(WINDOW), 0)..(end, 0))
            .filter(|(key, shadow)| shadow.place.is_some() && key.0 + key.1 > at)
            .map(|(key, _)| *key)
            .collect();
        gone.extend(keys.into_iter().filter_map(|key| map.remove(&key)));
        map.prune_aliases();
    }
    {
        // As `lookup` finds a buffer: among the 256 that start below.
        let mut map = buffers();
        for (_, entry) in map.range_mut(..(end, 0)).rev().take(256) {
            if entry.end > at && entry.shadow.as_ref().is_some_and(|s| s.place.is_some()) {
                gone.extend(entry.shadow.take());
            }
        }
    }
    let n = gone.len() as u64;
    for shadow in gone {
        crate::host::retire(shadow);
    }
    n
}

/// Conservative check for the separate free-time decommit trial.
pub(crate) fn stage65_no_shadow(a:u64,b:u64)->bool{
    let Ok(registered)=BUFFERS.try_read() else{return false;};
    let Ok(loose)=LOOSE.try_read() else{return false;};
    let Ok(exact)=EXACT.map.try_read() else{return false;};
    let Ok(live)=STAGE65_LIVE_SHADOWS.try_lock() else{return false;};
    !live.keys().any(|&(k,n)|k<b&&a<k.saturating_add(n))
        && !registered.iter().any(|(k,e)|k.0<b&&a<e.end)
        && !loose.iter().any(|(&(k,n),_)|k<b&&a<k.saturating_add(n))
        && !exact.keys().any(|&(k,n)|k<b&&a<k.saturating_add(n))
}

/// For the in-place census (`crate::inplace`): registered buffers and loose windows.
pub(crate) fn spans() -> Vec<(u64, u64, bool)> {
    let mut spans: Vec<(u64, u64, bool)> = buffers_read().iter().map(|(key, entry)| (key.0, entry.end - key.0, false)).collect();
    let loose = LOOSE.write().unwrap_or_else(|e| e.into_inner());
    spans.extend(loose.keys().map(|&(start, len)| (start, len, true)));
    spans
}

/// The copy of the innermost title buffer holding `[address, address +
/// len)`, made on first use. A `len` of 0 or 1 is an ask without a length
/// (a root view: the caller reads on to the copy's end).
/// `VICTORY_STREAM_BOUND=1` (off): a root view a mesh program reads its
/// vertex stream through ([`find_stream`]) is taken as reaching up to the next
/// texture in use, not to the end of its 4 MiB cell. The title streams a
/// model's vertices in beside its textures, one after the other: in
/// SandBar's measurement half of 8,107 stream addresses lay 85 KB or less
/// below the next texture, all of them together 692 MB against 2.8 GB of
/// whole windows. Pays only with a grid finer than the cell
/// (`VICTORY_WINDOW_KB`): on the 4 MiB grid a sized ask names its whole cell
/// all the same. The texture index behind it ([`crate::texture::next_texture_after`])
/// is kept only with the switch; a texture leaves it when the title releases
/// it, or frees, decommits, remaps or unmaps its memory.
///
/// The risk: a stream that really reaches past a texture's start (memory the
/// title reuses for vertices while the texture resource lives on, a texture
/// placed over a buffer, a change the index does not hear of) gets a window
/// that ends early. A root view has no size the card checks reads against,
/// so a shader reading past the window reads whatever memory lies beyond it,
/// not zeros (only a sized view is bounds-checked): collapsed or exploded
/// geometry, or a page fault where nothing lies beyond. A drive with the switch on watches characters and
/// vehicles for broken meshes. Port of VIctory-SandBar e4142045
/// (SandBar-developer), GPL-3.0. Read once.
pub(crate) fn stream_bound() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_STREAM_BOUND").is_some_and(|v| v == "1"))
}

/// [`find`] for a root shader resource view at `address`, which gives no
/// length: with [`stream_bound`], up to the next texture in use when one
/// starts within the ask's 4 MiB cell (64 KiB at least); else an ask without
/// a length, as before.
pub(crate) fn find_stream(address: u64) -> Option<Arc<Shadow>> {
    if !stream_bound() {
        return find(address, 1);
    }
    match stream_len(address, |a, limit| crate::texture::next_texture_after(a as usize, limit as usize).map(|n| n as u64)) {
        Some(len) => find(address, len),
        None => find(address, 1),
    }
}

/// The length [`find_stream`] takes at `address`: to the next texture
/// `next(address, limit)` finds below the end of the ask's cell, 64 KiB at
/// least and not past that end; `None` with none there.
fn stream_len(address: u64, next: impl Fn(u64, u64) -> Option<u64>) -> Option<u64> {
    let limit = (address & !(WINDOW - 1)).checked_add(WINDOW)?;
    let next = next(address, limit)?;
    Some((next - address).max(64 << 10).min(limit - address))
}

pub(crate) fn find(address: u64, len: u64) -> Option<Arc<Shadow>> {
    lookup(address, len, false, None)
}

/// As [`find`], for an ask that is done with the copy when its list has
/// run (a draw's vertex and index buffers, indirect arguments): outside
/// buffer objects it takes a window that is there already and holds the
/// range ([`holder`]), and makes one of its own only if none does.
///
/// [`find`] names a window by the ask alone, which a descriptor slot needs
/// (the slot shows the window its view found when it was made, and the
/// pass that brings it up to date must find the same one). A draw needs no
/// such thing: it binds the copy it found and brings that copy up to date.
/// Named by the ask alone, every draw's range was a window of its own
/// wherever the windows are cut finer than 4 MiB: draws that bind
/// different ranges of the same memory then each copied their range, and
/// windows nothing asked for again for ten seconds were let go and made
/// (and copied) anew. Run 71, on a 256 KiB grid: 350 MB copied per frame
/// against 120 MB, 7,087 write-watch askings against 2,600, and 5,263
/// windows (4.5 GB) let go in two minutes against 393 in a whole run.
pub(crate) fn find_any(address: u64, len: u64) -> Option<Arc<Shadow>> {
    // With whole windows (the default) there is one window to a cell and
    // nothing to choose: exactly `find`.
    if !fine() {
        return find(address, len);
    }
    lookup(address, len, true, None)
}

/// Whether the card may have written title memory `[address, address + len)`
/// in a copy of ours: a copy that holds it (or either end of it) was ever
/// declared written by shaders, or a submission not yet copied back may be
/// writing there. No copy is made by asking. Conservative ("ever", not
/// "since"): for DirectStorage's `VICTORY_DSTORAGE_SAME`, which skips a
/// repeat only where the card cannot have changed the bytes.
///
/// Held whole by one copy, that copy is asked. Otherwise any copy at either
/// end, or starting inside the range (a buffer's copy or a window outside
/// buffers), counts as one that may have written it: a range over several
/// copies is not taken apart.
pub fn card_may_have_written(address: u64, len: u64) -> bool {
    let end = address.saturating_add(len.max(1));
    if let Some(copy) = peek(address, len) {
        return copy.written() || copy.writes_pending_in(address as usize, end as usize);
    }
    if peek(address, 1).is_some() || peek(end - 1, 1).is_some() {
        return true;
    }
    buffers_read().range((address, 0)..(end, 0)).any(|(_, e)| e.shadow.is_some())
        || LOOSE.read().unwrap_or_else(|e| e.into_inner()).range((address, 0)..(end, 0)).next().is_some()
}

/// The copy [`find`] gives for a range inside a title buffer, if it was made.
pub(crate) fn peek(address: u64, len: u64) -> Option<Arc<Shadow>> {
    let end = address.checked_add(len.max(1))?;
    let shadow = buffers_read().range(..=(address, usize::MAX)).rev().take(64).find(|(_, e)| e.end >= end).and_then(|(_, e)| e.shadow.clone())?;
    shadow.touch_registered();
    Some(shadow)
}

// The descriptor's declared resource extent is still the lookup anchor
// for title buffer objects. Only the unregistered-memory fallback uses
// the explicitly bounded view instead of allocating the whole extent.
pub(crate) fn find_bounded_view(base: u64, width: u64, start: u64, bytes: u64) -> Option<Arc<Shadow>> {
    let end = start.checked_add(bytes)?;
    if start < base || end > base.checked_add(width)? || bytes <= 1 { return None; }
    lookup(base, width, false, Some((start, end)))
}

// Stage 28: the registered lookup already has FOUND. Cache only successful
// ordinary canonical-window answers on the registered-miss path. The two
// generations cover both priority changes (a registered buffer wins) and
// window ownership/alias changes. Weak references never extend residency.
static LOOSE_CHANGED: AtomicU64 = AtomicU64::new(1);
static ROOT_OWNER_STATS: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];
type OwnerGeneration = (u64, u64);
struct RootOwnerCache<T> {
    entries: Vec<Option<(u64, OwnerGeneration, std::sync::Weak<T>)>>,
    counts: [u64; 3],
}
impl<T> RootOwnerCache<T> {
    const fn new() -> Self { Self { entries: Vec::new(), counts: [0; 3] } }
    fn get(&self, address: u64, generation: OwnerGeneration) -> Option<Arc<T>> {
        let (a, g, value) = self.entries.get(found_at(address, 1))?.as_ref()?;
        if (*a, *g) != (address, generation) { return None; }
        value.upgrade()
    }
    fn put(&mut self, address: u64, generation: OwnerGeneration, value: &Arc<T>) {
        if self.entries.is_empty() { self.entries.resize_with(FOUND_MOST, || None); }
        self.entries[found_at(address, 1)] = Some((address, generation, Arc::downgrade(value)));
    }
}
thread_local! {
    static ROOT_OWNERS: std::cell::RefCell<RootOwnerCache<Shadow>> = const { std::cell::RefCell::new(RootOwnerCache::new()) };
}
fn root_owner_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("VICTORY_STAGE28_ROOT_OWNER_CACHE"))
}
fn owner_generation() -> OwnerGeneration {
    (BUFFERS_CHANGED.load(Ordering::SeqCst), LOOSE_CHANGED.load(Ordering::SeqCst))
}
fn root_owner_hit(address: u64, generation: OwnerGeneration) -> Option<Arc<Shadow>> {
    ROOT_OWNERS.with(|cache| {
        let mut cache = cache.borrow_mut();
        let answer = cache.get(address, generation).filter(|_| {
            // Like FOUND: a writer either sees the upgraded Arc or this
            // lookup sees its new generation and uses the locked path.
            std::sync::atomic::fence(Ordering::SeqCst);
            owner_generation() == generation
        });
        cache.counts[0] += 1;
        cache.counts[1] += u64::from(answer.is_some());
        // Batch the counters rather than adding contention to each lookup.
        if cache.counts[0] >= 256 {
            for (total, value) in ROOT_OWNER_STATS.iter().zip(std::mem::take(&mut cache.counts)) {
                total.fetch_add(value, Ordering::Relaxed);
            }
        }
        answer
    })
}
fn root_owner_remember(address: u64, generation: OwnerGeneration, shadow: &Arc<Shadow>) {
    // In-place resources have extra mapping-identity rules. Never cache
    // them here, nor remember a miss or an answer across a map mutation.
    if shadow.in_place() || shadow.mapped || owner_generation() != generation { return; }
    ROOT_OWNERS.with(|cache| {
        let mut cache = cache.borrow_mut();
        cache.put(address, generation, shadow);
        cache.counts[2] += 1;
    });
}
pub(crate) fn stage28_root_owner_line() {
    if !root_owner_on() { return; }
    let [attempts, hits, stored] = ROOT_OWNER_STATS.each_ref().map(|a| a.swap(0, Ordering::Relaxed));
    if attempts != 0 {
        tracing::info!(attempts, hits, stored, "stage28 root owner cache (batched interval counts)");
    }
}
#[test]
fn stage28_root_cache_is_weak_exact_and_generation_checked() {
    let mut cache = RootOwnerCache::new();
    let owner = Arc::new(7u32);
    cache.put(0x1000, (1, 2), &owner);
    assert_eq!(Arc::strong_count(&owner), 1);
    assert_eq!(cache.get(0x1000, (1, 2)).as_deref(), Some(&7));
    assert!(cache.get(0x1001, (1, 2)).is_none());
    assert!(cache.get(0x1000, (2, 2)).is_none());
    assert!(cache.get(0x1000, (1, 3)).is_none());
    drop(owner);
    assert!(cache.get(0x1000, (1, 2)).is_none());
}

// Adapted from Larp shadow::view_extent (GPL-3.0-or-later). A descriptor's
// declared width may include the 16-byte allocation alignment tail. The
// element reach, not that tail, determines whether the owner can serve it.
fn stage66_padding(base:u64,width:u64,read_start:u64,read_end:u64,actual_end:u64)->bool{
    let Some(end)=base.checked_add(width) else{return false;};
    let Some(actual)=actual_end.checked_sub(base) else{return false;};
    actual>0 && actual_end<end && actual.checked_next_multiple_of(16)==Some(width)
        && read_start>=base && read_end>read_start && read_end<=actual_end
}
pub(crate) fn stage66_view_extent(base:u64,width:u64,read_start:u64,bytes:u64)->u64{
    if !crate::wc65::resolver_on() || !width.is_multiple_of(16) || width==0
        || !crate::lifecycle64::wc_intersects(base as usize,width as usize){return width;}
    let (Some(end),Some(read_end))=(base.checked_add(width),read_start.checked_add(bytes)) else{return width;};
    let map=buffers_read();
    if map.range(..=(base,usize::MAX)).rev().take(64).any(|(_,e)|e.end>=end){return width;}
    let Some((_,e))=map.range((base,0)..=(base,usize::MAX)).max_by_key(|(_,e)|e.end) else{return width;};
    if !stage66_padding(base,width,read_start,read_end,e.end){return width;}
    if map.range((e.end,0)..(end,0)).next().is_some(){return width;}
    crate::wc65::padded_view();e.end-base
}
#[test] fn stage66_padded_descriptor_extent(){
    let a=0x759de0000;let n=154892;let width=154896;
    assert!(stage66_padding(a,width,a,a+n,a+n));
    assert!(!stage66_padding(a,width,a,a+n+1,a+n));
    assert!(!stage66_padding(a,width+16,a,a+n,a+n));
    assert!(!stage66_padding(a,width,a-1,a+n,a+n));
    assert!(!stage66_padding(a,width,a,a,a+n));
}

fn lookup(address: u64, len: u64, any: bool, bounded: Option<(u64, u64)>) -> Option<Arc<Shadow>> {
    let quick = quick_find();
    if quick && let Some(shadow) = found(address, len) {
        shadow.touch_registered();
        return Some(shadow);
    }
    let end = address.checked_add(len.max(1))?;
    let generation = (root_owner_on() && len == 1 && !any && bounded.is_none() && canonical_windows())
        .then(owner_generation);
    if let Some(generation) = generation
        && let Some(shadow) = root_owner_hit(address, generation)
    {
        note_loose_ask(&shadow, address, end, true);
        return Some(shadow);
    }
    let outside = || {
        if let Some(owner)=crate::heapfeed::holding(address,len){return Some(owner.clone());}
        if crate::wc65::overlap(address,len.max(1)){crate::wc65::stop("unregistered range crosses native WC allocation",address,len);}
        if crate::heapfeed::overlaps(address,len.max(1)){crate::heapfeed::stop("unregistered range crosses feed boundary",address,len);}
        match bounded {
        Some((start, last)) => {
            BOUNDED_VIEWS.fetch_add(1, Ordering::Relaxed);
            loose(start, last, false, false)
        }
        None => loose(address, end, len <= 1, any),
        }
    };
    {
        let map = buffers_read();
        match map.range(..=(address, usize::MAX)).rev().take(64).find(|(_, e)| e.end >= end) {
            // The copy is made already (nearly always).
            Some((_, Entry { shadow: Some(shadow), .. })) => {
                if quick {
                    // (Nobody changes the map while this lock is held.)
                    remember(address, len, BUFFERS_CHANGED.load(Ordering::SeqCst), shadow);
                }
                shadow.touch_registered();
                return Some(shadow.clone());
            }
            Some(_) => {}
            None => {
                drop(map);
                let answer = outside();
                if let (Some(generation), Some(shadow)) = (generation, answer.as_ref()) {
                    root_owner_remember(address, generation, shadow);
                }
                return answer;
            }
        }
    }
    let mut map = buffers();
    let key = map
        .range(..=(address, usize::MAX))
        .rev()
        .take(64)
        .find(|(_, e)| e.end >= end)
        .map(|(k, _)| *k);
    let Some(key) = key else {
        drop(map);
        return outside();
    };
    // Try the outer graphics allocation before making any contained owner.
    // Refuse before publication if any overlapping ordinary owner exists.
    if crate::heapfeed::enabled() && !crate::heapfeed::active() {
        let root=map.range(..=(key.0,usize::MAX)).filter(|(k,e)| e.end>=end && e.end>=map[&key].end
            && crate::heapfeed::candidate(k.0,e.end-k.0)).map(|(k,e)|(*k,e.end)).next();
        if let Some((root,last))=root {
            let (loose,exact)=(LOOSE.try_read().ok(),EXACT.map.try_read().ok());
            let clean=!map.iter().any(|(k,e)|k.0<last && root.0<e.end && e.shadow.is_some())
                && loose.as_ref().is_some_and(|m|!m.iter().any(|(&(a,n),_)|a<last && root.0<a.saturating_add(n)))
                && exact.as_ref().is_some_and(|m|!m.keys().any(|&(a,n)|a<last && root.0<a.saturating_add(n)));
            if clean {
                let _admitting=crate::heapfeed::Admitting::begin(root.0,last-root.0);
                if let Some(owner)=Shadow::fed_root(root.0,last-root.0) {
                    if crate::heapfeed::activate(owner.clone()){map.get_mut(&root)?.shadow=Some(owner);}
                } else {crate::heapfeed::refuse("local backing budget");}
            } else {crate::heapfeed::refuse("existing overlapping owner or registry busy");}
        }
    }
    let extent=map[&key].end-key.0;
    if let Some(owner)=crate::heapfeed::holding(key.0,extent){
        let e=map.get_mut(&key)?;
        if e.shadow.as_ref().is_some_and(|s|!s.fed()){crate::heapfeed::stop("ordinary owner overlaps feed",key.0,extent);}
        let view=e.shadow.get_or_insert_with(||Shadow::fed_view(owner,key.0,extent)).clone();
        if quick {remember(address,len,BUFFERS_CHANGED.load(Ordering::SeqCst),&view);}
        return Some(view);
    }
    if crate::heapfeed::overlaps(key.0,extent){crate::heapfeed::stop("registered extent crosses feed boundary",key.0,extent);}
    if stage49_registered_alias() && map.get(&key).is_some_and(|e| e.shadow.is_none()) {
        let end=map.get(&key)?.end;
        // Only identical live registered extents. Preserve the exact root
        // end and typed element offsets. The old resource lifetime is held
        // by the shared Arc, and both names see the same pending writes.
        if end <= 1u64<<32 && end.saturating_sub(key.0)>=64<<10 {
            let shared=map.range((key.0,0)..=(key.0,usize::MAX)).take(64).filter(|(k,e)| **k!=key && e.end==end)
                .filter_map(|(_,e)|e.shadow.as_ref()).find(|s| s.start==key.0 && s.len==end-key.0
                    && !s.in_place() && !s.mapped && s.tiled.is_none()
                    && !s.changes_only.load(Ordering::Relaxed) && !s.words_kept.load(Ordering::Relaxed)
                    && (!wc_no_back() || s.card.is_none() || s.len<wc_no_back_min() || s.wc.load(Ordering::Relaxed)==1))
                .cloned();
            if let Some(shared)=shared {
                STAGE49_REGISTERED[0].fetch_add(1,Ordering::Relaxed);
                STAGE49_REGISTERED[1].fetch_add(end-key.0,Ordering::Relaxed);
                map.get_mut(&key)?.shadow=Some(shared);
            }
        }
    }
    // Larp's standalone no-initial-data WC UAV class: admit only the exact
    // registered allocation, before any legacy backing exists. No aliasing
    // barriers or overlapping CPU mirrors are introduced.
    if map.get(&key).is_some_and(|e|e.shadow.is_none()&&crate::wc65::candidate(key.1,key.0,e.end-key.0)){
        let end=map[&key].end;let len=end-key.0;
        let loose=LOOSE.try_read().ok();let exact=EXACT.map.try_read().ok();
        let textures=crate::resource::stage65_texture_guard(key.0,end);
        // Never add a partition cut through an already published window,
        // including detached shadows still kept by a list or descriptor.
        let (guard_start,guard_end)=if crate::wc65::resolver_on(){
            crate::wc65::cut_bounds(key.0,len).unwrap_or((0,u64::MAX))
        }else{(key.0,end)};
        let live_clean=!crate::wc65::resolver_on() || STAGE65_LIVE_SHADOWS.try_lock().ok().is_some_and(|m|
            !m.keys().any(|&(a,n)|a<guard_end&&guard_start<a.saturating_add(n)));
        let clean=live_clean&&textures.is_some()&&!map.iter().any(|(k,e)|*k!=key&&k.0<end&&key.0<e.end)
            && loose.as_ref().is_some_and(|m|!m.iter().any(|(&(a,n),_)|a<guard_end&&guard_start<a.saturating_add(n)))
            && exact.as_ref().is_some_and(|m|!m.keys().any(|&(a,n)|a<guard_end&&guard_start<a.saturating_add(n)));
        if clean && let Some(buffer)=card_room_for(len.next_multiple_of(1<<16)){
            if crate::wc65::admit(key.1,key.0,len,&buffer){
                let gpu=unsafe{buffer.GetGPUVirtualAddress()};
                let mut s=Shadow::new(buffer,std::ptr::null_mut(),gpu,key.0,len);
                s.native65=true;*s.watched.get_mut()=NOT_WATCHED;*s.wc.get_mut()=2;
                let s=Arc::new(s);map.get_mut(&key)?.shadow=Some(s.clone());return Some(s);
            }
            CARD_BYTES[0].fetch_sub(len.next_multiple_of(1<<16),Ordering::Relaxed);
        }
        crate::wc65::refused();
    }
    // Hold both view-table readers through initial port admission. Do not
    // wait for either while holding the registered table's writer.
    let stage52_admission = map.get(&key).is_some_and(|e| e.shadow.is_none()
        && crate::port::stage52_needs_admission(key.0, e.end-key.0));
    let (loose_guard, exact_guard) = if stage52_admission {
        (LOOSE.try_read().ok(), EXACT.map.try_read().ok())
    } else { (None,None) };
    let stage52_can_port = if stage52_admission {
        let end=map.get(&key)?.end;
        !map.iter().any(|(k,e)|*k!=key && k.0<end && key.0<e.end && e.shadow.is_some())
            && loose_guard.as_ref().is_some_and(|loose| !loose.iter().any(|(&(a,n),_)|a<end && key.0<a.saturating_add(n)))
            && exact_guard.as_ref().is_some_and(|exact| !exact.keys().any(|&(a,n)|a<end && key.0<a.saturating_add(n)))
    } else {true};
    let entry = map.get_mut(&key)?;
    if entry.shadow.is_none() {
        let len = entry.end - key.0;
        // Rounded up so that views ending in the buffer's last 256 bytes fit.
        // Shaders write some buffers (unordered access), so not upload memory.
        let size = len.next_multiple_of(1 << 16);
        // In place, if asked for and the memory can be opened
        // (`crate::inplace::place_for`): the buffer is the title's own
        // memory. Not the big ones `cards` puts in the card's memory: those
        // are read too often to stay in the PC's.
        let big = cards() && (size >= card_limits().0 || card_all());
        // Renderer port 1 (`crate::port`, `VICTORY_PORT_CONSTANTS=1`): the
        // title's 32-bit graphics heap in place, big or not.
        if stage52_can_port && let Some(placed) = crate::port::place_for(key.0, len, false) {
            entry.shadow = Some(Arc::new(Shadow::placed(placed, key.0, len, false)));
            return entry.shadow.clone();
        }
        drop((loose_guard, exact_guard));
        if !big && let Some(placed) = crate::inplace::place_for(key.0, len, false) {
            entry.shadow = Some(Arc::new(Shadow::placed(placed, key.0, len, false)));
            return entry.shadow.clone();
        }
        // Write-combined memory with `VICTORY_WC_BAR`: one buffer in the card's
        // memory that the CPU maps, no CPU's side, nothing sent, and what
        // shaders write stays there ([`wc_bar`]).
        if wc_bar()
            && len >= wc_bar_min()
            && is_write_combined(key.0, len)
            && let Some((buffer, data)) = wc_mapped_for(size)
        {
            crate::host::name(&buffer, || {
                format!("title buffer {:#x}+{len:#x} mapped on the card", key.0)
            });
            tracing::info!(
                start = format_args!("{:#x}", key.0),
                len,
                "a write-combined buffer's host copy is in card memory the CPU maps"
            );
            // SAFETY: a live buffer.
            let gpu = unsafe { buffer.GetGPUVirtualAddress() };
            let mut shadow = Shadow::new(buffer, data, gpu, key.0, len);
            shadow.mapped = true;
            *shadow.wc.get_mut() = 2;
            entry.shadow = Some(Arc::new(shadow));
            return entry.shadow.clone();
        }
        let (buffer, data) = host()?.shared_buffer(size)?;
        crate::host::name(&buffer, || format!("title buffer {:#x}+{len:#x}", key.0));
        // A big one, with `cards`: shaders get a buffer in the card's own
        // memory, and the one just made is the CPU's side.
        let (buffer, card) = match card_for(size) {
            Some(on_card) => {
                crate::host::name(&on_card, || format!("title buffer {:#x}+{len:#x} on the card", key.0));
                tracing::info!(
                    start = format_args!("{:#x}", key.0),
                    len,
                    "a buffer's host copy is in the card's memory"
                );
                let card = Card {
                    staging: buffer,
                    before: std::sync::OnceLock::new(),
                    before_lock: Mutex::new(()),
                    hash_known: Mutex::default(),
                    dirty: Mutex::default(),
                    sent: Mutex::default(),
                touched: Default::default(),
                me: std::sync::OnceLock::new(),
                    size,
                };
                (on_card, Some(card))
            }
            None => (buffer, None),
        };
        // SAFETY: a live buffer.
        let gpu = unsafe { buffer.GetGPUVirtualAddress() };
        if len >= 16 << 20 {
            tracing::info!(
                start = format_args!("{:#x}", key.0),
                len,
                "large buffer copied to the host"
            );
        } else {
            tracing::debug!(
                start = format_args!("{:#x}", key.0),
                len,
                "buffer copied to the host"
            );
        }
        let mut shadow = Shadow::new(buffer, data, gpu, key.0, len);
        shadow.card = card;
        let shadow = Arc::new(shadow);
        if shadow.card.is_some() {
            carded(&shadow);
        }
        entry.shadow = Some(shadow);
    }
    if let Some(shadow) = &entry.shadow { shadow.touch_registered(); }
    entry.shadow.clone()
}

/// Titles also use memory outside any buffer object as GPU memory (
/// the title's interface vertices, from its own allocator). Such memory
/// gets copies of the aligned windows it touches.
/// A window nothing names any more is let go ([`let_go_idle`]).
/// shortcut: a window is 4 MiB however little of it is read (the memory
/// line says how much was ever asked for, and how much was ever copied);
/// [`window`] cuts the windows of asks that give a length on a finer grid.
const WINDOW: u64 = 4 << 20;

/// The grid the windows of asks with a length are cut on, in bytes: 4 MiB
/// unless `VICTORY_WINDOW_KB` names a smaller power of two (64 at least).
/// A window is the PC's memory, all of it, however little of it is read:
/// 803 windows held 3.3 GB in run 60's gameplay, and all that was ever
/// asked for in them lay within 1.6 GB. On a grid of 1 MiB or 256 KiB a
/// window ends nearer to what is read. An ask without a length keeps the
/// 4 MiB grid whatever is set: a root view reads from its address to its
/// window's end, and mesh streams bound that way reach megabytes.
/// shortcut: the default stays 4 MiB until a run with the memory line's
/// window counts has shown what the finer grids give; the same memory
/// asked for with different ranges then lies in more than one window.
fn window() -> u64 {
    static GRID: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *GRID.get_or_init(|| {
        let kb = std::env::var("VICTORY_WINDOW_KB").ok().and_then(|v| v.trim().parse::<u64>().ok());
        grid(kb)
    })
}

/// The window grid in bytes for a setting in KiB: a power of two from
/// 64 KiB to 4 MiB, 4 MiB for anything else.
fn grid(kb: Option<u64>) -> u64 {
    match kb {
        Some(kb) if kb.is_power_of_two() && (64..=4096).contains(&kb) => kb << 10,
        _ => WINDOW,
    }
}

/// The window (start, bytes) of title memory for an ask of `[address,
/// end)` on a grid of `grid` bytes.
fn window_of(address: u64, end: u64, grid: u64) -> (u64, u64) {
    let start = address & !(grid - 1);
    (start, end.next_multiple_of(grid) - start)
}

/// Whether the window of an ask without a length begins at the ask instead
/// of at the 4 MiB line below it. Such an ask (a root view) reads from its
/// address to the end of its 4 MiB cell; what lies below the lowest
/// address ever asked for in the cell is memory the host zeroed and nothing
/// reads (513 of run 65's 782 windows were asked for that way, 2,052 MB;
/// of all windows' 3,236 MB, 1,988 MB were ever copied). With this on, the
/// window is the cell's tail from the ask's step on ([`TAIL_STEP`]); an ask
/// lower in the cell later makes a longer tail, which every ask from then
/// on takes, and the shorter one goes when nothing holds it any more.
/// shortcut: off unless `VICTORY_WINDOW_TAILS=1`. A longer tail is another
/// host buffer than the shorter one: what was bound to the shorter stays
/// right only because every list brings up to date the copy it bound
/// (`draw.rs` keeps a root view's copy with its slot). It pays only
/// together with `VICTORY_WINDOW_KB` below 4096: on the 4 MiB grid an ask
/// with a length in the same cell makes the whole cell's window, and the
/// tail is that.
fn tails() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_WINDOW_TAILS").is_some_and(|v| v == "1"))
}

/// Tails begin on multiples of this. A longer tail is a new host buffer,
/// filled from title memory from its first byte to its last: begun on the
/// 64 KiB page of each ask, a cell whose asks came from the top down made
/// up to 63 of them, one after the other (part of run 71's copies). On
/// this step it is 15 at most, and a tail holds up to 192 KiB it did not
/// need.
const TAIL_STEP: u64 = 256 << 10;

/// The window (start, bytes) a tail ask at `address` makes: from the ask's
/// step ([`TAIL_STEP`]) to the end of its 4 MiB cell.
fn tail_of(address: u64, end: u64) -> (u64, u64) {
    let (cell, len) = window_of(address, end, WINDOW);
    let start = address & !(TAIL_STEP - 1);
    (start, cell + len - start)
}

/// Of `windows` (start, bytes), the one an ask of `[address, end)` that
/// may take any window takes ([`find_any`]): the longest that holds the
/// whole range.
fn holder(windows: impl Iterator<Item = (u64, u64)>, address: u64, end: u64) -> Option<(u64, u64)> {
    windows
        .filter(|&(start, bytes)| start <= address && start + bytes >= end)
        .max_by_key(|&(start, bytes)| (bytes, std::cmp::Reverse(start)))
}

/// Whether windows may be smaller than their 4 MiB cell (a finer grid, or
/// tails): only then is there more than one window to choose from.
fn adaptive_windows() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("VICTORY_WINDOWS_ADAPTIVE"))
}

// Deterministic by address and length: descriptor creation and refresh must
// choose the same backing. Never shorten an unsized (root) binding here.
fn demand_window(address: u64, end: u64) -> (u64, u64) {
    let mut grid = window().min(1 << 20);
    while grid < WINDOW {
        let named = window_of(address, end, grid);
        if named.1 <= grid { return named; }
        grid *= 2;
    }
    window_of(address, end, WINDOW)
}

fn fine() -> bool {
    canonical_windows() || adaptive_windows() || tails() || window() < WINDOW
}

/// For the memory line: the bytes of title memory the windows alive lie
/// over (each byte once), beside the windows' own bytes in
/// [`memory`]: the difference is memory that is in more than one window,
/// which is copied once for each.
#[cfg(feature = "diagnostics")]
pub(crate) fn window_cover() -> u64 {
    let loose = LOOSE.write().unwrap_or_else(|e| e.into_inner());
    cover(loose.keys().copied())
}

/// The bytes `windows` (start, bytes; in order of start) lie over, each
/// byte once.
#[cfg_attr(not(any(test, feature = "diagnostics")), allow(dead_code))]
fn cover(windows: impl Iterator<Item = (u64, u64)>) -> u64 {
    let (mut covered, mut reached) = (0, 0);
    for (start, bytes) in windows {
        let end = start + bytes;
        if end > reached {
            covered += end - start.max(reached);
            reached = end;
        }
    }
    covered
}

/// Of `windows` (start, bytes; in order), the longest tail a tail ask at
/// `address` can take: the first that begins in the ask's cell at or below
/// the ask's page and ends where the cell ends.
fn longest_tail(windows: impl Iterator<Item = (u64, u64)>, address: u64, end: u64) -> Option<(u64, u64)> {
    let (cell, len) = window_of(address, end, WINDOW);
    let step = address & !(TAIL_STEP - 1);
    windows
        .filter(|&(start, bytes)| start >= cell && start <= step && start + bytes == cell + len)
        .min()
}

/// Whether `[address, address + len)` lies in one title buffer.
pub(crate) fn in_buffer(address: u64, len: u64) -> Option<(u64, u64)> {
    let end = address.checked_add(len)?;
    let map = buffers_read();
    let found = map.range(..=(address, usize::MAX)).rev().take(64).find(|(_, e)| e.end >= end);
    found.map(|(k, e)| (k.0, e.end - k.0))
}

/// Whether a title buffer of at most `most` bytes lies in `[address, address
/// + len)`, all of it or in part.
pub(crate) fn small_buffer_in(address: u64, len: u64, most: u64) -> bool {
    let map = buffers_read();
    map.range((address.saturating_sub(most), 0)..(address + len, 0))
        .any(|(key, entry)| entry.end > address && entry.end - key.0 <= most)
}

/// Bytes alive of [`by_address`] copies whose shader side is in the card's own
/// memory. It was a running total that only grew: copies that went were never
/// taken off, and a copy refused (over the limit) or not made (no memory) was
/// counted all the same, so once [`by_address`] had placed `VICTORY_MEMORY_CARD_MB`
/// over a run, every later copy went to the PC's memory whatever room the card
/// had.

/// Whether the card's limit for [`by_address`] copies counts the bytes alive (on by default;
/// `VICTORY_BY_ADDRESS_ALIVE=0`: a running total of every copy placed or tried, as before).
fn by_address_alive() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_BY_ADDRESS_ALIVE").is_none_or(|v| v != "0"))
}

#[cfg(test)]
fn reserve_card<T>(used: &AtomicU64, len: u64, most: u64, make: impl FnOnce() -> Option<T>) -> Option<T> {
    if used.fetch_add(len, Ordering::Relaxed) + len > most {
        used.fetch_sub(len, Ordering::Relaxed);
        return None;
    }
    let made = make();
    if made.is_none() {
        used.fetch_sub(len, Ordering::Relaxed);
    }
    made
}

/// Since the start, [`by_address`] copies whose shader side went to the PC's memory, and their
/// bytes: as the limit on the card's was reached or the card gave no buffer, and as the card
/// had no room by its own budget.
static BY_ADDRESS_PC: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

/// Counts a [`by_address`] copy of `len` bytes that went to the PC's memory (`room`: whether the
/// card's budget had room, so the limit or the card refused it) and says the counts: at the
/// first, then at every fiftieth.
fn by_address_in_pc(len: u64, room: bool, most: u64) {
    let at = if room { 0 } else { 2 };
    BY_ADDRESS_PC[at].fetch_add(1, Ordering::Relaxed);
    BY_ADDRESS_PC[at + 1].fetch_add(len, Ordering::Relaxed);
    let n = BY_ADDRESS_PC.each_ref().map(|n| n.load(Ordering::Relaxed));
    if (n[0] + n[2]) % 50 == 1 {
        tracing::info!(
            "copies by address whose shader side went to the PC's memory, since the start: {} ({} MB) at the limit of {} MB \
             on the card's (VICTORY_MEMORY_CARD_MB; {} MB of it alive now) or refused by the card, {} ({} MB) as the card's \
             budget had no room",
            n[0],
            n[1] >> 20,
            most >> 20,
            ADDRESS_LOCAL_BYTES.load(Ordering::Relaxed) >> 20,
            n[2],
            n[3] >> 20
        );
    }
}

/// A copy of the memory `[start, start + len)` (an arena of
/// [`crate::memory`]'s, its directory, title memory around a small buffer)
/// for the programs that find memory by address, on the card: the structures
/// rays are traced through, read with every step of every ray.
///
/// What shaders write there by address is not brought back, so the copy is
/// the only place that has it. The CPU's side holds the bytes as they were
/// last taken, and only dwords that changed since go up.
pub(crate) fn by_address(start: u64, len: u64) -> Option<Arc<Shadow>> {
    let host = host()?;
    if !cards() || !host.card_ready() {
        return None;
    }
    // At most so much on the card's own memory (4 GiB unless
    // `VICTORY_MEMORY_CARD_MB` says otherwise), and while it has room; past
    // that the side shaders see is in the PC's memory.
    static MOST: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    let most = *MOST.get_or_init(|| {
        let mb = std::env::var("VICTORY_MEMORY_CARD_MB").ok().and_then(|v| v.trim().parse::<u64>().ok());
        mb.unwrap_or(4096) << 20
    });
    let room = host.video_memory().is_none_or(|[budget, used, ..]| used + len < budget / 100 * 97);
    let (staging, data) = host.shared_buffer(len)?;
    let on_card = if room {
        crate::residency::reserve_growth(crate::memory_admission::GrowthKind::Local, len, true)
            .and_then(|growth| growth.make(|| {
                if by_address_alive() {
                    crate::memory_admission::try_card(&ADDRESS_LOCAL_BYTES, len, most, || host.uav_buffer(len))
                } else {
                    static USED: AtomicU64 = AtomicU64::new(0);
                    let made = if USED.fetch_add(len, Ordering::Relaxed) + len <= most { host.uav_buffer(len) } else { None };
                    if made.is_some() { ADDRESS_LOCAL_BYTES.fetch_add(len, Ordering::Relaxed); }
                    made
                }
            }))
    } else {
        None
    };
    // Placement diagnostics are cumulative successful allocation bytes, NOT live residency.
    static SHARED_FALLBACK: AtomicU64 = AtomicU64::new(0);
    static PLACEMENTS: AtomicU64 = AtomicU64::new(0);
    let local = on_card.is_some();
    let buffer = match on_card {
        Some(buffer) => buffer,
        None => host.shared_buffer(len)?.0,
    };
    if !local { SHARED_FALLBACK.fetch_add(len, Ordering::Relaxed); }
    let n = PLACEMENTS.fetch_add(1, Ordering::Relaxed) + 1;
    if n == 1 || n.is_multiple_of(64) {
        tracing::info!(local_mib = ADDRESS_LOCAL_BYTES.load(Ordering::Relaxed) >> 20,
            fallback_mib = SHARED_FALLBACK.load(Ordering::Relaxed) >> 20,
            budget_mib = most >> 20, "address-memory allocations (cumulative, includes current reservations)");
    }
    crate::host::name(&staging, || format!("title memory {start:#x}+{len:#x} by address, the CPU's side"));
    crate::host::name(&buffer, || format!("title memory {start:#x}+{len:#x} by address"));
    // (Counted down with the windows' on the card when it goes.)
    WINDOW_CARD_BYTES.fetch_add(len, Ordering::Relaxed);
    // SAFETY: a live buffer.
    let gpu = unsafe { buffer.GetGPUVirtualAddress() };
    let mut shadow = Shadow::new(buffer, data, gpu, start, len);
    shadow.window = true;
    shadow.address_local = local;
    shadow.changes_only.store(true, Ordering::Relaxed);
    shadow.card = Some(Card {
        staging,
        before: std::sync::OnceLock::new(),
        before_lock: Mutex::new(()),
        hash_known: Mutex::default(),
        dirty: Mutex::default(),
        sent: Mutex::default(),
        touched: Default::default(),
        me: std::sync::OnceLock::new(),
        size: len,
    });
    let shadow = Arc::new(shadow);
    carded(&shadow);
    Some(shadow)
}

// Actual backing resources are stored exactly once. A stable binding name
// can refer to a containing owner without adding another strong Arc or
// another GPU allocation. A binding cannot change while its owner is alive:
// descriptor creation and refresh lookup both use the same name.
type WindowKey = (u64, u64);
type WindowName = (WindowKey, bool); // nominal range, unsized root ask
struct LooseWindows<T> {
    owners: BTreeMap<WindowKey, Arc<T>>,
    aliases: BTreeMap<WindowName, WindowKey>,
}
impl<T> LooseWindows<T> {
    const fn new() -> Self { Self { owners: BTreeMap::new(), aliases: BTreeMap::new() } }
    fn insert(&mut self, key: WindowKey, owner: Arc<T>) {
        self.owners.insert(key, owner);
    }
    fn remove(&mut self, key: &WindowKey) -> Option<Arc<T>> { self.owners.remove(key) }
    // Both removal paths call this under the same write lock, before any
    // removed address can be given another backing resource.
    fn prune_aliases(&mut self) {
        let owners = &self.owners;
        self.aliases.retain(|_, key| owners.contains_key(key));
    }
    fn bound(&self, name: WindowName) -> Option<&Arc<T>> {
        if let Some(key) = self.aliases.get(&name) {
            if let Some(owner) = self.owners.get(key) {
                CANONICAL_HITS.fetch_add(1, Ordering::Relaxed);
                return Some(owner);
            }
        }
        self.owners.get(&name.0)
    }
    // Never replace a live binding name. Tests exercise this independently
    // of D3D12 resource construction.
    fn bind_key(&mut self, name: WindowName, key: WindowKey) -> Option<Arc<T>> {
        if let Some(owner) = self.bound(name) { return Some(owner.clone()); }
        if self.aliases.len() >= 16384 { return None; }
        let owner = self.owners.get(&key)?.clone();
        self.aliases.insert(name, key);
        Some(owner)
    }
}
impl LooseWindows<Shadow> {
    fn containing(&self, range: WindowKey, root: bool, allow_card: bool) -> Option<WindowKey> {
        // Only on a name miss. Bound the predecessor walk; an unexamined
        // candidate merely loses a reuse opportunity, never changes data.
        canonical_owner(self.owners.range(..=(range.0, u64::MAX)).rev().take(128)
            // Share ordinary nonlocal backing first: a mapped or two-sided
            // owner can have different write-back and resource-state rules.
            .filter(|(key, s)| {
                if s.place.is_some() || s.mapped { return false; }
                if s.card.is_none() { return true; }
                allow_card && s.tiled.is_none() && stage49_card_window_alias() && stage49_same_end(**key,range)
                    && !s.address_local && !s.changes_only.load(Ordering::Relaxed)
                    && !s.words_kept.load(Ordering::Relaxed)
                    && (!wc_no_back() || s.len < wc_no_back_min() || s.wc.load(Ordering::Relaxed)==1)
            })
            .map(|(key, _)| *key), range, root)
    }
    fn bind_existing(&mut self, name: WindowName) -> Option<Arc<Shadow>> {
        // Never evict an alias on capacity pressure: a descriptor may still
        // name it. Bounded bookkeeping, conservative exact allocation fallback.
        if self.aliases.len() >= 16384 { return None; }
        let key = self.containing(name.0, name.1,true)?;
        let owner = self.bind_key(name, key)?;
        CANONICAL_MADE.fetch_add(1, Ordering::Relaxed);
        CANONICAL_AVOIDED.fetch_add(name.0.1, Ordering::Relaxed);
        if owner.card.is_some() {
            STAGE49_ALIAS[0].fetch_add(1,Ordering::Relaxed);
            STAGE49_ALIAS[1].fetch_add(name.0.1,Ordering::Relaxed);
        }
        Some(owner)
    }
}
impl<T> std::ops::Deref for LooseWindows<T> {
    type Target = BTreeMap<WindowKey, Arc<T>>;
    fn deref(&self) -> &Self::Target { &self.owners }
}
static LOOSE: RwLock<LooseWindows<Shadow>> = RwLock::new(LooseWindows::new());

pub(crate) fn bounded_view_compatible() -> bool {
    !wc_no_back()
}

pub(crate) fn canonical_windows() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("VICTORY_WINDOWS_CANONICAL"))
}
static CANONICAL_HITS: AtomicU64 = AtomicU64::new(0);
static CANONICAL_MADE: AtomicU64 = AtomicU64::new(0);
static CANONICAL_TRANSIENT: AtomicU64 = AtomicU64::new(0);
static CANONICAL_AVOIDED: AtomicU64 = AtomicU64::new(0);
static BOUNDED_VIEWS: AtomicU64 = AtomicU64::new(0);

fn stage49_card_window_alias() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("VICTORY_STAGE49_CARD_WINDOW_ALIAS"))
}
fn stage49_same_end(owner: WindowKey, requested: WindowKey) -> bool {
    requested.1>0 && owner.0<=requested.0 && owner.0.checked_add(owner.1)
        .zip(requested.0.checked_add(requested.1)).is_some_and(|(a,b)|a==b)
}
static STAGE49_ALIAS: [AtomicU64;2] = [const { AtomicU64::new(0) };2];
fn canonical_owner(keys: impl Iterator<Item = WindowKey>, range: WindowKey, root: bool) -> Option<WindowKey> {
    let end = range.0.checked_add(range.1)?;
    keys.filter(|&(start, size)| start <= range.0 && start.checked_add(size)
        .is_some_and(|last| last >= end && (!root || last == end)))
        .min_by_key(|&(start, size)| (size, start))
}


pub(crate) fn root_cbv_demand() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("VICTORY_ROOT_CBV_DEMAND")) && canonical_windows()
}
static ROOT_DEMAND: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];
pub(crate) fn root_cbv_len(address: u64) -> u64 { (WINDOW - address % WINDOW).min(64 << 10) }
pub(crate) fn root_cbv_scratch() { ROOT_DEMAND[3].fetch_add(1, Ordering::Relaxed); }
pub(crate) fn root_cbv_owner(address: u64, len: u64) -> Option<Arc<Shadow>> {
    let end = address.checked_add(len)?;
    loose_named(address,end,false,true,Some(256 << 10))
}

/// `VICTORY_LOOSE_READ=1` (off): with `VICTORY_WINDOW_TAILS` or a grid finer
/// than the cell, every ask of a root view, and every sized ask, took the
/// windows' table for writing to choose its window, and the recording
/// threads queued behind each other there (SandBar: about 66 ms a frame of
/// waits with the camera turning, 5 ms with the look under the read lock).
/// With it the choice is looked up under the read lock first; only a window
/// not there yet takes the write lock. Port of the lookup half of
/// VIctory-SandBar d0132b24 (SandBar-developer), GPL-3.0. Read once.
///
/// Unset, it is on whenever windows are fine ([`fine`]), the only case it
/// acts in: 0.8.3 set a fine grid and tails on 16 GB PCs without it, a
/// layout never measured so. `=0` turns it off.
fn loose_read() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| match std::env::var("VICTORY_LOOSE_READ").ok().as_deref().map(str::trim) {
        Some("1") => true,
        Some("0") => false,
        _ => fine(),
    })
}

/// Since the start: the windows' table taken for writing by [`loose`], the
/// times it was held by another thread then (a wait), and new windows over
/// bytes another window that shaders write lies over too (two copies of
/// the same bytes, with nothing on the card keeping them alike).
static LOOSE_WRITES: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

/// The windows' table for writing, counted ([`LOOSE_WRITES`]); a wait is
/// said at powers of two.
fn loose_write() -> std::sync::RwLockWriteGuard<'static, LooseWindows<Shadow>> {
    LOOSE_WRITES[0].fetch_add(1, Ordering::Relaxed);
    let map = match LOOSE.try_write() {
        Ok(map) => map,
        Err(std::sync::TryLockError::Poisoned(e)) => e.into_inner(),
        Err(std::sync::TryLockError::WouldBlock) => {
            let n = LOOSE_WRITES[1].fetch_add(1, Ordering::Relaxed) + 1;
            if n.is_power_of_two() && n >= 64 {
                tracing::info!(
                    waits = n,
                    takes = LOOSE_WRITES[0].load(Ordering::Relaxed),
                    fine = fine(),
                    loose_read = loose_read(),
                    "the windows' table was waited for to write (VICTORY_LOOSE_READ: looks under the read lock first)"
                );
            }
            LOOSE.write().unwrap_or_else(|e| e.into_inner())
        }
    };
    if root_owner_on() { LOOSE_CHANGED.fetch_add(1, Ordering::SeqCst); }
    map
}

/// A new window `[start, start + len)` is made in `map`: counted if another
/// window there that shaders write lies over the same bytes ([`LOOSE_WRITES`]).
fn note_overlap(map: &BTreeMap<(u64, u64), Arc<Shadow>>, start: u64, len: u64) {
    if !fine() {
        return;
    }
    let (cell, _) = window_of(start, start + len, WINDOW);
    let over = map
        .range((cell, 0)..(start + len, 0))
        .any(|(&(s, l), shadow)| s < start + len && s + l > start && shadow.written());
    if over {
        let n = LOOSE_WRITES[2].fetch_add(1, Ordering::Relaxed) + 1;
        if n == 1 || n.is_power_of_two() {
            tracing::info!(
                so_far = n,
                "a new window lies over bytes another window that shaders write holds too: two copies on the card, \
                 nothing keeps them alike (VICTORY_WINDOW_KB / VICTORY_WINDOW_TAILS)"
            );
        }
    }
}

fn loose(address: u64, end: u64, unsized_ask: bool, any: bool) -> Option<Arc<Shadow>> {
    loose_named(address,end,unsized_ask,any,None)
}
fn note_loose_ask(shadow: &Shadow, address: u64, end: u64, unsized_ask: bool) {
    // (Read first: the lines are shared by all recording threads.)
    let now = crate::host::moment();
    if shadow.used.load(Ordering::Relaxed) != now {
        shadow.used.store(now, Ordering::Relaxed);
    }
    if shadow.asked[0].load(Ordering::Relaxed) > address {
        shadow.asked[0].fetch_min(address, Ordering::Relaxed);
    }
    if shadow.asked[1].load(Ordering::Relaxed) < end {
        shadow.asked[1].fetch_max(end, Ordering::Relaxed);
    }
    if unsized_ask {
        shadow.unsized_asks.fetch_add(1, Ordering::Relaxed);
    }
}

fn loose_named(address: u64, end: u64, unsized_ask: bool, any: bool, root_grid: Option<u64>) -> Option<Arc<Shadow>> {
    let (cell, _) = window_of(address, end, WINDOW);
    let canonical = canonical_windows();
    // One fixed ownership grid, including root views. The adaptive-size
    // policy is intentionally not combined with this one.
    let named = if let Some(grid) = root_grid { window_of(address,end,grid) }
        else if canonical { window_of(address, end, WINDOW) }
        else if adaptive_windows() && !unsized_ask { demand_window(address, end) }
        else { window_of(address, end, if unsized_ask { WINDOW } else { window() }) };
    // Under the lock, with the handing out: see `let_go_idle`.
    let note = |shadow: &Shadow| note_loose_ask(shadow, address, end, unsized_ask);
    // Stable names are resolved under a read lock on the hot path. A
    // temporary sized binding can use a containing owner without recording
    // an alias; it holds the actual Arc with the list that binds it.
    let name = (named, unsized_ask);
    if root_grid.is_some() {
        let map = LOOSE.read().unwrap_or_else(|e|e.into_inner());
        let full = window_of(address,end,WINDOW);
        if let Some(s) = map.get(&full).or_else(||map.get(&named)) {
            note(s); ROOT_DEMAND[0].fetch_add(1, Ordering::Relaxed); return Some(s.clone());
        }
    }
    if canonical {
        let map = LOOSE.read().unwrap_or_else(|e| e.into_inner());
        if let Some(shadow) = map.bound(name) {
            note(shadow);
            return Some(shadow.clone());
        }
        if any && !unsized_ask {
            if let Some(key) = map.containing((address, end - address), false,false) {
                if let Some(shadow) = map.get(&key) {
                    note(shadow);
                    CANONICAL_TRANSIENT.fetch_add(1, Ordering::Relaxed);
                    return Some(shadow.clone());
                }
            }
        }
        if let Some(key)=crate::wc65::probe_window(address,end,named.0,named.1,unsized_ask)
            && let Some(shadow)=map.get(&key)
        {
            note(shadow);crate::wc65::window_hit();return Some(shadow.clone());
        }
    }
    // The window is there already (nearly always): readers share the lock.
    if !canonical && !(unsized_ask && tails()) && !(any && fine() && !unsized_ask) {
        let map = LOOSE.read().unwrap_or_else(|e| e.into_inner());
        if let Some(shadow) = map.get(&named) {
            note(shadow);
            return Some(shadow.clone());
        }
    } else if !canonical && root_grid.is_none() && loose_read() {
        // (`VICTORY_LOOSE_READ`: a tail or a fine-grid ask looks for the window
        // it would take under the read lock too; only a new window takes the
        // write lock, below, where the same choice is made again.)
        let map = LOOSE.read().unwrap_or_else(|e| e.into_inner());
        let there = map.range((cell, 0)..=(address, u64::MAX)).map(|(key, _)| *key);
        let key = if unsized_ask && tails() {
            longest_tail(there, address, end).unwrap_or_else(|| tail_of(address, end))
        } else {
            holder(there, address, end).unwrap_or(named)
        };
        if let Some(shadow) = map.get(&key) {
            note(shadow);
            return Some(shadow.clone());
        }
    }
    let mut map = loose_write();
    if root_grid.is_some() {
        // This root binding is transient and holds the actual Arc. A
        // compatible containing resource can be used directly even if it
        // has two sides. Never manufacture a second partially overlapping
        // narrow owner: the caller uses the original full-window path.
        if let Some((_,s)) = map.iter().filter(|&(&(a,n),_)| a <= address && a.saturating_add(n) >= end)
            .min_by_key(|&(&(a,n),_)|(n,a)) {
            note(s); ROOT_DEMAND[0].fetch_add(1, Ordering::Relaxed); return Some(s.clone());
        }
        if map.iter().any(|(&(a,n),_)| a < named.0 + named.1 && named.0 < a.saturating_add(n)) {
            ROOT_DEMAND[2].fetch_add(1, Ordering::Relaxed); return None;
        }
    }
    if canonical {
        // Another recording thread may have published this name meanwhile.
        if let Some(shadow) = map.bound(name) {
            note(shadow);
            return Some(shadow.clone());
        }
        if any && !unsized_ask {
            if let Some(key) = map.containing((address, end - address), false,false) {
                if let Some(shadow) = map.get(&key) {
                    note(shadow);
                    CANONICAL_TRANSIENT.fetch_add(1, Ordering::Relaxed);
                    return Some(shadow.clone());
                }
            }
        } else if let Some(shadow) = map.bind_existing(name) {
            note(&shadow);
            return Some(shadow);
        }
    }
    let (start, len) = if canonical { named } else if unsized_ask && tails() {
        let there = map.range((cell, 0)..=(address, u64::MAX)).map(|(key, _)| *key);
        longest_tail(there, address, end).unwrap_or_else(|| tail_of(address, end))
    } else if any && fine() && !unsized_ask {
        // The windows that begin in the ask's cell at or below the ask (one
        // that begins in a cell below and reaches this far is passed over:
        // the ask then makes its own).
        let there = map.range((cell, 0)..=(address, u64::MAX)).map(|(key, _)| *key);
        holder(there, address, end).unwrap_or(named)
    } else {
        named
    };
    if let Some(shadow) = map.get(&(start, len)) {
        note(shadow);
        return Some(shadow.clone());
    }
    // The nominal window may include bytes no descriptor can address.
    // Resolve its actual reach against WC ownership before allocating it.
    let (start,len)=crate::wc65::resolve_window(address,end,start,len,unsized_ask);
    if let Some(shadow)=map.get(&(start,len)) {
        note(shadow);return Some(shadow.clone());
    }
    if crate::wc65::overlap(start,len){crate::wc65::stop("loose window overlaps native WC allocation",start,len);}
    if crate::heapfeed::overlaps(start,len){crate::heapfeed::stop("loose window would overlap feed",start,len);}
    note_overlap(&map, start, len);
    // In place, if asked for and the window's memory can be opened: the
    // window is the title's own memory, with nothing to copy.
    if let Some(placed) = crate::port::place_for(start, len, true).or_else(|| crate::inplace::place_for(start, len, true)) {
        let shadow = Arc::new(Shadow::placed(placed, start, len, true));
        note(&shadow);
        map.insert((start, len), shadow.clone());
        if root_grid.is_some() { ROOT_DEMAND[1].fetch_add(len, Ordering::Relaxed); }
        return Some(shadow);
    }
    // Tiled (`windows_tiled`): only a window of whole 64 KiB pages, and only
    // with one side (never in place, above, nor with two sides, below).
    let tiled = windows_tiled() && start.is_multiple_of(TILE as u64) && len.is_multiple_of(TILE as u64) && len > 0;
    // A tiled window: a reserved buffer with no mapping of its own, whose
    // pages get tiles of `kind` as they are filled (in card memory the CPU
    // maps, with the room kept for it while it is young).
    let tiled_window = |buffer: ID3D12Resource, kind: crate::tilepool::Kind, reserve: Option<Arc<Reserve>>| -> Arc<Shadow> {
        tiled_first();
        let mapped = kind == crate::tilepool::Kind::Mapped;
        crate::host::name(&buffer, || {
            format!("title memory {start:#x}+{len:#x} {}", if mapped { "mapped on the card, tiled" } else { "tiled" })
        });
        // SAFETY: a live buffer.
        let gpu = unsafe { buffer.GetGPUVirtualAddress() };
        let mut shadow = Shadow::new(buffer, std::ptr::null_mut(), gpu, start, len);
        shadow.window = true;
        shadow.mapped = mapped;
        shadow.tiled = Some(Tiled::new(kind, len, reserve));
        let at = tiled_at(kind);
        TILED[at][0].fetch_add(1, Ordering::Relaxed);
        TILED[at][1].fetch_add(len, Ordering::Relaxed);
        Arc::new(shadow)
    };
    // One buffer in the card's memory, filled by the CPU through the bus:
    // tiled, a reserved one, admitted by the tiles held and the room kept
    // for young windows (`window_mapped_tiled`). Refused, the window goes on
    // below: two sides if the card has room for it, else tiled in the PC's
    // memory, else one whole buffer there. (Without tiles of this kind the
    // whole buffer is asked for, as without tiled windows, and so it is when
    // the window was admitted but no reserved buffer could be made.)
    let mut whole_mapped = true;
    if tiled && !stage50_plain_sparse() && crate::tilepool::usable(crate::tilepool::Kind::Mapped) {
        match window_mapped_tiled(len) {
            Ok((buffer, reserve)) => {
                let shadow = tiled_window(buffer, crate::tilepool::Kind::Mapped, Some(reserve));
                note(&shadow);
                map.insert((start, len), shadow.clone());
                return Some(shadow);
            }
            Err(no_buffer) => whole_mapped = no_buffer,
        }
    }
    if whole_mapped && let Some((buffer, data)) = window_mapped_for(len) {
        crate::host::name(&buffer, || format!("title memory {start:#x}+{len:#x} mapped on the card"));
        // SAFETY: a live buffer.
        let gpu = unsafe { buffer.GetGPUVirtualAddress() };
        let mut shadow = Shadow::new(buffer, data, gpu, start, len);
        shadow.window = true;
        shadow.mapped = true;
        let shadow = Arc::new(shadow);
        note(&shadow);
        map.insert((start, len), shadow.clone());
        if root_grid.is_some() { ROOT_DEMAND[1].fetch_add(len, Ordering::Relaxed); }
        return Some(shadow);
    }
    // Keep normal local and mapped windows. For the experimental nonlocal
    // fallback, do not allocate a full staging resource just to discard it.
    // Only admit sparse owners before publishing a stable GPU address.
    let sparse_candidate = tiled && stage50_plain_sparse() && !windows_own()
        && crate::tilepool::usable(crate::tilepool::Kind::Plain);
    let initial=if sparse_candidate { stage50_initial_pages(start,len,address,end) } else { None };
    let early_card = if initial.is_some() { window_room_for(len) } else { None };
    let tried_card=initial.is_some();
    if let Some(pages)=initial && early_card.is_none() {
        STAGE50_SPARSE[0].fetch_add(1,Ordering::Relaxed);
        if let Some(buffer)=crate::tilepool::reserved_buffer(len) {
            let shadow=tiled_window(buffer,crate::tilepool::Kind::Plain,None);
            if shadow.stage50_admit_pages(pages).is_some() {
                STAGE50_SPARSE[1].fetch_add(1,Ordering::Relaxed);
                note(&shadow);
                if root_grid.is_some() { ROOT_DEMAND[1].fetch_add(len, Ordering::Relaxed); }
                map.insert((start,len),shadow.clone());
                return Some(shadow);
            }
            // Transaction failed: nothing mapped or published. The ordinary
            // committed resource below can still be used for this binding.
        }
        STAGE50_SPARSE[2].fetch_add(1,Ordering::Relaxed);
    }
    let Some((buffer,data))=host().and_then(|h|h.shared_buffer(len)) else {
        if let Some(on_card)=early_card {
            // window_room_for charged both ledgers, but no Shadow owns it.
            LOOSE_LOCAL_BYTES.fetch_sub(len,Ordering::Relaxed);
            WINDOW_CARD_BYTES.fetch_sub(len,Ordering::Relaxed);
            crate::host::retire_resource(on_card);
        }
        return None;
    };
    crate::host::name(&buffer, || format!("title memory {start:#x}+{len:#x}"));
    // With room for windows on the card (`window_card_most`): shaders get a
    // buffer there, and the one just made is the CPU's side.
    let card_choice=if tried_card { early_card.map(|buffer|(buffer,true)) } else { window_card_for(len) };
    let (buffer, card, loose_local) = match card_choice {
        Some((on_card, local)) => {
            crate::host::name(&on_card, || format!("title memory {start:#x}+{len:#x} on the card"));
            let card = Card {
                staging: buffer,
                before: std::sync::OnceLock::new(),
                before_lock: Mutex::new(()),
                hash_known: Mutex::default(),
                dirty: Mutex::default(),
                sent: Mutex::default(),
                touched: Default::default(),
                me: std::sync::OnceLock::new(),
                size: len,
            };
            (on_card, Some(card), local)
        }
        None => (buffer, None, false),
    };
    // SAFETY: a live buffer.
    let gpu = unsafe { buffer.GetGPUVirtualAddress() };
    tracing::debug!(
        start = format_args!("{start:#x}"),
        len,
        "loose memory copied to the host"
    );
    let mut shadow = Shadow::new(buffer, data, gpu, start, len);
    shadow.window = true;
    shadow.card = card;
    shadow.loose_local = loose_local;
    let shadow = Arc::new(shadow);
    if shadow.card.is_some() {
        carded(&shadow);
    }
    note(&shadow);
    map.insert((start, len), shadow.clone());
    if root_grid.is_some() { ROOT_DEMAND[1].fetch_add(len, Ordering::Relaxed); }
    Some(shadow)
}

/// Minimum bucket size for recycled [`exact`] buffers: D3D12 committed
/// resources already align to 64 KiB in virtual and physical memory, so
/// rounding small views up lets all views up to 64 KiB share one bucket at no
/// extra RAM cost.
const EXACT_MIN_ALLOC: u64 = 64 << 10;
/// Largest view length [`exact`] accepts.
const EXACT_MOST: u64 = 64 << 20;
/// Cached exact views before throttled pruning begins.
const EXACT_MANY: usize = 256;
/// Frames an unreferenced exact view stays cached before moving to quarantine.
const EXACT_IDLE_FRAMES: u64 = 2;
/// Additional frames an evicted exact buffer stays in quarantine before reuse
/// (on top of waiting for all GPU submissions started or queued at eviction).
const EXACT_QUARANTINE_FRAMES: u64 = 2;

/// Power-of-two host allocation size for a pooled [`exact`] view of `len` bytes.
fn exact_bucket(len: u64) -> u64 {
    len.max(EXACT_MIN_ALLOC).next_power_of_two().min(EXACT_MOST)
}

/// Host allocation size [`exact`] uses for `len` bytes under the current
/// pooling policy (`exact_bucket(len)` when pooled, `len.next_multiple_of(256)`
/// when `VICTORY_EXACT_POOL_MB=0`).
#[cfg(test)]
pub(crate) fn exact_alloc_size(len: u64) -> u64 {
    if exact_pool_limit() > 0 {
        exact_bucket(len)
    } else {
        len.next_multiple_of(256)
    }
}

/// Byte budget for quarantined + ready recycled buffers in [`exact`]
/// (`VICTORY_EXACT_POOL_MB`; `0` disables pooling and bucket rounding; unset
/// defaults to 256 MiB under limited host RAM, else 320 MiB).
fn exact_pool_limit_from(limited_ram: bool, override_mb: Option<u64>) -> u64 {
    match override_mb {
        Some(mb) => mb.saturating_mul(1 << 20),
        None if limited_ram => 256 << 20,
        None => 320 << 20,
    }
}

fn exact_pool_limit() -> u64 {
    static LIMIT: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *LIMIT.get_or_init(|| {
        let asked = std::env::var("VICTORY_EXACT_POOL_MB")
            .ok()
            .and_then(|v| v.trim().parse::<u64>().ok());
        exact_pool_limit_from(crate::residency::limited_host_ram(), asked)
    })
}

/// An evicted buffer waiting for both frame lag and GPU submission retirement
/// before re-entering the ready pool.
struct Quarantined<B> {
    evicted_frame: u64,
    retired_sub: u64,
    bucket: u64,
    item: B,
}

/// Quarantined and ready-to-reuse buffers for [`exact`], bounded by a byte
/// budget across both stages.
struct ExactPool<B> {
    quarantine: std::collections::VecDeque<Quarantined<B>>,
    ready: BTreeMap<u64, Vec<B>>,
    bytes: u64,
}

impl<B> ExactPool<B> {
    const fn new() -> Self {
        Self {
            quarantine: std::collections::VecDeque::new(),
            ready: BTreeMap::new(),
            bytes: 0,
        }
    }

    /// Moves quarantined buffers whose frame quarantine AND GPU submissions
    /// have both completed into the ready pool.
    fn graduate(&mut self, now_frame: u64, finished_sub: u64) {
        while let Some(front) = self.quarantine.front() {
            if now_frame < front.evicted_frame.saturating_add(EXACT_QUARANTINE_FRAMES)
                || finished_sub < front.retired_sub
            {
                break;
            }
            if let Some(done) = self.quarantine.pop_front() {
                self.ready.entry(done.bucket).or_default().push(done.item);
            }
        }
    }

    /// Places a newly evicted buffer into quarantine if `limit` allows; returns
    /// `Err(item)` if the pool is at capacity (caller must retire it).
    fn push_quarantine(
        &mut self,
        evicted_frame: u64,
        retired_sub: u64,
        bucket: u64,
        item: B,
        limit: u64,
    ) -> Result<(), B> {
        if self.bytes.saturating_add(bucket) > limit {
            return Err(item);
        }
        self.bytes += bucket;
        self.quarantine.push_back(Quarantined {
            evicted_frame,
            retired_sub,
            bucket,
            item,
        });
        Ok(())
    }

    /// Returns a buffer that was never exposed to any GPU command (e.g. lost an
    /// insert race) directly to the ready pool if `limit` allows.
    fn push_ready(&mut self, bucket: u64, item: B, limit: u64) -> Result<(), B> {
        if self.bytes.saturating_add(bucket) > limit {
            return Err(item);
        }
        self.bytes += bucket;
        self.ready.entry(bucket).or_default().push(item);
        Ok(())
    }

    /// Pops a ready buffer of exact `bucket` bytes after graduating eligible
    /// quarantined entries.
    fn pop_ready(&mut self, bucket: u64, now_frame: u64, finished_sub: u64) -> Option<B> {
        self.graduate(now_frame, finished_sub);
        let item = self.ready.get_mut(&bucket).and_then(Vec::pop)?;
        self.bytes = self.bytes.saturating_sub(bucket);
        Some(item)
    }

    /// Drains all already-retired ready buffers (used under host memory
    /// pressure), leaving still-quarantined entries safely untouched.
    fn drain_ready(&mut self) -> Vec<B> {
        let mut drained = Vec::new();
        for (bucket, items) in std::mem::take(&mut self.ready) {
            self.bytes = self.bytes.saturating_sub(bucket.saturating_mul(items.len() as u64));
            drained.extend(items);
        }
        drained
    }

    fn quarantined_count(&self) -> usize {
        self.quarantine.len()
    }
}

/// Persistently mapped host buffer held inside [`ExactPool`].
struct RecycledBuffer {
    buffer: ID3D12Resource,
    /// Persistent CPU write-back mapping of `buffer`, valid while `buffer` lives.
    data: usize,
    /// Upper bound of bytes previously touched in this buffer (`<= bucket`),
    /// zeroed before the buffer is handed out for a new view.
    dirty_len: u64,
}

/// Resets `pruning` to `false` even if a sweep unwinds.
struct PruneGuard<'a>(&'a std::sync::atomic::AtomicBool);

impl Drop for PruneGuard<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

/// Tuning knobs for an [`ExactStore`] lookup.
#[derive(Clone, Copy)]
struct ExactPolicy {
    many: usize,
    pool_limit: u64,
    count_global: bool,
}

/// Lock-stratified cache and quarantined buffer pool for [`exact`]:
/// - Read hits take only `map.read()` (no serialization across list threads).
/// - `map` and `pool` are never held simultaneously (deadlock-free).
/// - D3D12 buffer creation (`shared_buffer`) and overflow retirement run
///   outside every lock.
/// - GPU retirement watermarks are sampled after evicting entries from `map`,
///   so submissions started before eviction cannot race past quarantine.
struct ExactStore {
    map: RwLock<BTreeMap<(u64, u64), (Arc<Shadow>, AtomicU64)>>,
    pool: Mutex<ExactPool<RecycledBuffer>>,
    count: std::sync::atomic::AtomicUsize,
    tick: AtomicU64,
    next_prune: AtomicU64,
    pruning: std::sync::atomic::AtomicBool,
    /// `[asked, newly_allocated, recycled_from_pool]` since the last frame line.
    stats: [AtomicU64; 3],
}

impl ExactStore {
    const fn new() -> Self {
        Self {
            map: RwLock::new(BTreeMap::new()),
            pool: Mutex::new(ExactPool::new()),
            count: std::sync::atomic::AtomicUsize::new(0),
            tick: AtomicU64::new(0),
            next_prune: AtomicU64::new(0),
            pruning: std::sync::atomic::AtomicBool::new(false),
            stats: [const { AtomicU64::new(0) }; 3],
        }
    }

    /// Evicts idle, unreferenced entries from `map` (at most one thread at a
    /// time, throttled by `next_prune`), sampling the GPU retirement watermark
    /// after removal so submissions begun before eviction are covered, then
    /// moving entries into quarantine up to `policy.pool_limit` and retiring
    /// any overflow outside all locks.
    fn maybe_prune(
        &self,
        now_tick: u64,
        now_frame: u64,
        policy: ExactPolicy,
        pressure_pass: bool,
        sample_retired: impl FnOnce() -> u64,
    ) {
        if (!pressure_pass && (self.count.load(Ordering::Relaxed) < policy.many
            || now_tick < self.next_prune.load(Ordering::Relaxed)))
            || self
                .pruning
                .compare_exchange(false, true, Ordering::AcqRel, Ordering::Relaxed)
                .is_err()
        {
            return;
        }
        let _guard = PruneGuard(&self.pruning);
        let dead: Vec<Arc<Shadow>> = {
            let mut map = self.map.write().unwrap_or_else(|e| e.into_inner());
            if !pressure_pass && map.len() < policy.many {
                self.count.store(map.len(), Ordering::Relaxed);
                return;
            }
            let mut selected_bytes = 0u64;
            let keys: Vec<(u64, u64)> = map
                .iter()
                .filter_map(|(&key, (shadow, last_frame))| {
                    let idle = now_frame
                        >= last_frame.load(Ordering::Relaxed).saturating_add(EXACT_IDLE_FRAMES);
                    (idle
                        && Arc::strong_count(shadow) == 1
                        && crate::host::references(&shadow.buffer) == 1)
                        .then_some(key)
                })
                .take_while(|&(_, len)| {
                    // Conservative rounded allocation estimate. At least one eligible
                    // entry can be removed, at most ~64 MiB and 16 objects per pass.
                    if !pressure_pass { return true; }
                    let bytes = exact_bucket(len);
                    if selected_bytes != 0 && selected_bytes.saturating_add(bytes) > (64 << 20) { return false; }
                    selected_bytes = selected_bytes.saturating_add(bytes);
                    true
                })
                .take(if pressure_pass { 16 } else { usize::MAX })
                .collect();
            let mut removed = Vec::with_capacity(keys.len());
            for key in keys {
                if let Some((shadow, _)) = map.remove(&key) {
                    removed.push(shadow);
                }
            }
            let remaining = map.len();
            self.count.store(remaining, Ordering::Relaxed);
            let step = (remaining as u64 / 2).max(policy.many as u64);
            if !pressure_pass { self.next_prune.store(now_tick.saturating_add(step), Ordering::Relaxed); }
            removed
        };
        if dead.is_empty() {
            return;
        }
        if pressure_pass {
            tracing::info!(entries = dead.len(), logical_mib = dead.iter().map(|s| s.len).sum::<u64>() >> 20,
                "retiring idle exact views under host memory pressure");
        }
        // Sample after `map.remove` + write-lock release so no lookup can hand
        // out any entry in `dead` again and any submission begun in between is
        // included in `retired_sub`.
        let retired_sub = sample_retired();
        let mut to_retire: Vec<Arc<Shadow>> = Vec::new();
        if policy.pool_limit > 0 {
            let mut pool = self.pool.lock().unwrap_or_else(|e| e.into_inner());
            for shadow in dead {
                let bucket = exact_bucket(shadow.len);
                let dirty_len = shadow.len.next_multiple_of(256).min(bucket);
                if pool.bytes.saturating_add(bucket) <= policy.pool_limit {
                    let recycled = RecycledBuffer {
                        buffer: shadow.buffer.clone(),
                        data: shadow.data as usize,
                        dirty_len,
                    };
                    drop(shadow);
                    let _ = pool.push_quarantine(
                        now_frame,
                        retired_sub,
                        bucket,
                        recycled,
                        policy.pool_limit,
                    );
                } else {
                    to_retire.push(shadow);
                }
            }
        } else {
            to_retire = dead;
        }
        for shadow in to_retire {
            crate::host::retire(shadow);
        }
    }

    fn get_or_create(
        &self,
        address: u64,
        len: u64,
        now_frame: u64,
        policy: ExactPolicy,
        sample_retired: impl FnOnce() -> u64,
        finished_sub: impl FnOnce() -> u64,
    ) -> Option<Arc<Shadow>> {
        if len == 0 || len > EXACT_MOST || !address.is_multiple_of(4) {
            return None;
        }
        self.stats[0].fetch_add(1, Ordering::Relaxed);

        // Fast path: concurrent read hits take only the shared lock.
        {
            let map = self.map.read().unwrap_or_else(|e| e.into_inner());
            if crate::wc65::overlap(address,len){crate::wc65::stop("incompatible exact view of native WC allocation",address,len);}
            if crate::heapfeed::overlaps(address,len){crate::heapfeed::stop("incompatible exact typed view",address,len);}
            assert!(!crate::port::stage52_overlaps(address,len), "stage52 canonical port: incompatible exact view; disable experiment");
            if let Some((shadow, last_frame)) = map.get(&(address, len)) {
                last_frame.store(now_frame, Ordering::Relaxed);
                shadow.used.store(crate::host::moment(), Ordering::Relaxed);
                return Some(shadow.clone());
            }
        }

        let alloc_size = if policy.pool_limit > 0 {
            exact_bucket(len)
        } else {
            len.next_multiple_of(256)
        };
        let now_tick = self.tick.fetch_add(1, Ordering::Relaxed) + 1;
        self.maybe_prune(now_tick, now_frame, policy, false, sample_retired);

        let pooled = if policy.pool_limit > 0 {
            let mut pool = self.pool.lock().unwrap_or_else(|e| e.into_inner());
            pool.pop_ready(alloc_size, now_frame, finished_sub())
        } else {
            None
        };

        let (shadow, from_pool) = if let Some(recycled) = pooled {
            let data = recycled.data as *mut u8;
            if recycled.dirty_len > 0 {
                let clear = (recycled.dirty_len as usize).min(alloc_size as usize);
                // SAFETY: `data` is persistently mapped for `alloc_size` bytes
                // and this buffer graduated past frame quarantine and GPU
                // submission completion with no remaining references.
                unsafe { std::ptr::write_bytes(data, 0, clear) };
            }
            crate::host::name(&recycled.buffer, || format!("title view {address:#x}+{len:#x}"));
            // SAFETY: a live buffer recycled after GPU retirement.
            let gpu = unsafe { recycled.buffer.GetGPUVirtualAddress() };
            (Arc::new(Shadow::new(recycled.buffer, data, gpu, address, len)), true)
        } else {
            // Allocate completely outside all locks so list threads never
            // serialize on D3D12 resource creation.
            let (buffer, data) = host()?.shared_buffer(alloc_size)?;
            crate::host::name(&buffer, || format!("title view {address:#x}+{len:#x}"));
            // SAFETY: a live buffer.
            let gpu = unsafe { buffer.GetGPUVirtualAddress() };
            (Arc::new(Shadow::new(buffer, data, gpu, address, len)), false)
        };

        let mut lost_race: Option<Arc<Shadow>> = None;
        let out = {
            let mut map = self.map.write().unwrap_or_else(|e| e.into_inner());
            if crate::wc65::overlap(address,len){crate::wc65::stop("incompatible exact view of native WC allocation",address,len);}
            if crate::heapfeed::overlaps(address,len){crate::heapfeed::stop("incompatible exact typed view",address,len);}
            assert!(!crate::port::stage52_overlaps(address,len), "stage52 canonical port: incompatible exact view; disable experiment");
            if let Some((existing, last_frame)) = map.get(&(address, len)) {
                last_frame.store(now_frame, Ordering::Relaxed);
                existing.used.store(crate::host::moment(), Ordering::Relaxed);
                lost_race = Some(shadow);
                existing.clone()
            } else {
                map.insert((address, len), (shadow.clone(), AtomicU64::new(now_frame)));
                self.count.store(map.len(), Ordering::Relaxed);
                if from_pool {
                    self.stats[2].fetch_add(1, Ordering::Relaxed);
                } else {
                    self.stats[1].fetch_add(1, Ordering::Relaxed);
                    if policy.count_global {
                        OWN_MADE.fetch_add(1, Ordering::Relaxed);
                    }
                }
                shadow
            }
        };

        if let Some(unused) = lost_race {
            // Never seen by any GPU command: return directly to the ready pool
            // (already zeroed), or drop outside locks if the pool is full.
            if policy.pool_limit > 0 {
                let mut pool = self.pool.lock().unwrap_or_else(|e| e.into_inner());
                if pool.bytes.saturating_add(alloc_size) <= policy.pool_limit {
                    let recycled = RecycledBuffer {
                        buffer: unused.buffer.clone(),
                        data: unused.data as usize,
                        dirty_len: 0,
                    };
                    drop(unused);
                    let _ = pool.push_ready(alloc_size, recycled, policy.pool_limit);
                } else {
                    drop(pool);
                    drop(unused);
                }
            } else {
                drop(unused);
            }
        }

        Some(out)
    }

    /// Graduates retired entries and, under host memory pressure, drops ready
    /// pooled buffers outside the lock to return RAM to the OS.
    fn trim(&self, now_frame: u64, finished_sub: u64, pressured: bool) {
        let drained = {
            let mut pool = self.pool.lock().unwrap_or_else(|e| e.into_inner());
            pool.graduate(now_frame, finished_sub);
            if pressured {
                pool.drain_ready()
            } else {
                Vec::new()
            }
        };
        drop(drained);
    }

    fn snapshot(&self) -> (usize, usize, u64) {
        let kept = self.count.load(Ordering::Relaxed);
        let pool = self.pool.lock().unwrap_or_else(|e| e.into_inner());
        (kept, pool.quarantined_count(), pool.bytes)
    }
}

/// Copies of single buffer views' own bytes ([`exact`]), with concurrent read
/// lookup and a GPU-quarantined recycling pool.
static EXACT: ExactStore = ExactStore::new();

/// Called by [`let_go_idle`] during the once-per-second submission sweep.
fn trim_exact_pool(pressured: bool) {
    let (_, finished_sub) = crate::host::submissions();
    let frame = crate::frame::current();
    EXACT.trim(frame, finished_sub, pressured);
    if pressured && crate::residency::trim_speculative() {
        EXACT.maybe_prune(EXACT.tick.load(Ordering::Relaxed), frame,
            ExactPolicy { many: 0, pool_limit: 0, count_global: false }, true,
            || crate::host::submissions().0.saturating_add(crate::queue::queued()));
    }
}

/// A copy of the title memory `[address, address + len)` that starts at
/// `address` itself: for a buffer view whose bytes do not start on an
/// element of the copy its buffer has (`descriptor/host.rs` `view_home`).
/// A host view counts its first element from its buffer's start; a console
/// view starts at any address, and the title places views at ring
/// positions inside its big GPU heap. Such a view was refused and its slot
/// read zeros ("buffer view not on an element of its host copy", in every
/// run; upstream VIctory 86a5ed6 found its meshlet culling constants and
/// colour-bake parameter blocks among them and gives each a copy of its
/// own bytes, as here).
///
/// The copy is brought up to date and written back like any other (a list
/// refreshes the copy its view's slot shows, `buffer_copy`). Kept by
/// (start, bytes) for as long as a list or a slot holds it; idle entries are
/// pruned periodically into a GPU-quarantined power-of-two pool so ring-buffer
/// turnover reuses host buffers without per-frame D3D12 allocations.
pub(crate) fn exact(address: u64, len: u64) -> Option<Arc<Shadow>> {
    EXACT.get_or_create(
        address,
        len,
        crate::frame::current(),
        ExactPolicy {
            many: EXACT_MANY,
            pool_limit: exact_pool_limit(),
            count_global: true,
        },
        || {
            let (started, _) = crate::host::submissions();
            started.saturating_add(crate::queue::queued())
        },
        || crate::host::submissions().1,
    )
}

/// Copies of single views' bytes made since the start.
pub(crate) static OWN_MADE: AtomicU64 = AtomicU64::new(0);

/// With the frame line: the buffer views that got a copy of their own
/// bytes ([`exact`]), per frame over `frames`, and the copies kept/pooled now.
/// Nothing while there are none.
pub(crate) fn exact_line(frames: f64) {
    let [asked, made, reused] = [0, 1, 2].map(|i| EXACT.stats[i].swap(0, Ordering::Relaxed));
    if asked == 0 {
        return;
    }
    let (kept, quarantined, pooled_bytes) = EXACT.snapshot();
    tracing::info!(
        "buffer views off their copy's elements (they were refused and read zeros; VICTORY_VIEW_BYTES=0 refuses them again): \
         {:.1} asked for per frame, {:.1} new + {:.1} recycled copies per frame, {kept} kept ({quarantined} quarantined, {} MiB pooled)",
        asked as f64 / frames,
        made as f64 / frames,
        reused as f64 / frames,
        pooled_bytes >> 20,
    );
}

#[cfg(test)]
mod write_combined_tests {
    use super::{is_write_combined, title_memory_write_combined, write_combined_freed};

    /// A copy counts as write-combined only inside one such region, and not
    /// after the region is let go (part of it or the whole allocation).
    #[test]
    fn write_combined_regions() {
        // Addresses of their own: other tests share the registry.
        let base = 0x7f00_0000_0000usize;
        title_memory_write_combined(base, 0x100_0000);
        assert!(is_write_combined(base as u64, 0x1000));
        assert!(is_write_combined(base as u64 + 0xff_f000, 0x1000));
        assert!(
            !is_write_combined(base as u64 + 0xff_f000, 0x2000),
            "past its end"
        );
        assert!(
            !is_write_combined(base as u64 - 0x1000, 0x2000),
            "before its start"
        );
        write_combined_freed(base + 0x10_0000, 0x1000);
        assert!(
            !is_write_combined(base as u64, 0x1000),
            "part of it decommitted"
        );
        let other = base + 0x1000_0000;
        title_memory_write_combined(other, 0x10_0000);
        write_combined_freed(other, 0);
        assert!(
            !is_write_combined(other as u64, 0x1000),
            "the allocation released"
        );
    }
}

#[cfg(test)]
mod gpu_readonly_tests {
    use super::{GPU_READONLY, cut_gpu_readonly, gpu_readonly_bounds, gpu_writable_parts, overlaps_gpu_readonly, within_gpu_readonly};

    /// The guard's trip rule: a piece wholly inside read-only memory is within it; one that
    /// straddles its edge, or lies beside it, is not.
    #[test]
    fn only_a_piece_wholly_inside_read_only_memory_is_within_it() {
        let base = 0x7e40_0000_0000u64;
        {
            let mut all = GPU_READONLY.write().unwrap();
            all.push((base + 0x1_0000, base + 0x4_0000));
            all.sort_unstable();
            gpu_readonly_bounds(&all);
        }
        assert!(within_gpu_readonly(base + 0x2_0000, 0x1_0000), "inside");
        assert!(within_gpu_readonly(base + 0x1_0000, 0x3_0000), "the whole interval");
        assert!(!within_gpu_readonly(base + 0x8000, 0x1_0000), "straddles the start");
        assert!(!within_gpu_readonly(base + 0x3_8000, 0x1_0000), "straddles the end");
        assert!(!within_gpu_readonly(base, 0x1_0000), "beside it");
        assert!(overlaps_gpu_readonly(base + 0x8000, 0x1_0000), "a straddle still overlaps (the check's rule)");
        let mut all = GPU_READONLY.write().unwrap();
        all.retain(|&(a, _)| a != base + 0x1_0000);
        gpu_readonly_bounds(&all);
    }

    /// A read-only interval cut out of declared ranges: a hole in the middle
    /// leaves two parts, a range all inside it none, and ranges beside it
    /// are left whole.
    #[test]
    fn read_only_parts_are_cut_out() {
        let base = 0x7e20_0000_0000u64;
        {
            let mut all = GPU_READONLY.write().unwrap();
            all.push((base + 0x2_0000, base + 0x5_0000));
            all.sort_unstable();
            gpu_readonly_bounds(&all);
        }
        assert_eq!(gpu_writable_parts(base + 0x3_0000, 0x1_0000), Some(vec![]));
        assert_eq!(
            gpu_writable_parts(base, 0x8_0000),
            Some(vec![(base, base + 0x2_0000), (base + 0x5_0000, base + 0x8_0000)])
        );
        assert_eq!(gpu_writable_parts(base, 0x4_0000), Some(vec![(base, base + 0x2_0000)]));
        assert_eq!(gpu_writable_parts(base, 0x2_0000), None);
        assert_eq!(gpu_writable_parts(base + 0x5_0000, 0x3_0000), None);
        assert!(overlaps_gpu_readonly(base + 0x4_f000, 0x2000));
        assert!(!overlaps_gpu_readonly(base + 0x5_0000, 0x1000));
        let mut all = GPU_READONLY.write().unwrap();
        all.retain(|&(a, _)| a != base + 0x2_0000);
        gpu_readonly_bounds(&all);
    }

    /// Two neighbouring read-only allocations are one interval; letting the
    /// second go leaves its addresses writable and the first still read-only.
    #[test]
    fn a_freed_neighbour_is_writable_again() {
        let base = 0x7e30_0000_0000u64;
        let (a, b) = ((base, base + 0x1_0000), (base + 0x1_0000, base + 0x3_0000));
        {
            let mut all = GPU_READONLY.write().unwrap();
            // As noting them merges them.
            all.push((a.0, b.1));
            all.sort_unstable();
            gpu_readonly_bounds(&all);
        }
        cut_gpu_readonly(b.0, b.1);
        assert!(!overlaps_gpu_readonly(b.0, b.1 - b.0));
        assert!(overlaps_gpu_readonly(a.0, a.1 - a.0));
        assert_eq!(gpu_writable_parts(a.0, b.1 - a.0), Some(vec![b]));
        cut_gpu_readonly(a.0, a.1);
        assert!(!overlaps_gpu_readonly(a.0, b.1 - a.0));
    }
}

#[cfg(test)]
mod window_tests {
    use super::{
        WINDOW, cover, default_card_limits_mb, demand_window, grid, holder, longest_tail, resolve_card_limits,
        tail_of, window_of,
    };

    #[test]
    fn card_limits_scale_with_local_vram_budget() {
        const GIB: u64 = 1 << 30;
        const MIB: u64 = 1 << 20;

        // Unknown (WARP / query failure): the old baseline. <= 12 GiB: 18% of
        // the budget, 512 to 2048 MiB.
        assert_eq!(default_card_limits_mb(None), (16, 512));
        assert_eq!(default_card_limits_mb(Some(2 * GIB)), (16, 512));
        assert_eq!(default_card_limits_mb(Some(8 * GIB)), (16, 1474));
        assert_eq!(default_card_limits_mb(Some(11229 * MIB)), (16, 2021));
        assert_eq!(default_card_limits_mb(Some(12 * GIB)), (16, 2048));

        // 16 GB tier (> 12 GiB, < 20 GiB), including WDDM budgets around 13.5â€“15 GiB.
        assert_eq!(default_card_limits_mb(Some(13 * GIB)), (4, 2048));
        assert_eq!(default_card_limits_mb(Some(14 * GIB)), (4, 2048));
        assert_eq!(default_card_limits_mb(Some(15 * GIB)), (4, 2048));
        assert_eq!(default_card_limits_mb(Some(16 * GIB)), (4, 2048));

        // 24â€“32+ GB tier (>= 20 GiB): 1 MiB min, 25% of budget capped at 8192 MiB.
        assert_eq!(default_card_limits_mb(Some(20 * GIB)), (1, 5120));
        assert_eq!(default_card_limits_mb(Some(24 * GIB)), (1, 6144));
        assert_eq!(default_card_limits_mb(Some(32 * GIB)), (1, 8192));
        assert_eq!(default_card_limits_mb(Some(48 * GIB)), (1, 8192));

        // Explicit env overrides always win, clamp min to >= 1 MiB, and saturate on overflow.
        assert_eq!(resolve_card_limits(Some(32 * GIB), Some(8), Some(4096)), (8 * MIB, 4096 * MIB));
        assert_eq!(resolve_card_limits(Some(12 * GIB), Some(0), Some(1024)), (MIB, 1024 * MIB));
        assert_eq!(resolve_card_limits(None, Some(u64::MAX), Some(u64::MAX)), (u64::MAX, u64::MAX));
        assert_eq!(resolve_card_limits(None, None, None), (16 * MIB, 512 * MIB));
    }

    #[test]
    fn window_room_follows_the_budget() {
        const GIB: u64 = 1 << 30;
        assert_eq!(super::default_window_card_mb(None), 0);
        assert_eq!(super::default_window_card_mb(Some(6 * GIB)), 0);
        // An 8 GB card's budget (#441: 7,215 MB).
        assert_eq!(super::default_window_card_mb(Some(7215 << 20)), 649);
        assert_eq!(super::default_window_card_mb(Some(8 * GIB)), 737);
        assert_eq!(super::default_window_card_mb(Some(11229 << 20)), 1010);
        assert_eq!(super::default_window_card_mb(Some(24 * GIB)), 1024);
    }

    /// An ask that may take any window takes the longest that holds all of
    /// it, and none that holds only a part.
    #[test]
    fn an_ask_takes_the_longest_window_that_holds_it() {
        let cell = 0xd_1200_0000u64;
        let (ask, end) = (cell + 0x9_0000, cell + 0xb_0000);
        assert_eq!(holder([].into_iter(), ask, end), None);
        let there = [
            (cell, 0x4_0000),            // ends below the ask
            (cell + 0x8_0000, 0x2_0000), // holds its first half only
            (cell + 0x8_0000, 0x4_0000), // holds it
            (cell + 0x4_0000, 0x10_0000), // holds it, longer
            (cell + 0xa_0000, 0x40_0000), // begins above it
        ];
        assert_eq!(holder(there.into_iter(), ask, end), Some((cell + 0x4_0000, 0x10_0000)));
        // Of two as long, the one that begins lower.
        let two = [(cell + 0x8_0000, 0x8_0000), (cell + 0x4_0000, 0x8_0000)];
        assert_eq!(holder(two.into_iter(), ask, end), Some((cell + 0x4_0000, 0x8_0000)));
    }

    /// What windows lie over counts each byte once.
    #[test]
    fn overlapping_windows_cover_their_memory_once() {
        assert_eq!(cover([].into_iter()), 0);
        let apart = [(0x10_0000u64, 0x4_0000u64), (0x20_0000, 0x4_0000)];
        assert_eq!(cover(apart.into_iter()), 0x8_0000);
        // One inside another, one overlapping its end, one touching.
        let over = [
            (0x10_0000u64, 0x10_0000u64),
            (0x14_0000, 0x4_0000),
            (0x1c_0000, 0x8_0000),
            (0x24_0000, 0x4_0000),
        ];
        assert_eq!(cover(over.into_iter()), 0x18_0000);
    }

    /// A tail runs from the ask's page to the end of its 4 MiB cell, and an
    /// ask takes the longest tail there is that holds it.
    #[test]
    fn tails_run_to_the_cells_end_and_the_longest_is_taken() {
        let cell = 0xd_1200_0000u64;
        let ask = cell + 0x12_3456;
        assert_eq!(tail_of(ask, ask + 1), (cell + 0x10_0000, WINDOW - 0x10_0000));
        // The cell's first page: the whole cell, the window there always was.
        assert_eq!(tail_of(cell + 0xffff, cell + 0x1_0000), (cell, WINDOW));
        let end = cell + WINDOW;
        let tail = |from: u64| (cell + from, WINDOW - from);
        // Nothing there, or only tails that begin above the ask.
        assert_eq!(longest_tail([].into_iter(), ask, ask + 1), None);
        assert_eq!(longest_tail([tail(0x20_0000)].into_iter(), ask, ask + 1), None);
        // The longest of those that hold the ask; windows that do not reach
        // the cell's end (cut on a finer grid for asks with a length) and
        // windows of other cells are not tails.
        let there = [
            (cell - WINDOW, WINDOW),
            (cell, 0x4_0000),
            tail(0x8_0000),
            tail(0x10_0000),
            (cell + 0x10_0000, 0x4_0000),
            tail(0x20_0000),
        ];
        assert_eq!(longest_tail(there.into_iter(), ask, ask + 1), Some(tail(0x8_0000)));
        let (start, bytes) = tail(0x8_0000);
        assert!(start <= ask && start + bytes == end);
        // The whole cell's window is the longest tail of all.
        let with_whole = [(cell, WINDOW), tail(0x8_0000)];
        assert_eq!(longest_tail(with_whole.into_iter(), ask, ask + 1), Some((cell, WINDOW)));
    }

    /// The setting takes powers of two from 64 KiB to 4 MiB; anything else
    /// leaves the grid as it was.
    #[test]
    fn the_grid_is_a_power_of_two_or_the_default() {
        assert_eq!(grid(None), WINDOW);
        assert_eq!(grid(Some(4096)), WINDOW);
        assert_eq!(grid(Some(1024)), 1 << 20);
        assert_eq!(grid(Some(256)), 256 << 10);
        assert_eq!(grid(Some(64)), 64 << 10);
        for bad in [0, 32, 100, 1000, 8192] {
            assert_eq!(grid(Some(bad)), WINDOW, "{bad}");
        }
    }

    /// A window holds its ask and is cut on the grid; on the default grid
    /// it is the window there always was.
    #[test]
    fn stage10_demand_windows_hold_the_requested_bytes() {
        for (address, len) in [(0x123456, 64), (0x1ffff0, 64), (0x3ffff0, 64), (0x1fffff, 6 << 20)] {
            let end = address + len;
            let (start, bytes) = demand_window(address, end);
            assert!(start <= address && start + bytes >= end);
            assert_eq!((start, bytes), demand_window(address, end));
        }
    }

    #[test]
    fn windows_hold_their_ask_on_the_grid() {
        let (address, end) = (0xd_1234_5678u64, 0xd_1234_5678u64 + 0x9000);
        assert_eq!(window_of(address, end, WINDOW), (0xd_1200_0000, 4 << 20));
        assert_eq!(window_of(address, end, 1 << 20), (0xd_1230_0000, 1 << 20));
        assert_eq!(window_of(address, end, 256 << 10), (0xd_1234_0000, 256 << 10));
        // An ask across a grid line takes both cells.
        let end = address + 0x4_0000;
        assert_eq!(window_of(address, end, 256 << 10), (0xd_1234_0000, 512 << 10));
        for g in [64u64 << 10, 256 << 10, 1 << 20, WINDOW] {
            let (start, len) = window_of(address, end, g);
            assert!(start <= address && start + len >= end);
            assert!(start % g == 0 && len % g == 0);
        }
    }
}

#[cfg(test)]
mod exact_tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    use windows::core::Interface;

    use super::{
        EXACT_IDLE_FRAMES, EXACT_MIN_ALLOC, EXACT_MOST, EXACT_QUARANTINE_FRAMES, ExactPolicy,
        ExactPool, ExactStore, exact_bucket, exact_pool_limit_from,
    };

    #[test]
    fn exact_buckets_round_to_power_of_two_at_least_64k() {
        assert_eq!(exact_bucket(1), EXACT_MIN_ALLOC);
        assert_eq!(exact_bucket(456), EXACT_MIN_ALLOC);
        assert_eq!(exact_bucket(EXACT_MIN_ALLOC), EXACT_MIN_ALLOC);
        assert_eq!(exact_bucket(EXACT_MIN_ALLOC + 1), 128 << 10);
        assert_eq!(exact_bucket(300 << 10), 512 << 10);
        assert_eq!(exact_bucket(EXACT_MOST), EXACT_MOST);
    }

    #[test]
    fn exact_pool_limit_adapts_to_ram_and_override() {
        const MIB: u64 = 1 << 20;
        assert_eq!(exact_pool_limit_from(false, None), 320 * MIB);
        assert_eq!(exact_pool_limit_from(true, None), 256 * MIB);
        assert_eq!(exact_pool_limit_from(false, Some(0)), 0);
        assert_eq!(exact_pool_limit_from(true, Some(128)), 128 * MIB);
        assert_eq!(exact_pool_limit_from(false, Some(u64::MAX)), u64::MAX);
    }

    #[test]
    fn quarantine_waits_for_both_frames_and_gpu_submissions() {
        let mut pool: ExactPool<u32> = ExactPool::new();
        let b = EXACT_MIN_ALLOC;
        assert!(pool.push_quarantine(10, 50, b, 1, 2 * b).is_ok());
        assert!(pool.push_quarantine(10, 55, b, 2, 2 * b).is_ok());
        // Over capacity: rejected and returned to caller for retirement.
        assert_eq!(pool.push_quarantine(10, 60, b, 3, 2 * b), Err(3));
        assert_eq!(pool.bytes, 2 * b);
        assert_eq!(pool.quarantined_count(), 2);

        // Submission finished, but fewer than QUARANTINE_FRAMES elapsed: still held.
        assert_eq!(pool.pop_ready(b, 10 + EXACT_QUARANTINE_FRAMES - 1, 100), None);
        // Enough frames elapsed, but GPU submission 50 still in flight: still held.
        assert_eq!(pool.pop_ready(b, 10 + EXACT_QUARANTINE_FRAMES, 49), None);
        // Submission 50 finished, submission 55 still in flight: only #1 graduates.
        assert_eq!(pool.pop_ready(b, 10 + EXACT_QUARANTINE_FRAMES, 50), Some(1));
        assert_eq!(pool.quarantined_count(), 1);
        assert_eq!(pool.bytes, b);
        // Submission 55 finished: #2 graduates.
        assert_eq!(pool.pop_ready(b, 10 + EXACT_QUARANTINE_FRAMES, 55), Some(2));
        assert_eq!(pool.quarantined_count(), 0);
        assert_eq!(pool.bytes, 0);
    }

    #[test]
    fn drain_ready_frees_retired_buffers_without_touching_quarantine() {
        let mut pool: ExactPool<u32> = ExactPool::new();
        let b = EXACT_MIN_ALLOC;
        assert!(pool.push_ready(b, 10, 3 * b).is_ok());
        assert!(pool.push_quarantine(5, 20, b, 20, 3 * b).is_ok());
        assert_eq!(pool.bytes, 2 * b);

        let drained = pool.drain_ready();
        assert_eq!(drained, vec![10]);
        assert_eq!(pool.quarantined_count(), 1);
        assert_eq!(pool.bytes, b);
    }

    #[test]
    fn pressure_prunes_idle_exact_views_below_normal_count_without_pooling() {
        if crate::host::host().is_none() { return; }
        let store = ExactStore::new();
        let policy = ExactPolicy { many: 256, pool_limit: 4 * EXACT_MIN_ALLOC, count_global: false };
        let first = store.get_or_create(0x10_0000, 1024, 1, policy, || 0, || 0).unwrap();
        let held = store.get_or_create(0x20_0000, 1024, 1, policy, || 0, || 0).unwrap();
        drop(first);
        store.maybe_prune(0, 1 + EXACT_IDLE_FRAMES,
            ExactPolicy { many: 0, pool_limit: 0, count_global: false }, true, || 0);
        assert_eq!(store.snapshot(), (1, 0, 0));
        assert!(store.map.read().unwrap().contains_key(&(0x20_0000, 1024)));
        drop(held);
    }

    #[test]
    fn exact_recycles_quarantined_gpu_buffer_and_zeroes_stale_bytes() {
        if crate::host::host().is_none() {
            return; // no host GPU
        }
        let store = ExactStore::new();
        let policy = ExactPolicy {
            many: 2,
            pool_limit: 4 * EXACT_MIN_ALLOC,
            count_global: false,
        };

        // Invalid asks are rejected without touching the host.
        assert!(store.get_or_create(0x1000, 0, 1, policy, || 0, || 0).is_none());
        assert!(store.get_or_create(0x1002, 16, 1, policy, || 0, || 0).is_none());
        assert!(store.get_or_create(0x1000, EXACT_MOST + 4, 1, policy, || 0, || 0).is_none());

        // Populate two entries on frame 1 so the map reaches `many = 2`.
        let first = store.get_or_create(0x1_0000, 1024, 1, policy, || 10, || 10).unwrap();
        let hit = store.get_or_create(0x1_0000, 1024, 1, policy, || 10, || 10).unwrap();
        assert!(Arc::ptr_eq(&first, &hit));
        assert_eq!(first.width(), EXACT_MIN_ALLOC);
        drop(hit);

        // Dirty every byte of the first buffer's view so reuse must zero it.
        // SAFETY: `first.data` is mapped for `EXACT_MIN_ALLOC >= 1024` bytes.
        unsafe { std::ptr::write_bytes(first.data, 0xAB, 1024) };
        let first_raw = first.buffer.as_raw() as usize;
        drop(first);

        let second = store.get_or_create(0x2_0000, 512, 1, policy, || 10, || 10).unwrap();
        // Keep `second` held by the caller so pruning skips it and evicts only `first`.
        // Verify `sample_retired` runs only AFTER eviction removes `first` from the map.
        let evict_frame = 1 + EXACT_IDLE_FRAMES;
        let sampled_after_evict = AtomicBool::new(false);
        let third = store
            .get_or_create(
                0x3_0000,
                512,
                evict_frame,
                policy,
                || {
                    sampled_after_evict.store(store.snapshot().0 == 1, Ordering::Relaxed);
                    20
                },
                || 10,
            )
            .unwrap();
        assert!(sampled_after_evict.load(Ordering::Relaxed), "watermark must be sampled after map eviction");
        assert_eq!(store.snapshot().1, 1, "idle unreferenced entry enters quarantine");
        assert_eq!(store.stats[1].load(Ordering::Relaxed), 3);
        assert_eq!(store.stats[2].load(Ordering::Relaxed), 0);

        // Before GPU submission 20 finishes, quarantine does not hand out `first`.
        let ready_frame = evict_frame + EXACT_QUARANTINE_FRAMES;
        let fourth = store.get_or_create(0x4_0000, 256, ready_frame, policy, || 20, || 19).unwrap();
        assert_ne!(fourth.buffer.as_raw() as usize, first_raw);
        assert_eq!(store.stats[2].load(Ordering::Relaxed), 0);

        // Once both frame lag and GPU submission 20 finish, `first` is recycled
        // into the next 64 KiB ask and all previously dirty bytes are zeroed.
        let recycled = store.get_or_create(0x5_0000, 256, ready_frame, policy, || 20, || 20).unwrap();
        assert_eq!(recycled.buffer.as_raw() as usize, first_raw, "expected recycled D3D12 resource");
        assert_eq!(store.stats[2].load(Ordering::Relaxed), 1);
        // SAFETY: `recycled.data` is mapped for `EXACT_MIN_ALLOC >= 1024` bytes.
        let bytes = unsafe { std::slice::from_raw_parts(recycled.data, 1024) };
        assert!(bytes.iter().all(|&b| b == 0), "recycled buffer must not leak stale bytes");

        // Under memory pressure, ready buffers are drained cleanly.
        drop(second);
        drop(third);
        drop(fourth);
        drop(recycled);
        store.trim(ready_frame + 10, 100, true);
        assert_eq!(store.snapshot().2, 0);
    }

    #[test]
    fn exact_pool_disabled_keeps_256_byte_allocation_size() {
        if crate::host::host().is_none() {
            return; // no host GPU
        }
        let store = ExactStore::new();
        let disabled = ExactPolicy {
            many: 64,
            pool_limit: 0,
            count_global: false,
        };
        let s = store.get_or_create(0x20_0000, 128, 1, disabled, || 0, || 0).unwrap();
        assert_eq!(s.width(), 256, "pool_limit=0 must not round small views up to 64 KiB");
    }

    #[test]
    fn exact_concurrent_misses_return_the_same_shadow_and_pool_losers() {
        if crate::host::host().is_none() {
            return; // no host GPU
        }
        let store = Arc::new(ExactStore::new());
        let policy = ExactPolicy {
            many: 64,
            pool_limit: 16 * EXACT_MIN_ALLOC,
            count_global: false,
        };

        let barrier = Arc::new(std::sync::Barrier::new(8));
        let mut handles = Vec::new();
        for _ in 0..8 {
            let store = store.clone();
            let barrier = barrier.clone();
            handles.push(std::thread::spawn(move || {
                barrier.wait();
                let mut out = Vec::new();
                for k in 0..8u64 {
                    let s = store
                        .get_or_create(0x10_0000 + k * 0x1000, 456, 1, policy, || 0, || 0)
                        .unwrap();
                    out.push(s);
                }
                out
            }));
        }
        let results: Vec<Vec<Arc<super::Shadow>>> =
            handles.into_iter().map(|h| h.join().unwrap()).collect();
        for k in 0..8 {
            let winner = &results[0][k];
            for thread in &results[1..] {
                assert!(Arc::ptr_eq(winner, &thread[k]), "every thread sees one canonical Shadow");
            }
        }
        assert_eq!(store.snapshot().0, 8);
        assert_eq!(store.stats[1].load(Ordering::Relaxed) + store.stats[2].load(Ordering::Relaxed), 8);
    }
}

/// For device-removed reports: the copy of title memory whose host range
/// starts closest below host GPU address `va`, and where `va` is in it.
pub(crate) fn near(va: u64) -> String {
    let mut all: Vec<(u64, u64, u64)> = buffers()
        .values()
        .filter_map(|e| e.shadow.as_deref().map(|s| (s.gpu, s.start, s.len)))
        .collect();
    all.extend(
        LOOSE
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .values()
            .map(|s| (s.gpu, s.start, s.len)),
    );
    let below = all.iter().filter(|c| c.0 <= va).max();
    let above = all.iter().filter(|c| c.0 > va).min();
    let mut text = match below {
        Some(&(gpu, start, len)) => format!(
            "; the nearest title memory copy below it: {start:#x}+{len:#x} at host {gpu:#x}, offset {:#x}",
            va - gpu
        ),
        None => "; no title memory copy below it".into(),
    };
    if let Some(&(gpu, start, len)) = above {
        text.push_str(&format!(
            "; the nearest above: {start:#x}+{len:#x} at host {gpu:#x} ({} copies in all)",
            all.len()
        ));
    }
    text
}

#[cfg(test)]
mod stage11_window_tests {
    use super::*;
    #[test]
    fn stage11_directory_keeps_live_alias_and_prunes_retired_owner() {
        let mut map = LooseWindows::<u32>::new();
        let old = Arc::new(7);
        let wide = (0, 8);
        let narrow = (4, 4);
        map.insert(wide, old.clone());
        assert!(Arc::ptr_eq(&map.bind_key((narrow,false), wide).unwrap(), &old));
        assert_eq!(Arc::strong_count(&old), 2); // aliases add no reference
        let new = Arc::new(8);
        map.insert(narrow, new.clone()); // another root asks for its own owner
        assert!(Arc::ptr_eq(map.bound((narrow,false)).unwrap(), &old));
        assert!(Arc::ptr_eq(map.bound((narrow,true)).unwrap(), &new));
        assert!(Arc::ptr_eq(&map.bind_key((narrow,false), narrow).unwrap(), &old));
        drop(map.remove(&wide));
        map.prune_aliases();
        assert!(map.aliases.is_empty());
        assert!(Arc::ptr_eq(map.bound((narrow,false)).unwrap(), &new));
    }
    #[test]
    fn stage11_containment_preserves_root_end() {
        let m = 1 << 20;
        let keys = [(0, 8*m), (4*m, 8*m), (12*m, 4*m)];
        assert_eq!(canonical_owner(keys.into_iter(), (4*m, 4*m), true), Some((0, 8*m)));
        assert_eq!(canonical_owner(keys.into_iter(), (4*m, 2*m), true), None);
        assert_eq!(canonical_owner(keys.into_iter(), (4*m, 2*m), false), Some((0, 8*m)));
        assert_eq!(canonical_owner(keys.into_iter(), (8*m, 8*m), false), None);
        assert_eq!(canonical_owner(keys.into_iter(), (u64::MAX, 2), false), None);
    }
}

#[cfg(test)]
#[test]
fn stage14_demand_counts_commit_granules_not_byte_count() {
    let g = SNAP_GRANULE;
    assert!(snapshot_demand(8*g,&[(0,32),(64,128),(g+20,g+40)]));
    assert!(!snapshot_demand(8*g,&[(0,5*g)]));
    assert!(!snapshot_demand(2*g,&[(0,1)]));
}

#[cfg(test)]
#[test]
fn stage14_root_constant_stops_at_original_cell_end() {
    assert_eq!(root_cbv_len(0),64 << 10);
    assert_eq!(root_cbv_len(WINDOW-256),256);
    assert_eq!(root_cbv_len(WINDOW),64 << 10);
}

#[cfg(test)]
mod stage49_tests {
    use super::*;
    fn copied(pages:Vec<u64>)->Copied {
        Copied { unfilled:pages.iter().filter(|&&p|p==0).count(),pages,ranged:[(0,0,0);2],proof:None,stage49_floors:Vec::new() }
    }
    #[test]
    fn stage49_floor_recomputes_and_never_hides_a_zero_or_older_stamp() {
        let mut c=copied(vec![50;1024]);
        assert_eq!(c.stage49_floor(10,900),50);
        for i in 0..1024 { c.mark_page(i,70); }
        assert_eq!(c.stage49_floor(10,900),70);
        c.mark_page(511,17); assert_eq!(c.stage49_floor(10,900),17);
        c.mark_page(511,0); assert_eq!(c.stage49_floor(10,900),0); assert_eq!(c.unfilled,1);
        c.mark_page(511,75); assert_eq!(c.stage49_floor(10,900),70); assert_eq!(c.unfilled,0);
        c.mark_page(0,4); assert_eq!(c.stage49_floor(10,900),4); // conservative boundary
    }
    #[test]
    fn stage49_filtered_pending_matches_full_scan() {
        for seed in 0..32usize {
            let base=17; let pages:Vec<u64>=(0..2784).map(|i|20+((i*13+seed*17)%31) as u64).collect();
            let mut c=copied(pages);
            let first=base+seed; let last=base+2784-seed;
            let floor=c.stage49_floor(first-base,last-base); assert!(floor>0);
            let written:Vec<_>=(first..last).filter(|p|(p+seed)%7==0).map(|p|(p,((p*19+seed)%79) as u64)).collect();
            let filtered:Vec<_>=written.iter().copied().filter(|&(_,w)|w>floor).collect();
            let expected=crate::hot_ranges::stale_pages(base,&c.pages,first,last,&written).collect::<Vec<_>>();
            assert_eq!(stage49_stale_filtered(base,&c.pages,first,last,&filtered),expected);
        }
    }
    #[test]
    fn stage49_canonical_card_alias_preserves_logical_end() {
        let m=1<<20;
        assert!(stage49_same_end((0,8*m),(4*m,4*m)));
        assert!(!stage49_same_end((0,8*m),(4*m,2*m)));
        assert!(!stage49_same_end((0,8*m),(9*m,m)));
        assert!(!stage49_same_end((u64::MAX,2),(u64::MAX,1)));
    }
    #[test]
    #[ignore]
    fn stage49_registered_alias_lifetime() {
        if host().is_none() { println!("STAGE49_INCONCLUSIVE,no D3D12 device"); return; }
        let addr=0x1800_0000u64; let len=64<<10;
        register(1,addr,len);
        let first=find(addr,len).expect("first shadow allocation");
        register(2,addr,len);
        let second=find(addr,len).expect("second shadow allocation");
        let alias=stage49_registered_alias();
        assert_eq!(Arc::ptr_eq(&first,&second),alias);
        if alias { assert_eq!(first.gpu(addr),second.gpu(addr)); }
        unregister(2,addr);
        assert!(Arc::ptr_eq(&find(addr,len).expect("surviving shadow"),&first));
        unregister(1,addr);
        assert_ne!(first.gpu(addr),0);
        assert_ne!(second.gpu(addr),0);
        println!("STAGE49_ALIAS,enabled={alias},same_owner={}",Arc::ptr_eq(&first,&second));
    }
    #[test]
    #[ignore]
    fn stage49_pending_floor_costs() {
        use std::hint::black_box;
        let n=(174<<20)/PAGE; let base=13; let mut c=copied(vec![100;n]);
        let written:Vec<_>=(base..base+n).map(|p|(p,if p%127==0 {101} else {99})).collect();
        let filtered:Vec<_>=written.iter().copied().filter(|&(_,w)|w>100).collect();
        for fast in [false,true,true,false] {
            let start=std::time::Instant::now(); let mut count=0;
            for _ in 0..2000 {
                if fast { assert_eq!(c.stage49_floor(0,n),100); count+=black_box(stage49_stale_filtered(base,&c.pages,base,base+n,&filtered)).len(); }
                else { count+=black_box(crate::hot_ranges::collect_stale_pages_merge(base,&c.pages,base,base+n,&written)).len(); }
            }
            println!("STAGE49_PENDING,fast={fast},stale={count},us={}",start.elapsed().as_micros());
        }
    }
}

#[cfg(test)]
#[test]
fn stage50_sparse_initial_admission_bounds() {
    let m=1u64<<20;
    assert_eq!(stage50_initial_pages(4*m,4*m,5*m+1,5*m+2),Some(16..17));
    assert_eq!(stage50_initial_pages(4*m,4*m,5*m,6*m),Some(16..32));
    assert_eq!(stage50_initial_pages(4*m,4*m,4*m,8*m),None);
    assert_eq!(stage50_initial_pages(4*m,4*m,3*m,5*m),None);
    assert_eq!(stage50_initial_pages(4*m,4*m,7*m,9*m),None);
    assert_eq!(stage50_initial_pages(4*m,32*m,5*m,6*m),None);
    assert_eq!(stage50_initial_pages(4*m+1,4*m,5*m,6*m),None);
    assert_eq!(stage50_initial_pages(4*m,4*m,5*m,5*m),None);
}

#[test]
fn stage50_sparse_initial_ranges() {
    let start=0x400000u64;
    let p=TILE as u64;
    assert_eq!(stage50_initial_pages(start,64*p,start+1,start+2),Some(0..1));
    assert_eq!(stage50_initial_pages(start,64*p,start+p-1,start+p+1),Some(0..2));
    assert_eq!(stage50_initial_pages(start,64*p,start,start+49*p),None);
    assert_eq!(stage50_initial_pages(start,64*p,start,start+48*p),Some(0..48));
    assert_eq!(stage50_initial_pages(start,64*p,start-1,start+p),None);
    assert_eq!(stage50_initial_pages(start,64*p,start,start+65*p),None);
    assert_eq!(stage50_initial_pages(start,512*p,start,start+p),None);
}

#[test]
#[ignore = "hardware transactional sparse owner admission and retirement"]
fn stage50_sparse_admission_gpu() {
    let host=host().expect("D3D12 host");
    use crate::tilepool::{self,Kind};
    use windows::Win32::Graphics::Direct3D12::D3D12_RANGE;
    if !tilepool::usable(Kind::Plain) { println!("STAGE50_INCONCLUSIVE,plain tiles unsupported"); return; }
    let p=TILE as u64;
    let len=8*p;
    let resource=tilepool::reserved_buffer(len).expect("reserved owner");
    let mut shadow=Shadow::new(resource.clone(),std::ptr::null_mut(),unsafe {resource.GetGPUVirtualAddress()},0x400000,len);
    shadow.window=true;
    shadow.tiled=Some(Tiled::new(Kind::Plain,len,None));
    let kind=tiled_at(Kind::Plain);
    TILED[kind][0].fetch_add(1,Ordering::Relaxed);
    TILED[kind][1].fetch_add(len,Ordering::Relaxed);
    let mut attempts=0;
    assert_eq!(shadow.stage50_admit_pages_with(1..5,|k| {
        attempts+=1;
        if attempts==3 { None } else { Some(tilepool::take(k).expect("injected test allocation")) }
    }),None);
    let t=shadow.tiled.as_ref().unwrap();
    assert!(t.cpu.iter().all(|v|v.load(Ordering::Acquire).is_null()));
    assert!(t.tiles.lock().unwrap().iter().all(Option::is_none));
    assert_eq!(shadow.stage50_admit_pages(1..5),Some(4));
    assert_eq!(shadow.stage50_admit_pages(2..4),Some(0));
    for page in 1..5 { unsafe {std::ptr::write_bytes(t.cpu[page].load(Ordering::Acquire),0x41+page as u8,TILE);} }
    tilepool::stage50_test_flush();
    let (src,data)=host.upload_buffer(p).expect("upload");
    unsafe {std::ptr::write_bytes(data,0xe5,TILE);}
    crate::host::upcheck::run(host,|list|unsafe {list.CopyBufferRegion(&resource,2*p,&src,0,p);}).expect("GPU write");
    let back=host.read_back_buffer(len).expect("readback");
    crate::host::upcheck::run(host,|list|unsafe {list.CopyBufferRegion(&back,0,&resource,0,len);}).expect("GPU read");
    let mut data=std::ptr::null_mut();
    unsafe {
        back.Map(0,Some(&D3D12_RANGE {Begin:0,End:len as usize}),Some(&mut data)).unwrap();
        assert!(!data.is_null());
        for (page,chunk) in std::slice::from_raw_parts(data.cast::<u8>(),len as usize).chunks_exact(TILE).enumerate() {
            let expected=if page==2 {0xe5} else if (1..5).contains(&page) {0x41+page as u8} else {0};
            assert!(chunk.iter().all(|&v|v==expected),"page {page}");
        }
        back.Unmap(0,Some(&D3D12_RANGE {Begin:0,End:0}));
        assert_eq!(t.cpu[2].load(Ordering::Acquire).read_volatile(),0xe5);
    }
    let before=tilepool::stage50_retire_stats();
    drop(shadow);
    let queued=tilepool::stage50_retire_stats();
    assert_eq!(queued[0]-before[0],4);
    assert_eq!(queued[2],before[2]);
    tilepool::stage50_test_flush();
    crate::host::upcheck::run(host,|_|{}).expect("unmap completion");
    tilepool::stage50_test_poll();
    let after=tilepool::stage50_retire_stats();
    assert_eq!(after[2]-before[2],4);
    crate::host::upcheck::run(host,|list|unsafe {list.CopyBufferRegion(&back,0,&resource,0,len);}).expect("retired resource read");
    unsafe {
        back.Map(0,Some(&D3D12_RANGE {Begin:0,End:len as usize}),Some(&mut data)).unwrap();
        assert!(!data.is_null());
        assert!(std::slice::from_raw_parts(data.cast::<u8>(),len as usize).iter().all(|&v|v==0));
        back.Unmap(0,Some(&D3D12_RANGE {Begin:0,End:0}));
    }
    println!("STAGE50_SPARSE,virtual_bytes={len},backed_bytes={},verified_bytes={},retired_tiles=4,injected_failure_rolled_back=1",4*p,2*len);
}
