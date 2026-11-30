use std::collections::HashMap;

use bytes::Bytes;
use common::{Frame, proto, ring::Ring};
use node::{Node, view::View};

const NAMES: [&str; 3] = ["a:1", "b:2", "c:3"];

fn req(args: &[&str]) -> Frame {
    Frame::Array(args.iter().map(|a| Frame::bulk(a.to_string())).collect())
}

fn internal(name: &'static str, args: Vec<Bytes>) -> Frame {
    let mut items = vec![Frame::bulk(name)];
    items.extend(args.into_iter().map(Frame::Bulk));
    Frame::Array(items)
}

fn is_refusal(f: &Frame) -> bool {
    matches!(f, Frame::Error(e) if e.starts_with("WRONGNODE") || e.starts_with("TRYAGAIN"))
}

struct Cluster {
    nodes: Vec<Node>,
}

impl Cluster {
    fn new() -> Cluster {
        Cluster {
            nodes: NAMES
                .iter()
                .map(|_| Node::new(View::Unconfigured))
                .collect(),
        }
    }

    fn node(&self, name: &str) -> &Node {
        &self.nodes[NAMES.iter().position(|n| *n == name).expect("known node")]
    }

    fn read(node: &Node, key: &str) -> Frame {
        if key.starts_with('l') {
            node.handle(req(&["LRANGE", key, "0", "-1"]))
        } else {
            node.handle(req(&["GET", key]))
        }
    }

    fn readers(&self, key: &str) -> Vec<(&'static str, Frame)> {
        NAMES
            .iter()
            .zip(&self.nodes)
            .map(|(name, node)| (*name, Self::read(node, key)))
            .filter(|(_, r)| !is_refusal(r))
            .collect()
    }

    fn assert_no_split_brain(&self, keys: &[String], phase: &str) {
        for k in keys {
            let r = self.readers(k);
            assert!(
                r.len() <= 1,
                "{phase}: {k} served by {:?}",
                r.iter().map(|x| x.0).collect::<Vec<_>>()
            );
        }
    }

    fn assert_settled(&self, ring: &Ring, expected: &HashMap<String, Frame>) {
        for (k, value) in expected {
            let owner = ring.owner(k.as_bytes()).unwrap();
            assert_eq!(self.readers(k), vec![(owner, value.clone())], "key {k}");
        }
    }

    fn change(&self, new: &Ring, keys: &[String]) {
        let mut dump = Vec::new();
        for n in NAMES {
            match self
                .node(n)
                .handle(internal("CLUSTER.BEGIN", proto::ring_to_args(new)))
            {
                Frame::Array(entries) => dump.extend(entries),
                other => panic!("BEGIN on {n}: {other:?}"),
            }
            self.assert_no_split_brain(keys, "during BEGINs");
        }

        let mut by_owner: HashMap<&str, Vec<Bytes>> = HashMap::new();
        for entry in dump {
            let Frame::Array(parts) = entry else {
                panic!("bad dump entry")
            };
            let parts: Vec<Bytes> = parts
                .into_iter()
                .map(|p| match p {
                    Frame::Bulk(b) => b,
                    other => panic!("bad dump part {other:?}"),
                })
                .collect();
            let owner = new.owner(&parts[0]).expect("ring has nodes");
            by_owner.entry(owner).or_default().extend(parts);
        }
        for (owner, args) in by_owner {
            let r = self.node(owner).handle(internal("CLUSTER.IMPORT", args));
            assert!(matches!(r, Frame::Integer(_)), "IMPORT on {owner}: {r:?}");
            self.assert_no_split_brain(keys, "during IMPORTs");
        }

        let epoch = Bytes::from(new.epoch().to_string());
        for n in NAMES {
            let r = self
                .node(n)
                .handle(internal("CLUSTER.FINISH", vec![epoch.clone()]));
            assert_eq!(r, Frame::ok(), "FINISH on {n}");
            self.assert_no_split_brain(keys, "during FINISHes");
        }
    }
}

#[test]
fn add_then_remove_moves_every_key_exactly_once() {
    let c = Cluster::new();
    let r1 = Ring::with_nodes(1, 50, ["a:1", "b:2"]);
    let r2 = Ring::with_nodes(2, 50, ["a:1", "b:2", "c:3"]);
    let r3 = Ring::with_nodes(3, 50, ["b:2", "c:3"]);

    for n in NAMES {
        let mut args = vec![Bytes::from(n)];
        args.extend(proto::ring_to_args(&r1));
        assert_eq!(
            c.node(n).handle(internal("CLUSTER.SETRING", args)),
            Frame::ok()
        );
    }

    let mut expected = HashMap::new();
    for i in 0..300 {
        let k = format!("s{i}");
        let owner = c.node(r1.owner(k.as_bytes()).unwrap());
        assert_eq!(
            owner.handle(req(&["SET", &k, &format!("v{i}")])),
            Frame::ok()
        );
        expected.insert(k, Frame::bulk(format!("v{i}")));
    }
    for i in 0..100 {
        let k = format!("l{i}");
        let owner = c.node(r1.owner(k.as_bytes()).unwrap());
        let r = owner.handle(req(&["RPUSH", &k, "x", "y", &format!("z{i}")]));
        assert_eq!(r, Frame::Integer(3));
        let items = vec![
            Frame::bulk("x"),
            Frame::bulk("y"),
            Frame::bulk(format!("z{i}")),
        ];
        expected.insert(k, Frame::Array(items));
    }
    let keys: Vec<String> = expected.keys().cloned().collect();
    c.assert_settled(&r1, &expected);

    c.change(&r2, &keys);
    c.assert_settled(&r2, &expected);
    assert!(c.node("c:3").db.len() > 0, "the new node received keys");

    c.change(&r3, &keys);
    c.assert_settled(&r3, &expected);
    assert_eq!(c.node("a:1").db.len(), 0, "the removed node is empty");
}
