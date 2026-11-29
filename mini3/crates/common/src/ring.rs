use std::collections::{BTreeMap, BTreeSet};
use xxhash_rust::xxh3::xxh3_64;

pub fn key_hash(key: &[u8]) -> u64 {
    todo!()
}

fn vnode_hash(addr: &str, i: u32) -> u64 {
    todo!()
}

#[derive(Clone, Debug)]
pub struct Ring {
    epoch: u64,
    vnodes: u32,
    nodes: BTreeSet<String>, 
    points: BTreeMap<u64, String>,
}

impl Ring {
    pub fn new(epoch: u64, vnodes: u32) -> Ring { todo!() }

    pub fn with_nodes<I, S>(epoch: u64, vnodes: u32, nodes: I) -> Ring
    where I: IntoIterator<Item = S>, S: Into<String> { todo!() }

    pub fn epoch(&self) -> u64 { self.epoch }
    pub fn vnodes(&self) -> u32 { self.vnodes }
    pub fn nodes(&self) -> impl Iterator<Item = &str> { self.nodes.iter().map(|s| s.as_str()) }
    pub fn len_points(&self) -> usize { self.points.len() }
    pub fn contains(&self, addr: &str) -> bool { self.nodes.contains(addr) }

    pub fn add_node(&mut self, addr: &str) { todo!() }
    pub fn remove_node(&mut self, addr: &str) { todo!() }

    pub fn owner_of_hash(&self, h: u64) -> Option<&str> { todo!() }

    pub fn owner(&self, key: &[u8]) -> Option<&str> {
        self.owner_of_hash(key_hash(key))
    }
}