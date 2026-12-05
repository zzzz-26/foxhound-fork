//! The notification front end of Larp's heap feed, before changing ownership.
//! No data is copied or published from here. Compare explicit title events
//! with the existing journal, which remains authoritative. A flip is a
//! diagnostic sampling boundary, not a GPU fence or a proof of coherence.
use std::collections::BTreeSet;
use std::sync::{Mutex, OnceLock};
use std::sync::atomic::{AtomicBool, Ordering};

const PAGE: usize = 4096;
const MAX_PAGES: usize = (512 << 20) / PAGE;
const EVENTS: usize = 8;

#[derive(Clone, Copy, Debug)]
#[repr(usize)]
pub enum Event { WriteBack, Flip, TransientRelease, TransientKick, TransientRetired, Material, RecordPool, InstanceLists }

#[derive(Clone, Copy)]
pub struct Region { pub name: &'static str, pub from: usize, pub to: usize }

static ON: AtomicBool = AtomicBool::new(false);
static STATE: OnceLock<Mutex<Audit>> = OnceLock::new();

pub fn hooked() { ON.store(true, Ordering::Release); }
pub fn on() -> bool { ON.load(Ordering::Acquire) }
fn state() -> std::sync::MutexGuard<'static, Audit> {
    STATE.get_or_init(|| Mutex::new(Audit::default())).lock().unwrap_or_else(|e| e.into_inner())
}

/// Convert to page intervals, merging overlaps and rejecting pathological sizes.
fn scope(ranges: &[(usize, usize)]) -> Option<Vec<(usize, usize)>> {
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

#[derive(Default)]
struct Audit {
    spans: Vec<(usize, usize)>,
    pending: Vec<(usize, usize)>,
    card_spans: Vec<(usize, usize)>,
    pending_card: Vec<(usize, usize)>,
    announced: BTreeSet<usize>,
    observed: BTreeSet<usize>,
    event_counts: [u64; EVENTS],
    event_bytes: [u64; EVENTS],
    flips: u64,
    comparable: u64,
    dirty: u64,
    covered: u64,
    card_dirty: u64,
    candidate_unannounced: u64,
    skipped_intervals: u64,
}
fn clipped_insert(spans: &[(usize,usize)], set: &mut BTreeSet<usize>, start: usize, end: usize) {
    if start >= end { return; }
    for &(a,b) in spans {
        let from = start.max(a); let to = end.min(b);
        if from < to { set.extend(from..to); }
    }
}
impl Audit {
    fn announcement(&mut self, address: usize, len: usize, event: Event) {
        let Some(end) = address.checked_add(len) else { return; };
        if len == 0 { return; }
        let i = event as usize;
        self.event_counts[i] = self.event_counts[i].saturating_add(1);
        self.event_bytes[i] = self.event_bytes[i].saturating_add(len as u64);
        clipped_insert(&self.spans, &mut self.announced, address / PAGE, end.div_ceil(PAGE));
    }
    fn observe(&mut self, page: usize, parts: u16) {
        let Some(first) = page.checked_mul(16) else { return; };
        let Some(end) = first.checked_add(16) else { return; };
        for &(a,b) in &self.spans {
            for p in first.max(a)..end.min(b) {
                if parts & (1 << (p-first)) != 0 { self.observed.insert(p); }
            }
        }
    }
    fn flip(&mut self) {
        self.flips += 1;
        let next = scope(&self.pending).unwrap_or_default();
        let cards = scope(&self.pending_card).unwrap_or_default();
        // Only compare samples with unchanged, known range definitions.
        if !self.spans.is_empty() && self.spans == next && self.card_spans == cards {
            self.comparable += 1;
            for &page in &self.observed {
                if self.card_spans.iter().any(|&(a,b)| a <= page && page < b) {
                    self.card_dirty += 1;
                } else {
                    self.dirty += 1;
                    if self.announced.contains(&page) { self.covered += 1; }
                    else { self.candidate_unannounced += 1; }
                }
            }
        } else { self.skipped_intervals += 1; }
        self.spans = next; self.card_spans = cards;
        self.announced.clear(); self.observed.clear();
    }
}

pub fn written(address: usize, len: usize, event: Event) {
    if on() { state().announcement(address, len, event); }
}
pub fn regions(named: &[Region]) {
    if on() { state().pending = named.iter().map(|r| (r.from,r.to)).collect(); }
}
pub fn transient_pool(range: (usize,usize)) { if on() { state().pending.push(range); } }
pub fn cards_own(ranges: &[(usize,usize)]) { if on() { state().pending_card = ranges.to_vec(); } }
/// Existing journal writes, including layer writes and coarse guarded pages.
/// Their observation time is not necessarily the CPU's actual write time.
pub(crate) fn observed(page: usize, parts: u16) {
    if on() { state().observe(page, parts); }
}
pub fn flipped() {
    if !on() { return; }
    let mut a = state(); a.flip();
    if a.flips % 120 == 1 {
        tracing::info!(flips=a.flips, comparable=a.comparable, skipped=a.skipped_intervals,
            scope_pages=a.spans.iter().map(|(x,y)|y-x).sum::<usize>(), dirty=a.dirty,
            announced=a.covered, candidate_unannounced=a.candidate_unannounced,
            card_region_observations=a.card_dirty, counts=?a.event_counts, bytes=?a.event_bytes,
            "stage47 heap event audit (cumulative; page coverage is NOT a write-order proof)");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn stage47_audit_only_compares_stable_scopes_and_clips_events() {
        let mut a = Audit::default();
        a.pending = vec![(PAGE, 4*PAGE), (3*PAGE, 6*PAGE)];
        a.pending_card = vec![(5*PAGE,6*PAGE)];
        a.flip();
        assert_eq!(a.spans, vec![(1,6)]);
        a.announcement(0, 2*PAGE, Event::WriteBack);
        a.observe(0, 0b11_1111);
        a.flip();
        assert_eq!((a.dirty,a.covered,a.candidate_unannounced,a.card_dirty),(4,1,3,1));
        a.pending.push((10*PAGE,12*PAGE));
        a.observe(0, u16::MAX);
        a.flip();
        assert_eq!(a.comparable, 1);
        assert_eq!(a.skipped_intervals, 2);
    }
    #[test]
    fn stage47_audit_refuses_unbounded_scope_and_overflow() {
        assert!(scope(&[(0,(MAX_PAGES+1)*PAGE)]).is_none());
        let mut a = Audit::default(); a.announcement(usize::MAX, 2, Event::Flip);
        assert_eq!(a.event_counts,[0;EVENTS]);
    }
}
