use std::net::IpAddr;

use http::{HeaderMap, header};
use percent_encoding::percent_decode_str;

use crate::config::CookieSecureMode;

pub const SESSION_COOKIE_NAME: &str = "session";
pub const SESSION_TTL_SECS: i64 = 30 * 24 * 60 * 60;

pub fn extract_session_cookie(headers: &HeaderMap) -> Option<String> {
    for header_val in headers.get_all(header::COOKIE) {
        let Ok(raw_header) = header_val.to_str() else {
            continue;
        };
        for part in raw_header.split(';') {
            let trimmed = part.trim();
            let Some((name, raw_value)) = trimmed.split_once('=') else {
                continue;
            };
            if name == SESSION_COOKIE_NAME
                && let Ok(decoded) = percent_decode_str(raw_value).decode_utf8()
                && !decoded.is_empty()
            {
                return Some(decoded.into_owned());
            }
        }
    }
    None
}

pub fn should_use_secure_cookie(
    headers: &HeaderMap,
    scheme_is_https: bool,
    mode: CookieSecureMode,
    trust_proxy: bool,
) -> bool {
    should_use_secure_cookie_with_hops(headers, scheme_is_https, mode, trust_proxy, 1)
}

pub fn should_use_secure_cookie_with_hops(
    headers: &HeaderMap,
    scheme_is_https: bool,
    mode: CookieSecureMode,
    trust_proxy: bool,
    trusted_proxy_hops: usize,
) -> bool {
    match mode {
        CookieSecureMode::Always => true,
        CookieSecureMode::Never => false,
        CookieSecureMode::Auto => {
            if trust_proxy {
                let mut hops = Vec::new();
                for header_val in headers.get_all("x-forwarded-proto") {
                    if let Ok(raw) = header_val.to_str() {
                        for part in raw.split(',').map(str::trim).filter(|s| !s.is_empty()) {
                            hops.push(part);
                        }
                    }
                }
                if let Some(idx) = hops.len().checked_sub(trusted_proxy_hops.max(1)) {
                    let selected = hops[idx];
                    if selected.eq_ignore_ascii_case("https") {
                        return true;
                    }
                    if selected.eq_ignore_ascii_case("http") {
                        return false;
                    }
                }
            }
            scheme_is_https
        }
    }
}

pub fn format_set_session_cookie(token: &str, max_age_secs: i64, secure: bool) -> String {
    let base = format!(
        "{SESSION_COOKIE_NAME}={token}; Path=/; HttpOnly; SameSite=Lax; Max-Age={max_age_secs}"
    );
    if secure {
        format!("{base}; Secure")
    } else {
        base
    }
}

pub fn format_clear_session_cookie(secure: bool) -> String {
    let base = format!("{SESSION_COOKIE_NAME}=; Path=/; HttpOnly; SameSite=Lax; Max-Age=0");
    if secure {
        format!("{base}; Secure")
    } else {
        base
    }
}

pub fn extract_client_ip(
    headers: &HeaderMap,
    peer_ip: Option<IpAddr>,
    trust_proxy: bool,
) -> String {
    extract_client_ip_with_hops(headers, peer_ip, trust_proxy, 1)
}

/// Extracts client IP using right-to-left `X-Forwarded-For` indexing at `TRUSTED_PROXY_HOPS`.
/// Only valid `IpAddr` values are accepted; invalid entries fall back to `peer_ip`.
pub fn extract_client_ip_with_hops(
    headers: &HeaderMap,
    peer_ip: Option<IpAddr>,
    trust_proxy: bool,
    trusted_proxy_hops: usize,
) -> String {
    if trust_proxy {
        let mut xff_parts = Vec::new();
        for header_val in headers.get_all("x-forwarded-for") {
            if let Ok(raw) = header_val.to_str() {
                for part in raw.split(',').map(str::trim).filter(|s| !s.is_empty()) {
                    xff_parts.push(part);
                }
            }
        }
        if !xff_parts.is_empty() {
            let hops = trusted_proxy_hops.max(1);
            if let Some(idx) = xff_parts.len().checked_sub(hops)
                && let Ok(ip) = xff_parts[idx].parse::<IpAddr>()
            {
                return ip.to_string();
            }
        } else if let Some(real_ip) = headers
            .get("x-real-ip")
            .and_then(|v| v.to_str().ok())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            && let Ok(ip) = real_ip.parse::<IpAddr>()
        {
            return ip.to_string();
        }
    }

    peer_ip
        .map(|ip| ip.to_string())
        .unwrap_or_else(|| "unknown".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use http::HeaderValue;
    use std::net::{Ipv4Addr, Ipv6Addr};

    #[test]
    fn extracts_and_url_decodes_session_cookie() {
        let mut headers = HeaderMap::new();
        assert_eq!(extract_session_cookie(&headers), None);

        headers.insert(
            header::COOKIE,
            HeaderValue::from_static("theme=dark; session=tok%2B123%3Dabc; lang=zh"),
        );
        assert_eq!(
            extract_session_cookie(&headers),
            Some("tok+123=abc".to_string())
        );
    }

    #[test]
    fn skips_empty_or_unrelated_cookies_and_supports_multiple_cookie_headers() {
        let mut headers = HeaderMap::new();
        headers.append(
            header::COOKIE,
            HeaderValue::from_static("other=1; session="),
        );
        assert_eq!(extract_session_cookie(&headers), None);

        headers.append(
            header::COOKIE,
            HeaderValue::from_static("session=valid_token_42"),
        );
        assert_eq!(
            extract_session_cookie(&headers),
            Some("valid_token_42".to_string())
        );
    }

    #[test]
    fn evaluates_adaptive_secure_cookie_policy_right_to_left() {
        let mut headers = HeaderMap::new();
        headers.insert("x-forwarded-proto", HeaderValue::from_static("https, http"));

        // Always / Never override headers and scheme
        assert!(should_use_secure_cookie(
            &headers,
            false,
            CookieSecureMode::Always,
            false
        ));
        assert!(!should_use_secure_cookie(
            &headers,
            true,
            CookieSecureMode::Never,
            true
        ));

        // Auto + trust_proxy=true with hops=1 takes rightmost (proxy-appended) hop -> http -> false
        assert!(!should_use_secure_cookie(
            &headers,
            true,
            CookieSecureMode::Auto,
            true
        ));
        // With hops=2 takes second from right -> https -> true
        assert!(should_use_secure_cookie_with_hops(
            &headers,
            false,
            CookieSecureMode::Auto,
            true,
            2
        ));

        // Auto + trust_proxy=false ignores x-forwarded-proto and uses scheme_is_https
        assert!(!should_use_secure_cookie(
            &headers,
            false,
            CookieSecureMode::Auto,
            false
        ));
        assert!(should_use_secure_cookie(
            &headers,
            true,
            CookieSecureMode::Auto,
            false
        ));

        // Client spoofing http followed by proxy appending https -> rightmost is https -> true
        let mut appended_https = HeaderMap::new();
        appended_https.insert("x-forwarded-proto", HeaderValue::from_static("http, https"));
        assert!(should_use_secure_cookie(
            &appended_https,
            false,
            CookieSecureMode::Auto,
            true
        ));

        // Missing x-forwarded-proto falls back to scheme_is_https
        let empty_headers = HeaderMap::new();
        assert!(should_use_secure_cookie(
            &empty_headers,
            true,
            CookieSecureMode::Auto,
            true
        ));
        assert!(!should_use_secure_cookie(
            &empty_headers,
            false,
            CookieSecureMode::Auto,
            true
        ));
    }

    #[test]
    fn formats_set_and_clear_session_cookies() {
        assert_eq!(
            format_set_session_cookie("abc123", SESSION_TTL_SECS, false),
            "session=abc123; Path=/; HttpOnly; SameSite=Lax; Max-Age=2592000"
        );
        assert_eq!(
            format_set_session_cookie("abc123", SESSION_TTL_SECS, true),
            "session=abc123; Path=/; HttpOnly; SameSite=Lax; Max-Age=2592000; Secure"
        );
        assert_eq!(
            format_clear_session_cookie(false),
            "session=; Path=/; HttpOnly; SameSite=Lax; Max-Age=0"
        );
        assert_eq!(
            format_clear_session_cookie(true),
            "session=; Path=/; HttpOnly; SameSite=Lax; Max-Age=0; Secure"
        );
    }

    #[test]
    fn extracts_client_ip_right_to_left_and_rejects_invalid_ips() {
        let peer = Some(IpAddr::V4(Ipv4Addr::new(10, 0, 0, 2)));
        let mut headers = HeaderMap::new();
        headers.insert(
            "x-forwarded-for",
            HeaderValue::from_static(" , 198.51.100.99, 203.0.113.42, 10.0.0.1"),
        );
        headers.insert("x-real-ip", HeaderValue::from_static("198.51.100.9"));

        // trust_proxy=false always uses peer IP
        assert_eq!(extract_client_ip(&headers, peer, false), "10.0.0.2");
        // hops=1 takes rightmost entry (proxy-appended)
        assert_eq!(
            extract_client_ip_with_hops(&headers, peer, true, 1),
            "10.0.0.1"
        );
        // hops=2 skips one downstream proxy hop
        assert_eq!(
            extract_client_ip_with_hops(&headers, peer, true, 2),
            "203.0.113.42"
        );
        // hops larger than chain length falls back to peer_ip
        assert_eq!(
            extract_client_ip_with_hops(&headers, peer, true, 5),
            "10.0.0.2"
        );

        // Non-IP garbage at target position falls back to peer_ip
        let mut garbage = HeaderMap::new();
        garbage.insert(
            "x-forwarded-for",
            HeaderValue::from_static("203.0.113.10, not-an-ip-at-all"),
        );
        assert_eq!(extract_client_ip(&garbage, peer, true), "10.0.0.2");

        // Fallback to valid x-real-ip when x-forwarded-for has no non-empty hop
        let mut real_only = HeaderMap::new();
        real_only.insert("x-forwarded-for", HeaderValue::from_static(" , "));
        real_only.insert("x-real-ip", HeaderValue::from_static(" 198.51.100.9 "));
        assert_eq!(extract_client_ip(&real_only, peer, true), "198.51.100.9");

        // Invalid x-real-ip falls back to peer_ip
        let mut bad_real = HeaderMap::new();
        bad_real.insert("x-real-ip", HeaderValue::from_static("spoofed-garbage"));
        assert_eq!(extract_client_ip(&bad_real, peer, true), "10.0.0.2");

        // Fallback to peer_ip (including IPv6) and then "unknown"
        let empty = HeaderMap::new();
        let v6_peer = Some(IpAddr::V6(Ipv6Addr::LOCALHOST));
        assert_eq!(extract_client_ip(&empty, v6_peer, true), "::1");
        assert_eq!(extract_client_ip(&empty, None, true), "unknown");
        assert_eq!(extract_client_ip(&headers, None, false), "unknown");
    }
}
