use std::collections::HashMap;
use std::path::PathBuf;

use http::{HeaderMap, header};
use pa_core::turn::TurnConfig;
use serde::{Deserialize, Serialize};
use url::Url;

pub const DEFAULT_HOST: &str = "0.0.0.0";
pub const DEFAULT_PORT: u16 = 3000;
pub const DEFAULT_DATABASE_URL: &str = "postgres://postgres@127.0.0.1:5432/pixel_arcade";
pub const DEFAULT_DB_MAX_CONNECTIONS: u32 = 32;
pub const DEFAULT_CORES_DIR: &str = "data/cores";
pub const DEFAULT_BIOS_DIR: &str = "data/bios";
pub const DEFAULT_SAVES_DIR: &str = "data/saves";
pub const DEFAULT_ASSET_ROOT: &str = "data/library-assets";
pub const DEFAULT_WEB_DIST_DIR: &str = "web/dist";
pub const DEFAULT_ADMIN_USERNAME: &str = "admin";
pub const DEFAULT_TRUSTED_PROXY_HOPS: usize = 1;
pub const DEFAULT_RATE_LIMIT_AUTH_PER_MIN: u32 = 30;
pub const DEFAULT_RATE_LIMIT_UPLOAD_PER_MIN: u32 = 60;
pub const DEFAULT_RATE_LIMIT_DOWNLOAD_PER_MIN: u32 = 120;
pub const DEFAULT_RATE_LIMIT_SAVE_PER_MIN: u32 = 120;
pub const DEFAULT_REQUEST_TIMEOUT_SECS: u64 = 30;
pub const DEFAULT_MAX_UPLOAD_BYTES: u64 = 536_870_912; // 512 MiB
pub const DEFAULT_MAX_STATE_BYTES: u64 = 16_777_216; // 16 MiB
pub const DEFAULT_MAX_USER_SAVE_QUOTA_BYTES: i64 = 536_870_912; // 512 MiB
pub const DEFAULT_USER_QUOTA_BYTES: i64 = 2 * 1024 * 1024 * 1024; // 2 GiB (0 = unlimited)

pub const MIN_INITIAL_ADMIN_PASSWORD_CHARS: usize = 10;

const COMMON_WEAK_PASSWORDS: &[&str] = &[
    "admin123",
    "admin1234",
    "admin12345",
    "admin123456",
    "administrator",
    "password",
    "password1",
    "password12",
    "password123",
    "passw0rd123",
    "1234567890",
    "123456789",
    "12345678",
    "0987654321",
    "qwerty1234",
    "qwerty12345",
    "qwertyuiop",
    "letmein123",
    "welcome123",
    "changeme123",
    "root123456",
    "iloveyou123",
    "abc1234567",
    "pixelarcade",
    "pixel12345",
    "pixel123456",
    "0000000000",
    "1111111111",
    "1231231231",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum CookieSecureMode {
    #[default]
    Auto,
    Always,
    Never,
}

impl CookieSecureMode {
    pub fn parse_env_str(raw: Option<&str>) -> Result<Self, String> {
        match raw.map(str::trim).filter(|s| !s.is_empty()) {
            None => Ok(Self::Auto),
            Some(v) if v.eq_ignore_ascii_case("auto") => Ok(Self::Auto),
            Some(v) if v.eq_ignore_ascii_case("true") || v == "1" => Ok(Self::Always),
            Some(v) if v.eq_ignore_ascii_case("false") || v == "0" => Ok(Self::Never),
            Some(v) => Err(format!(
                "invalid COOKIE_SECURE: '{v}' (expected auto, true, false, 1, or 0)"
            )),
        }
    }

    pub fn from_env_str(raw: Option<&str>) -> Self {
        Self::parse_env_str(raw).unwrap_or(Self::Auto)
    }
}

#[derive(Debug, Clone)]
pub struct ServerConfig {
    pub host: String,
    pub port: u16,
    pub database_url: String,
    pub db_max_connections: u32,
    pub cores_dir: PathBuf,
    pub bios_dir: PathBuf,
    pub saves_dir: PathBuf,
    pub asset_root: PathBuf,
    pub web_dist_dir: PathBuf,
    pub admin_username: String,
    pub admin_password: String,
    pub cookie_secure: CookieSecureMode,
    pub trust_proxy_headers: bool,
    pub trusted_proxy_hops: usize,
    pub public_origin: Option<String>,
    pub allowed_origins: Vec<String>,
    pub rate_limit_auth_per_min: u32,
    pub rate_limit_upload_per_min: u32,
    pub rate_limit_download_per_min: u32,
    pub rate_limit_save_per_min: u32,
    pub request_timeout_secs: u64,
    pub max_upload_bytes: u64,
    pub max_state_bytes: u64,
    pub max_user_save_quota_bytes: i64,
    pub default_user_quota_bytes: i64,
    pub registration_enabled_default: bool,
    pub experimental_unverified_enabled: bool,
    pub turn: Option<TurnConfig>,
}

impl Default for ServerConfig {
    fn default() -> Self {
        Self::from_map(&HashMap::new()).expect("default ServerConfig is always valid")
    }
}

impl ServerConfig {
    pub fn from_env() -> Result<Self, String> {
        let map: HashMap<String, String> = std::env::vars().collect();
        Self::from_map(&map)
    }

    pub fn from_map(map: &HashMap<String, String>) -> Result<Self, String> {
        let host = get_non_empty(map, "HOST").unwrap_or_else(|| DEFAULT_HOST.to_string());

        let port = match get_trimmed(map, "PORT") {
            None => DEFAULT_PORT,
            Some(v) => v
                .parse::<u16>()
                .map_err(|_| format!("invalid PORT: '{v}'"))?,
        };

        let database_url =
            get_non_empty(map, "DATABASE_URL").unwrap_or_else(|| DEFAULT_DATABASE_URL.to_string());

        let db_max_connections = match get_trimmed(map, "DB_MAX_CONNECTIONS") {
            None => DEFAULT_DB_MAX_CONNECTIONS,
            Some(v) => {
                let parsed: u32 = v
                    .parse()
                    .map_err(|_| format!("invalid DB_MAX_CONNECTIONS: '{v}'"))?;
                if parsed == 0 {
                    return Err("DB_MAX_CONNECTIONS must be greater than 0".to_string());
                }
                parsed
            }
        };

        let cores_dir = PathBuf::from(
            get_non_empty(map, "CORES_DIR").unwrap_or_else(|| DEFAULT_CORES_DIR.to_string()),
        );
        let bios_dir = PathBuf::from(
            get_non_empty(map, "BIOS_DIR").unwrap_or_else(|| DEFAULT_BIOS_DIR.to_string()),
        );
        let saves_dir = PathBuf::from(
            get_non_empty(map, "SAVES_DIR").unwrap_or_else(|| DEFAULT_SAVES_DIR.to_string()),
        );
        let asset_root = PathBuf::from(
            get_non_empty(map, "LIBRARY_ASSET_ROOT")
                .unwrap_or_else(|| DEFAULT_ASSET_ROOT.to_string()),
        );
        let web_dist_dir = PathBuf::from(
            get_non_empty(map, "WEB_DIST_DIR").unwrap_or_else(|| DEFAULT_WEB_DIST_DIR.to_string()),
        );

        let admin_username = get_non_empty(map, "ADMIN_USERNAME")
            .unwrap_or_else(|| DEFAULT_ADMIN_USERNAME.to_string());
        // Do not silently fall back to a weak default password; first-boot validation rejects
        // empty/weak passwords in main.rs when the users table is empty.
        let admin_password = map
            .get("ADMIN_PASSWORD")
            .filter(|v| !v.trim().is_empty())
            .cloned()
            .unwrap_or_default();

        let cookie_secure =
            CookieSecureMode::parse_env_str(map.get("COOKIE_SECURE").map(String::as_str))?;

        let trust_proxy_headers = parse_bool_strict(
            "TRUST_PROXY_HEADERS",
            map.get("TRUST_PROXY_HEADERS").map(String::as_str),
            false,
        )?;

        let trusted_proxy_hops = match get_trimmed(map, "TRUSTED_PROXY_HOPS") {
            None => DEFAULT_TRUSTED_PROXY_HOPS,
            Some(v) => {
                let parsed: usize = v
                    .parse()
                    .map_err(|_| format!("invalid TRUSTED_PROXY_HOPS: '{v}'"))?;
                if parsed == 0 {
                    return Err("TRUSTED_PROXY_HOPS must be greater than 0".to_string());
                }
                parsed
            }
        };

        let public_origin = match get_trimmed(map, "PUBLIC_ORIGIN") {
            Some(v) => Some(parse_origin("PUBLIC_ORIGIN", v)?),
            None => match get_trimmed(map, "PUBLIC_BASE_URL") {
                Some(v) => Some(parse_origin("PUBLIC_BASE_URL", v)?),
                None => None,
            },
        };

        let allowed_origins = match get_trimmed(map, "ALLOWED_ORIGINS") {
            None => Vec::new(),
            Some(raw) => {
                let mut list = Vec::new();
                for part in raw.split(',') {
                    let trimmed = part.trim();
                    if !trimmed.is_empty() {
                        list.push(parse_origin("ALLOWED_ORIGINS", trimmed)?);
                    }
                }
                list
            }
        };

        let rate_limit_auth_per_min = match get_trimmed(map, "RATE_LIMIT_AUTH_PER_MIN") {
            None => DEFAULT_RATE_LIMIT_AUTH_PER_MIN,
            Some(v) => v
                .parse::<u32>()
                .map_err(|_| format!("invalid RATE_LIMIT_AUTH_PER_MIN: '{v}'"))?,
        };

        let rate_limit_upload_per_min = match get_trimmed(map, "RATE_LIMIT_UPLOAD_PER_MIN") {
            None => DEFAULT_RATE_LIMIT_UPLOAD_PER_MIN,
            Some(v) => v
                .parse::<u32>()
                .map_err(|_| format!("invalid RATE_LIMIT_UPLOAD_PER_MIN: '{v}'"))?,
        };

        let rate_limit_download_per_min = match get_trimmed(map, "RATE_LIMIT_DOWNLOAD_PER_MIN") {
            None => DEFAULT_RATE_LIMIT_DOWNLOAD_PER_MIN,
            Some(v) => v
                .parse::<u32>()
                .map_err(|_| format!("invalid RATE_LIMIT_DOWNLOAD_PER_MIN: '{v}'"))?,
        };

        let rate_limit_save_per_min = match get_trimmed(map, "RATE_LIMIT_SAVE_PER_MIN") {
            None => DEFAULT_RATE_LIMIT_SAVE_PER_MIN,
            Some(v) => v
                .parse::<u32>()
                .map_err(|_| format!("invalid RATE_LIMIT_SAVE_PER_MIN: '{v}'"))?,
        };

        let request_timeout_secs = match get_trimmed(map, "REQUEST_TIMEOUT_SECS") {
            None => DEFAULT_REQUEST_TIMEOUT_SECS,
            Some(v) => v
                .parse::<u64>()
                .map_err(|_| format!("invalid REQUEST_TIMEOUT_SECS: '{v}'"))?,
        };

        let max_upload_bytes = match get_trimmed(map, "MAX_UPLOAD_BYTES") {
            None => DEFAULT_MAX_UPLOAD_BYTES,
            Some(v) => {
                let parsed: u64 = v
                    .parse()
                    .map_err(|_| format!("invalid MAX_UPLOAD_BYTES: '{v}'"))?;
                if parsed == 0 {
                    return Err("MAX_UPLOAD_BYTES must be greater than 0".to_string());
                }
                parsed
            }
        };

        let max_user_save_quota_bytes = match get_trimmed(map, "MAX_USER_SAVE_QUOTA_BYTES") {
            None => DEFAULT_MAX_USER_SAVE_QUOTA_BYTES,
            Some(v) => {
                let parsed: i64 = v
                    .parse()
                    .map_err(|_| format!("invalid MAX_USER_SAVE_QUOTA_BYTES: '{v}'"))?;
                if parsed < 0 {
                    return Err("MAX_USER_SAVE_QUOTA_BYTES must be >= 0".to_string());
                }
                parsed
            }
        };

        let max_state_bytes = match get_trimmed(map, "MAX_STATE_BYTES") {
            None => DEFAULT_MAX_STATE_BYTES,
            Some(v) => {
                let parsed: u64 = v
                    .parse()
                    .map_err(|_| format!("invalid MAX_STATE_BYTES: '{v}'"))?;
                if parsed == 0 {
                    return Err("MAX_STATE_BYTES must be greater than 0".to_string());
                }
                parsed
            }
        };

        let default_user_quota_bytes = match get_trimmed(map, "DEFAULT_USER_QUOTA_BYTES") {
            None => DEFAULT_USER_QUOTA_BYTES,
            Some(v) => {
                let parsed: i64 = v
                    .parse()
                    .map_err(|_| format!("invalid DEFAULT_USER_QUOTA_BYTES: '{v}'"))?;
                if parsed < 0 {
                    return Err("DEFAULT_USER_QUOTA_BYTES must be non-negative".to_string());
                }
                parsed
            }
        };

        let registration_enabled_default = parse_bool_strict(
            "REGISTRATION_ENABLED",
            map.get("REGISTRATION_ENABLED").map(String::as_str),
            true,
        )?;

        let experimental_unverified_enabled = parse_bool_strict(
            "ARCADE_EXPERIMENTAL_UNVERIFIED",
            map.get("ARCADE_EXPERIMENTAL_UNVERIFIED")
                .map(String::as_str),
            false,
        )?;

        let turn = TurnConfig::from_env_values(
            map.get("TURN_URLS").map(String::as_str),
            map.get("TURN_SHARED_SECRET").map(String::as_str),
            map.get("TURN_CREDENTIAL_TTL_SECONDS").map(String::as_str),
        )
        .map_err(|e| e.to_string())?;

        Ok(Self {
            host,
            port,
            database_url,
            db_max_connections,
            cores_dir,
            bios_dir,
            saves_dir,
            asset_root,
            web_dist_dir,
            admin_username,
            admin_password,
            cookie_secure,
            trust_proxy_headers,
            trusted_proxy_hops,
            public_origin,
            allowed_origins,
            rate_limit_auth_per_min,
            rate_limit_upload_per_min,
            rate_limit_download_per_min,
            rate_limit_save_per_min,
            request_timeout_secs,
            max_upload_bytes,
            max_state_bytes,
            max_user_save_quota_bytes,
            default_user_quota_bytes,
            registration_enabled_default,
            experimental_unverified_enabled,
            turn,
        })
    }

    pub fn bind_addr(&self) -> String {
        format!("{}:{}", self.host, self.port)
    }

    /// Resolves the canonical public origin for OG posters, canonical links, sitemaps, and QR codes.
    ///
    /// Order:
    /// 1. Configured `PUBLIC_ORIGIN` (already validated and normalized)
    /// 2. Strictly validated `Host` header (never `X-Forwarded-Host`)
    /// 3. Loopback fallback `http://127.0.0.1:{port}`
    pub fn public_origin(&self, headers: &HeaderMap) -> String {
        if let Some(origin) = &self.public_origin {
            return origin.clone();
        }

        let host_header = headers
            .get(header::HOST)
            .and_then(|v| v.to_str().ok())
            .map(str::trim)
            .filter(|h| is_valid_host_authority(h));

        if let Some(host) = host_header {
            let scheme = if self.cookie_secure == CookieSecureMode::Always {
                "https"
            } else if self.trust_proxy_headers {
                extract_forwarded_proto(headers, self.trusted_proxy_hops).unwrap_or("http")
            } else {
                "http"
            };
            return format!("{scheme}://{host}");
        }

        format!("http://127.0.0.1:{}", self.port)
    }

    /// Checks whether an HTTP `Origin` header is allowed against `PUBLIC_ORIGIN`,
    /// `ALLOWED_ORIGINS`, or the validated request `Host` header.
    ///
    /// When `PUBLIC_ORIGIN` is configured, scheme/host/port must match it (or an explicit
    /// `ALLOWED_ORIGINS` entry) exactly; same-host origins with a mismatched scheme or port
    /// are rejected so protocol downgrade requests (e.g. `http://` vs `https://`) cannot
    /// bypass the check via the `Host` fallback.
    ///
    /// When `PUBLIC_ORIGIN` is NOT configured, the `Host` fallback deliberately does not
    /// enforce scheme equality: behind a TLS-terminating reverse proxy without `PUBLIC_ORIGIN`
    /// the server only observes plain HTTP locally, so forcing scheme equality there would
    /// break legitimate HTTPS browser requests.
    pub fn is_allowed_origin(&self, raw_origin: &str, host_header: Option<&str>) -> bool {
        let Ok(parsed_origin) = parse_origin("Origin", raw_origin.trim()) else {
            return false;
        };

        if let Some(public_origin) = &self.public_origin {
            if parsed_origin == *public_origin {
                return true;
            }
            if let (Ok(origin_url), Ok(public_url)) =
                (Url::parse(&parsed_origin), Url::parse(public_origin))
                && origin_url
                    .host_str()
                    .zip(public_url.host_str())
                    .is_some_and(|(a, b)| a.eq_ignore_ascii_case(b))
            {
                return self.allowed_origins.iter().any(|o| o == &parsed_origin);
            }
        }

        if self.allowed_origins.iter().any(|o| o == &parsed_origin) {
            return true;
        }

        if let Some(host) = host_header
            .map(str::trim)
            .filter(|h| is_valid_host_authority(h))
            && let Ok(origin_url) = Url::parse(&parsed_origin)
            && origin_matches_host(&origin_url, host)
        {
            return true;
        }

        false
    }
}

/// Validates initial administrator password strength before bootstrapping an empty `users` table.
pub fn validate_initial_admin_password(password: &str) -> Result<(), String> {
    if password.trim().is_empty() {
        return Err(
            "首次启动建库必须设置 ADMIN_PASSWORD 环境变量（至少 10 位强密码，不能留空）"
                .to_string(),
        );
    }
    if password.chars().count() < MIN_INITIAL_ADMIN_PASSWORD_CHARS {
        return Err(format!(
            "首次启动建库失败：ADMIN_PASSWORD 长度不足 {MIN_INITIAL_ADMIN_PASSWORD_CHARS} 位，请改用更长的强密码"
        ));
    }
    let lower = password.trim().to_ascii_lowercase();
    if COMMON_WEAK_PASSWORDS.contains(&lower.as_str()) {
        return Err(
            "首次启动建库失败：ADMIN_PASSWORD 属于常见弱口令，请更换为高强度密码".to_string(),
        );
    }
    let mut chars = password.chars();
    if let Some(first) = chars.next()
        && chars.all(|c| c == first)
    {
        return Err(
            "首次启动建库失败：ADMIN_PASSWORD 不能全部由相同字符组成，请更换为高强度密码"
                .to_string(),
        );
    }
    Ok(())
}

/// Strictly validates and normalizes an HTTP(S) origin (`scheme://host[:port]`, no path/query/fragment/userinfo).
pub fn parse_origin(field: &str, raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.chars().any(char::is_control) {
        return Err(format!("invalid {field}: '{raw}'"));
    }
    let without_trailing_slash = trimmed.trim_end_matches('/');
    let url =
        Url::parse(without_trailing_slash).map_err(|_| format!("invalid {field}: '{raw}'"))?;
    let scheme = url.scheme();
    if scheme != "http" && scheme != "https" {
        return Err(format!(
            "invalid {field}: '{raw}' (only http and https schemes are allowed)"
        ));
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err(format!(
            "invalid {field}: '{raw}' (userinfo is not allowed)"
        ));
    }
    if url.query().is_some() || url.fragment().is_some() {
        return Err(format!(
            "invalid {field}: '{raw}' (query and fragment are not allowed)"
        ));
    }
    if url.path() != "/" && !url.path().is_empty() {
        return Err(format!("invalid {field}: '{raw}' (path is not allowed)"));
    }
    let Some(host) = url.host_str() else {
        return Err(format!("invalid {field}: '{raw}' (missing host)"));
    };
    if !is_valid_host_authority(host) {
        return Err(format!("invalid {field}: '{raw}' (invalid host)"));
    }
    let origin = url.origin();
    if !origin.is_tuple() {
        return Err(format!("invalid {field}: '{raw}'"));
    }
    Ok(origin.ascii_serialization())
}

/// Validates an HTTP `Host` header authority (`hostname[:port]` or `[ipv6][:port]`).
pub fn is_valid_host_authority(host: &str) -> bool {
    if host.is_empty() || host.len() > 255 {
        return false;
    }
    if host
        .bytes()
        .any(|b| !(b.is_ascii_alphanumeric() || matches!(b, b'.' | b':' | b'-' | b'[' | b']')))
    {
        return false;
    }
    let Some((host_part, port_part)) = split_host_and_port(host) else {
        return false;
    };
    if host_part.is_empty() {
        return false;
    }
    if let Some(ipv6_inner) = host_part
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
    {
        if ipv6_inner.parse::<std::net::Ipv6Addr>().is_err() {
            return false;
        }
    } else {
        if host_part.contains(':') || host_part.starts_with('.') || host_part.ends_with('.') {
            return false;
        }
        let labels_ok = host_part.split('.').all(|label| {
            !label.is_empty()
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        });
        if !labels_ok {
            return false;
        }
    }
    if let Some(port) = port_part
        && port.parse::<u16>().ok().is_none_or(|p| p == 0)
    {
        return false;
    }
    // Validate via URL parser to reject malformed IPv6 brackets, leading dots, etc.
    Url::parse(&format!("http://{host}/"))
        .ok()
        .and_then(|u| u.host_str().map(|h| !h.is_empty()))
        .unwrap_or(false)
}

fn split_host_and_port(authority: &str) -> Option<(&str, Option<&str>)> {
    if let Some(rest) = authority.strip_prefix('[') {
        let close = rest.find(']')?;
        let host = &authority[..=close + 1];
        let after = &rest[close + 1..];
        if after.is_empty() {
            Some((host, None))
        } else if let Some(port) = after.strip_prefix(':') {
            Some((host, Some(port)))
        } else {
            None
        }
    } else if let Some((h, p)) = authority.rsplit_once(':') {
        if h.contains(':') {
            None
        } else {
            Some((h, Some(p)))
        }
    } else {
        Some((authority, None))
    }
}

fn origin_matches_host(origin_url: &Url, host_header: &str) -> bool {
    let Some(origin_host) = origin_url.host_str() else {
        return false;
    };
    let Some((header_host, header_port_str)) = split_host_and_port(host_header) else {
        return false;
    };
    if !origin_host.eq_ignore_ascii_case(header_host) {
        return false;
    }
    match header_port_str {
        Some(p) => {
            let Ok(header_port) = p.parse::<u16>() else {
                return false;
            };
            origin_url.port_or_known_default() == Some(header_port)
        }
        None => origin_url.port().is_none(),
    }
}

fn extract_forwarded_proto(headers: &HeaderMap, hops: usize) -> Option<&'static str> {
    let mut parts = Vec::new();
    for val in headers.get_all("x-forwarded-proto") {
        if let Ok(raw) = val.to_str() {
            for item in raw.split(',').map(str::trim).filter(|s| !s.is_empty()) {
                parts.push(item);
            }
        }
    }
    let idx = parts.len().checked_sub(hops.max(1))?;
    let selected = parts[idx];
    if selected.eq_ignore_ascii_case("https") {
        Some("https")
    } else if selected.eq_ignore_ascii_case("http") {
        Some("http")
    } else {
        None
    }
}

fn get_trimmed<'a>(map: &'a HashMap<String, String>, key: &str) -> Option<&'a str> {
    map.get(key).map(|v| v.trim()).filter(|v| !v.is_empty())
}

fn get_non_empty(map: &HashMap<String, String>, key: &str) -> Option<String> {
    get_trimmed(map, key).map(ToString::to_string)
}

fn parse_bool_strict(key: &str, raw: Option<&str>, default: bool) -> Result<bool, String> {
    match raw.map(str::trim).filter(|v| !v.is_empty()) {
        None => Ok(default),
        Some(v)
            if v.eq_ignore_ascii_case("true")
                || v == "1"
                || v.eq_ignore_ascii_case("yes")
                || v.eq_ignore_ascii_case("on") =>
        {
            Ok(true)
        }
        Some(v)
            if v.eq_ignore_ascii_case("false")
                || v == "0"
                || v.eq_ignore_ascii_case("no")
                || v.eq_ignore_ascii_case("off") =>
        {
            Ok(false)
        }
        Some(v) => Err(format!(
            "invalid {key}: '{v}' (expected true/false/1/0/yes/no/on/off)"
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use http::HeaderValue;

    #[test]
    fn defaults_match_security_contract() {
        let cfg = ServerConfig::from_map(&HashMap::new()).unwrap();
        assert_eq!(cfg.host, "0.0.0.0");
        assert_eq!(cfg.port, 3000);
        assert_eq!(
            cfg.database_url,
            "postgres://postgres@127.0.0.1:5432/pixel_arcade"
        );
        assert_eq!(cfg.db_max_connections, 32);
        assert_eq!(cfg.cores_dir, PathBuf::from("data/cores"));
        assert_eq!(cfg.bios_dir, PathBuf::from("data/bios"));
        assert_eq!(cfg.saves_dir, PathBuf::from("data/saves"));
        assert_eq!(cfg.asset_root, PathBuf::from("data/library-assets"));
        assert_eq!(cfg.web_dist_dir, PathBuf::from("web/dist"));
        assert_eq!(cfg.admin_username, "admin");
        assert_eq!(cfg.admin_password, "");
        assert_eq!(cfg.cookie_secure, CookieSecureMode::Auto);
        assert!(!cfg.trust_proxy_headers);
        assert_eq!(cfg.trusted_proxy_hops, 1);
        assert!(cfg.public_origin.is_none());
        assert!(cfg.allowed_origins.is_empty());
        assert_eq!(cfg.rate_limit_auth_per_min, 30);
        assert_eq!(cfg.rate_limit_upload_per_min, 60);
        assert_eq!(cfg.rate_limit_download_per_min, 120);
        assert_eq!(cfg.request_timeout_secs, 30);
        assert_eq!(cfg.max_upload_bytes, 536_870_912);
        assert_eq!(cfg.max_state_bytes, 16_777_216);
        assert_eq!(cfg.default_user_quota_bytes, 2 * 1024 * 1024 * 1024);
        assert!(cfg.registration_enabled_default);
        assert!(!cfg.experimental_unverified_enabled);
        assert!(cfg.turn.is_none());
        assert_eq!(cfg.bind_addr(), "0.0.0.0:3000");
    }

    #[test]
    fn parses_cookie_secure_modes_strictly() {
        assert_eq!(
            CookieSecureMode::parse_env_str(None).unwrap(),
            CookieSecureMode::Auto
        );
        assert_eq!(
            CookieSecureMode::parse_env_str(Some("auto")).unwrap(),
            CookieSecureMode::Auto
        );
        assert_eq!(
            CookieSecureMode::parse_env_str(Some("true")).unwrap(),
            CookieSecureMode::Always
        );
        assert_eq!(
            CookieSecureMode::parse_env_str(Some(" TRUE ")).unwrap(),
            CookieSecureMode::Always
        );
        assert_eq!(
            CookieSecureMode::parse_env_str(Some("1")).unwrap(),
            CookieSecureMode::Always
        );
        assert_eq!(
            CookieSecureMode::parse_env_str(Some("false")).unwrap(),
            CookieSecureMode::Never
        );
        assert_eq!(
            CookieSecureMode::parse_env_str(Some("0")).unwrap(),
            CookieSecureMode::Never
        );
        assert!(CookieSecureMode::parse_env_str(Some("maybe")).is_err());
    }

    #[test]
    fn parses_custom_overrides_and_origins() {
        let map = HashMap::from([
            ("HOST".into(), "127.0.0.1".into()),
            ("PORT".into(), "8080".into()),
            (
                "DATABASE_URL".into(),
                "postgres://arcade:pw@db:5432/arcade".into(),
            ),
            ("DB_MAX_CONNECTIONS".into(), "64".into()),
            ("ADMIN_USERNAME".into(), "root".into()),
            ("ADMIN_PASSWORD".into(), "Str0ng!Pass123".into()),
            ("COOKIE_SECURE".into(), "1".into()),
            ("TRUST_PROXY_HEADERS".into(), "true".into()),
            ("TRUSTED_PROXY_HOPS".into(), "2".into()),
            ("PUBLIC_ORIGIN".into(), "https://arcade.example.com/".into()),
            (
                "ALLOWED_ORIGINS".into(),
                "https://alt.example.com, http://127.0.0.1:5173/".into(),
            ),
            ("RATE_LIMIT_AUTH_PER_MIN".into(), "0".into()),
            ("RATE_LIMIT_UPLOAD_PER_MIN".into(), "120".into()),
            ("RATE_LIMIT_DOWNLOAD_PER_MIN".into(), "300".into()),
            ("REQUEST_TIMEOUT_SECS".into(), "45".into()),
            ("MAX_UPLOAD_BYTES".into(), "104857600".into()),
            ("MAX_STATE_BYTES".into(), "8388608".into()),
            ("DEFAULT_USER_QUOTA_BYTES".into(), "1073741824".into()),
            ("REGISTRATION_ENABLED".into(), "false".into()),
            ("ARCADE_EXPERIMENTAL_UNVERIFIED".into(), "true".into()),
            (
                "TURN_URLS".into(),
                "turn:turn.example.com:3478?transport=udp".into(),
            ),
            ("TURN_SHARED_SECRET".into(), "turn-secret".into()),
            ("TURN_CREDENTIAL_TTL_SECONDS".into(), "1800".into()),
        ]);

        let cfg = ServerConfig::from_map(&map).unwrap();
        assert_eq!(cfg.host, "127.0.0.1");
        assert_eq!(cfg.port, 8080);
        assert!(cfg.trust_proxy_headers);
        assert_eq!(cfg.trusted_proxy_hops, 2);
        assert_eq!(
            cfg.public_origin.as_deref(),
            Some("https://arcade.example.com")
        );
        assert_eq!(
            cfg.allowed_origins,
            vec!["https://alt.example.com", "http://127.0.0.1:5173"]
        );
        assert_eq!(cfg.rate_limit_auth_per_min, 0);
        assert_eq!(cfg.rate_limit_upload_per_min, 120);
        assert_eq!(cfg.rate_limit_download_per_min, 300);
        assert_eq!(cfg.request_timeout_secs, 45);
        assert!(!cfg.registration_enabled_default);
        assert!(cfg.experimental_unverified_enabled);
        assert!(cfg.turn.is_some());
    }

    #[test]
    fn rejects_invalid_numeric_boolean_and_origin_configs() {
        let invalid_cases = vec![
            ("PORT", "99999"),
            ("DB_MAX_CONNECTIONS", "0"),
            ("TRUST_PROXY_HEADERS", "maybe"),
            ("TRUSTED_PROXY_HOPS", "0"),
            ("TRUSTED_PROXY_HOPS", "abc"),
            ("COOKIE_SECURE", "invalid"),
            ("PUBLIC_ORIGIN", "ftp://arcade.example.com"),
            ("PUBLIC_ORIGIN", "https://arcade.example.com/subpath"),
            ("PUBLIC_ORIGIN", "https://user:pass@arcade.example.com"),
            ("ALLOWED_ORIGINS", "https://ok.example.com,not-an-origin"),
            ("MAX_UPLOAD_BYTES", "0"),
            ("MAX_UPLOAD_BYTES", "not-a-number"),
            ("MAX_STATE_BYTES", "0"),
            ("DEFAULT_USER_QUOTA_BYTES", "-50"),
            ("REGISTRATION_ENABLED", "maybe"),
            ("ARCADE_EXPERIMENTAL_UNVERIFIED", "yep"),
            ("RATE_LIMIT_DOWNLOAD_PER_MIN", "-1"),
            ("REQUEST_TIMEOUT_SECS", "abc"),
        ];

        for (k, v) in invalid_cases {
            let map = HashMap::from([(k.to_string(), v.to_string())]);
            assert!(
                ServerConfig::from_map(&map).is_err(),
                "expected {k}={v} to fail validation"
            );
        }

        let partial_turn = HashMap::from([("TURN_URLS".into(), "turn:example.com:3478".into())]);
        assert!(ServerConfig::from_map(&partial_turn).is_err());
    }

    #[test]
    fn validates_initial_admin_password_strength() {
        assert!(validate_initial_admin_password("").is_err());
        assert!(validate_initial_admin_password("   ").is_err());
        assert!(validate_initial_admin_password("short123").is_err());
        assert!(validate_initial_admin_password("admin123").is_err());
        assert!(validate_initial_admin_password("Admin12345").is_err());
        assert!(validate_initial_admin_password("password123").is_err());
        assert!(validate_initial_admin_password("1234567890").is_err());
        assert!(validate_initial_admin_password("aaaaaaaaaa").is_err());
        assert!(validate_initial_admin_password("Px!9kLm2@vR").is_ok());
    }

    #[test]
    fn public_origin_never_uses_x_forwarded_host() {
        let mut headers = HeaderMap::new();
        headers.insert(header::HOST, HeaderValue::from_static("play.example.com"));
        headers.insert("x-forwarded-host", HeaderValue::from_static("evil.example"));
        headers.insert("x-forwarded-proto", HeaderValue::from_static("https"));

        let mut cfg = ServerConfig {
            trust_proxy_headers: true,
            ..Default::default()
        };
        assert_eq!(cfg.public_origin(&headers), "https://play.example.com");

        cfg.trust_proxy_headers = false;
        assert_eq!(cfg.public_origin(&headers), "http://play.example.com");

        cfg.public_origin = Some("https://arcade.example.com".to_string());
        assert_eq!(cfg.public_origin(&headers), "https://arcade.example.com");

        // Invalid Host falls back to loopback
        let mut bad_cfg = ServerConfig::default();
        let mut bad_headers = HeaderMap::new();
        bad_headers.insert(header::HOST, HeaderValue::from_static("bad_host!name"));
        assert_eq!(bad_cfg.public_origin(&bad_headers), "http://127.0.0.1:3000");
        bad_cfg.port = 8088;
        assert_eq!(bad_cfg.public_origin(&bad_headers), "http://127.0.0.1:8088");
    }

    #[test]
    fn origin_matching_checks_host_public_and_allowed_origins() {
        let cfg = ServerConfig::from_map(&HashMap::from([
            ("PUBLIC_ORIGIN".into(), "https://arcade.example.com".into()),
            (
                "ALLOWED_ORIGINS".into(),
                "http://127.0.0.1:5173,https://mirror.example.com".into(),
            ),
        ]))
        .unwrap();

        assert!(cfg.is_allowed_origin("https://arcade.example.com", Some("127.0.0.1:3000")));
        assert!(cfg.is_allowed_origin("https://mirror.example.com", Some("127.0.0.1:3000")));
        assert!(cfg.is_allowed_origin("http://127.0.0.1:5173", None));
        assert!(cfg.is_allowed_origin("http://127.0.0.1:3000", Some("127.0.0.1:3000")));
        assert!(cfg.is_allowed_origin("https://local.example.com", Some("local.example.com")));
        assert!(!cfg.is_allowed_origin("https://evil.example", Some("arcade.example.com")));
        assert!(!cfg.is_allowed_origin("null", Some("127.0.0.1:3000")));
        assert!(!cfg.is_allowed_origin("http://127.0.0.1:9999", Some("127.0.0.1:3000")));
        assert!(!cfg.is_allowed_origin(
            "https://arcade.example.com:8443",
            Some("arcade.example.com")
        ));
        // When PUBLIC_ORIGIN is set, same-host scheme downgrade MUST be rejected.
        assert!(!cfg.is_allowed_origin("http://arcade.example.com", Some("arcade.example.com")));
        assert!(!cfg.is_allowed_origin("http://arcade.example.com", Some("127.0.0.1:3000")));
        assert!(!cfg.is_allowed_origin(
            "http://arcade.example.com:8080",
            Some("arcade.example.com:8080")
        ));

        let http_public_cfg = ServerConfig::from_map(&HashMap::from([(
            "PUBLIC_ORIGIN".into(),
            "http://127.0.0.1:3000".into(),
        )]))
        .unwrap();
        assert!(http_public_cfg.is_allowed_origin("http://127.0.0.1:3000", Some("127.0.0.1:3000")));
        assert!(
            !http_public_cfg.is_allowed_origin("https://127.0.0.1:3000", Some("127.0.0.1:3000"))
        );

        // When PUBLIC_ORIGIN is NOT configured, Host fallback keeps allowing both schemes
        // so TLS-terminating reverse proxies without PUBLIC_ORIGIN are not broken.
        let no_public_cfg = ServerConfig::default();
        assert!(
            no_public_cfg.is_allowed_origin("https://play.example.com", Some("play.example.com"))
        );
        assert!(
            no_public_cfg.is_allowed_origin("http://play.example.com", Some("play.example.com"))
        );
    }
}
