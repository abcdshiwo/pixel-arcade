use std::net::Ipv6Addr;

use base64::{Engine as _, engine::general_purpose::STANDARD};
use hmac::{Hmac, Mac};
use regex::Regex;
use serde::{Deserialize, Serialize};
use sha1::Sha1;

use crate::CoreError;

type HmacSha1 = Hmac<Sha1>;

pub const DEFAULT_TURN_TTL_SECONDS: i64 = 3600;
pub const MIN_TURN_TTL_SECONDS: i64 = 300;
/// Maximum allowed Coturn credential lifetime (2 hours).
pub const MAX_TURN_TTL_SECONDS: i64 = 7200;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PublicIceServer {
    pub urls: Vec<String>,
    pub username: String,
    pub credential: String,
}

#[derive(Debug, Clone)]
pub struct TurnConfig {
    pub urls: Vec<String>,
    pub shared_secret: String,
    pub ttl_seconds: i64,
}

impl TurnConfig {
    pub fn from_env_values(
        turn_urls_raw: Option<&str>,
        turn_shared_secret_raw: Option<&str>,
        ttl_raw: Option<&str>,
    ) -> Result<Option<Self>, CoreError> {
        let urls_trimmed = turn_urls_raw.unwrap_or("").trim();
        let secret_trimmed = turn_shared_secret_raw.unwrap_or("").trim();

        if urls_trimmed.is_empty() && secret_trimmed.is_empty() {
            return Ok(None);
        }
        if urls_trimmed.is_empty() || secret_trimmed.is_empty() {
            return Err(CoreError::Validation(
                "TURN_URLS and TURN_SHARED_SECRET must be configured together".into(),
            ));
        }

        let re = Regex::new(
            r"^(turn|turns):(\[[0-9A-Fa-f:.]+\]|[A-Za-z0-9._~-]+)(?::([0-9]{1,5}))?(?:\?transport=(udp|tcp))?$",
        )
        .expect("static TURN regex valid");

        let mut urls = Vec::new();
        for item in urls_trimmed
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let caps = re
                .captures(item)
                .ok_or_else(|| CoreError::Validation(format!("invalid TURN URL: {item}")))?;
            let host = caps.get(2).unwrap().as_str();
            if host.starts_with('[') {
                let inner = &host[1..host.len() - 1];
                inner.parse::<Ipv6Addr>().map_err(|_| {
                    CoreError::Validation(format!("invalid TURN IPv6 host: {item}"))
                })?;
            }
            if let Some(port_match) = caps.get(3) {
                let port: u32 = port_match
                    .as_str()
                    .parse()
                    .map_err(|_| CoreError::Validation(format!("invalid TURN port: {item}")))?;
                if !(1..=65535).contains(&port) {
                    return Err(CoreError::Validation(format!(
                        "TURN port out of range: {item}"
                    )));
                }
            }
            urls.push(item.to_string());
        }
        if urls.is_empty() {
            return Err(CoreError::Validation("TURN_URLS contains no URLs".into()));
        }

        let ttl_trimmed = ttl_raw.unwrap_or("").trim();
        let ttl_seconds = if ttl_trimmed.is_empty() {
            DEFAULT_TURN_TTL_SECONDS
        } else {
            let parsed: i64 = ttl_trimmed.parse().map_err(|_| {
                CoreError::Validation("TURN_CREDENTIAL_TTL_SECONDS must be an integer".into())
            })?;
            parsed.clamp(MIN_TURN_TTL_SECONDS, MAX_TURN_TTL_SECONDS)
        };

        Ok(Some(Self {
            urls,
            shared_secret: secret_trimmed.to_string(),
            ttl_seconds,
        }))
    }

    pub fn issue_ice_servers(&self, subject: &str, now_unix_secs: i64) -> Vec<PublicIceServer> {
        let sanitized = sanitize_subject(subject);
        let expires_at = now_unix_secs + self.ttl_seconds;
        let username = format!("{expires_at}:{sanitized}");
        let mut mac =
            HmacSha1::new_from_slice(self.shared_secret.as_bytes()).expect("HMAC accepts any key");
        mac.update(username.as_bytes());
        let credential = STANDARD.encode(mac.finalize().into_bytes());
        vec![PublicIceServer {
            urls: self.urls.clone(),
            username,
            credential,
        }]
    }
}

pub fn sanitize_subject(subject: &str) -> String {
    let mut out = String::with_capacity(subject.len());
    let mut last_dash = false;
    for ch in subject.chars() {
        if ch.is_ascii_alphanumeric() || matches!(ch, '.' | '_' | '-') {
            out.push(ch);
            last_dash = false;
        } else if !last_dash {
            out.push('-');
            last_dash = true;
        }
    }
    let trimmed = out.trim_matches('-');
    let truncated = if trimmed.len() > 64 {
        &trimmed[..64]
    } else {
        trimmed
    };
    if truncated.is_empty() {
        "anonymous".to_string()
    } else {
        truncated.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_turn_urls_and_issues_coturn_hmac() {
        // Exact Node.js turn-credentials.test.js golden vector
        let golden = TurnConfig::from_env_values(
            Some(
                "turn:arcade.example.com:3478?transport=udp, turns:arcade.example.com:5349?transport=tcp",
            ),
            Some("server-only-shared-secret"),
            None,
        )
        .unwrap()
        .unwrap();
        assert_eq!(golden.ttl_seconds, 3600);
        assert_eq!(
            golden.urls,
            vec![
                "turn:arcade.example.com:3478?transport=udp",
                "turns:arcade.example.com:5349?transport=tcp",
            ]
        );
        assert_eq!(
            golden.issue_ice_servers("room user", 1_700_000_000),
            vec![PublicIceServer {
                urls: golden.urls.clone(),
                username: "1700003600:room-user".to_string(),
                credential: "1ScsIV5j2k1lGWZsjwbW4R98T0Q=".to_string(),
            }]
        );

        let cfg = TurnConfig::from_env_values(
            Some("turn:203.0.113.10:3478?transport=udp, turns:[2001:db8::1]:5349?transport=tcp"),
            Some("super-secret-key"),
            Some("120"), // clamps to 300
        )
        .unwrap()
        .unwrap();
        assert_eq!(cfg.ttl_seconds, 300);

        let max_clamped = TurnConfig::from_env_values(
            Some("turn:arcade.example.com:3478"),
            Some("super-secret-key"),
            Some("999999"), // clamps to 7200 (2 hours)
        )
        .unwrap()
        .unwrap();
        assert_eq!(max_clamped.ttl_seconds, MAX_TURN_TTL_SECONDS);
        assert_eq!(max_clamped.ttl_seconds, 7200);

        // Disabled when both absent/blank
        assert!(
            TurnConfig::from_env_values(None, None, None)
                .unwrap()
                .is_none()
        );
        assert!(
            TurnConfig::from_env_values(Some("  "), Some(""), None)
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn rejects_partial_or_malformed_turn_config() {
        assert!(TurnConfig::from_env_values(Some("turn:example.com"), None, None).is_err());
        assert!(TurnConfig::from_env_values(None, Some("secret"), None).is_err());
        assert!(TurnConfig::from_env_values(Some(", ,"), Some("secret"), None).is_err());
        assert!(
            TurnConfig::from_env_values(
                Some("turn:example.com:3478"),
                Some("secret"),
                Some("not-an-int")
            )
            .is_err()
        );

        let malformed_urls = [
            "stun:arcade.example.com:3478",
            "turn:arcade.example.com:3478,https://arcade.example.com",
            "turn:/",
            "turn:///foo",
            "turn:host/path",
            "turn:host:3478#fragment",
            "turn:user@host",
            "turn:host?foo=bar",
            "turn:host:3478?transport=sctp",
            "turn:host:3478?transport=udp&foo=bar",
            "turn::3478",
            "turn:host:not-a-port",
            "turn:host:0",
            "turn:host:65536",
            "turn:[::gggg]:3478",
        ];
        for bad in malformed_urls {
            assert!(
                TurnConfig::from_env_values(Some(bad), Some("sec"), None).is_err(),
                "expected malformed TURN URL {bad:?} to be rejected"
            );
        }

        // Subject sanitization parity with turn-credentials.js
        assert_eq!(sanitize_subject(""), "anonymous");
        assert_eq!(sanitize_subject("@@@"), "anonymous");
        assert_eq!(sanitize_subject("a- b"), "a--b");
        assert_eq!(sanitize_subject(&"x".repeat(90)).len(), 64);
    }
}
