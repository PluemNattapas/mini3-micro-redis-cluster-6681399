use bytes::Bytes;

use crate::db::Value;

pub fn encode_entry(key: &Bytes, value: &Value) -> Vec<Bytes> {
    let mut out = vec![key.clone()];
    match value {
        Value::Str(s) => {
            out.push(Bytes::from_static(b"S"));
            out.push(s.clone());
        }
        Value::List(items) => {
            out.push(Bytes::from_static(b"L"));
            out.push(Bytes::from(items.len().to_string()));
            out.extend(items.iter().cloned());
        }
    }
    out
}

pub fn decode_entries(args: &[Bytes]) -> Result<Vec<(Bytes, Value)>, String> {
    let mut out = Vec::new();
    let mut rest = args;
    while !rest.is_empty() {
        let [key, kind, tail @ ..] = rest else {
            return Err("truncated entry".into());
        };
        match &kind[..] {
            b"S" => {
                let [value, tail @ ..] = tail else {
                    return Err("string entry without a value".into());
                };
                out.push((key.clone(), Value::Str(value.clone())));
                rest = tail;
            }
            b"L" => {
                let [n, tail @ ..] = tail else {
                    return Err("list entry without a length".into());
                };
                let n: usize = std::str::from_utf8(n)
                    .ok()
                    .and_then(|s| s.parse().ok())
                    .ok_or("bad list length")?;
                if tail.len() < n {
                    return Err("list entry shorter than its length".into());
                }
                let (items, tail) = tail.split_at(n);
                out.push((key.clone(), Value::List(items.iter().cloned().collect())));
                rest = tail;
            }
            other => {
                return Err(format!(
                    "unknown entry type {:?}",
                    String::from_utf8_lossy(other)
                ));
            }
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn b(s: &str) -> Bytes {
        Bytes::copy_from_slice(s.as_bytes())
    }

    #[test]
    fn entries_roundtrip() {
        let entries = vec![
            (b("s1"), Value::Str(b("hello"))),
            (b("tricky"), Value::Str(b("L"))),
            (b("l1"), Value::List(["a", "S", "3"].map(b).into())),
            (b("empty"), Value::Str(b(""))),
        ];
        let flat: Vec<Bytes> = entries
            .iter()
            .flat_map(|(k, v)| encode_entry(k, v))
            .collect();
        assert_eq!(decode_entries(&flat).unwrap(), entries);
    }

    #[test]
    fn rejects_malformed_input() {
        assert!(decode_entries(&[b("k"), b("L"), b("3"), b("a")]).is_err());
        assert!(decode_entries(&[b("k"), b("X"), b("v")]).is_err());
        assert!(decode_entries(&[b("k")]).is_err());
    }
}
