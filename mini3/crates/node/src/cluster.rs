use bytes::Bytes;
use common::{proto, Frame};

use crate::node::Node;
use crate::view::View;
use crate::migrate::encode_entry;

pub fn cluster_args(request: &Frame) -> Option<Vec<Bytes>> {
    let Frame::Array(items) = request else { return None };
    let Some(Frame::Bulk(name)) = items.first() else { return None };
    if !name.to_ascii_uppercase().starts_with(b"CLUSTER.") {
        return None;
    }
    items
        .iter()
        .map(|f| match f {
            Frame::Bulk(b) => Some(b.clone()),
            _ => None,
        })
        .collect()
}

impl Node {
    pub fn cluster(&self, args: Vec<Bytes>) -> Frame {
        let name = String::from_utf8_lossy(&args[0]).to_ascii_uppercase();
        match name.as_str() {
            "CLUSTER.SETRING" => self.set_ring(&args[1..]),
            "CLUSTER.VIEW" => self.view_info(),
            "CLUSTER.BEGIN" => self.begin(&args[1..]),
            _ => Frame::error(format!("ERR unknown cluster command '{name}'")),
        }
    }

    fn set_ring(&self, args: &[Bytes]) -> Frame {
        let Some((me, ring_args)) = args.split_first() else {
            return Frame::error("ERR usage: CLUSTER.SETRING <me> <epoch> <vnodes> <addr>...");
        };
        let ring = match proto::ring_from_args(ring_args) {
            Ok(r) => r,
            Err(e) => return Frame::error(format!("ERR {e}")),
        };
        let me = String::from_utf8_lossy(me).into_owned();

        let mut view = self.view.write().unwrap_or_else(|p| p.into_inner());
        if ring.epoch() < view.epoch() {
            return Frame::error(format!(
                "ERR stale ring: epoch {} < current {}",
                ring.epoch(),
                view.epoch()
            ));
        }
        let stranded = self.db.with_data(|data| {
            data.keys().filter(|k| ring.owner(k) != Some(me.as_str())).count()
        });
        if stranded > 0 {
            return Frame::error(format!("ERR SETRING would strand {stranded} keys"));
        }
        *view = View::Member { me, ring, prev: None };
        Frame::ok()
    }

    fn view_info(&self) -> Frame {
        let view = self.view.read().unwrap_or_else(|p| p.into_inner());
        match &*view {
            View::Unconfigured => Frame::Array(vec![Frame::bulk("unconfigured")]),
            View::Standalone => Frame::Array(vec![Frame::bulk("standalone")]),
            View::Member { me, ring, prev } => Frame::Array(vec![
                Frame::bulk(if prev.is_some() { "changing" } else { "member" }),
                Frame::bulk(me.clone()),
                Frame::Integer(ring.epoch() as i64),
                Frame::Integer(ring.nodes().count() as i64),
            ]),
        }
    }

    fn begin(&self, args: &[Bytes]) -> Frame {
        let new = match proto::ring_from_args(args) {
            Ok(r) => r,
            Err(e) => return Frame::error(format!("ERR {e}")),
        };

        let mut view = self.view.write().unwrap_or_else(|p| p.into_inner());
        let View::Member { me, ring, prev } = &mut *view else {
            return Frame::error("ERR BEGIN on a node that isn't a member");
        };
        if prev.is_some() {
            return Frame::error("ERR a change is already in progress");
        }
        if new.epoch() <= ring.epoch() {
            return Frame::error(format!(
                "ERR stale ring: epoch {} <= current {}",
                new.epoch(),
                ring.epoch()
            ));
        }
        let me_str = me.as_str();
        let dump: Vec<Frame> = self.db.with_data(|data| {
            let leaving: Vec<Bytes> = data
                .keys()
                .filter(|k| new.owner(k) != Some(me_str))
                .cloned()
                .collect();
            leaving
                .into_iter()
                .map(|k| {
                    let v = data.remove(&k).expect("listed above");
                    Frame::Array(encode_entry(&k, &v).into_iter().map(Frame::Bulk).collect())
                })
                .collect()
        });
        *prev = Some(std::mem::replace(ring, new));
        Frame::Array(dump)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use common::ring::Ring;

    fn req(args: &[&str]) -> Frame {
        Frame::Array(args.iter().map(|a| Frame::bulk(a.to_string())).collect())
    }

    fn is_err(f: &Frame, prefix: &str) -> bool {
        matches!(f, Frame::Error(e) if e.starts_with(prefix))
    }

    #[test]
    fn setring_turns_unconfigured_into_member() {
        let node = Node::new(View::Unconfigured);
        assert!(is_err(&node.handle(req(&["SET", "k", "v"])), "WRONGNODE 0"));
        let r = node.handle(req(&["CLUSTER.SETRING", "a:1", "1", "10", "a:1"]));
        assert_eq!(r, Frame::ok());
        assert_eq!(node.handle(req(&["SET", "k", "v"])), Frame::ok());
    }

    #[test]
    fn setring_rejects_older_epoch() {
        let node = Node::new(View::Unconfigured);
        node.handle(req(&["CLUSTER.SETRING", "a:1", "5", "10", "a:1"]));
        let r = node.handle(req(&["CLUSTER.SETRING", "a:1", "3", "10", "a:1"]));
        assert!(is_err(&r, "ERR stale ring"));
    }

    #[test]
    fn setring_refuses_to_strand_keys() {
        let node = Node::standalone();
        for i in 0..100 {
            node.handle(req(&["SET", &format!("k{i}"), "v"]));
        }
        let r = node.handle(req(&["CLUSTER.SETRING", "a:1", "1", "10", "a:1", "b:2"]));
        assert!(is_err(&r, "ERR SETRING would strand"));
    }

    #[test]
    fn begin_hands_over_exactly_the_keys_that_leave() {
        let node = Node::new(View::Unconfigured);
        node.handle(req(&["CLUSTER.SETRING", "a:1", "1", "50", "a:1"]));
        for i in 0..200 {
            node.handle(req(&["SET", &format!("k{i}"), "v"]));
        }
        let r = node.handle(req(&["CLUSTER.BEGIN", "2", "50", "a:1", "b:2"]));
        let Frame::Array(dump) = r else { panic!("expected a dump, got {r:?}") };

        let new = Ring::with_nodes(2, 50, ["a:1", "b:2"]);
        let leaving = (0..200)
            .filter(|i| new.owner(format!("k{i}").as_bytes()) == Some("b:2"))
            .count();
        assert!(leaving > 0);
        assert_eq!(dump.len(), leaving);
        assert_eq!(node.db.len(), 200 - leaving);

        for i in 0..200 {
            let k = format!("k{i}");
            let r = node.handle(req(&["GET", &k]));
            if new.owner(k.as_bytes()) == Some("a:1") {
                assert_eq!(r, Frame::bulk("v"));
            } else {
                assert!(is_err(&r, "WRONGNODE 2"), "{k}: {r:?}");
            }
        }
    }

    #[test]
    fn begin_checks_epoch_and_state() {
        let node = Node::new(View::Unconfigured);
        assert!(is_err(&node.handle(req(&["CLUSTER.BEGIN", "2", "10", "a:1"])), "ERR BEGIN on a node"));
        node.handle(req(&["CLUSTER.SETRING", "a:1", "1", "10", "a:1"]));
        assert!(is_err(&node.handle(req(&["CLUSTER.BEGIN", "1", "10", "a:1"])), "ERR stale ring"));
        assert!(matches!(node.handle(req(&["CLUSTER.BEGIN", "2", "10", "a:1"])), Frame::Array(_)));
        assert!(is_err(&node.handle(req(&["CLUSTER.BEGIN", "3", "10", "a:1"])), "ERR a change is already"));
    }
}