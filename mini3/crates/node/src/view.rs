use common::ring::Ring;

#[derive(Clone, Debug)]
pub enum View {
    Unconfigured,
    Standalone,
    Member {
        me: String,
        ring: Ring,
        prev: Option<Ring>,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Decision {
    Serve,
    WrongNode(u64),
    TryAgain,
}

impl View {
    pub fn epoch(&self) -> u64 {
        match self {
            View::Member { ring, .. } => ring.epoch(),
            _ => 0,
        }
    }

    pub fn decide(&self, key: &[u8]) -> Decision {
        match self {
            View::Unconfigured => Decision::WrongNode(0),
            View::Standalone => Decision::Serve,
            View::Member { me, ring, prev } => {
                if ring.owner(key) != Some(me.as_str()) {
                    return Decision::WrongNode(ring.epoch());
                }
                match prev {
                    Some(old) if old.owner(key) != Some(me.as_str()) => Decision::TryAgain,
                    _ => Decision::Serve,
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn keys(n: usize) -> Vec<Vec<u8>> {
        (0..n).map(|i| format!("key:{i}").into_bytes()).collect()
    }

    fn member(me: &str, ring: &Ring, prev: Option<&Ring>) -> View {
        View::Member {
            me: me.into(),
            ring: ring.clone(),
            prev: prev.cloned(),
        }
    }

    #[test]
    fn unconfigured_refuses_and_standalone_serves() {
        assert_eq!(View::Unconfigured.decide(b"k"), Decision::WrongNode(0));
        assert_eq!(View::Standalone.decide(b"k"), Decision::Serve);
    }

    #[test]
    fn normal_member_serves_exactly_its_own_keys() {
        let ring = Ring::with_nodes(5, 50, ["a:1", "b:2", "c:3"]);
        let a = member("a:1", &ring, None);
        for k in keys(2000) {
            let expected = if ring.owner(&k) == Some("a:1") {
                Decision::Serve
            } else {
                Decision::WrongNode(5)
            };
            assert_eq!(a.decide(&k), expected);
        }
    }

    #[test]
    fn changing_view_follows_the_table() {
        let old = Ring::with_nodes(1, 50, ["a:1", "b:2"]);
        let new = Ring::with_nodes(2, 50, ["a:1", "b:2", "c:3"]); // c joins
        let gainer = member("c:3", &new, Some(&old));
        let loser = member("a:1", &new, Some(&old));
        let (mut incoming, mut kept, mut given) = (0, 0, 0);
        for k in keys(2000) {
            if new.owner(&k) == Some("c:3") {
                assert_eq!(gainer.decide(&k), Decision::TryAgain); // not arrived yet
                incoming += 1;
            } else {
                assert_eq!(gainer.decide(&k), Decision::WrongNode(2));
            }
            match (old.owner(&k), new.owner(&k)) {
                (Some("a:1"), Some("a:1")) => {
                    assert_eq!(loser.decide(&k), Decision::Serve); // not moving
                    kept += 1;
                }
                (Some("a:1"), _) => {
                    assert_eq!(loser.decide(&k), Decision::WrongNode(2)); // given away
                    given += 1;
                }
                _ => assert_eq!(loser.decide(&k), Decision::WrongNode(2)),
            }
        }
        assert!(
            incoming > 0 && kept > 0 && given > 0,
            "test didn't exercise every row"
        );
    }
}
