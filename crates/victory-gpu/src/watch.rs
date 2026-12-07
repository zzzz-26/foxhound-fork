//! Which title memory the title wrote since a host copy took it (decision
//! 0007, "Copies of title memory"). The runtime reserves title GPU memory
//! with write watching (`victory-hle` xmem), so the kernel keeps a dirty bit
//! per 4 KiB page; asking for a range's written pages also clears them. Host
//! copies of the same memory can overlap (nested buffers, textures in
//! buffers), so what one asks is kept here for the others: a journal of
//! each page's last write, numbered by the asking.
//!
//! Physical-page views (xmem's sections) cannot be write-watched. There a
//! copy leaves each 64 KiB block it took read-only, and our vectored handler
//! takes the first write to it: it notes the block as written and gives the
//! write access back. The runtime tells us when it maps or unmaps views
//! ([`title_memory_remapped`]), which resets their protection. Blocks found
//! wholly uncommitted are skipped while they remain so; one query can
//! confirm a whole region, including ordinary reservations between views.
//!
//! The title shows one physical page at several addresses, and writes it
//! through one while the card reads it at another. So a block is clean, and
//! known by its bit, only while every view of its page is read-only
//! ([`cover`]): a write through any of them faults, opens them all and takes
//! clean and bit from all of them ([`open`]). A view mapped anew of a page
//! that is guarded elsewhere has the others looked at again
//! ([`views_mapped`]). What we write ourselves is told at one address and
//! counts at all ([`writing`], [`landed_beside`], [`wrote`]). Not so for a
//! page shown in more than [`MANY_VIEWS`] places (what the title shows where
//! it has nothing). `VICTORY_VIEW_GUARD=0`: each address for itself, as
//! before.

use std::collections::{BTreeMap, BTreeSet};
use std::ops::{Bound, RangeBounds};
use std::sync::{Condvar, Mutex, RwLock};

/// The unit tracked and copied: 64 KiB, the console's page (the kernel's
/// 4 KiB pages fold into it). Finer units made the checks of the world's
/// big buffers cost more than the copies they saved.
pub(crate) const PAGE: usize = 64 << 10;
/// The kernel's page, the unit of its answers.
const KERNEL_PAGE: usize = 4096;

/// The parts of a page.
const PARTS: usize = PAGE / KERNEL_PAGE;
/// All of them.
const WHOLE: u16 = u16::MAX;

/// Whether the parts of a page that the kernel names are kept, and a refresh
/// copies those (`VICTORY_PAGE_PARTS=0`: the 64 KiB page, as before).
///
/// The kernel says which 4 KiB pages were written, and a copy took the 64 KiB
/// around each: 29 MB a frame written so were most of 114 MB copied, and as
/// much sent up and hashed again on the card (session play-1125-0203, run
/// cpu-2). What is checked is as before, a page.
fn parts_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_PAGE_PARTS").is_none_or(|v| v != "0"))
}

// Coarse generation summaries are opt-in until measured on the title's
// write-heavy workloads. Only the existing publication proof can authorize
// a skip; these summaries just avoid detailed journal iteration.
const EPOCH_PAGES: usize = 256;
fn refresh_epoch() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("VICTORY_REFRESH_EPOCH"))
}

fn note_epoch(regions: &mut BTreeMap<usize, u64>, page: usize, now: u64) {
    let epoch = regions.entry(page / EPOCH_PAGES).or_default();
    *epoch = (*epoch).max(now);
}

fn epoch_clean(regions: &BTreeMap<usize, u64>, first: usize, last: usize, taken: u64) -> bool {
    taken != 0 && first < last && regions.range(first / EPOCH_PAGES..=(last - 1) / EPOCH_PAGES)
        .all(|(_, &at)| at <= taken)
}

const VERSION_PAGES: usize = 16;

pub(crate) fn version_refresh() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("VICTORY_REFRESH_VERSIONS"))
}

impl Journal {
    /// Page `page` was found written by asking `now`: the parts in `parts`
    /// (a bit each). The asking that found it written before (0: none).
    fn note(&mut self, page: usize, parts: u16, now: u64) -> u64 {
        crate::heapfeed_audit::observed(page, parts);
        self.latest_write = self.latest_write.max(now);
        if version_refresh() {
            self.version = self.version.checked_add(1).expect("journal version exhausted");
            self.versions.insert(page / VERSION_PAGES, self.version);
        }
        if refresh_epoch() { note_epoch(&mut self.epochs, page, now); }
        let before = self.written.insert(page, now).unwrap_or(0);
        self.written_fast.insert(page, now);
        if parts == WHOLE || !parts_on() {
            self.parts.remove(&page);
            return before;
        }
        let all = self.parts.entry(page).or_insert([before; PARTS]);
        for (k, at) in all.iter_mut().enumerate() {
            if parts >> k & 1 != 0 {
                *at = now;
            }
        }
        before
    }

    /// The parts of `page` written by an asking after `taken`.
    fn parts_since(&self, page: usize, taken: u64) -> u16 {
        match self.parts.get(&page) {
            Some(all) => all.iter().enumerate().filter(|(_, at)| **at > taken).fold(0, |m, (k, _)| m | 1 << k),
            None => WHOLE,
        }
    }
}

/// Of the pages of a copy that were written after it took them (page number,
/// the asking it took the page at): the parts to take again, a bit for each
/// 4 KiB, in the same order.
pub(crate) fn parts_written(pages: &[(usize, u64)]) -> Vec<u16> {
    let mut out = Vec::with_capacity(pages.len());
    parts_written_into(pages, &mut out);
    out
}

/// Fills `out` with the 4 KiB part masks for each `(page, taken)` entry,
/// reusing the caller's buffer.
pub(crate) fn parts_written_into(pages: &[(usize, u64)], out: &mut Vec<u16>) {
    out.clear();
    if pages.is_empty() {
        return;
    }
    let j = journal();
    out.extend(pages.iter().map(|&(page, taken)| j.parts_since(page, taken)));
}

/// Numbers the askings; 0 is "never". Counted up with the journal held
/// (shared will do: what notes an answer holds it alone).
static ASKED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// The last asking's number (0: none yet).
pub(crate) fn last_asking() -> u64 {
    ASKED.load(std::sync::atomic::Ordering::Relaxed)
}

fn next_asking() -> u64 {
    ASKED.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1
}

/// A title-memory range whose changed pages another subsystem needs to read.
pub(crate) struct Tracked {
    start: usize,
    end: usize,
    seen: Mutex<TrackedSeen>,
}

// A descriptor heap usually spans only hundreds or thousands of pages.
// Use a compact indexed serial array there; large/sparse ranges keep the map.
// 0 is the old missing-entry sentinel (real write serials start at 1).
#[derive(Default)]
enum TrackedSeen {
    #[default]
    Empty,
    Dense { first: usize, serials: Vec<u64> },
    Sparse(BTreeMap<usize, u64>),
}
impl TrackedSeen {
    fn new(start: usize, end: usize, dense: bool) -> Self {
        let first = start / PAGE;
        let n = end.div_ceil(PAGE) - first;
        if dense && n <= 8192 {
            Self::Dense { first, serials: vec![0; n] }
        } else {
            Self::Sparse(BTreeMap::new())
        }
    }
    fn get(&self, page: usize) -> Option<u64> {
        match self {
            Self::Dense { first, serials } => serials.get(page.checked_sub(*first)?).copied().filter(|&v| v != 0),
            Self::Sparse(m) => m.get(&page).copied(),
            Self::Empty => None,
        }
    }
    fn set(&mut self, page: usize, write: u64) {
        match self {
            Self::Dense { first, serials } => {
                if let Some(v) = page.checked_sub(*first).and_then(|p| serials.get_mut(p)) { *v = write; }
            }
            Self::Sparse(m) => { m.insert(page, write); }
            Self::Empty => { *self = Self::Sparse(BTreeMap::from([(page, write)])); }
        }
    }
}
fn dense_tracked() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("VICTORY_WATCH_TRACKED_DENSE"))
}
static TRACKED_STATS: [std::sync::atomic::AtomicU64; 2] = [const { std::sync::atomic::AtomicU64::new(0) }; 2];
pub(crate) fn tracked_line() {
    if dense_tracked() {
        use std::sync::atomic::Ordering::Relaxed;
        tracing::info!(dense_pages = TRACKED_STATS[0].swap(0, Relaxed),
            sparse_pages = TRACKED_STATS[1].swap(0, Relaxed), "stage19 descriptor watch serials");
    }
}

/// Tracks a runtime GPU-memory range, including physical-page views when
/// `views` is true. Other process memory is not tracked.
pub(crate) fn track(start: usize, len: usize, views: bool) -> Option<Tracked> {
    let end = start.checked_add(len)?;
    if len == 0 || writes(start, end, views).is_none() {
        return None;
    }
    Some(Tracked {
        start,
        end,
        seen: Mutex::new(TrackedSeen::new(start, end, dense_tracked())),
    })
}

struct Journal {
    /// Conservative upper bound for all recorded writes. Kept under the same lock.
    latest_write: u64,
    // A serial of mutations, not the write-watch timestamp (notes can arrive
    // out of order). Each region holds the serial of its latest mutation.
    version: u64,
    versions: BTreeMap<usize, u64>,
    epochs: BTreeMap<usize, u64>,
    /// Page number â†’ the asking that last found it written.
    written: BTreeMap<usize, u64>,
    /// O(1) lookup mirror of `written` for narrow page spans.
    written_fast: std::collections::HashMap<usize, u64, std::hash::BuildHasherDefault<PageHash>>,
    /// The same for each of a page's sixteen parts ([`KERNEL_PAGE`]), where
    /// the parts are known ([`parts_on`]); a page that is not here was
    /// written whole, as far as anyone knows.
    parts: std::collections::HashMap<usize, [u64; PARTS], std::hash::BuildHasherDefault<PageHash>>,
    /// Page ranges asked ahead for a submission's refreshes ([`ask_ahead`])
    /// and the asking that did: `writes` answers for a range inside one
    /// from the journal, without another kernel call. Sorted and merged.
    ahead: Vec<(usize, usize)>,
    ahead_asked: u64,
    /// The ahead asking stands for a whole submission ([`ask_once`]): no
    /// other ahead asking is made, and `ahead` stays, until
    /// [`ask_once_end`].
    kept: bool,
}

impl Journal {
    fn ahead_contains(&self, first: usize, last: usize) -> bool {
        let pos = self.ahead.partition_point(|&(a, _)| a <= first);
        pos > 0 && self.ahead[pos - 1].1 >= last
    }

    fn written_in_into(&self, first: usize, last: usize, out: &mut Vec<(usize, u64)>) {
        out.clear();
        if last.saturating_sub(first) <= 4 {
            for page in first..last {
                if let Some(&w) = self.written_fast.get(&page) {
                    out.push((page, w));
                }
            }
        } else {
            out.extend(self.written.range(first..last).map(|(&p, &w)| (p, w)));
        }
    }

    /// Same journal snapshot, restricted to writes newer than a proven
    /// consumer version. Never use this to infer that unqueried memory is clean.
    fn written_after_into(&self, first: usize, last: usize, after: u64, out: &mut Vec<(usize, u64)>) {
        self.written_after_indexed(first, last, after, refresh_epoch(), out);
    }

    fn written_after_indexed(&self, first: usize, last: usize, after: u64, epoch_index: bool, out: &mut Vec<(usize, u64)>) {
        if after == 0 {
            self.written_in_into(first, last, out);
            return;
        }
        out.clear();
        if first >= last || self.latest_write <= after { return; }
        if last - first <= 4 {
            for page in first..last {
                if let Some(&w) = self.written_fast.get(&page) && w > after { out.push((page, w)); }
            }
        } else if epoch_index && last - first >= 32 {
            // Epoch maxima are conservative, including out-of-order notes.
            // A missing region has never had a recorded write.
            for (&region, &latest) in self.epochs.range(first / EPOCH_PAGES..=(last - 1) / EPOCH_PAGES) {
                if latest <= after { continue; }
                let lo = first.max(region * EPOCH_PAGES);
                let hi = last.min((region + 1).saturating_mul(EPOCH_PAGES));
                out.extend(self.written.range(lo..hi).filter(|(_, w)| **w > after).map(|(&p, &w)| (p, w)));
            }
        } else {
            out.extend(self.written.range(first..last).filter(|(_, w)| **w > after).map(|(&p, &w)| (p, w)));
        }
    }

    /// How many of the pages `[first, last)` were written after asking
    /// `since` (all of them for 0): [`any_written_after`]'s count.
    fn written_after_count(&self, first: usize, last: usize, since: u64) -> usize {
        if since == 0 {
            return last.saturating_sub(first);
        }
        if last.saturating_sub(first) <= 4 {
            (first..last).filter(|page| self.written_fast.get(page).is_some_and(|&w| w > since)).count()
        } else {
            self.written.range(first..last).filter(|(_, w)| **w > since).count()
        }
    }

    fn any_written_after(&self, first: usize, last: usize, since: u64) -> bool {
        if since == 0 {
            return true;
        }
        if last.saturating_sub(first) <= 4 {
            for page in first..last {
                if self.written_fast.get(&page).is_some_and(|&w| w > since) {
                    return true;
                }
            }
            false
        } else {
            self.written.range(first..last).any(|(_, &w)| w > since)
        }
    }
}

fn merge_ahead(ahead: &mut Vec<(usize, usize)>) {
    if ahead.len() < 2 {
        return;
    }
    ahead.sort_unstable();
    let mut out = 0usize;
    for i in 1..ahead.len() {
        let (a, b) = ahead[i];
        if a <= ahead[out].1 {
            ahead[out].1 = ahead[out].1.max(b);
        } else {
            out += 1;
            ahead[out] = (a, b);
        }
    }
    ahead.truncate(out + 1);
}

/// Read by many threads at once (a submission's refreshes run on several),
/// written only to note an answer: the kernel is asked, and view memory
/// guarded, with the range held in [`ASKING`] and not under this lock. Under
/// one lock for all of it those threads ran one at a time: 22 of 96 looks at
/// the submitting thread, and one in six of those at the six threads beside
/// it, found it waiting for that lock (run pooloff1).
static JOURNAL: RwLock<Journal> = RwLock::new(Journal {
    latest_write: 0,
    version: 0,
    versions: BTreeMap::new(),
    epochs: BTreeMap::new(),
    written: BTreeMap::new(),
    written_fast: std::collections::HashMap::with_hasher(std::hash::BuildHasherDefault::new()),
    parts: std::collections::HashMap::with_hasher(std::hash::BuildHasherDefault::new()),
    ahead: Vec::new(),
    ahead_asked: 0,
    kept: false,
});

static KEPT: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Whether a submission's one asking (`ask_once`) currently stands.
pub(crate) fn kept() -> bool {
    KEPT.load(std::sync::atomic::Ordering::Acquire)
}

fn journal() -> std::sync::RwLockReadGuard<'static, Journal> {
    if let Ok(j) = JOURNAL.try_read() {
        return j;
    }
    waited(1, || JOURNAL.read().unwrap_or_else(|e| e.into_inner()))
}

fn journal_mut() -> std::sync::RwLockWriteGuard<'static, Journal> {
    if let Ok(j) = JOURNAL.try_write() {
        return j;
    }
    waited(2, || JOURNAL.write().unwrap_or_else(|e| e.into_inner()))
}

/// Since the last line: waits and nanoseconds of waiting, of all threads, for
/// the ranges held ([`ASKING`]), the journal to read it, the journal to note
/// in it, and the guards (faults of the title's among them).
#[cfg(feature = "diagnostics")]
static WAITS: [[std::sync::atomic::AtomicU64; 2]; 4] = [const { [const { std::sync::atomic::AtomicU64::new(0) }; 2] }; 4];

#[cfg(feature = "diagnostics")]
fn waited<T>(what: usize, f: impl FnOnce() -> T) -> T {
    use std::sync::atomic::Ordering::Relaxed;
    let began = std::time::Instant::now();
    let got = f();
    WAITS[what][0].fetch_add(1, Relaxed);
    WAITS[what][1].fetch_add(began.elapsed().as_nanos() as u64, Relaxed);
    got
}

#[cfg(not(feature = "diagnostics"))]
fn waited<T>(_: usize, f: impl FnOnce() -> T) -> T {
    f()
}

/// [`WAITS`], taken, for the log: per frame.
#[cfg(feature = "diagnostics")]
pub(crate) fn lock_waits(frames: f64) -> String {
    let of = |what: usize| {
        let [n, ns] = [0, 1].map(|i| WAITS[what][i].swap(0, std::sync::atomic::Ordering::Relaxed));
        format!("{:.0} {:.2} ms", n as f64 / frames, ns as f64 / 1e6 / frames)
    };
    let [locked, waiting, holding, unlocked, opening, fell] =
        std::array::from_fn(|i| FAULTS[i].swap(0, std::sync::atomic::Ordering::Relaxed) as f64 / frames);
    format!(
        "ranges held {}, journal read {}, journal noted in {}, guards {}; write faults opened under the guards' lock {locked:.0} \
         ({:.2} ms waiting for it, {:.2} ms holding it), without it {unlocked:.0} ({:.2} ms), going the locked way after all \
         {fell:.0} (VICTORY_FAULT_UNLOCKED)",
        of(0),
        of(1),
        of(2),
        of(3),
        waiting / 1e6,
        holding / 1e6,
        opening / 1e6
    )
}

/// The page ranges some thread is asking about: asking forgets what it
/// answers, so until the answer is in the journal no other thread may ask
/// about any of the same pages (it would be told they were not written).
/// Taken before the journal's lock, never under it.
static ASKING: (Mutex<Vec<(usize, usize)>>, Condvar) = (Mutex::new(Vec::new()), Condvar::new());

/// Pages `[first, last)` held in [`ASKING`] until dropped.
struct Asking(usize, usize);

impl Asking {
    fn hold(first: usize, last: usize) -> Asking {
        let mut held = ASKING.0.lock().unwrap_or_else(|e| e.into_inner());
        if held.iter().any(|&(a, b)| a < last && first < b) {
            held = waited(0, || {
                let mut held = held;
                while held.iter().any(|&(a, b)| a < last && first < b) {
                    held = ASKING.1.wait(held).unwrap_or_else(|e| e.into_inner());
                }
                held
            });
        }
        held.push((first, last));
        Asking(first, last)
    }

    /// Everything: an asking for a whole submission.
    fn hold_all() -> Asking {
        Asking::hold(0, usize::MAX)
    }
}

impl Drop for Asking {
    fn drop(&mut self) {
        let mut held = ASKING.0.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(i) = held.iter().position(|&r| r == (self.0, self.1)) {
            held.swap_remove(i);
        }
        drop(held);
        ASKING.1.notify_all();
    }
}

/// Whether a submission's askings ([`ask_ahead`], [`ask_rest`]) hold only
/// the pages they ask about ([`Askings`]). On by default;
/// `VICTORY_ASK_HOLD_ALL=1`: they hold all memory, as before.
///
/// Holding all memory, each waited for every other asking to end and made
/// every other wait for it: the descriptor heaps' thread, which holds a
/// heap's pages through its asking and through guarding them again, began
/// its round just before the submission's asking (the log of 2026-11-28:
/// 5.1-6.4 ms of its asking a frame, in some 16 rounds), and texture
/// refreshes on the helpers ask too. Neither asks about the submission's
/// pages more often than before: only about others, at the same time.
fn hold_pages() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_ASK_HOLD_ALL").is_none_or(|v| v != "1"))
}

/// Page ranges held in [`ASKING`] together until dropped: all of them or
/// none, so that two threads that each hold several never wait for each
/// other in a circle.
struct Askings(Vec<(usize, usize)>);

impl Askings {
    /// `ranges`: page ranges in order, none touching another ([`merged`]).
    fn hold(ranges: Vec<(usize, usize)>) -> Askings {
        let mut held = ASKING.0.lock().unwrap_or_else(|e| e.into_inner());
        if held.iter().any(|&(a, b)| overlaps(&ranges, a, b)) {
            held = waited(0, || {
                let mut held = held;
                while held.iter().any(|&(a, b)| overlaps(&ranges, a, b)) {
                    held = ASKING.1.wait(held).unwrap_or_else(|e| e.into_inner());
                }
                held
            });
        }
        held.extend_from_slice(&ranges);
        Askings(ranges)
    }

    /// Those of `ranges` (in order, none touching another) if
    /// [`hold_pages`], else all memory.
    fn hold_or_all(ranges: Vec<(usize, usize)>) -> Result<Askings, Asking> {
        if hold_pages() { Ok(Askings::hold(ranges)) } else { Err(Asking::hold_all()) }
    }
}

impl Drop for Askings {
    fn drop(&mut self) {
        let mut held = ASKING.0.lock().unwrap_or_else(|e| e.into_inner());
        for range in &self.0 {
            if let Some(i) = held.iter().position(|r| r == range) {
                held.swap_remove(i);
            }
        }
        drop(held);
        ASKING.1.notify_all();
    }
}

/// Whether `[a, b)` overlaps one of `ranges` (in order, none touching
/// another).
fn overlaps(ranges: &[(usize, usize)], a: usize, b: usize) -> bool {
    // The first that ends after `a`: it overlaps if it begins before `b`.
    let i = ranges.partition_point(|&(_, end)| end <= a);
    ranges.get(i).is_some_and(|&(start, _)| start < b)
}

/// `ranges` in order, those that overlap or touch made one, empty ones
/// left out.
fn merged(mut ranges: Vec<(usize, usize)>) -> Vec<(usize, usize)> {
    ranges.retain(|r| r.0 < r.1);
    ranges.sort_unstable();
    let mut out: Vec<(usize, usize)> = Vec::with_capacity(ranges.len());
    for (a, b) in ranges {
        match out.last_mut() {
            Some(last) if a <= last.1 => last.1 = last.1.max(b),
            _ => out.push((a, b)),
        }
    }
    out
}

thread_local! {
    /// Room for the kernel's answer.
    static FOUND: std::cell::RefCell<Vec<usize>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// Log only, always: the kernel's write-watch askings since the last frame
/// line, all threads: `[calls, 4 KiB pages found written (and reset), 4 KiB
/// pages walked, nanoseconds]`. What an asking costs goes by the calls, the
/// pages it walks and the pages it resets; these say which, before askings
/// are joined or put off (`path-to-30.md` S3).
pub(crate) static KERNEL_ASKS: [std::sync::atomic::AtomicU64; 4] = [const { std::sync::atomic::AtomicU64::new(0) }; 4];

/// The pages of `[first, last)` the kernel says were written since it was
/// last asked, in order, each once, with their written parts; `None` if the range is not write-watched
/// memory of one reservation. The caller holds the range ([`Asking`]).
fn kernel_written(first: usize, last: usize) -> Option<Vec<(usize, u16)>> {
    use windows_sys::Win32::System::Memory::GetWriteWatch;
    const WRITE_WATCH_FLAG_RESET: u32 = 1;
    FOUND.with(|found| {
        let mut found = found.borrow_mut();
        let mut count = (last - first) * PAGE / KERNEL_PAGE;
        if found.len() < count {
            found.resize(count, 0);
        }
        let mut granularity = 0;
        let walked = count as u64;
        let asked_at = std::time::Instant::now();
        #[cfg(feature = "diagnostics")]
        let started = std::time::Instant::now();
        // SAFETY: the answer buffer holds `count` entries.
        let failed = unsafe {
            GetWriteWatch(
                WRITE_WATCH_FLAG_RESET,
                (first * PAGE) as *const _,
                (last - first) * PAGE,
                found.as_mut_ptr().cast(),
                &mut count,
                &mut granularity,
            )
        } != 0;
        {
            use std::sync::atomic::Ordering::Relaxed;
            let ns = asked_at.elapsed().as_nanos() as u64;
            let found = if failed { 0 } else { count as u64 };
            KERNEL_ASKS[0].fetch_add(1, Relaxed);
            KERNEL_ASKS[1].fetch_add(found, Relaxed);
            KERNEL_ASKS[2].fetch_add(walked, Relaxed);
            KERNEL_ASKS[3].fetch_add(ns, Relaxed);
        }
        #[cfg(feature = "diagnostics")]
        {
            tally(10, u64::from(failed));
            tally(11, started.elapsed().as_nanos() as u64);
        }
        if failed {
            return None;
        }
        #[cfg(feature = "diagnostics")]
        {
            tally(12, count as u64);
            use crate::copystat::{C, add};
            add(C::Watches, 1);
            add(C::WatchUs, started.elapsed().as_micros() as u64);
            slow(started.elapsed().as_micros() as u64);
            tally(0, 1);
            tally(1, ((last - first) * (PAGE >> 10)) as u64);
        }
        let mut pages: Vec<(usize, u16)> = Vec::new();
        for &at in &found[..count] {
            let (page, part) = (at / PAGE, 1u16 << (at % PAGE / KERNEL_PAGE));
            match pages.last_mut() {
                Some((last, parts)) if *last == page => *parts |= part,
                _ => pages.push((page, part)),
            }
        }
        Some(pages)
    })
}

/// Ranges of one submission closer than this are asked about together:
/// 8 MiB, as in 0.8.2 (`VICTORY_ASK_NEAR=1`: 512 KiB, 0.8.3's default, which
/// was never measured here).
///
/// 8 MiB rested on a call that resets written pages costing 30 to 70
/// microseconds whatever its range. Measured upstream, apart from the title:
/// a call costs 0.3 us and every MiB it walks 0.5 to 1.1 us, so walking
/// 8 MiB that nobody refreshes costs 4 to 9 us to save a call of 0.3.
/// Believed worth 0.1 to 0.4 ms a frame there; not measured here yet. What
/// is asked is every range a submission refreshes, either way; what lies
/// between is asked by whoever refreshes it.
///
/// Port of upstream 9548f07e (zeex64), GPL-3.0: the bound alone, without
/// its diagnostics line.
fn ahead_gap() -> usize {
    const NEAR_GAP: usize = (512 << 10) / PAGE;
    const WIDE_GAP: usize = (8 << 20) / PAGE;
    // (The tests' ranges were laid out for the wide bound.)
    if cfg!(test) {
        return WIDE_GAP;
    }
    static NEAR: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    if *NEAR.get_or_init(|| std::env::var_os("VICTORY_ASK_NEAR").is_some_and(|v| v == "1")) {
        NEAR_GAP
    } else {
        WIDE_GAP
    }
}
/// The most one asking covers (its answer needs 8 bytes per 4 KiB page).
const AHEAD_MAX: usize = (1 << 30) / PAGE;

/// Asks the kernel about many ranges `(start, end)` at once, before the
/// [`writes`] of each: ranges close together are one asking, and `writes`
/// then answers from the journal until [`ask_ahead_done`]. The world's
/// submissions refresh thousands of host copies (6,664 askings a frame,
/// 456 ms, in run 14). Ranges that are not write-watched, or lie alone, are
/// left to `writes`.
pub(crate) fn ask_ahead(ranges: &[(usize, usize)]) {
    if kept() {
        return;
    }
    let mut pieces: Vec<(usize, usize)> = ranges
        .iter()
        // Not view memory known by its bits: the kernel would refuse the
        // asking (and, asked together with others, theirs).
        .filter(|r| r.0 < r.1 && !published(r.0, r.1))
        .map(|&(start, end)| (start / PAGE, end.div_ceil(PAGE)))
        .collect();
    if pieces.len() < 2 {
        return;
    }
    pieces.sort_unstable();
    // The submission's one asking stands ([`ask_once`]): what it does not
    // hold is left to `writes`.
    if journal().kept {
        return;
    }
    // The runs asked about: pieces close together, with the pages between
    // them, which the kernel's asking walks and resets too.
    let mut runs = Vec::new();
    let gap = ahead_gap();
    let mut i = 0;
    while i < pieces.len() {
        let first = pieces[i].0;
        let mut last = pieces[i].1;
        let mut k = i + 1;
        while k < pieces.len()
            && pieces[k].0 <= last + gap
            && last.max(pieces[k].1) - first <= AHEAD_MAX
        {
            last = last.max(pieces[k].1);
            k += 1;
        }
        runs.push((i, k, first, last));
        i = k;
    }
    // Those pages held ([`hold_pages`]) until the answers are in the journal.
    let _held = Askings::hold_or_all(merged(runs.iter().map(|&(.., first, last)| (first, last)).collect()));
    let (mut asked, mut written) = (Vec::new(), Vec::new());
    for &(i, k, ..) in &runs {
        ask_run(&pieces[i..k], &mut asked, &mut written);
    }
    note_hot(&written);
    merge_ahead(&mut asked);
    let mut j = journal_mut();
    j.ahead_asked = next_asking();
    j.ahead = asked;
    let now = j.ahead_asked;
    for (page, parts) in written {
        j.note(page, parts, now);
    }
}

/// Since the last frame line: the kernel askings that took a millisecond
/// or more, their microseconds, and the longest asking's. An asking walks
/// page tables, some ten microseconds for most ranges; in run 75 the 2,644
/// askings of a frame took 219 ms in the lines where the pass over the
/// heap's views ran long, 25-50 ms in the others. These numbers say
/// whether a few askings wait for something or all of them are slow.
#[cfg(feature = "diagnostics")]
static SLOW: [std::sync::atomic::AtomicU64; 3] = [const { std::sync::atomic::AtomicU64::new(0) }; 3];

#[cfg(feature = "diagnostics")]
fn slow(us: u64) {
    use std::sync::atomic::Ordering::Relaxed;
    if us >= 1000 {
        SLOW[0].fetch_add(1, Relaxed);
        SLOW[1].fetch_add(us, Relaxed);
    }
    SLOW[2].fetch_max(us, Relaxed);
}

/// [`SLOW`], taken.
#[cfg(feature = "diagnostics")]
pub(crate) fn slow_asks() -> [u64; 3] {
    [0, 1, 2].map(|i| SLOW[i].swap(0, std::sync::atomic::Ordering::Relaxed))
}

/// Whether a thread asks, between a submission's askings, about the memory
/// they found written (`VICTORY_ASK_EARLY=<ms>` between its rounds; off
/// unless given: in run cpu-2 the submissions' own askings were none the
/// cheaper for its 650 a frame, 12 to 18 ms where 9 were).
///
/// An asking's cost is the pages it finds written and resets, some 1.4
/// microseconds each, and the title writes 7,000 a frame: the first
/// submission that refreshes its 174 MB heap stood 8 to 10 ms in one call
/// (session play-1125-0203). Asked a little at a time while the title
/// records, the same pages are in the journal when the submission comes, and
/// its own asking finds those written since.
///
/// Nothing is seen later than before: a page goes into the journal as found
/// written by an asking of its own number, as from any thread that asks, and
/// the submission still asks for itself. A page the title writes again after
/// such a round faults once more.
fn early() -> Option<std::time::Duration> {
    static EVERY: std::sync::OnceLock<Option<std::time::Duration>> = std::sync::OnceLock::new();
    *EVERY.get_or_init(|| {
        let ms = match std::env::var("VICTORY_ASK_EARLY") {
            Ok(v) => v.trim().parse::<f64>().unwrap_or(2.0),
            Err(_) => 0.0,
        };
        std::time::Duration::try_from_secs_f64(ms / 1000.0).ok().filter(|d| !d.is_zero())
    })
}

/// The pieces of memory (by [`EARLY_PIECE`] pages) that submissions' askings
/// found written lately: how many pages each, halved every round of 64.
static HOT: Mutex<BTreeMap<usize, u32>> = Mutex::new(BTreeMap::new());
/// The pieces asked in a round, at most.
const EARLY_MOST: usize = 24;
/// The pages of a piece: 2 MiB.
const EARLY_PIECE: usize = (2 << 20) / PAGE;
/// Told when a submission asked.
static HOT_MOVED: Condvar = Condvar::new();

/// Since the last frame line: pieces asked early, the microseconds of it.
static EARLY: [std::sync::atomic::AtomicU64; 2] = [const { std::sync::atomic::AtomicU64::new(0) }; 2];

/// [`EARLY`], taken.
#[cfg(feature = "diagnostics")]
pub(crate) fn early_asks() -> [u64; 2] {
    [0, 1].map(|i| EARLY[i].swap(0, std::sync::atomic::Ordering::Relaxed))
}

/// A submission's asking found `written` (pages).
fn note_hot(written: &[(usize, u16)]) {
    let Some(every) = early() else {
        return;
    };
    let mut hot = HOT.lock().unwrap_or_else(|e| e.into_inner());
    for (page, _) in written {
        let n = hot.entry(page / EARLY_PIECE).or_default();
        *n = (*n + 1).min(1 << 10);
    }
    HOT_MOVED.notify_one();
    drop(hot);
    static STARTED: std::sync::Once = std::sync::Once::new();
    STARTED.call_once(|| {
        let _ = std::thread::Builder::new().name("victory-ask-early".into()).spawn(move || ask_early(every));
    });
}

fn ask_early(every: std::time::Duration) {
    use std::sync::atomic::Ordering::Relaxed;
    // So many rounds without a submission's asking: wait for one.
    const IDLE: u32 = 100;
    let mut round = 0u32;
    let mut idle = 0;
    let mut last = 0u64;
    loop {
        std::thread::sleep(every);
        let pieces: Vec<usize> = {
            let mut hot = HOT.lock().unwrap_or_else(|e| e.into_inner());
            let now = ASKED.load(Relaxed);
            idle = if now == last { idle + 1 } else { 0 };
            while idle > IDLE {
                hot = HOT_MOVED.wait(hot).unwrap_or_else(|e| e.into_inner());
                idle = 0;
            }
            round += 1;
            if round.is_multiple_of(64) {
                hot.retain(|_, n| {
                    *n /= 2;
                    *n > 0
                });
            }
            // The most written: a piece with a few pages is as dear to ask as
            // one with many.
            let mut most: Vec<(u32, usize)> = hot.iter().filter(|h| *h.1 >= 16).map(|(&p, &n)| (n, p)).collect();
            most.sort_unstable_by(|a, b| b.cmp(a));
            most.into_iter().take(EARLY_MOST).map(|(_, p)| p).collect()
        };
        let began = std::time::Instant::now();
        let mut asked = 0;
        for piece in pieces {
            // (A submission's asking stands: what it holds is answered from
            // the journal, and costs nothing here.)
            if published(piece * EARLY_PIECE * PAGE, (piece + 1) * EARLY_PIECE * PAGE) {
                continue;
            }
            asked += 1;
            let _ = writes(piece * EARLY_PIECE * PAGE, (piece + 1) * EARLY_PIECE * PAGE, false);
        }
        EARLY[0].fetch_add(asked, Relaxed);
        EARLY[1].fetch_add(began.elapsed().as_micros() as u64, Relaxed);
        last = ASKED.load(Relaxed);
    }
}

/// The submission's refreshes are done: `writes` asks the kernel again.
pub(crate) fn ask_ahead_done() {
    if kept() {
        return;
    }
    let mut j = journal_mut();
    if !j.kept {
        j.ahead.clear();
    }
}

/// Whether a submission asks the kernel once, before its first refresh,
/// about every range its lists refresh (`VICTORY_ASK_ONCE=1`; off by
/// default).
///
/// A submission's refreshes are done in groups, between the title's own
/// buffer copies (each copy flushes the refreshes recorded before it), and
/// every group asked the kernel again: 2,644 askings a frame, 70 a
/// submission. With the switch the journal answers all of them from one
/// asking made when the submission starts.
///
/// What changes: memory the title's other threads write while the
/// submission is being prepared is seen by the next submission's asking,
/// not by this one's later groups. What this submission's lists read was
/// written before they were submitted, so before the asking. Our own
/// writes into title memory while preparing are told to the journal
/// ([`wrote`]) or end the asking ([`ask_once_end`]).
pub(crate) fn once() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    // On by default since run 81 (with card buffers: 375-450 ms a frame
    // against 573-647, the picture unchanged over four minutes);
    // `VICTORY_ASK_ONCE=0` asks per range, as before.
    *ON.get_or_init(|| std::env::var_os("VICTORY_ASK_ONCE").is_none_or(|v| v != "0"))
}

/// With [`once`]: asks about `ranges` (everything a submission's lists
/// refresh) as [`ask_ahead`] does, and lets that asking stand until
/// [`ask_once_end`].
pub(crate) fn ask_once(ranges: &[(usize, usize)]) {
    if !once() {
        return;
    }
    ask_once_end();
    ask_ahead(ranges);
    ask_rest(ranges);
}

/// `VICTORY_ASK_FIRST=1` (off by default; with [`once`]): a submission's one
/// asking is begun as soon as the submission has the lock, on a thread kept
/// for it ([`ask_first`]), beside the planning of the steps done on the card
/// and the look at the flights in the air; the submission waits for it where
/// it asked before, and asks for more there if it has to ([`ask_more`]).
///
/// Why: the asking is the kernel resetting the pages found written, 4 to 5
/// ms a frame on the thread a frame waits for, and it reads nothing the
/// steps before it make (session 2026-11-28 00:45: 4.3 to 5.4 ms of asking,
/// 5.8 to 18.5 ms of planning ahead of it, a frame).
///
/// What changes: the asking is made a few hundred microseconds earlier in
/// the submission. Memory the title's other threads write in that time is
/// seen by the next submission's asking, as what they write while the
/// refreshes run is today ([`once`]); what this submission's lists read was
/// written before they were submitted. What does not change: after a wait
/// for flights (what they landed is title memory written) the asking is made
/// again, whole, where it was made before; and the ranges of the list of
/// steps done on the card, which is made after the asking was begun, are
/// asked there.
pub(crate) fn first() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| once() && std::env::var_os("VICTORY_ASK_FIRST").is_some_and(|v| v == "1"))
}

/// A submission's one asking, begun by [`ask_first`]: whether it is made.
pub(crate) struct AskedFirst(std::sync::Arc<(Mutex<bool>, Condvar)>);

impl AskedFirst {
    /// Until that asking is made (or has given up: [`ask_more`] finds out).
    pub(crate) fn wait(self) {
        let done = &*self.0;
        let mut made = done.0.lock().unwrap_or_else(|e| e.into_inner());
        while !*made {
            made = done.1.wait(made).unwrap_or_else(|e| e.into_inner());
        }
    }
}

/// The priority of the thread kept for [`ask_first`] (`VICTORY_ASK_PRIORITY=<n>`, -2 to 2; `ab`: 2 and
/// as made by turns every 20 seconds, said in the log). Set at each asking, on that thread, when it
/// changes. Not given: the helpers' priority (`VICTORY_HELPER_PRIORITY=<n>`, else 1, above normal), as
/// in 0.8.2. 0.8.3 ran it at 2, the highest, unless the helpers were asked for 0 or less: measured on
/// one 6-core PC (below), never on a 4-core one, where the title's threads would wait behind it. The
/// launcher asks for 0 where another program draws over the game's window and froze the PC with our
/// helpers above it; a thread at the highest priority would undo that.
///
/// Why: the submitting thread waits for that asking, and the thread was woken some 150 us after its
/// job was sent: 2.6-3.0 ms a frame, beside 5.2 ms of asking (17.6 askings a frame; RTX 4070, Ryzen 5
/// 5600X, Series S, 2026-11-30), with our other helpers and the title's threads on the cores. At the
/// highest priority: 0.3 ms queued, the submitting thread's wait for it 5.9 -> 3.1 ms a frame, the frame
/// median about 1.3 ms less (21 of 25 neighbouring 20 s windows, `ab`).
fn ask_thread_priority() {
    use std::cell::Cell;
    use windows_sys::Win32::System::Threading::{GetCurrentThread, SetThreadPriority};
    // (Not a submitting thread that makes the asking itself, when there is no thread for it.)
    if std::thread::current().name() != Some("victory-ask") {
        return;
    }
    static MODE: std::sync::OnceLock<Option<i32>> = std::sync::OnceLock::new();
    // Some(n): that; None: by turns.
    let mode = *MODE.get_or_init(|| match std::env::var("VICTORY_ASK_PRIORITY").ok().as_deref().map(str::trim) {
        Some("ab") => {
            tracing::info!("the asking thread at the highest priority by turns, 20 seconds each (VICTORY_ASK_PRIORITY=ab)");
            None
        }
        Some(v) => Some(v.parse::<i32>().map_or(2, |p| p.clamp(-2, 2))),
        None => Some(std::env::var("VICTORY_HELPER_PRIORITY").ok().and_then(|v| v.trim().parse::<i32>().ok()).map_or(1, |p| p.clamp(-2, 2))),
    });
    thread_local! {
        static SET: Cell<Option<i32>> = const { Cell::new(None) };
    }
    let want = match mode {
        Some(p) => p,
        None => {
            let unix_ms = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64);
            let on = (unix_ms / 20_000).is_multiple_of(2);
            if SET.get().is_some_and(|p| (p == 2) != on) || SET.get().is_none() {
                tracing::info!("ask-priority switch {unix_ms} {}", if on { "on" } else { "off" });
            }
            // Off: as the thread was made ([`crate::cores`]'s helper priority, else above normal).
            if on { 2 } else { std::env::var("VICTORY_HELPER_PRIORITY").ok().and_then(|v| v.trim().parse::<i32>().ok()).map_or(1, |p| p.clamp(-2, 2)) }
        }
    };
    if SET.get() != Some(want) {
        // SAFETY: this thread's own priority.
        unsafe { SetThreadPriority(GetCurrentThread(), want) };
        SET.set(Some(want));
    }
}

/// Whether the view memory a submission refreshes is guarded beside the asking that [`ask_first`]
/// begins ([`guard_ahead`] on one of our helpers while the asking thread asks), and both beside the
/// submitting thread's planning (`VICTORY_GUARD_FIRST=1`, on by default; `0`: guarded on the
/// submitting thread after the asking is waited for, as before; `ab`: on and off by turns every 20
/// seconds, said in the log). The submitting thread still calls [`guard_ahead`] where it did, and
/// finds the ranges published.
///
/// Why: guarding them (the other views of each written block made read-only, a `VirtualProtect`
/// each) was 11 % of the submitting thread, ~4.8 ms a frame (RTX 4070, Ryzen 5 5600X, Series S,
/// 2026-11-30), all after the wait for the asking. Made after the asking on its thread, it only
/// lengthened the wait (the planning beside it is shorter than the asking); beside the asking, the
/// asking, its wait and the guarding went from 8.9 to 8.1 ms a frame, the submitting thread ~0.9 ms
/// less (23 of 26 neighbouring 20 s windows, `ab`), the frame median ~0.5 ms (18 of 26). The kernel
/// does part of both under one lock of the process's memory.
///
/// What changes: the guarding is made a little earlier in the submission, as the asking is with
/// [`first`]. The asking is of write-watched memory and the guarding of view memory, so neither holds
/// the other's pages. A block written after it is not published and is guarded by its own refresh,
/// as [`guard_ahead`] leaves it now.
pub(crate) fn guard_first() -> bool {
    static MODE: std::sync::OnceLock<u8> = std::sync::OnceLock::new();
    // 0 off, 1 on, 2 by turns.
    let mode = *MODE.get_or_init(|| match std::env::var("VICTORY_GUARD_FIRST").ok().as_deref().map(str::trim) {
        Some("0") => 0,
        Some("ab") => {
            tracing::info!("view memory guarded on the asking thread by turns, 20 seconds each (VICTORY_GUARD_FIRST=ab)");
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
    if STATE.swap(u8::from(on), std::sync::atomic::Ordering::Relaxed) != u8::from(on) {
        tracing::info!("guard-first switch {unix_ms} {}", if on { "on" } else { "off" });
    }
    on
}

/// [`ask_once`] of `ranges`, begun on the thread kept for it ([`first`]);
/// here and now if there is no such thread. Then [`guard_ahead`] of `guarded`
/// there ([`guard_first`]; empty: none).
pub(crate) fn ask_first(ranges: Vec<(usize, usize)>, guarded: Vec<(usize, usize)>) -> AskedFirst {
    type Job = Box<dyn FnOnce() + Send>;
    static THREAD: std::sync::OnceLock<Option<Mutex<std::sync::mpsc::Sender<Job>>>> = std::sync::OnceLock::new();
    let done = std::sync::Arc::new((Mutex::new(false), Condvar::new()));
    let told = done.clone();
    let job: Job = Box::new(move || {
        ask_thread_priority();
        // (However it ends, the submission that waits goes on: where no
        // asking stands it makes its own.)
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            if guarded.is_empty() {
                ask_once(&ranges);
            } else {
                // Beside each other: the asking is of write-watched memory, the guarding of view memory
                // (`guard_ahead` keeps only that), so neither waits for the other's pages. Only these
                // two: this thread takes no other caller's jobs (`shadow::beside`).
                crate::shadow::beside(move || ask_once(&ranges), Box::new(move || guard_ahead(&guarded)));
            }
        }));
        *told.0.lock().unwrap_or_else(|e| e.into_inner()) = true;
        told.1.notify_all();
    });
    let thread = THREAD.get_or_init(|| {
        let (send, jobs) = std::sync::mpsc::channel::<Job>();
        std::thread::Builder::new()
            .name("victory-ask".into())
            .spawn(move || {
                crate::cores::keep_helper_on_fast_cores("victory-ask");
                // (The submitting thread waits for it: above normal as that thread is, unless
                // `VICTORY_HELPER_PRIORITY` says what our helpers run at.)
                if std::env::var_os("VICTORY_HELPER_PRIORITY").is_none() {
                    use windows_sys::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_ABOVE_NORMAL};
                    // SAFETY: this thread's own priority.
                    unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_ABOVE_NORMAL) };
                }
                jobs.into_iter().for_each(|job| job())
            })
            .ok()
            .map(|_| Mutex::new(send))
    });
    match thread {
        Some(send) => {
            if let Err(job) = send.lock().unwrap_or_else(|e| e.into_inner()).send(job) {
                (job.0)();
            }
        }
        None => job(),
    }
    AskedFirst(done)
}

/// After [`ask_first`] was waited for: asks about what of `ranges` the
/// asking that stands does not hold, and it stands on; all of them, as
/// [`ask_once`] does, if none stands (the first found nothing to hold, or
/// gave up). Whether anything was asked.
pub(crate) fn ask_more(ranges: &[(usize, usize)]) -> bool {
    if !once() {
        return false;
    }
    let held = {
        let j = journal();
        j.kept.then(|| j.ahead.clone())
    };
    let Some(mut held) = held else {
        ask_once(ranges);
        return true;
    };
    let walk_once = copy_walk_once();
    if walk_once {
        merge_ahead(&mut held);
    }
    // (Outside the journal's lock: `published` has locks of its own, so the held ranges, in
    // order and joined, are looked through first. After pull request 291.
    // `VICTORY_COPY_WALK_ONCE=0`: the published bits first, then each held range, as before.)
    let all_held = ranges.iter().all(|&(start, end)| {
        if start >= end {
            return true;
        }
        let (first, last) = (start / PAGE, end.div_ceil(PAGE));
        if walk_once {
            interval_contains(&held, first, last) || published(start, end)
        } else {
            published(start, end) || held.iter().any(|&(a, b)| a <= first && last <= b)
        }
    });
    if all_held {
        return false;
    }
    ask_rest(ranges);
    true
}

/// Whether a submission walks its lists' copy steps once and looks through the held ranges in
/// order before the published bits (on by default; `VICTORY_COPY_WALK_ONCE=0`: each walk and
/// look as before). Not part of any translation.
pub(crate) fn copy_walk_once() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_COPY_WALK_ONCE").is_none_or(|v| v != "0"))
}

/// Whether one of `sorted`, ranges of pages `[a, b)` in order that neither meet nor touch
/// ([`merge_ahead`]), holds all of `[first, last)`.
fn interval_contains(sorted: &[(usize, usize)], first: usize, last: usize) -> bool {
    let pos = sorted.partition_point(|&(a, _)| a <= first);
    pos > 0 && sorted[pos - 1].1 >= last
}

/// [`ask_once`] after its [`ask_ahead`]: what that left to `writes`, and the
/// asking stands.
fn ask_rest(ranges: &[(usize, usize)]) {
    // (Read, not taken: holding only its own pages ([`hold_pages`]), this
    // asking lets other threads ask meanwhile, and the journal goes on
    // answering them for what `ask_ahead` asked.)
    let mut ahead = journal().ahead.clone();
    merge_ahead(&mut ahead);
    // The ranges it asks about: those `ask_ahead` left, held until the
    // answers are in the journal.
    let alone: Vec<(usize, usize)> = ranges
        .iter()
        .filter(|&&(start, end)| start < end && !published(start, end))
        .map(|&(start, end)| (start / PAGE, end.div_ceil(PAGE)))
        .filter(|&(first, last)| {
            let pos = ahead.partition_point(|&(a, _)| a <= first);
            !(pos > 0 && ahead[pos - 1].1 >= last)
        })
        .collect();
    let _held = Askings::hold_or_all(merged(alone.clone()));
    // `ask_ahead` leaves a range that lies alone to `writes`, which asks
    // once per flush: with one asking for the submission that was every
    // such range asked again at each of its 70 flushes (run 76: 2,300
    // askings a frame with the switch on, as without it). They are asked
    // here, once; what is not write-watched stays with `writes`.
    // (Those held, and no others: a range's bits found since are no reason
    // to ask about a range not held.)
    let mut written = Vec::new();
    let mut extra: Vec<(usize, usize)> = Vec::new();
    for (first, last) in alone {
        let pos = ahead.partition_point(|&(a, _)| a <= first);
        let covered = (pos > 0 && ahead[pos - 1].1 >= last)
            || extra.iter().any(|&(a, b)| a <= first && last <= b);
        if !covered && let Some(pages) = kernel_written(first, last) {
            written.extend(pages);
            extra.push((first, last));
            if extra.len() >= 16 {
                ahead.append(&mut extra);
                merge_ahead(&mut ahead);
            }
        }
    }
    if !extra.is_empty() {
        ahead.extend(extra);
        merge_ahead(&mut ahead);
    }
    note_hot(&written);
    let mut j = journal_mut();
    // A number of its own, and the one this asking stands under: between
    // the two parts another thread may have asked about a range of the
    // second, copied it, and the title written it since. Under the first
    // part's number that write was older than the copy, and never copied.
    let now = next_asking();
    j.ahead_asked = now;
    for (page, parts) in written {
        j.note(page, parts, now);
    }
    // Pages decommitted while no asking stood (`VICTORY_DECOMMIT_NOTED`).
    let pending = std::mem::take(&mut *DECOMMIT_PENDING.lock().unwrap_or_else(|e| e.into_inner()));
    for (first, last) in pending {
        for page in first..last {
            j.note(page, WHOLE, now);
        }
    }
    let kept = !ahead.is_empty();
    j.kept = kept;
    KEPT.store(kept, std::sync::atomic::Ordering::Release);
    j.ahead = ahead;
}

/// The submission's one asking stands no longer: its refreshes are done,
/// or title memory was written in a way the journal was not told.
pub(crate) fn ask_once_end() {
    if !kept() {
        return;
    }
    let mut j = journal_mut();
    if j.kept {
        j.kept = false;
        KEPT.store(false, std::sync::atomic::Ordering::Release);
        j.ahead.clear();
    }
}

/// We wrote title memory `[at, at + len)` while a submission's one asking
/// stands (the title's buffer copies, done at submission): its pages count
/// as written after that asking, so the refreshes that follow copy them.
pub(crate) fn wrote(at: usize, len: usize) {
    if crate::final68::enabled(){crate::lifecycle64::invalidate(at,len);}
    crate::heapfeed::written(at,len);
    if !kept() || len == 0 {
        return;
    }
    let mut j = journal_mut();
    if !j.kept || len == 0 {
        return;
    }
    let now = next_asking();
    // What is copied from now on counts as copied after these writes (fork
    // PR 410): answers older than the writes in them made every refresh
    // until the next asking copy the pages again.
    j.ahead_asked = now;
    for page in at / PAGE..at.saturating_add(len).div_ceil(PAGE) {
        j.note(page, WHOLE, now);
    }
    for (_, others) in elsewhere(at, len) {
        for other in others {
            j.note(other / PAGE, WHOLE, now);
        }
    }
}

/// The blocks of `[at, at + len)` whose pages the title shows at other
/// addresses too, and there.
fn elsewhere(at: usize, len: usize) -> Vec<(usize, Vec<usize>)> {
    if !view_guard() || len == 0 {
        return Vec::new();
    }
    crate::inplace::shown_elsewhere(at / BLOCK * BLOCK, at.saturating_add(len))
}

/// One kernel asking for `pieces` (page ranges in order); by halves if it
/// fails, as a run across two reservations or into memory that is not
/// write-watched does. A piece alone is left to [`writes`]. Adds what was
/// asked to `asked` and the pages found written to `written`.
fn ask_run(pieces: &[(usize, usize)], asked: &mut Vec<(usize, usize)>, written: &mut Vec<(usize, u16)>) {
    if pieces.len() < 2 {
        return;
    }
    let first = pieces[0].0;
    let last = pieces.iter().map(|p| p.1).max().unwrap_or(first);
    if let Some(pages) = kernel_written(first, last) {
        written.extend(pages);
        asked.push((first, last));
        return;
    }
    let (a, b) = pieces.split_at(pieces.len() / 2);
    ask_run(a, asked, written);
    ask_run(b, asked, written);
}

/// What [`writes`] would say of `[start, end)` from the journal alone, if
/// the range lies in one asked ahead ([`ask_ahead`], [`ask_once`]): the
/// pages written since tracking began and the asking that last found each
/// written, with the number of the asking that stands (as [`writes`] gives
/// it). `None` if the kernel would have to be asked.
pub(crate) fn asked_into(start: usize, end: usize, out: &mut Vec<(usize, u64)>) -> Option<u64> {
    asked_into_after(start,end,0,out)
}
pub(crate) fn asked_into_after(start: usize, end: usize, after: u64, out: &mut Vec<(usize,u64)>) -> Option<u64> {
    out.clear();
    let (first, last) = (start / PAGE, end.div_ceil(PAGE));
    let j = journal();
    j.ahead_contains(first, last).then(|| {
        j.written_after_into(first, last, after, out);
        j.ahead_asked
    })
}

/// The pages of `[start, end)` (whole pages) as last written, for pages
/// written since tracking began: `(page number, asking)` in page order, and
/// this asking's number, which is higher than any in the list but those the
/// kernel just reported. `None` if the memory is not write-watched (nor,
/// with `guarded`, view memory, which is then guarded).
pub(crate) fn writes(start: usize, end: usize, guarded: bool) -> Option<(u64, Vec<(usize, u64)>)> {
    let mut written = Vec::new();
    let now = writes_into(start, end, guarded, &mut written)?;
    Some((now, written))
}

/// Like [`writes`], writing the `(page number, asking)` entries into `out` to
/// avoid per-call heap allocations on hot refresh paths.
pub(crate) fn writes_into(start: usize, end: usize, guarded: bool, out: &mut Vec<(usize, u64)>) -> Option<u64> {
    writes_into_after(start, end, guarded, 0, out)
}

/// The same asking, guard and journal publication as `writes_into`, but omit
/// historical entries at or before `after` from the returned vector. The caller
/// must revalidate its range version before consuming a filtered answer.
pub(crate) fn writes_into_after(start: usize, end: usize, guarded: bool, after: u64, out: &mut Vec<(usize, u64)>) -> Option<u64> {
    out.clear();
    // Guarding asks Windows about the pages and protects them: a lazy view
    // is none to it yet. (Not so a view in the books alone, which is
    // guarded there: [`use_soft_views`].)
    if guarded && soft().is_none() {
        materialize(start, end.saturating_sub(start));
    }
    let (first, last) = (start / PAGE, end.div_ceil(PAGE));
    // Asked ahead with the submission's other ranges: the journal has it.
    let ahead = |j: &Journal, out: &mut Vec<(usize, u64)>| -> Option<u64> {
        if j.ahead_contains(first, last) {
            j.written_after_into(first, last, after, out);
            Some(j.ahead_asked)
        } else {
            None
        }
    };
    if let Some(known) = ahead(&journal(), out) {
        return Some(known);
    }
    // Read-only since an asking noted it: the bits first, then the journal.
    if guarded && published(start, end) {
        #[cfg(feature = "diagnostics")]
        {
            tally(2, 1);
            crate::faultbook::note(crate::faultbook::What::Known, first, last, 0);
        }
        let j = journal();
        j.written_after_into(first, last, after, out);
        return Some(next_asking());
    }
    // Asked, and the answer noted, with the range held: nothing else asks
    // about any of it in between.
    let _range = Asking::hold(first, last);
    if let Some(known) = ahead(&journal(), out) {
        return Some(known);
    }
    let mut guards_asked = false;
    // (View memory read-only by our hand: the kernel would refuse.)
    let refused = guarded && light() && PROTECTED.any(first, last);
    let pages = match if refused { None } else { kernel_written(first, last) } {
        Some(pages) => pages,
        None => {
            guards_asked = true;
            if !guarded {
                return None;
            }
            #[cfg(feature = "diagnostics")]
            let guarding = std::time::Instant::now();
            // (Each block whole, but for the pages write faults opened alone,
            // `VICTORY_GUARD_PAGES`.)
            let written = guard_parts(first * PAGE, last * PAGE);
            #[cfg(feature = "diagnostics")]
            {
                use crate::copystat::{C, add};
                let us = guarding.elapsed().as_micros() as u64;
                add(C::GuardUs, us);
                if written.is_some() {
                    add(C::Watches, 1);
                    add(C::WatchUs, us);
                    slow(us);
                }
            }
            written?
        }
    };
    if pages.is_empty() {
        // Nothing to note: the others may go on reading.
        let j = journal();
        j.written_after_into(first, last, after, out);
        return Some(next_asking());
    }
    let now = {
        let mut j = journal_mut();
        let now = next_asking();
        for &(page, parts) in &pages {
            j.note(page, parts, now);
        }
        j.written_after_into(first, last, after, out);
        now
    };
    // Noted: what the guards made clean of it is known by its bits from
    // now on. (The range is still held: no other asking of any of it came
    // between.)
    if guards_asked && light() {
        publish(&pages.iter().map(|p| p.0).collect::<Vec<_>>());
    }
    Some(now)
}

/// Single-query check for whether any page in `[start, end)` was written after
/// `since` (or `since == 0`), returning `(now, any_written, was_guarded)`.
///
/// Unlike calling `writes(start, end, false)` followed by `writes(start, end, true)`,
/// this checks `published(start, end)` before acquiring `Asking::hold` or calling
/// `kernel_written` (`GetWriteWatch`), eliminating both the doomed kernel syscall
/// and per-call `Vec` allocation on guarded view-memory textures.
/// Diagnostics (`VICTORY_DETILE_COUNT=1`, `crate::texture`): of the pages of
/// `[start, end)`, how many the journal has written after asking `since`,
/// and how many there are.
/// The pages of `[start, end)` the journal has written after asking `since`
/// (> 0), as byte ranges from `start`, joined where they touch and cut to the
/// range: what `crate::texture`'s partial refresh reads again. Asks nothing
/// new: the asking that found the writes has noted them.
pub(crate) fn written_ranges_after(start: usize, end: usize, since: u64) -> Vec<(u64, u64)> {
    let (first, last) = (start / PAGE, end.div_ceil(PAGE));
    let j = journal();
    let mut out: Vec<(u64, u64)> = Vec::new();
    let mut add = |page: usize| {
        let (a, b) = ((page * PAGE).max(start) - start, ((page + 1) * PAGE).min(end) - start);
        match out.last_mut() {
            Some(last) if last.1 == a as u64 => last.1 = b as u64,
            _ => out.push((a as u64, b as u64)),
        }
    };
    if last.saturating_sub(first) <= 4 {
        (first..last).filter(|page| j.written_fast.get(page).is_some_and(|&w| w > since)).for_each(&mut add);
    } else {
        j.written.range(first..last).filter(|(_, w)| **w > since).for_each(|(&page, _)| add(page));
    }
    out
}

/// Log only (#414): the write watch's journal entries (pages noted written,
/// in the ordered map and the fast one). Entries never leave; at most one per
/// 64 KiB page ever written.
pub(crate) fn journal_entries() -> (usize, usize) {
    let j = journal();
    (j.written.len(), j.written_fast.len())
}

pub(crate) fn pages_written_after(start: usize, end: usize, since: u64) -> (usize, usize) {
    let (first, last) = (start / PAGE, end.div_ceil(PAGE));
    (journal().written_after_count(first, last, since), last.saturating_sub(first))
}

pub(crate) fn writes_since(start: usize, end: usize, since: u64, allow_guarded: bool) -> Option<(u64, bool, bool)> {
    if allow_guarded && soft().is_none() {
        materialize(start, end.saturating_sub(start));
    }
    let (first, last) = (start / PAGE, end.div_ceil(PAGE));
    {
        let j = journal();
        if j.ahead_contains(first, last) {
            return Some((j.ahead_asked, j.any_written_after(first, last, since), false));
        }
    }
    if allow_guarded && published(start, end) {
        #[cfg(feature = "diagnostics")]
        {
            tally(2, 1);
            crate::faultbook::note(crate::faultbook::What::Known, first, last, 0);
        }
        let j = journal();
        return Some((next_asking(), j.any_written_after(first, last, since), true));
    }
    let _range = Asking::hold(first, last);
    {
        let j = journal();
        if j.ahead_contains(first, last) {
            return Some((j.ahead_asked, j.any_written_after(first, last, since), false));
        }
    }
    let mut guards_asked = false;
    let refused = allow_guarded && light() && PROTECTED.any(first, last);
    let pages = match if refused { None } else { kernel_written(first, last) } {
        Some(pages) => pages,
        None => {
            guards_asked = true;
            if !allow_guarded {
                return None;
            }
            #[cfg(feature = "diagnostics")]
            let guarding = std::time::Instant::now();
            // (Each block whole, but for the pages write faults opened alone,
            // `VICTORY_GUARD_PAGES`.)
            let written = guard_parts(first * PAGE, last * PAGE);
            #[cfg(feature = "diagnostics")]
            {
                use crate::copystat::{C, add};
                let us = guarding.elapsed().as_micros() as u64;
                add(C::GuardUs, us);
                if written.is_some() {
                    add(C::Watches, 1);
                    add(C::WatchUs, us);
                    slow(us);
                }
            }
            written?
        }
    };
    if pages.is_empty() {
        let j = journal();
        return Some((next_asking(), j.any_written_after(first, last, since), guards_asked));
    }
    let (now, any_written) = {
        let mut j = journal_mut();
        let now = next_asking();
        for &(page, parts) in &pages {
            j.note(page, parts, now);
        }
        (now, j.any_written_after(first, last, since))
    };
    if guards_asked && light() {
        publish(&pages.iter().map(|p| p.0).collect::<Vec<_>>());
    }
    Some((now, any_written, guards_asked))
}

/// Whether nothing of `[start, end)` was written that a copy with the notes
/// `copied` (the asking after which each page from page `base` on was taken)
/// and `ranged` (the asking after which a range that holds this one was
/// taken whole, or 0) does not hold, as [`writes`] would answer with nothing
/// asked: the submission's asking covers the range, or its blocks are known
/// by their bits. `false` if something would have to be asked.
pub(crate) struct JournalRead(std::sync::RwLockReadGuard<'static, Journal>);

pub(crate) fn read_journal() -> JournalRead {
    JournalRead(journal())
}

/// A certificate is only created after the normal exact refresh check.
/// Reuse requires the same publication/asking proof and no mutation of the
/// journal in any region it covers. Adjacent writes may cause false misses.
pub(crate) fn refresh_version(j: &JournalRead) -> u64 { j.0.version }

fn unchanged_regions(versions: &BTreeMap<usize, u64>, first: usize, last: usize, version: u64) -> bool {
    first < last && versions.range(first / VERSION_PAGES..=(last - 1) / VERSION_PAGES)
        .all(|(_, &serial)| serial <= version)
}

pub(crate) fn refresh_proof(j: &JournalRead, start: usize, end: usize, version: u64) -> bool {
    let (first, last) = (start / PAGE, end.div_ceil(PAGE));
    if !published(start, end) && !j.0.ahead_contains(first, last) { return false; }
    first < last && (j.0.version == version || unchanged_regions(&j.0.versions, first, last, version))
}

/// Fast lock-free check when every page of the copy is already known to be at least `min_taken`.
pub(crate) fn nothing_new_min(j: &JournalRead, start: usize, end: usize, min_taken: u64) -> bool {
    let (first, last) = (start / PAGE, end.div_ceil(PAGE));
    let known = published(start, end);
    #[cfg(feature = "diagnostics")]
    if known {
        crate::faultbook::note(crate::faultbook::What::Known, first, last, 1);
    }
    let j = &*j.0;
    if !known && !j.ahead_contains(first, last) {
        return false;
    }
    static MIN_EPOCH: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    if *MIN_EPOCH.get_or_init(|| crate::switch::on("VICTORY_STAGE48_MIN_EPOCH"))
        && min_taken != 0 && last.saturating_sub(first) >= 32 && refresh_epoch()
        && epoch_clean(&j.epochs, first, last, min_taken) {
        return true;
    }
    if last.saturating_sub(first) <= 8 {
        for page in first..last {
            if let Some(&write) = j.written_fast.get(&page)
                && write > min_taken
            {
                return false;
            }
        }
        true
    } else {
        j.written.range(first..last).all(|(_, &write)| write <= min_taken)
    }
}

pub(crate) fn nothing_new_in(j: &JournalRead, start: usize, end: usize, base: usize, copied: &[u64], ranged: u64, all_taken: bool) -> bool {
    let (first, last) = (start / PAGE, end.div_ceil(PAGE));
    // The bits first, then the journal, as in `writes`.
    let known = published(start, end);
    #[cfg(feature = "diagnostics")]
    if known {
        crate::faultbook::note(crate::faultbook::What::Known, first, last, 1);
    }
    let j = &*j.0;
    if !known && !j.ahead_contains(first, last) {
        return false;
    }
    let Some(taken) = first.checked_sub(base).and_then(|from| copied.get(from..last - base)) else {
        return false;
    };
    // The existing publication/asking proof and bounds checks above still
    // apply. A complete range taken after the last recorded write needs no
    // per-page tree lookup. Zero must retain its "never copied" meaning.
    if ranged != 0 && ranged >= j.latest_write {
        return true;
    }
    if ranged != 0 && last.saturating_sub(first) >= 32 && refresh_epoch()
        && epoch_clean(&j.epochs, first, last, ranged) {
        return true;
    }
    if !(all_taken || ranged != 0 || taken.iter().all(|&at| at != 0)) {
        return false;
    }
    if last.saturating_sub(first) <= 8 {
        for page in first..last {
            if let Some(&write) = j.written_fast.get(&page)
                && write > taken[page - first].max(ranged)
            {
                return false;
            }
        }
        true
    } else {
        j.written.range(first..last).all(|(&page, &write)| write <= taken[page - first].max(ranged))
    }
}

impl Tracked {
    /// Takes changed pages of `[from, to)`, cut to the tracked range. A
    /// partial page stays changed so a later take can read its other bytes.
    pub(crate) fn take(&self, from: usize, to: usize) -> Vec<(usize, usize)> {
        let (from, to) = (from.max(self.start), to.min(self.end));
        if from >= to {
            return Vec::new();
        }
        let Some((_, pages)) = writes(from, to, true) else {
            return Vec::new();
        };
        let mut seen = self.seen.lock().unwrap_or_else(|e| e.into_inner());
        if dense_tracked() {
            use std::sync::atomic::Ordering::Relaxed;
            TRACKED_STATS[usize::from(!matches!(&*seen, TrackedSeen::Dense { .. }))].fetch_add(pages.len() as u64, Relaxed);
        }
        let mut new: Vec<(usize, u64)> = Vec::new();
        for (page, write) in pages {
            let last = seen.get(page);
            if last.is_some_and(|last| last >= write) || (page * PAGE).max(from) >= ((page + 1) * PAGE).min(to) {
                continue;
            }
            // Keep partial pages dirty: the caller has not taken the rest.
            if (page * PAGE).max(self.start) >= from
                && ((page + 1) * PAGE).min(self.end) <= to
            {
                seen.set(page, write);
            }
            new.push((page, last.unwrap_or(0)));
        }
        // Of a page taken before, the parts written since, where they are
        // known (`VICTORY_TAKE_PARTS=0`: the page).
        let parts = if crate::toggled!("VICTORY_TAKE_PARTS") { parts_written(&new) } else { vec![WHOLE; new.len()] };
        let mut ranges: Vec<(usize, usize)> = Vec::new();
        for (&(page, last), &parts) in new.iter().zip(&parts) {
            let mut parts = if last == 0 { WHOLE } else { parts };
            while parts != 0 {
                let first = parts.trailing_zeros() as usize;
                let past = first + (!(parts >> first)).trailing_zeros() as usize;
                parts &= if past >= PARTS { 0 } else { u16::MAX << past };
                let (start, end) = ((page * PAGE + first * KERNEL_PAGE).max(from), (page * PAGE + past.min(PARTS) * KERNEL_PAGE).min(to));
                if start >= end {
                    continue;
                }
                match ranges.last_mut() {
                    Some((_, last)) if *last == start => *last = end,
                    _ => ranges.push((start, end)),
                }
            }
        }
        ranges
    }
}

/// Guarded blocks of view memory.
const BLOCK: usize = PAGE;

/// Whether the refreshes of host copies go the light way
/// (`VICTORY_LIGHT_REFRESH=0`: as before): view memory nothing wrote since
/// it was last asked about is known by its bits ([`PUBLISHED`]), a copy
/// nothing of whose range changed is told so before any thread is woken
/// for it (`crate::host`, `Shadow::nothing_new`), and the ends of a range,
/// pages the range holds in part, are not copied again at every refresh
/// (`Shadow::copy_stale`).
///
/// A frame asked about view memory some 1,500 times, for nearly all of it
/// to hear that nothing was written, on up to seven threads at once, each
/// asking under the guards' one lock and behind [`ASKING`]'s: 94 ms a frame
/// of all threads' time (run record-1), most of it waiting.
pub(crate) fn light() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_LIGHT_REFRESH").is_none_or(|v| v != "0"))
}

/// A bit per block of the address space, in pieces made when first needed
/// and never let go.
struct Bits([std::sync::atomic::AtomicPtr<BitsPiece>; Bits::PIECES]);

/// The bits of 4 GiB.
type BitsPiece = [std::sync::atomic::AtomicU64; Bits::WORDS];

impl Bits {
    const WORDS: usize = 1 << 10;
    /// 128 TiB, what a process has.
    const PIECES: usize = 1 << 15;

    const fn new() -> Bits {
        Bits([const { std::sync::atomic::AtomicPtr::new(std::ptr::null_mut()) }; Bits::PIECES])
    }

    fn piece(&self, word: usize) -> Option<&BitsPiece> {
        let piece = self.0.get(word / Bits::WORDS)?.load(std::sync::atomic::Ordering::Acquire);
        // SAFETY: null, or a piece made by `set`, which is never freed.
        unsafe { piece.as_ref() }
    }

    fn set(&self, block: usize) {
        self.swap_on(block);
    }

    /// Sets it; whether it was set already (so too of a block outside the
    /// address space, which has no bit).
    fn swap_on(&self, block: usize) -> bool {
        use std::sync::atomic::Ordering::{AcqRel, Acquire, SeqCst};
        let word = block / 64;
        let Some(place) = self.0.get(word / Bits::WORDS) else {
            return true;
        };
        if place.load(Acquire).is_null() {
            let piece: Box<BitsPiece> = Box::new([const { std::sync::atomic::AtomicU64::new(0) }; Bits::WORDS]);
            let piece = Box::into_raw(piece);
            if place.compare_exchange(std::ptr::null_mut(), piece, AcqRel, Acquire).is_err() {
                // SAFETY: made just now, and another thread's is there.
                drop(unsafe { Box::from_raw(piece) });
            }
        }
        let bit = 1 << (block % 64);
        self.piece(word).is_none_or(|piece| piece[word % Bits::WORDS].fetch_or(bit, SeqCst) & bit != 0)
    }

    /// Sixty-four of them.
    fn word(&self, word: usize) -> u64 {
        self.piece(word).map_or(0, |piece| piece[word % Bits::WORDS].load(std::sync::atomic::Ordering::SeqCst))
    }

    /// Whether it was set, and is no more.
    fn take(&self, block: usize) -> bool {
        self.any(block, block + 1) && {
            let (word, bit) = (block / 64, 1 << (block % 64));
            self.piece(word)
                .is_some_and(|piece| piece[word % Bits::WORDS].fetch_and(!bit, std::sync::atomic::Ordering::SeqCst) & bit != 0)
        }
    }

    fn clear(&self, block: usize) {
        let word = block / 64;
        if let Some(piece) = self.piece(word) {
            // Ahead of the protection's change, and seen by whoever the
            // writer tells of its write.
            piece[word % Bits::WORDS].fetch_and(!(1 << (block % 64)), std::sync::atomic::Ordering::SeqCst);
        }
    }

    /// Clears those of `[first, last)`.
    fn clear_all(&self, first: usize, last: usize) {
        // (No bit past the address space's end.)
        let last = last.min(Bits::PIECES * Bits::WORDS * 64);
        let mut block = first;
        while block < last {
            let word = block / 64;
            let until = ((word + 1) * 64).min(last);
            let mask = (u64::MAX >> (64 - (until - block))) << (block % 64);
            match self.piece(word) {
                Some(piece) => {
                    piece[word % Bits::WORDS].fetch_and(!mask, std::sync::atomic::Ordering::SeqCst);
                    block = until;
                }
                // None of the piece's.
                None => block = (word / Bits::WORDS + 1) * Bits::WORDS * 64,
            }
        }
    }

    /// Whether a bit of `[first, last)` is set.
    fn any(&self, first: usize, last: usize) -> bool {
        let mut block = first;
        while block < last {
            let word = block / 64;
            let until = ((word + 1) * 64).min(last);
            let mask = (u64::MAX >> (64 - (until - block))) << (block % 64);
            match self.piece(word) {
                Some(piece) => {
                    if piece[word % Bits::WORDS].load(std::sync::atomic::Ordering::SeqCst) & mask != 0 {
                        return true;
                    }
                    block = until;
                }
                // None of the piece's.
                None => block = (word / Bits::WORDS + 1) * Bits::WORDS * 64,
            }
        }
        false
    }

    /// Whether the bits of all of `[first, last)` are set (not so of none).
    fn all(&self, first: usize, last: usize) -> bool {
        let mut block = first;
        while block < last {
            let word = block / 64;
            let until = ((word + 1) * 64).min(last);
            let mask = (u64::MAX >> (64 - (until - block))) << (block % 64);
            let Some(piece) = self.piece(word) else {
                return false;
            };
            if piece[word % Bits::WORDS].load(std::sync::atomic::Ordering::Acquire) & mask != mask {
                return false;
            }
            block = until;
        }
        first < last
    }
}

/// The blocks that are read-only by our hand, not written since, and of
/// which the journal holds every write from before that: for those, what
/// [`writes`] answers is in the journal, and neither the kernel, nor the
/// guards' lock, nor [`ASKING`] need be asked.
///
/// Why that is so: a block's bit is set under the guards' lock while the
/// block is clean, by the asking that made it clean, after that asking noted
/// in the journal what it found ([`publish`]). It is cleared under the same
/// lock, before the block becomes writable again ([`open`]) or is forgotten
/// ([`title_memory_remapped`]). So while the bit is set nothing can have
/// written the block through this address, and who sees the bit and looks
/// at the journal after that finds every earlier write in it. A write that
/// comes while the bit is looked at is no different from one that comes just
/// after an asking: the next asking finds the block open.
///
/// So too for the blocks of placeholders that were copied as zeros
/// (`Guards::held`): nothing can be there before the runtime maps it, and
/// it tells of that ([`title_memory_remapped`]) before the title is.
static PUBLISHED: Bits = Bits::new();

/// The blocks read-only by our hand, or about to be: set under the guards'
/// lock ahead of the protection, cleared under it when the block is open
/// again. Who finds none set has no guard to open and need not wait for the
/// lock ([`writing`]): some 700 pieces a frame are landed in memory that is
/// no view.
static PROTECTED: Bits = Bits::new();

/// The blocks the title's bytes were put in beside their guards
/// ([`put_beside`]) and that no asking has told as written since. Such a
/// block is as it was else: read-only, clean, and an asking that finds its
/// bit here takes the bit and tells it as written.
///
/// The bit is set when the bytes are in, at every view of the page, and
/// [`PUBLISHED`]'s is cleared after that. So an asking either finds the bit
/// or came before the title's thread went on from its write; and who takes
/// the bit reads the bytes after.
///
/// A write fault that opens a block without the guards' lock
/// ([`open_unlocked`]) sets it as well, for the block and for every other
/// view of its page, before the block can be written: those are told as
/// written by the next asking that finds them, as these are, whatever the
/// guards' notes of them still say. A change of what the address shows
/// ([`title_memory_remapped`], [`title_memory_unmapping`]) forgets the bit:
/// the block is told as written then anyway.
static BESIDE: Bits = Bits::new();

/// The blocks a write fault is opening, or has opened, without the guards'
/// lock ([`open_unlocked`]), until the next holder of the lock has brought
/// the guards' notes of them up to date ([`settle`]); the fault that sets a
/// block's bit owns it, and a fault that finds it set goes the locked way.
/// Such a block is told as written at every asking and left as it is: it is
/// not made read-only, nor noted clean or published, nor counted read-only
/// for another view of its page ([`protect_alias`]).
///
/// Why no write is missed: the fault sets this bit and [`BESIDE`]'s, and
/// clears [`PUBLISHED`]'s, all before the block is writable. Until the notes
/// are settled the guards may still have the block read-only and clean: who
/// relies on those notes under the lock (an asking, [`publish`], a guard of
/// another view) looks at this bit first, and who notes the block published
/// looks at it after, and takes the note back if it is set, as for
/// `BESIDE`. Whoever asks by the bits alone finds `PUBLISHED`'s cleared or
/// `BESIDE`'s set, as for bytes put in beside the guard. The fault is
/// settled under the lock by whoever takes it next, before anything else
/// (`guards`): a write the title makes after the fault, and before it asks
/// for anything to be taken, is in the guards' notes when the asking is.
static OPENING: Bits = Bits::new();

/// Of the blocks in [`OPENING`], those whose protection the fault has
/// changed: read-write from here until the fault is settled (nothing makes a
/// block of `OPENING` read-only). Set after the change, cleared by
/// [`settle`] before `OPENING`'s bit is.
///
/// For the other faults on the same block: they waited for it by asking
/// Windows whether the address was writable (`VirtualQuery`), which in a
/// heavy scene took 0.3 to 0.4 ms a call on the title's threads, 35 to 46 calls
/// a frame, 11 to 15 ms a frame (two timelines: the
/// question waits for the address space behind the first fault's change of
/// protection). The bit answers it.
static OPEN_DONE: Bits = Bits::new();

/// Whether a write fault that waits for another's opening of its block, or
/// finds the block guarded no more, asks Windows whether the address is
/// writable before the write is made again (`VICTORY_FAULT_ASK=1`: as
/// before; off by default: [`OPEN_DONE`] and [`again`]).
fn fault_asks() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_FAULT_ASK").is_some_and(|v| v == "1"))
}

thread_local! {
    /// The address this thread's last write fault was sent back to without
    /// a question to Windows ([`again`]), how often in a row, and when last.
    static AGAIN: std::cell::Cell<(usize, u32, Option<std::time::Instant>)> = const { std::cell::Cell::new((0, 0, None)) };
}

/// Whether this thread's write to `at`, which faulted, is made again with no
/// question asked: the block is open by what our bits say, so the write goes
/// through. `most` times in a row for one address (each within a millisecond
/// of the one before); after that `false`, and the caller asks Windows, as
/// before: what is read-only for another reason than ours faults `most`
/// times more and is then looked at as it always was.
fn again(at: usize, most: u32) -> bool {
    const NEAR: std::time::Duration = std::time::Duration::from_millis(1);
    let now = std::time::Instant::now();
    let (last, times, when) = AGAIN.get();
    let times = if last == at && when.is_some_and(|when| now.duration_since(when) < NEAR) { times } else { 0 };
    if times >= most {
        AGAIN.set((at, times, Some(now)));
        return false;
    }
    AGAIN.set((at, times + 1, Some(now)));
    FAULTS_AGAIN.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    true
}

/// Since the last line of the log: write faults sent back by [`again`].
static FAULTS_AGAIN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// [`FAULTS_AGAIN`], for a line of the log, which begins anew.
pub(crate) fn faults_again() -> u64 {
    FAULTS_AGAIN.swap(0, std::sync::atomic::Ordering::Relaxed)
}

/// The other views of the pages of the blocks in [`OPENING`]: written by way
/// of a view a fault opened, and read-only still. Told as written at every
/// asking, and not noted clean or published, until the fault is settled,
/// which takes their clean notes.
static TOLD: Bits = Bits::new();

/// The blocks in `Guards::aliased`, for a fault that takes no lock: one that
/// finds its block's bit here tells the other views of its page as written,
/// as [`open`] does; one that does not, opens its block alone. The bit is
/// set before [`protect_alias`] looks at [`OPENING`]'s, and a fault sets that
/// before it looks here: of a fault and a guard that counts the block
/// read-only for another view, one sees the other.
static ALIASED: Bits = Bits::new();

/// A block a write fault opened without the guards' lock, when, the other
/// views of its page it told as written ([`TOLD`]), and [`hot`] as the
/// faulting thread found it.
struct Opened {
    block: usize,
    at: std::time::Instant,
    others: Vec<usize>,
    hot: Option<std::time::Duration>,
}

/// Those whose notes are not settled yet ([`settle`]), and how many.
static OPENED: Mutex<Vec<Opened>> = Mutex::new(Vec::new());
static TO_SETTLE: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// Whether a write fault opens a guarded block without the guards' lock
/// (`VICTORY_FAULT_UNLOCKED=1`; off unless asked for, or flipped while the
/// title runs by `VICTORY_AB`).
///
/// Under the lock the title's threads waited for it more than they did
/// anything else in a fault: of 281 ms in the handler in 14 frames of play
/// (2,729 faults), 252 ms were waits for the guards' lock, up to 5 ms at a
/// time, most of them behind other faults that were waiting too, the rest
/// behind refreshes guarding; the faults themselves took 8 microseconds at
/// the median (three timelines alike). Here the
/// fault changes the protection and the bits itself, and the guards' notes
/// of the block are brought up to date by the next holder of the lock
/// ([`settle`]); [`OPENING`] says why that misses nothing. A fault on a
/// block another thread is opening waits for that one (100 microseconds at
/// most), and one with every view of its page to open
/// (`VICTORY_OPEN_ONE_VIEW=0`) goes the locked way.
fn unlocked() -> bool {
    #[cfg(test)]
    if UNLOCKED_IN_TEST.get() {
        return true;
    }
    crate::asked_for!("VICTORY_FAULT_UNLOCKED")
}

#[cfg(test)]
thread_local! {
    /// [`unlocked`], for this thread's faults.
    static UNLOCKED_IN_TEST: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// [`pages_on`], for this thread's faults.
    static PAGES_IN_TEST: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Diagnostics, since the last line: write faults opened under the lock,
/// nanoseconds waiting for it, nanoseconds holding it; opened without it,
/// nanoseconds of that; and those that went the locked way after all.
#[cfg(feature = "diagnostics")]
static FAULTS: [std::sync::atomic::AtomicU64; 6] = [const { std::sync::atomic::AtomicU64::new(0) }; 6];

/// Whether a write fault on a guarded block opens only the 4 KiB page it
/// wrote, and the asking that takes the block reports and guards again only
/// the pages so opened (`VICTORY_GUARD_PAGES=1`; off).
///
/// A fault knows the address written, but opened the whole 64 KiB block, and
/// writes to its other fifteen pages went unseen until the block was guarded
/// again, so the refresh that took it copied all of it: SandBar measured 38
/// MB a frame copied again for guarded blocks, of which 11 MB lay on 4 KiB
/// pages that had changed. Opened by the page, the block stays guarded for
/// its other pages, a write to one of them faults and opens that one too,
/// and the journal is told the pages ([`Journal::note`]): the refresh copies
/// those.
///
/// Not for a block whose page is guarded together with its other views
/// ([`ALIASED`]): that goes the whole way, as before ([`open_page`] says
/// why). A block of which more than [`PAGES_MOST`] pages are opened between
/// two askings is opened whole: the title is filling it, and a fault a page
/// would cost more than the copy. A block that rests ([`rest`]) leaves its
/// opened pages open, and they alone are told at each asking meanwhile.
///
/// Port of VIctory-SandBar e85017cf (SandBar-developer), GPL-3.0, made over
/// for this module's own structure (`guard_locked`, `publish`, no arena).
fn pages_on() -> bool {
    #[cfg(test)]
    if PAGES_IN_TEST.get() {
        return true;
    }
    crate::asked_for!("VICTORY_GUARD_PAGES")
}

/// Pages of one block opened by faults ([`open_page`]) past which the block
/// is opened whole.
const PAGES_MOST: u32 = 8;

/// [`PAGES_MOST`] unless `VICTORY_GUARD_PAGES_MOST=<1..15>` names another
/// (fewer: a busy block is opened whole sooner, so fewer faults a page; a
/// first drive with 8 had some 2,570 one-page faults a frame). Read once.
fn pages_most() -> u32 {
    static MOST: std::sync::OnceLock<u32> = std::sync::OnceLock::new();
    *MOST.get_or_init(|| {
        if cfg!(test) {
            return PAGES_MOST;
        }
        std::env::var("VICTORY_GUARD_PAGES_MOST").ok().and_then(|v| v.trim().parse::<u32>().ok()).map_or(PAGES_MOST, |n| n.clamp(1, 15))
    })
}

/// The blocks with pages opened by write faults ([`open_page`]) that no
/// asking has guarded again since. Set and cleared together with the block's
/// entry in [`PAGES_OPEN`], with its shard's lock held. Such a block is held
/// guarded by the guards' notes (and [`PROTECTED`]) for its other pages, and
/// may still be noted clean; it is not so for the pages in its entry, so who
/// relies on those notes looks at this bit too: an asking (which tells the
/// block's pages as written and guards them again, [`close_pages`]), who
/// notes it published ([`publish`], [`published`]), and a guard of another
/// view of its page ([`protect_alias`]).
static PARTLY: Bits = Bits::new();

/// The pages of a block opened by write faults ([`open_page`]), a bit each
/// ([`WHOLE`]: opened whole after [`PAGES_MOST`]), and when the last of them
/// was. The fault and the asking that guards them again change an entry, and
/// the pages' protection with it, only with its shard's lock held: so a page
/// that is not in its block's entry is read-only. In shards by block number,
/// each behind a lock of its own, so that faults on blocks apart do not wait
/// for each other. Lock order: the guards' lock, then a shard; no other lock
/// is ever taken under a shard.
type PagesOpen = Mutex<std::collections::HashMap<usize, (u16, std::time::Instant), std::hash::BuildHasherDefault<PageHash>>>;
static PAGES_OPEN: [PagesOpen; 64] =
    [const { Mutex::new(std::collections::HashMap::with_hasher(std::hash::BuildHasherDefault::new())) }; 64];

fn pages_open(
    block: usize,
) -> std::sync::MutexGuard<'static, std::collections::HashMap<usize, (u16, std::time::Instant), std::hash::BuildHasherDefault<PageHash>>> {
    PAGES_OPEN[block % PAGES_OPEN.len()].lock().unwrap_or_else(|e| e.into_inner())
}

/// Since the last frame line ([`pages_on`], log only): write faults that
/// opened one 4 KiB page ([`open_page`]), blocks opened whole by them (past
/// [`PAGES_MOST`] pages, and the pages that askings told of how many blocks
/// ([`close_pages`]).
pub(crate) static GUARD_PAGES: [std::sync::atomic::AtomicU64; 4] = [const { std::sync::atomic::AtomicU64::new(0) }; 4];

/// Whether [`GUARD_PAGES`] is counted (for the frame line).
pub(crate) fn guard_pages_on() -> bool {
    pages_on()
}

/// The runs of set bits of `mask`, as `(first, past)` 4 KiB parts.
fn part_runs(mask: u16) -> Vec<(usize, usize)> {
    let mut runs = Vec::new();
    let mut k = 0;
    while k < 16 {
        if mask & (1 << k) != 0 {
            let first = k;
            while k < 16 && mask & (1 << k) != 0 {
                k += 1;
            }
            runs.push((first, k));
        } else {
            k += 1;
        }
    }
    runs
}

/// `VICTORY_GUARD_PAGES_HOT_MS=<ms>` (0, off, unless set): a block opened whole
/// (past [`pages_most`] pages, or by a fault the whole way) has its next
/// faults for that long go the whole way at once, with no page opened alone:
/// a block the title fills every frame cost up to nine faults where one did
/// (a first drive: some 2,900 one-page faults and 420 blocks opened whole a
/// frame at world entry). Read once.
fn pages_hot_ms() -> u32 {
    static MS: std::sync::OnceLock<u32> = std::sync::OnceLock::new();
    *MS.get_or_init(|| {
        if cfg!(test) {
            return 0;
        }
        std::env::var("VICTORY_GUARD_PAGES_HOT_MS").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(0)
    })
}

/// Until when (milliseconds since [`pages_clock`] began) blocks are hot
/// ([`pages_hot_ms`]), by a few bits of their number: a block that shares a
/// slot with a hot one goes the whole way too, which only costs its pages.
static PAGES_HOT: [std::sync::atomic::AtomicU32; 1 << 13] = [const { std::sync::atomic::AtomicU32::new(0) }; 1 << 13];

/// Milliseconds since the first look ([`PAGES_HOT`]'s clock).
fn pages_clock() -> u32 {
    static START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    START.get_or_init(std::time::Instant::now).elapsed().as_millis() as u32
}

/// `block` was opened whole: hot for [`pages_hot_ms`].
fn pages_hot(block: usize) {
    let ms = pages_hot_ms();
    if ms != 0 {
        PAGES_HOT[block % PAGES_HOT.len()].store(pages_clock().saturating_add(ms).max(1), std::sync::atomic::Ordering::Relaxed);
    }
}

/// Whether `block` is hot ([`pages_hot`]): its fault goes the whole way.
fn is_hot(block: usize) -> bool {
    pages_hot_ms() != 0 && pages_clock() < PAGES_HOT[block % PAGES_HOT.len()].load(std::sync::atomic::Ordering::Relaxed)
}

/// Opens for a write fault at `at` the 4 KiB page of the guarded block it lies
/// in ([`pages_on`]), noted in the block's entry ([`PAGES_OPEN`]) before it
/// is writable; whether it is writable now. `false`: nothing was changed, and
/// the fault goes the whole block's way (the block is guarded no more, its
/// page is guarded together with other views, or the protection could not be
/// changed).
///
/// Why no write is missed: the page's bit is in the block's entry, the block
/// in [`PARTLY`] and out of [`PUBLISHED`], all before the page is writable,
/// and an asking guards a page again and takes it out of the entry in one
/// step under the same lock ([`close_pages`]). So every page of a guarded
/// block that is writable is in its entry, and a write to another faults. A
/// second fault on another page of the block waits for the shard and opens
/// its own; on the same page, it finds its bit and makes it writable again.
///
/// Of a page guarded together with its other views: a write through this one
/// must be told at those, which are noted clean by this one being read-only.
/// The fault sets [`PARTLY`] before it looks at [`ALIASED`], and a guard that
/// counts this block read-only for another view notes the alias before it
/// looks at this ([`protect_alias`]): of the two one sees the other, and
/// either the fault goes the whole way ([`open_unlocked`], [`open`], which
/// tell the others) or the other view is not noted clean.
fn open_page(at: usize) -> bool {
    use windows_sys::Win32::System::Memory::{PAGE_READONLY, PAGE_READWRITE, VirtualProtect};
    let block = at / BLOCK;
    let bit = 1u16 << (at % BLOCK / KERNEL_PAGE);
    // (A hot block, `VICTORY_GUARD_PAGES_HOT_MS`: the whole way, nothing
    // changed here.)
    if is_hot(block) {
        GUARD_PAGES[1].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        return false;
    }
    let mut open = pages_open(block);
    // (Looked at again with the lock held: one guarded no more is opened the
    // whole way, or has been.)
    if !PROTECTED.any(block, block + 1) {
        return false;
    }
    let had = open.get(&block).copied();
    PARTLY.set(block);
    if ALIASED.any(block, block + 1) {
        if had.is_none() {
            PARTLY.clear(block);
        }
        return false;
    }
    let mask = had.map_or(0, |(mask, _)| mask) | bit;
    let whole = mask.count_ones() > pages_most();
    let mask = if whole { WHOLE } else { mask };
    open.insert(block, (mask, std::time::Instant::now()));
    // Told as written before the page can be.
    PUBLISHED.clear(block);
    let (from, len) = if whole { (block * BLOCK, BLOCK) } else { (at / KERNEL_PAGE * KERNEL_PAGE, KERNEL_PAGE) };
    let mut old = 0;
    // SAFETY: a page of a block we made read-only; only its protection changes.
    let mut done = unsafe { VirtualProtect(from as *const _, len, PAGE_READWRITE, &mut old) } != 0;
    if done && !matches!(old, PAGE_READONLY | PAGE_READWRITE) {
        // Not what we left there (as in `unguard`): other memory's, which
        // keeps its protection.
        // SAFETY: as above.
        unsafe { VirtualProtect(from as *const _, len, old, &mut old) };
        done = false;
    }
    if !done {
        // Nothing made writable: the entry as it was.
        match had {
            Some(entry) => {
                open.insert(block, entry);
            }
            None => {
                open.remove(&block);
                PARTLY.clear(block);
            }
        }
        return false;
    }
    GUARD_PAGES[usize::from(whole)].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    if whole {
        pages_hot(block);
    }
    #[cfg(test)]
    PAGES_OPENED_IN_TEST.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    true
}

/// [`open_page`]'s openings, for tests that must know the page way was taken.
#[cfg(test)]
static PAGES_OPENED_IN_TEST: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// The pages of guarded `block` that write faults opened ([`open_page`]),
/// guarded again and let go, unless the last of them was opened less than
/// `rest` ago: then they are left open, and told again at the next asking.
/// 0: none. With the guards' lock held, of a block they hold guarded.
fn close_pages(block: usize, rest: std::time::Duration) -> u16 {
    use windows_sys::Win32::System::Memory::{PAGE_READONLY, PAGE_READWRITE, VirtualProtect};
    let mut open = pages_open(block);
    let Some(&(mask, at)) = open.get(&block) else {
        // (Its bit goes with the entry, under this lock: none is left.)
        PARTLY.clear(block);
        return 0;
    };
    if at.elapsed() < rest {
        return mask;
    }
    let mut done = true;
    for (first, past) in part_runs(mask) {
        let (from, len) = (block * BLOCK + first * KERNEL_PAGE, (past - first) * KERNEL_PAGE);
        let mut old = 0;
        // SAFETY: pages of a block we guard; only their protection changes.
        let set = unsafe { VirtualProtect(from as *const _, len, PAGE_READONLY, &mut old) } != 0;
        if set && !matches!(old, PAGE_READONLY | PAGE_READWRITE) {
            // Not ours (as in `protect`): as it was.
            // SAFETY: as above.
            unsafe { VirtualProtect(from as *const _, len, old, &mut old) };
        }
        done &= set && matches!(old, PAGE_READONLY | PAGE_READWRITE);
    }
    // Left as they are if one could not be guarded: told again at the next
    // asking, which tries again.
    if done {
        open.remove(&block);
        PARTLY.clear(block);
    }
    mask
}

/// `block` is opened whole, or is no more what it was: what faults noted of
/// its pages ([`open_page`]) is let go; it is told whole at the next asking.
/// With the guards' lock held.
fn forget_pages(block: usize) {
    if PARTLY.any(block, block + 1) {
        let mut open = pages_open(block);
        open.remove(&block);
        PARTLY.clear(block);
    }
}

/// Opens guarded block `block` for a write fault without the guards' lock
/// ([`unlocked`]); whether it is writable now. `false`: the caller opens it
/// under the lock, as before, with nothing changed here but what that does
/// again (another thread is opening it, every view is to be opened, or its
/// protection could not be changed).
fn open_unlocked(block: usize) -> bool {
    use std::sync::atomic::Ordering::{Relaxed, SeqCst};
    use windows_sys::Win32::System::Memory::{PAGE_READONLY, PAGE_READWRITE, VirtualProtect};
    #[cfg(feature = "diagnostics")]
    let began = std::time::Instant::now();
    if OPENING.swap_on(block) {
        return false;
    }
    // (Looked at after the bit above is set: see `ALIASED`.)
    let others: Vec<usize> = if ALIASED.any(block, block + 1) {
        if !open_one_view() {
            // Nothing done yet: as if the bit had never been set.
            OPENING.clear(block);
            return false;
        }
        crate::inplace::pages_of(block * BLOCK).into_iter().map(|page| page / BLOCK).filter(|&other| other != block).collect()
    } else {
        Vec::new()
    };
    // All told as written before the first can be.
    for &other in &others {
        TOLD.set(other);
        BESIDE.set(other);
    }
    BESIDE.set(block);
    for &other in &others {
        PUBLISHED.clear(other);
    }
    PUBLISHED.clear(block);
    put_count(block).store(0, Relaxed);
    let at = std::time::Instant::now();
    let mut old = 0;
    // SAFETY: a block we made read-only.
    let mut done = unsafe { VirtualProtect((block * BLOCK) as *const _, BLOCK, PAGE_READWRITE, &mut old) } != 0;
    if done && !matches!(old, PAGE_READONLY | PAGE_READWRITE) {
        // Not what we left there (as in `unguard`): other memory's, which
        // keeps its protection.
        // SAFETY: as above.
        unsafe { VirtualProtect((block * BLOCK) as *const _, BLOCK, old, &mut old) };
        done = false;
    }
    if done {
        OPEN_DONE.set(block);
    }
    #[cfg(feature = "diagnostics")]
    let told = others.len();
    // After the protection: who settles it may let the block be guarded again.
    {
        let mut opened = OPENED.lock().unwrap_or_else(|e| e.into_inner());
        opened.push(Opened { block, at, others, hot: hot() });
        TO_SETTLE.store(opened.len(), SeqCst);
    }
    #[cfg(feature = "diagnostics")]
    {
        tally(8, at.elapsed().as_nanos() as u64);
        if done {
            let ns = began.elapsed().as_nanos() as u64;
            FAULTS[3].fetch_add(1, Relaxed);
            FAULTS[4].fetch_add(ns, Relaxed);
            crate::faultbook::note(crate::faultbook::What::Unlocked, block, told, ns);
        }
    }
    done
}

/// Brings into the guards' notes the blocks faults opened without their lock
/// ([`open_unlocked`]): as [`open`] and [`unguard`] do for a block a write
/// fault opened, but for the protection, which is changed already. Done by
/// whoever takes the lock, before anything else ([`guards`]).
fn settle(g: &mut Guards) {
    use std::sync::atomic::Ordering::SeqCst;
    if TO_SETTLE.load(SeqCst) == 0 {
        return;
    }
    let opened = {
        let mut opened = OPENED.lock().unwrap_or_else(|e| e.into_inner());
        TO_SETTLE.store(0, SeqCst);
        std::mem::take(&mut *opened)
    };
    for Opened { block, at, mut others, hot } in opened {
        if g.aliased.contains(block) {
            if others.is_empty() {
                // Guarded with its other views after the fault looked: they
                // were not clean then (one is made so only with every other
                // view read-only and none being opened), and are not now.
                others = crate::inplace::pages_of(block * BLOCK)
                    .into_iter()
                    .map(|page| page / BLOCK)
                    .filter(|&other| other != block)
                    .collect();
            }
            g.unalias(block);
        }
        for &other in &others {
            g.clean.remove(other);
            PUBLISHED.clear(other);
        }
        if g.protected.remove(block) {
            g.clean.remove(block);
            PUBLISHED.clear(block);
            PROTECTED.clear(block);
            forget_pages(block);
            // (Opened whole by a fault: hot, `VICTORY_GUARD_PAGES_HOT_MS`.)
            if pages_on() {
                pages_hot(block);
            }
        }
        g.opened_at(block, at, hot);
        // (Another fault may have told the same views: they are not clean
        // now, and its own block keeps them so, `protect_alias`.)
        for &other in &others {
            TOLD.clear(other);
        }
        OPEN_DONE.clear(block);
        OPENING.clear(block);
    }
}

/// Whether a block of `[first, last)` is being opened by a fault without the
/// guards' lock, or is another view of such a block's page, and the guards'
/// notes of it are not settled yet.
fn unsettled(first: usize, last: usize) -> bool {
    OPENING.any(first, last) || TOLD.any(first, last)
}

/// How much was put into a block beside its guard since it was last told as
/// written (`crate::titlewrite::MOST`), by a few bits of its number.
static PUT: [std::sync::atomic::AtomicU32; 1 << 13] = [const { std::sync::atomic::AtomicU32::new(0) }; 1 << 13];

fn put_count(block: usize) -> &'static std::sync::atomic::AtomicU32 {
    &PUT[block % PUT.len()]
}

/// Whether [`put_beside`] put it there.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Beside {
    Done,
    /// The block has had its share.
    Full,
    /// Not guarded, or there is no other way to its page, or the runtime is
    /// changing a mapping.
    Cannot,
}

/// Whether a block of `[at, at + len)` is (or is about to be) read-only by
/// our hand. `len` is not 0.
#[inline]
pub(crate) fn guards_any(at: usize, len: usize) -> bool {
    PROTECTED.any(at / BLOCK, (at.saturating_add(len) - 1) / BLOCK + 1)
}

/// The title's bytes for a guarded block, put in by `put` at our own view of
/// the same page: it is given what to add to an address of the block (as by
/// `wrapping_add`). `weight`: how much of the block's share it is.
pub(crate) fn put_beside(block: usize, weight: u32, put: impl FnOnce(usize)) -> Beside {
    use std::sync::atomic::Ordering::Relaxed;
    // (Being opened by a fault that took no lock: guarded no more.)
    if !light() || !view_guard() || !PROTECTED.any(block, block + 1) || OPENING.any(block, block + 1) {
        return Beside::Cannot;
    }
    let count = put_count(block);
    if count.load(Relaxed) + weight > crate::titlewrite::MOST {
        return Beside::Full;
    }
    // No mapping changes until all is told: a view of the page that came
    // after the look at them would not be.
    let Some(_reading) = title_memory_reading_now() else {
        return Beside::Cannot;
    };
    let Some((page, shown)) = crate::inplace::beside_page(block * BLOCK) else {
        return Beside::Cannot;
    };
    put(page.wrapping_sub(block * BLOCK));
    count.fetch_add(weight, Relaxed);
    for view in shown.iter().filter(|&&view| view != 0) {
        BESIDE.set(view / BLOCK);
    }
    for view in shown.iter().filter(|&&view| view != 0) {
        PUBLISHED.clear(view / BLOCK);
    }
    Beside::Done
}

/// A faulting store of the title's leaves `block` as it is: whether it may be
/// left out (until that has been so often, since the block was taken, that
/// the faults cost more than opening it).
pub(crate) fn nothing_put(block: usize) -> bool {
    use std::sync::atomic::Ordering::Relaxed;
    let count = put_count(block);
    count.load(Relaxed) < crate::titlewrite::MOST && count.fetch_add(1, Relaxed) < crate::titlewrite::MOST
}

/// The title is about to write block by block around `at`: as by a fault.
pub(crate) fn opened_for_writing(at: usize) {
    let mut g = guards();
    if open(&mut g, at, at + 1) != 0 {
        g.opened(at / BLOCK);
    }
}

/// An asking made blocks of `pages` clean and noted them in the journal.
fn publish(pages: &[usize]) {
    let g = guards();
    for &page in pages {
        // (Pages of it opened by faults, `PARTLY`: as for `BESIDE`.)
        if (g.clean.contains(page) || g.held.contains(page)) && !unsettled(page, page + 1) && !PARTLY.any(page, page + 1) {
            PUBLISHED.set(page);
            // (Put there since, or opened by a fault since: whoever did
            // clears the bit after this is set, or its own bit is found
            // here.)
            if BESIDE.any(page, page + 1) || unsettled(page, page + 1) || PARTLY.any(page, page + 1) {
                PUBLISHED.clear(page);
            }
        }
    }
}

/// Whether placeholders are known for what they are (`VICTORY_KNOWN_HOLES=0`:
/// every hole is looked at at every asking, as before).
///
/// Most ranges asked about have holes, reservations the title maps its pages
/// into as it streams (231,000 regions, 1,125 of a frame's 1,530 asked view
/// ranges, run next1-1). Such a range was never known whole: each asking put
/// a question to Windows for each of its holes, under the guards' lock, and
/// 111 ms a frame of all threads' time went into waiting for that lock.
fn known_holes() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_KNOWN_HOLES").is_none_or(|v| v != "0") && light())
}

/// Whether `block` lies in a placeholder: a reservation in which pages come
/// to be only by mapping a view (or an allocation) in its place, which an
/// ordinary commit cannot do.
fn placeholder(block: usize) -> bool {
    /// `MEMORY_REGION_INFORMATION` (ntddk).
    #[repr(C)]
    #[derive(Default)]
    struct Region {
        allocation_base: usize,
        allocation_protect: u32,
        region_type: u32,
        region_size: usize,
        commit_size: usize,
        partition_id: usize,
        node_preference: usize,
    }
    #[link(name = "ntdll", kind = "raw-dylib")]
    unsafe extern "system" {
        fn NtQueryVirtualMemory(
            process: *mut std::ffi::c_void,
            at: *const std::ffi::c_void,
            class: u32,
            out: *mut std::ffi::c_void,
            len: usize,
            returned: *mut usize,
        ) -> i32;
    }
    // (Class 3 answers with the kind of memory in that word, not the flags.)
    const MEMORY_REGION_INFORMATION_EX: u32 = 7;
    const PLACEHOLDER_RESERVATION: u32 = 1 << 8;
    let mut region = Region::default();
    // SAFETY: the answer's room and its size.
    let status = unsafe {
        NtQueryVirtualMemory(
            windows_sys::Win32::System::Threading::GetCurrentProcess(),
            (block * BLOCK) as *const _,
            MEMORY_REGION_INFORMATION_EX,
            (&raw mut region).cast(),
            size_of::<Region>(),
            std::ptr::null_mut(),
        )
    };
    status >= 0 && region.region_type & PLACEHOLDER_RESERVATION != 0
}

/// The runtime gave the title memory at `[at, at + len)`, allocated or
/// committed: what was known of holes there is asked again.
pub fn title_memory_allocated(at: usize, len: usize) {
    if len == 0 || !known_holes() {
        return;
    }
    let mut g = guards();
    let blocks: Vec<usize> = g.held.range(at / BLOCK..at.saturating_add(len).div_ceil(BLOCK)).collect();
    for block in blocks {
        g.held.remove(block);
        PUBLISHED.clear(block);
    }
}

/// Once a frame: a hundredth of the known holes are looked at, in case one
/// was filled with nobody telling ([`title_memory_allocated`],
/// [`title_memory_remapped`]), which no title we know does.
pub(crate) fn look_at_holes() {
    const PARTS: usize = 100;
    if !known_holes() {
        return;
    }
    static FROM: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let blocks: Vec<usize> = {
        let g = guards();
        let from = FROM.load(std::sync::atomic::Ordering::Relaxed);
        let part: Vec<usize> = g.held.range(from..).take(g.held.len() / PARTS + 1).collect();
        FROM.store(part.last().map_or(0, |b| b + 1), std::sync::atomic::Ordering::Relaxed);
        part
    };
    let mut until = 0;
    for block in blocks {
        if block >= until {
            until = uncommitted_end(block);
        }
        if block >= until {
            // (Or unmapped memory was mapped since the part was taken: told
            // already, and forgotten.)
            let mut g = guards();
            if g.held.remove(block) {
                PUBLISHED.clear(block);
                static SAID: std::sync::Once = std::sync::Once::new();
                SAID.call_once(|| {
                    tracing::warn!(
                        address = format_args!("{:#x}", block * BLOCK),
                        "a placeholder of the title's was filled with nobody telling (VICTORY_KNOWN_HOLES=0 asks every time)"
                    );
                });
            }
        }
    }
}

/// Whether a block of `[start, end)` is view memory read-only by our hand:
/// the kernel keeps no written pages of it and would refuse an asking.
pub(crate) fn guarded(start: usize, end: usize) -> bool {
    PROTECTED.any(start / BLOCK, end.div_ceil(BLOCK))
}

/// Whether nothing of `[start, end)` can have been written since an asking
/// noted it in the journal ([`PUBLISHED`]).
fn published(start: usize, end: usize) -> bool {
    let (first, last) = (start / BLOCK, end.div_ceil(BLOCK));
    // (In this order: who puts something in beside a guard sets the one bit,
    // then clears the other, which an asking that is publishing the block may
    // just be setting.)
    // (`PARTLY` too: a fault clears `PUBLISHED` before it opens a page, but
    // the bit says so at no cost.)
    light() && PUBLISHED.all(first, last) && !BESIDE.any(first, last) && !PARTLY.any(first, last)
}

/// Since the last frame line: what asking about title memory was. Kernel
/// askings and the KiB they walked; view ranges answered by their bits, by
/// the guards whole clean, and block by block; blocks made read-only; blocks
/// opened by ourselves; nanoseconds waiting for the guards' lock and
/// nanoseconds of changing protections (all threads); questions to Windows
/// about holes; kernel askings refused; nanoseconds in kernel askings; the
/// 4 KiB pages they found written.
#[cfg(feature = "diagnostics")]
static ASKS: [std::sync::atomic::AtomicU64; 13] = [const { std::sync::atomic::AtomicU64::new(0) }; 13];

#[cfg(feature = "diagnostics")]
fn tally(what: usize, n: u64) {
    ASKS[what].fetch_add(n, std::sync::atomic::Ordering::Relaxed);
}

/// [`ASKS`], taken.
#[cfg(feature = "diagnostics")]
pub(crate) fn asks() -> [u64; 13] {
    std::array::from_fn(|i| ASKS[i].swap(0, std::sync::atomic::Ordering::Relaxed))
}

/// The guards' lock, the wait for it counted.
fn guards_timed() -> std::sync::MutexGuard<'static, Guards> {
    #[cfg(feature = "diagnostics")]
    let started = std::time::Instant::now();
    let g = guards();
    #[cfg(feature = "diagnostics")]
    tally(7, started.elapsed().as_nanos() as u64);
    g
}

/// A set of blocks, a bit each: a fault, or a look at a range of thousands of
/// blocks, is a few words of it and no walk through a tree of every guarded
/// block there is.
struct Blocks(BTreeMap<usize, Box<[u64; Blocks::WORDS]>>);

impl Blocks {
    /// The words of 4 GiB.
    const WORDS: usize = 1 << 10;
    const IN_PIECE: usize = Blocks::WORDS * 64;

    const fn new() -> Blocks {
        Blocks(BTreeMap::new())
    }

    fn word(&self, word: usize) -> u64 {
        self.0.get(&(word / Blocks::WORDS)).map_or(0, |piece| piece[word % Blocks::WORDS])
    }

    fn contains(&self, block: usize) -> bool {
        self.word(block / 64) >> (block % 64) & 1 != 0
    }

    /// Word-level full coverage, equivalent to counting every member.
    fn covers(&self, first: usize, last: usize) -> bool {
        (first / 64..last.div_ceil(64)).all(|word| {
            let mask = in_word(word * 64, first, last);
            self.word(word) & mask == mask
        })
    }

    /// Whether it was not there.
    fn insert(&mut self, block: usize) -> bool {
        let piece = self.0.entry(block / Blocks::IN_PIECE).or_insert_with(|| Box::new([0; Blocks::WORDS]));
        let word = &mut piece[block % Blocks::IN_PIECE / 64];
        let was = *word;
        *word |= 1 << (block % 64);
        was != *word
    }

    /// Whether it was there.
    fn remove(&mut self, block: usize) -> bool {
        let Some(piece) = self.0.get_mut(&(block / Blocks::IN_PIECE)) else {
            return false;
        };
        let word = &mut piece[block % Blocks::IN_PIECE / 64];
        let was = *word;
        *word &= !(1 << (block % 64));
        was != *word
    }

    fn insert_all(&mut self, blocks: std::ops::Range<usize>) {
        for block in blocks {
            self.insert(block);
        }
    }

    /// Those of `range`, in order.
    fn range(&self, range: impl RangeBounds<usize>) -> impl Iterator<Item = usize> + '_ {
        let first = match range.start_bound() {
            Bound::Included(&first) => first,
            Bound::Excluded(&before) => before.saturating_add(1),
            Bound::Unbounded => 0,
        };
        // (Exclusive. No block's number is near the top.)
        let last = match range.end_bound() {
            Bound::Included(&last) => last.saturating_add(1),
            Bound::Excluded(&last) => last,
            Bound::Unbounded => usize::MAX,
        }
        .max(first);
        self.0.range(first / Blocks::IN_PIECE..=last / Blocks::IN_PIECE).flat_map(move |(&piece, words)| {
            let base = piece * Blocks::IN_PIECE;
            let from = first.max(base) - base;
            let to = last.min(base + Blocks::IN_PIECE).saturating_sub(base);
            let words = if from < to { &words[from / 64..to.div_ceil(64)] } else { &[][..] };
            words.iter().enumerate().flat_map(move |(k, &bits)| {
                let at = (from / 64 + k) * 64;
                BitsOf(bits & in_word(at, from, to)).map(move |bit| base + at + bit)
            })
        })
    }

    fn len(&self) -> usize {
        self.0.values().flat_map(|piece| piece.iter()).map(|word| word.count_ones() as usize).sum()
    }
}

/// Of the 64 blocks from `at` on, those in `[from, to)`, a bit each.
fn in_word(at: usize, from: usize, to: usize) -> u64 {
    let low = from.saturating_sub(at).min(64);
    let high = to.saturating_sub(at).min(64);
    if low >= high { 0 } else { (u64::MAX >> (64 - (high - low))) << low }
}

/// The bits of a word that are set, by number.
struct BitsOf(u64);

impl Iterator for BitsOf {
    type Item = usize;
    fn next(&mut self) -> Option<usize> {
        let bit = (self.0 != 0).then(|| self.0.trailing_zeros() as usize)?;
        self.0 &= self.0 - 1;
        Some(bit)
    }
}

/// Whether a write fault opens the view that was written and leaves the
/// page's other views read-only, not clean any more
/// (`VICTORY_OPEN_ONE_VIEW=0`: opens them all, as before).
///
/// The others were opened (a change of protection each, under the guards'
/// lock, with other faults waiting) and made read-only again when the page
/// was next taken, though the title writes through one of them: 586 faults a
/// frame opened 880 blocks (run faults-1). A write through one left as it was
/// faults, and opens it.
fn open_one_view() -> bool {
    crate::toggled!("VICTORY_OPEN_ONE_VIEW")
}

/// How long a block the title has just opened by a write is left open by
/// those that take it (`VICTORY_GUARD_REST=<microseconds>`, 3,000 unless
/// given, as in 0.8.2; `0`: not at all; `VICTORY_GUARD_REST_AB=<a>:<b>`: a and
/// b by turns every 20 seconds, said in the log).
///
/// 0.8.3 took 500 by default, measured on one PC (below); back to 0.8.2's
/// value until it is measured on more (`VICTORY_GUARD_REST=500` gives it).
///
/// 220 of a frame's 586 faults came within 3 ms after a refresh had taken the
/// block and made it read-only, while the title was still writing it, and
/// what a refresh takes is asked about again by the next within a millisecond
/// (run faults-1): made read-only, written, opened, up to a dozen times a
/// frame. A block that rests counts as written at each asking, so nothing is
/// missed; it is read-only at the first asking after its rest, which the
/// title's later writes are seen by.
///
/// 500 since 2026-11-30 (was 3,000): a block that rests is copied at every
/// asking that takes it, some 17 a frame in the world, and at 3 ms that was
/// ~10 MB a frame more of copies than at 0.5 ms; frame median 1.0 ms less
/// (31 of 41 neighbouring 20 s windows; RTX 4070, Ryzen 5 5600X, Series S).
/// No rest at all copies a little less again but faults more: no better
/// than 500 (14 of 40 faster).
fn rest() -> std::time::Duration {
    #[cfg(test)]
    {
        REST_IN_TEST.get()
    }
    #[cfg(not(test))]
    {
        // `VICTORY_GUARD_REST_AB=<a>:<b>` (microseconds): a and b by turns every 20 seconds, said in the log
        // (on: b).
        static TURNS: std::sync::OnceLock<Option<(u64, u64)>> = std::sync::OnceLock::new();
        if let Some((a, b)) = *TURNS.get_or_init(|| {
            let v = std::env::var("VICTORY_GUARD_REST_AB").ok()?;
            let mut it = v.trim().split(':').map(|x| x.trim().parse::<u64>().ok());
            let (a, b) = (it.next()??, it.next()??);
            tracing::info!(a, b, "the rest of blocks just written by turns (VICTORY_GUARD_REST_AB)");
            Some((a, b))
        }) {
            static STATE: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(2);
            let unix_ms = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64);
            let on = (unix_ms / 20_000).is_multiple_of(2);
            if STATE.swap(u8::from(on), std::sync::atomic::Ordering::Relaxed) != u8::from(on) {
                tracing::info!("guard-rest switch {unix_ms} {}", if on { "on" } else { "off" });
            }
            return std::time::Duration::from_micros(if on { b } else { a });
        }
        static US: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
        if !crate::toggled!("VICTORY_GUARD_REST") {
            return std::time::Duration::ZERO;
        }
        let us = *US.get_or_init(|| {
            std::env::var("VICTORY_GUARD_REST").ok().and_then(|v| v.trim().parse().ok()).filter(|us| *us > 1).unwrap_or(3000)
        });
        std::time::Duration::from_micros(us)
    }
}

#[cfg(test)]
thread_local! {
    /// [`rest`], for what this thread asks.
    static REST_IN_TEST: std::cell::Cell<std::time::Duration> = const { std::cell::Cell::new(std::time::Duration::ZERO) };
    /// [`hot`], for this thread's faults.
    static HOT_IN_TEST: std::cell::Cell<std::time::Duration> = const { std::cell::Cell::new(std::time::Duration::ZERO) };
}

/// How long a block the title writes again and again is left open
/// (`VICTORY_GUARD_HOT=<milliseconds>`; off unless given, 50 when only
/// `VICTORY_AB` names it, which turns it on and off): a block that a write
/// fault opens within that time after its last rest ended rests that long.
///
/// Nearly every block a frame makes read-only is written again and faults:
/// 321 to 1,017 blocks made read-only and 323 to 331 guard faults a frame
/// in play (two runs), each fault a change
/// of protection on a title thread and each guarding one on ours, with the
/// guards' lock held. A block that rests counts as written at every asking,
/// as for [`rest`], so nothing is missed: it is copied at each refresh that
/// takes it while it rests, with no fault and no change of protection.
fn hot() -> Option<std::time::Duration> {
    #[cfg(test)]
    {
        let keep = HOT_IN_TEST.get();
        (!keep.is_zero()).then_some(keep)
    }
    #[cfg(not(test))]
    {
        static HOT: std::sync::OnceLock<(std::time::Duration, Option<u32>)> = std::sync::OnceLock::new();
        let &(keep, _bit) = HOT.get_or_init(|| {
            let ms = std::env::var("VICTORY_GUARD_HOT").ok().and_then(|v| v.trim().parse::<f64>().ok()).filter(|ms| *ms > 0.0);
            #[cfg(feature = "diagnostics")]
            let bit = crate::ab::bit("VICTORY_GUARD_HOT");
            #[cfg(not(feature = "diagnostics"))]
            let bit = None;
            let ms = ms.or(bit.map(|_| 50.0)).unwrap_or(0.0);
            (std::time::Duration::from_secs_f64(ms.min(1e6) / 1000.0), bit)
        });
        #[cfg(feature = "diagnostics")]
        if _bit.is_some_and(|bit| !crate::ab::on(bit)) {
            return None;
        }
        (!keep.is_zero()).then_some(keep)
    }
}

struct Guards {
    /// Blocks we made read-only.
    protected: Blocks,
    /// Of those, the ones not written since a copy took them.
    clean: Blocks,
    /// Blocks already copied as zeros. While they remain wholly uncommitted,
    /// the copy can skip hundreds of MB of failing kernel reads per world frame.
    absent: Blocks,
    /// Of those, the ones in placeholders ([`known_holes`]).
    held: Blocks,
    /// Blocks that were absent and turned out to be other memory than views
    /// when something was there again: never guarded, copied every time.
    foreign: BTreeSet<usize>,
    /// Blocks (first, past the last) the kernel writes now
    /// ([`kernel_writing`]), and blocks the runtime has unmapped in a change
    /// not yet done ([`title_memory_unmapping`]). Not in the sets above, and
    /// left as they are by [`guard`], which reports them written.
    kernel: Vec<(usize, usize)>,
    changing: Vec<(usize, usize)>,
    /// Blocks whose page is shown at other addresses too and that were made
    /// read-only together with those (which are in it as well): what opens
    /// one opens them all. (A write's range can be huge, `fread`'s, so only
    /// these are looked up.)
    aliased: Blocks,
    /// Blocks opened by a write fault, when ([`rest`]), and how long they
    /// rest for being written again and again ([`hot`]; zero if not).
    opened: std::collections::HashMap<usize, (std::time::Instant, std::time::Duration), std::hash::BuildHasherDefault<PageHash>>,
}

impl Guards {
    fn left_alone(&self, block: usize) -> bool {
        self.kernel.iter().chain(&self.changing).any(|&(first, last)| (first..last).contains(&block))
    }

    /// Whether `block` is left open for now: the title has just written it.
    fn rests(&self, block: usize, rest: std::time::Duration) -> bool {
        self.opened.get(&block).is_some_and(|&(at, hot)| at.elapsed() < rest.max(hot))
    }

    /// A write fault opened `block`.
    fn opened(&mut self, block: usize) {
        self.opened_at(block, std::time::Instant::now(), hot());
    }

    /// A write fault opened `block` at `at`; `hot`, as the faulting thread
    /// found [`hot`].
    fn opened_at(&mut self, block: usize, at: std::time::Instant, hot: Option<std::time::Duration>) {
        const MANY: usize = 1 << 13;
        if self.opened.len() >= MANY {
            self.opened.retain(|_, (at, hot)| at.elapsed() < (*hot).max(std::time::Duration::from_millis(50)));
            if self.opened.len() >= MANY {
                self.opened.clear();
            }
        }
        put_count(block).store(0, std::sync::atomic::Ordering::Relaxed);
        // Opened again within that time after its last rest: it rests that
        // long now.
        let hot = hot
            .filter(|&keep| {
                self.opened.get(&block).is_some_and(|&(before, rested)| at.saturating_duration_since(before) < rested.max(rest()) + keep)
            })
            .unwrap_or_default();
        self.opened.insert(block, (at, hot));
    }

    // A physical remap is usually one 64 KiB block. Walking the entire
    // hot-fault table under GUARDS for every unmap AND map stalls unrelated
    // refreshes. Use exact keyed removal for small ranges; retain the old
    // scan for large ranges, including its treatment of zero-duration rests.
    fn forget_hot_in(&mut self, range: std::ops::Range<usize>, indexed: bool) {
        if indexed && range.end.saturating_sub(range.start) <= self.opened.len().min(256) {
            for block in range {
                if self.opened.get(&block).is_some_and(|(_, hot)| !hot.is_zero()) {
                    self.opened.remove(&block);
                }
            }
        } else {
            self.opened.retain(|block, (_, hot)| hot.is_zero() || !range.contains(block));
        }
    }

    /// `block`'s page is guarded together with its other views ([`ALIASED`]
    /// first).
    fn alias(&mut self, block: usize) {
        ALIASED.set(block);
        self.aliased.insert(block);
    }

    fn unalias(&mut self, block: usize) {
        if self.aliased.remove(block) {
            ALIASED.clear(block);
        }
    }
}

#[test]
fn stage40_hot_range_forgetting_matches_full_scan() {
    let make = || Guards {
        protected: Blocks::new(), clean: Blocks::new(), absent: Blocks::new(),
        held: Blocks::new(), foreign: BTreeSet::new(), kernel: Vec::new(),
        changing: Vec::new(), aliased: Blocks::new(), opened: Default::default(),
    };
    let mut a = make();
    let mut b = make();
    let now = std::time::Instant::now();
    for i in 0..1024 {
        let hot = std::time::Duration::from_millis(if i % 3 == 0 { 0 } else { 50 });
        a.opened.insert(i, (now, hot));
        b.opened.insert(i, (now, hot));
    }
    for range in [10..11, 11..14, 100..100, 100..350, 400..1024, 2000..2010] {
        a.forget_hot_in(range.clone(), true);
        b.forget_hot_in(range, false);
        assert_eq!(a.opened, b.opened);
    }
}

static GUARDS: Mutex<Guards> = Mutex::new(Guards {
    protected: Blocks::new(),
    clean: Blocks::new(),
    absent: Blocks::new(),
    held: Blocks::new(),
    foreign: BTreeSet::new(),
    kernel: Vec::new(),
    changing: Vec::new(),
    aliased: Blocks::new(),
    opened: std::collections::HashMap::with_hasher(std::hash::BuildHasherDefault::new()),
});

/// The guards' lock, with what faults opened without it settled first
/// ([`settle`]).
fn guards() -> std::sync::MutexGuard<'static, Guards> {
    let mut g = match GUARDS.try_lock() {
        Ok(g) => g,
        // (Held by this, whoever panicked with it: not to be asked for again.)
        Err(std::sync::TryLockError::Poisoned(e)) => e.into_inner(),
        Err(std::sync::TryLockError::WouldBlock) => waited(3, || GUARDS.lock().unwrap_or_else(|e| e.into_inner())),
    };
    settle(&mut g);
    g
}

/// The 4 KiB pages of title memory that what shaders wrote was put into,
/// and the frame it last was: in pieces made when first needed and never let
/// go. Some 20,000 pages a frame are noted by the relay and the landing
/// threads: in a map behind one lock that was 309 waits for it and 280 looks
/// at its table in the 40 s of a profile, as many as all else of the landings'
/// notes (run faults-5).
struct Landed([std::sync::atomic::AtomicPtr<LandedPiece>; Landed::PIECES]);

/// Of 256 MiB: the frame (its low 31 bits and one), 0 for never.
type LandedPiece = [std::sync::atomic::AtomicU32; Landed::PAGES];

impl Landed {
    const PAGES: usize = 1 << 16;
    /// 128 TiB, what a process has.
    const PIECES: usize = 1 << 19;

    fn stamp(frame: u64) -> u32 {
        (frame as u32 & 0x7fff_ffff) + 1
    }

    fn note(&self, page: usize, frame: u64) {
        use std::sync::atomic::Ordering::{AcqRel, Acquire, Relaxed};
        let Some(place) = self.0.get(page / Landed::PAGES) else {
            return;
        };
        let mut piece = place.load(Acquire);
        if piece.is_null() {
            let made: Box<LandedPiece> = Box::new([const { std::sync::atomic::AtomicU32::new(0) }; Landed::PAGES]);
            let made = Box::into_raw(made);
            piece = match place.compare_exchange(std::ptr::null_mut(), made, AcqRel, Acquire) {
                Ok(_) => made,
                Err(there) => {
                    // SAFETY: made just now, and another thread's is there.
                    drop(unsafe { Box::from_raw(made) });
                    there
                }
            };
        }
        // SAFETY: a piece, which is never freed.
        let at = unsafe { &(&*piece)[page % Landed::PAGES] };
        let stamp = Landed::stamp(frame);
        // (Most are noted several times a frame: no write then.)
        if at.load(Relaxed) != stamp {
            at.store(stamp, Relaxed);
        }
    }

    /// Whether `page` was noted in a frame from `since` on, up to `now`.
    fn since(&self, page: usize, since: u64, now: u64) -> bool {
        let Some(place) = self.0.get(page / Landed::PAGES) else {
            return false;
        };
        // SAFETY: null, or a piece, which is never freed.
        let Some(piece) = (unsafe { place.load(std::sync::atomic::Ordering::Acquire).as_ref() }) else {
            return false;
        };
        let stamp = piece[page % Landed::PAGES].load(std::sync::atomic::Ordering::Relaxed);
        stamp != 0 && u64::from(Landed::stamp(now).wrapping_sub(stamp) & 0x7fff_ffff) <= now.saturating_sub(since)
    }
}

static LANDED: Landed = Landed([const { std::sync::atomic::AtomicPtr::new(std::ptr::null_mut()) }; Landed::PIECES]);

/// A page's number, spread.
#[derive(Default)]
struct PageHash(u64);

impl std::hash::Hasher for PageHash {
    fn finish(&self) -> u64 {
        self.0
    }
    fn write(&mut self, bytes: &[u8]) {
        for &byte in bytes {
            self.write_u64(u64::from(byte));
        }
    }
    fn write_u64(&mut self, n: u64) {
        self.0 = (self.0 ^ n).wrapping_mul(0x9e37_79b9_7f4a_7c15).rotate_left(26).wrapping_mul(0x9e37_79b9_7f4a_7c15);
    }
    fn write_usize(&mut self, n: usize) {
        self.write_u64(n as u64);
    }
}

/// What shaders wrote is about to go into title memory at `[at, at + len)`.
pub(crate) fn landing(at: usize, len: usize) {
    {
        let frame = crate::frame::current();
        let (first, last) = (at / KERNEL_PAGE, (at + len.max(1) - 1) / KERNEL_PAGE);
        (first..=last).for_each(|page| LANDED.note(page, frame));
        for (block, others) in elsewhere(at, len) {
            let block = block / KERNEL_PAGE;
            let here = first.max(block)..=last.min(block + BLOCK / KERNEL_PAGE - 1);
            for other in others {
                here.clone().for_each(|page| LANDED.note(page - block + other / KERNEL_PAGE, frame));
            }
        }
    }
    writing(at, len);
}


/// What shaders wrote went into title memory through another view of the
/// same pages (`crate::inplace::beside`): `pages` (of 4 KiB, by number)
/// hold some of it, all of them in `spans` (address, bytes).
///
/// Nothing faulted and no guard was opened. A guarded block stays read-only,
/// clean, and known by its bit ([`PUBLISHED`]), all of which say that the
/// title wrote nothing there: our write is an entry of the journal, which
/// every answer about the block comes from, the quick ones and the guards'
/// alike (a block whose guard is off they report anyway). So neither the
/// guards' lock nor a protection is touched here, or by the next refresh.
/// Noted after the bytes are in, never before: a copy that read the block
/// before they were did so with the number of an asking made before that,
/// which is under the one given here, and takes it again; noted before, a
/// copy could read the older bytes with a number above the note's.
///
/// Returns the note's number, and for each 64 KiB block noted the number of
/// the block's last write before (0: none is known).
pub(crate) fn landed_beside(pages: &[usize], spans: &[(usize, usize)]) -> (u64, Vec<(usize, u64)>) {
    let mut before = Vec::with_capacity(spans.len());
    let noted;
    // The same pages at other addresses: copies of the memory there have not
    // what was put in either.
    let elsewhere: Vec<(usize, Vec<usize>)> = spans.iter().flat_map(|&(at, len)| elsewhere(at, len)).collect();
    {
        let frame = crate::frame::current();
        for &page in pages {
            LANDED.note(page, frame);
        }
        for (block, others) in &elsewhere {
            let first = block / KERNEL_PAGE;
            for &page in pages.iter().filter(|&&page| (first..first + BLOCK / KERNEL_PAGE).contains(&page)) {
                others.iter().for_each(|other| LANDED.note(page - first + other / KERNEL_PAGE, frame));
            }
        }
    }
    {
        let mut j = journal_mut();
        let now = next_asking();
        noted = now;
        let mut blocks: Vec<(usize, u16)> = Vec::with_capacity(spans.len());
        for &page in pages {
            let (block, part) = (page / PARTS, 1u16 << (page % PARTS));
            match blocks.last_mut() {
                Some((last, parts)) if *last == block => *parts |= part,
                _ => blocks.push((block, part)),
            }
        }
        for (block, parts) in blocks {
            before.push((block, j.note(block, parts, now)));
        }
        for (_, others) in &elsewhere {
            for other in others {
                j.note(other / PAGE, WHOLE, now);
            }
        }
    }
    for &(at, len) in spans {
        // A placed texture there changes with no descriptor written.
        crate::descriptor::host::remapped(at, len);
    }
    for other in elsewhere.into_iter().flat_map(|(_, others)| others) {
        crate::descriptor::host::remapped(other, BLOCK);
    }
    (noted, before)
}

/// Whether every write of the title's to 64 KiB block `block` so far is in
/// the journal ([`PUBLISHED`]).
pub(crate) fn block_published(block: usize) -> bool {
    published(block * BLOCK, (block + 1) * BLOCK)
}

/// Whether shaders' writes went into a page of `[at, at + len)` in the last
/// `frames` frames.
pub(crate) fn landed_lately(at: usize, len: usize, frames: u64) -> bool {
    let now = crate::frame::current();
    (at / 4096..=(at + len.max(1) - 1) / 4096).any(|page| LANDED.since(page, now.saturating_sub(frames), now))
}

/// Whether every block of `[at, at + len)` is view memory written since a
/// host copy last took it: guarded then, and the guard is off. (Written by
/// the title, or by us putting a flight's shader writes into it, if not
/// beside the guard, [`landed_beside`].) Not for
/// blocks no copy ever took, which were never guarded: the caller's range
/// lies in a copy a flight was given, which took all of it. (Nor for blocks
/// read-only by way of another view of their page: whether they were written
/// since is not known.)
pub(crate) fn written_since_taken(at: usize, len: usize) -> bool {
    if len == 0 {
        return false;
    }
    let g = guards();
    (at / BLOCK..=(at + len - 1) / BLOCK)
        .all(|b| !g.clean.contains(b) && !g.absent.contains(b) && !g.protected.contains(b))
}

/// [`guard_parts`], the blocks alone.
#[cfg(test)]
fn guard(start: usize, end: usize) -> Option<Vec<usize>> {
    guard_parts(start, end).map(|written| written.into_iter().map(|(block, _)| block).collect())
}

/// For view memory: the pages of `[start, end)`'s blocks written since
/// they were last guarded, guarding them again before the caller copies
/// them; with each block the parts of it written, a bit each 4 KiB
/// ([`WHOLE`] but for blocks a write fault opened by the page,
/// [`pages_on`]). `None` if the memory is not a view.
fn guard_parts(start: usize, end: usize) -> Option<Vec<(usize, u16)>> {
    // A range whose first block the guards hold already (read-only by our
    // hand, or noted absent) is a view: no question to Windows. The
    // question walks the page tables to the end of the pages that share the
    // first one's state, and a guarded view is one long run of read-only
    // pages: 0.6 ms for the title's 174 MB heap, 16 times a frame, and most
    // of the 68 ms a frame of "guards" (run 58).
    // `VICTORY_GUARD_ASK=1` asks every time, as before.
    static ASK: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    let (first, last) = (start / BLOCK, end.div_ceil(BLOCK));
    let known = !*ASK.get_or_init(|| std::env::var_os("VICTORY_GUARD_ASK").is_some_and(|v| v == "1"))
        && (PROTECTED.any(first, first + 1) || {
            let g = guards_timed();
            g.protected.contains(first) || g.absent.contains(first)
        });
    if !known && !is_view(start, end) {
        return None;
    }
    install();
    let g = guards_timed();
    let (g, written) = guard_locked(g, first, last);
    drop(g);
    Some(written)
}

/// [`guard`] of the blocks `[first, last)`, known to be view memory, with the guards' lock `g` held on
/// entry; the lock (taken anew) is handed back with the blocks written. Its callers hold the range
/// ([`Asking`]).
fn guard_locked(
    g: std::sync::MutexGuard<'static, Guards>,
    first: usize,
    last: usize,
) -> (std::sync::MutexGuard<'static, Guards>, Vec<(usize, u16)>) {
    // The holes that an ordinary commit may have filled, with no word of the
    // runtime's. Windows is asked with the lock not held (the range is, no
    // other thread asks about it: `ASKING`); what the runtime tells meanwhile
    // takes the block out of the set, and it is looked at as any other.
    let unsure: Vec<usize> = {
        // (Pages opened by faults, `PARTLY`, are told and guarded again below.)
        static WORD_PROOF: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        let clean = if *WORD_PROOF.get_or_init(|| crate::switch::on("VICTORY_STAGE48_GUARD_WORD_PROOF")) {
            g.clean.covers(first,last)
        } else { g.clean.range(first..last).count() == last-first };
        if clean
            && !BESIDE.any(first, last)
            && !unsettled(first, last)
            && !PARTLY.any(first, last)
        {
            // Nothing written, mapped or new since the range was last taken.
            #[cfg(feature = "diagnostics")]
            tally(3, 1);
            return (g, Vec::new());
        }
        let unsure = g.absent.range(first..last).filter(|block| !g.held.contains(*block)).collect();
        drop(g);
        unsure
    };
    let mut came: Vec<(usize, bool)> = Vec::new();
    let mut uncommitted_until = first;
    for block in unsure {
        // One question for the blocks of a region.
        if block >= uncommitted_until {
            uncommitted_until = uncommitted_end(block);
            #[cfg(feature = "diagnostics")]
            tally(9, 1);
        }
        if block >= uncommitted_until {
            // The hole may have been given up, and its address be the
            // title's heap's, or code's, now: not ours to guard.
            came.push((block, is_view(block * BLOCK, (block + 1) * BLOCK)));
        }
    }
    let rest = rest();
    let mut g = guards_timed();
    #[cfg(feature = "diagnostics")]
    tally(4, 1);
    for &(block, view) in &came {
        if g.absent.remove(block) && !view {
            g.foreign.insert(block);
        }
    }
    // The range's blocks that are neither clean nor known to be holes. A
    // frame asks about some 10 GB of view memory, 150,000 blocks, nearly all
    // clean.
    let mut written = Vec::new();
    for word in first / 64..last.div_ceil(64) {
        let known = (g.clean.word(word) & !BESIDE.word(word) & !PARTLY.word(word) | g.absent.word(word))
            & !OPENING.word(word)
            & !TOLD.word(word);
        written.extend(BitsOf(!known & in_word(word * 64, first, last)).map(|bit| word * 64 + bit));
    }
    // The parts of each told: all of it, but for blocks a fault opened by
    // the page.
    let mut parts = vec![WHOLE; written.len()];
    let mut run: Option<(usize, usize)> = None;
    for (k, &block) in written.iter().enumerate() {
        if let Some((from, to)) = run
            && to != block
        {
            protect(&mut g, from, to);
            run = None;
            // Faults of the title's wait for the lock: each block is done on
            // its own, and looked at anew below.
            drop(g);
            g = guards_timed();
        }
        // Opened by a fault that took no lock, or another view of such a
        // block's page, and not settled yet: told as written, and left as it
        // is (`OPENING`).
        if unsettled(block, block + 1) {
            if let Some((from, to)) = run.take() {
                protect(&mut g, from, to);
            }
            continue;
        }
        // Pages of it opened by write faults ([`open_page`]). Of a block the
        // guards hold guarded, its other pages are read-only, so those pages
        // are what was written: told alone, and guarded again (unless the
        // block rests). Of one opened whole since, or no more what it was,
        // the notes are let go and it is told whole, as any other.
        if PARTLY.any(block, block + 1) {
            if g.protected.contains(block) {
                if let Some((from, to)) = run.take() {
                    protect(&mut g, from, to);
                }
                let mask = close_pages(block, rest);
                // (Clean but for those pages, and nothing put in beside the
                // guard: else whole, below.)
                if mask != 0 && g.clean.contains(block) && !BESIDE.any(block, block + 1) {
                    parts[k] = mask;
                    GUARD_PAGES[2].fetch_add(u64::from(mask.count_ones()), std::sync::atomic::Ordering::Relaxed);
                    GUARD_PAGES[3].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    continue;
                }
            } else {
                forget_pages(block);
            }
        }
        // Told as written by this, and read by the caller after.
        if BESIDE.take(block) {
            put_count(block).store(0, std::sync::atomic::Ordering::Relaxed);
        }
        if g.protected.contains(block) {
            // Read-only by way of another view of its page, or not clean
            // because one could not be made so. (Or clean, and bytes were put
            // in beside the guard: it stays.)
            if let Some((from, to)) = run.take() {
                protect(&mut g, from, to);
            }
            if g.clean.contains(block) {
                continue;
            }
            if cover(&mut g, block, block + 1) {
                g.clean.insert(block);
            }
        } else if !g.foreign.contains(&block) && !g.left_alone(block) && !g.rests(block, rest) {
            run = Some((run.map_or(block, |r| r.0), block + 1));
        } else if let Some((from, to)) = run.take() {
            protect(&mut g, from, to);
        }
    }
    if let Some((from, to)) = run {
        protect(&mut g, from, to);
    }
    #[cfg(feature = "diagnostics")]
    crate::faultbook::note(crate::faultbook::What::Asked, first, last, written.len() as u64);
    (g, written.into_iter().zip(parts).collect())
}

/// Whether a submission guards the view memory its lists refresh in one go on its thread, after its
/// one asking ([`guard_ahead`]; `VICTORY_GUARD_BATCH=0`: each refresh guards its own range, as
/// before).
fn guard_batch() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_GUARD_BATCH").is_none_or(|v| v != "0"))
}

/// For the ranges `(start, end)` a submission refreshes of copies of view memory: what [`writes`]
/// would guard range by range ([`guard`]) is guarded here, all of it on this thread, its written pages
/// noted in the journal and its clean blocks published ([`publish`]), as each [`writes`] of it would
/// do. The refreshes then find those ranges published ([`published`]) and read the journal without a
/// lock; a block written after this (a fault, our own write, a remap) is not published, and its range
/// is guarded by its own [`writes`] as before.
///
/// Why: the world's refreshes guarded some 156 view ranges a frame on the submitting thread and the
/// threads beside it, each in 3 rounds of the guards' lock and one more to publish, the threads mostly
/// waiting for each other there: 20 ms of guarding and 5 of publishing a frame, all threads summed
/// (RTX 4070, Ryzen 5 5600X, Series S, 2026-11-30, measured on trustno1-coder/VIctory-NVIDIA). The
/// same idea as upstream VIctory's #3585 (a refresh batch takes its written pages in one round of the
/// guard lock).
///
/// Nothing is seen later than before: each range is guarded as [`guard`] guards it, with the range
/// held ([`Askings`]) until its pages are noted and published, as [`writes`] holds it.
fn stage48_narrow_guard(first: usize, last: usize, hints: &[(usize,usize)],
    mut clean: impl FnMut(usize,usize)->bool) -> Option<Vec<(usize,usize)>> {
    if hints.is_empty() || first >= last { return None; }
    let mut at = first;
    let mut needed = Vec::new();
    for &(a,b) in hints {
        if a < at || a >= b || b > last { return None; }
        if at < a && !clean(at,a) { return None; }
        if !clean(a,b) { needed.push((a,b)); }
        at = b;
    }
    if at < last && !clean(at,last) { return None; }
    Some(needed)
}

static STAGE48_HINT_GUARDS: [std::sync::atomic::AtomicU64; 6] = [const { std::sync::atomic::AtomicU64::new(0) };6];
pub(crate) fn stage48_hint_line() {
    use std::sync::atomic::Ordering::Relaxed;
    let [plans,blocks,selected,fallback,candidates,rejected] = STAGE48_HINT_GUARDS.each_ref().map(|v|v.load(Relaxed));
    let [hint_intervals,hint_block_instances] = crate::heapfeed_audit::hint_stats();
    if hint_intervals != 0 || candidates != 0 {
        tracing::info!(plans,blocks,selected,fallback,candidates,rejected,hint_intervals,hint_block_instances,
            "stage48 announcement guard plans (cumulative; ordinary refresh revalidates)");
    }
}

fn stage48_guard_pieces(pieces: &mut Vec<(usize,usize)>) {
    use std::sync::atomic::Ordering::Relaxed;
    if !crate::heapfeed_audit::on() || !crate::heapfeed_audit::hints_on() { return; }
    let mut narrowed = Vec::with_capacity(pieces.len());
    for &(first,last) in pieces.iter() {
        if last.saturating_sub(first) < (32<<20)/PAGE || last > (1usize<<32)/PAGE {
            narrowed.push((first,last)); continue;
        }
        STAGE48_HINT_GUARDS[4].fetch_add(1,Relaxed);
        let Some(hints) = crate::heapfeed_audit::hint_runs(first,last) else {
            STAGE48_HINT_GUARDS[5].fetch_add(1,Relaxed);
            narrowed.push((first,last)); continue;
        };
        match stage48_narrow_guard(first,last,&hints,|a,b| published(a*PAGE,b*PAGE)) {
            Some(runs) => {
                STAGE48_HINT_GUARDS[0].fetch_add(1,Relaxed);
                STAGE48_HINT_GUARDS[1].fetch_add((last-first) as u64,Relaxed);
                STAGE48_HINT_GUARDS[2].fetch_add(runs.iter().map(|(a,b)|(b-a) as u64).sum(),Relaxed);
                narrowed.extend(runs);
            }
            None => { STAGE48_HINT_GUARDS[3].fetch_add(1,Relaxed); narrowed.push((first,last)); }
        }
    }
    *pieces = narrowed;
}

// Stage49: plan once per unique guarded address interval, directly from the
// existing publication bitmap. Announcements may still schedule work, but
// an omitted hint cannot hide a dirty/unpublished block. This is only an
// ahead pass; ordinary refresh must still revalidate publication.
fn stage49_direct_guard() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("VICTORY_STAGE49_DIRECT_GUARD"))
}
const STAGE49_MAX_RUNS: usize = 128;
fn stage49_uncertain_runs(first: usize, last: usize, mut clean: impl FnMut(usize) -> u64)
    -> Option<Vec<(usize, usize)>> {
    if first >= last { return Some(Vec::new()); }
    let mut out: Vec<(usize, usize)> = Vec::new();
    let mut selected = 0usize;
    for w in first / 64..last.div_ceil(64) {
        let base = w * 64;
        let mut bits = !clean(w) & in_word(base, first, last);
        while bits != 0 {
            let low = bits.trailing_zeros() as usize;
            let end = low + (bits >> low).trailing_ones() as usize;
            bits &= !in_word(base, base + low, base + end);
            selected += end - low;
            if selected > (last-first)/2 { return None; }
            if let Some(tail) = out.last_mut() && tail.1 == base + low {
                tail.1 = base + end;
            } else {
                if out.len() == STAGE49_MAX_RUNS { return None; }
                out.push((base + low, base + end));
            }
        }
    }
    Some(out)
}
static STAGE49_GUARD: [std::sync::atomic::AtomicU64; 7] = [const { std::sync::atomic::AtomicU64::new(0) }; 7];
fn stage49_guard_pieces(pieces: Vec<(usize,usize)>) -> Vec<(usize,usize)> {
    use std::sync::atomic::Ordering::Relaxed;
    // Only after the old eligibility filters. The old pass also merges
    // these ranges before taking Askings and protecting blocks.
    let before = pieces.len();
    let blocks = merged(pieces);
    STAGE49_GUARD[0].fetch_add((before-blocks.len()) as u64, Relaxed);
    let mut out = Vec::with_capacity(blocks.len());
    for (first,last) in blocks {
        if last-first < (4<<20)/PAGE {
            out.push((first,last)); continue;
        }
        STAGE49_GUARD[1].fetch_add(1, Relaxed);
        // Same ordering as published(): read the publication first, then
        // the bits for writes beside the guard and partially opened pages.
        match stage49_uncertain_runs(first,last, |w| PUBLISHED.word(w) & !BESIDE.word(w) & !PARTLY.word(w)) {
            Some(runs) => {
                STAGE49_GUARD[2].fetch_add(1, Relaxed);
                STAGE49_GUARD[3].fetch_add((last-first) as u64, Relaxed);
                STAGE49_GUARD[4].fetch_add(runs.iter().map(|(a,b)|(b-a) as u64).sum(),Relaxed);
                out.extend(runs);
            }
            None => {
                STAGE49_GUARD[5].fetch_add(1,Relaxed);
                out.push((first,last));
            }
        }
    }
    out
}
pub(crate) fn stage49_guard_line() {
    use std::sync::atomic::Ordering::Relaxed;
    let [merged_ranges,candidates,plans,blocks,selected,fallback,duplicate_ranges] = STAGE49_GUARD.each_ref().map(|v|v.load(Relaxed));
    if candidates != 0 || duplicate_ranges != 0 { tracing::info!(merged_ranges,candidates,plans,blocks,selected,fallback,duplicate_ranges,
        "stage49 unique publication guard plans (cumulative; ordinary refresh revalidates)"); }
}

pub(crate) fn guard_ahead(ranges: &[(usize, usize)]) {
    static ASK: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    if !guard_batch() || !light() || *ASK.get_or_init(|| std::env::var_os("VICTORY_GUARD_ASK").is_some_and(|v| v == "1")) {
        return;
    }
    let direct = stage49_direct_guard();
    let mut pieces: Vec<(usize, usize)> = ranges
        .iter()
        .filter(|r| r.0 < r.1 && (direct || !published(r.0, r.1)))
        .map(|&(start, end)| (start / PAGE, end.div_ceil(PAGE)))
        .collect();
    if direct {
        let before=pieces.len();
        pieces.sort_unstable();
        pieces.dedup();
        STAGE49_GUARD[6].fetch_add((before-pieces.len()) as u64,std::sync::atomic::Ordering::Relaxed);
        pieces.retain(|&(a,b)| !published(a*PAGE,b.saturating_mul(PAGE)));
    }
    {
        // What the kernel answered stands in the journal.
        let j = journal();
        pieces.retain(|&(first, last)| !j.ahead_contains(first, last));
    }
    let single_hint = pieces.len() == 1 && {
        if direct { pieces[0].1 - pieces[0].0 >= (4<<20)/PAGE }
        else { crate::heapfeed_audit::hint_runs(pieces[0].0,pieces[0].1).is_some() }
    };
    if pieces.len() < 2 && !single_hint { return; }
    // As [`writes`]: a lazy view is none to Windows yet.
    if soft().is_none() {
        for &(first, last) in &pieces {
            materialize(first * PAGE, (last - first) * PAGE);
        }
    }
    install();
    {
        // View memory by the guards' own notes, as [`guard`] knows it; the rest is left to `writes`.
        let g = guards_timed();
        pieces.retain(|&(first, _)| PROTECTED.any(first, first + 1) || g.protected.contains(first) || g.absent.contains(first));
    }
    if pieces.len() < 2 && !(pieces.len() == 1 && (single_hint || (direct && pieces[0].1-pieces[0].0 >= (4<<20)/PAGE))) { return; }
    let single_before = (pieces.len() == 1).then(|| pieces[0]);
    // Narrow only the speculative guard pass, not the authoritative
    // refresh. A write/remap after this proof clears publication and
    // ordinary writes_into_after will guard it normally.
    if direct { pieces = stage49_guard_pieces(pieces); }
    else { stage48_guard_pieces(&mut pieces); }
    if pieces.is_empty() || single_before.is_some_and(|r| pieces.len() == 1 && pieces[0] == r) { return; }
    let blocks = merged(pieces);
    let _held = Askings::hold_or_all(blocks.clone());
    let mut written = Vec::new();
    let mut g = guards_timed();
    for &(first, last) in &blocks {
        let (back, w) = guard_locked(g, first, last);
        g = back;
        written.extend(w);
    }
    drop(g);
    if !written.is_empty() {
        let mut j = journal_mut();
        let now = next_asking();
        for &(page, parts) in &written {
            j.note(page, parts, now);
        }
        drop(j);
        let blocks: Vec<usize> = written.iter().map(|&(page, _)| page).collect();
        publish(&blocks);
    }
}

/// Whether `[start, end)` is view memory. The title's views lie in
/// placeholders, mapped and unmapped block by block as it streams, so a
/// range can begin in a block that is not mapped right now: the first
/// pages of the range that are there decide. A range with nothing there
/// counts as a view (its blocks are noted absent, and looked at again when
/// the runtime maps them).
///
/// Looking at the first address only took such a range for "not a view":
/// its copy was marked not watched for good and copied whole at every
/// refresh, around its unmapped pages (run 54: 300 such ranges, 570 MB
/// copied a frame for them, 255 copies a frame reading around holes).
/// `VICTORY_GUARD_HOLES=0` looks at the first address only, as before.
fn is_view(start: usize, end: usize) -> bool {
    use windows_sys::Win32::System::Memory::{
        MEM_COMMIT, MEM_MAPPED, MEMORY_BASIC_INFORMATION, VirtualQuery,
    };
    static HOLES: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    let holes = *HOLES.get_or_init(|| std::env::var_os("VICTORY_GUARD_HOLES").is_none_or(|v| v != "0"));
    let mut at = start;
    loop {
        // SAFETY: plain data filled in by the query.
        let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
        // SAFETY: a valid out pointer of the right size.
        let n = unsafe { VirtualQuery(at as *const _, &mut info, size_of_val(&info)) };
        if n == 0 {
            return false;
        }
        if info.Type == MEM_MAPPED {
            return true;
        }
        // Committed memory that is no view (the title's heaps, ours), or
        // the answer as it was before.
        if info.State == MEM_COMMIT || !holes {
            return false;
        }
        // A hole (a placeholder, or free): on to what follows it.
        let next = (info.BaseAddress as usize).saturating_add(info.RegionSize);
        if next <= at || next >= end {
            return true;
        }
        at = next;
    }
}

/// Makes blocks `[from, to)` read-only and notes them guarded and clean;
/// block by block if they span views, leaving out any that fail, and
/// noting those not committed (unmapped) absent. The same physical pages
/// at every other view of them are made read-only too: a write through
/// one of those is this memory written, and only a fault can say so.
/// `VICTORY_VIEW_GUARD=0` leaves the other views as they are, as before.
fn protect(g: &mut Guards, from: usize, to: usize) {
    #[cfg(feature = "diagnostics")]
    crate::faultbook::note(crate::faultbook::What::Taken, from, to, 0);
    protect_here(g, from, to);
    cover(g, from, to);
}

/// Views of one page past which its views are not guarded together.
pub(crate) const MANY_VIEWS: usize = 64;

/// Whether all the views of a guarded page are guarded together
/// (`VICTORY_VIEW_GUARD`).
fn view_guard() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_VIEW_GUARD").is_none_or(|v| v != "0"))
}

/// Diagnostics: blocks guarded together with their other views, blocks
/// opened because another view of theirs was written, and blocks opened
/// because a view of theirs was mapped; since the start.
#[cfg(feature = "diagnostics")]
pub(crate) static ALIASES: [std::sync::atomic::AtomicU64; 3] = [const { std::sync::atomic::AtomicU64::new(0) }; 3];

/// Of the blocks `[from, to)`, which are read-only by our hand where they
/// can be: every other view of their pages is made read-only too. Where one
/// cannot be (the kernel writes through it now, or the runtime is changing
/// it), a write through it would not be seen: that block is not clean, and
/// told as written at every asking, until it can. Whether all are covered.
fn cover(g: &mut Guards, from: usize, to: usize) -> bool {
    let mut all = true;
    for (page, others) in elsewhere(from * BLOCK, (to - from) * BLOCK) {
        let block = page / BLOCK;
        if !g.protected.contains(block) {
            continue; // not there, or not ours to guard
        }
        #[cfg(feature = "diagnostics")]
        ALIASES[0].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        g.alias(block);
        let mut covered = true;
        for other in others {
            covered &= protect_alias(g, other / BLOCK);
        }
        if !covered {
            all = false;
            g.clean.remove(block);
        }
    }
    all
}

/// Makes `block` read-only: another view of a page a copy is about to take
/// through its own, so that a write through this one faults too. It is not
/// noted clean: the copies of title memory at this view have not taken the
/// page ([`guard`] tells such a block as written, then notes it clean).
/// One that is clean stays so: had the page been written since its copies
/// took it, [`open`] would have opened it. Whether it is read-only now.
fn protect_alias(g: &mut Guards, block: usize) -> bool {
    use windows_sys::Win32::System::Memory::{PAGE_READONLY, PAGE_READWRITE, VirtualProtect};
    g.alias(block);
    // (After its `ALIASED` bit: a fault that did not see that one is seen
    // here.) Being opened: writable, whatever the notes say.
    if OPENING.any(block, block + 1) {
        return false;
    }
    // Pages of it opened by write faults ([`open_page`]; after its alias is
    // noted too): writable, whatever the notes say. Of a block guarded no
    // more, what they noted is no longer so.
    if PARTLY.any(block, block + 1) {
        if g.protected.contains(block) {
            return false;
        }
        forget_pages(block);
    }
    if g.protected.contains(block) {
        return true;
    }
    if g.left_alone(block) {
        return false;
    }
    // A view in the runtime's books alone ([`use_soft_views`]): nothing
    // writes through it before a fault makes it a mapping of the host's,
    // which opens it and every other view of its page
    // ([`title_memory_made_real`]). Guarded in the books, with no call to
    // the host, which has a placeholder there and would refuse: then the
    // view guarded with it was never clean and copied again at every asking
    // (run xw-lazy, `VICTORY_LAZY_VIEWS=1`: 2.4 to 3.4 GB of copies a frame,
    // 2 fps).
    if soft_block(block) {
        PROTECTED.set(block);
        g.protected.insert(block);
        SOFT_GUARDS[1].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        return true;
    }
    if g.rests(block, rest()) {
        return false;
    }
    // Ahead of the protection.
    PROTECTED.set(block);
    let mut old = 0;
    #[cfg(feature = "diagnostics")]
    let started = std::time::Instant::now();
    // SAFETY: title view memory; only its protection changes.
    let done = unsafe { VirtualProtect((block * BLOCK) as *const _, BLOCK, PAGE_READONLY, &mut old) } != 0;
    #[cfg(feature = "diagnostics")]
    {
        tally(5, 1);
        tally(8, started.elapsed().as_nanos() as u64);
    }
    if done && matches!(old, PAGE_READWRITE | PAGE_READONLY) {
        g.protected.insert(block);
        #[cfg(feature = "diagnostics")]
        crate::faultbook::note(crate::faultbook::What::Alias, block, 0, 0);
        return true;
    }
    if done {
        // Not for us to guard: as it was.
        // SAFETY: as above.
        unsafe { VirtualProtect((block * BLOCK) as *const _, BLOCK, old, &mut old) };
    }
    PROTECTED.clear(block);
    false
}

/// [`protect`] for one range, without the other views of its pages.
fn protect_here(g: &mut Guards, from: usize, to: usize) {
    use windows_sys::Win32::System::Memory::{PAGE_READONLY, PAGE_READWRITE, VirtualProtect};
    let set = |from: usize, to: usize| {
        let mut old = 0;
        #[cfg(feature = "diagnostics")]
        let started = std::time::Instant::now();
        // SAFETY: title view memory; only its protection changes.
        let mut done = unsafe {
            VirtualProtect(
                (from * BLOCK) as *const _,
                (to - from) * BLOCK,
                PAGE_READONLY,
                &mut old,
            ) != 0
        };
        if done && !matches!(old, PAGE_READWRITE | PAGE_READONLY) {
            // What is there is not for us to guard (code, or memory the
            // title protects itself): as it was.
            // SAFETY: as above.
            unsafe { VirtualProtect((from * BLOCK) as *const _, (to - from) * BLOCK, old, &mut old) };
            done = false;
        }
        #[cfg(feature = "diagnostics")]
        {
            tally(5, (to - from) as u64);
            tally(8, started.elapsed().as_nanos() as u64);
        }
        done
    };
    let note = |g: &mut Guards, from: usize, to: usize| {
        g.protected.insert_all(from..to);
        g.clean.insert_all(from..to);
    };
    // Ahead of the protection (`PROTECTED`).
    (from..to).for_each(|block| PROTECTED.set(block));
    // Views in the runtime's books alone ([`use_soft_views`]) are guarded
    // there: the host has a placeholder at their addresses, would refuse,
    // and the block would count as not there. Nothing writes through one
    // before a fault makes it real, which opens it
    // ([`title_memory_made_real`]).
    let soft = soft_runs(from * BLOCK, (to - from) * BLOCK);
    let in_books = |block: usize| soft.iter().any(|&(at, n)| at <= block * BLOCK && (block + 1) * BLOCK <= at + n);
    if soft.is_empty() && set(from, to) {
        note(g, from, to);
        return;
    }
    let mut uncommitted_until = from;
    for block in from..to {
        if in_books(block) {
            note(g, block, block + 1);
            SOFT_GUARDS[0].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            continue;
        }
        // (Not one question a block of a region that is not there.)
        if block >= uncommitted_until && set(block, block + 1) {
            note(g, block, block + 1);
            continue;
        }
        PROTECTED.clear(block);
        if block >= uncommitted_until {
            uncommitted_until = uncommitted_end(block);
            #[cfg(feature = "diagnostics")]
            tally(9, 1);
        }
        if block < uncommitted_until {
            g.absent.insert(block);
            if known_holes() && placeholder(block) {
                g.held.insert(block);
            }
        }
    }
}

/// The end (exclusive) of the whole uncommitted blocks starting at `block`.
fn uncommitted_end(block: usize) -> usize {
    use windows_sys::Win32::System::Memory::{
        MEM_FREE, MEM_RESERVE, MEMORY_BASIC_INFORMATION, VirtualQuery,
    };
    // SAFETY: plain data filled in by the query.
    let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
    // SAFETY: a valid out pointer of the right size.
    let n = unsafe { VirtualQuery((block * BLOCK) as *const _, &mut info, size_of_val(&info)) };
    if n != 0 && matches!(info.State, MEM_RESERVE | MEM_FREE) {
        (info.BaseAddress as usize).saturating_add(info.RegionSize) / BLOCK
    } else {
        block
    }
}

/// Gives write access back to the guarded blocks of `[start, end)` and
/// notes them written; how many there were. The same physical pages at
/// every other view of them are written by that too (the write that faulted,
/// or is ours, `crate::host::copy_mapped`, goes through one view): they are
/// clean no longer, whether they are opened as well ([`open_one_view`]) or
/// not.
fn open(g: &mut Guards, start: usize, end: usize) -> usize {
    let (first, last) = (start / BLOCK, end.div_ceil(BLOCK));
    if first >= last {
        return 0;
    }
    let mut blocks: Vec<usize> = g.protected.range(first..last).collect();
    let here = blocks.len();
    let aliased: Vec<usize> = g.aliased.range(first..last).collect();
    if !aliased.is_empty() {
        let one = open_one_view();
        for block in aliased {
            g.unalias(block);
            for other in crate::inplace::pages_of(block * BLOCK) {
                let other = other / BLOCK;
                if one {
                    // Before the first can be written.
                    g.clean.remove(other);
                    PUBLISHED.clear(other);
                    continue;
                }
                g.unalias(other);
                if !(first..last).contains(&other) && g.protected.contains(other) {
                    blocks.push(other);
                }
            }
        }
        #[cfg(feature = "diagnostics")]
        ALIASES[1].fetch_add((blocks.len() - here) as u64, std::sync::atomic::Ordering::Relaxed);
    }
    unguard(g, &blocks);
    here
}

/// Gives write access back to `blocks`, guarded ones.
fn unguard(g: &mut Guards, blocks: &[usize]) {
    use windows_sys::Win32::System::Memory::{PAGE_READONLY, PAGE_READWRITE, VirtualProtect};
    #[cfg(feature = "diagnostics")]
    let started = std::time::Instant::now();
    // All of them before the first can be written: a write through one is a
    // write of the others' bytes.
    for &block in blocks {
        g.protected.remove(block);
        g.clean.remove(block);
        PUBLISHED.clear(block);
        // Opened whole: what faults noted of its pages goes.
        forget_pages(block);
    }
    for &block in blocks {
        let mut old = 0;
        // SAFETY: a block we made read-only.
        unsafe {
            if VirtualProtect((block * BLOCK) as *const _, BLOCK, PAGE_READWRITE, &mut old) != 0
                && !matches!(old, PAGE_READONLY | PAGE_READWRITE)
            {
                // Not what we left there: the address is other memory's
                // (code's, say), which keeps its protection.
                VirtualProtect((block * BLOCK) as *const _, BLOCK, old, &mut old);
            }
        }
        PROTECTED.clear(block);
    }
    #[cfg(feature = "diagnostics")]
    if !blocks.is_empty() {
        tally(8, started.elapsed().as_nanos() as u64);
    }
}

/// Before our own write into title memory `[at, at + len)` through the
/// kernel (which does not fault into our handler): opens its guarded blocks.
/// The runtime calls it (as `kernel_will_write`) before the title's kernel
/// reads into its own memory.
pub fn writing(at: usize, len: usize) {
    if crate::final68::enabled(){crate::lifecycle64::invalidate(at,len);}
    // The length is the title's (`fread`'s size times count, saturated).
    let last = at.saturating_add(len).div_ceil(BLOCK);
    if !light() || PROTECTED.any(at / BLOCK, last) {
        let mut g = guards_timed();
        let opened = open(&mut g, at, at.saturating_add(len));
        #[cfg(feature = "diagnostics")]
        {
            tally(6, opened as u64);
            crate::faultbook::note(crate::faultbook::What::Ours, at / BLOCK, last, opened as u64);
        }
        let _ = opened;
    }
    // A placed texture there changes with no descriptor written.
    crate::descriptor::host::remapped(at, len);
}

/// The kernel writes title memory `[at, at + len)` until what this returns
/// is dropped ([`kernel_writing`]).
pub struct KernelWrite(usize, usize, usize, usize);

/// The runtime is about to have the kernel write title memory
/// `[at, at + len)` (a file read): its guarded blocks are opened, as by
/// [`writing`], and no refresh guards them again before what this returns is
/// dropped, at the end of that call. One that did would make the kernel's
/// write fail (the kernel does not fault into our handler): a read cut
/// short, which the title takes for what the file holds.
pub fn kernel_writing(at: usize, len: usize) -> KernelWrite {
    if crate::final68::enabled(){crate::lifecycle64::invalidate(at,len);}
    // The kernel's write does not fault into the handler.
    materialize(at, len);
    let (first, last) = (at / BLOCK, at.saturating_add(len).div_ceil(BLOCK));
    {
        let mut g = guards_timed();
        open(&mut g, at, at.saturating_add(len));
        if len != 0 {
            // Nothing known of them stands while they are left alone.
            let absent: Vec<usize> = g.absent.range(first..last).collect();
            for block in absent {
                g.absent.remove(block);
                if g.held.remove(block) {
                    PUBLISHED.clear(block);
                }
            }
            g.kernel.push((first, last));
        }
    }
    crate::descriptor::host::remapped(at, len);
    KernelWrite(first, if len == 0 { first } else { last },at,len)
}

impl Drop for KernelWrite {
    fn drop(&mut self) {
        if self.0 == self.1 {
            return;
        }
        let mut g = guards();
        if let Some(i) = g.kernel.iter().position(|&r| r == (self.0, self.1)) {
            g.kernel.swap_remove(i);
        }
        drop(g);
        if crate::final68::enabled(){crate::lifecycle64::invalidate(self.2,self.3);}
        crate::heapfeed::written(self.2,self.3);
    }
}

/// What `VICTORY_PAGE_WRITES` asks to be done with a write the guards do
/// not see once its bytes are there ([`title_memory_written`]), as bits:
/// 1, the guarded blocks under it are opened and count as written (host
/// copies of buffers and textures read through tables take them again);
/// 2, the placed textures picked by index that lie under it are due again;
/// 4, both also for reads to plain addresses when they have finished.
/// Unset or `guards`: bit 1 alone. `0`: nothing, counted only (the default
/// until run 199). `1`: bits 1 and 2. `slots`: bit 2 alone. `all`:
/// everything.
/// (Bit 1 by default: in every run 10,000 to 50,000 guarded blocks of host
/// copies lay under such writes and kept the bytes from before; runs 197
/// and 198 opened them, 9,766 and 10,796 blocks, with nothing worse for
/// it. Bit 2 makes texture slots due and is the one that flooded the
/// queue in an earlier form: still asked for by name.)
pub(crate) fn page_writes() -> u8 {
    static MODE: std::sync::OnceLock<u8> = std::sync::OnceLock::new();
    *MODE.get_or_init(|| match std::env::var("VICTORY_PAGE_WRITES").as_deref().map(str::trim) {
        Ok("0") => 0,
        Ok("1") => 3,
        Ok("slots") => 2,
        Ok("all") => 7,
        _ => 1,
    })
}

/// Since the start: writes into physical pages through the runtime's own
/// views that landed at addresses the title has mapped (one for each run
/// of addresses); their bytes; guarded blocks that lay under them (host
/// copies that would otherwise keep the bytes from before); reads to
/// plain addresses that finished.
pub(crate) static WRITTEN: [std::sync::atomic::AtomicU64; 4] = [const { std::sync::atomic::AtomicU64::new(0) }; 4];

/// The bytes of a write the guards do not see are there: title memory
/// `[at, at + len)`. `pages`: DirectStorage wrote them into physical pages
/// through a view of the runtime's own, and this is an address where the
/// title has those pages mapped (no title address faulted, nothing was
/// mapped or unmapped; the shortcut this file's header names). Otherwise a
/// read to a plain address has finished, of which [`writing`] was told
/// before it began.
///
/// Upstream's c75fdba does the same for its trackers (its `Writing` marks
/// the pages once more when dropped; page destinations are reported at
/// each address showing them). Here it is counted always and acted on as
/// [`page_writes`] says. Called without the runtime's page-table lock;
/// takes the guards' lock, then, alone, the lock of the ranges kept for
/// the texture pass.
pub fn title_memory_written(at: usize, len: usize, pages: bool) {
    crate::lifecycle64::invalidate(at,len);
    crate::heapfeed::written(at,len);
    use std::sync::atomic::Ordering::Relaxed;
    if len == 0 {
        return;
    }
    let mode = page_writes();
    let end = at.saturating_add(len);
    if pages {
        WRITTEN[0].fetch_add(1, Relaxed);
        WRITTEN[1].fetch_add(len as u64, Relaxed);
    } else {
        WRITTEN[3].fetch_add(1, Relaxed);
        if mode & 4 == 0 {
            return;
        }
    }
    // No block of the range read-only by our hand: nothing to count or open,
    // and the guards' lock is not taken ([`lock_trim`]).
    if !(lock_trim() && !PROTECTED.any(at / BLOCK, end.div_ceil(BLOCK))) {
        let mut g = guards();
        let guarded = g.protected.range(at / BLOCK..end.div_ceil(BLOCK)).count() as u64;
        if pages {
            WRITTEN[2].fetch_add(guarded, Relaxed);
        }
        if mode & 1 != 0 && guarded != 0 {
            open(&mut g, at, end);
        }
    }
    // A placed texture there changed with no descriptor written.
    crate::descriptor::host::page_written(at, len);
}

/// The title changes the CPU protection of `[at, at + len)` itself (its own
/// `VirtualProtect`, seen with `VICTORY_SOFT_VIEWS`): `change` makes that
/// change. Blocks there that are read-only by our hand are opened and
/// forgotten as clean first, and the change is made under the guards' lock,
/// so no asking guards one of them again between the two: a protection the
/// title set is never taken for ours, and the next asking checks them again.
/// Before, such a change went to the host with nothing told: a block the
/// title made writable stayed clean in the books, and its writes were never
/// copied. Calls that opened blocks are counted and said at powers of two.
pub fn title_memory_protecting<R>(at: usize, len: usize, change: impl FnOnce() -> R) -> R {
    use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
    static OPENED: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
    if len == 0 {
        return change();
    }
    let end = at.saturating_add(len);
    let mut g = guards();
    let blocks: Vec<usize> = g.protected.range(at / BLOCK..end.div_ceil(BLOCK)).collect();
    if !blocks.is_empty() {
        unguard(&mut g, &blocks);
        let calls = OPENED[0].fetch_add(1, Relaxed) + 1;
        let opened = OPENED[1].fetch_add(blocks.len() as u64, Relaxed) + blocks.len() as u64;
        if calls.is_power_of_two() {
            tracing::info!(calls, blocks = opened, "the title changed the protection of memory the write watch guarded: those blocks are checked again");
        }
    }
    let answer = change();
    drop(g);
    answer
}

/// Whether [`title_memory_written`] leaves the guards' lock alone for a range
/// with no block set in [`PROTECTED`] (`VICTORY_LOCK_TRIM`, on; `=0` takes
/// it every time, as before). DirectStorage's workers call it for every
/// request they write, and each took the lock the faults and the refreshes
/// wait on, mostly to find nothing guarded there.
///
/// The same answer either way: every block in the guards' `protected` set
/// has its bit in [`PROTECTED`] (the bit is set ahead of the set, in
/// [`protect_here`] and [`cover`], and cleared with or after it where a
/// block is opened), so a range with no bit holds no guarded block, and
/// with none nothing is counted or opened. A block being guarded at the
/// same moment is guarded with its bytes as they are then: the refresh
/// that follows a guard copies what it reports, as when this call passes
/// between that guard's taking of the lock. The test
/// every_guarded_block_has_its_protected_bit pins the subset. After
/// procotos-art's RFC #413 patch 09 (MIT-0).
fn lock_trim() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_LOCK_TRIM").is_none_or(|v| v != "0"))
}

/// The runtime mapped a view of the physical bytes `[offset, offset + len)`
/// of `section` (`crate::inplace::title_memory_view`): the view is
/// writable, so the same bytes guarded at another view must be checked
/// again - and are, the pages noted written, which also has the next check
/// guard the new view ([`cover`]).
pub(crate) fn views_mapped(section: usize, offset: u64, len: usize) {
    if !view_guard() {
        return;
    }
    let ranges = crate::inplace::views_of_section(section, offset, len);
    // (A block is noted in `PROTECTED` ahead of the look at its page's views
    // that did not find this one yet.)
    if !ranges.iter().any(|&(at, n)| PROTECTED.any(at / BLOCK, (at + n).div_ceil(BLOCK))) {
        return;
    }
    // All of them, once one is guarded: another may have been made clean
    // since that look, relying on those that are opened here. And all
    // together: none may be writable while another is clean (who asks about
    // that one by its bits takes no lock).
    let mut g = guards();
    let blocks: Vec<usize> =
        ranges.iter().flat_map(|&(at, n)| g.protected.range(at / BLOCK..(at + n).div_ceil(BLOCK)).collect::<Vec<_>>()).collect();
    #[cfg(feature = "diagnostics")]
    ALIASES[2].fetch_add(blocks.len() as u64, std::sync::atomic::Ordering::Relaxed);
    unguard(&mut g, &blocks);
}

/// The runtime is about to unmap a view of which it maps a part again at
/// once ([`title_memory_unmapping`] of all of it comes next): the title's
/// threads may write through that part before we are told of it
/// ([`views_mapped`]). What is guarded of its pages at other views is opened,
/// and not guarded again before the change is done ([`Remapping`]).
pub fn title_memory_splitting(at: usize, len: usize) {
    let others: Vec<usize> = elsewhere(at, len).into_iter().flat_map(|(_, others)| others).collect();
    if others.is_empty() {
        return;
    }
    let mut g = guards();
    // (The view itself too: the part that stays is read-only until then. And
    // all of them told as written before the first is writable.)
    for &other in &others {
        g.clean.remove(other / BLOCK);
        PUBLISHED.clear(other / BLOCK);
    }
    open(&mut g, at, at.saturating_add(len));
    for other in others {
        open(&mut g, other, other + BLOCK);
        if CHANGING.get().0 {
            CHANGING.set((true, true));
            g.changing.push((other / BLOCK, other / BLOCK + 1));
        }
    }
}

/// Held shared by a read of title memory in place, and alone by the runtime
/// while it changes what title memory shows.
///
/// The runtime does not change a mapping in one step. To unmap one page of
/// a view it unmaps the whole view and maps what stays again
/// (`xmem.rs` `unmap`), and a view it maps is a reservation until the next
/// call commits it (`map`, then `commit`). For that moment pages the title
/// never gave up are "reserved, never committed", and a thread reading
/// them in place takes an access violation: run 71 in `Layout::detile`,
/// run 74 in the hash before it, both under `Staging::refresh_now`, which
/// had asked whether the texture was all mapped and been told yes. Asking
/// cannot help; not changing the mapping while such a read is under way
/// does.
static MAPPING: std::sync::RwLock<()> = std::sync::RwLock::new(());

mod mapping_gate;
static FAIR_MAPPING: mapping_gate::Gate = mapping_gate::Gate::new();

// Choose one gate for the entire process. Never change this with VICTORY_AB:
// a reader and a mapper using different gates would not exclude each other.
fn stage31_fair_mapping() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_STAGE31_FAIR_MAPPING").is_some_and(|v| v == "1"))
}

#[allow(dead_code)] // the variants hold the exclusion until their RAII drop
// Keep the native path exactly as before when the experiment is off.
enum MappingWrite {
    Native(std::sync::RwLockWriteGuard<'static, ()>),
    Fair(mapping_gate::Guard<'static>),
}

#[allow(dead_code)]
enum MappingRead {
    Native(std::sync::RwLockReadGuard<'static, ()>),
    Fair(mapping_gate::Guard<'static>),
}

/// What the runtime holds while it changes what title memory shows
/// ([`title_memory_remapping`]).
pub struct Remapping(#[allow(dead_code)] MappingWrite);

impl Drop for Remapping {
    fn drop(&mut self) {
        // The change is done: what is there now may be guarded.
        if CHANGING.replace((false, false)).1 {
            guards().changing.clear();
        }
        CHANGES.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    }
}

/// How often the runtime began or ended a change of what title memory
/// shows: odd while one is under way.
static CHANGES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

thread_local! {
    /// This thread holds [`Remapping`]; and put blocks in
    /// [`Guards::changing`].
    static CHANGING: std::cell::Cell<(bool, bool)> = const { std::cell::Cell::new((false, false)) };
}

/// For [`again_after_change`]: to be asked before what may fail.
pub(crate) fn changes() -> u64 {
    CHANGES.load(std::sync::atomic::Ordering::SeqCst)
}

/// `f` failed to read or write title memory, at some time since [`changes`]
/// said `since`. If the runtime changed a mapping in that time, the pages
/// may have been away for that moment only ([`MAPPING`]): again, when the
/// change is done. Whether `f` did it.
pub(crate) fn again_after_change(since: u64, mut f: impl FnMut() -> bool) -> bool {
    let mut since = since;
    for _ in 0..4 {
        let now = change_done();
        if now == since {
            return false;
        }
        since = now;
        if f() {
            return true;
        }
    }
    false
}

/// Returns when the change of a mapping that is under way, if one is, is
/// over (or has been going on for 2 ms): pages it took away for its moment
/// are back. Another may have begun.
pub(crate) fn change_over() {
    let now = changes();
    if now.is_multiple_of(2) {
        return;
    }
    let started = std::time::Instant::now();
    while changes() == now && started.elapsed().as_millis() < 2 {
        for _ in 0..50 {
            std::hint::spin_loop();
        }
    }
}

/// [`changes`], when no change is under way (or one has been for a second).
fn change_done() -> u64 {
    let mut tries = 0;
    let mut started = None;
    loop {
        let now = changes();
        if now.is_multiple_of(2) {
            return now;
        }
        tries += 1;
        if tries < 100 {
            std::hint::spin_loop();
            continue;
        }
        if started.get_or_insert_with(std::time::Instant::now).elapsed().as_secs() >= 1 {
            return now;
        }
        // SAFETY: gives the processor to another thread.
        unsafe { windows_sys::Win32::System::Threading::Sleep(u32::from(tries > 200)) };
    }
}

/// Faults of title threads that met a change of mapping and went on after
/// it ([`came_back`]).
static MET: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// A title thread's access to `at` (`write`: a write) faulted. Whether it
/// can be made now: if a change of mapping is under way, after it.
///
/// The console changes one page's mapping and no other's. Here the rest of
/// a view is unmapped and mapped again ([`MAPPING`]), and a title thread that
/// uses a page of it just then, which the title never gave up, faulted
/// ("reserved, never committed", or read-only for the moment between our
/// forgetting a guarded block and its unmapping). It waits here instead.
/// Memory that is not there with no change under way is not waited for.
fn came_back(at: usize, write: bool) -> bool {
    let there = || {
        if !write {
            return readable_view(at);
        }
        // (A refresh may have guarded the page that came back.)
        open(&mut guards(), at, at + 1) != 0 || writable(at)
    };
    let before = changes();
    if there() || again_after_change(before, there) {
        MET.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        return true;
    }
    false
}

/// Whether `at` is in a committed page of a view that can be read.
fn readable_view(at: usize) -> bool {
    use windows_sys::Win32::System::Memory::{
        MEM_COMMIT, MEM_MAPPED, MEMORY_BASIC_INFORMATION, PAGE_READONLY, PAGE_READWRITE, VirtualQuery,
    };
    // SAFETY: plain data filled in by the query.
    let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
    // SAFETY: a valid out pointer of the right size.
    let n = unsafe { VirtualQuery(at as *const _, &mut info, size_of_val(&info)) };
    n != 0
        && info.State == MEM_COMMIT
        && info.Type == MEM_MAPPED
        && matches!(info.Protect, PAGE_READONLY | PAGE_READWRITE)
}

/// Title memory that could not be written with what was to go there (what a
/// shader wrote, a title's copy): counted, and said at the 1st, 2nd, 4th, 8th
/// and so on. A page the title unmapped loses nothing by it; a page that is
/// there does.
pub(crate) fn lost(what: &'static str, at: usize, len: usize) {
    static LOST: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = LOST.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
    if n.is_power_of_two() {
        let there = writable(at);
        tracing::warn!(n, what, at = format_args!("{at:#x}"), len, there, "title memory not written");
    }
}


/// The runtime is about to map, unmap or move physical pages of title
/// memory: until what it returns is dropped, no read of title memory in
/// place is under way and none begins ([`title_memory_reading`]). Taken
/// around the whole change, the unmapping and the mapping again.
pub fn title_memory_remapping() -> Remapping {
    // For the title's own threads ([`came_back`]).
    install();
    let met = MET.load(std::sync::atomic::Ordering::Relaxed);
    if met != 0 {
        static SAID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        if met >= 2 * SAID.load(std::sync::atomic::Ordering::Relaxed) {
            SAID.store(met, std::sync::atomic::Ordering::Relaxed);
            tracing::info!(met, "accesses of title threads that waited for a change of mapping");
        }
    }
    let changing = if stage31_fair_mapping() {
        MappingWrite::Fair(FAIR_MAPPING.write())
    } else {
        MappingWrite::Native(MAPPING.write().unwrap_or_else(|e| e.into_inner()))
    };
    CHANGES.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    CHANGING.set((true, false));
    Remapping(changing)
}

/// What a read of title memory in place holds ([`title_memory_reading`]).
pub struct Reading(#[allow(dead_code)] MappingRead);

/// For reading title memory in place: until what it returns is dropped,
/// the runtime changes no mapping, so memory found mapped stays mapped.
/// Not to be taken twice by one thread, nor held across anything that
/// maps title memory.
pub fn title_memory_reading() -> Reading {
    if stage31_fair_mapping() {
        Reading(MappingRead::Fair(FAIR_MAPPING.read()))
    } else {
        Reading(MappingRead::Native(MAPPING.read().unwrap_or_else(|e| e.into_inner())))
    }
}

/// [`title_memory_reading`] if it can be had at once: `None` while the
/// runtime changes a mapping (or waits to), for a caller that has another
/// way to read and would rather not wait.
pub fn title_memory_reading_now() -> Option<Reading> {
    if stage31_fair_mapping() {
        return FAIR_MAPPING.try_read().map(|guard| Reading(MappingRead::Fair(guard)));
    }
    match MAPPING.try_read() {
        Ok(guard) => Some(Reading(MappingRead::Native(guard))),
        Err(std::sync::TryLockError::Poisoned(e)) => Some(Reading(MappingRead::Native(e.into_inner()))),
        Err(std::sync::TryLockError::WouldBlock) => None,
    }
}

/// The runtime mapped title memory `[at, at + len)`: what it shows is new,
/// so it is no longer guarded (nor known unmapped), and read-write.
///
/// The view is there before we are told of it, and a copy's refresh on
/// another thread may have guarded its blocks in between (it finds blocks
/// it knew absent committed, and holds [`GUARDS`], which we wait for).
/// Forgetting such a block and leaving it read-only would make the title's
/// next write to it an access violation nobody takes (`on_write` finds it
/// neither guarded nor writable) and a kernel read into it fail, so the
/// write access is given back.
/// Runs `f`, which changes many mappings of title memory on this thread: the
/// texture pass's notes of them are recorded at its end, at once
/// (`VICTORY_MAP_ONCE`, `crate::descriptor::host::remapped_gathered`).
pub fn title_memory_notes_gathered<R>(f: impl FnOnce() -> R) -> R {
    crate::descriptor::host::remapped_gathered(f)
}

pub fn title_memory_remapped(at: usize, len: usize) {
    if crate::final68::enabled(){crate::lifecycle64::invalidate(at,len);}
    crate::wc65::cpu_access(at,len);
    crate::texback::remapped(at, len);
    // (`VICTORY_STREAM_BOUND`: a texture whose memory was mapped anew ends no stream.)
    crate::texture::live_freed(at, len);
    open(&mut title_memory_changed(at, len), at, at.saturating_add(len));
}

/// The runtime is about to unmap title memory `[at, at + len)`: it is
/// nothing of ours any more. Its protection goes with it. Until the change
/// is done ([`Remapping`]) no refresh guards what is there: one that did
/// before the unmapping would leave the address guarded, clean and known by
/// its bits ([`PUBLISHED`]) with no view behind it.
pub fn title_memory_unmapping(at: usize, len: usize) {
    if crate::final68::enabled(){crate::lifecycle64::invalidate(at,len);}
    crate::wc65::cpu_access(at,len);
    crate::texback::remapped(at, len);
    crate::texture::live_freed(at, len);
    let mut g = title_memory_changed(at, len);
    if CHANGING.get().0 && len != 0 {
        CHANGING.set((true, true));
        let (first, last) = (at / BLOCK, at.saturating_add(len).div_ceil(BLOCK));
        match g.changing.last_mut() {
            Some(before) if before.1 == first => before.1 = last,
            _ => g.changing.push((first, last)),
        }
    }
    let blocks: Vec<usize> = g.protected.range(at / BLOCK..at.saturating_add(len).div_ceil(BLOCK)).collect();
    for block in blocks {
        g.protected.remove(block);
        g.clean.remove(block);
        PUBLISHED.clear(block);
        PROTECTED.clear(block);
        forget_pages(block);
    }
}

/// The title is about to free or decommit memory of its own,
/// `[at, at + len)`, or with no length the whole allocation at `at`: what
/// was noted of its blocks (guarded, clean, absent) would be taken for true
/// of the next memory at the address.
pub fn title_memory_freed(at: usize, len: usize) {
    if crate::final68::enabled(){
        let n=if len==0{allocation_end(at,at).saturating_sub(at)}else{len};
        crate::lifecycle64::invalidate(at,n);
    }
    crate::wc65::cpu_access(at,if len==0{crate::lifecycle64::whole_wc_len(at)}else{len});
    crate::shadow::write_combined_freed(at, len);
    // (`VICTORY_STREAM_BOUND`: textures whose memory went end no stream; a
    // whole allocation, no length, to the end found before it goes.)
    if crate::shadow::stream_bound() {
        let n = if len != 0 { len } else { allocation_end(at, at).saturating_sub(at) };
        crate::texture::live_freed(at, n);
    }
    // (With no length, the allocation's end found before it goes: read-only
    // intervals of neighbouring allocations were merged when noted.)
    let whole = len == 0 && crate::shadow::gpu_readonly_noted();
    crate::shadow::gpu_readonly_freed(at, if whole { allocation_end(at, at) - at } else { len });
    let mut g = guards();
    let first = at / BLOCK;
    let noted = [g.protected.range(first..).next(), g.absent.range(first..).next(), g.foreign.range(first..).next().copied()];
    let Some(noted) = noted.into_iter().flatten().min() else {
        return;
    };
    let end = if len != 0 {
        at.saturating_add(len).div_ceil(BLOCK)
    } else {
        allocation_end(at, noted * BLOCK).div_ceil(BLOCK)
    };
    if noted >= end {
        return;
    }
    let absent: Vec<usize> = g.absent.range(first..end).collect();
    for block in absent {
        g.absent.remove(block);
        if g.held.remove(block) {
            PUBLISHED.clear(block);
        }
    }
    let foreign: Vec<usize> = g.foreign.range(first..end).copied().collect();
    for block in foreign {
        g.foreign.remove(&block);
    }
    // (Memory that is still a view is not freed by that call, which fails:
    // it must not stay read-only.)
    open(&mut g, at, end * BLOCK);
}

/// Whether title memory the title decommits or releases is noted written
/// when the call has succeeded (`VICTORY_DECOMMIT_NOTED=1`; off unless set).
///
/// Its pages read as zeros from then on, and again after a commit, with no
/// write-watch bit set: Windows sets none for a decommit or a fresh commit.
/// A host copy of write-watched memory there kept the bytes from before, and
/// every look said "nothing new" over them until the title wrote there. Noted
/// written as the layer's own writes are, the next refresh of each copy takes
/// the zeros, or what the title wrote since. After victory-tapin 3dba942c
/// (always on there) and MiniVI de028c03.
fn decommit_noted() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_DECOMMIT_NOTED").is_some_and(|v| v == "1"))
}

/// What the title's free call of `[at, at + len)` takes, or with no length
/// the whole allocation at `at`: asked before the call (a released
/// allocation cannot be asked about after). Windows rounds a decommit to
/// all intersected kernel pages, including bytes before an unaligned start.
pub fn title_memory_freeing_span(at: usize, len: usize) -> Option<(usize, usize)> {
    if !decommit_noted() && !crate::texback::tracking() {
        return None;
    }
    let end = if len != 0 { at.checked_add(len)?.checked_next_multiple_of(KERNEL_PAGE)? } else { allocation_end(at, at) };
    (end > at).then_some((at / KERNEL_PAGE * KERNEL_PAGE, end))
}

/// Exclude publication from the kernel call through invalidation. A failed
/// free preserves the recorded lifetime; journaling can run outside the gate.
pub fn free_guest_pages(at: usize, len: usize, free: impl FnOnce() -> i32) -> i32 {
    title_memory_freed(at, len);
    let (result, span) = {
        let _mapping = title_memory_remapping();
        let span = title_memory_freeing_span(at, len);
        let result = free();
        if let Some((lo, hi)) = span.filter(|_| result != 0) {
            crate::texback::remapped(lo, hi - lo);
        }
        (result, span)
    };
    if let Some((lo, hi)) = span.filter(|_| result != 0) { title_memory_decommitted(lo, hi); }
    result
}

/// The title decommitted or released `[at, end)` (the call succeeded): its
/// pages are noted written ([`decommit_noted`]).
pub fn title_memory_decommitted(at: usize, end: usize) {
    use std::sync::atomic::Ordering::Relaxed;
    if !decommit_noted() || end <= at {
        return;
    }
    let (first, last) = (at / PAGE, end.div_ceil(PAGE));
    // Past a few thousand pages (a release of a big reservation): only the
    // pages host copies cover, so the journal's lock is held for little.
    const MOST: usize = 1 << 12;
    let ranges: Vec<(usize, usize)> = if last - first <= MOST {
        vec![(first, last)]
    } else {
        crate::shadow::spans()
            .into_iter()
            .map(|(start, bytes, _)| (start as usize, (start + bytes) as usize))
            .filter(|&(a, b)| a < end && at < b)
            .map(|(a, b)| (a.max(at) / PAGE, b.min(end).div_ceil(PAGE)))
            .collect()
    };
    let mut noted = 0u64;
    {
        let mut j = journal_mut();
        if !j.kept {
            // No asking stands: its journal is not read now, and the kernel sets no bit for a
            // decommit. Kept for the next asking, which notes them written ([`ask_once`]).
            // Before, such a notice was lost, and so were the zeros.
            let mut pending = DECOMMIT_PENDING.lock().unwrap_or_else(|e| e.into_inner());
            if pending.len() < 1 << 14 {
                pending.extend(ranges);
            }
            DECOMMITTED[2].fetch_add(1, Relaxed);
            return;
        }
        let now = next_asking();
        // (As in `wrote`: what is copied from now on counts as copied after
        // this.)
        j.ahead_asked = j.ahead_asked.max(now);
        for (a, b) in ranges {
            for page in a..b {
                j.note(page, WHOLE, now);
                noted += 1;
            }
        }
    }
    let calls = DECOMMITTED[0].fetch_add(1, Relaxed) + 1;
    let pages = DECOMMITTED[1].fetch_add(noted, Relaxed) + noted;
    if calls <= 16 || calls.is_power_of_two() {
        tracing::info!(
            calls,
            pages,
            at = format_args!("{at:#x}"),
            bytes = end - at,
            "title memory decommitted or released: its pages noted written, so host copies take the zeros (VICTORY_DECOMMIT_NOTED)"
        );
    }
}

/// Since the start: [`title_memory_decommitted`] calls, the 64 KiB pages
/// they noted written, and calls kept for the next asking.
pub(crate) static DECOMMITTED: [std::sync::atomic::AtomicU64; 3] = [const { std::sync::atomic::AtomicU64::new(0) }; 3];

/// Page ranges `[first, last)` decommitted while no asking stood
/// ([`title_memory_decommitted`]): the next asking notes them written. At
/// most 16,384 ranges; past that they are not kept (as before).
static DECOMMIT_PENDING: Mutex<Vec<(usize, usize)>> = Mutex::new(Vec::new());

/// The end of the allocation at `at`, if `inside` lies in it; else `at`.
fn allocation_end(at: usize, inside: usize) -> usize {
    use windows_sys::Win32::System::Memory::{MEMORY_BASIC_INFORMATION, VirtualQuery};
    let ask = |address: usize| {
        // SAFETY: plain data filled in by the query.
        let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
        // SAFETY: a valid out pointer of the right size.
        let n = unsafe { VirtualQuery(address as *const _, &mut info, size_of_val(&info)) };
        (n != 0 && info.AllocationBase as usize == at)
            .then(|| (info.BaseAddress as usize).saturating_add(info.RegionSize))
    };
    let mut end = at;
    let mut next = ask(inside.max(at));
    while let Some(to) = next {
        end = to;
        next = ask(to);
    }
    end
}

/// Tells what keeps track of what title memory shows; the guards, with no
/// block of the range known unmapped.
fn title_memory_changed(at: usize, len: usize) -> std::sync::MutexGuard<'static, Guards> {
    // A placed texture there arrives, goes or changes with no descriptor
    // written.
    crate::descriptor::host::remapped(at, len);
    // The views the runtime told us of there are no longer what it shows.
    crate::inplace::views_gone(at, len);
    // And nothing stays in place over it.
    crate::inplace::title_memory_freeing(at, len);
    let mut g = guards();
    let range = at / BLOCK..at.saturating_add(len).div_ceil(BLOCK);
    // Nothing of the range is known any more: told as written at the next
    // asking anyway. (A bit left would keep a hole mapped there from being
    // known by its bits.)
    BESIDE.clear_all(range.start, range.end);
    let absent: Vec<usize> = g.absent.range(range.clone()).collect();
    for block in absent {
        g.absent.remove(block);
        if g.held.remove(block) {
            PUBLISHED.clear(block);
        }
    }
    let foreign: Vec<usize> = g.foreign.range(range.clone()).copied().collect();
    for block in foreign {
        g.foreign.remove(&block);
    }
    let aliased: Vec<usize> = g.aliased.range(range.clone()).collect();
    for block in aliased {
        g.unalias(block);
    }
    // What the title wrote again and again there was another page ([`hot`]).
    if hot().is_some() || cfg!(test) {
        static INDEXED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        g.forget_hot_in(range, *INDEXED.get_or_init(|| crate::switch::on("VICTORY_STAGE40_HOT_RANGE")));
    }
    g
}

/// The runtime's way to make title memory it mapped only in its books
/// real (`xmem`, `VICTORY_LAZY_VIEWS=1`): `(address, bytes)` makes every
/// such view that overlaps the range a mapping of the host's, and says
/// whether there was one (and all of them could be made).
static LAZY_VIEWS: std::sync::OnceLock<fn(usize, usize) -> bool> = std::sync::OnceLock::new();

/// The runtime maps title memory lazily: views it tells of (as mapped, by
/// [`title_memory_remapped`] and `title_memory_view`) may be no mapping of
/// the host's until something touches them. `materialize` makes them one.
pub fn use_lazy_views(materialize: fn(usize, usize) -> bool) {
    let _ = LAZY_VIEWS.set(materialize);
}

/// Makes title memory `[at, at + len)` that the runtime mapped lazily a
/// mapping of the host's ([`use_lazy_views`]); whether any of it was lazy.
/// Called before every touch of title memory the fault handler below does
/// not see: reads and writes through the kernel, protection changes, and
/// questions to Windows about the pages. (A fault in title memory, the
/// title's or ours, comes to [`install`]'s handler, which asks first.)
pub(crate) fn materialize(at: usize, len: usize) -> bool {
    match soft() {
        Some(soft) => (soft.materialize)(at, len.max(1)),
        None => LAZY_VIEWS.get().is_some_and(|f| f(at, len.max(1))),
    }
}

/// What the runtime gives for the views it keeps in its books alone
/// (`xmem`, `VICTORY_SOFT_VIEWS`): title memory it tells of as mapped
/// ([`title_memory_remapped`], `title_memory_view`) where the host has a
/// placeholder and no view, until the title's CPU touches it.
///
/// With these the GPU side leaves such a view as it is where it can: it
/// reads its bytes from the pages ([`SoftViews::read`], `crate::host`'s
/// reads; a texture all or partly in such views is read through a copy),
/// takes it for committed (`crate::texture::committed`) and guards it in
/// the books ([`protect_here`], [`protect_alias`]: no protection change, no
/// question to the host). Whatever else touches one makes it a mapping of
/// the host's first: a fault, the title's or ours (the handler below), and
/// what that handler does not see ([`materialize`]: our writes through the
/// kernel, the kernel's writes the runtime announces).
pub struct SoftViews {
    /// `(address, bytes)`: makes every such view that overlaps the range a
    /// mapping of the host's; whether there was one and all could be made.
    pub materialize: fn(usize, usize) -> bool,
    /// The same for an access that faulted: `(address, the code's address)`.
    pub fault: fn(usize, usize) -> bool,
    /// `(address, to, bytes)`: if such a view holds `address`, copies its
    /// bytes from there on to `to`, to the view's end at most, and says
    /// `(true, bytes copied)`; else `(false, n)`: the next `n` bytes (up to
    /// `bytes`) are in no such view, and are read as other memory is.
    pub read: fn(usize, *mut u8, usize) -> (bool, usize),
    /// `(address, bytes)`: the parts of the range such views show, in
    /// order, those that touch as one: `(address, bytes)`.
    pub runs: fn(usize, usize) -> Vec<(usize, usize)>,
}

static SOFT_VIEWS: std::sync::OnceLock<SoftViews> = std::sync::OnceLock::new();

/// The runtime keeps views in its books alone ([`SoftViews`]).
pub fn use_soft_views(hooks: SoftViews) {
    let _ = SOFT_VIEWS.set(hooks);
}

pub(crate) fn soft() -> Option<&'static SoftViews> {
    SOFT_VIEWS.get()
}

/// The parts of `[at, at + len)` that views in the runtime's books alone
/// show ([`SoftViews::runs`]); none without such views.
pub(crate) fn soft_runs(at: usize, len: usize) -> Vec<(usize, usize)> {
    match soft() {
        Some(soft) if len != 0 => (soft.runs)(at, len),
        _ => Vec::new(),
    }
}

/// Whether a view in the runtime's books alone shows all of `block`.
fn soft_block(block: usize) -> bool {
    soft_runs(block * BLOCK, BLOCK) == [(block * BLOCK, BLOCK)]
}

/// Since the start: blocks of views in the runtime's books alone guarded
/// there ([`protect_here`]), and such blocks guarded there as another view
/// of a page that is guarded ([`protect_alias`]).
static SOFT_GUARDS: [std::sync::atomic::AtomicU64; 2] = [const { std::sync::atomic::AtomicU64::new(0) }; 2];

/// [`SOFT_GUARDS`], for the runtime's line about its views.
pub fn soft_view_guards() -> [u64; 2] {
    [0, 1].map(|i| SOFT_GUARDS[i].load(std::sync::atomic::Ordering::Relaxed))
}

/// The runtime made a view it had in its books alone a mapping of the
/// host's, read-write, at `[at, at + len)` ([`SoftViews`]): from now on the
/// title writes through it without a fault. What was guarded of it in the
/// books is opened, and with it every other view of its pages
/// ([`open`]): all of them count as written at the next asking. Called when
/// the view is there (as [`title_memory_remapped`] is), with the runtime's
/// lock on its views held.
pub fn title_memory_made_real(at: usize, len: usize) {
    if len == 0 {
        return;
    }
    let mut g = guards();
    open(&mut g, at, at.saturating_add(len));
}

/// Registers the handler that takes writes to guarded blocks, once, ahead
/// of the crash reporter's.
pub(crate) fn install() {
    use windows_sys::Win32::Foundation::{EXCEPTION_ACCESS_VIOLATION, NTSTATUS};
    use windows_sys::Win32::System::Diagnostics::Debug::{
        AddVectoredExceptionHandler, EXCEPTION_CONTINUE_EXECUTION, EXCEPTION_CONTINUE_SEARCH,
        EXCEPTION_POINTERS,
    };
    unsafe extern "system" fn on_write(info: *mut EXCEPTION_POINTERS) -> i32 {
        let _fault = crate::timeline::span("a fault looked at");
        // SAFETY: the system passes the exception being dispatched.
        let r = unsafe { &*(*info).ExceptionRecord };
        const READ: usize = 0;
        const WRITE: usize = 1;
        // A fault of our own copies (`crate::safecopy`): whatever it is, if
        // it is not a block we guard, the copy fails and goes on from there.
        let ours = crate::safecopy::failing_exit(r.ExceptionAddress as usize);
        // SAFETY: as above.
        let context = unsafe { (*info).ContextRecord };
        let fail = move |exit: usize| {
            // SAFETY: the context the system passes, to go on from.
            unsafe { (*context).Rip = exit as u64 };
            EXCEPTION_CONTINUE_EXECUTION
        };
        // Memory the runtime mapped lazily: mapped now, and the access is
        // made again (any access, the title's or ours).
        if r.ExceptionCode == EXCEPTION_ACCESS_VIOLATION as NTSTATUS
            && r.NumberParameters >= 2
            && match soft() {
                // (Counted by whose code it was: the title's own touch of a
                // view is what the books cannot spare it.)
                Some(soft) => (soft.fault)(r.ExceptionInformation[1], r.ExceptionAddress as usize),
                None => materialize(r.ExceptionInformation[1], 1),
            }
        {
            return EXCEPTION_CONTINUE_EXECUTION;
        }
        if r.ExceptionCode != EXCEPTION_ACCESS_VIOLATION as NTSTATUS
            || r.NumberParameters < 2
            || r.ExceptionInformation[0] != WRITE
        {
            return match ours {
                Some(exit) => fail(exit),
                None if r.ExceptionCode == EXCEPTION_ACCESS_VIOLATION as NTSTATUS
                    && r.NumberParameters >= 2
                    && r.ExceptionInformation[0] == READ
                    && came_back(r.ExceptionInformation[1], false) =>
                {
                    EXCEPTION_CONTINUE_EXECUTION
                }
                None => EXCEPTION_CONTINUE_SEARCH,
            };
        }
        let at = r.ExceptionInformation[1];
        crate::final68::fault_write(at);
        let block = at / BLOCK;
        if ours.is_none()
            && PROTECTED.any(block, block + 1)
            // SAFETY: the context the system passes, to go on from.
            && crate::titlewrite::store(unsafe { &mut *context }, at)
        {
            return EXCEPTION_CONTINUE_EXECUTION;
        }
        // The 4 KiB page written alone (`VICTORY_GUARD_PAGES=1`), with no
        // lock of the guards': the rest of the block stays guarded. Else, or
        // if it cannot be, the block the whole way, as before.
        if pages_on() && PROTECTED.any(block, block + 1) && open_page(at) {
            #[cfg(feature = "diagnostics")]
            {
                crate::copystat::add(crate::copystat::C::GuardFaults, 1);
                crate::faultbook::note(crate::faultbook::What::Site, r.ExceptionAddress as usize, block, 0);
            }
            return EXCEPTION_CONTINUE_EXECUTION;
        }
        if unlocked() && PROTECTED.any(block, block + 1) {
            if open_unlocked(block) {
                #[cfg(feature = "diagnostics")]
                {
                    crate::copystat::add(crate::copystat::C::GuardFaults, 1);
                    crate::faultbook::note(crate::faultbook::What::Site, r.ExceptionAddress as usize, block, 0);
                }
                return EXCEPTION_CONTINUE_EXECUTION;
            }
            // Another thread is opening it so: writable once that one's
            // change of protection is done, which its bit says
            // (`OPEN_DONE`); no lock waited for, and Windows not asked
            // (`VICTORY_FAULT_ASK=1`: asked, for 100 microseconds at most,
            // as before).
            let began = std::time::Instant::now();
            if fault_asks() {
                while OPENING.any(block, block + 1) && began.elapsed().as_micros() < 100 {
                    if writable(at) {
                        #[cfg(feature = "diagnostics")]
                        crate::faultbook::note(crate::faultbook::What::Open, block, began.elapsed().as_nanos() as usize, 0);
                        return EXCEPTION_CONTINUE_EXECUTION;
                    }
                    for _ in 0..64 {
                        std::hint::spin_loop();
                    }
                }
            } else {
                // The change itself took 0.6 to 0.75 ms where the address
                // space was busy (two timelines): waited for that long and
                // a little more, the processor given up between looks after
                // the first 100 microseconds.
                const LONGEST: u128 = 2_000;
                const MOST: u32 = 8;
                while OPENING.any(block, block + 1) {
                    if OPEN_DONE.any(block, block + 1) {
                        if ours.is_none() && again(at, MOST) {
                            #[cfg(feature = "diagnostics")]
                            crate::faultbook::note(crate::faultbook::What::Open, block, began.elapsed().as_nanos() as usize, 0);
                            return EXCEPTION_CONTINUE_EXECUTION;
                        }
                        break;
                    }
                    let us = began.elapsed().as_micros();
                    if us >= LONGEST {
                        break;
                    }
                    if us < 100 {
                        for _ in 0..64 {
                            std::hint::spin_loop();
                        }
                    } else {
                        std::thread::yield_now();
                    }
                }
            }
            #[cfg(feature = "diagnostics")]
            FAULTS[5].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
        // Another thread may have opened the block since this one faulted
        // (then nothing waits for the lock), and a copy may have guarded it
        // again since that (then it is ours again, not read-only for some
        // other reason).
        for n in 0..3 {
            // Guarded no more: opened, and settled, since this thread
            // faulted. The write is made again, once, before Windows is
            // asked.
            if !PROTECTED.any(block, block + 1) && ((n == 0 && ours.is_none() && !fault_asks() && again(at, 1)) || writable(at)) {
                #[cfg(feature = "diagnostics")]
                crate::faultbook::note(crate::faultbook::What::Open, block, 0, 0);
                return EXCEPTION_CONTINUE_EXECUTION;
            }
            #[cfg(feature = "diagnostics")]
            let began = std::time::Instant::now();
            // (Let go again before the next look: the runtime wants the
            // guards to end a change.)
            let mut g = guards();
            #[cfg(feature = "diagnostics")]
            let waited = began.elapsed();
            let opened = open(&mut g, at, at + 1);
            if opened != 0 {
                g.opened(block);
                drop(g);
                #[cfg(feature = "diagnostics")]
                {
                    crate::copystat::add(crate::copystat::C::GuardFaults, 1);
                    let ns = waited.as_nanos().min(u128::from(u32::MAX)) as usize;
                    let held = (began.elapsed() - waited).as_nanos() as u64;
                    FAULTS[0].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    FAULTS[1].fetch_add(ns as u64, std::sync::atomic::Ordering::Relaxed);
                    FAULTS[2].fetch_add(held, std::sync::atomic::Ordering::Relaxed);
                    crate::faultbook::note(crate::faultbook::What::Fault, block, opened << 32 | ns, held);
                    crate::faultbook::note(crate::faultbook::What::Site, r.ExceptionAddress as usize, block, 0);
                }
                return EXCEPTION_CONTINUE_EXECUTION;
            }
        }
        if writable(at) {
            return EXCEPTION_CONTINUE_EXECUTION;
        }
        match ours {
            Some(exit) => fail(exit),
            None if came_back(at, true) => EXCEPTION_CONTINUE_EXECUTION,
            None => EXCEPTION_CONTINUE_SEARCH,
        }
    }
    static ONCE: std::sync::Once = std::sync::Once::new();
    // SAFETY: the handler only touches our guard state and protections.
    ONCE.call_once(|| unsafe {
        AddVectoredExceptionHandler(1, Some(on_write));
    });
}

/// Whether `at` is committed read-write memory now.
fn writable(at: usize) -> bool {
    use windows_sys::Win32::System::Memory::{
        MEM_COMMIT, MEMORY_BASIC_INFORMATION, PAGE_READWRITE, VirtualQuery,
    };
    // SAFETY: plain data filled in by the query.
    let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
    // SAFETY: a valid out pointer of the right size.
    let n = unsafe { VirtualQuery(at as *const _, &mut info, size_of_val(&info)) };
    n != 0 && info.State == MEM_COMMIT && info.Protect == PAGE_READWRITE
}

/// A runtime that keeps views in its books alone, for tests
/// ([`use_soft_views`]; one set of hooks for the whole test process).
#[cfg(test)]
pub(crate) mod test_books {
    /// The write watch's tests share its global books (the journal, the guards and what they
    /// published, blocks opened by a fault and settled by the next holder of the guards' lock):
    /// run side by side, one test's asking or guard settles another's blocks, and tests failed in
    /// a full run that pass alone (2 of 5 parallel runs on 2026-12-02, 0 of 8 one at a time). Every
    /// test of this file holds this while it runs. Reentrant on its thread: a test that calls
    /// other tests (faults_that_take_no_lock_tell_the_same) does not take it again, which is what
    /// deadlocked the earlier lock (450af57c, reverted). Threads a test starts take nothing.
    pub(crate) fn one_at_a_time() -> OneAtATime {
        static ONE: std::sync::Mutex<()> = std::sync::Mutex::new(());
        thread_local! {
            static DEPTH: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
        }
        let depth = DEPTH.with(|d| {
            let n = d.get();
            d.set(n + 1);
            n
        });
        OneAtATime { held: (depth == 0).then(|| ONE.lock().unwrap_or_else(|e| e.into_inner())), depth: &DEPTH }
    }

    /// Held by a test while it runs ([`one_at_a_time`]).
    pub(crate) struct OneAtATime {
        held: Option<std::sync::MutexGuard<'static, ()>>,
        depth: &'static std::thread::LocalKey<std::cell::Cell<u32>>,
    }

    impl Drop for OneAtATime {
        fn drop(&mut self) {
            self.depth.with(|d| d.set(d.get() - 1));
            let _ = self.held.take();
        }
    }

    /// What that runtime keeps in its books alone: address, bytes, and
    /// where their pages are (0: nowhere, never read); apart from each other.
    pub(crate) static IN_BOOKS: std::sync::Mutex<Vec<(usize, usize, usize)>> = std::sync::Mutex::new(Vec::new());

    /// Its hooks: the views are [`IN_BOOKS`], read from their pages; it
    /// makes none real itself.
    pub(crate) fn books() {
        super::use_soft_views(super::SoftViews {
            materialize: |_, _| false,
            fault: |_, _| false,
            read: |at, to, len| {
                let views = IN_BOOKS.lock().unwrap_or_else(|e| e.into_inner());
                let readable = |view: &&(usize, usize, usize)| view.2 != 0 && (view.0..view.0 + view.1).contains(&at);
                if let Some(&(base, bytes, pages)) = views.iter().find(readable) {
                    let n = (base + bytes - at).min(len);
                    // SAFETY: the test's pages hold the view's bytes, and
                    // its `to` as many as it asked for.
                    unsafe { std::ptr::copy_nonoverlapping((pages + (at - base)) as *const u8, to, n) };
                    return (true, n);
                }
                let next = views.iter().filter(|view| view.2 != 0).map(|view| view.0).filter(|&base| base > at).min();
                (false, next.map_or(len, |next| (next - at).min(len)))
            },
            runs: |at, len| {
                let views = IN_BOOKS.lock().unwrap_or_else(|e| e.into_inner());
                let mut runs: Vec<(usize, usize)> = views
                    .iter()
                    .map(|&(base, bytes, _)| (base.max(at), (base + bytes).min(at + len)))
                    .filter(|&(from, to)| from < to)
                    .map(|(from, to)| (from, to - from))
                    .collect();
                runs.sort_unstable();
                runs
            },
        });
    }
}

#[cfg(test)]
mod parts_tests {
    use super::*;

    #[test]
    fn stage41_filtered_journal_matches_full_answer() {
        // Local journal; no real memory mappings or process-global state.
        let mut j = Journal { latest_write: 0, version: 0, versions: BTreeMap::new(), epochs: BTreeMap::new(),
            written: BTreeMap::new(), written_fast: Default::default(), parts: Default::default(),
            ahead: Vec::new(), ahead_asked: 0, kept: false };
        for (page, stamp) in [(0, 6), (1, 2), (255, 9), (256, 4), (511, 7), (512, 11), (1000, 3)] {
            j.latest_write = j.latest_write.max(stamp);
            note_epoch(&mut j.epochs, page, stamp);
            j.written.insert(page, stamp);
            j.written_fast.insert(page, stamp);
        }
        let mut out = Vec::new();
        for (first, last) in [(0, 3), (0, 1024), (2, 512), (255, 257), (512, 1001), (6, 6)] {
            for after in 0..=12 {
                let expected: Vec<_> = j.written.range(first..last).filter(|(_, stamp)| after == 0 || **stamp > after)
                    .map(|(&p, &stamp)| (p, stamp)).collect();
                for epoch_index in [false, true] {
                    j.written_after_indexed(first, last, after, epoch_index, &mut out);
                    assert_eq!(out, expected);
                }
            }
        }
    }

    #[test]
    fn coarse_refresh_epoch_never_hides_a_newer_write() {
        let mut regions = BTreeMap::new();
        let mut pages = BTreeMap::new();
        let mut seed = 101u64;
        for i in 1..=2000u64 {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
            let page = ((seed >> 32) % 8192) as usize;
            note_epoch(&mut regions, page, i);
            pages.insert(page, i);
            let first = ((seed >> 16) % 8192) as usize;
            let last = first + 1 + (seed as usize % 512);
            let taken = i.saturating_sub(seed % 128);
            if epoch_clean(&regions, first, last, taken) {
                assert!(pages.range(first..last).all(|(_, &at)| at <= taken));
            }
        }
        note_epoch(&mut regions, 0, 9999);
        note_epoch(&mut regions, 1, 1);
        assert!(!epoch_clean(&regions, 0, 1, 9998));
        assert!(epoch_clean(&regions, 0, 1, 9999));
        assert!(!epoch_clean(&regions, 0, 1, 0));
    }

    #[test]
    fn stage10_region_version_proof_rejects_new_notes_even_if_their_timestamp_is_old() {
        let mut versions = BTreeMap::new();
        versions.insert(0, 20);
        versions.insert(1, 30);
        versions.insert(2, 40);
        assert!(unchanged_regions(&versions, 0, 16, 20));
        assert!(!unchanged_regions(&versions, 15, 17, 20));
        assert!(unchanged_regions(&versions, 16, 32, 30));
        versions.insert(1, 41);
        assert!(!unchanged_regions(&versions, 16, 32, 30));
        assert!(unchanged_regions(&versions, 0, 16, 20));
    }

    #[test]
    fn the_parts_of_a_page_written_since_it_was_taken() {
        let _one = crate::watch::test_books::one_at_a_time();
        let mut j = Journal {
            latest_write: 0,
            version: 0,
            versions: BTreeMap::new(),
            epochs: BTreeMap::new(),
            written: BTreeMap::new(),
            written_fast: std::collections::HashMap::with_hasher(std::hash::BuildHasherDefault::new()),
            parts: std::collections::HashMap::with_hasher(std::hash::BuildHasherDefault::new()),
            ahead: Vec::new(),
            ahead_asked: 0,
            kept: false,
        };
        assert_eq!(j.parts_since(7, 0), WHOLE);
        assert_eq!(j.note(7, WHOLE, 3), 0);
        // Parts 0 and 5 at 4, part 5 again at 6: at 2 the whole page is due.
        assert_eq!(j.note(7, 0b10_0001, 4), 3);
        assert_eq!(j.note(7, 0b10_0000, 6), 4);
        assert_eq!(j.parts_since(7, 2), WHOLE);
        assert_eq!(j.parts_since(7, 3), 0b10_0001);
        assert_eq!(j.parts_since(7, 4), 0b10_0000);
        assert_eq!(j.parts_since(7, 5), 0b10_0000);
        assert_eq!(j.parts_since(7, 6), 0);
        // Written whole: all of it, whoever took it before.
        assert_eq!(j.note(7, WHOLE, 8), 6);
        assert_eq!(j.parts_since(7, 7), WHOLE);
        // A page never written before: what was not named was never written.
        assert_eq!(j.note(9, 0b100, 9), 0);
        assert_eq!(j.latest_write, 9);
        // Out-of-order notes cannot lower the conservative bound.
        j.note(10, WHOLE, 4);
        assert_eq!(j.latest_write, 9);
        assert_eq!(j.parts_since(9, 5), 0b100);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows_sys::Win32::System::Memory::{
        MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc, VirtualFree,
    };
    const MEM_WRITE_WATCH: u32 = 0x20_0000;

    #[test]
    fn written_pages_are_reported_to_every_asker() {
        let _one = crate::watch::test_books::one_at_a_time();
        // SAFETY: a fresh write-watched allocation, freed at the end.
        let p = unsafe {
            VirtualAlloc(
                std::ptr::null(),
                4 * PAGE,
                MEM_RESERVE | MEM_COMMIT | MEM_WRITE_WATCH,
                PAGE_READWRITE,
            )
        } as usize;
        assert_ne!(p, 0);
        let (start, end) = (p, p + 4 * PAGE);
        // The journal may hold pages of another test's memory that was here.
        let (none, before) = writes(start, end, false).expect("watched");
        assert!(before.iter().all(|&(_, w)| w < none), "{before:?}");
        // SAFETY: committed pages of ours.
        unsafe { ((p + PAGE + 8) as *mut u8).write(1) };
        let (now, after) = writes(start, end, false).expect("watched");
        let new = |w: Vec<(usize, u64)>| w.into_iter().filter(|w| w.1 > none).collect::<Vec<_>>();
        assert_eq!(new(after), [(p / PAGE + 1, now)]);
        // Another asker after the kernel's bit was cleared still sees it.
        let (later, again) = writes(p + PAGE, p + 2 * PAGE, false).expect("watched");
        assert!(later > now);
        assert_eq!(new(again), [(p / PAGE + 1, now)]);
        let mut plain = vec![0u8; PAGE];
        assert!(
            writes(
                plain.as_mut_ptr() as usize,
                plain.as_ptr() as usize + PAGE,
                true
            )
            .is_none()
        );
        // SAFETY: our allocation.
        unsafe { VirtualFree(p as *mut _, 0, MEM_RELEASE) };
    }

    /// A kernel read into a guarded view block fails; opened first, it
    /// lands and the block counts as written.
    #[test]
    fn every_guarded_block_has_its_protected_bit() {
        let _one = crate::watch::test_books::one_at_a_time();
        use windows_sys::Win32::System::Memory::{CreateFileMappingW, FILE_MAP_WRITE, MapViewOfFile, UnmapViewOfFile};
        // SAFETY: a pagefile section of four blocks, mapped read-write.
        let view = unsafe {
            let section = CreateFileMappingW(-1isize as _, std::ptr::null(), PAGE_READWRITE, 0, (4 * BLOCK) as u32, std::ptr::null());
            assert!(!section.is_null());
            MapViewOfFile(section, FILE_MAP_WRITE, 0, 0, 4 * BLOCK).Value as usize
        };
        assert_ne!(view, 0);
        let (first, last) = (view / BLOCK, view / BLOCK + 4);
        let subset = |when: &str| {
            let g = guards();
            for block in g.protected.range(first..last) {
                assert!(PROTECTED.any(block, block + 1), "{when}: block {block} guarded without its bit");
            }
        };
        assert!(guard(view, view + 4 * BLOCK).is_some());
        subset("guarded");
        assert!(guards().protected.range(first..last).count() > 0, "the view was guarded");
        // Opened by a write the guards do not see: no block keeps the set without the bit.
        title_memory_written(view + BLOCK + 8, 16, true);
        subset("one block opened");
        // Written where nothing is guarded any more: the fast path's answer is the slow path's.
        let before = guards().protected.range(first..last).count();
        title_memory_written(view + BLOCK + 8, 16, true);
        assert_eq!(guards().protected.range(first..last).count(), before);
        subset("written again");
        // Before the view goes, as the runtime does (the address may be another test's the moment it is free).
        title_memory_unmapping(view, 4 * BLOCK);
        subset("unmapped");
        // SAFETY: our view.
        unsafe { UnmapViewOfFile(windows_sys::Win32::System::Memory::MEMORY_MAPPED_VIEW_ADDRESS { Value: view as *mut _ }) };
    }

    #[test]
    fn kernel_reads_into_guarded_blocks_after_opening() {
        let _one = crate::watch::test_books::one_at_a_time();
        use std::io::{Read, Seek, Write};
        use windows_sys::Win32::System::Memory::{
            CreateFileMappingW, FILE_MAP_WRITE, MapViewOfFile, UnmapViewOfFile,
        };
        // SAFETY: a pagefile section of two blocks, mapped read-write.
        let view = unsafe {
            let section = CreateFileMappingW(
                -1isize as _,
                std::ptr::null(),
                PAGE_READWRITE,
                0,
                (2 * BLOCK) as u32,
                std::ptr::null(),
            );
            assert!(!section.is_null());
            MapViewOfFile(section, FILE_MAP_WRITE, 0, 0, 2 * BLOCK).Value as usize
        };
        assert_ne!(view, 0);
        assert!(guard(view, view + 2 * BLOCK).is_some()); // now read-only
        let mut file = tempfile::tempfile().unwrap();
        file.write_all(b"from the disk").unwrap();
        // `ReadFile` inside: the kernel writes the view.
        let read = |file: &mut std::fs::File| {
            file.rewind().unwrap();
            // SAFETY: 13 bytes of our view, nothing else refers to them.
            let into = unsafe { std::slice::from_raw_parts_mut((view + 100) as *mut u8, 13) };
            file.read(into).is_ok_and(|n| n == 13)
        };
        assert!(
            !read(&mut file),
            "the kernel does not fault into our handler"
        );
        writing(view + 100, 13);
        assert!(read(&mut file));
        // SAFETY: the bytes just read.
        let landed = unsafe { std::slice::from_raw_parts((view + 100) as *const u8, 13) };
        assert_eq!(landed, b"from the disk");
        assert_eq!(
            guard(view, view + 2 * BLOCK),
            Some((view / PAGE..view / PAGE + 1).collect())
        );
        // Before the view goes, as the runtime does: the address may be
        // another test's the moment it is free.
        title_memory_unmapping(view, 2 * BLOCK);
        // SAFETY: our view.
        unsafe {
            UnmapViewOfFile(
                windows_sys::Win32::System::Memory::MEMORY_MAPPED_VIEW_ADDRESS {
                    Value: view as *mut _,
                },
            )
        };
    }

    /// A placeholder of `blocks` blocks, each its own.
    fn placeholder(blocks: usize) -> usize {
        use windows_sys::Win32::System::Memory::{
            MEM_PRESERVE_PLACEHOLDER, MEM_RESERVE_PLACEHOLDER, PAGE_NOACCESS, VirtualAlloc2,
        };
        use windows_sys::Win32::System::Threading::GetCurrentProcess;
        // SAFETY: a fresh placeholder, split.
        unsafe {
            let p = VirtualAlloc2(
                GetCurrentProcess(),
                std::ptr::null(),
                blocks * BLOCK,
                MEM_RESERVE | MEM_RESERVE_PLACEHOLDER,
                PAGE_NOACCESS,
                std::ptr::null_mut(),
                0,
            ) as usize;
            assert_ne!(p, 0);
            for block in 0..blocks - 1 {
                assert_ne!(
                    VirtualFree((p + block * BLOCK) as *mut _, BLOCK, MEM_RELEASE | MEM_PRESERVE_PLACEHOLDER),
                    0
                );
            }
            p
        }
    }

    /// Private memory of `protect` in place of the placeholder of one block.
    fn private_at(at: usize, protect: u32) {
        use windows_sys::Win32::System::Memory::{MEM_REPLACE_PLACEHOLDER, VirtualAlloc2};
        // SAFETY: our placeholder.
        let got = unsafe {
            VirtualAlloc2(
                windows_sys::Win32::System::Threading::GetCurrentProcess(),
                at as *const _,
                BLOCK,
                MEM_RESERVE | MEM_COMMIT | MEM_REPLACE_PLACEHOLDER,
                protect,
                std::ptr::null_mut(),
                0,
            )
        };
        assert_eq!(got as usize, at);
    }

    fn protection(at: usize) -> u32 {
        use windows_sys::Win32::System::Memory::{MEMORY_BASIC_INFORMATION, VirtualQuery};
        // SAFETY: plain data the query fills in.
        unsafe {
            let mut info: MEMORY_BASIC_INFORMATION = std::mem::zeroed();
            VirtualQuery(at as *const _, &mut info, size_of_val(&info));
            info.Protect
        }
    }

    /// A refresh after a kernel read's destination is opened and before the
    /// read itself leaves it open: the read lands, and is seen.
    #[test]
    fn a_refresh_leaves_open_what_the_kernel_is_writing() {
        let _one = crate::watch::test_books::one_at_a_time();
        use std::io::{Read, Seek, Write};
        use windows_sys::Win32::System::Memory::{CreateFileMappingW, FILE_MAP_WRITE, MapViewOfFile, UnmapViewOfFile};
        // SAFETY: a pagefile section of two blocks, mapped read-write.
        let view = unsafe {
            let section = CreateFileMappingW(
                -1isize as _,
                std::ptr::null(),
                PAGE_READWRITE,
                0,
                (2 * BLOCK) as u32,
                std::ptr::null(),
            );
            assert!(!section.is_null());
            MapViewOfFile(section, FILE_MAP_WRITE, 0, 0, 2 * BLOCK)
        };
        let at = view.Value as usize;
        assert_ne!(at, 0);
        let pages = |block: usize| at / PAGE + block..at / PAGE + block + 1;
        assert!(writes(at, at + 2 * BLOCK, true).is_some());
        assert!(published(at, at + 2 * BLOCK) || !light());
        let mut file = tempfile::tempfile().unwrap();
        file.write_all(b"from the disk").unwrap();
        file.rewind().unwrap();
        let writing = kernel_writing(at + 100, 13);
        // The refresh: the block being written is new to it every time, and
        // stays open; the other is as it was.
        for _ in 0..2 {
            assert_eq!(guard(at, at + 2 * BLOCK), Some(pages(0).collect()));
            let (now, found) = writes(at, at + BLOCK, true).expect("a view");
            assert!(found.contains(&(at / PAGE, now)));
            assert!(writable(at) && !writable(at + BLOCK));
            assert!(!published(at, at + BLOCK));
        }
        // SAFETY: 13 bytes of our view, nothing else refers to them.
        let into = unsafe { std::slice::from_raw_parts_mut((at + 100) as *mut u8, 13) };
        assert_eq!(file.read(into).expect("the kernel's write lands"), 13);
        assert_eq!(into, b"from the disk");
        drop(writing);
        // Seen by the next refresh, and guarded again.
        assert_eq!(guard(at, at + 2 * BLOCK), Some(pages(0).collect()));
        assert!(!writable(at));
        assert_eq!(guard(at, at + 2 * BLOCK), Some(Vec::new()));
        title_memory_unmapping(at, 2 * BLOCK);
        // SAFETY: our view.
        unsafe { UnmapViewOfFile(view) };
    }

    /// A hole the kernel is to write is no known hole meanwhile, nor is one
    /// the runtime has begun to change; after that it is again.
    #[test]
    fn what_is_left_alone_is_no_known_hole() {
        let _one = crate::watch::test_books::one_at_a_time();
        let p = placeholder(3);
        let known = |block: usize| published(p + block * BLOCK, p + (block + 1) * BLOCK);
        let ask = || writes(p, p + 3 * BLOCK, true).expect("as a view");
        ask();
        let holes = known_holes();
        assert!((0..3).all(known) == holes);
        let writing = kernel_writing(p + BLOCK + 5, 100);
        for _ in 0..2 {
            assert!(known(0) == holes && !known(1) && known(2) == holes);
            let (now, written) = ask();
            assert!(written.contains(&(p / PAGE + 1, now)));
            assert!(written.iter().all(|w| w.0 == p / PAGE + 1 || w.1 < now));
        }
        assert!(!guards().held.contains(p / BLOCK + 1));
        drop(writing);
        ask();
        assert!((0..3).all(known) == holes);
        {
            let _changing = title_memory_remapping();
            title_memory_unmapping(p, BLOCK);
            ask();
            assert!(!known(0) && !guards().held.contains(p / BLOCK));
        }
        ask();
        assert!((0..3).all(known) == holes);
        title_memory_freed(p, BLOCK);
        assert!(!known(0) && !guards().held.contains(p / BLOCK));
        title_memory_unmapping(p, 3 * BLOCK);
        // SAFETY: our placeholders.
        unsafe {
            for block in 0..3 {
                VirtualFree((p + block * BLOCK) as *mut _, 0, MEM_RELEASE);
            }
        }
    }

    /// A refresh during a change of mapping guards nothing the runtime has
    /// begun to unmap: no note of it stays behind.
    #[test]
    fn nothing_is_guarded_between_our_forgetting_it_and_its_unmapping() {
        let _one = crate::watch::test_books::one_at_a_time();
        use windows_sys::Win32::System::Memory::{CreateFileMappingW, FILE_MAP_WRITE, MapViewOfFile, UnmapViewOfFile};
        // SAFETY: a pagefile section of a block, mapped read-write.
        let view = unsafe {
            let section =
                CreateFileMappingW(-1isize as _, std::ptr::null(), PAGE_READWRITE, 0, BLOCK as u32, std::ptr::null());
            assert!(!section.is_null());
            MapViewOfFile(section, FILE_MAP_WRITE, 0, 0, BLOCK)
        };
        let at = view.Value as usize;
        assert_ne!(at, 0);
        assert!(writes(at, at + BLOCK, true).is_some());
        let changing = title_memory_remapping();
        title_memory_unmapping(at, BLOCK);
        assert!(writes(at, at + BLOCK, true).is_some());
        {
            let g = guards();
            assert!(!g.protected.contains(at / BLOCK) && !g.clean.contains(at / BLOCK));
        }
        assert!(!published(at, at + BLOCK));
        // SAFETY: our view.
        unsafe { UnmapViewOfFile(view) };
        drop(changing);
        assert!(!guards().left_alone(at / BLOCK));
    }

    /// Memory at an address where blocks were guarded or absent is not
    /// taken for them: code stays code, private memory is not guarded.
    #[test]
    fn other_memory_at_a_guarded_address_keeps_its_protection() {
        let _one = crate::watch::test_books::one_at_a_time();
        use windows_sys::Win32::System::Memory::{
            CreateFileMappingW, MEM_PRESERVE_PLACEHOLDER, MEM_REPLACE_PLACEHOLDER, MapViewOfFile3, PAGE_EXECUTE_READ,
            PAGE_EXECUTE_READWRITE, UnmapViewOfFile2,
        };
        use windows_sys::Win32::System::Threading::GetCurrentProcess;
        let p = placeholder(3);
        // SAFETY: a section's block in place of the first placeholder.
        let view = unsafe {
            let section =
                CreateFileMappingW(-1isize as _, std::ptr::null(), PAGE_READWRITE, 0, BLOCK as u32, std::ptr::null());
            assert!(!section.is_null());
            MapViewOfFile3(
                section,
                GetCurrentProcess(),
                p as *const _,
                0,
                BLOCK,
                MEM_REPLACE_PLACEHOLDER,
                PAGE_READWRITE,
                std::ptr::null_mut(),
                0,
            )
        };
        assert_eq!(view.Value as usize, p);
        // One block guarded, two absent.
        assert_eq!(guard(p, p + 3 * BLOCK).map(|w| w.len()), Some(3));
        // Not told of what comes: the view goes, code is there; and private
        // memory in the holes.
        // SAFETY: our view.
        assert_ne!(unsafe { UnmapViewOfFile2(GetCurrentProcess(), view, MEM_PRESERVE_PLACEHOLDER) }, 0);
        private_at(p, PAGE_EXECUTE_READ);
        private_at(p + BLOCK, PAGE_READWRITE);
        private_at(p + 2 * BLOCK, PAGE_EXECUTE_READWRITE);
        // (The runtime's allocations it tells of, or the holes stay known.)
        title_memory_allocated(p + BLOCK, 2 * BLOCK);
        let as_made = || {
            assert_eq!(protection(p), PAGE_EXECUTE_READ);
            assert_eq!(protection(p + BLOCK), PAGE_READWRITE);
            assert_eq!(protection(p + 2 * BLOCK), PAGE_EXECUTE_READWRITE);
        };
        let holes = [p / PAGE + 1, p / PAGE + 2];
        for _ in 0..2 {
            let written = guard(p, p + 3 * BLOCK).expect("as a view");
            assert!(holes.iter().all(|page| written.contains(page)), "copied every time");
            as_made();
            let g = guards();
            assert!(holes.iter().all(|&block| !g.held.contains(block) && !g.absent.contains(block)));
        }
        writing(p, BLOCK);
        as_made();
        title_memory_unmapping(p, 3 * BLOCK);
        // SAFETY: our allocations.
        unsafe {
            for block in 0..3 {
                VirtualFree((p + block * BLOCK) as *mut _, 0, MEM_RELEASE);
            }
        }
    }

    /// Memory the title frees leaves no note of its blocks, whether it names
    /// its length or the allocation.
    #[test]
    fn freed_memory_leaves_no_notes() {
        let _one = crate::watch::test_books::one_at_a_time();
        let p = placeholder(3);
        let noted = |block: usize| {
            let g = guards();
            let block = p / BLOCK + block;
            g.protected.contains(block) || g.clean.contains(block) || g.absent.contains(block)
        };
        assert!(guard(p, p + 3 * BLOCK).is_some());
        assert!(noted(0) && noted(1) && noted(2));
        // The middle allocation.
        title_memory_freed(p + BLOCK, 0);
        assert!(noted(0) && !noted(1) && noted(2));
        title_memory_freed(p, BLOCK);
        assert!(!noted(0) && noted(2));
        // Nothing noted there: nothing to do, and nothing beside it.
        title_memory_freed(p + BLOCK, 0);
        assert!(noted(2));
        title_memory_freed(p + 2 * BLOCK, 0);
        assert!(!noted(2));
        // SAFETY: our placeholders.
        unsafe {
            for block in 0..3 {
                VirtualFree((p + block * BLOCK) as *mut _, 0, MEM_RELEASE);
            }
        }
    }

    /// A write between another thread's asking about a range and the second
    /// part of a submission's one asking is later than what that thread
    /// copied.
    #[test]
    fn the_rest_of_the_one_asking_has_a_number_of_its_own() {
        let _one = crate::watch::test_books::one_at_a_time();
        // SAFETY: a fresh write-watched allocation, freed at the end.
        let p = unsafe {
            VirtualAlloc(std::ptr::null(), 4 * PAGE, MEM_RESERVE | MEM_COMMIT | MEM_WRITE_WATCH, PAGE_READWRITE)
        } as usize;
        assert_ne!(p, 0);
        // One range: `ask_ahead` leaves it.
        let ranges = [(p, p + 4 * PAGE)];
        ask_ahead(&ranges);
        let (copied, _) = writes(p, p + 4 * PAGE, false).expect("watched");
        // SAFETY: committed pages of ours.
        unsafe { ((p + PAGE) as *mut u8).write_volatile(1) };
        ask_rest(&ranges);
        let last = journal().written.get(&(p / PAGE + 1)).copied();
        ask_once_end();
        assert!(last.is_some_and(|last| last > copied), "{last:?} is not after {copied}");
        // SAFETY: our allocation.
        unsafe { VirtualFree(p as *mut _, 0, MEM_RELEASE) };
    }

    /// An asking begun on the thread kept for it is made when it has been
    /// waited for, and a range it did not hold is asked for afterwards.
    /// (Other tests end the asking that stands at any time: what is looked at
    /// here is what the askings noted, which stays.)
    #[test]
    fn an_asking_begun_first_is_made_and_more_is_asked_for() {
        let _one = crate::watch::test_books::one_at_a_time();
        let fresh = || {
            // SAFETY: a fresh write-watched allocation, freed at the end.
            let p = unsafe {
                VirtualAlloc(std::ptr::null(), 4 * PAGE, MEM_RESERVE | MEM_COMMIT | MEM_WRITE_WATCH, PAGE_READWRITE)
            } as usize;
            assert_ne!(p, 0);
            p
        };
        let (p, q) = (fresh(), fresh());
        // SAFETY: committed pages of ours.
        unsafe { ((p + PAGE) as *mut u8).write_volatile(1) };
        ask_first(vec![(p, p + 4 * PAGE)], Vec::new()).wait();
        assert!(journal().written.contains_key(&(p / PAGE + 1)), "the first asking did not note the page written");
        // SAFETY: committed pages of ours.
        unsafe { ((q + 2 * PAGE) as *mut u8).write_volatile(1) };
        assert!(ask_more(&[(p, p + 4 * PAGE), (q, q + 4 * PAGE)]), "a range nobody held was not asked about");
        assert!(journal().written.contains_key(&(q / PAGE + 2)), "the asking for more did not note the page written");
        ask_once_end();
        // An empty asking is waited for like any other.
        ask_first(Vec::new(), Vec::new()).wait();
        ask_once_end();
        // SAFETY: our allocations.
        unsafe {
            VirtualFree(p as *mut _, 0, MEM_RELEASE);
            VirtualFree(q as *mut _, 0, MEM_RELEASE);
        }
    }

    /// The runtime maps a view and then tells us; a copy's refresh on another
    /// thread can guard it in between. Told, it is the title's to write: a
    /// block left read-only and forgotten would be an access violation in
    /// title code.
    #[test]
    fn a_block_guarded_before_we_were_told_of_its_view_can_be_written() {
        let _one = crate::watch::test_books::one_at_a_time();
        use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
        use windows_sys::Win32::System::Memory::{
            CreateFileMappingW, FILE_MAP_WRITE, MapViewOfFile, UnmapViewOfFile,
        };
        // SAFETY: a pagefile section of two blocks, mapped read-write; the
        // view holds it.
        let view = unsafe {
            let section = CreateFileMappingW(
                INVALID_HANDLE_VALUE,
                std::ptr::null(),
                PAGE_READWRITE,
                0,
                (2 * BLOCK) as u32,
                std::ptr::null(),
            );
            assert!(!section.is_null());
            let view = MapViewOfFile(section, FILE_MAP_WRITE, 0, 0, 2 * BLOCK);
            CloseHandle(section);
            view
        };
        let at = view.Value as usize;
        assert_ne!(at, 0);
        // The refresh, then the runtime's word.
        assert!(guard(at, at + 2 * BLOCK).is_some());
        assert!(!writable(at) && !writable(at + BLOCK));
        title_memory_remapped(at, 2 * BLOCK);
        assert!(writable(at) && writable(at + BLOCK));
        // SAFETY: inside the view; a fault would end the process.
        unsafe { ((at + 8) as *mut u8).write_volatile(1) };
        // Looked at again as new, and guarded again.
        assert_eq!(
            guard(at, at + 2 * BLOCK),
            Some((at / PAGE..at / PAGE + 2).collect())
        );
        assert!(!writable(at));
        title_memory_unmapping(at, 2 * BLOCK);
        // SAFETY: our view.
        unsafe { UnmapViewOfFile(view) };
    }

    #[test]
    fn writes_in_partly_committed_view_blocks_are_reported() {
        let _one = crate::watch::test_books::one_at_a_time();
        use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
        use windows_sys::Win32::System::Memory::{
            CreateFileMappingW, FILE_MAP_WRITE, MEMORY_MAPPED_VIEW_ADDRESS, MapViewOfFile,
            SEC_RESERVE, UnmapViewOfFile,
        };

        const SIZE: usize = 3 * BLOCK;
        struct View(MEMORY_MAPPED_VIEW_ADDRESS);
        impl Drop for View {
            fn drop(&mut self) {
                title_memory_unmapping(self.0.Value as usize, SIZE);
                // SAFETY: our view is still mapped.
                unsafe { UnmapViewOfFile(self.0) };
            }
        }
        // SAFETY: a new reserved pagefile section. The view holds its own
        // reference after we close the handle, including on assertion failure.
        let view = unsafe {
            let section = CreateFileMappingW(
                INVALID_HANDLE_VALUE,
                std::ptr::null(),
                PAGE_READWRITE | SEC_RESERVE,
                0,
                SIZE as u32,
                std::ptr::null(),
            );
            assert!(!section.is_null());
            let view = MapViewOfFile(section, FILE_MAP_WRITE, 0, 0, SIZE);
            CloseHandle(section);
            assert!(!view.Value.is_null());
            View(view)
        };
        let start = view.0.Value as usize;
        let commit = |at: usize, len| {
            // SAFETY: these pages belong to our reserved view.
            let committed = unsafe { VirtualAlloc(at as _, len, MEM_COMMIT, PAGE_READWRITE) };
            assert_eq!(committed as usize, at);
        };
        let early = start + BLOCK + 3 * KERNEL_PAGE;
        let late = start + 2 * BLOCK + 3 * KERNEL_PAGE;
        commit(start, BLOCK);
        commit(early, KERNEL_PAGE);
        let refresh = || guard(start, start + SIZE).unwrap();
        assert_eq!(refresh(), [start / PAGE, early / PAGE, late / PAGE]);
        // The last block is still entirely reserved.
        assert!(!refresh().contains(&(late / PAGE)));

        commit(late, KERNEL_PAGE); // Ordinary commit, without a runtime mapping notification.
        for at in [early, late] {
            assert!(writable(at));
            // SAFETY: each address is inside its committed read-write page.
            unsafe { (at as *mut u8).write_volatile(1) };
        }
        assert_eq!(refresh(), [early / PAGE, late / PAGE]);
    }

    /// A range of view memory whose first block is not mapped is a view
    /// all the same: its blocks are reported once, then the ones written
    /// or mapped since.
    #[test]
    fn a_range_that_begins_in_an_unmapped_block_is_guarded() {
        let _one = crate::watch::test_books::one_at_a_time();
        use windows_sys::Win32::System::Memory::{
            CreateFileMappingW, MEM_PRESERVE_PLACEHOLDER, MEM_REPLACE_PLACEHOLDER,
            MEM_RESERVE_PLACEHOLDER, MapViewOfFile3, PAGE_NOACCESS, UnmapViewOfFile2,
            VirtualAlloc2,
        };
        use windows_sys::Win32::System::Threading::GetCurrentProcess;
        // SAFETY: a fresh placeholder of three blocks and a pagefile
        // section of three; the middle block is mapped first.
        let (p, section) = unsafe {
            let p = VirtualAlloc2(
                GetCurrentProcess(),
                std::ptr::null(),
                3 * BLOCK,
                MEM_RESERVE | MEM_RESERVE_PLACEHOLDER,
                PAGE_NOACCESS,
                std::ptr::null_mut(),
                0,
            ) as usize;
            assert_ne!(p, 0);
            let section = CreateFileMappingW(
                -1isize as _,
                std::ptr::null(),
                PAGE_READWRITE,
                0,
                (3 * BLOCK) as u32,
                std::ptr::null(),
            );
            assert!(!section.is_null());
            (p, section)
        };
        let map = |block: usize| {
            // SAFETY: splits the placeholder at the block and maps the
            // section's block there.
            let view = unsafe {
                VirtualFree(
                    (p + block * BLOCK) as *mut _,
                    BLOCK,
                    MEM_RELEASE | MEM_PRESERVE_PLACEHOLDER,
                );
                MapViewOfFile3(
                    section,
                    GetCurrentProcess(),
                    (p + block * BLOCK) as *const _,
                    (block * BLOCK) as u64,
                    BLOCK,
                    MEM_REPLACE_PLACEHOLDER,
                    PAGE_READWRITE,
                    std::ptr::null_mut(),
                    0,
                )
            };
            assert_eq!(view.Value as usize, p + block * BLOCK);
            view
        };
        let pages = |block: usize| (p + block * BLOCK) / PAGE..(p + (block + 1) * BLOCK) / PAGE;
        let all: Vec<usize> = (0..3).flat_map(pages).collect();
        // Nothing mapped at all: a view with every block absent.
        assert!(is_view(p, p + 3 * BLOCK));
        let middle = map(1);
        title_memory_remapped(p + BLOCK, BLOCK);
        // The range begins in the placeholder, its middle block is a view.
        assert!(is_view(p, p + 3 * BLOCK));
        assert_eq!(guard(p, p + 3 * BLOCK), Some(all));
        assert_eq!(guard(p, p + 3 * BLOCK), Some(Vec::new()), "nothing written since");
        // SAFETY: inside the mapped middle block.
        unsafe { ((p + BLOCK + 8) as *mut u8).write_volatile(1) };
        assert_eq!(guard(p, p + 3 * BLOCK), Some(pages(1).collect()));
        let first = map(0);
        title_memory_remapped(p, BLOCK);
        assert_eq!(guard(p, p + 3 * BLOCK), Some(pages(0).collect()));
        assert_eq!(guard(p, p + 3 * BLOCK), Some(Vec::new()));
        // Memory of ours that is no view stays none.
        let mut local = [0u8; 16];
        let at = local.as_mut_ptr() as usize;
        assert!(!is_view(at, at + local.len()));
        title_memory_unmapping(p, 3 * BLOCK);
        // SAFETY: our views and placeholder.
        unsafe {
            UnmapViewOfFile2(GetCurrentProcess(), first, MEM_PRESERVE_PLACEHOLDER);
            UnmapViewOfFile2(GetCurrentProcess(), middle, MEM_PRESERVE_PLACEHOLDER);
            for block in 0..3 {
                VirtualFree((p + block * BLOCK) as *mut _, 0, MEM_RELEASE);
            }
            windows_sys::Win32::Foundation::CloseHandle(section);
        }
    }

    /// Blocks of a placeholder between views are reported once, then not
    /// again (they cannot be guarded) until the runtime maps them.
    #[test]
    fn unmapped_blocks_are_reported_once_until_mapped() {
        let _one = crate::watch::test_books::one_at_a_time();
        use windows_sys::Win32::System::Memory::{
            CreateFileMappingW, MEM_PRESERVE_PLACEHOLDER, MEM_REPLACE_PLACEHOLDER,
            MEM_RESERVE_PLACEHOLDER, MapViewOfFile3, PAGE_NOACCESS, UnmapViewOfFile2,
            VirtualAlloc2,
        };
        use windows_sys::Win32::System::Threading::GetCurrentProcess;
        // SAFETY: a fresh placeholder of three blocks and a pagefile
        // section of two; block 0 shows the section's first block, as the
        // runtime maps physical pages.
        let (p, section) = unsafe {
            let p = VirtualAlloc2(
                GetCurrentProcess(),
                std::ptr::null(),
                3 * BLOCK,
                MEM_RESERVE | MEM_RESERVE_PLACEHOLDER,
                PAGE_NOACCESS,
                std::ptr::null_mut(),
                0,
            ) as usize;
            assert_ne!(p, 0);
            let section = CreateFileMappingW(
                -1isize as _,
                std::ptr::null(),
                PAGE_READWRITE,
                0,
                (2 * BLOCK) as u32,
                std::ptr::null(),
            );
            assert!(!section.is_null());
            (p, section)
        };
        let map = |block: usize| {
            // SAFETY: splits the placeholder at the block and maps the
            // section's block there.
            let view = unsafe {
                VirtualFree(
                    (p + block * BLOCK) as *mut _,
                    BLOCK,
                    MEM_RELEASE | MEM_PRESERVE_PLACEHOLDER,
                );
                MapViewOfFile3(
                    section,
                    GetCurrentProcess(),
                    (p + block * BLOCK) as *const _,
                    (block * BLOCK) as u64,
                    BLOCK,
                    MEM_REPLACE_PLACEHOLDER,
                    PAGE_READWRITE,
                    std::ptr::null_mut(),
                    0,
                )
            };
            assert_eq!(view.Value as usize, p + block * BLOCK);
            view
        };
        let first = map(0);
        let pages = |block: usize| (p + block * BLOCK) / PAGE..(p + (block + 1) * BLOCK) / PAGE;
        let all: Vec<usize> = (0..3).flat_map(pages).collect();
        assert_eq!(guard(p, p + 3 * BLOCK), Some(all));
        assert_eq!(
            guard(p, p + 3 * BLOCK),
            Some(Vec::new()),
            "nothing written since"
        );
        let second = map(1);
        title_memory_remapped(p + BLOCK, BLOCK);
        assert_eq!(guard(p, p + 3 * BLOCK), Some(pages(1).collect()));
        assert_eq!(guard(p, p + 3 * BLOCK), Some(Vec::new()));
        title_memory_unmapping(p, 3 * BLOCK);
        // SAFETY: our views and placeholder.
        unsafe {
            UnmapViewOfFile2(GetCurrentProcess(), first, MEM_PRESERVE_PLACEHOLDER);
            UnmapViewOfFile2(GetCurrentProcess(), second, MEM_PRESERVE_PLACEHOLDER);
            for block in 0..3 {
                VirtualFree((p + block * BLOCK) as *mut _, 0, MEM_RELEASE);
            }
            windows_sys::Win32::Foundation::CloseHandle(section);
        }
    }

    /// A pagefile section mapped twice: two views of the same physical
    /// pages, the second left for the test; the section handle, the two
    /// addresses.
    fn two_views(bytes: usize) -> (usize, usize, usize) {
        use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
        use windows_sys::Win32::System::Memory::{
            CreateFileMappingW, FILE_MAP_WRITE, MapViewOfFile,
        };
        // SAFETY: a fresh pagefile section, mapped twice; the views keep
        // the section alive and the handle is closed by the caller.
        unsafe {
            let section = CreateFileMappingW(
                INVALID_HANDLE_VALUE,
                std::ptr::null(),
                PAGE_READWRITE,
                0,
                bytes as u32,
                std::ptr::null(),
            );
            assert!(!section.is_null());
            let one = MapViewOfFile(section, FILE_MAP_WRITE, 0, 0, bytes).Value as usize;
            let two = MapViewOfFile(section, FILE_MAP_WRITE, 0, 0, bytes).Value as usize;
            assert_ne!(one, 0);
            assert_ne!(two, 0);
            crate::inplace::title_memory_view(one, bytes, section as usize, 0);
            crate::inplace::title_memory_view(two, bytes, section as usize, 0);
            (section as usize, one, two)
        }
    }

    /// The section of [`two_views`] is closed and its views unmapped; the
    /// guard is told they are gone first.
    fn drop_views(section: usize, views: &[usize], bytes: usize) {
        use windows_sys::Win32::Foundation::CloseHandle;
        use windows_sys::Win32::System::Memory::{MEMORY_MAPPED_VIEW_ADDRESS, UnmapViewOfFile};
        for &view in views {
            title_memory_remapped(view, bytes);
            // SAFETY: a view of the section mapped by `two_views`.
            unsafe {
                UnmapViewOfFile(MEMORY_MAPPED_VIEW_ADDRESS {
                    Value: view as *mut _,
                })
            };
        }
        // SAFETY: the section's last reference.
        unsafe { CloseHandle(section as *mut std::ffi::c_void) };
    }

    /// The title wrote the pages of a guarded texture through another view
    /// of them: the fault at that view is the guard's to see, and the
    /// guarded view's next check reports the pages written.
    #[test]
    fn a_write_through_another_view_is_reported_at_the_guarded_one() {
        let _one = crate::watch::test_books::one_at_a_time();
        const SIZE: usize = 2 * BLOCK;
        let (section, guarded, other) = two_views(SIZE);
        let pages = |block: usize| (guarded + block * BLOCK) / PAGE;
        // The first check takes it in (and every view of its pages).
        assert_eq!(guard(guarded, guarded + SIZE), Some(vec![pages(0), pages(1)]));
        assert_eq!(guard(guarded, guarded + SIZE), Some(Vec::new()), "nothing written yet");
        // Writing through the other view faults into the handler, which
        // opens that view and the guarded one: the next check sees it.
        // SAFETY: the second view, read-write once the handler has opened it.
        unsafe { ((other + BLOCK + 8) as *mut u8).write(1) };
        assert_eq!(guard(guarded, guarded + SIZE), Some(vec![pages(1)]));
        assert_eq!(guard(guarded, guarded + SIZE), Some(Vec::new()));
        drop_views(section, &[guarded, other], SIZE);
    }

    /// A view of guarded pages is mapped anew: it is writable, so the
    /// guarded view checks its pages again (and guards the new view).
    #[test]
    fn a_view_mapped_beside_a_guarded_one_makes_it_check_again() {
        let _one = crate::watch::test_books::one_at_a_time();
        const SIZE: usize = 2 * BLOCK;
        let (section, guarded, other) = two_views(SIZE);
        let pages = |block: usize| (guarded + block * BLOCK) / PAGE;
        assert_eq!(guard(guarded, guarded + SIZE), Some(vec![pages(0), pages(1)]));
        assert_eq!(guard(guarded, guarded + SIZE), Some(Vec::new()), "nothing written yet");
        title_memory_remapped(other, SIZE);
        crate::inplace::title_memory_view(other, SIZE, section, 0);
        assert_eq!(guard(guarded, guarded + SIZE), Some(vec![pages(0), pages(1)]));
        assert_eq!(guard(guarded, guarded + SIZE), Some(Vec::new()));
        drop_views(section, &[guarded, other], SIZE);
    }

    /// A pagefile section of `bytes` mapped once (no other view of its
    /// pages), guarded whole by a first asking; the section and the view.
    fn one_view_guarded(bytes: usize) -> (usize, usize) {
        use windows_sys::Win32::System::Memory::{CreateFileMappingW, FILE_MAP_WRITE, MapViewOfFile};
        // SAFETY: a fresh pagefile section, mapped once; `drop_views` lets
        // both go.
        let (section, view) = unsafe {
            let section =
                CreateFileMappingW(-1isize as _, std::ptr::null(), PAGE_READWRITE, 0, bytes as u32, std::ptr::null());
            assert!(!section.is_null());
            (section as usize, MapViewOfFile(section, FILE_MAP_WRITE, 0, 0, bytes).Value as usize)
        };
        assert_ne!(view, 0);
        title_memory_remapped(view, bytes);
        crate::inplace::title_memory_view(view, bytes, section, 0);
        let all: Vec<(usize, u16)> = (view / BLOCK..(view + bytes) / BLOCK).map(|block| (block, WHOLE)).collect();
        assert_eq!(guard_parts(view, view + bytes), Some(all));
        assert_eq!(guard_parts(view, view + bytes), Some(Vec::new()), "nothing written yet");
        (section, view)
    }

    /// `VICTORY_GUARD_PAGES`: a write to one 4 KiB page of a guarded block
    /// opens that page alone, and the next asking tells that page and guards
    /// it again; two pages written, both. The journal has the parts. (Port of
    /// VIctory-SandBar e85017cf's test, SandBar-developer, GPL-3.0.)
    #[test]
    fn a_guard_fault_opens_and_tells_the_page_written() {
        let _one = crate::watch::test_books::one_at_a_time();
        PAGES_IN_TEST.set(true);
        const SIZE: usize = 2 * BLOCK;
        let (section, view) = one_view_guarded(SIZE);
        let (first, second) = (view / BLOCK, view / BLOCK + 1);
        let at = |block: usize, page: usize| block * BLOCK + page * KERNEL_PAGE;
        // SAFETY (all): pages of our view, opened by the handler.
        unsafe { ((at(second, 3) + 8) as *mut u64).write_volatile(1) };
        assert!(writable(at(second, 3)), "the page written");
        assert!(!writable(at(second, 2)) && !writable(at(second, 4)) && !writable(at(first, 3)), "nothing else");
        assert!(!published(view, view + SIZE));
        assert_eq!(guard_parts(view, view + SIZE), Some(vec![(second, 1 << 3)]));
        assert!(!writable(at(second, 3)), "guarded again");
        assert_eq!(guard_parts(view, view + SIZE), Some(Vec::new()));
        // Two pages, of either block; told by `writes`, by their parts.
        let (before, _) = writes(view, view + SIZE, true).expect("a view");
        unsafe { (at(first, 0) as *mut u8).write_volatile(1) };
        unsafe { ((at(first, 15) + 4095) as *mut u8).write_volatile(1) };
        unsafe { (at(second, 7) as *mut u8).write_volatile(1) };
        let (now, written) = writes(view, view + SIZE, true).expect("a view");
        assert!(written.iter().filter(|w| w.1 > before).all(|w| w.1 == now) && written.iter().filter(|w| w.1 > before).count() == 2);
        assert_eq!(parts_written(&[(first, before), (second, before)]), [1 | 1 << 15, 1 << 7]);
        assert!(!writable(at(first, 0)) && !writable(at(first, 15)) && !writable(at(second, 7)));
        assert_eq!(guard_parts(view, view + SIZE), Some(Vec::new()));
        PAGES_IN_TEST.set(false);
        drop_views(section, &[view], SIZE);
    }

    /// A page written while another of the same block is open (no asking
    /// between) opens its own and is told with it; one written again after
    /// the asking that guarded it faults and is told again; the bytes are all
    /// there. More than [`PAGES_MOST`] pages opens the block whole, told
    /// whole. (Port of VIctory-SandBar e85017cf's test.)
    #[test]
    fn no_page_of_a_block_opened_by_the_page_is_lost() {
        let _one = crate::watch::test_books::one_at_a_time();
        PAGES_IN_TEST.set(true);
        let (section, view) = one_view_guarded(BLOCK);
        let block = view / BLOCK;
        let at = |page: usize| view + page * KERNEL_PAGE;
        // SAFETY (all): pages of our view, opened by the handler.
        let write = |page: usize, value: u64| unsafe { ((at(page) + 16) as *mut u64).write_volatile(value) };
        let read = |page: usize| unsafe { ((at(page) + 16) as *const u64).read_volatile() };
        write(2, 1);
        write(9, 2);
        write(2, 3);
        assert_eq!(guard_parts(view, view + BLOCK), Some(vec![(block, 1 << 2 | 1 << 9)]));
        write(2, 4);
        assert_eq!(guard_parts(view, view + BLOCK), Some(vec![(block, 1 << 2)]), "written again after the asking");
        assert_eq!((read(2), read(9)), (4, 2));
        // A block that rests leaves its pages open and tells them at each
        // asking; a page written meanwhile is told with them.
        REST_IN_TEST.set(std::time::Duration::from_secs(3600));
        write(5, 5);
        for _ in 0..2 {
            assert_eq!(guard_parts(view, view + BLOCK), Some(vec![(block, 1 << 5)]));
            assert!(writable(at(5)) && !writable(at(6)));
        }
        write(6, 6);
        assert_eq!(guard_parts(view, view + BLOCK), Some(vec![(block, 1 << 5 | 1 << 6)]));
        REST_IN_TEST.set(std::time::Duration::ZERO);
        assert_eq!(guard_parts(view, view + BLOCK), Some(vec![(block, 1 << 5 | 1 << 6)]));
        assert!(!writable(at(5)) && !writable(at(6)));
        assert_eq!(guard_parts(view, view + BLOCK), Some(Vec::new()));
        // Filled: opened whole past the most pages.
        for page in 0..=PAGES_MOST as usize {
            write(page, page as u64);
        }
        assert!((0..PARTS).all(|page| writable(at(page))), "opened whole");
        assert_eq!(guard_parts(view, view + BLOCK), Some(vec![(block, WHOLE)]));
        assert!((0..PARTS).all(|page| !writable(at(page))));
        assert_eq!(guard_parts(view, view + BLOCK), Some(Vec::new()));
        // A kernel write opens it whole: told whole, what faults noted gone.
        write(1, 1);
        writing(at(12), 8);
        assert!(writable(at(12)) && !PARTLY.any(block, block + 1));
        assert_eq!(guard_parts(view, view + BLOCK), Some(vec![(block, WHOLE)]));
        assert_eq!(guard_parts(view, view + BLOCK), Some(Vec::new()));
        PAGES_IN_TEST.set(false);
        drop_views(section, &[view], BLOCK);
    }

    /// Of a page shown at two addresses, guarded together: a write through
    /// one opens the block the whole way, and is told at the other. (Port of
    /// VIctory-SandBar e85017cf's test.)
    #[test]
    fn a_page_of_two_views_is_opened_whole() {
        let _one = crate::watch::test_books::one_at_a_time();
        PAGES_IN_TEST.set(true);
        let (section, one, two) = two_views(BLOCK);
        for view in [one, two] {
            assert_eq!(guard_parts(view, view + BLOCK), Some(vec![(view / BLOCK, WHOLE)]));
        }
        // SAFETY: the second view, opened by the handler.
        unsafe { ((two + 5 * KERNEL_PAGE) as *mut u8).write(1) };
        assert!(writable(two) && !PARTLY.any(two / BLOCK, two / BLOCK + 1), "the whole block");
        assert_eq!(guard_parts(one, one + BLOCK), Some(vec![(one / BLOCK, WHOLE)]));
        assert_eq!(guard_parts(two, two + BLOCK), Some(vec![(two / BLOCK, WHOLE)]));
        PAGES_IN_TEST.set(false);
        drop_views(section, &[one, two], BLOCK);
    }

    /// The runs of a page mask.
    #[test]
    fn part_runs_are_the_runs_of_set_bits() {
        assert_eq!(part_runs(0), vec![]);
        assert_eq!(part_runs(1 << 3), vec![(3, 4)]);
        assert_eq!(part_runs(0b1110_0000_0000_0011), vec![(0, 2), (13, 16)]);
        assert_eq!(part_runs(WHOLE), vec![(0, 16)]);
    }

    use super::test_books::{IN_BOOKS, books};

    /// A view the runtime keeps in its books alone (`VICTORY_SOFT_VIEWS`): a
    /// placeholder to the host. It is guarded in the books, on its own and
    /// as another view of a guarded page, so that both it and that view come
    /// clean; a write told of at it, or through the other view, is reported
    /// at both; and made a view of the host's, it and the other view count
    /// as written, and it is guarded as any view from then on.
    #[test]
    fn a_view_in_the_books_alone_is_guarded_there() {
        let _one = crate::watch::test_books::one_at_a_time();
        use windows_sys::Win32::System::Memory::{
            CreateFileMappingW, FILE_MAP_WRITE, MEM_REPLACE_PLACEHOLDER, MEM_RESERVE_PLACEHOLDER, MEMORY_MAPPED_VIEW_ADDRESS,
            MapViewOfFile, MapViewOfFile3, PAGE_NOACCESS, UnmapViewOfFile, VirtualAlloc2,
        };
        use windows_sys::Win32::System::Threading::GetCurrentProcess;
        const SIZE: usize = 2 * BLOCK;
        books();
        // SAFETY: a fresh placeholder of two blocks, and a pagefile section
        // of two with one view of the host's.
        let (soft, section, real) = unsafe {
            let soft = VirtualAlloc2(
                GetCurrentProcess(),
                std::ptr::null(),
                SIZE,
                MEM_RESERVE | MEM_RESERVE_PLACEHOLDER,
                PAGE_NOACCESS,
                std::ptr::null_mut(),
                0,
            ) as usize;
            assert_ne!(soft, 0);
            let section = CreateFileMappingW(-1isize as _, std::ptr::null(), PAGE_READWRITE, 0, SIZE as u32, std::ptr::null());
            assert!(!section.is_null());
            let real = MapViewOfFile(section, FILE_MAP_WRITE, 0, 0, SIZE).Value as usize;
            assert_ne!(real, 0);
            (soft, section, real)
        };
        // As the runtime tells of them: the one in the books first known as
        // such, then told of as mapped.
        IN_BOOKS.lock().unwrap().push((soft, SIZE, 0));
        title_memory_remapped(soft, SIZE);
        crate::inplace::title_memory_view(soft, SIZE, section as usize, 0);
        title_memory_remapped(real, SIZE);
        crate::inplace::title_memory_view(real, SIZE, section as usize, 0);
        let blocks = |at: usize| vec![at / BLOCK, at / BLOCK + 1];
        let block = |at: usize, k: usize| vec![at / BLOCK + k];
        let none = Some(Vec::new());
        // Guarded in the books: told once, then clean, with the host never
        // asked to protect the placeholder (which it refuses).
        assert_eq!(guard(soft, soft + SIZE), Some(blocks(soft)));
        assert_eq!(guard(soft, soft + SIZE), none);
        assert!(guards().absent.range(soft / BLOCK..soft / BLOCK + 2).next().is_none(), "there, as far as the title goes");
        // The view of the host's comes clean beside it.
        assert_eq!(guard(real, real + SIZE), Some(blocks(real)));
        assert_eq!(guard(real, real + SIZE), none);
        assert_eq!(guard(soft, soft + SIZE), none);
        assert!(!writable(real));
        // A write through the view of the host's: reported at both.
        // SAFETY: the view, read-write once the handler has opened it.
        unsafe { ((real + BLOCK + 8) as *mut u8).write_volatile(1) };
        assert_eq!(guard(soft, soft + SIZE), Some(block(soft, 1)));
        assert_eq!(guard(real, real + SIZE), Some(block(real, 1)));
        assert_eq!(guard(soft, soft + SIZE), none);
        assert_eq!(guard(real, real + SIZE), none);
        // A write the runtime tells of at the view in its books (bytes
        // DirectStorage put into the pages): reported at both.
        writing(soft, BLOCK);
        assert_eq!(guard(real, real + SIZE), Some(block(real, 0)));
        assert_eq!(guard(soft, soft + SIZE), Some(block(soft, 0)));
        assert_eq!(guard(real, real + SIZE), none);
        assert_eq!(guard(soft, soft + SIZE), none);
        // The title's CPU touched it: the runtime maps it, read-write, and
        // tells. Both views count as written, whatever was written.
        // SAFETY: the placeholder takes a view of the section.
        let view = unsafe {
            MapViewOfFile3(section, GetCurrentProcess(), soft as *const _, 0, SIZE, MEM_REPLACE_PLACEHOLDER, PAGE_READWRITE, std::ptr::null_mut(), 0)
        };
        assert_eq!(view.Value as usize, soft);
        IN_BOOKS.lock().unwrap().retain(|view| view.0 != soft);
        title_memory_made_real(soft, SIZE);
        assert!(writable(soft));
        assert_eq!(guard(real, real + SIZE), Some(blocks(real)));
        assert_eq!(guard(soft, soft + SIZE), Some(blocks(soft)));
        assert_eq!(guard(real, real + SIZE), none);
        // A view as any other now: read-only by our hand, and a write
        // through it faults and is reported at both.
        assert!(!writable(soft));
        // SAFETY: the view, read-write once the handler has opened it.
        unsafe { ((soft + 8) as *mut u8).write_volatile(2) };
        assert_eq!(guard(real, real + SIZE), Some(block(real, 0)));
        assert_eq!(guard(soft, soft + SIZE), Some(block(soft, 0)));
        // SAFETY: the bytes went into the section's page.
        assert_eq!(unsafe { ((real + 8) as *const u8).read_volatile() }, 2);
        for at in [soft, real] {
            title_memory_remapped(at, SIZE);
            // SAFETY: our views.
            unsafe { UnmapViewOfFile(MEMORY_MAPPED_VIEW_ADDRESS { Value: at as *mut _ }) };
        }
        // SAFETY: the section's last reference.
        unsafe { windows_sys::Win32::Foundation::CloseHandle(section) };
    }

    /// A write of the runtime's own, told at one view of the pages
    /// (`writing`): the other views' next checks report the pages written.
    #[test]
    fn a_write_told_at_one_view_is_reported_at_the_others() {
        let _one = crate::watch::test_books::one_at_a_time();
        const SIZE: usize = 2 * BLOCK;
        let (section, guarded, other) = two_views(SIZE);
        let pages = |block: usize| (guarded + block * BLOCK) / PAGE;
        assert_eq!(guard(guarded, guarded + SIZE), Some(vec![pages(0), pages(1)]));
        assert_eq!(guard(guarded, guarded + SIZE), Some(Vec::new()), "nothing written yet");
        writing(other + BLOCK, BLOCK);
        assert_eq!(guard(guarded, guarded + SIZE), Some(vec![pages(1)]));
        assert_eq!(guard(guarded, guarded + SIZE), Some(Vec::new()));
        // Half a page and the next: both blocks, not just the first's.
        writing(other + BLOCK / 2, BLOCK);
        assert_eq!(guard(guarded, guarded + SIZE), Some(vec![pages(0), pages(1)]));
        drop_views(section, &[guarded, other], SIZE);
    }

    /// Both views of the pages are checked, each for a copy of its own
    /// (the title shows one physical page at several addresses, and each
    /// address has its host copy): a write through either is reported at
    /// both, whichever is checked first. Guarding the pages for the first
    /// view's check must not note the second view clean, or its copy would
    /// keep the bytes from before the write.
    #[test]
    fn a_write_is_reported_at_every_checked_view() {
        let _one = crate::watch::test_books::one_at_a_time();
        const SIZE: usize = 2 * BLOCK;
        let (section, one, two) = two_views(SIZE);
        let pages = |view: usize, block: usize| (view + block * BLOCK) / PAGE;
        assert_eq!(guard(one, one + SIZE), Some(vec![pages(one, 0), pages(one, 1)]));
        assert_eq!(guard(two, two + SIZE), Some(vec![pages(two, 0), pages(two, 1)]), "the second view's first check");
        assert_eq!(guard(one, one + SIZE), Some(Vec::new()), "nothing written yet");
        assert_eq!(guard(two, two + SIZE), Some(Vec::new()), "nothing written yet");
        // SAFETY: the second view, read-write once the handler has opened it.
        unsafe { ((two + BLOCK + 8) as *mut u8).write(1) };
        assert_eq!(guard(one, one + SIZE), Some(vec![pages(one, 1)]));
        assert_eq!(guard(two, two + SIZE), Some(vec![pages(two, 1)]), "written through this view, checked second");
        // SAFETY: the first view, as above.
        unsafe { ((one + 8) as *mut u8).write(1) };
        assert_eq!(guard(two, two + SIZE), Some(vec![pages(two, 0)]));
        assert_eq!(guard(one, one + SIZE), Some(vec![pages(one, 0)]), "written through this view, checked second");
        assert_eq!(guard(one, one + SIZE), Some(Vec::new()));
        assert_eq!(guard(two, two + SIZE), Some(Vec::new()));
        drop_views(section, &[one, two], SIZE);
    }

    /// A write opens the view it goes through and no other: the others stay
    /// read-only, are told as written, and take writes of their own.
    #[test]
    fn a_write_opens_the_view_it_goes_through() {
        let _one = crate::watch::test_books::one_at_a_time();
        let (section, one, two) = two_views(BLOCK);
        let page = |view: usize| view / PAGE;
        for view in [one, two] {
            assert_eq!(guard(view, view + BLOCK), Some(vec![page(view)]));
        }
        // SAFETY (all): a view, opened by the handler.
        unsafe { ((two + 8) as *mut u8).write(1) };
        assert!(writable(two) && !writable(one));
        unsafe { ((one + 8) as *mut u8).write(1) };
        assert!(writable(two) && writable(one));
        assert_eq!(guard(one, one + BLOCK), Some(vec![page(one)]));
        assert_eq!(guard(two, two + BLOCK), Some(vec![page(two)]));
        // Written at the view that was left as it was, after the other.
        unsafe { ((two + 8) as *mut u8).write(1) };
        assert_eq!(guard(one, one + BLOCK), Some(vec![page(one)]), "not clean, though never opened");
        assert!(!writable(two) && !writable(one));
        assert_eq!(guard(two, two + BLOCK), Some(vec![page(two)]));
        assert_eq!(guard(one, one + BLOCK), Some(Vec::new()));
        // Of a page that was told at one view, a kernel write to the other
        // finds it open.
        unsafe { ((two + 8) as *mut u8).write(1) };
        assert!(!writable(one));
        writing(one, 8);
        assert!(writable(one));
        drop_views(section, &[one, two], BLOCK);
    }

    /// A block the title has just written is not made read-only, and is told
    /// as written at each asking, at every view of it, until it has rested.
    #[test]
    fn a_block_just_written_rests() {
        let _one = crate::watch::test_books::one_at_a_time();
        let (section, one, two) = two_views(BLOCK);
        let page = one / PAGE;
        let rests = |rests: bool| REST_IN_TEST.set(std::time::Duration::from_secs(if rests { 3600 } else { 0 }));
        assert_eq!(guard(one, one + BLOCK), Some(vec![page]));
        assert_eq!(guard(one, one + BLOCK), Some(Vec::new()));
        rests(true);
        assert_eq!(guard(one, one + BLOCK), Some(Vec::new()), "nothing written: as it was");
        // SAFETY (all): a view, opened by the handler.
        unsafe { ((two + 8) as *mut u8).write(1) };
        for _ in 0..3 {
            assert_eq!(guard(one, one + BLOCK), Some(vec![page]));
            assert!(writable(two), "no fault for the next write");
            assert!(writes(two, two + BLOCK, true).is_some() && !published(two, two + BLOCK) && !published(one, one + BLOCK));
            unsafe { ((two + 8) as *mut u8).write(1) };
        }
        rests(false);
        assert_eq!(guard(one, one + BLOCK), Some(vec![page]));
        assert!(!writable(two) && !writable(one));
        assert_eq!(guard(one, one + BLOCK), Some(Vec::new()));
        drop_views(section, &[one, two], BLOCK);
    }

    /// A block written again soon after it rested ([`hot`]) rests longer: no
    /// fault for its writes meanwhile, told as written at each asking, at
    /// every view, and guarded again when that is over.
    #[test]
    fn a_block_written_again_and_again_rests_longer() {
        let _one = crate::watch::test_books::one_at_a_time();
        const KEEP: std::time::Duration = std::time::Duration::from_millis(300);
        let (section, one, two) = two_views(BLOCK);
        let page = |view: usize| view / PAGE;
        HOT_IN_TEST.set(KEEP);
        for view in [one, two, one, two] {
            assert!(writes(view, view + BLOCK, true).is_some());
        }
        assert_eq!(guard(one, one + BLOCK), Some(Vec::new()));
        // (Not opened lately as far as the guards know: another test's
        // memory may have been at the address.)
        guards().opened.remove(&(two / BLOCK));
        // SAFETY (all): a view, opened by the handler.
        unsafe { ((two + 8) as *mut u8).write(1) };
        // The first time: guarded again at the next asking (no rest here).
        assert_eq!(guard(two, two + BLOCK), Some(vec![page(two)]));
        assert!(!writable(two));
        // Written again: it rests.
        unsafe { ((two + 8) as *mut u8).write(2) };
        for _ in 0..3 {
            assert_eq!(guard(two, two + BLOCK), Some(vec![page(two)]));
            assert_eq!(guard(one, one + BLOCK), Some(vec![page(one)]), "the other view is not clean while it rests");
            assert!(writable(two) && !writable(one), "no fault for the next write");
            unsafe { ((two + 8) as *mut u8).write(3) };
        }
        std::thread::sleep(KEEP + std::time::Duration::from_millis(50));
        HOT_IN_TEST.set(std::time::Duration::ZERO);
        assert_eq!(guard(two, two + BLOCK), Some(vec![page(two)]));
        assert_eq!(guard(one, one + BLOCK), Some(vec![page(one)]));
        assert!(!writable(two) && !writable(one));
        assert_eq!(guard(two, two + BLOCK), Some(Vec::new()));
        assert_eq!(guard(one, one + BLOCK), Some(Vec::new()));
        drop_views(section, &[one, two], BLOCK);
    }

    /// What is put in beside a guard is told at every view, once, and the
    /// block stays read-only; until it has had its share.
    #[test]
    fn what_the_title_puts_in_beside_a_guard_is_told() {
        let _one = crate::watch::test_books::one_at_a_time();
        let (section, one, two) = two_views(BLOCK);
        crate::title_memory_section(section, BLOCK as u64, true);
        let page = |view: usize| view / PAGE;
        for view in [one, two] {
            assert_eq!(guard(view, view + BLOCK), Some(vec![page(view)]));
        }
        assert!(writes(one, one + BLOCK, true).is_some() && writes(two, two + BLOCK, true).is_some());
        put_count(one / BLOCK).store(0, std::sync::atomic::Ordering::Relaxed);
        let put = |byte: u8| loop {
            // SAFETY: a byte of the section's only page.
            let done = put_beside(one / BLOCK, 1, |delta| unsafe { ((one + 100).wrapping_add(delta) as *mut u8).write(byte) });
            // (Other tests hold changes of mapping.)
            if done != Beside::Cannot {
                return done;
            }
        };
        for round in 1..4 {
            assert_eq!(put(round), Beside::Done);
            // SAFETY: the view the title reads it by.
            assert_eq!(unsafe { ((two + 100) as *const u8).read_volatile() }, round);
            assert!(!writable(one) && !writable(two) && !published(one, one + BLOCK) && !published(two, two + BLOCK));
            for view in [two, one] {
                assert_eq!(guard(view, view + BLOCK), Some(vec![page(view)]));
                assert_eq!(guard(view, view + BLOCK), Some(Vec::new()));
            }
        }
        for _ in 0..crate::titlewrite::MOST {
            assert_eq!(put(9), Beside::Done);
        }
        assert_eq!(put(9), Beside::Full);
        // A refresh between gives it its share again.
        assert_eq!(guard(one, one + BLOCK), Some(vec![page(one)]));
        assert_eq!(put(9), Beside::Done);
        // Opened by a fault, it is told by that.
        assert_eq!(guard(one, one + BLOCK), Some(vec![page(one)]));
        // SAFETY: a view, opened by the handler.
        unsafe { ((one + 8) as *mut u8).write(1) };
        assert_eq!(put_beside(one / BLOCK, 1, |_| panic!("it is not guarded")), Beside::Cannot);
        assert_eq!(guard(one, one + BLOCK), Some(vec![page(one)]));
        assert_eq!(guard(one, one + BLOCK), Some(Vec::new()));
        drop_views(section, &[one, two], BLOCK);
        crate::title_memory_section_gone(section);
    }

    /// Stores that fault, and copies, as the title makes them: what is there
    /// after, the block's guard and what the next asking says.
    #[test]
    fn stores_and_copies_of_the_title_leave_the_guard() {
        let _one = crate::watch::test_books::one_at_a_time();
        use std::sync::atomic::{AtomicU32, Ordering};
        unsafe extern "system-unwind" fn real(to: *mut u8, from: *const u8, n: usize) -> *mut u8 {
            // SAFETY: by the caller.
            unsafe { std::ptr::copy(from, to, n) };
            to
        }
        const SIZE: usize = 2 * BLOCK;
        let (section, one, two) = two_views(SIZE);
        crate::title_memory_section(section, SIZE as u64, true);
        let pages = |view: usize| vec![view / PAGE, view / PAGE + 1];
        assert_eq!(guard(one, one + SIZE), Some(pages(one)));
        assert_eq!(guard(two, two + SIZE), Some(pages(two)));
        let copy = crate::titlewrite::import("memcpy", real as *const () as usize);
        crate::titlewrite::ON_IN_TEST.set(true);
        let copy = if copy == real as *const () as usize {
            crate::titlewrite::copy_for_test(real as *const () as usize)
        } else {
            copy
        };
        // SAFETY: of that signature.
        let copy: unsafe extern "system-unwind" fn(*mut u8, *const u8, usize) -> *mut u8 = unsafe { std::mem::transmute(copy) };
        // No change of mapping meanwhile but the other tests' moments of it:
        // a store that meets one opens the block, as before.
        let mut kept = 0;
        let quiet = || {
            while title_memory_reading_now().is_none() {
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
        };
        for round in 1..200u32 {
            quiet();
            // SAFETY (all): words of the view.
            unsafe { ((one + 64) as *mut u32).write_volatile(round) };
            let was = unsafe { AtomicU32::from_ptr((two + 64) as *mut u32) }.fetch_sub(1, Ordering::SeqCst);
            assert_eq!((was, unsafe { ((one + 64) as *const u32).read_volatile() }), (round, round - 1));
            let bytes = vec![round as u8; 3000 + round as usize];
            // Over the end of the first block.
            assert_eq!(unsafe { copy((one + BLOCK - 1000) as *mut u8, bytes.as_ptr(), bytes.len()) } as usize, one + BLOCK - 1000);
            let there = unsafe { std::slice::from_raw_parts((two + BLOCK - 1000) as *const u8, bytes.len()) };
            assert!(there == bytes && unsafe { ((two + BLOCK + 2000 + round as usize) as *const u8).read_volatile() } != round as u8);
            kept += usize::from(!writable(one) && !writable(two));
            for view in [one, two] {
                assert_eq!(guard(view, view + SIZE), Some(pages(view)), "round {round}");
                assert_eq!(guard(view, view + SIZE), Some(Vec::new()), "round {round}");
            }
        }
        assert!(kept > 10, "the guard stayed {kept} times: {:?}", crate::titlewrite::DONE);
        // What is there already is not written: nothing to tell.
        for k in 0..10 {
            // SAFETY (all): as above.
            unsafe { ((one + 64) as *mut u32).write_volatile(198) };
            let same = unsafe { std::slice::from_raw_parts((one + BLOCK - 900) as *const u8, 1500) }.to_vec();
            unsafe { copy((one + BLOCK - 900) as *mut u8, same.as_ptr(), same.len()) };
            assert!(!writable(one) && !writable(two), "{k}");
        }
        assert_eq!(guard(one, one + SIZE), Some(Vec::new()));
        // Many stores to a block: it is opened.
        quiet();
        for k in 0..20 {
            unsafe { ((one + 128 + k * 4) as *mut u32).write_volatile(7) };
        }
        assert!(writable(one));
        crate::titlewrite::ON_IN_TEST.set(false);
        drop_views(section, &[one, two], SIZE);
        crate::title_memory_section_gone(section);
    }

    /// Of a page taken before, what is taken again is the kernel's pages
    /// written since; where they are not known, all of it.
    #[test]
    fn what_is_taken_again_is_what_was_written() {
        let _one = crate::watch::test_books::one_at_a_time();
        // SAFETY: a fresh write-watched allocation, freed at the end.
        let p = unsafe {
            VirtualAlloc(std::ptr::null(), 4 * PAGE, MEM_RESERVE | MEM_COMMIT | MEM_WRITE_WATCH, PAGE_READWRITE)
        } as usize;
        assert_ne!(p, 0);
        let write = |at: usize| {
            // SAFETY: committed pages of ours.
            unsafe { ((p + at) as *mut u8).write_volatile(1) }
        };
        let tracked = track(p, 4 * PAGE, false).expect("watched");
        // (Other tests' memory was here.)
        (0..4).for_each(|page| write(page * PAGE + 5));
        assert_eq!(tracked.take(p, p + 4 * PAGE), [(p, p + 4 * PAGE)], "never taken");
        assert!(tracked.take(p, p + 4 * PAGE).is_empty());
        write(PAGE + 5000);
        write(PAGE + 8192);
        write(PAGE + 65535);
        write(2 * PAGE);
        assert_eq!(
            tracked.take(p, p + 4 * PAGE),
            [(p + PAGE + 4096, p + PAGE + 3 * 4096), (p + 2 * PAGE - 4096, p + 2 * PAGE + 4096)]
        );
        write(2 * PAGE + 70);
        // Two askings' writes are in what is taken after both.
        assert!(writes(p, p + 4 * PAGE, false).is_some());
        write(2 * PAGE + 9000);
        assert_eq!(tracked.take(p, p + 4 * PAGE), [(p + 2 * PAGE, p + 2 * PAGE + 4096), (p + 2 * PAGE + 8192, p + 2 * PAGE + 12288)]);
        // SAFETY: our allocation.
        unsafe { VirtualFree(p as *mut _, 0, MEM_RELEASE) };
    }

    /// The frames pages were last landed in.
    #[test]
    fn landed_pages_are_known_by_their_frame() {
        let _one = crate::watch::test_books::one_at_a_time();
        static LANDED: Landed = Landed([const { std::sync::atomic::AtomicPtr::new(std::ptr::null_mut()) }; Landed::PIECES]);
        let landed = &LANDED;
        for page in [0, 5, Landed::PAGES - 1, Landed::PAGES, 7 * Landed::PAGES + 3] {
            assert!(!landed.since(page, 0, 100));
            landed.note(page, 100);
            assert!(landed.since(page, 100, 100) && landed.since(page, 0, 100) && landed.since(page, 90, 110));
            assert!(!landed.since(page, 101, 110));
            landed.note(page, 0x1_0000_0005);
            assert!(landed.since(page, 0x1_0000_0000, 0x1_0000_0007) && !landed.since(page, 0x1_0000_0006, 0x1_0000_0007));
            assert!(!landed.since(page + 1, 0, 0x1_0000_0007));
        }
        landed.note(usize::MAX / 4096, 1);
        assert!(!landed.since(usize::MAX / 4096, 0, 1));
    }

    /// The set of blocks against another of the same.
    #[test]
    fn blocks_are_a_set() {
        let _one = crate::watch::test_books::one_at_a_time();
        let (mut set, mut other) = (Blocks::new(), BTreeSet::new());
        let mut seed = 1u64;
        let mut next = |n: usize| {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            (seed >> 33) as usize % n
        };
        for round in 0..40_000u32 {
            // About the ends of pieces and words.
            let block = [0, 63, Blocks::IN_PIECE, 3 * Blocks::IN_PIECE - 70][next(4)] + next(140);
            if next(3) == 0 {
                assert_eq!(set.remove(block), other.remove(&block));
            } else {
                assert_eq!(set.insert(block), other.insert(block));
            }
            assert_eq!(set.contains(block), other.contains(&block));
            if round.is_multiple_of(64) {
                let a = [0, 63, Blocks::IN_PIECE, 3 * Blocks::IN_PIECE - 70][next(4)] + next(140);
                let b = a + [next(10), next(300), 2 * Blocks::IN_PIECE + next(100)][next(3)];
                assert!(set.range(a..b).eq(other.range(a..b).copied()), "{a}..{b}");
                assert!(set.range(a..).eq(other.range(a..).copied()) && set.range(..).eq(other.iter().copied()));
                assert!(set.range(a..=b).eq(other.range(a..=b).copied()));
                assert_eq!(set.len(), other.len());
            }
        }
        assert_eq!(set.range(5..usize::MAX).next(), other.range(5..).next().copied());
    }

    /// What is known of a block by its bit is so at every view of its page:
    /// the write through one takes the bits of all.
    #[test]
    fn bits_go_at_every_view() {
        let _one = crate::watch::test_books::one_at_a_time();
        const SIZE: usize = 2 * BLOCK;
        let (section, one, two) = two_views(SIZE);
        let ask = |at: usize| writes(at, at + SIZE, true).expect("a view");
        for at in [one, two, one, two] {
            ask(at);
        }
        assert!(published(one, one + SIZE) && published(two, two + SIZE));
        let (before, _) = ask(two);
        // SAFETY: the first view, opened by the handler.
        unsafe { ((one + BLOCK + 8) as *mut u8).write(1) };
        assert!(published(one, one + BLOCK) && published(two, two + BLOCK), "the other block is as it was");
        assert!(!published(one + BLOCK, one + SIZE) && !published(two + BLOCK, two + SIZE));
        let told = |at: usize| ask(at).1.iter().find(|w| w.0 == (at + BLOCK) / PAGE).map_or(0, |w| w.1);
        assert!(told(two) > before && told(one) > before);
        drop_views(section, &[one, two], SIZE);
    }

    /// While the kernel writes through one view, the same page at another
    /// is told as written at every asking, and the first is not guarded.
    #[test]
    fn what_the_kernel_writes_through_is_not_guarded_for_another_view() {
        let _one = crate::watch::test_books::one_at_a_time();
        let (section, one, two) = two_views(BLOCK);
        let page = one / PAGE;
        assert_eq!(guard(one, one + BLOCK), Some(vec![page]));
        assert_eq!(guard(one, one + BLOCK), Some(Vec::new()));
        let writing = kernel_writing(two, 100);
        for _ in 0..3 {
            assert_eq!(guard(one, one + BLOCK), Some(vec![page]), "the kernel may be writing it");
            assert!(writable(two));
        }
        assert!(!written_since_taken(one, 8), "by whom is not known");
        drop(writing);
        assert_eq!(guard(one, one + BLOCK), Some(vec![page]));
        assert!(!writable(two));
        assert_eq!(guard(one, one + BLOCK), Some(Vec::new()));
        // SAFETY: opened by the handler.
        unsafe { ((two + 8) as *mut u8).write(1) };
        assert_eq!(guard(one, one + BLOCK), Some(vec![page]));
        drop_views(section, &[one, two], BLOCK);
    }

    /// What shaders wrote, put in past the guards and told at one view, is
    /// told at the others, whose copies have not got it; and so is what we
    /// wrote while a submission's one asking stands.
    #[test]
    fn what_is_put_in_beside_the_guards_is_told_at_every_view() {
        let _one = crate::watch::test_books::one_at_a_time();
        let (section, one, two) = two_views(BLOCK);
        writes(two, two + BLOCK, true).expect("a view");
        let (before, _) = writes(two, two + BLOCK, true).expect("a view");
        assert!(published(two, two + BLOCK));
        landed_beside(&[one / 4096 + 3], &[(one + 3 * 4096, 16)]);
        let (_, told) = writes(two, two + BLOCK, true).expect("a view");
        assert!(told.iter().any(|w| w.0 == two / PAGE && w.1 > before), "{told:?} after {before}");
        assert!(landed_lately(two + 3 * 4096, 16, 1) && !landed_lately(two + 4 * 4096, 16, 1));
        drop_views(section, &[one, two], BLOCK);
    }

    /// A view is cut in two by the runtime: until that is done, its pages
    /// count as written wherever else they are shown.
    #[test]
    fn a_view_being_split_leaves_its_pages_unguarded_elsewhere() {
        let _one = crate::watch::test_books::one_at_a_time();
        const SIZE: usize = 3 * BLOCK;
        let (section, one, two) = two_views(SIZE);
        let pages: Vec<usize> = (0..3).map(|k| one / PAGE + k).collect();
        assert_eq!(guard(one, one + SIZE), Some(pages.clone()));
        assert_eq!(guard(one, one + SIZE), Some(Vec::new()));
        let changing = title_memory_remapping();
        title_memory_splitting(two, SIZE);
        title_memory_unmapping(two, SIZE);
        for _ in 0..2 {
            assert_eq!(guard(one, one + SIZE), Some(pages.clone()), "written through the part that stays");
        }
        // The first and last page stay mapped.
        for k in [0, 2] {
            title_memory_remapped(two + k * BLOCK, BLOCK);
            crate::inplace::title_memory_view(two + k * BLOCK, BLOCK, section, (k * BLOCK) as u64);
        }
        drop(changing);
        assert_eq!(guard(one, one + SIZE), Some(pages));
        assert_eq!(guard(one, one + SIZE), Some(Vec::new()));
        assert!(!writable(two) && writable(two + BLOCK) && !writable(two + 2 * BLOCK));
        drop_views(section, &[one, two], SIZE);
    }

    /// A page shown in more than `MANY_VIEWS` views is guarded at each by
    /// itself: the others stay writable, and nothing looks through them all.
    #[test]
    fn a_page_of_many_views_is_guarded_one_view_at_a_time() {
        let _one = crate::watch::test_books::one_at_a_time();
        let (section, one, two) = two_views(BLOCK);
        let filler = one + (1 << 45);
        for n in 0..MANY_VIEWS {
            crate::inplace::title_memory_view(filler + n * BLOCK, BLOCK, section, 0);
        }
        assert_eq!(guard(one, one + BLOCK), Some(vec![one / PAGE]));
        assert!(writable(two), "another view of it is left alone");
        // SAFETY: the guarded view, opened by the handler.
        unsafe { ((one + 8) as *mut u8).write(1) };
        assert_eq!(guard(one, one + BLOCK), Some(vec![one / PAGE]));
        title_memory_remapped(filler, MANY_VIEWS * BLOCK);
        drop_views(section, &[one, two], BLOCK);
    }

    /// A write or mapping that runs past the end of the address space (a
    /// title's `fread` with a huge count) covers up to the end; the sum used
    /// to overflow. Up there no test has guarded blocks.
    #[test]
    fn ranges_past_the_address_space_end_do_not_overflow() {
        let _one = crate::watch::test_books::one_at_a_time();
        let top = usize::MAX - 16;
        writing(top, PAGE);
        title_memory_remapped(top, usize::MAX);
    }

    /// The tests above whose writes fault, with faults that take no lock
    /// (`VICTORY_FAULT_UNLOCKED`): every asking says what it said. (Not
    /// `what_the_kernel_writes_through_is_not_guarded_for_another_view` nor
    /// `a_range_that_begins_in_an_unmapped_block_is_guarded`: run this late,
    /// while the tests of many askers change mappings, their first asking
    /// meets another test's change at an address used again now and then:
    /// 4 and 1 of 100 runs failed so, and with every fault under the lock
    /// 2 and 0.)
    #[test]
    fn faults_that_take_no_lock_tell_the_same() {
        let _one = crate::watch::test_books::one_at_a_time();
        UNLOCKED_IN_TEST.set(true);
        a_write_through_another_view_is_reported_at_the_guarded_one();
        a_write_is_reported_at_every_checked_view();
        a_write_opens_the_view_it_goes_through();
        a_block_just_written_rests();
        what_the_title_puts_in_beside_a_guard_is_told();
        stores_and_copies_of_the_title_leave_the_guard();
        bits_go_at_every_view();
        a_page_of_many_views_is_guarded_one_view_at_a_time();
        UNLOCKED_IN_TEST.set(false);
    }

    /// A fault that takes no lock opens the view it came through, and tells
    /// the page's other views as written: by their bits at once, and at
    /// every asking until the next holder of the guards' lock has settled
    /// it, which leaves no bit of it behind. Neither view is guarded again
    /// before that.
    #[test]
    fn a_fault_that_takes_no_lock_is_settled_by_the_next_holder() {
        let _one = crate::watch::test_books::one_at_a_time();
        let (section, one, two) = two_views(BLOCK);
        let block = |view: usize| view / BLOCK;
        for view in [one, two, one, two] {
            assert!(writes(view, view + BLOCK, true).is_some());
        }
        assert!(published(one, one + BLOCK) && published(two, two + BLOCK));
        UNLOCKED_IN_TEST.set(true);
        // SAFETY: a view, opened by the handler.
        unsafe { ((two + 8) as *mut u8).write(1) };
        UNLOCKED_IN_TEST.set(false);
        assert!(writable(two) && !writable(one));
        assert!(!published(one, one + BLOCK) && !published(two, two + BLOCK));
        {
            // Settled by whoever took the lock first: this, or another
            // test's thread.
            let g = guards();
            assert!(!unsettled(block(one), block(one) + 1) && !unsettled(block(two), block(two) + 1));
            assert!(!g.protected.contains(block(two)) && !g.clean.contains(block(two)) && !g.clean.contains(block(one)));
            assert!(g.protected.contains(block(one)) && !PROTECTED.any(block(two), block(two) + 1));
        }
        assert_eq!(guard(one, one + BLOCK), Some(vec![block(one)]));
        assert_eq!(guard(two, two + BLOCK), Some(vec![block(two)]));
        assert!(!writable(two) && !writable(one));
        assert_eq!(guard(one, one + BLOCK), Some(Vec::new()));
        assert_eq!(guard(two, two + BLOCK), Some(Vec::new()));
        drop_views(section, &[one, two], BLOCK);
    }

    /// What the holders of the lock do with a block a fault is opening
    /// without it, before that is settled: it is told as written and left as
    /// it is, and another view of its page is not counted read-only for it,
    /// nor noted clean or published. Settled, all is as after a fault.
    #[test]
    fn an_unsettled_block_is_told_and_left_alone() {
        let _one = crate::watch::test_books::one_at_a_time();
        use std::sync::atomic::Ordering::SeqCst;
        let (section, one, two) = two_views(BLOCK);
        let block = |view: usize| view / BLOCK;
        assert_eq!(guard(one, one + BLOCK), Some(vec![block(one)]));
        assert_eq!(guard(two, two + BLOCK), Some(vec![block(two)]));
        // As the fault does it, up to where it changes the protection.
        assert!(!OPENING.swap_on(block(two)));
        for view in [one, two] {
            BESIDE.set(block(view));
            PUBLISHED.clear(block(view));
        }
        TOLD.set(block(one));
        for _ in 0..2 {
            assert_eq!(guard(one, one + BLOCK), Some(vec![block(one)]));
            assert_eq!(guard(two, two + BLOCK), Some(vec![block(two)]));
            assert!(writes(one, one + BLOCK, true).is_some() && !published(one, one + BLOCK));
            assert!(writes(two, two + BLOCK, true).is_some() && !published(two, two + BLOCK));
            assert!(!writable(two) && !writable(one), "nothing changed");
        }
        assert!(!protect_alias(&mut guards(), block(two)), "being opened: no guard for another view");
        // The rest of the fault: the view is writable, and the next holder of
        // the lock settles it.
        let mut old = 0;
        // SAFETY: a block we made read-only.
        unsafe { windows_sys::Win32::System::Memory::VirtualProtect(two as *const _, BLOCK, PAGE_READWRITE, &mut old) };
        {
            let mut opened = OPENED.lock().unwrap();
            opened.push(Opened { block: block(two), at: std::time::Instant::now(), others: vec![block(one)], hot: None });
            TO_SETTLE.store(opened.len(), SeqCst);
        }
        assert_eq!(guard(one, one + BLOCK), Some(vec![block(one)]));
        assert!(!unsettled(block(one), block(one) + 1) && !unsettled(block(two), block(two) + 1));
        assert_eq!(guard(two, two + BLOCK), Some(vec![block(two)]));
        assert!(!writable(two) && !writable(one));
        assert_eq!(guard(one, one + BLOCK), Some(Vec::new()));
        assert_eq!(guard(two, two + BLOCK), Some(Vec::new()));
        drop_views(section, &[one, two], BLOCK);
    }

    /// Threads write the same guarded blocks at once, through both views of
    /// their pages, most with faults that take no lock: one opens a block, the
    /// others go on behind it, and the asking at each view after the writes
    /// tells them.
    #[test]
    fn faults_at_once_on_one_block_all_go_on() {
        let _one = crate::watch::test_books::one_at_a_time();
        const THREADS: usize = 8;
        const ROUNDS: usize = 100;
        let (section, one, two) = two_views(2 * BLOCK);
        let barrier = std::sync::Barrier::new(THREADS + 1);
        let mut missed = None;
        std::thread::scope(|s| {
            for t in 0..THREADS {
                let barrier = &barrier;
                s.spawn(move || {
                    UNLOCKED_IN_TEST.set(t % 4 != 3);
                    for round in 0..ROUNDS {
                        barrier.wait();
                        let view = if (round + t) % 3 == 0 { two } else { one };
                        // SAFETY: a word of a view, this thread's own.
                        unsafe { ((view + round % 2 * BLOCK + t * 8) as *mut u64).write_volatile(round as u64) };
                        barrier.wait();
                    }
                });
            }
            let mut last = [[0u64; 2]; 2];
            for round in 0..ROUNDS {
                barrier.wait();
                barrier.wait();
                let k = round % 2;
                for (v, view) in [one, two].into_iter().enumerate() {
                    let (now, written) = writes(view, view + 2 * BLOCK, true).expect("a view");
                    let number = written.iter().find(|w| w.0 == view / PAGE + k).map_or(0, |w| w.1);
                    // (Not asserted here: the writers would wait at the
                    // barrier for good.)
                    if number <= last[v][k] && missed.is_none() {
                        missed = Some(format!("round {round}, view {v}: {number} is not after {}", last[v][k]));
                    }
                    last[v] = [now; 2];
                }
            }
        });
        assert_eq!(missed, None);
        drop_views(section, &[one, two], 2 * BLOCK);
    }
}

#[cfg(test)]
mod mapping_tests {
    use super::{title_memory_reading, title_memory_remapping};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, mpsc};
    use std::time::Duration;

    /// A change of mapping waits for a read in place that is under way, and
    /// a read in place waits for a change of mapping.
    #[test]
    fn reads_in_place_and_remappings_wait_for_each_other() {
        let _one = crate::watch::test_books::one_at_a_time();
        // A reader holds; the change does not begin until it lets go.
        let changed = Arc::new(AtomicBool::new(false));
        let reading = title_memory_reading();
        let (began, wait) = mpsc::channel();
        let change = {
            let changed = changed.clone();
            std::thread::spawn(move || {
                began.send(()).unwrap();
                let _changing = title_memory_remapping();
                changed.store(true, Ordering::SeqCst);
            })
        };
        wait.recv().unwrap();
        std::thread::sleep(Duration::from_millis(100));
        assert!(!changed.load(Ordering::SeqCst), "the mapping changed under a read in place");
        drop(reading);
        change.join().unwrap();
        assert!(changed.load(Ordering::SeqCst));
        // A change holds; the read does not begin until it is done.
        let read = Arc::new(AtomicBool::new(false));
        let changing = title_memory_remapping();
        let (began, wait) = mpsc::channel();
        let reader = {
            let read = read.clone();
            std::thread::spawn(move || {
                began.send(()).unwrap();
                let _reading = title_memory_reading();
                read.store(true, Ordering::SeqCst);
            })
        };
        wait.recv().unwrap();
        std::thread::sleep(Duration::from_millis(100));
        assert!(!read.load(Ordering::SeqCst), "a read in place began during a change of mapping");
        drop(changing);
        reader.join().unwrap();
        assert!(read.load(Ordering::SeqCst));
    }
}

#[cfg(test)]
mod many_askers_tests {
    use super::{PAGE, writes};
    use windows_sys::Win32::System::Memory::*;

    /// Threads that write pages and ask about overlapping ranges at the same
    /// time: whoever wrote a page before asking is told of that write (by
    /// its own asking or by one that took the kernel's answer before it).
    #[test]
    fn no_write_is_lost_between_askers() {
        let _one = crate::watch::test_books::one_at_a_time();
        const MEM_WRITE_WATCH: u32 = 0x20_0000;
        const PAGES: usize = 48;
        const THREADS: usize = 8;
        // SAFETY: a reservation of our own, freed at the end.
        let at = unsafe {
            VirtualAlloc(std::ptr::null(), PAGES * PAGE, MEM_RESERVE | MEM_COMMIT | MEM_WRITE_WATCH, PAGE_READWRITE)
        } as usize;
        assert!(at != 0 && at.is_multiple_of(PAGE));
        std::thread::scope(|s| {
            for t in 0..THREADS {
                s.spawn(move || {
                    let mut last = [0u64; PAGES];
                    let mut seed = t as u64 * 7919 + 1;
                    let mut next = |n: usize| {
                        seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
                        (seed >> 33) as usize % n
                    };
                    for _ in 0..4000 {
                        let page = next(PAGES);
                        let from = page - next(page.min(12) + 1);
                        let to = page + 1 + next((PAGES - page).min(12));
                        // SAFETY: committed memory of ours; what the racing
                        // writers leave in it does not matter.
                        unsafe { ((at + page * PAGE + t * 8) as *mut u64).write_volatile(1) };
                        let (now, written) = writes(at + from * PAGE, at + to * PAGE, false).expect("write-watched");
                        let number = written.iter().find(|w| w.0 == at / PAGE + page).map_or(0, |w| w.1);
                        assert!(number > last[page], "page {page}: {number} is not after {}", last[page]);
                        for l in &mut last[from..to] {
                            *l = now;
                        }
                    }
                });
            }
        });
        // SAFETY: the reservation made above.
        unsafe { VirtualFree(at as *mut _, 0, MEM_RELEASE) };
    }

    /// The same of view memory, which is guarded: what its bits answer
    /// misses no write either, however often blocks are opened and guarded
    /// again between.
    #[test]
    fn no_write_to_views_is_lost_between_askers() {
        let _one = crate::watch::test_books::one_at_a_time();
        writes_to_views_are_not_lost::<1>(0, 0);
    }

    /// The same with batched guards ([`super::guard_ahead`]) before half the askings: one view and
    /// three, resting and not, with faults that take no lock. (A batch that guards without noting
    /// its written pages in the journal fails this within a few rounds.)
    #[test]
    fn no_write_to_views_is_lost_with_batched_guards() {
        let _one = crate::watch::test_books::one_at_a_time();
        writes_to_views_are_not_lost_with::<1>(0, 0, true, false);
        writes_to_views_are_not_lost_with::<3>(0, 0, true, false);
        writes_to_views_are_not_lost_with::<1>(50, 0, true, false);
        writes_to_views_are_not_lost_with::<3>(0, u32::MAX, true, false);
    }

    /// The same with blocks that rest after a write ([`super::rest`]).
    #[test]
    fn no_write_to_resting_views_is_lost_between_askers() {
        let _one = crate::watch::test_books::one_at_a_time();
        writes_to_views_are_not_lost::<1>(50, 0);
        writes_to_views_are_not_lost::<3>(50, 0);
    }

    /// The same of pages shown at three addresses, each of which has copies
    /// of its own: a write through any of them, or put past the guards, is
    /// told at all. A fourth view comes and goes meanwhile, and is written
    /// too. (The first assertion fails within a few rounds if a guard holds
    /// for one address only, `VICTORY_VIEW_GUARD=0`.)
    #[test]
    fn no_write_through_another_view_is_lost_between_askers() {
        let _one = crate::watch::test_books::one_at_a_time();
        writes_to_views_are_not_lost::<3>(0, 0);
    }

    /// The same with write faults that take no lock (`VICTORY_FAULT_UNLOCKED`):
    /// on every thread, and on half of them while the others take it, of one
    /// view and of three, resting and not.
    #[test]
    fn no_write_is_lost_when_faults_take_no_lock() {
        let _one = crate::watch::test_books::one_at_a_time();
        const ALL: u32 = u32::MAX;
        const HALF: u32 = 0x5555_5555;
        writes_to_views_are_not_lost::<1>(0, ALL);
        writes_to_views_are_not_lost::<3>(0, ALL);
        writes_to_views_are_not_lost::<3>(0, HALF);
        writes_to_views_are_not_lost::<1>(50, HALF);
        writes_to_views_are_not_lost::<3>(50, ALL);
    }

    /// `unlocked`: a bit for each writing thread whose faults take no lock;
    /// the one that maps a view and writes it has the top bit.
    fn writes_to_views_are_not_lost<const VIEWS: usize>(rest: u64, unlocked: u32) {
        writes_to_views_are_not_lost_with::<VIEWS>(rest, unlocked, false, false);
    }

    /// The same with write faults that open the page written alone
    /// (`VICTORY_GUARD_PAGES`), each write to a page of its block chosen at
    /// random, and its 4 KiB part told too: of one view and of three, resting
    /// and not, the faults taking the guards' lock or not. (Port of
    /// VIctory-SandBar e85017cf's test, SandBar-developer, GPL-3.0.)
    #[test]
    fn no_write_is_lost_when_faults_open_one_page() {
        let _one = crate::watch::test_books::one_at_a_time();
        const ALL: u32 = u32::MAX;
        const HALF: u32 = 0x5555_5555;
        writes_to_views_are_not_lost_with::<1>(0, 0, false, true);
        writes_to_views_are_not_lost_with::<1>(0, ALL, false, true);
        writes_to_views_are_not_lost_with::<1>(50, HALF, false, true);
        writes_to_views_are_not_lost_with::<3>(0, HALF, false, true);
        writes_to_views_are_not_lost_with::<3>(50, ALL, false, true);
        writes_to_views_are_not_lost_with::<1>(0, HALF, true, true);
    }

    /// [`writes_to_views_are_not_lost`], and with `batched` half the askings after a write are
    /// preceded by a batch of guards ([`super::guard_ahead`]) of the range asked about and another.
    /// `pages`: the faults open the page written alone, and the threads write any page of a block
    /// (not only its first), and check that its part is told.
    fn writes_to_views_are_not_lost_with<const VIEWS: usize>(rest: u64, unlocked: u32, batched: bool, pages: bool) {
        let rest = std::time::Duration::from_micros(rest);
        const PAGES: usize = 12;
        const THREADS: usize = 8;
        // SAFETY: views of a section of our own.
        let (section, all): (usize, [usize; VIEWS]) = unsafe {
            let section = CreateFileMappingW(
                -1isize as _,
                std::ptr::null(),
                PAGE_READWRITE,
                0,
                (PAGES * PAGE) as u32,
                std::ptr::null(),
            );
            crate::title_memory_section(section as usize, (PAGES * PAGE) as u64, true);
            let all = std::array::from_fn(|_| {
                let at = MapViewOfFile(section, FILE_MAP_WRITE, 0, 0, PAGES * PAGE).Value as usize;
                assert!(at != 0 && at.is_multiple_of(PAGE));
                super::title_memory_remapped(at, PAGES * PAGE);
                crate::title_memory_view(at, PAGES * PAGE, section as usize, 0);
                at
            });
            (section as usize, all)
        };
        let by_bits = std::sync::atomic::AtomicUsize::new(0);
        let past = std::sync::atomic::AtomicUsize::new(0);
        let title_beside = std::sync::atomic::AtomicUsize::new(0);
        let opened_by_pages = super::PAGES_OPENED_IN_TEST.load(std::sync::atomic::Ordering::Relaxed);
        std::thread::scope(|s| {
            if VIEWS > 1 {
                s.spawn(move || {
                    super::REST_IN_TEST.set(rest);
                    super::UNLOCKED_IN_TEST.set(unlocked >> 31 != 0);
                    super::PAGES_IN_TEST.set(pages);
                    let mut last = [0u64; VIEWS];
                    for round in 0..300usize {
                        let (page, asked) = (round * 5 % PAGES, round % VIEWS);
                        // SAFETY (all): a view of one page of the section,
                        // this thread's alone.
                        let one = unsafe {
                            MapViewOfFile(section as _, FILE_MAP_WRITE, 0, (page * PAGE) as u32, PAGE).Value as usize
                        };
                        assert_ne!(one, 0);
                        super::title_memory_remapped(one, PAGE);
                        crate::title_memory_view(one, PAGE, section, (page * PAGE) as u64);
                        unsafe { ((one + THREADS * 8) as *mut u64).write_volatile(round as u64) };
                        let (now, written) =
                            writes(all[asked] + page * PAGE, all[asked] + (page + 1) * PAGE, true).expect("a view");
                        let number = written.first().map_or(0, |w| w.1);
                        assert!(number > last[asked], "page {page}, through a new view: {number} is not after {}", last[asked]);
                        last[asked] = now.max(last[asked]);
                        {
                            let _changing = super::title_memory_remapping();
                            super::title_memory_unmapping(one, PAGE);
                            unsafe { UnmapViewOfFile(MEMORY_MAPPED_VIEW_ADDRESS { Value: one as *mut _ }) };
                        }
                        last = [last[asked]; VIEWS];
                    }
                });
            }
            for t in 0..THREADS {
                let (by_bits, past, title_beside) = (&by_bits, &past, &title_beside);
                s.spawn(move || {
                    super::REST_IN_TEST.set(rest);
                    super::UNLOCKED_IN_TEST.set(unlocked >> t & 1 != 0);
                    super::PAGES_IN_TEST.set(pages);
                    let mut last = [[0u64; PAGES]; VIEWS];
                    let mut seed = t as u64 * 7919 + 1;
                    let mut next = |n: usize| {
                        seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
                        (seed >> 33) as usize % n
                    };
                    for _ in 0..500 {
                        let page = next(PAGES);
                        let from = page - next(page.min(3) + 1);
                        let to = page + 1 + next((PAGES - page).min(3));
                        // Written through one view, asked about at another.
                        let (through, asked) = (all[next(VIEWS)], next(VIEWS));
                        #[allow(unused_assignments)]
                        let mut how = 0;
                        let (at, last) = (all[asked], &mut last[asked]);
                        // Of a page taken before, the part written is told
                        // too (taken for the first time, it is taken whole).
                        let told = |part: usize, taken: u64| {
                            taken == 0 || super::parts_written(&[(at / PAGE + page, taken)])[0] >> part & 1 != 0
                        };
                        #[allow(unused_assignments)]
                        let mut part = 0;
                        if next(4) != 0 {
                            // As in the test above, or after a word of ours,
                            // or past the guard. (By the page: any of the
                            // block's.)
                            part = if pages { next(super::PARTS) } else { 0 };
                            let word = through + page * PAGE + part * super::KERNEL_PAGE + t * 8;
                            // SAFETY (both): as above.
                            // (Waited for: other tests hold changes of mapping.)
                            // (Some as a copy of the title's, or a store of it, does.)
                            if next(3) == 0
                                && super::put_beside(word / PAGE, 1, |delta| unsafe {
                                    (word.wrapping_add(delta) as *mut u64).write_volatile(3);
                                }) == super::Beside::Done
                            {
                                title_beside.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                                let (now, written) = writes(at + from * PAGE, at + to * PAGE, true).expect("a view");
                                let number = written.iter().find(|w| w.0 == at / PAGE + page).map_or(0, |w| w.1);
                                assert!(number > last[page], "page {page}, beside: {number} is not after {}", last[page]);
                                assert!(told(part, last[page]), "page {page}, beside: part {part} not told");
                                for l in &mut last[from..to] {
                                    *l = now;
                                }
                                continue;
                            }
                            let reading = (next(3) == 0).then(super::title_memory_reading);
                            how = usize::from(reading.is_some());
                            let beside = reading.as_ref().and_then(|_| crate::inplace::beside(word, 8));
                            if let Some(to) = beside {
                                unsafe { (to as *mut u64).write_volatile(2) };
                                super::landed_beside(&[word / 4096], &[(word, 8)]);
                                past.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                                assert_eq!(unsafe { (word as *const u64).read_volatile() }, 2, "put elsewhere");
                            } else {
                                how += 2;
                                if next(4) == 0 {
                                    super::writing(word, 8);
                                    how += 4;
                                }
                                unsafe { (word as *mut u64).write_volatile(1) };
                            }
                        } else {
                            // Nothing written: what is asked counts as before.
                            by_bits.fetch_add(
                                usize::from(super::published(at + from * PAGE, at + to * PAGE)),
                                std::sync::atomic::Ordering::Relaxed,
                            );
                            let (now, _) = writes(at + from * PAGE, at + to * PAGE, true).expect("a view");
                            for l in &mut last[from..to] {
                                *l = now;
                            }
                            continue;
                        }
                        if batched && next(2) == 0 {
                            // As a submission's one asking would: the range asked about, and another
                            // (of another view, or other pages of this one).
                            let other = if VIEWS > 1 {
                                (all[(asked + 1) % VIEWS] + from * PAGE, all[(asked + 1) % VIEWS] + to * PAGE)
                            } else {
                                let o = (page + PAGES / 2) % PAGES;
                                (at + o * PAGE, at + (o + 1) * PAGE)
                            };
                            super::guard_ahead(&[(at + from * PAGE, at + to * PAGE), other]);
                        }
                        let (now, written) = writes(at + from * PAGE, at + to * PAGE, true).expect("a view");
                        let number = written.iter().find(|w| w.0 == at / PAGE + page).map_or(0, |w| w.1);
                        assert!(
                            number > last[page],
                            "{VIEWS} views, page {page}, through {:x} ({how}), asked at {:x}: {number} is not after {}",
                            through / PAGE + page,
                            at / PAGE + page,
                            last[page]
                        );
                        assert!(told(part, last[page]), "{VIEWS} views, page {page} ({how}): part {part} not told");
                        for l in &mut last[from..to] {
                            *l = now;
                        }
                    }
                });
            }
        });
        assert!(by_bits.into_inner() > 0, "the bits answered none");
        assert!(past.into_inner() > 0, "nothing was put past the guards");
        assert!(title_beside.into_inner() > 0, "nothing of the title's was put in beside the guards");
        if pages && VIEWS == 1 {
            let opened = super::PAGES_OPENED_IN_TEST.load(std::sync::atomic::Ordering::Relaxed) - opened_by_pages;
            assert!(opened > 0, "no fault opened a page alone");
        }
        // (The view stays: at its address other tests' memory would be told
        // of these writes.)
    }

    /// A range of a placeholder with views in it is known whole, its holes
    /// among it, until something is mapped into one, unmapped from it or
    /// allocated there. A hole that is no placeholder's is asked about.
    #[test]
    fn holes_are_known_until_the_runtime_tells() {
        let _one = crate::watch::test_books::one_at_a_time();
        use windows_sys::Win32::System::Threading::GetCurrentProcess;
        const BLOCKS: usize = 8;
        // SAFETY (all): a placeholder and a section of our own, which stay.
        let (at, section) = unsafe {
            let at = VirtualAlloc2(
                GetCurrentProcess(),
                std::ptr::null(),
                BLOCKS * PAGE,
                MEM_RESERVE | MEM_RESERVE_PLACEHOLDER,
                PAGE_NOACCESS,
                std::ptr::null_mut(),
                0,
            ) as usize;
            let section =
                CreateFileMappingW(-1isize as _, std::ptr::null(), PAGE_READWRITE, 0, (BLOCKS * PAGE) as u32, std::ptr::null());
            (at, section)
        };
        let map = |block: usize| unsafe {
            let to = at + block * PAGE;
            VirtualFree(to as *mut _, PAGE, MEM_RELEASE | MEM_PRESERVE_PLACEHOLDER);
            let view = MapViewOfFile3(
                section,
                GetCurrentProcess(),
                to as *const _,
                (block * PAGE) as u64,
                PAGE,
                MEM_REPLACE_PLACEHOLDER,
                PAGE_READWRITE,
                std::ptr::null_mut(),
                0,
            );
            assert_eq!(view.Value as usize, to);
            super::title_memory_remapped(to, PAGE);
        };
        map(1);
        map(5);
        assert!(super::placeholder(at / PAGE) && super::placeholder(at / PAGE + 7) && !super::placeholder(at / PAGE + 5));
        let end = at + BLOCKS * PAGE;
        let ask = |since: u64| -> (u64, Vec<usize>) {
            let (now, written) = writes(at, end, true).expect("a view");
            (now, written.into_iter().filter(|w| w.1 > since).map(|w| w.0 - at / PAGE).collect())
        };
        let (first, all) = ask(0);
        assert_eq!(all, (0..BLOCKS).collect::<Vec<_>>());
        assert!(super::published(at, end), "with its holes");
        // Written; mapped into; unmapped.
        unsafe { ((at + 5 * PAGE) as *mut u8).write_volatile(1) };
        assert!(!super::published(at, end));
        let (second, all) = ask(first);
        assert_eq!(all, [5]);
        map(2);
        assert!(!super::published(at, end));
        let (third, all) = ask(second);
        assert_eq!(all, [2]);
        unsafe { ((at + 2 * PAGE) as *mut u8).write_volatile(1) };
        let (fourth, all) = ask(third);
        assert_eq!(all, [2]);
        super::title_memory_unmapping(at + 5 * PAGE, PAGE);
        unsafe {
            let view = MEMORY_MAPPED_VIEW_ADDRESS { Value: (at + 5 * PAGE) as *mut _ };
            UnmapViewOfFile2(GetCurrentProcess(), view, MEM_PRESERVE_PLACEHOLDER);
        }
        let (fifth, all) = ask(fourth);
        assert_eq!(all, [5]);
        assert!(super::published(at, end));
        // Told of memory there, though there is none: asked about again.
        super::title_memory_allocated(at, PAGE);
        assert!(!super::published(at, end));
        let (_, all) = ask(fifth);
        assert_eq!(all, []);
        // A reservation of the ordinary kind is no placeholder.
        let plain = unsafe { VirtualAlloc(std::ptr::null(), PAGE, MEM_RESERVE, PAGE_NOACCESS) } as usize;
        assert!(!super::placeholder(plain / PAGE));
        super::look_at_holes();
        assert!(!super::published(at, end), "block 0 stays asked about");
        assert!(super::published(at + PAGE, end), "the others are as they were");
        super::title_memory_unmapping(at, BLOCKS * PAGE);
    }

    /// Pages mapped into a placeholder, written and unmapped again, each by a
    /// thread of its own as the runtime does it, while others ask about all
    /// of it: what was written, and that a page came or went, is told to
    /// whoever asks after it, and blocks are known by their bits meanwhile.
    #[test]
    fn no_mapping_is_lost_between_askers() {
        let _one = crate::watch::test_books::one_at_a_time();
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
        use windows_sys::Win32::System::Threading::GetCurrentProcess;
        const BLOCKS: usize = 12;
        // SAFETY (all): a placeholder and a section of our own, which stay.
        let (at, section) = unsafe {
            let at = VirtualAlloc2(
                GetCurrentProcess(),
                std::ptr::null(),
                BLOCKS * PAGE,
                MEM_RESERVE | MEM_RESERVE_PLACEHOLDER,
                PAGE_NOACCESS,
                std::ptr::null_mut(),
                0,
            ) as usize;
            for block in 0..BLOCKS - 1 {
                VirtualFree((at + block * PAGE) as *mut _, PAGE, MEM_RELEASE | MEM_PRESERVE_PLACEHOLDER);
            }
            let section =
                CreateFileMappingW(-1isize as _, std::ptr::null(), PAGE_READWRITE, 0, (BLOCKS * PAGE) as u32, std::ptr::null());
            (at, section as usize)
        };
        let end = at + BLOCKS * PAGE;
        let (stop, by_bits) = (AtomicBool::new(false), AtomicUsize::new(0));
        let number = |written: &[(usize, u64)], block: usize| written.iter().find(|w| w.0 == at / PAGE + block).map_or(0, |w| w.1);
        std::thread::scope(|s| {
            let mappers: Vec<_> = (0..4usize)
                .map(|t| {
                    let number = &number;
                    s.spawn(move || {
                        for round in 0..120 {
                            let block = t * 3 + round % 3;
                            let to = at + block * PAGE;
                            let (before, _) = writes(at, end, true).expect("a view");
                            unsafe {
                                let view = MapViewOfFile3(
                                    section as _,
                                    GetCurrentProcess(),
                                    to as *const _,
                                    (block * PAGE) as u64,
                                    PAGE,
                                    MEM_REPLACE_PLACEHOLDER,
                                    PAGE_READWRITE,
                                    std::ptr::null_mut(),
                                    0,
                                );
                                assert_eq!(view.Value as usize, to);
                                super::title_memory_remapped(to, PAGE);
                                (to as *mut u8).write_volatile(round as u8);
                            }
                            let (mapped, written) = writes(at, end, true).expect("a view");
                            assert!(number(&written, block) > before, "mapped and written: not told");
                            unsafe { ((to + 9) as *mut u8).write_volatile(round as u8) };
                            let (again, written) = writes(to, to + PAGE, true).expect("a view");
                            assert!(number(&written, block) > mapped, "written again: not told");
                            super::title_memory_unmapping(to, PAGE);
                            unsafe {
                                let view = MEMORY_MAPPED_VIEW_ADDRESS { Value: to as *mut _ };
                                assert_ne!(UnmapViewOfFile2(GetCurrentProcess(), view, MEM_PRESERVE_PLACEHOLDER), 0);
                            }
                            let _ = again;
                        }
                    })
                })
                .collect();
            for t in 0..3usize {
                let (stop, by_bits) = (&stop, &by_bits);
                s.spawn(move || {
                    let mut k = t;
                    while !stop.load(Ordering::Relaxed) {
                        k = (k * 5 + 3) % 64;
                        let (from, to) = (at + k % 6 * PAGE, end - k / 8 % 5 * PAGE);
                        by_bits.fetch_add(usize::from(super::published(from, to)), Ordering::Relaxed);
                        assert!(writes(from, to, true).is_some());
                    }
                });
            }
            let failed = mappers.into_iter().map(|m| m.join()).filter(Result::is_err).count();
            stop.store(true, Ordering::Relaxed);
            assert_eq!(failed, 0);
        });
        assert!(by_bits.into_inner() > 0, "the bits answered none");
        // All unmapped: known whole, and nothing but holes.
        writes(at, end, true).expect("a view");
        assert!(super::published(at, end));
        super::title_memory_unmapping(at, BLOCKS * PAGE);
    }

    /// The two tests around, with write faults that take no lock.
    #[test]
    fn bits_and_holes_with_faults_that_take_no_lock() {
        let _one = crate::watch::test_books::one_at_a_time();
        super::UNLOCKED_IN_TEST.set(true);
        bits_go_with_the_guard();
        holes_are_known_until_the_runtime_tells();
        super::UNLOCKED_IN_TEST.set(false);
    }

    /// A block's bit goes with everything that makes it the title's to write,
    /// or forgets it.
    #[test]
    fn bits_go_with_the_guard() {
        let _one = crate::watch::test_books::one_at_a_time();
        // SAFETY: a view of a section of our own, which stays.
        let at = unsafe {
            let section =
                CreateFileMappingW(-1isize as _, std::ptr::null(), PAGE_READWRITE, 0, (2 * PAGE) as u32, std::ptr::null());
            MapViewOfFile(section, FILE_MAP_WRITE, 0, 0, 2 * PAGE).Value as usize
        };
        let end = at + 2 * PAGE;
        let takes: [&dyn Fn(); 4] = [
            &|| super::title_memory_remapped(at, PAGE),
            // SAFETY: the view.
            &|| unsafe { ((at + 8) as *mut u8).write_volatile(1) },
            &|| super::writing(at, 1),
            // (Told again, as of a view mapped there next: it is read-only.)
            &|| {
                super::title_memory_unmapping(at, PAGE);
                assert!(!super::published(at, end), "forgotten");
                super::title_memory_remapped(at, PAGE);
                let mut old = 0;
                // SAFETY: the view.
                unsafe { VirtualProtect(at as *const _, PAGE, PAGE_READWRITE, &mut old) };
            },
        ];
        for (i, take) in takes.iter().enumerate() {
            writes(at, end, true).expect("a view");
            assert!(super::published(at, end), "{i}");
            take();
            assert!(!super::published(at, end), "{i}");
            assert!(super::published(at + PAGE, end), "{i}: the other block");
        }
        super::title_memory_unmapping(at, 2 * PAGE);
    }

    /// A range's bits are all of its blocks', whatever lies beside them.
    #[test]
    fn bits_of_ranges() {
        let _one = crate::watch::test_books::one_at_a_time();
        static BITS: super::Bits = super::Bits::new();
        let blocks = [0usize, 1, 63, 64, 65, 127, 128, 200, 65535, 65536, 65537, 1 << 20, (1 << 31) - 1];
        for &b in &blocks {
            assert!(!BITS.all(b, b + 1));
            BITS.set(b);
            assert!(BITS.all(b, b + 1));
        }
        assert!(BITS.all(0, 2) && BITS.all(63, 66) && BITS.all(127, 129) && BITS.all(65535, 65538));
        assert!(!BITS.all(0, 3) && !BITS.all(62, 64) && !BITS.all(65534, 65536) && !BITS.all(5, 5));
        for b in 300..700 {
            BITS.set(b);
        }
        assert!(BITS.all(300, 700) && !BITS.all(299, 700) && !BITS.all(300, 701));
        BITS.clear(511);
        assert!(!BITS.all(300, 700) && BITS.all(300, 511) && BITS.all(512, 700));
        assert!(!BITS.all(1 << 40, (1 << 40) + 1), "outside the address space");
        // Cleared by ranges, whatever lies beside them; to the end of all.
        BITS.clear_all(310, 400);
        assert!(!BITS.any(310, 400) && BITS.all(300, 310) && BITS.all(400, 511) && BITS.all(512, 700));
        BITS.clear_all(65535, 65536);
        assert!(!BITS.any(65535, 65536) && BITS.all(65536, 65538));
        BITS.clear_all(0, usize::MAX);
        assert!(!BITS.any(0, 1 << 31));
        assert!(!BITS.swap_on(70) && BITS.swap_on(70) && BITS.all(70, 71));
    }
}

#[cfg(test)]
mod ask_holds {
    use super::{Askings, merged, overlaps};
    use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
    use std::time::Duration;

    #[test]
    fn held_ranges_in_order_are_looked_through_by_halves() {
        let _one = crate::watch::test_books::one_at_a_time();
        let mut held = vec![(10, 15), (20, 30), (15, 18)];
        super::merge_ahead(&mut held);
        assert_eq!(held, vec![(10, 18), (20, 30)]);
        assert!(super::interval_contains(&held, 10, 18));
        assert!(super::interval_contains(&held, 12, 16));
        assert!(super::interval_contains(&held, 20, 30));
        assert!(!super::interval_contains(&held, 9, 12));
        assert!(!super::interval_contains(&held, 16, 20));
        assert!(!super::interval_contains(&held, 18, 20));
        assert!(!super::interval_contains(&held, 25, 31));
        assert!(!super::interval_contains(&[], 10, 11));
    }

    #[test]
    fn ranges_are_merged_in_order_and_told_apart() {
        let _one = crate::watch::test_books::one_at_a_time();
        assert_eq!(merged(vec![(9, 12), (1, 3), (3, 5), (4, 4), (11, 20), (30, 31)]), [(1, 5), (9, 20), (30, 31)]);
        assert!(merged(vec![(5, 5)]).is_empty());
        let held = [(1, 5), (9, 20), (30, 31)];
        assert!(overlaps(&held, 0, 2));
        assert!(overlaps(&held, 4, 9));
        assert!(!overlaps(&held, 5, 9), "touching is not overlapping");
        assert!(!overlaps(&held, 20, 30));
        assert!(overlaps(&held, 19, 21));
        assert!(overlaps(&held, 0, usize::MAX));
        assert!(!overlaps(&held, 31, usize::MAX));
        assert!(!overlaps(&[], 0, usize::MAX));
    }

    /// Pages held by one asking hold up an asking of any of them, and of no
    /// other page; several are taken all at once.
    #[test]
    fn an_asking_waits_only_for_the_pages_it_asks_about() {
        let _one = crate::watch::test_books::one_at_a_time();
        // Far above any page the other tests' memory has.
        const AT: usize = usize::MAX / 2;
        let held = Askings::hold(vec![(AT, AT + 4), (AT + 10, AT + 12)]);
        // Other pages: at once.
        drop(Askings::hold(vec![(AT + 4, AT + 10), (AT + 12, AT + 20)]));
        drop(super::Asking::hold(AT + 5, AT + 6));
        // One page in common: not before the first lets go.
        let done = AtomicBool::new(false);
        std::thread::scope(|s| {
            s.spawn(|| {
                let _second = Askings::hold(vec![(AT + 6, AT + 8), (AT + 11, AT + 13)]);
                done.store(true, SeqCst);
            });
            std::thread::sleep(Duration::from_millis(100));
            assert!(!done.load(SeqCst), "an asking of a held page went ahead");
            drop(held);
        });
        assert!(done.load(SeqCst));
        // And all of them are let go.
        drop(Askings::hold(vec![(AT, AT + 20)]));
    }

    #[test]
    fn journal_any_written_after_matches_written_in() {
        let _one = crate::watch::test_books::one_at_a_time();
        let mut j = super::Journal {
            latest_write: 0,
            version: 0,
            versions: Default::default(),
            epochs: Default::default(),
            written: Default::default(),
            written_fast: Default::default(),
            parts: Default::default(),
            ahead: Vec::new(),
            ahead_asked: 0,
            kept: false,
        };
        j.note(10, super::WHOLE, 5);
        j.note(15, super::WHOLE, 8);
        // `since == 0` always reports written (first check).
        assert!(j.any_written_after(0, 4, 0));
        assert!(j.any_written_after(0, 20, 0));
        // Small range (<= 4 pages, fast-map path).
        assert!(!j.any_written_after(10, 14, 5));
        assert!(j.any_written_after(10, 14, 4));
        assert!(!j.any_written_after(0, 4, 1));
        // Larger range (> 4 pages, BTreeMap path).
        assert!(!j.any_written_after(10, 20, 8));
        assert!(j.any_written_after(10, 20, 7));
        assert!(j.any_written_after(10, 20, 5));
        assert!(!j.any_written_after(20, 30, 1));
    }
}

#[cfg(test)]
#[test]
fn stage19_dense_tracked_matches_sparse() {
    let mut a = TrackedSeen::new(19, PAGE * 70 + 5, true);
    let mut b = TrackedSeen::new(19, PAGE * 70 + 5, false);
    let mut seed = 17u64;
    for serial in 1..10000 {
        seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
        let page = (seed >> 32) as usize % 71;
        assert_eq!(a.get(page), b.get(page));
        if seed & 1 == 0 { a.set(page, serial); b.set(page, serial); }
        assert_eq!(a.get(page), b.get(page));
    }
}

#[cfg(test)]
mod stage48_guard_tests {
    use super::*;
    #[test]
    fn stage48_word_proof_matches_membership() {
        let mut blocks=Blocks::new();
        for p in 9..1003 { if p%71!=0 { blocks.insert(p); } }
        for a in (0..1100).step_by(7) {
            for b in (a..1100).step_by(19) {
                assert_eq!(blocks.covers(a,b),blocks.range(a..b).count()==b-a);
            }
        }
    }
    #[test]
    #[ignore]
    fn stage48_guard_word_costs() {
        const N: usize = (174<<20)/PAGE;
        let mut blocks=Blocks::new(); blocks.insert_all(0..N);
        for missing in [false,true] {
            if missing { blocks.remove(N/2); }
            let began=std::time::Instant::now();
            for _ in 0..10_000 { assert_eq!(std::hint::black_box(&blocks).range(0..N).count()==N,!missing); }
            let old_us=began.elapsed().as_micros();
            let began=std::time::Instant::now();
            for _ in 0..10_000 { assert_eq!(std::hint::black_box(&blocks).covers(0,N),!missing); }
            println!("STAGE48_GUARD blocks={N} missing={missing} iterations=10000 old_us={old_us} word_us={}",began.elapsed().as_micros());
        }
    }
    #[test]
    fn stage48_missing_announcement_requires_full_fallback() {
        let hints=[(10,12),(18,19)];
        let clean=|a,b| !(a<12 && b>10 || a<19 && b>18);
        assert_eq!(stage48_narrow_guard(0,32,&hints,clean),Some(hints.to_vec()));
        assert_eq!(stage48_narrow_guard(0,32,&hints,|a,b|clean(a,b) && !(a<=15 && 15<b)),None);
        assert_eq!(stage48_narrow_guard(0,32,&[(10,12),(11,15)],|_,_|true),None);
        assert_eq!(stage48_narrow_guard(0,32,&hints,|_,_|true),Some(vec![]));
    }
}

#[cfg(test)]
mod stage49_guard_tests {
    use super::*;
    #[test]
    fn stage49_publication_runs_match_block_oracle() {
        for first in [0usize,1,19,63,64,91] {
            for last in [128usize,179,256,321,1024] {
                for stride in [3usize,7,13,61] {
                    let dirty=|b:usize| b%stride == 0;
                    let word=|w:usize| (0..64).fold(0u64,|m,i| m | (u64::from(!dirty(w*64+i))<<i));
                    let expected:Vec<_>=(first..last).filter(|&b|dirty(b)).collect();
                    if let Some(runs)=stage49_uncertain_runs(first,last,word) {
                        assert_eq!(runs.iter().flat_map(|&(a,b)|a..b).collect::<Vec<_>>(),expected);
                    } else { assert!(expected.len()>(last-first)/2 || expected.len()>STAGE49_MAX_RUNS); }
                }
            }
        }
        assert_eq!(stage49_uncertain_runs(1,1024,|_|u64::MAX),Some(vec![]));
        assert_eq!(stage49_uncertain_runs(1,1024,|_|0),None);
        assert_eq!(stage49_uncertain_runs(31,97,|w|if w==0 {u64::MAX ^ (3u64<<62)} else {u64::MAX ^ 3}),Some(vec![(62,66)]));
    }
    #[test]
    #[ignore]
    fn stage49_publication_plan_costs() {
        use std::hint::black_box;
        let last=(174<<20)/PAGE;
        for stride in [8usize,16,64,256] {
            let bits:Vec<u64>=(0..last.div_ceil(64)).map(|w| (0..64).fold(0u64,|m,i|m|(u64::from((w*64+i)%stride!=0)<<i))).collect();
            for direct in [false,true,true,false] {
                let start=std::time::Instant::now(); let mut covered=0usize;
                for _ in 0..1000 {
                    if direct { covered+=black_box(stage49_uncertain_runs(0,last,|w|bits[w])).map_or(last,|r|r.iter().map(|(a,b)|b-a).sum()); }
                    else {
                        let mut runs:Vec<(usize,usize)>=Vec::new(); let mut selected=0;
                        for b in 0..last {
                            if bits[b/64]&(1u64<<(b%64))!=0 { continue; }
                            selected+=1;
                            if let Some(tail)=runs.last_mut() && tail.1==b { tail.1=b+1; }
                            else { runs.push((b,b+1)); }
                            if runs.len()>STAGE49_MAX_RUNS || selected>last/2 { break; }
                        }
                        covered+=black_box(if runs.len()>STAGE49_MAX_RUNS || selected>last/2 {last} else {selected});
                    }
                }
                println!("STAGE49_PUBLICATION,stride={stride},direct={direct},blocks={covered},us={}",start.elapsed().as_micros());
            }
        }
    }
}
