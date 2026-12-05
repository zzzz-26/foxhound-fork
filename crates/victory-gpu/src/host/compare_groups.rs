//! Stable first-seen grouping of compare jobs. A group contains only one
//! backing, baseline, comparison mode and dirty-audit identity. The index
//! changes lookup complexity, not group ordering or job contents.
use std::collections::HashMap;
use std::hash::Hash;
use std::sync::OnceLock;

pub(super) struct Groups<K> {
    groups: Vec<(K, u64, Vec<usize>)>,
    lookup: Option<HashMap<K, usize>>,
}

pub(super) fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::switch::on("VICTORY_STAGE42_HASH_GROUP_INDEX"))
}

impl<K: Copy + Eq + Hash> Groups<K> {
    pub(super) fn new(indexed: bool, hint: usize) -> Self {
        Self {
            groups: Vec::new(),
            lookup: indexed.then(|| HashMap::with_capacity(hint.min(1024))),
        }
    }
    pub(super) fn add(&mut self, key: K, pieces: u64, index: usize) {
        let at = if let Some(lookup) = &mut self.lookup {
            *lookup.entry(key).or_insert(self.groups.len())
        } else {
            self.groups.iter().position(|(k, ..)| *k == key).unwrap_or(self.groups.len())
        };
        if at == self.groups.len() {
            self.groups.push((key, pieces, vec![index]));
        } else {
            let (_, n, indices) = &mut self.groups[at];
            *n += pieces;
            indices.push(index);
        }
    }
    pub(super) fn finish(self) -> Vec<(K, u64, Vec<usize>)> { self.groups }
}

#[cfg(test)]
mod tests {
    use super::*;
    type Key = (u64, u64, u32, u32, u32, (u32,u32));
    fn jobs(n: usize, distinct: usize) -> Vec<(Key, u64)> {
        (0..n).map(|i| {
            let id = ((i * 7919 + i / 17) % distinct) as u64;
            ((id * 65536, (id + 123) * 65536, (id % 32) as u32 * 16, 1 << 20,
                (id % 3) as u32, ((id % 8) as u32, (id % 4) as u32)), 1 + (i % 64) as u64)
        }).collect()
    }
    fn group(input: &[(Key, u64)], indexed: bool) -> Vec<(Key, u64, Vec<usize>)> {
        let mut groups = Groups::new(indexed, input.len());
        for (i, &(key, count)) in input.iter().enumerate() { groups.add(key, count, i); }
        groups.finish()
    }
    #[test]
    fn stage42_compare_group_index_preserves_exact_order_and_jobs() {
        for n in [0,1,31,32,128,1024,5620] {
            for distinct in [1,7,32,256,1024] {
                let input = jobs(n, distinct);
                assert_eq!(group(&input, false), group(&input, true));
            }
        }
        // Equal backing and baseline but different compare mode/gate: do not merge.
        let a = (1, 2, 0, 65536, 1, (0,0));
        let b = (1, 2, 0, 65536, 2, (0,0));
        let c = (1, 2, 0, 65536, 1, (0,1));
        let g = group(&[(a,1),(b,2),(a,3),(c,4)], true);
        assert_eq!(g, vec![(a,4,vec![0,2]),(b,2,vec![1]),(c,4,vec![3])]);
    }
    #[test]
    #[ignore = "CPU-only grouping microbenchmark"]
    fn stage42_compare_group_costs() {
        for (n, distinct) in [(32,8),(128,32),(512,128),(2048,512),(5620,1024)] {
            let input = jobs(n, distinct);
            assert_eq!(group(&input, false), group(&input, true));
            let loops = 200;
            for indexed in [false,true,true,false] {
                let t = std::time::Instant::now();
                for _ in 0..loops { std::hint::black_box(group(std::hint::black_box(&input), indexed)); }
                println!("STAGE42_GROUP,{n},{distinct},{indexed},{:.3}",t.elapsed().as_secs_f64()*1e6/loops as f64);
            }
        }
    }
}
