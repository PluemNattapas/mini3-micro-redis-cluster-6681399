use bytes::Bytes;
use common::{Frame, proto};

use crate::migrate::{decode_entries, encode_entry};
use crate::node::Node;
use crate::view::View;

pub fn cluster_args(request: &Frame) -> Option<Vec<Bytes>> {
    let Frame::Array(items) = request else {
        return None;
    };
    let Some(Frame::Bulk(name)) = items.first() else {
        return None;
    };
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
            "CLUSTER.IMPORT" => self.import(&args[1..]),
            "CLUSTER.FINISH" => self.finish(&args[1..]),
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
            data.keys()
                .filter(|k| ring.owner(k) != Some(me.as_str()))
                .count()
        });
        if stranded > 0 {
            return Frame::error(format!("ERR SETRING would strand {stranded} keys"));
        }
        *view = View::Member {
            me,
            ring,
            prev: None,
        };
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

    fn import(&self, args: &[Bytes]) -> Frame {
        let entries = match decode_entries(args) {
            Ok(e) => e,
            Err(e) => return Frame::error(format!("ERR {e}")),
        };
        let view = self.view.read().unwrap_or_else(|p| p.into_inner());
        let View::Member {
            me,
            ring,
            prev: Some(_),
        } = &*view
        else {
            return Frame::error("ERR IMPORT outside a change");
        };
        if let Some((k, _)) = entries
            .iter()
            .find(|(k, _)| ring.owner(k) != Some(me.as_str()))
        {
            return Frame::error(format!(
                "ERR IMPORT of key {:?} this node doesn't own",
                String::from_utf8_lossy(k)
            ));
        }
        self.db.with_data(|data| {
            if let Some((k, _)) = entries.iter().find(|(k, _)| data.contains_key(k)) {
                return Frame::error(format!(
                    "ERR IMPORT would overwrite key {:?}",
                    String::from_utf8_lossy(k)
                ));
            }
            let n = entries.len() as i64;
            data.extend(entries);
            Frame::Integer(n)
        })
    }

    fn finish(&self, args: &[Bytes]) -> Frame {
        let [epoch] = args else {
            return Frame::error("ERR usage: CLUSTER.FINISH <epoch>");
        };
        let Some(epoch) = std::str::from_utf8(epoch)
            .ok()
            .and_then(|s| s.parse::<u64>().ok())
        else {
            return Frame::error("ERR bad epoch");
        };
        let mut view = self.view.write().unwrap_or_else(|p| p.into_inner());
        let View::Member { ring, prev, .. } = &mut *view else {
            return Frame::error("ERR FINISH on a node that isn't a member");
        };
        if ring.epoch() != epoch {
            return Frame::error(format!(
                "ERR FINISH for epoch {epoch}, but this node is at {}",
                ring.epoch()
            ));
        }
        *prev = None;
        Frame::ok()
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
        let Frame::Array(dump) = r else {
            panic!("expected a dump, got {r:?}")
        };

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
        assert!(is_err(
            &node.handle(req(&["CLUSTER.BEGIN", "2", "10", "a:1"])),
            "ERR BEGIN on a node"
        ));
        node.handle(req(&["CLUSTER.SETRING", "a:1", "1", "10", "a:1"]));
        assert!(is_err(
            &node.handle(req(&["CLUSTER.BEGIN", "1", "10", "a:1"])),
            "ERR stale ring"
        ));
        assert!(matches!(
            node.handle(req(&["CLUSTER.BEGIN", "2", "10", "a:1"])),
            Frame::Array(_)
        ));
        assert!(is_err(
            &node.handle(req(&["CLUSTER.BEGIN", "3", "10", "a:1"])),
            "ERR a change is already"
        ));
    }

    fn key_owned_by(ring: &Ring, node: &str) -> String {
        (0..)
            .map(|i| format!("k{i}"))
            .find(|k| ring.owner(k.as_bytes()) == Some(node))
            .unwrap()
    }

    #[test]
    fn import_then_finish_makes_the_key_servable() {
        let node = Node::new(View::Unconfigured);
        node.handle(req(&["CLUSTER.SETRING", "b:2", "1", "50", "a:1"]));
        let new = Ring::with_nodes(2, 50, ["a:1", "b:2"]);
        let k = key_owned_by(&new, "b:2");

        assert!(is_err(
            &node.handle(req(&["CLUSTER.IMPORT", &k, "S", "v"])),
            "ERR IMPORT outside"
        ));
        node.handle(req(&["CLUSTER.BEGIN", "2", "50", "a:1", "b:2"]));
        assert!(is_err(&node.handle(req(&["GET", &k])), "TRYAGAIN"));

        assert_eq!(
            node.handle(req(&["CLUSTER.IMPORT", &k, "S", "v"])),
            Frame::Integer(1)
        );
        assert!(is_err(
            &node.handle(req(&["CLUSTER.IMPORT", &k, "S", "v2"])),
            "ERR IMPORT would overwrite"
        ));
        assert!(is_err(&node.handle(req(&["GET", &k])), "TRYAGAIN"));

        assert!(is_err(
            &node.handle(req(&["CLUSTER.FINISH", "1"])),
            "ERR FINISH for epoch"
        ));
        assert_eq!(node.handle(req(&["CLUSTER.FINISH", "2"])), Frame::ok());
        assert_eq!(node.handle(req(&["GET", &k])), Frame::bulk("v"));
        assert_eq!(node.handle(req(&["CLUSTER.FINISH", "2"])), Frame::ok());
    }

    #[test]
    fn import_rejects_keys_owned_elsewhere() {
        let node = Node::new(View::Unconfigured);
        node.handle(req(&["CLUSTER.SETRING", "a:1", "1", "50", "a:1"]));
        node.handle(req(&["CLUSTER.BEGIN", "2", "50", "a:1", "b:2"]));
        let new = Ring::with_nodes(2, 50, ["a:1", "b:2"]);
        let theirs = key_owned_by(&new, "b:2");
        let r = node.handle(req(&["CLUSTER.IMPORT", &theirs, "S", "v"]));
        assert!(is_err(&r, "ERR IMPORT of key"));
        assert_eq!(node.db.len(), 0);
    }
}
