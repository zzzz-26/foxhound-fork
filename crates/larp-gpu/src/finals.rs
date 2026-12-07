//! Final ranges of title memory: bytes the title said, through one of its
//! own calls, it will not write until a later call of its own says
//! otherwise. Host copies take them once per generation and then neither
//! ask the write watch or the guards about them nor copy them again.
//!
//! Each class of final range has its own title events (the front end's
//! detours) and its own counts; the mechanism is this one:
//!
//! - [`Class::Streamed`] (`crate::streamed`): a streamed resource's
//!   physical chunks, from their placement to their release.
//! - [`Class::WcHeap`] (`crate::wcheap`): a buffer of the title's
//!   write-combined heap, from the end of a write lock (or
//!   its creation with initial data) to the next lock, its release, or a
//!   fresh allocation over it.
//!
//! A final range has a generation no other range has had. A new event over
//! a final range replaces it; the class's own ends end it. A host copy of
//! title memory (`crate::shadow::Shadow`) takes the bytes of a final range
//! from title memory once per generation, and from then on neither asks the
//! write watch or the guards about them nor copies them again
//! ([`refresh`]). Outside final ranges, and for a range that stopped being
//! final, everything is as before.
//!
//! **The layer's own writes.** The title's statements are about its CPU.
//! The layer writes title memory too: a storage read it performs, a title
//! copy it carries out in title memory, what shaders wrote put back after a
//! submission. A final range such a write touches stops being final before
//! the write ([`written`]), and the write watch and the guards cover it as
//! before.
//!
//! Diagnostics builds count all of it per class in the frame lines
//! ([`report`]) and, with the class's check switch, check the title's
//! statement: a checksum of each final range's title bytes is taken at its
//! first copy, and each time a copy of it is passed over (once a frame per
//! range), and when a lock of the title's opens over it, the title's bytes
//! are checksummed again; a difference is counted and said once per range,
//! with the title's callers of the event that made the range final.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
use std::sync::{Arc, Mutex, RwLock};

/// The classes of final ranges.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub(crate) enum Class {
    /// A streamed resource's physical chunk (`crate::streamed`).
    Streamed = 0,
    /// A buffer of the write-combined heap (`crate::wcheap`).
    WcHeap = 1,
}

#[cfg(feature = "diagnostics")]
pub(crate) const CLASSES: usize = 2;

/// A final range: title addresses `[start, end)` (for a streamed chunk the
/// address the GPU is given).
pub(crate) struct Final {
    pub(crate) start: usize,
    pub(crate) end: usize,
    /// No other range has had it.
    pub(crate) generation: u64,
    pub(crate) class: Class,
    /// Where the class's title calls name it: a streamed chunk's address in
    /// window A; a write-combined buffer's memory (its allocation, which a
    /// release names).
    pub(crate) origin: usize,
    /// Which title event made it final (diagnostics: the check says it).
    #[cfg(feature = "diagnostics")]
    pub(crate) how: &'static str,
    /// The title's frames above that event (diagnostics, with the class's
    /// check switch: the check says them).
    #[cfg(feature = "diagnostics")]
    chain: [u64; crate::writers::DEPTH],
    #[cfg(feature = "diagnostics")]
    check: check::State,
}

/// Final ranges by start; they never overlap.
static FINALS: RwLock<BTreeMap<usize, Arc<Final>>> = RwLock::new(BTreeMap::new());
/// The lowest start and highest end any final range had (never narrowed):
/// most ranges asked about lie outside, and are answered without a lock.
static SPAN: [AtomicUsize; 2] = [AtomicUsize::new(usize::MAX), AtomicUsize::new(0)];
static GENERATION: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

fn finals() -> std::sync::RwLockReadGuard<'static, BTreeMap<usize, Arc<Final>>> {
    FINALS.read().unwrap_or_else(|e| e.into_inner())
}

fn finals_mut() -> std::sync::RwLockWriteGuard<'static, BTreeMap<usize, Arc<Final>>> {
    FINALS.write().unwrap_or_else(|e| e.into_inner())
}

/// Whether `[from, to)` may share a byte with a final range. No lock.
#[inline]
pub(crate) fn touches(from: usize, to: usize) -> bool {
    from < to && from < SPAN[1].load(Relaxed) && to > SPAN[0].load(Relaxed)
}

/// The final ranges sharing a byte with `[from, to)`, in address order.
fn overlapping(map: &BTreeMap<usize, Arc<Final>>, from: usize, to: usize) -> Vec<Arc<Final>> {
    // Ranges do not overlap, so their ends rise with their starts.
    let mut v: Vec<Arc<Final>> =
        map.range(..to).rev().take_while(|(_, f)| f.end > from).map(|(_, f)| f.clone()).collect();
    v.reverse();
    v
}

/// Whether the byte at `at` lies in a final range of `class`.
pub(crate) fn in_class(class: Class, at: usize) -> bool {
    touches(at, at + 1) && overlapping(&finals(), at, at + 1).iter().any(|f| f.class == class)
}

/// The final ranges sharing a byte with `[from, to)`, in address order
/// (diagnostics: the write-combined heap's refreshes are classified by
/// them).
#[cfg(feature = "diagnostics")]
pub(crate) fn meeting(from: usize, to: usize) -> Vec<Arc<Final>> {
    if !touches(from, to) {
        return Vec::new();
    }
    overlapping(&finals(), from, to)
}

/// Why final ranges stopped being final.
#[derive(Clone, Copy)]
#[repr(u8)]
pub(crate) enum Ended {
    /// An event of the title's over them (counted only).
    #[cfg_attr(not(feature = "diagnostics"), allow(dead_code))]
    Replaced,
    /// `xmem_stream_free_single_chunk_q`.
    Released,
    /// `xmem_resource_map_release_q`: a tiny chunk, or a map going back
    /// whole.
    ReleasedInMap,
    /// A write of ours that puts what shaders wrote back into title memory.
    CopiedBack,
    /// Any other write of ours: a storage read, a title copy carried out
    /// in title memory.
    Written,
    /// A write lock of the title's opened over them (`tex_lock`).
    LockOpened,
    /// The buffer's memory went back to the heap (`gbuf_release_parts`).
    BufferReleased,
    /// A buffer's fresh allocation over them (`gbuf_create_resource`
    /// without initial data).
    Allocated,
}

#[cfg(feature = "diagnostics")]
pub(crate) const ENDS: usize = 8;

/// Takes the final ranges sharing a byte with `[from, to)` out of the
/// registry and counts them under `why`.
fn end_in(map: &mut BTreeMap<usize, Arc<Final>>, from: usize, to: usize, why: Ended) {
    let gone = overlapping(map, from, to);
    for f in &gone {
        map.remove(&f.start);
    }
    gone_for(&gone, why);
}

/// Diagnostics: `gone` stopped being final for `why`.
fn gone_for(gone: &[Arc<Final>], why: Ended) {
    #[cfg(feature = "diagnostics")]
    for f in gone {
        counts::gone(f.class, f.end - f.start);
        counts::ended(f.class, why);
        if f.class == Class::WcHeap && matches!(why, Ended::CopiedBack | Ended::Written) {
            crate::wcheap::ended_by_us(f);
        }
    }
    #[cfg(not(feature = "diagnostics"))]
    let _ = (gone, why);
}

/// Ends the final ranges sharing a byte with `[from, to)`, counted under
/// `why`; the write lock only if there are any.
pub(crate) fn end(from: usize, to: usize, why: Ended) {
    if !touches(from, to) {
        return;
    }
    let over = overlapping(&finals(), from, to);
    if over.is_empty() {
        return;
    }
    // A lock of the title's is open and its pointer not yet back with the
    // title: the last moment the range's bytes are as its event left them.
    #[cfg(feature = "diagnostics")]
    if matches!(why, Ended::LockOpened) {
        for f in &over {
            check::again(f, "the next lock");
        }
    }
    drop(over);
    end_in(&mut finals_mut(), from, to, why);
}

/// Ends the final ranges of `class` whose origin is `origin`, from `origin`
/// on in address order (a buffer's: they lie in its allocation, which
/// starts at its origin and holds no other buffer's).
pub(crate) fn end_origin(class: Class, origin: usize, why: Ended) {
    if !touches(origin, usize::MAX) {
        return;
    }
    let mine = |map: &BTreeMap<usize, Arc<Final>>| -> Vec<usize> {
        map.range(origin..)
            .take_while(|(_, f)| f.class == class && f.origin == origin)
            .map(|(&start, _)| start)
            .collect()
    };
    if mine(&*finals()).is_empty() {
        return;
    }
    let mut map = finals_mut();
    let starts = mine(&*map);
    let gone: Vec<Arc<Final>> = starts.iter().filter_map(|s| map.remove(s)).collect();
    drop(map);
    gone_for(&gone, why);
}

/// `[start, end)` is final from now on, of `class`, with a new generation,
/// in place of any final range it overlaps. `how` names the title event
/// (diagnostics). Returns the range's generation.
pub(crate) fn make(class: Class, start: usize, end: usize, origin: usize, how: &'static str) -> u64 {
    let generation = GENERATION.fetch_add(1, Relaxed);
    #[cfg(feature = "diagnostics")]
    let chain = if check::on(class) { crate::writers::title_chain() } else { Default::default() };
    let mut map = finals_mut();
    end_in(&mut map, start, end, Ended::Replaced);
    #[cfg(feature = "diagnostics")]
    counts::made(class, end - start);
    #[cfg(not(feature = "diagnostics"))]
    let _ = how;
    map.insert(
        start,
        Arc::new(Final {
            start,
            end,
            generation,
            class,
            origin,
            #[cfg(feature = "diagnostics")]
            how,
            #[cfg(feature = "diagnostics")]
            chain,
            #[cfg(feature = "diagnostics")]
            check: Default::default(),
        }),
    );
    SPAN[0].fetch_min(start, Relaxed);
    SPAN[1].fetch_max(end, Relaxed);
    generation
}

/// A write of ours into title memory `[at, at + len)` is about to be made
/// (`crate::watch`: `writing`, `our_write`, `opening`; `crate::host`'s
/// title copies); `copy_back`: it puts what shaders wrote back. What is
/// final there stops being so: the write watch and the guards see the
/// write, as everywhere else. Addresses in the streaming pager's window A
/// are found at their window-B address too.
pub(crate) fn written(at: usize, len: usize, copy_back: bool) {
    if len == 0 {
        return;
    }
    let why = if copy_back { Ended::CopiedBack } else { Ended::Written };
    let to = at.saturating_add(len);
    end(at, to, why);
    if let Some(bound) = crate::streamed::alias(at) {
        end(bound, bound.saturating_add(len), why);
    }
}

/// The runtime changed what title memory `[at, at + len)` shows. The pager
/// unmaps a chunk's pages only after its release, and the runtime's own
/// remapping of a view maps the same pages again at the same addresses:
/// nothing final changes. Counted where it meets a final range (the
/// premise is that no new bytes come of it; the check would see them).
pub(crate) fn remapped(at: usize, len: usize) {
    #[cfg(feature = "diagnostics")]
    if touches(at, at.saturating_add(len)) {
        for f in overlapping(&finals(), at, at.saturating_add(len)) {
            counts::add(f.class, counts::REMAPS, 1);
        }
    }
    #[cfg(not(feature = "diagnostics"))]
    let _ = (at, len);
}

/// What a host copy holds of final ranges: per range (by start), its
/// generation and the parts of it copied at that generation, in order and
/// apart.
#[derive(Default)]
pub(crate) struct Held(Mutex<BTreeMap<usize, (u64, Vec<(usize, usize)>)>>);

impl Held {
    fn lock(&self) -> std::sync::MutexGuard<'_, BTreeMap<usize, (u64, Vec<(usize, usize)>)>> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// `[a, b)` of `f` is in the copy now, at `f`'s generation.
    fn mark(&self, f: &Final, a: usize, b: usize) {
        let mut held = self.lock();
        let entry = held.entry(f.start).or_insert_with(|| (f.generation, Vec::new()));
        if entry.0 != f.generation {
            // Another generation took the entry meanwhile: what was copied
            // here is not its bytes.
            return;
        }
        let parts = &mut entry.1;
        parts.push((a, b));
        parts.sort_unstable();
        let mut joined: Vec<(usize, usize)> = Vec::with_capacity(parts.len());
        for &(x, y) in parts.iter() {
            match joined.last_mut() {
                Some(last) if x <= last.1 => last.1 = last.1.max(y),
                _ => joined.push((x, y)),
            }
        }
        *parts = joined;
    }

    /// Diagnostics: how many bytes of `[a, b)` of `f` the copy holds at
    /// `f`'s generation.
    #[cfg(feature = "diagnostics")]
    pub(crate) fn holds(&self, f: &Final, a: usize, b: usize) -> usize {
        let held = self.lock();
        match held.get(&f.start) {
            Some((generation, parts)) if *generation == f.generation => {
                (b - a) - missing(parts, a, b).iter().map(|r| r.1 - r.0).sum::<usize>()
            }
            _ => 0,
        }
    }
}

/// `[a, b)` without `parts` (in order, apart).
fn missing(parts: &[(usize, usize)], a: usize, b: usize) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    let mut at = a;
    for &(x, y) in parts {
        if y <= at {
            continue;
        }
        if x >= b {
            break;
        }
        if x > at {
            out.push((at, x));
        }
        at = at.max(y);
        if at >= b {
            break;
        }
    }
    if at < b {
        out.push((at, b));
    }
    out
}

/// Which reader brings a host copy up to date ([`refresh`]).
#[derive(Clone, Copy)]
pub(crate) enum Path {
    /// A refresh of a buffer's host copy at submission
    /// (`crate::shadow::Shadow::update`).
    Refresh,
    /// A root view taken by the engine's size
    /// (`crate::shadow::Shadow::take_exact`).
    BySize,
}

/// Brings `[from, to)` of a host copy up to date as far as final ranges
/// go: the parts of final ranges the copy does not hold at their current
/// generation are copied with `copy` (from title memory into the copy,
/// returning the bytes it counts) and noted in `held`; the parts it holds
/// are left alone, nothing asked. Returns the parts outside final ranges,
/// in order, for the caller to bring up to date as before, and what `copy`
/// returned in all. `None` if no final range meets `[from, to)`: nothing
/// was done.
pub(crate) fn refresh(
    held: &Held,
    from: usize,
    to: usize,
    path: Path,
    mut copy: impl FnMut(usize, usize) -> usize,
) -> Option<(Vec<(usize, usize)>, usize)> {
    if !touches(from, to) {
        return None;
    }
    let finals = overlapping(&finals(), from, to);
    if finals.is_empty() {
        return None;
    }
    let mut plain = Vec::new();
    let mut upload: Vec<(usize, usize, &Arc<Final>)> = Vec::new();
    #[cfg(feature = "diagnostics")]
    let mut passed: Vec<&Arc<Final>> = Vec::new();
    #[cfg(feature = "diagnostics")]
    let mut skipped = [0usize; CLASSES];
    {
        let mut h = held.lock();
        // Entries of ranges no longer final, inside what is asked: gone.
        h.retain(|&start, (generation, _)| {
            !(from <= start && start < to)
                || finals.iter().any(|f| f.start == start && f.generation == *generation)
        });
        let mut at = from;
        for f in &finals {
            let (a, b) = (f.start.max(from), f.end.min(to));
            if at < a {
                plain.push((at, a));
            }
            let entry = h.entry(f.start).or_insert_with(|| (f.generation, Vec::new()));
            if entry.0 != f.generation {
                *entry = (f.generation, Vec::new());
            }
            let wanted = missing(&entry.1, a, b);
            #[cfg(feature = "diagnostics")]
            {
                let taking: usize = wanted.iter().map(|r| r.1 - r.0).sum();
                if taking < b - a {
                    skipped[f.class as usize] += b - a - taking;
                    passed.push(f);
                }
            }
            upload.extend(wanted.into_iter().map(|(x, y)| (x, y, f)));
            at = b;
        }
        if at < to {
            plain.push((at, to));
        }
    }
    let mut copied = 0;
    for &(a, b, f) in &upload {
        copied += copy(a, b);
        held.mark(f, a, b);
        #[cfg(feature = "diagnostics")]
        {
            counts::uploaded(f.class, path, b - a);
            check::taken(f);
        }
    }
    #[cfg(feature = "diagnostics")]
    {
        let nothing_else = upload.is_empty() && plain.is_empty();
        let mut met = [false; CLASSES];
        for f in &finals {
            met[f.class as usize] = true;
        }
        for class in [Class::Streamed, Class::WcHeap] {
            if met[class as usize] {
                counts::skipped(class, path, skipped[class as usize], nothing_else);
            }
        }
        for f in passed {
            check::passed(f);
        }
    }
    #[cfg(not(feature = "diagnostics"))]
    let _ = path;
    Some((plain, copied))
}

/// Diagnostics: a root view bound with the engine's size, `[at, at +
/// len)`: counted as lying in one streamed chunk's final range, partly in
/// such ranges, or in none.
#[cfg(feature = "diagnostics")]
pub(crate) fn view_bound(at: usize, len: usize) {
    let end = at.saturating_add(len.max(1));
    let over: Vec<Arc<Final>> = if touches(at, end) {
        overlapping(&finals(), at, end).into_iter().filter(|f| f.class == Class::Streamed).collect()
    } else {
        Vec::new()
    };
    let which = match over.as_slice() {
        [] => counts::VIEWS_OUTSIDE,
        [f] if f.start <= at && end <= f.end => counts::VIEWS_INSIDE,
        _ => counts::VIEWS_PARTLY,
    };
    counts::add(Class::Streamed, which, 1);
}

/// Diagnostics: who reads title memory, as the reader says just before the
/// read ([`reading`]); the reads inside final ranges are counted by it
/// ([`read`]).
#[cfg(feature = "diagnostics")]
#[derive(Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub(crate) enum Reader {
    /// Nothing said: fills of list memory, descriptors, compares and
    /// checks of ours.
    Other = 0,
    /// A buffer's refresh as before (pages never copied, said written, not
    /// watched).
    Refresh,
    /// A root view taken by the engine's size.
    BySize,
    /// A final range's one copy.
    Once,
    /// The check's checksums.
    Check,
}

#[cfg(feature = "diagnostics")]
pub(crate) const READERS: usize = 5;

#[cfg(feature = "diagnostics")]
thread_local! {
    static READING: std::cell::Cell<Reader> = const { std::cell::Cell::new(Reader::Other) };
}

/// Diagnostics: the next read of title memory on this thread is made by
/// `reader`.
#[cfg(feature = "diagnostics")]
pub(crate) fn reading(reader: Reader) {
    READING.set(reader);
}

/// Diagnostics: title memory `[from, from + len)` was read (the regions'
/// `read_any`, which every read goes through): the bytes of it inside
/// final ranges are counted by the reader, per class.
#[cfg(feature = "diagnostics")]
pub(crate) fn read(from: usize, len: usize) {
    let reader = READING.replace(Reader::Other);
    let to = from.saturating_add(len);
    if !touches(from, to) {
        return;
    }
    for f in overlapping(&finals(), from, to) {
        counts::add(f.class, counts::READ_INSIDE + reader as usize, (f.end.min(to) - f.start.max(from)) as u64);
    }
}

/// The counts per class, taken by the classes' reports.
#[cfg(feature = "diagnostics")]
pub(crate) mod counts {
    use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

    use super::{CLASSES, Class, ENDS, Ended, Path, READERS};

    /// Final ranges now and their bytes.
    static NOW: [[AtomicU64; 2]; CLASSES] = [const { [const { AtomicU64::new(0) }; 2] }; CLASSES];

    /// Ranges made final, and their bytes.
    pub(crate) const MADE: usize = 0;
    pub(crate) const MADE_BYTES: usize = 1;
    /// By [`Ended`] ([`ENDS`]).
    pub(crate) const ENDED: usize = 2;
    pub(crate) const REMAPS: usize = ENDED + ENDS;
    /// By [`Path`] (two): pieces passed over, their bytes, refreshes
    /// passed over whole (nothing asked, nothing copied); uploads and
    /// their bytes.
    pub(crate) const SKIPS: usize = REMAPS + 1;
    pub(crate) const SKIP_BYTES: usize = SKIPS + 2;
    pub(crate) const SKIPPED_WHOLE: usize = SKIP_BYTES + 2;
    pub(crate) const UPLOADS: usize = SKIPPED_WHOLE + 2;
    pub(crate) const UPLOAD_BYTES: usize = UPLOADS + 2;
    pub(crate) const VIEWS_INSIDE: usize = UPLOAD_BYTES + 2;
    pub(crate) const VIEWS_PARTLY: usize = VIEWS_INSIDE + 1;
    pub(crate) const VIEWS_OUTSIDE: usize = VIEWS_PARTLY + 1;
    /// Bytes read inside final ranges, by `Reader` ([`READERS`]).
    pub(crate) const READ_INSIDE: usize = VIEWS_OUTSIDE + 1;
    pub(crate) const CHECKS: usize = READ_INSIDE + READERS;
    pub(crate) const CHECK_BYTES: usize = CHECKS + 1;
    pub(crate) const N: usize = CHECK_BYTES + 1;

    /// Per frame (taken at each report).
    static FRAME: [[AtomicU64; N]; CLASSES] = [const { [const { AtomicU64::new(0) }; N] }; CLASSES];
    /// Since the start: ranges ended by copy-backs (final ranges shaders
    /// wrote), checked ranges whose title bytes differed, ranges whose
    /// bytes could not be read for a checksum.
    static EVER: [[AtomicU64; 3]; CLASSES] = [const { [const { AtomicU64::new(0) }; 3] }; CLASSES];
    pub(crate) const EVER_COPIED_BACK: usize = 0;
    pub(crate) const EVER_CHANGED: usize = 1;
    pub(crate) const EVER_UNREADABLE: usize = 2;

    pub(crate) fn add(class: Class, what: usize, n: u64) {
        FRAME[class as usize][what].fetch_add(n, Relaxed);
    }

    /// The counts since the last take.
    pub(crate) fn take(class: Class) -> [u64; N] {
        std::array::from_fn(|i| FRAME[class as usize][i].swap(0, Relaxed))
    }

    /// Final ranges now and their bytes.
    pub(crate) fn now(class: Class) -> (u64, u64) {
        (NOW[class as usize][0].load(Relaxed), NOW[class as usize][1].load(Relaxed))
    }

    pub(crate) fn ever(class: Class, what: usize) -> u64 {
        EVER[class as usize][what].load(Relaxed)
    }

    pub(super) fn ever_add(class: Class, what: usize) -> u64 {
        EVER[class as usize][what].fetch_add(1, Relaxed) + 1
    }

    pub(super) fn made(class: Class, size: usize) {
        add(class, MADE, 1);
        add(class, MADE_BYTES, size as u64);
        NOW[class as usize][0].fetch_add(1, Relaxed);
        NOW[class as usize][1].fetch_add(size as u64, Relaxed);
    }

    pub(super) fn gone(class: Class, size: usize) {
        NOW[class as usize][0].fetch_sub(1, Relaxed);
        NOW[class as usize][1].fetch_sub(size as u64, Relaxed);
    }

    pub(super) fn ended(class: Class, why: Ended) {
        add(class, ENDED + why as usize, 1);
        if matches!(why, Ended::CopiedBack) {
            ever_add(class, EVER_COPIED_BACK);
        }
    }

    pub(super) fn skipped(class: Class, path: Path, bytes: usize, whole: bool) {
        if bytes > 0 {
            add(class, SKIPS + path as usize, 1);
            add(class, SKIP_BYTES + path as usize, bytes as u64);
        }
        if whole {
            add(class, SKIPPED_WHOLE + path as usize, 1);
        }
    }

    pub(super) fn uploaded(class: Class, path: Path, bytes: usize) {
        add(class, UPLOADS + path as usize, 1);
        add(class, UPLOAD_BYTES + path as usize, bytes as u64);
    }
}

/// The class's check switch (`LARP_STREAMED_FINAL_CHECK=1`,
/// `LARP_WCHEAP_FINAL_CHECK=1`): whether the title's bytes of final
/// ranges stay what their first copy took.
#[cfg(feature = "diagnostics")]
pub(crate) mod check {
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
    use std::sync::{Mutex, OnceLock};

    use super::{CLASSES, Class, Final, Reader, counts};

    pub(crate) fn on(class: Class) -> bool {
        static ON: [OnceLock<bool>; CLASSES] = [const { OnceLock::new() }; CLASSES];
        *ON[class as usize].get_or_init(|| {
            let (variable, words) = match class {
                Class::Streamed => (
                    "LARP_STREAMED_FINAL_CHECK",
                    "streamed chunks checked (LARP_STREAMED_FINAL_CHECK=1): each final range's title bytes are \
                     checksummed at its first copy and again, once a frame, whenever a copy of it is passed over",
                ),
                Class::WcHeap => (
                    "LARP_WCHEAP_FINAL_CHECK",
                    "write-combined heap checked (LARP_WCHEAP_FINAL_CHECK=1): each final range's title bytes are \
                     checksummed at its first copy and again, once a frame, whenever a copy of it is passed over; no \
                     lock of the title's is open on a final range, so a change is a write outside every lock seen",
                ),
            };
            let on = std::env::var_os(variable).is_some_and(|v| v == "1");
            if on {
                tracing::debug!("{words}");
            }
            on
        })
    }

    /// A final range's checksum and what the check did with it.
    #[derive(Default)]
    pub(super) struct State {
        /// Taken at the range's first copy: `None` not yet, `Some(None)` its
        /// bytes could not be read.
        sum: Mutex<Option<Option<u64>>>,
        /// The frame (plus one) it was last checksummed again in.
        frame: AtomicU64,
        /// Its difference was said.
        said: AtomicBool,
    }

    /// The checksum of title memory `[start, end)`, read as a copy reads
    /// it; `None` if a page of it cannot be read.
    fn sum(class: Class, start: usize, end: usize) -> Option<u64> {
        thread_local! {
            static SCRATCH: std::cell::RefCell<Vec<u8>> = const { std::cell::RefCell::new(Vec::new()) };
        }
        SCRATCH.with(|s| {
            let mut s = s.borrow_mut();
            s.clear();
            s.resize(end - start, 0);
            super::reading(Reader::Check);
            if !crate::host::read_into(start as *const u8, &mut s) {
                return None;
            }
            counts::add(class, counts::CHECK_BYTES, (end - start) as u64);
            let hash = blake3::hash(&s);
            let mut first = [0u8; 8];
            first.copy_from_slice(&hash.as_bytes()[..8]);
            Some(u64::from_le_bytes(first))
        })
    }

    /// A copy took part of `f` from title memory: its checksum is taken
    /// if it has none.
    pub(super) fn taken(f: &Final) {
        if !on(f.class) {
            return;
        }
        let mut kept = f.check.sum.lock().unwrap_or_else(|e| e.into_inner());
        if kept.is_none() {
            let now = sum(f.class, f.start, f.end);
            if now.is_none() {
                counts::ever_add(f.class, counts::EVER_UNREADABLE);
            }
            *kept = Some(now);
        }
    }

    /// A copy passed over part of `f`: once a frame, its title bytes are
    /// checksummed again and held against the first.
    pub(super) fn passed(f: &Final) {
        if !on(f.class) {
            return;
        }
        let frame = crate::frame::current() + 1;
        if f.check.frame.swap(frame, Relaxed) == frame {
            return;
        }
        again(f, "a copy passing over it");
    }

    /// `f`'s title bytes are checksummed again and held against the first
    /// (`found`: at what).
    pub(super) fn again(f: &Final, found: &'static str) {
        if !on(f.class) {
            return;
        }
        let Some(Some(first)) = *f.check.sum.lock().unwrap_or_else(|e| e.into_inner()) else {
            return;
        };
        counts::add(f.class, counts::CHECKS, 1);
        let Some(now) = sum(f.class, f.start, f.end) else {
            return;
        };
        // The range ended while its bytes were read (a lock of the title's
        // opened, a release, a placement): what was read may be the next
        // write, which says nothing about this range.
        if now != first && !super::finals().get(&f.start).is_some_and(|g| g.generation == f.generation) {
            return;
        }
        // A write of ours ends the range before it is made
        // (`super::written`): a range still final whose bytes differ was
        // written by something else.
        if now != first && !f.check.said.swap(true, Relaxed) {
            let n = counts::ever_add(f.class, counts::EVER_CHANGED);
            match f.class {
                Class::Streamed => tracing::warn!(
                    address = format_args!("{:#x}", f.start),
                    title_address = format_args!("{:#x}", f.origin),
                    size = f.end - f.start,
                    generation = f.generation,
                    ranges_so_far = n,
                    "streamed chunks: a final range's title bytes changed after its placement \
                     (LARP_STREAMED_FINAL_CHECK; said once per range)"
                ),
                Class::WcHeap => tracing::warn!(
                    address = format_args!("{:#x}", f.start),
                    buffer = format_args!("{:#x}", f.origin),
                    size = f.end - f.start,
                    generation = f.generation,
                    made_final_by = f.how,
                    its_callers = crate::writers::chain_text(&f.chain),
                    found_at = found,
                    ranges_so_far = n,
                    "write-combined heap: a final range's title bytes changed with no lock of the title's open on it \
                     (LARP_WCHEAP_FINAL_CHECK; said once per range)"
                ),
            }
        }
    }
}

/// The frame lines of each class, with the regions' (diagnostics).
#[cfg(feature = "diagnostics")]
pub(crate) fn report(frames: f64) {
    crate::streamed::report(frames);
    crate::wcheap::report(frames);
}
