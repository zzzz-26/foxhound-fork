//! Immutable buffer versions confined to a submission prelude or a native
//! command-list recording.
//!
//! A version identifies the exact immutable snapshot that a previously
//! admitted GPU copy will write, not just a guest address. No proof survives
//! its prelude/recording. CPU publication, flight ordering and shadow refreshes are
//! deliberately not changed by this module.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Range {
    pub owner: u64,
    pub resource: usize,
    pub start: usize,
    pub end: usize,
}

impl Range {
    pub fn new(owner: u64, resource: usize, start: usize, len: usize) -> Option<Self> {
        let end = start.checked_add(len)?;
        (len != 0).then_some(Self { owner, resource, start, end })
    }

    fn contains(self, read: Self) -> bool {
        self.owner == read.owner && self.resource == read.resource
            && self.start <= read.start && read.end <= self.end
    }

    fn conflicts(self, write: Self) -> bool {
        // Conservatively discard even disjoint guest ranges of the same
        // resource. The resource can have aliases at different addresses.
        self.resource == write.resource || self.owner == write.owner
            || (self.start < write.end && write.start < self.end)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Snapshot {
    pub place: usize,
    pub offset: usize,
    pub capacity: usize,
}

#[derive(Clone, Copy, Debug)]
struct Version {
    dest: Range,
    source: Snapshot,
    level: u32,
}

const MAX_VERSIONS: usize = 128;

#[derive(Default)]
pub(super) struct Ledger {
    entries: Vec<Version>,
}

impl Ledger {
    pub fn clear(&mut self) { self.entries.clear(); }
    pub fn is_empty(&self) -> bool { self.entries.is_empty() }

    pub fn read(&self, range: Range, level: u32, slot: bool) -> Option<Snapshot> {
        let v = self.entries.iter().rev().find(|v| v.dest.contains(range))?;
        Self::snapshot(v, range, level, slot)
    }

    // Native recordings append only immutable copies of the current
    // producer version. A short recent snapshot can fail the rounded
    // view check while an older, larger snapshot remains valid. Writes
    // invalidate all conflicting entries, not just the newest one.
    // Keep the multi-level forwarding policy unchanged.
    pub fn read_native_compatible(&self, range: Range) -> Option<Snapshot> {
        self.entries.iter().rev().filter(|v| v.level == 0 && v.dest.contains(range))
            .find_map(|v| Self::snapshot(v, range, 1, true))
    }

    fn snapshot(v: &Version, range: Range, level: u32, slot: bool) -> Option<Snapshot> {
        if v.level >= level { return None; }
        let len = range.end.checked_sub(range.start)?;
        let offset = v.source.offset.checked_add(range.start - v.dest.start)?;
        // A CBV is aligned to 256 bytes and its view is rounded up. Refuse
        // to expose bytes beyond the producer's immutable snapshot. The
        // caller marks the original place as a slot to align its base.
        let extent = if slot {
            if offset % 256 != 0 || len > 65536 { return None; }
            len.checked_add(255)? & !255
        } else { len };
        if offset.checked_add(extent)? > v.source.capacity
            || range.start.checked_add(extent)? > v.dest.end { return None; }
        Some(Snapshot { offset, ..v.source })
    }

    pub fn invalidate(&mut self, dest: Range) {
        self.entries.retain(|v| !v.dest.conflicts(dest));
    }

    pub fn write(&mut self, dest: Range, source: Option<Snapshot>, level: u32) {
        self.invalidate(dest);
        if let Some(source) = source { self.remember(dest, source, level); }
    }

    // A read does not change a version. Several immutable snapshots of
    // the same source may coexist, so record without invalidating.
    pub fn remember(&mut self, dest: Range, source: Snapshot, level: u32) {
        let len = dest.end - dest.start;
        if source.offset.checked_add(len).is_none_or(|end| end > source.capacity) { return; }
        // A bounded ledger loses opportunities, never invents a proof.
        if self.entries.len() == MAX_VERSIONS { self.entries.remove(0); }
        self.entries.push(Version { dest, source, level });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn r(owner: u64, start: usize, len: usize) -> Range {
        Range::new(owner, owner as usize, start, len).unwrap()
    }
    fn s(place: usize, capacity: usize) -> Snapshot { Snapshot { place, offset: 0, capacity } }

    #[test]
    fn stage34_copy_chain_preserves_snapshot_provenance() {
        let mut l = Ledger::default();
        l.write(r(1, 1024, 1024), Some(s(7, 1024)), 0);
        let sub = l.read(r(1, 1280, 512), 1, true).unwrap();
        assert_eq!(sub.offset, 256);
        l.write(r(2, 4096, 512), Some(sub), 1);
        assert_eq!(l.read(r(2, 4096, 256), 2, true), Some(sub));
        assert_eq!(l.read(r(2, 4352, 256), 2, true).unwrap().offset, 512);
        assert!(l.read(r(2, 4096, 256), 1, true).is_none());
    }

    #[test]
    fn stage34_overwrites_and_aliases_invalidate_versions() {
        let mut l = Ledger::default();
        l.write(r(1, 1024, 512), Some(s(0, 512)), 0);
        assert!(l.read(r(2, 1024, 256), 1, false).is_none());
        l.write(r(2, 1280, 16), None, 1);
        assert!(l.read(r(1, 1024, 256), 2, false).is_none());
        l.write(r(1, 1024, 512), Some(s(1, 512)), 2);
        l.write(Range { owner: 9, resource: 1, start: 8192, end: 8193 }, None, 3);
        assert!(l.read(r(1, 1024, 512), 4, false).is_none());
    }

    #[test]
    fn stage34_slot_alignment_and_padding_are_proven() {
        let mut l = Ledger::default();
        l.write(r(1, 100, 300), Some(s(0, 300)), 0);
        assert!(l.read(r(1, 101, 20), 1, true).is_none());
        assert!(l.read(r(1, 356, 44), 1, true).is_none());
        assert!(l.read(r(1, 100, 300), 1, true).is_none());
        assert!(l.read(r(1, 100, 256), 1, true).is_some());
        assert!(l.read(r(1, 101, 299), 1, false).is_some());
        assert!(Range::new(1, 1, usize::MAX, 1).is_none());
    }

    #[test]
    fn stage38_native_search_can_use_an_older_complete_view() {
        let mut l = Ledger::default();
        l.remember(r(1, 1024, 512), s(0, 512), 0);
        l.remember(r(1, 1024, 300), s(1, 300), 0);
        assert!(l.read(r(1, 1024, 288), 1, true).is_none());
        assert_eq!(l.read_native_compatible(r(1, 1024, 288)), Some(s(0, 512)));
        l.invalidate(r(1, 1200, 1));
        assert!(l.read_native_compatible(r(1, 1024, 288)).is_none());
        l.remember(r(1, 1024, 512), s(0, 512), 1);
        assert!(l.read_native_compatible(r(1, 1024, 288)).is_none());
    }

    #[test]
    fn stage34_native_snapshots_survive_only_independent_writes() {
        let mut l = Ledger::default();
        l.remember(r(1, 1024, 1024), Snapshot { place: 2, offset: 4096, capacity: 5120 }, 0);
        l.invalidate(r(2, 4096, 256));
        assert_eq!(l.read(r(1, 1280, 256), 1, true).unwrap().offset, 4352);
        l.invalidate(r(1, 8192, 256));
        assert!(l.read(r(1, 1280, 256), 1, true).is_none());
    }

    #[test]
    fn stage34_randomized_copy_and_snapshot_oracle() {
        let mut seed = 34u64;
        let mut random = |n: usize| {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
            ((seed >> 32) as usize) % n
        };
        // Independent resource blocks and disjoint guest address ranges.
        // Each snapshot is frozen at the time of its capture. Compare
        // every admitted forwarding decision with the current byte oracle.
        let mut total_forwarded = 0;
        for _ in 0..100 {
            let mut l = Ledger::default();
            let mut memory: Vec<Vec<u8>> = (0..4).map(|_| (0..1024).map(|_| random(256) as u8).collect()).collect();
            let mut snapshots: Vec<Vec<u8>> = Vec::new();
            for level in 0..200u32 {
                let a = random(4);
                let b = (a + 1 + random(3)) % 4;
                let n = 256 * (1 + random(3));
                let src = 256 * random((1024 - n) / 256 + 1);
                let dst = 256 * random((1024 - n) / 256 + 1);
                let source = r(a as u64 + 1, a * 4096 + src, n);
                let expected = memory[a][src..src + n].to_vec();
                if let Some(s) = l.read(source, level, random(2) == 0) {
                    assert_eq!(&snapshots[s.place][s.offset..s.offset+n], &expected);
                    total_forwarded += 1;
                }
                let snapshot = l.read(source, level, false).unwrap_or_else(|| {
                    let s = s(snapshots.len(), n);
                    snapshots.push(expected.clone());
                    s
                });
                let dest = r(b as u64 + 1, b * 4096 + dst, n);
                match random(4) {
                    0 => {
                        l.invalidate(dest);
                        memory[b][dst..dst+n].fill(random(256) as u8);
                    }
                    1 => { l.remember(source, snapshot, level); }
                    _ => {
                        memory[b][dst..dst+n].copy_from_slice(&expected);
                        l.write(dest, Some(snapshot), level);
                    }
                }
            }
        }
        assert!(total_forwarded > 0);
    }

    #[test]
    fn stage34_bounded_ledger_and_unknown_write() {
        let mut l = Ledger::default();
        for i in 0..=MAX_VERSIONS {
            l.write(r(i as u64 + 1, 1024 * i, 256), Some(s(i, 256)), 0);
        }
        assert!(l.read(r(1, 0, 256), 1, false).is_none());
        assert!(l.read(r(MAX_VERSIONS as u64 + 1, MAX_VERSIONS * 1024, 256), 1, false).is_some());
        l.clear();
        assert!(l.entries.is_empty());
    }
}

#[cfg(test)]
#[test]
fn stage36_gpu_snapshot_does_not_survive_an_alias_write() {
    let mut ledger = Ledger::default();
    let produced = Range::new(11, 22, 4096, 1024).unwrap();
    ledger.remember(produced, Snapshot { place: 0, offset: 256, capacity: 1280 }, 0);
    let sub = Range::new(11, 22, 4352, 256).unwrap();
    assert_eq!(ledger.read(sub, 1, true).unwrap().offset, 512);
    // An alternate identity on the same backing must invalidate even if
    // its guest virtual range is disjoint.
    ledger.invalidate(Range::new(99, 22, 8192, 256).unwrap());
    assert!(ledger.read(sub, 1, true).is_none());
    ledger.remember(produced, Snapshot { place: 0, offset: 256, capacity: 1280 }, 0);
    ledger.clear(); // unknown GPU write
    assert!(ledger.read(sub, 1, true).is_none());
}
