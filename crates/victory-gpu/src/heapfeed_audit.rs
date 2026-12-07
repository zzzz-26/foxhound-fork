//! Announcement front end. Notifications are hints, never ownership or a
//! write-order proof. The existing journal and guard publication remain the
//! authority. Keep event recording off a global lock and coalesce hot pages.
use std::sync::{Arc, Mutex, OnceLock};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};

const PAGE: usize = 4096;
const MAX_PAGES: usize = (512 << 20) / PAGE;
const MAX_SPANS: usize = 256;
const EVENTS: usize = 8;
const SHARDS: usize = 32;
const GUARD: usize = 64 << 10;
const LOW_END: usize = 1usize << 32;
const HINT_WORDS: usize = LOW_END / GUARD / 64;

#[derive(Clone, Copy, Debug)]
#[repr(usize)]
pub enum Event { WriteBack, Flip, TransientRelease, TransientKick, TransientRetired, Material, RecordPool, InstanceLists }

#[derive(Clone, Copy)]
pub struct Region { pub name: &'static str, pub from: usize, pub to: usize }

static ON: AtomicBool = AtomicBool::new(false);
static STATE: OnceLock<Audit> = OnceLock::new();
static NEXT_SHARD: AtomicUsize = AtomicUsize::new(0);
thread_local! { static SHARD: usize = NEXT_SHARD.fetch_add(1, Ordering::Relaxed) % SHARDS; }
// A separate, deliberately lossy scheduling hint, for the known low graphics
// address space. It does not clear write-watch bits or change the journal.
static HINTS: [AtomicU64; HINT_WORDS] = [const { AtomicU64::new(0) }; HINT_WORDS];
static PREVIOUS: [AtomicU64; HINT_WORDS] = [const { AtomicU64::new(0) }; HINT_WORDS];

pub fn hooked() { ON.store(true, Ordering::Release); }
/// Installed only after every exact-image announcement hook is validated.
pub fn set_ownership_probe(probe:fn(u64,u64)->Option<Vec<(usize,usize)>>) {
    #[cfg(windows)]
    crate::heapfeed::set_ownership_probe(probe);
    #[cfg(not(windows))]
    let _=probe;
}
pub fn on() -> bool { ON.load(Ordering::Acquire) }
fn state() -> &'static Audit { STATE.get_or_init(Audit::default) }
pub fn material_ordering() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    // Audit does not need to impose the title-specific production-feed wait.
    if *ON.get_or_init(|| std::env::var_os("VICTORY_STAGE48_MATERIAL_ORDERING").is_some_and(|v| v == "1")) {return true;}
    #[cfg(windows)]
    {crate::heapfeed::restrict_submission()}
    #[cfg(not(windows))]
    {false}
}
pub(crate) fn hints_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_STAGE48_HEAP_HINTS").is_some_and(|v| v == "1"))
}

fn audit_counts() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_STAGE48_HEAP_AUDIT_COUNTS").is_some_and(|v| v == "1"))
}
static HINT_TOTALS: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
pub(crate) fn hint_stats() -> [u64;2] { HINT_TOTALS.each_ref().map(|v| v.load(Ordering::Relaxed)) }

/// Convert to page intervals, merging overlaps and rejecting pathological sizes.
fn scope(ranges: &[(usize, usize)]) -> Option<Vec<(usize, usize)>> {
    if ranges.len() > MAX_SPANS { return None; }
    let mut spans: Vec<_> = ranges.iter().filter(|(a,b)| *a < *b)
        .map(|&(a,b)| (a / PAGE, b.div_ceil(PAGE))).collect();
    spans.sort_unstable();
    let mut merged: Vec<(usize,usize)> = Vec::new();
    for (a,b) in spans {
        if let Some(last) = merged.last_mut() && a <= last.1 { last.1 = last.1.max(b); }
        else { merged.push((a,b)); }
    }
    let count = merged.iter().try_fold(0usize, |n, &(a,b)| n.checked_add(b-a))?;
    (count <= MAX_PAGES).then_some(merged)
}

fn mask(first: usize, last: usize) -> u64 {
    debug_assert!(first < last && last <= 64);
    (u64::MAX >> (64 - (last - first))) << first
}
fn set_range(bits: &mut [u64], mut first: usize, last: usize) {
    while first < last {
        let end = last.min((first / 64 + 1) * 64);
        bits[first / 64] |= mask(first % 64, (end - first) + first % 64);
        first = end;
    }
}

#[derive(Default)]
struct Scope {
    spans: Vec<(usize, usize)>,
    // Compact offsets, even when virtual spans are far apart.
    offsets: Vec<usize>,
    pages: usize,
}
impl Scope {
    fn new(spans: Vec<(usize, usize)>) -> Self {
        let mut pages = 0;
        let offsets = spans.iter().map(|&(a,b)| { let at = pages; pages += b-a; at }).collect();
        Self { spans, offsets, pages }
    }
    fn insert(&self, bits: &mut [u64], start: usize, end: usize) {
        if start >= end { return; }
        let first = self.spans.partition_point(|&(_, b)| b <= start);
        for (&(a,b), &offset) in self.spans[first..].iter().zip(&self.offsets[first..]) {
            if a >= end { break; }
            let from = start.max(a); let to = end.min(b);
            if from < to { set_range(bits, offset + from-a, offset + to-a); }
        }
    }
}
#[derive(Default)]
struct Shard {
    scope: Arc<Scope>,
    announced: Vec<u64>,
    observed: Vec<u64>,
    event_counts: [u64; EVENTS],
    event_bytes: [u64; EVENTS],
}
impl Shard {
    fn announcement(&mut self, address: usize, len: usize, event: Event) {
        let Some(end) = address.checked_add(len) else { return; };
        if len == 0 { return; }
        let i = event as usize;
        self.event_counts[i] = self.event_counts[i].saturating_add(1);
        self.event_bytes[i] = self.event_bytes[i].saturating_add(len as u64);
        self.scope.insert(&mut self.announced, address / PAGE, end.div_ceil(PAGE));
    }
    fn observe(&mut self, page: usize, mut parts: u16) {
        let Some(first) = page.checked_mul(16) else { return; };
        let Some(end) = first.checked_add(16) else { return; };
        if parts == u16::MAX { self.scope.insert(&mut self.observed, first, end); return; }
        while parts != 0 {
            let lo = parts.trailing_zeros() as usize;
            let n = (parts >> lo).trailing_ones() as usize;
            self.scope.insert(&mut self.observed, first+lo, first+lo+n);
            parts &= !(((1u32 << n)-1) << lo) as u16;
        }
    }
    fn reset(&mut self, scope: Arc<Scope>) {
        let words = scope.pages.div_ceil(64);
        self.scope = scope;
        self.announced.resize(words, 0); self.announced.fill(0);
        self.observed.resize(words, 0); self.observed.fill(0);
    }
}
#[derive(Default)]
struct Totals {
    scope: Arc<Scope>,
    pending: Vec<(usize, usize)>,
    card_spans: Vec<(usize, usize)>,
    pending_card: Vec<(usize, usize)>,
    event_counts: [u64; EVENTS],
    event_bytes: [u64; EVENTS],
    flips: u64, comparable: u64, dirty: u64, covered: u64, card_dirty: u64,
    candidate_unannounced: u64, skipped_intervals: u64,
}
struct Audit { totals: Mutex<Totals>, shards: [Mutex<Shard>; SHARDS] }
impl Default for Audit {
    fn default() -> Self { Self { totals: Mutex::default(), shards: std::array::from_fn(|_| Mutex::default()) } }
}
impl Audit {
    fn shard(&self, i: usize) -> std::sync::MutexGuard<'_, Shard> { self.shards[i].lock().unwrap_or_else(|e| e.into_inner()) }
    fn totals(&self) -> std::sync::MutexGuard<'_, Totals> { self.totals.lock().unwrap_or_else(|e| e.into_inner()) }
    fn flip(&self) {
        let mut t = self.totals();
        // All event producers hold only one shard, and never take totals.
        // Take all in order so a producer belongs to exactly one interval.
        let mut shards: [_; SHARDS] = std::array::from_fn(|i| self.shard(i));
        t.flips += 1;
        let next = scope(&t.pending);
        let cards = scope(&t.pending_card);
        let valid = next.is_some() && cards.is_some();
        let next = next.unwrap_or_default();
        let cards = cards.unwrap_or_default();
        let stable = valid && !t.scope.spans.is_empty() && t.scope.spans == next && t.card_spans == cards;
        if stable {
            t.comparable += 1;
            let words = t.scope.pages.div_ceil(64);
            let mut announced = vec![0u64; words];
            let mut observed = vec![0u64; words];
            let mut card = vec![0u64; words];
            for s in &shards {
                for (a, b) in announced.iter_mut().zip(&s.announced) { *a |= *b; }
                for (a, b) in observed.iter_mut().zip(&s.observed) { *a |= *b; }
            }
            for &(a,b) in &cards { t.scope.insert(&mut card, a,b); }
            for ((a,o), c) in announced.into_iter().zip(observed).zip(card) {
                let cpu = o & !c;
                t.card_dirty += (o & c).count_ones() as u64;
                t.dirty += cpu.count_ones() as u64;
                t.covered += (cpu & a).count_ones() as u64;
                t.candidate_unannounced += (cpu & !a).count_ones() as u64;
            }
        } else { t.skipped_intervals += 1; }
        let next = if valid { next } else { Vec::new() };
        if t.scope.spans != next { t.scope = Arc::new(Scope::new(next)); }
        t.card_spans = cards;
        for s in &mut shards {
            for i in 0..EVENTS {
                t.event_counts[i] = t.event_counts[i].saturating_add(s.event_counts[i]);
                t.event_bytes[i] = t.event_bytes[i].saturating_add(s.event_bytes[i]);
            }
            s.event_counts = [0;EVENTS]; s.event_bytes = [0;EVENTS];
            s.reset(t.scope.clone());
        }
        drop(shards);
        if t.flips % 120 == 1 {
            tracing::info!(flips=t.flips, comparable=t.comparable, skipped=t.skipped_intervals,
                scope_pages=t.scope.pages, dirty=t.dirty, announced=t.covered,
                candidate_unannounced=t.candidate_unannounced, card_region_observations=t.card_dirty,
                counts=?t.event_counts, bytes=?t.event_bytes,
                "stage48 heap event audit (cumulative; page coverage is NOT a write-order proof)");
        }
    }
}

fn hint(address: usize, len: usize) {
    let Some(end) = address.checked_add(len) else { return; };
    if len == 0 || address >= LOW_END { return; }
    let mut at = address / GUARD;
    let last = end.min(LOW_END).div_ceil(GUARD);
    while at < last {
        let to = last.min((at / 64+1)*64);
        let m = mask(at%64, to-at+at%64);
        let word = &HINTS[at/64];
        // A missed concurrent reset only loses a hint, not a write.
        if word.load(Ordering::Relaxed) & m != m { word.fetch_or(m, Ordering::Relaxed); }
        at = to;
    }
}

/// Extract at most 64 contiguous announced guard blocks from a large low
/// heap range. The planner must independently prove the complement clean;
/// these hints may be overinclusive, stale, or missing entirely.
pub(crate) fn hint_runs(first: usize, last: usize) -> Option<Vec<(usize, usize)>> {
    if !on() || !hints_on() || last > LOW_END/GUARD || last.saturating_sub(first) < (32<<20)/GUARD { return None; }
    collect_runs(first, last, |w| HINTS[w].load(Ordering::Relaxed) | PREVIOUS[w].load(Ordering::Relaxed))
}
fn collect_runs(first: usize, last: usize, word: impl Fn(usize) -> u64) -> Option<Vec<(usize,usize)>> {
    if first >= last { return None; }
    let mut runs: Vec<(usize,usize)> = Vec::new();
    let mut count = 0;
    for w in first/64..last.div_ceil(64) {
        let base = w*64;
        let mut bits = word(w) & mask(first.saturating_sub(base), (last-base).min(64));
        while bits != 0 {
            let lo = bits.trailing_zeros() as usize;
            let n = (bits >> lo).trailing_ones() as usize;
            let end = lo+n;
            bits &= !mask(lo,end);
            count += n;
            if count > (last-first)/2 { return None; }
            if let Some(tail) = runs.last_mut() && tail.1 == base+lo { tail.1 = base+end; }
            else { if runs.len() == 64 { return None; } runs.push((base+lo, base+end)); }
        }
    }
    (!runs.is_empty()).then_some(runs)
}

pub fn written(address: usize, len: usize, event: Event) {
    if !on() { return; }
    #[cfg(windows)]
    crate::heapfeed::written_event(address,len,Some(event));
    if hints_on() { hint(address, len); }
    if audit_counts() { SHARD.with(|&i| state().shard(i).announcement(address,len,event)); }
}
pub fn regions(named: &[Region]) {
    #[cfg(windows)]
    crate::heapfeed::regions(named);
    if on() && audit_counts() { state().totals().pending = named.iter().take(MAX_SPANS+1).map(|r| (r.from,r.to)).collect(); }
}
pub fn transient_pool(range: (usize,usize)) {
    #[cfg(windows)]
    crate::heapfeed::transient(range); if on() && audit_counts() { let mut t=state().totals(); if t.pending.len() <= MAX_SPANS { t.pending.push(range); } } }
pub fn cards_own(ranges: &[(usize,usize)]) {
    #[cfg(windows)]
    crate::heapfeed::cards_own(ranges); if on() && audit_counts() { state().totals().pending_card = ranges.iter().take(MAX_SPANS+1).copied().collect(); } }
/// Existing journal writes, including layer writes and coarse guarded pages.
pub(crate) fn observed(page: usize, parts: u16) {
    if on() && audit_counts() { SHARD.with(|&i| state().shard(i).observe(page,parts)); }
}
pub fn flipped() {
    if !on() { return; }
    if hints_on() {
        let mut blocks = 0u64;
        for (old, current) in PREVIOUS.iter().zip(&HINTS) {
            let bits = current.swap(0,Ordering::Relaxed);
            old.store(bits,Ordering::Relaxed);
            blocks += bits.count_ones() as u64;
        }
        HINT_TOTALS[0].fetch_add(1,Ordering::Relaxed);
        HINT_TOTALS[1].fetch_add(blocks,Ordering::Relaxed);
    }
    if audit_counts() { state().flip(); }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn stage47_audit_only_compares_stable_scopes_and_clips_events() {
        let a = Audit::default();
        { let mut t=a.totals(); t.pending=vec![(PAGE,4*PAGE),(3*PAGE,6*PAGE)]; t.pending_card=vec![(5*PAGE,6*PAGE)]; }
        a.flip();
        assert_eq!(a.totals().scope.spans,vec![(1,6)]);
        a.shard(0).announcement(0,2*PAGE,Event::WriteBack);
        a.shard(1).observe(0,0b11_1111);
        a.shard(2).observe(0,0b11_1111); // same observed pages must not double count
        a.flip();
        { let mut t=a.totals(); assert_eq!((t.dirty,t.covered,t.candidate_unannounced,t.card_dirty),(4,1,3,1)); t.pending.push((10*PAGE,12*PAGE)); }
        a.shard(0).observe(0,u16::MAX);
        a.flip();
        assert_eq!(a.totals().comparable,1);
        assert_eq!(a.totals().skipped_intervals,2);
    }
    #[test]
    fn stage47_audit_refuses_unbounded_scope_and_overflow() {
        assert!(scope(&[(0,(MAX_PAGES+1)*PAGE)]).is_none());
        let mut a=Shard::default(); a.announcement(usize::MAX,2,Event::Flip);
        assert_eq!(a.event_counts,[0;EVENTS]);
    }
    #[test]
    fn stage48_bitmap_equivalence_and_concurrent_union() {
        use std::collections::BTreeSet;
        let a=Audit::default();
        a.totals().pending=vec![(3*PAGE,170*PAGE),(200*PAGE,300*PAGE)];
        a.flip();
        let expected: BTreeSet<_>=(3..170).chain(200..300).filter(|p|p%3==0).collect();
        std::thread::scope(|s| { for i in 0..8 { let a=&a; s.spawn(move || { for p in i..300 { if p%3==0 { a.shard(i).announcement(p*PAGE,PAGE,Event::Material); } } }); } });
        for p in 0..19 { a.shard(9).observe(p,u16::MAX); }
        a.flip();
        let t=a.totals(); assert_eq!(t.dirty,267); assert_eq!(t.covered,expected.len() as u64); assert_eq!(t.candidate_unannounced,267-expected.len() as u64);
    }
    /// Representative small material notifications; compares the old
    /// global ordered set with the new sharded bitmap. CPU only.
    #[test]
    #[ignore]
    fn stage48_notification_costs() {
        use std::collections::BTreeSet;
        const N: usize = 100_000;
        const THREADS: usize = 8;
        const PAGES: usize = (174 << 20) / PAGE;
        let events = |i: usize, n: usize| (i * 137 + n * 13) % (PAGES-4);
        for _ in 0..2 {
            let old = Mutex::new(BTreeSet::new());
            let start = std::time::Instant::now();
            std::thread::scope(|s| { for i in 0..THREADS { let old=&old; s.spawn(move || {
                for n in 0..N { let a=events(i,n); old.lock().unwrap().extend(a..a+4); }
            }); } });
            let old_us=start.elapsed().as_micros();
            let a=Audit::default(); a.totals().pending=vec![(0,PAGES*PAGE)]; a.flip();
            let start=std::time::Instant::now();
            std::thread::scope(|s| { for i in 0..THREADS { let a=&a; s.spawn(move || {
                for n in 0..N { let p=events(i,n); a.shard(i).announcement(p*PAGE,4*PAGE,Event::Material); }
            }); } });
            let new_us=start.elapsed().as_micros();
            for p in 0..PAGES.div_ceil(16) { a.shard(THREADS).observe(p,u16::MAX); }
            let began=std::time::Instant::now(); a.flip(); let flip_us=began.elapsed().as_micros();
            assert_eq!(a.totals().covered,old.into_inner().unwrap().len() as u64);
            assert_eq!(a.totals().event_counts[Event::Material as usize],(N*THREADS) as u64);
            println!("STAGE48_NOTIFY events={} old_us={} bitmap_us={} union_us={} covered={}",N*THREADS,old_us,new_us,flip_us,a.totals().covered);
        }
    }
    #[test]
    fn stage48_hint_runs_coalesce_across_words_and_reject_dense() {
        assert_eq!(collect_runs(0,192,|w| match w {0=>1<<63,1=>3,2=>8,_=>0}),Some(vec![(63,66),(131,132)]));
        assert_eq!(collect_runs(1,100,|_|u64::MAX),None);
        assert_eq!(collect_runs(1,100,|_|0),None);
        assert_eq!(collect_runs(4,100,|w|if w==0 {1|16} else {0}),Some(vec![(4,5)]));
    }
}
