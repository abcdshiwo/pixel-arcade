use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::CoreError;

pub fn sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    hex::encode(hasher.finalize())
}

pub fn canonicalize_lf_bytes(bytes: &[u8]) -> Result<Vec<u8>, CoreError> {
    let text = std::str::from_utf8(bytes).map_err(|_| CoreError::InvalidUtf8)?;
    Ok(text.replace("\r\n", "\n").into_bytes())
}

/// Canonicalizes JSON identically to `canonicalizeLibraryJson` / Python `canonical_json`:
/// UTF-8 raw Unicode preserved, object keys sorted lexicographically by Unicode code point,
/// compact `,` and `:` separators with zero extra whitespace.
pub fn canonicalize_library_json(value: &Value) -> String {
    let mut out = String::new();
    write_canonical_json(value, &mut out);
    out
}

fn write_canonical_json(value: &Value, out: &mut String) {
    match value {
        Value::Null => out.push_str("null"),
        Value::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        Value::Number(n) => out.push_str(&n.to_string()),
        Value::String(s) => {
            out.push_str(&serde_json::to_string(s).expect("string JSON serialization infallible"));
        }
        Value::Array(items) => {
            out.push('[');
            for (idx, item) in items.iter().enumerate() {
                if idx > 0 {
                    out.push(',');
                }
                write_canonical_json(item, out);
            }
            out.push(']');
        }
        Value::Object(map) => {
            out.push('{');
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort();
            for (idx, key) in keys.iter().enumerate() {
                if idx > 0 {
                    out.push(',');
                }
                out.push_str(
                    &serde_json::to_string(key).expect("key JSON serialization infallible"),
                );
                out.push(':');
                write_canonical_json(&map[*key], out);
            }
            out.push('}');
        }
    }
}

pub fn hash_canonical_library_json(value: &Value) -> String {
    let canonical = canonicalize_library_json(value);
    sha256_hex(canonical.as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn sorts_nested_keys_and_preserves_unicode() {
        let value = json!({
            "z": 1,
            "a": { "d": "像素游戏厅", "b": [true, null, "x"] }
        });
        assert_eq!(
            canonicalize_library_json(&value),
            r#"{"a":{"b":[true,null,"x"],"d":"像素游戏厅"},"z":1}"#
        );
    }

    #[test]
    fn normalizes_crlf_to_lf() {
        let raw = b"line1\r\nline2\nline3\rsolo\r\n";
        assert_eq!(
            canonicalize_lf_bytes(raw).unwrap(),
            b"line1\nline2\nline3\rsolo\n"
        );
        assert_eq!(
            canonicalize_lf_bytes(&[0xff, 0xfe]),
            Err(CoreError::InvalidUtf8)
        );
    }

    #[test]
    fn matches_nodejs_canonical_library_json_golden_vector() {
        let sample = json!({
            "z": [1, true, null, "像素游戏厅\n\"quote\"\u{0007}"],
            "10": "ten",
            "2": "two",
            "a": { "nested": "ok" }
        });
        assert_eq!(
            canonicalize_library_json(&sample),
            r#"{"10":"ten","2":"two","a":{"nested":"ok"},"z":[1,true,null,"像素游戏厅\n\"quote\"\u0007"]}"#
        );
        assert_eq!(
            hash_canonical_library_json(&sample),
            "4ca43690b08aa00970e00f2723d3be46dfa9b444d403e7caadfdb4ff572e69ef"
        );
    }
}
