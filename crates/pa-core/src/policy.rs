use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use rand::Rng;
use serde_json::Value;

const ROOM_CODE_ALPHABET: &[u8] = b"23456789ABCDEFGHJKMNPQRSTUVWXYZ";
const PEER_ID_ALPHABET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789_-";

pub fn is_manual_build_details(details: Option<&Value>) -> bool {
    details
        .and_then(|v| v.get("sourceKind"))
        .and_then(|v| v.as_str())
        == Some("manual")
}

#[derive(Debug, Clone, Copy)]
pub struct PublicationInputs<'a> {
    pub rom_is_public: bool,
    pub static_status: &'a str,
    pub compat_status: &'a str,
    pub has_batch_reference: bool,
    pub is_manual_build: bool,
    pub experimental_enabled: bool,
}

pub fn publication_mode(input: PublicationInputs<'_>) -> Option<&'static str> {
    if input.compat_status == "ready" {
        return Some("verified");
    }
    if input.is_manual_build
        && !input.has_batch_reference
        && input.static_status == "complete"
        && input.compat_status == "unverified"
    {
        return Some("manual");
    }
    if input.experimental_enabled
        && input.rom_is_public
        && input.static_status == "complete"
        && input.compat_status == "unverified"
        && input.has_batch_reference
    {
        return Some("experimental");
    }
    None
}

pub fn can_publish_manual_rom(user_role: &str, allow_user_public_upload: bool) -> bool {
    user_role == "admin" || allow_user_public_upload
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct QuotaExceeded {
    pub limit_bytes: i64,
    pub used_bytes: i64,
    pub incoming_bytes: i64,
}

pub fn effective_user_quota_bytes(
    user_role: &str,
    user_quota_bytes: Option<i64>,
    default_user_quota_bytes: i64,
) -> Option<i64> {
    if user_role == "admin" {
        return None;
    }
    let effective = user_quota_bytes.unwrap_or(default_user_quota_bytes);
    if effective > 0 { Some(effective) } else { None }
}

pub fn check_quota_allowance(
    user_role: &str,
    used_bytes: i64,
    user_quota_bytes: Option<i64>,
    default_user_quota_bytes: i64,
    incoming_bytes: i64,
) -> Result<(), QuotaExceeded> {
    if let Some(limit) =
        effective_user_quota_bytes(user_role, user_quota_bytes, default_user_quota_bytes)
        && used_bytes.saturating_add(incoming_bytes) > limit
    {
        return Err(QuotaExceeded {
            limit_bytes: limit,
            used_bytes,
            incoming_bytes,
        });
    }
    Ok(())
}

pub fn generate_room_code() -> String {
    let mut rng = rand::thread_rng();
    (0..6)
        .map(|_| {
            let idx = rng.gen_range(0..ROOM_CODE_ALPHABET.len());
            ROOM_CODE_ALPHABET[idx] as char
        })
        .collect()
}

pub fn generate_peer_id() -> String {
    let mut rng = rand::thread_rng();
    (0..8)
        .map(|_| {
            let idx = rng.gen_range(0..PEER_ID_ALPHABET.len());
            PEER_ID_ALPHABET[idx] as char
        })
        .collect()
}

pub fn generate_session_token() -> String {
    let mut bytes = [0u8; 32];
    rand::thread_rng().fill(&mut bytes);
    URL_SAFE_NO_PAD.encode(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn evaluates_publication_modes_correctly() {
        // Smoke-accepted ready build -> verified regardless of manual/batch origin
        assert_eq!(
            publication_mode(PublicationInputs {
                rom_is_public: false,
                static_status: "complete",
                compat_status: "ready",
                has_batch_reference: true,
                is_manual_build: false,
                experimental_enabled: false,
            }),
            Some("verified")
        );
        // Manual build (private or public) without batch reference -> manual
        assert_eq!(
            publication_mode(PublicationInputs {
                rom_is_public: false,
                static_status: "complete",
                compat_status: "unverified",
                has_batch_reference: false,
                is_manual_build: true,
                experimental_enabled: false,
            }),
            Some("manual")
        );
        // Manual build with failed accepted validation (compat_status = blocked) -> None
        assert_eq!(
            publication_mode(PublicationInputs {
                rom_is_public: true,
                static_status: "complete",
                compat_status: "blocked",
                has_batch_reference: false,
                is_manual_build: true,
                experimental_enabled: true,
            }),
            None
        );
        // Manual build referenced by import batch -> blocked when experimental disabled
        assert_eq!(
            publication_mode(PublicationInputs {
                rom_is_public: false,
                static_status: "complete",
                compat_status: "unverified",
                has_batch_reference: true,
                is_manual_build: true,
                experimental_enabled: false,
            }),
            None
        );
        // Batch-imported unverified build -> None unless experimental_enabled && rom_is_public
        assert_eq!(
            publication_mode(PublicationInputs {
                rom_is_public: true,
                static_status: "complete",
                compat_status: "unverified",
                has_batch_reference: true,
                is_manual_build: false,
                experimental_enabled: false,
            }),
            None
        );
        assert_eq!(
            publication_mode(PublicationInputs {
                rom_is_public: false,
                static_status: "complete",
                compat_status: "unverified",
                has_batch_reference: true,
                is_manual_build: false,
                experimental_enabled: true,
            }),
            None
        );
        assert_eq!(
            publication_mode(PublicationInputs {
                rom_is_public: true,
                static_status: "complete",
                compat_status: "unverified",
                has_batch_reference: true,
                is_manual_build: false,
                experimental_enabled: true,
            }),
            Some("experimental")
        );

        assert!(is_manual_build_details(Some(
            &serde_json::json!({"sourceKind": "manual"})
        )));
        assert!(!is_manual_build_details(Some(
            &serde_json::json!({"sourceKind": "batch"})
        )));
        assert!(!is_manual_build_details(None));

        assert!(can_publish_manual_rom("admin", false));
        assert!(can_publish_manual_rom("admin", true));
        assert!(!can_publish_manual_rom("user", false));
        assert!(can_publish_manual_rom("user", true));
    }

    #[test]
    fn enforces_regular_user_quota_and_exempts_admin() {
        // Admin is always exempt regardless of custom or default quota
        assert_eq!(effective_user_quota_bytes("admin", Some(1000), 1000), None);
        assert!(check_quota_allowance("admin", 900, Some(1000), 1000, 500).is_ok());

        // Regular user falls back to default quota when user_quota_bytes is None
        assert_eq!(effective_user_quota_bytes("user", None, 1000), Some(1000));
        assert!(check_quota_allowance("user", 600, None, 1000, 400).is_ok());
        assert_eq!(
            check_quota_allowance("user", 600, None, 1000, 401),
            Err(QuotaExceeded {
                limit_bytes: 1000,
                used_bytes: 600,
                incoming_bytes: 401,
            })
        );

        // User custom quota override supersedes default quota (higher or lower)
        assert_eq!(
            effective_user_quota_bytes("user", Some(2500), 1000),
            Some(2500)
        );
        assert!(check_quota_allowance("user", 1800, Some(2500), 1000, 700).is_ok());
        assert_eq!(
            check_quota_allowance("user", 1800, Some(2000), 5000, 201),
            Err(QuotaExceeded {
                limit_bytes: 2000,
                used_bytes: 1800,
                incoming_bytes: 201,
            })
        );

        // Explicit 0 user quota override or 0 default quota = unlimited
        assert_eq!(effective_user_quota_bytes("user", Some(0), 1000), None);
        assert!(check_quota_allowance("user", 50_000, Some(0), 1000, 50_000).is_ok());
        assert_eq!(effective_user_quota_bytes("user", None, 0), None);
        assert!(check_quota_allowance("user", 50_000, None, 0, 50_000).is_ok());

        // Overflow safety via saturating_add
        assert!(
            check_quota_allowance("user", i64::MAX - 10, Some(i64::MAX - 5), 1000, 100).is_err()
        );
    }

    #[test]
    fn generates_unambiguous_room_codes_and_tokens() {
        let code = generate_room_code();
        assert_eq!(code.len(), 6);
        assert!(
            !code
                .chars()
                .any(|c| matches!(c, '0' | 'O' | '1' | 'I' | 'L'))
        );
        assert_eq!(generate_session_token().len(), 43);
        assert_eq!(generate_peer_id().len(), 8);
    }
}
