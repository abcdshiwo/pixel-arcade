use std::collections::HashMap;
use std::path::PathBuf;

use pa_core::turn::TurnConfig;
use serde::{Deserialize, Serialize};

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
pub const DEFAULT_ADMIN_PASSWORD: &str = "admin123";
pub const DEFAULT_RATE_LIMIT_AUTH_PER_MIN: u32 = 30;
pub const DEFAULT_RATE_LIMIT_UPLOAD_PER_MIN: u32 = 60;
pub const DEFAULT_RATE_LIMIT_SAVE_PER_MIN: u32 = 120;
pub const DEFAULT_MAX_UPLOAD_BYTES: u64 = 536_870_912; // 512 MiB
pub const DEFAULT_MAX_STATE_BYTES: u64 = 16_777_216; // 16 MiB
pub const DEFAULT_MAX_USER_SAVE_QUOTA_BYTES: i64 = 536_870_912; // 512 MiB
pub const DEFAULT_USER_QUOTA_BYTES: i64 = 0;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum CookieSecureMode {
    #[default]
    Auto,
    Always,
    Never,
}

impl CookieSecureMode {
    pub fn from_env_str(raw: Option<&str>) -> Self {
        match raw.map(str::trim) {
            Some(v) if v.eq_ignore_ascii_case("true") || v == "1" => Self::Always,
            Some(v) if v.eq_ignore_ascii_case("false") || v == "0" => Self::Never,
            _ => Self::Auto,
        }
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
    pub rate_limit_auth_per_min: u32,
    pub rate_limit_upload_per_min: u32,
    pub rate_limit_save_per_min: u32,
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
        let admin_password = map
            .get("ADMIN_PASSWORD")
            .filter(|v| !v.trim().is_empty())
            .cloned()
            .unwrap_or_else(|| DEFAULT_ADMIN_PASSWORD.to_string());

        let cookie_secure =
            CookieSecureMode::from_env_str(map.get("COOKIE_SECURE").map(String::as_str));

        let trust_proxy_headers =
            parse_bool_default_true(map.get("TRUST_PROXY_HEADERS").map(String::as_str));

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

        let rate_limit_save_per_min = match get_trimmed(map, "RATE_LIMIT_SAVE_PER_MIN") {
            None => DEFAULT_RATE_LIMIT_SAVE_PER_MIN,
            Some(v) => v
                .parse::<u32>()
                .map_err(|_| format!("invalid RATE_LIMIT_SAVE_PER_MIN: '{v}'"))?,
        };

        let max_upload_bytes = get_trimmed(map, "MAX_UPLOAD_BYTES")
            .and_then(|v| v.parse::<u64>().ok())
            .filter(|&v| v > 0)
            .unwrap_or(DEFAULT_MAX_UPLOAD_BYTES);

        let max_state_bytes = get_trimmed(map, "MAX_STATE_BYTES")
            .and_then(|v| v.parse::<u64>().ok())
            .filter(|&v| v > 0)
            .unwrap_or(DEFAULT_MAX_STATE_BYTES);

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

        let default_user_quota_bytes = get_trimmed(map, "DEFAULT_USER_QUOTA_BYTES")
            .and_then(|v| v.parse::<i64>().ok())
            .filter(|&v| v >= 0)
            .unwrap_or(DEFAULT_USER_QUOTA_BYTES);

        let registration_enabled_default =
            parse_bool_default_true(map.get("REGISTRATION_ENABLED").map(String::as_str));

        let experimental_unverified_enabled =
            get_trimmed(map, "ARCADE_EXPERIMENTAL_UNVERIFIED") == Some("1");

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
            rate_limit_auth_per_min,
            rate_limit_upload_per_min,
            rate_limit_save_per_min,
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
}

fn get_trimmed<'a>(map: &'a HashMap<String, String>, key: &str) -> Option<&'a str> {
    map.get(key).map(|v| v.trim()).filter(|v| !v.is_empty())
}

fn get_non_empty(map: &HashMap<String, String>, key: &str) -> Option<String> {
    get_trimmed(map, key).map(ToString::to_string)
}

fn parse_bool_default_true(raw: Option<&str>) -> bool {
    match raw.map(str::trim) {
        Some(v) if v.eq_ignore_ascii_case("false") || v == "0" => false,
        _ => true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_match_production_contract() {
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
        assert_eq!(cfg.admin_password, "admin123");
        assert_eq!(cfg.cookie_secure, CookieSecureMode::Auto);
        assert!(cfg.trust_proxy_headers);
        assert_eq!(cfg.rate_limit_auth_per_min, 30);
        assert_eq!(cfg.rate_limit_upload_per_min, 60);
        assert_eq!(cfg.max_upload_bytes, 536_870_912);
        assert_eq!(cfg.max_state_bytes, 16_777_216);
        assert_eq!(cfg.default_user_quota_bytes, 0);
        assert!(cfg.registration_enabled_default);
        assert!(!cfg.experimental_unverified_enabled);
        assert!(cfg.turn.is_none());
        assert_eq!(cfg.bind_addr(), "0.0.0.0:3000");
    }

    #[test]
    fn parses_cookie_secure_modes() {
        assert_eq!(CookieSecureMode::from_env_str(None), CookieSecureMode::Auto);
        assert_eq!(
            CookieSecureMode::from_env_str(Some("auto")),
            CookieSecureMode::Auto
        );
        assert_eq!(
            CookieSecureMode::from_env_str(Some("true")),
            CookieSecureMode::Always
        );
        assert_eq!(
            CookieSecureMode::from_env_str(Some(" TRUE ")),
            CookieSecureMode::Always
        );
        assert_eq!(
            CookieSecureMode::from_env_str(Some("1")),
            CookieSecureMode::Always
        );
        assert_eq!(
            CookieSecureMode::from_env_str(Some("false")),
            CookieSecureMode::Never
        );
        assert_eq!(
            CookieSecureMode::from_env_str(Some("FALSE")),
            CookieSecureMode::Never
        );
        assert_eq!(
            CookieSecureMode::from_env_str(Some("0")),
            CookieSecureMode::Never
        );
    }

    #[test]
    fn parses_custom_overrides_and_turn_config() {
        let map = HashMap::from([
            ("HOST".into(), "127.0.0.1".into()),
            ("PORT".into(), "8080".into()),
            (
                "DATABASE_URL".into(),
                "postgres://arcade:pw@db:5432/arcade".into(),
            ),
            ("DB_MAX_CONNECTIONS".into(), "64".into()),
            ("CORES_DIR".into(), "/srv/cores".into()),
            ("BIOS_DIR".into(), "/srv/bios".into()),
            ("SAVES_DIR".into(), "/srv/saves".into()),
            ("LIBRARY_ASSET_ROOT".into(), "/srv/assets".into()),
            ("WEB_DIST_DIR".into(), "/srv/web".into()),
            ("ADMIN_USERNAME".into(), "root".into()),
            ("ADMIN_PASSWORD".into(), "s3cret!".into()),
            ("COOKIE_SECURE".into(), "1".into()),
            ("TRUST_PROXY_HEADERS".into(), "false".into()),
            ("RATE_LIMIT_AUTH_PER_MIN".into(), "0".into()),
            ("RATE_LIMIT_UPLOAD_PER_MIN".into(), "120".into()),
            ("MAX_UPLOAD_BYTES".into(), "104857600".into()),
            ("MAX_STATE_BYTES".into(), "8388608".into()),
            ("DEFAULT_USER_QUOTA_BYTES".into(), "1073741824".into()),
            ("REGISTRATION_ENABLED".into(), "0".into()),
            ("ARCADE_EXPERIMENTAL_UNVERIFIED".into(), "1".into()),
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
        assert_eq!(cfg.database_url, "postgres://arcade:pw@db:5432/arcade");
        assert_eq!(cfg.db_max_connections, 64);
        assert_eq!(cfg.cores_dir, PathBuf::from("/srv/cores"));
        assert_eq!(cfg.bios_dir, PathBuf::from("/srv/bios"));
        assert_eq!(cfg.saves_dir, PathBuf::from("/srv/saves"));
        assert_eq!(cfg.asset_root, PathBuf::from("/srv/assets"));
        assert_eq!(cfg.web_dist_dir, PathBuf::from("/srv/web"));
        assert_eq!(cfg.admin_username, "root");
        assert_eq!(cfg.admin_password, "s3cret!");
        assert_eq!(cfg.cookie_secure, CookieSecureMode::Always);
        assert!(!cfg.trust_proxy_headers);
        assert_eq!(cfg.rate_limit_auth_per_min, 0);
        assert_eq!(cfg.rate_limit_upload_per_min, 120);
        assert_eq!(cfg.max_upload_bytes, 104_857_600);
        assert_eq!(cfg.max_state_bytes, 8_388_608);
        assert_eq!(cfg.default_user_quota_bytes, 1_073_741_824);
        assert!(!cfg.registration_enabled_default);
        assert!(cfg.experimental_unverified_enabled);
        let turn = cfg.turn.expect("turn configured");
        assert_eq!(turn.urls, vec!["turn:turn.example.com:3478?transport=udp"]);
        assert_eq!(turn.ttl_seconds, 1800);
    }

    #[test]
    fn max_upload_and_quota_fallback_on_zero_negative_or_invalid() {
        let zero_upload = HashMap::from([
            ("MAX_UPLOAD_BYTES".into(), "0".into()),
            ("DEFAULT_USER_QUOTA_BYTES".into(), "-50".into()),
            ("ARCADE_EXPERIMENTAL_UNVERIFIED".into(), "true".into()),
        ]);
        let cfg = ServerConfig::from_map(&zero_upload).unwrap();
        assert_eq!(cfg.max_upload_bytes, DEFAULT_MAX_UPLOAD_BYTES);
        assert_eq!(cfg.default_user_quota_bytes, 0);
        assert!(!cfg.experimental_unverified_enabled);

        let invalid_upload = HashMap::from([("MAX_UPLOAD_BYTES".into(), "not-a-number".into())]);
        let cfg2 = ServerConfig::from_map(&invalid_upload).unwrap();
        assert_eq!(cfg2.max_upload_bytes, DEFAULT_MAX_UPLOAD_BYTES);
    }

    #[test]
    fn rejects_invalid_port_db_connections_or_partial_turn() {
        let bad_port = HashMap::from([("PORT".into(), "99999".into())]);
        assert!(ServerConfig::from_map(&bad_port).is_err());

        let zero_db = HashMap::from([("DB_MAX_CONNECTIONS".into(), "0".into())]);
        assert!(ServerConfig::from_map(&zero_db).is_err());

        let partial_turn = HashMap::from([("TURN_URLS".into(), "turn:example.com:3478".into())]);
        assert!(ServerConfig::from_map(&partial_turn).is_err());
    }
}
