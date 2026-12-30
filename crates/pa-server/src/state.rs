use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::Arc;
use std::time::Duration;

use chrono::{DateTime, Utc};
use dashmap::DashMap;
use http::HeaderMap;
use moka::future::Cache;
use pa_netplay::RoomHub;
use pa_storage::{BlobStore, StorageError};
use sqlx::PgPool;

use crate::config::ServerConfig;
use crate::error::{AppError, AppResult};
use crate::rate_limit::KeyedRateLimiter;

#[derive(Debug, Clone)]
pub struct AuthenticatedUser {
    pub id: i64,
    pub username: String,
    pub role: String,
    pub quota_bytes: Option<i64>,
    pub used_bytes: i64,
}

#[derive(Debug, Clone)]
pub struct CachedSession {
    pub session_id: i64,
    pub user: AuthenticatedUser,
    pub expires_at: DateTime<Utc>,
}

#[derive(Clone)]
pub struct AppState {
    pub inner: Arc<AppStateInner>,
}

pub struct AppStateInner {
    pub config: ServerConfig,
    pub pool: PgPool,
    pub blob_store: Arc<dyn BlobStore>,
    pub room_hub: RoomHub,
    pub room_close_channels: DashMap<String, tokio::sync::broadcast::Sender<()>>,
    pub auth_limiter: KeyedRateLimiter,
    pub upload_limiter: KeyedRateLimiter,
    pub download_limiter: KeyedRateLimiter,
    pub session_cache: Cache<String, CachedSession>,
    pub dirty_sessions: DashMap<i64, DateTime<Utc>>,
    pub settings_cache: Cache<&'static str, HashMap<String, String>>,
    pub mutation_lock: tokio::sync::Mutex<()>,
}

impl AppState {
    pub fn new(config: ServerConfig, pool: PgPool, blob_store: Arc<dyn BlobStore>) -> Self {
        let auth_limiter = KeyedRateLimiter::new(config.rate_limit_auth_per_min);
        let upload_limiter = KeyedRateLimiter::new(config.rate_limit_upload_per_min);
        let download_limiter = KeyedRateLimiter::new(config.rate_limit_download_per_min);
        let session_cache = Cache::builder()
            .max_capacity(50_000)
            .time_to_live(Duration::from_secs(60))
            .build();
        let settings_cache = Cache::builder()
            .max_capacity(4)
            .time_to_live(Duration::from_secs(30))
            .build();

        Self {
            inner: Arc::new(AppStateInner {
                config,
                pool,
                blob_store,
                room_hub: RoomHub::new(),
                room_close_channels: DashMap::new(),
                auth_limiter,
                upload_limiter,
                download_limiter,
                session_cache,
                dirty_sessions: DashMap::new(),
                settings_cache,
                mutation_lock: tokio::sync::Mutex::new(()),
            }),
        }
    }

    pub fn config(&self) -> &ServerConfig {
        &self.inner.config
    }

    pub fn public_origin(&self, headers: &HeaderMap) -> String {
        self.inner.config.public_origin(headers)
    }

    pub fn client_ip(&self, headers: &HeaderMap, peer_ip: Option<IpAddr>) -> String {
        crate::cookie::extract_client_ip_with_hops(
            headers,
            peer_ip,
            self.inner.config.trust_proxy_headers,
            self.inner.config.trusted_proxy_hops,
        )
    }

    pub fn pool(&self) -> &PgPool {
        &self.inner.pool
    }

    pub fn blob_store(&self) -> &Arc<dyn BlobStore> {
        &self.inner.blob_store
    }

    pub fn room_hub(&self) -> &RoomHub {
        &self.inner.room_hub
    }

    pub fn subscribe_room_close(&self, code: &str) -> tokio::sync::broadcast::Receiver<()> {
        let key = code.to_ascii_uppercase();
        let entry = self
            .inner
            .room_close_channels
            .entry(key)
            .or_insert_with(|| {
                let (tx, _) = tokio::sync::broadcast::channel(4);
                tx
            });
        entry.subscribe()
    }

    pub fn notify_room_closed(&self, code: &str) {
        let key = code.to_ascii_uppercase();
        if let Some((_, tx)) = self.inner.room_close_channels.remove(&key) {
            let _ = tx.send(());
        }
    }

    pub fn prune_room_close_channel_if_idle(&self, code: &str) {
        let key = code.to_ascii_uppercase();
        self.inner
            .room_close_channels
            .remove_if(&key, |_, tx| tx.receiver_count() == 0);
    }

    pub fn default_settings_map(&self) -> HashMap<String, String> {
        let cfg = self.config();
        HashMap::from([
            ("siteTitle".into(), "像素游戏厅".into()),
            ("siteSubtitle".into(), "Pixel Arcade 在线怀旧游戏厅".into()),
            ("netplayEnabled".into(), "1".into()),
            ("guestPlayEnabled".into(), "0".into()),
            ("allowUserPublicUpload".into(), "0".into()),
            (
                "registrationEnabled".into(),
                if cfg.registration_enabled_default {
                    "1".into()
                } else {
                    "0".into()
                },
            ),
            (
                "defaultUserQuotaBytes".into(),
                cfg.default_user_quota_bytes.to_string(),
            ),
        ])
    }

    pub async fn get_all_settings(&self) -> AppResult<HashMap<String, String>> {
        if let Some(cached) = self.inner.settings_cache.get(&"all").await {
            return Ok(cached);
        }
        let rows: Vec<(String, String)> = sqlx::query_as("SELECT key, value FROM settings")
            .fetch_all(self.pool())
            .await
            .map_err(map_sqlx_error)?;
        let mut map = self.default_settings_map();
        for (k, v) in rows {
            map.insert(k, v);
        }
        self.inner.settings_cache.insert("all", map.clone()).await;
        Ok(map)
    }

    pub async fn get_setting(&self, key: &str) -> AppResult<String> {
        let all = self.get_all_settings().await?;
        Ok(all.get(key).cloned().unwrap_or_default())
    }

    pub async fn invalidate_settings_cache(&self) {
        self.inner.settings_cache.invalidate(&"all").await;
    }

    pub async fn effective_default_user_quota_bytes(&self) -> AppResult<i64> {
        let raw = self.get_setting("defaultUserQuotaBytes").await?;
        Ok(raw
            .trim()
            .parse::<i64>()
            .ok()
            .filter(|&v| v >= 0)
            .unwrap_or(self.config().default_user_quota_bytes))
    }
}

pub fn map_sqlx_error(err: sqlx::Error) -> AppError {
    AppError::Internal(format!("database error: {err}"))
}

impl From<StorageError> for AppError {
    fn from(err: StorageError) -> Self {
        match err {
            StorageError::PayloadTooLarge { max_bytes } => {
                let mb = (max_bytes as f64 / (1024.0 * 1024.0)).round().max(1.0) as u64;
                Self::PayloadTooLarge(format!("文件超过 {mb}MB"))
            }
            StorageError::NotFound(msg) => Self::NotFound(msg),
            StorageError::RangeNotSatisfiable { total_size } => {
                Self::RangeNotSatisfiable { total_size }
            }
            StorageError::HashMismatch { .. } => {
                Self::Conflict("文件哈希校验失败，请重新上传".into())
            }
            StorageError::Conflict(msg) => Self::Conflict(msg),
            StorageError::Validation(msg) => Self::BadRequest(msg),
            StorageError::Database(e) => map_sqlx_error(e),
            StorageError::Io(e) => Self::Internal(format!("storage I/O error: {e}")),
            StorageError::Http(e) => Self::Internal(format!("object storage HTTP error: {e}")),
            StorageError::Crypto(e) => Self::Internal(format!("crypto error: {e}")),
        }
    }
}
