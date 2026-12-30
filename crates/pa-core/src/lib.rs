pub mod canonical;
pub mod fingerprint;
pub mod platforms;
pub mod policy;
pub mod titles;
pub mod turn;

use thiserror::Error;

#[derive(Debug, Error, PartialEq, Eq)]
pub enum CoreError {
    #[error("validation error: {0}")]
    Validation(String),
    #[error("UTF-8 text decoding error")]
    InvalidUtf8,
}

pub fn is_valid_sha256_hex(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

pub fn normalize_sha256(value: &str, field: &str) -> Result<String, CoreError> {
    let lower = value.trim().to_ascii_lowercase();
    if !is_valid_sha256_hex(&lower) {
        return Err(CoreError::Validation(format!(
            "{field} must be a 64-character SHA-256 hex string"
        )));
    }
    Ok(lower)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_and_normalizes_sha256_hex_strings() {
        let upper = format!("  {}  ", "A1B2C3D4".repeat(8));
        let normalized = normalize_sha256(&upper, "archiveSha256").unwrap();
        assert_eq!(normalized, "a1b2c3d4".repeat(8));
        assert!(is_valid_sha256_hex(&normalized));
        assert!(!is_valid_sha256_hex(&"A".repeat(64)));
        assert!(!is_valid_sha256_hex(&"a".repeat(63)));
        assert!(!is_valid_sha256_hex(&format!("{}g", "a".repeat(63))));
        assert!(normalize_sha256("not-a-hash", "jsSha256").is_err());
    }
}
