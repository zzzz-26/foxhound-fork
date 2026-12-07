//! The streaming pager asks while holding its allocator lock. Do not walk
//! thousands of queued reads under the storage scheduler's lock for each
//! block it tries to reuse. Overlaps, duplicates and adjacent requests are
//! distinct; a read remains indexed until its destination has actually landed.
use std::collections::BTreeMap;

#[derive(Default)]
pub(super) struct Destinations {
    // Source ABI: a destination has a u32 byte length. Within each size
    // class only starts within one maximum length of the query can meet it.
    ranges: [BTreeMap<(usize, usize), usize>; 32],
    nonempty: u32,
}

impl Destinations {
    fn key((at, len): (usize, usize)) -> (usize, (usize, usize)) {
        let len = len.max(1);
        (len.ilog2() as usize, (at, at.saturating_add(len)))
    }

    pub(super) fn add(&mut self, dest: Option<(usize, usize)>) {
        let Some(dest) = dest else { return };
        let (class, key) = Self::key(dest);
        *self.ranges[class].entry(key).or_default() += 1;
        self.nonempty |= 1 << class;
    }

    pub(super) fn remove(&mut self, dest: Option<(usize, usize)>) {
        let Some(dest) = dest else { return };
        let (class, key) = Self::key(dest);
        let range = &mut self.ranges[class];
        if let std::collections::btree_map::Entry::Occupied(mut e) = range.entry(key) {
            *e.get_mut() -= 1;
            if *e.get() == 0 { e.remove(); }
        }
        if range.is_empty() { self.nonempty &= !(1 << class); }
    }

    pub(super) fn meets(&self, at: usize, len: usize) -> bool {
        let end = at.saturating_add(len.max(1));
        let mut active = self.nonempty;
        while active != 0 {
            let class = active.trailing_zeros() as usize;
            active &= active - 1;
            let max_len = (1usize << (class + 1)) - 1;
            let first = at.saturating_sub(max_len - 1);
            if self.ranges[class].range((first, 0)..(end, 0)).rev().any(|(&(_, to), _)| at < to) {
                return true;
            }
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scan(live: &[(usize, usize)], at: usize, len: usize) -> bool {
        live.iter().any(|&(a, n)| a < at.saturating_add(len.max(1)) && at < a.saturating_add(n.max(1)))
    }

    #[test]
    fn a_block_is_reusable_only_after_its_last_overlapping_read_lands_or_is_cancelled() {
        let mut idx = Destinations::default();
        let mut live = vec![(0x18000, 0x24000), (0x20000, 0x200), (0x20000, 0x200), (0x40000, 0)];
        for &r in &live { idx.add(Some(r)); }
        for _ in 0..=live.len() {
            for at in [0x17fff, 0x18000, 0x20000, 0x201ff, 0x20200, 0x3bfff, 0x3c000, 0x40000, 0x40001] {
                for len in [0, 1, 0x10000] { assert_eq!(idx.meets(at, len), scan(&live, at, len)); }
            }
            if !live.is_empty() { idx.remove(Some(live.remove(0))); }
        }
        assert_eq!(idx.nonempty, 0);
        idx.add(Some((usize::MAX - 5, u32::MAX as usize)));
        assert!(idx.meets(usize::MAX - 1, 0));
        assert!(!idx.meets(0, 1));
    }

    fn replay(count: usize, probes: usize, timing: bool) {
        use std::hint::black_box;
        use std::time::Instant;
        let mut rng = 0x1254_ed99u32;
        let mut next = || { rng ^= rng << 13; rng ^= rng >> 17; rng ^= rng << 5; rng as usize };
        let mut index = Destinations::default();
        let live: Vec<_> = (0..count).map(|_| (next() % (192 << 20), 4096 << (next() % 7))).collect();
        for &dest in &live { index.add(Some(dest)); }
        let queries: Vec<_> = (0..probes).map(|_| ((next() % 8192) << 16, 65536 << (next() % 3))).collect();
        let run = |indexed: bool| {
            let start = Instant::now();
            let results: Vec<_> = queries.iter().map(|&(a,n)| if indexed { black_box(&index).meets(a,n) }
                else { scan(black_box(&live), a,n) }).collect();
            (results, start.elapsed())
        };
        let (baseline, _) = run(false);
        for indexed in if timing { &[false, true, true, false][..] } else { &[true][..] } {
            let (result, elapsed) = run(*indexed);
            assert_eq!(baseline, result);
            if timing { println!("requests={count} probes={probes} indexed={indexed} intersect={} ms={:.3}",
                result.iter().filter(|&&v| v).count(), elapsed.as_secs_f64() * 1000.0); }
        }
    }

    #[test]
    fn indexed_pager_queries_match_scanning_a_mixed_storage_batch() { replay(500, 2048, false); }

    #[test]
    #[ignore = "single-thread CPU timing, no title or GPU"]
    fn compare_chase_sized_stream_batches() {
        for count in [64, 1024, 4095] { replay(count, 8192, true); }
    }
}
