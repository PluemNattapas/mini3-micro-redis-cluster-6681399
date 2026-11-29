use std::collections::{BTreeMap, BTreeSet};
use xxhash_rust::xxh3::xxh3_64;

pub fn key_hash(key: &[u8]) -> u64 {
    xxh3_64(key)
}

fn vnode_hash(addr: &str, i: u32) -> u64 {
    xxh3_64(format!("{addr}#{i}").as_bytes())
}

#[derive(Clone, Debug)]
pub struct Ring {
    epoch: u64,
    vnodes: u32,
    nodes: BTreeSet<String>, 
    points: BTreeMap<u64, String>,
}

impl Ring {
    pub fn new(epoch: u64, vnodes: u32) -> Ring { 
        Ring { epoch, vnodes, nodes: BTreeSet::new(), points: BTreeMap::new() }
    }

    pub fn with_nodes<I, S>(epoch: u64, vnodes: u32, nodes: I) -> Ring
    where 
        I: IntoIterator<Item = S>, 
        S: Into<String>,
    {
        let mut ring = Ring::new(epoch, vnodes);
        for n in nodes {
            ring.add_node(&n.into());
        }
        ring 
    }

    pub fn epoch(&self) -> u64 { self.epoch }
    pub fn vnodes(&self) -> u32 { self.vnodes }
    pub fn nodes(&self) -> impl Iterator<Item = &str> { self.nodes.iter().map(|s| s.as_str()) }
    pub fn len_points(&self) -> usize { self.points.len() }
    pub fn contains(&self, addr: &str) -> bool { self.nodes.contains(addr) }

    pub fn add_node(&mut self, addr: &str) { 
        if !self.nodes.insert(addr.to_string()) {
            return;
        }
        for i in 0..self.vnodes {
            self.points.entry(vnode_hash(addr, i)).or_insert_with(|| addr.to_string());
        }
    }

    pub fn remove_node(&mut self, addr: &str) {
        if self.nodes.remove(addr) {
            self.points.retain(|_, owner| owner != addr);
        }
    }

    pub fn owner_of_hash(&self, h: u64) -> Option<&str> {
        self.points
            .range(h..)
            .next()
            .or_else(|| self.points.iter().next())
            .map(|(_, owner)| owner.as_str())
    }

    pub fn owner(&self, key: &[u8]) -> Option<&str> {
        self.owner_of_hash(key_hash(key))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hash_is_xxh3_seed0() {
        assert_eq!(key_hash(b""), 0x2D06_8005_38D3_94C2);
    }

    #[test]
    fn vnode_hashes_differ() {
        assert_ne!(vnode_hash("a:1", 0), vnode_hash("a:1", 1));
        assert_ne!(vnode_hash("a:1", 0), vnode_hash("b:2", 0));
    }

    #[test]
    fn point_count() {
        let r = Ring::with_nodes(1, 100, ["a:1", "b:2", "c:3"]);
        assert_eq!(r.len_points(), 300);
        assert_eq!(r.nodes().count(), 3);
    }

    #[test]
    fn add_is_idempotent_and_remove_cleans_up() {
        let mut r = Ring::with_nodes(1, 100, ["a:1", "b:2"]);
        r.add_node("a:1");
        assert_eq!(r.len_points(), 200);
        r.remove_node("a:1");
        assert_eq!(r.len_points(), 100);
        assert!(!r.contains("a:1"));
        r.remove_node("zzz:9");
        assert_eq!(r.len_points(), 100);
    }

        fn keys(n: usize) -> Vec<Vec<u8>> {
        (0..n).map(|i| format!("key:{i}").into_bytes()).collect()
    }

    #[test]
    fn empty_ring_has_no_owner() {
        assert_eq!(Ring::new(0, 100).owner(b"k"), None);
    }

    #[test]
    fn wraps_around() {
        let r = Ring::with_nodes(1, 10, ["a:1", "b:2"]);
        let first = r.points.iter().next().unwrap().1.as_str();
        assert_eq!(r.owner_of_hash(u64::MAX), Some(first));
        assert_eq!(r.owner_of_hash(0), Some(first));
    }

    #[test]
    fn exact_hit_belongs_to_that_point() {
        let r = Ring::with_nodes(1, 10, ["a:1", "b:2"]);
        for (&pos, owner) in &r.points {
            assert_eq!(r.owner_of_hash(pos), Some(owner.as_str()));
        }
    }

    #[test]
    fn deterministic_regardless_of_insert_order() {
        let r1 = Ring::with_nodes(1, 50, ["a:1", "b:2", "c:3"]);
        let r2 = Ring::with_nodes(1, 50, ["c:3", "a:1", "b:2"]);
        for k in keys(10_000) {
            assert_eq!(r1.owner(&k), r2.owner(&k));
        }
    }
}