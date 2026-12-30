use std::collections::{HashMap, HashSet};
use std::net::IpAddr;
use std::sync::Arc;
use std::sync::atomic::AtomicU64;
use std::time::Duration;

use chrono::{DateTime, Utc};
use dashmap::DashMap;
use http::HeaderMap;
use moka::future::Cache;
use pa_netplay::RoomHub;
use pa_storage::{BlobStore, StorageError};
use serde_json::Value;
use sqlx::{PgPool, Postgres, Transaction};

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
    pub save_limiter: KeyedRateLimiter,
    pub session_cache: Cache<String, CachedSession>,
    pub user_sessions: Arc<DashMap<i64, HashSet<String>>>,
    pub auth_epoch: AtomicU64,
    pub user_auth_epochs: DashMap<i64, u64>,
    pub dirty_sessions: DashMap<i64, DateTime<Utc>>,
    pub settings_cache: Cache<&'static str, HashMap<String, String>>,
    pub admin_stats_cache: Cache<&'static str, Value>,
}

impl AppState {
    pub fn new(config: ServerConfig, pool: PgPool, blob_store: Arc<dyn BlobStore>) -> Self {
        let auth_limiter = KeyedRateLimiter::new(config.rate_limit_auth_per_min);
        let upload_limiter = KeyedRateLimiter::new(config.rate_limit_upload_per_min);
        let download_limiter = KeyedRateLimiter::new(config.rate_limit_download_per_min);
        let save_limiter = KeyedRateLimiter::new(config.rate_limit_save_per_min);
        let user_sessions: Arc<DashMap<i64, HashSet<String>>> = Arc::new(DashMap::new());
        let user_sessions_for_eviction = user_sessions.clone();
        let session_cache = Cache::builder()
            .max_capacity(50_000)
            .time_to_live(Duration::from_secs(60))
            .eviction_listener(
                move |token_hash: Arc<String>, cached: CachedSession, cause| {
                    // Explicit invalidations and replacements are managed directly by auth.rs so a
                    // delayed eviction callback cannot drop a newly re-inserted session hash.
                    if matches!(
                        cause,
                        moka::notification::RemovalCause::Explicit
                            | moka::notification::RemovalCause::Replaced
                    ) {
                        return;
                    }
                    let uid = cached.user.id;
                    if let Some(mut entry) = user_sessions_for_eviction.get_mut(&uid) {
                        entry.remove(token_hash.as_str());
                        if entry.is_empty() {
                            drop(entry);
                            user_sessions_for_eviction.remove_if(&uid, |_, set| set.is_empty());
                        }
                    }
                },
            )
            .build();
        let settings_cache = Cache::builder()
            .max_capacity(4)
            .time_to_live(Duration::from_secs(30))
            .build();
        let admin_stats_cache = Cache::builder()
            .max_capacity(2)
            .time_to_live(Duration::from_secs(15))
            .build();

        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            handle.spawn(async {
                let _ = pa_storage::crypto::warm_dummy_password_hash().await;
            });
        }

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
                save_limiter,
                session_cache,
                user_sessions,
                auth_epoch: AtomicU64::new(0),
                user_auth_epochs: DashMap::new(),
                dirty_sessions: DashMap::new(),
                settings_cache,
                admin_stats_cache,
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
        self.room_hub().close_room(&key, "room-closed");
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

    /// Marks all currently open rooms hosted by `user_id` as closed in the provided transaction
    /// and returns their normalized room codes so callers can notify listeners after commit.
    pub async fn close_hosted_rooms_in_tx(
        &self,
        tx: &mut Transaction<'_, Postgres>,
        user_id: i64,
    ) -> AppResult<Vec<String>> {
        let rows: Vec<(String,)> = sqlx::query_as(
            r#"
            UPDATE rooms
            SET status = 0, closed_at = NOW(), updated_at = NOW()
            WHERE host_user_id = $1 AND status = 1 AND closed_at IS NULL
            RETURNING code
            "#,
        )
        .bind(user_id)
        .fetch_all(&mut **tx)
        .await
        .map_err(map_sqlx_error)?;
        Ok(rows.into_iter().map(|(code,)| code).collect())
    }

    /// Disconnects all live WebSocket connections belonging to `user_id` (both host and guest)
    /// and, when `close_hosted_rooms` is true, closes every room listed in `closed_room_codes`
    /// in `RoomHub` and notifies `room_close_channels`.
    pub fn kick_user_everywhere(
        &self,
        user_id: i64,
        close_hosted_rooms: bool,
        closed_room_codes: &[String],
    ) {
        let (code, reason) = if close_hosted_rooms {
            (pa_netplay::close_code::ACCOUNT_DISABLED, "account-disabled")
        } else {
            (pa_netplay::close_code::FORBIDDEN, "session-invalidated")
        };
        self.room_hub().disconnect_user(user_id, code, reason);
        if close_hosted_rooms {
            for room_code in closed_room_codes {
                self.notify_room_closed(room_code);
            }
        }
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
        let pool = self.pool().clone();
        let defaults = self.default_settings_map();
        self.inner
            .settings_cache
            .try_get_with("all", async move {
                let rows: Vec<(String, String)> = sqlx::query_as("SELECT key, value FROM settings")
                    .fetch_all(&pool)
                    .await
                    .map_err(map_sqlx_error)?;
                let mut map = defaults;
                for (k, v) in rows {
                    map.insert(k, v);
                }
                Ok::<_, AppError>(map)
            })
            .await
            .map_err(|err| (*err).clone())
    }

    pub async fn get_setting(&self, key: &str) -> AppResult<String> {
        let all = self.get_all_settings().await?;
        Ok(all.get(key).cloned().unwrap_or_default())
    }

    pub async fn invalidate_settings_cache(&self) {
        self.inner.settings_cache.invalidate(&"all").await;
    }

    pub async fn invalidate_admin_stats_cache(&self) {
        self.inner.admin_stats_cache.invalidate(&"stats").await;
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
            StorageError::NotFound(msg) => {
                tracing::warn!(error = %msg, "storage object not found");
                Self::NotFound("文件不存在".into())
            }
            StorageError::RangeNotSatisfiable { total_size } => {
                Self::RangeNotSatisfiable { total_size }
            }
            StorageError::HashMismatch { .. } => {
                Self::Conflict("文件哈希校验失败，请重新上传".into())
            }
            StorageError::Conflict(msg) => {
                tracing::warn!(error = %msg, "storage conflict");
                Self::Conflict("文件存储发生冲突，请稍后重试".into())
            }
            StorageError::Validation(msg) => {
                if msg.is_ascii() {
                    tracing::warn!(error = %msg, "storage validation error");
                    Self::BadRequest("请求参数不合法".into())
                } else {
                    Self::BadRequest(msg)
                }
            }
            StorageError::Database(e) => map_sqlx_error(e),
            StorageError::Io(e) => Self::Internal(format!("storage I/O error: {e}")),
            StorageError::Http(e) => Self::Internal(format!("object storage HTTP error: {e}")),
            StorageError::Crypto(e)
                if e.starts_with(pa_storage::crypto::HASH_OVERLOADED_PREFIX) =>
            {
                Self::ServiceUnavailable("认证服务繁忙，请稍后重试".into())
            }
            StorageError::Crypto(e) => Self::Internal(format!("crypto error: {e}")),
        }
    }
}
