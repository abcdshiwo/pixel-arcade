use std::sync::atomic::Ordering;
use std::time::Duration;

use chrono::{DateTime, Duration as ChronoDuration, Utc};
use http::HeaderMap;
use pa_core::policy::generate_session_token;
use sha2::{Digest, Sha256};

use crate::cookie::{SESSION_TTL_SECS, extract_session_cookie};
use crate::error::{AppError, AppResult};
use crate::state::{AppState, AuthenticatedUser, CachedSession, map_sqlx_error};

/// Computes the hex-encoded SHA-256 digest of a raw session token.
/// Only this digest is persisted in PostgreSQL `sessions.token` and stored in memory caches.
pub fn hash_session_token(token: &str) -> String {
    hex::encode(Sha256::digest(token.as_bytes()))
}

fn bump_user_auth_epoch(state: &AppState, user_id: i64) -> u64 {
    let next = state.inner.auth_epoch.fetch_add(1, Ordering::AcqRel) + 1;
    state.inner.user_auth_epochs.insert(user_id, next);
    next
}

fn user_invalidated_after(state: &AppState, user_id: i64, epoch_before: u64) -> bool {
    state
        .inner
        .user_auth_epochs
        .get(&user_id)
        .is_some_and(|e| *e > epoch_before)
}

fn track_user_session(state: &AppState, user_id: i64, token_hash: &str) {
    state
        .inner
        .user_sessions
        .entry(user_id)
        .or_default()
        .insert(token_hash.to_string());
}

fn untrack_user_session(state: &AppState, user_id: i64, token_hash: &str) {
    if let Some(mut entry) = state.inner.user_sessions.get_mut(&user_id) {
        entry.remove(token_hash);
        if entry.is_empty() {
            drop(entry);
            state
                .inner
                .user_sessions
                .remove_if(&user_id, |_, set| set.is_empty());
        }
    }
}

#[derive(Debug, Clone)]
enum SessionLookupError {
    NotFound,
    Raced,
    App(AppError),
}

#[derive(sqlx::FromRow)]
struct SessionLookupRow {
    session_id: i64,
    expires_at: DateTime<Utc>,
    user_id: i64,
    username: String,
    role: String,
    quota_bytes: Option<i64>,
    used_bytes: i64,
}

async fn fetch_session_row(
    state: &AppState,
    token_hash: &str,
    now: DateTime<Utc>,
) -> AppResult<Option<CachedSession>> {
    let row: Option<SessionLookupRow> = sqlx::query_as(
        r#"
        SELECT s.id AS session_id, s.expires_at, u.id AS user_id, u.username, u.role, u.quota_bytes, u.used_bytes
        FROM sessions s
        INNER JOIN users u ON u.id = s.user_id
        WHERE s.token = $1 AND s.expires_at > $2 AND u.status = 1
        LIMIT 1
        "#,
    )
    .bind(token_hash)
    .bind(now)
    .fetch_optional(state.pool())
    .await
    .map_err(map_sqlx_error)?;

    Ok(row.map(|r| CachedSession {
        session_id: r.session_id,
        user: AuthenticatedUser {
            id: r.user_id,
            username: r.username,
            role: r.role,
            quota_bytes: r.quota_bytes,
            used_bytes: r.used_bytes,
        },
        expires_at: r.expires_at,
    }))
}

pub async fn optional_user(
    state: &AppState,
    headers: &HeaderMap,
) -> AppResult<Option<AuthenticatedUser>> {
    resolve_session_user(state, headers, true).await
}

pub async fn optional_principal(
    state: &AppState,
    headers: &HeaderMap,
) -> AppResult<Option<AuthenticatedUser>> {
    resolve_session_user(state, headers, false).await
}

async fn resolve_session_user(
    state: &AppState,
    headers: &HeaderMap,
    touch_activity: bool,
) -> AppResult<Option<AuthenticatedUser>> {
    let Some(raw_token) = extract_session_cookie(headers) else {
        return Ok(None);
    };
    let token_hash = hash_session_token(&raw_token);
    let now = Utc::now();

    let state_for_fetch = state.clone();
    let hash_for_fetch = token_hash.clone();

    let result = state
        .inner
        .session_cache
        .try_get_with(token_hash.clone(), async move {
            let epoch_before = state_for_fetch.inner.auth_epoch.load(Ordering::Acquire);
            let cached = fetch_session_row(&state_for_fetch, &hash_for_fetch, now)
                .await
                .map_err(SessionLookupError::App)?
                .ok_or(SessionLookupError::NotFound)?;

            if user_invalidated_after(&state_for_fetch, cached.user.id, epoch_before) {
                return Err(SessionLookupError::Raced);
            }

            track_user_session(&state_for_fetch, cached.user.id, &hash_for_fetch);

            // Close the narrow window where invalidation ran between the epoch check above
            // and inserting into `user_sessions`.
            if user_invalidated_after(&state_for_fetch, cached.user.id, epoch_before) {
                untrack_user_session(&state_for_fetch, cached.user.id, &hash_for_fetch);
                return Err(SessionLookupError::Raced);
            }

            Ok::<_, SessionLookupError>(cached)
        })
        .await;

    let cached = match result {
        Ok(c) => c,
        Err(arc_err) => match arc_err.as_ref() {
            SessionLookupError::NotFound => return Ok(None),
            SessionLookupError::Raced => {
                // Re-read once directly without populating cache so a concurrent ban/demote
                // takes effect immediately instead of resurrecting stale privileges.
                let Some(fresh) = fetch_session_row(state, &token_hash, now).await? else {
                    return Ok(None);
                };
                if touch_activity {
                    state.inner.dirty_sessions.insert(fresh.session_id, now);
                }
                return Ok(Some(fresh.user));
            }
            SessionLookupError::App(err) => return Err(err.clone()),
        },
    };

    if cached.expires_at <= now {
        untrack_user_session(state, cached.user.id, &token_hash);
        state.inner.session_cache.invalidate(&token_hash).await;
        return Ok(None);
    }

    if touch_activity {
        state.inner.dirty_sessions.insert(cached.session_id, now);
    }

    Ok(Some(cached.user))
}

pub async fn require_user(state: &AppState, headers: &HeaderMap) -> AppResult<AuthenticatedUser> {
    optional_user(state, headers)
        .await?
        .ok_or_else(|| AppError::Unauthorized("unauthorized".into()))
}

pub async fn require_admin(state: &AppState, headers: &HeaderMap) -> AppResult<AuthenticatedUser> {
    let user = require_user(state, headers).await?;
    if user.role != "admin" {
        return Err(AppError::Forbidden("forbidden".into()));
    }
    Ok(user)
}

pub async fn create_session(
    state: &AppState,
    user: &AuthenticatedUser,
    ip: Option<&str>,
    user_agent: Option<&str>,
) -> AppResult<(String, DateTime<Utc>)> {
    let raw_token = generate_session_token();
    let token_hash = hash_session_token(&raw_token);
    let expires_at = Utc::now() + ChronoDuration::seconds(SESSION_TTL_SECS);
    let ua_truncated = user_agent.map(|s| s.chars().take(512).collect::<String>());
    let epoch_before = state.inner.auth_epoch.load(Ordering::Acquire);

    let (session_id,): (i64,) = sqlx::query_as(
        r#"
        INSERT INTO sessions (user_id, token, ip, user_agent, expires_at)
        VALUES ($1, $2, $3, $4, $5)
        RETURNING id
        "#,
    )
    .bind(user.id)
    .bind(&token_hash)
    .bind(ip)
    .bind(ua_truncated.as_deref())
    .bind(expires_at)
    .fetch_one(state.pool())
    .await
    .map_err(map_sqlx_error)?;

    if !user_invalidated_after(state, user.id, epoch_before) {
        track_user_session(state, user.id, &token_hash);
        state
            .inner
            .session_cache
            .insert(
                token_hash.clone(),
                CachedSession {
                    session_id,
                    user: user.clone(),
                    expires_at,
                },
            )
            .await;
        if user_invalidated_after(state, user.id, epoch_before) {
            untrack_user_session(state, user.id, &token_hash);
            state.inner.session_cache.invalidate(&token_hash).await;
            state.inner.session_cache.run_pending_tasks().await;
        }
    }

    Ok((raw_token, expires_at))
}

pub async fn destroy_session_by_headers(state: &AppState, headers: &HeaderMap) -> AppResult<()> {
    if let Some(raw_token) = extract_session_cookie(headers) {
        let token_hash = hash_session_token(&raw_token);
        let deleted: Vec<(i64, i64)> =
            sqlx::query_as("DELETE FROM sessions WHERE token = $1 RETURNING id, user_id")
                .bind(&token_hash)
                .fetch_all(state.pool())
                .await
                .map_err(map_sqlx_error)?;
        for (sid, uid) in deleted {
            state.inner.dirty_sessions.remove(&sid);
            untrack_user_session(state, uid, &token_hash);
        }
        state.inner.session_cache.invalidate(&token_hash).await;
        state.inner.session_cache.run_pending_tasks().await;
    }
    Ok(())
}

pub async fn invalidate_user_sessions(state: &AppState, user_id: i64) -> AppResult<()> {
    bump_user_auth_epoch(state, user_id);

    let rows: Vec<(i64, String)> =
        sqlx::query_as("DELETE FROM sessions WHERE user_id = $1 RETURNING id, token")
            .bind(user_id)
            .fetch_all(state.pool())
            .await
            .map_err(map_sqlx_error)?;

    for (sid, token_hash) in rows {
        state.inner.dirty_sessions.remove(&sid);
        state.inner.session_cache.invalidate(&token_hash).await;
    }
    if let Some((_, tracked)) = state.inner.user_sessions.remove(&user_id) {
        for token_hash in tracked {
            state.inner.session_cache.invalidate(&token_hash).await;
        }
    }
    state.inner.session_cache.run_pending_tasks().await;
    Ok(())
}

/// Invalidates cached session entries for a single user without affecting other users.
pub async fn invalidate_cached_user_state(state: &AppState, user_id: i64) {
    bump_user_auth_epoch(state, user_id);
    if let Some((_, tracked)) = state.inner.user_sessions.remove(&user_id) {
        for token_hash in tracked {
            state.inner.session_cache.invalidate(&token_hash).await;
        }
    }
    state.inner.session_cache.run_pending_tasks().await;
}

pub async fn flush_dirty_sessions(state: &AppState) -> AppResult<usize> {
    if state.inner.dirty_sessions.is_empty() {
        return Ok(0);
    }
    let snapshot: Vec<(i64, DateTime<Utc>)> = state
        .inner
        .dirty_sessions
        .iter()
        .map(|entry| (*entry.key(), *entry.value()))
        .collect();
    if snapshot.is_empty() {
        return Ok(0);
    }
    let ids: Vec<i64> = snapshot.iter().map(|(id, _)| *id).collect();
    // Update DB before clearing entries so transient failures never lose session activity updates.
    sqlx::query("UPDATE sessions SET last_activity_at = NOW() WHERE id = ANY($1)")
        .bind(&ids)
        .execute(state.pool())
        .await
        .map_err(map_sqlx_error)?;

    for (id, seen_ts) in snapshot {
        state
            .inner
            .dirty_sessions
            .remove_if(&id, |_, current_ts| *current_ts <= seen_ts);
    }
    Ok(ids.len())
}

pub async fn cleanup_expired_sessions(state: &AppState) -> AppResult<u64> {
    let res = sqlx::query("DELETE FROM sessions WHERE expires_at <= NOW()")
        .execute(state.pool())
        .await
        .map_err(map_sqlx_error)?;
    Ok(res.rows_affected())
}

pub fn spawn_maintenance_tasks(state: AppState) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut ticker = tokio::time::interval(Duration::from_secs(300));
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut gc_ticker = tokio::time::interval(Duration::from_secs(3600));
        gc_ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            tokio::select! {
                _ = ticker.tick() => {
                    if let Err(err) = flush_dirty_sessions(&state).await {
                        tracing::warn!(error = %err, "failed to flush dirty session timestamps");
                    }
                    if let Err(err) = cleanup_expired_sessions(&state).await {
                        tracing::warn!(error = %err, "failed to cleanup expired sessions");
                    }
                    state
                        .inner
                        .auth_limiter
                        .prune_idle(Duration::from_secs(600));
                    state
                        .inner
                        .upload_limiter
                        .prune_idle(Duration::from_secs(600));
                    state
                        .inner
                        .download_limiter
                        .prune_idle(Duration::from_secs(600));
                    state
                        .inner
                        .save_limiter
                        .prune_idle(Duration::from_secs(600));
                }
                _ = gc_ticker.tick() => {
                    match pa_storage::run_gc(
                        state.pool(),
                        state.blob_store().as_ref(),
                        &pa_storage::GcOptions::default(),
                    ).await {
                        Ok(report) => {
                            if report.deleted_db_assets > 0
                                || report.deleted_orphan_cas_files > 0
                                || report.deleted_temp_files > 0
                                || !report.errors.is_empty()
                            {
                                tracing::info!(?report, "scheduled asset GC completed");
                            }
                        }
                        Err(err) => {
                            tracing::warn!(error = %err, "scheduled asset GC failed");
                        }
                    }
                }
            }
        }
    })
}
