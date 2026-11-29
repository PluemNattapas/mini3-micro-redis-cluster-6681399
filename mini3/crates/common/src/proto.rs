use crate::resp::Frame;
use crate::ring::Ring;

pub fn ring_to_frame(ring: &Ring) -> Frame {
    Frame::Array(vec![
        Frame::Integer(ring.epoch() as i64),
        Frame::Integer(ring.vnodes() as i64),
        Frame::Array(ring.nodes().map(|n| Frame::bulk(n.to_string())).collect()),
    ])
}

pub fn ring_from_frame(frame: &Frame) -> Result<Ring, String> {
    let Frame::Array(items) = frame else {
        return Err(format!("expected a ring array, got {frame:?}"));
    };
    match items.as_slice() {
        [Frame::Integer(epoch), Frame::Integer(vnodes), Frame::Array(nodes)] => {
            let mut addrs = Vec::with_capacity(nodes.len());
            for n in nodes {
                let Frame::Bulk(b) = n else {
                    return Err(format!("bad node entry {n:?}"));
                };
                addrs.push(String::from_utf8(b.to_vec()).map_err(|e| e.to_string())?);
            }
            Ok(Ring::with_nodes(*epoch as u64, *vnodes as u32, addrs))
        }
        _ => Err(format!("malformed ring: {frame:?}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ring_roundtrip() {
        let r = Ring::with_nodes(7, 100, ["127.0.0.1:7001", "127.0.0.1:7002"]);
        assert_eq!(ring_from_frame(&ring_to_frame(&r)).unwrap(), r);
    }

    #[test]
    fn ring_roundtrip_through_wire_bytes() {
        let r = Ring::with_nodes(3, 10, ["a:1", "b:2"]);
        let bytes = ring_to_frame(&r).to_bytes();
        let (frame, used) = crate::resp::parse(&bytes).unwrap();
        assert_eq!(used, bytes.len());
        assert_eq!(ring_from_frame(&frame).unwrap(), r);
    }

    #[test]
    fn rejects_garbage() {
        assert!(ring_from_frame(&Frame::Integer(1)).is_err());
        assert!(ring_from_frame(&Frame::Array(vec![Frame::Integer(1)])).is_err());
    }
}