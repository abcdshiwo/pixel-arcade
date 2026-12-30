use std::time::Duration;

use chrono::{DateTime, Duration as ChronoDuration, Utc};
use http::HeaderMap;
use pa_core::policy::generate_session_token;

use crate::cookie::{SESSION_TTL_SECS, extract_session_cookie};
use crate::error::{AppError, AppResult};
use crate::state::{AppState, AuthenticatedUser, CachedSession, map_sqlx_error};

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
    let Some(token) = extract_session_cookie(headers) else {
        return Ok(None);
    };
    let now = Utc::now();

    if let Some(cached) = state.inner.session_cache.get(&token).await {
        if cached.expires_at > now {
            if touch_activity {
                state.inner.dirty_sessions.insert(cached.session_id, now);
            }
            return Ok(Some(cached.user));
        }
        state.inner.session_cache.invalidate(&token).await;
    }

    let row: Option<(i64, DateTime<Utc>, i64, String, String, Option<i64>, i64)> = sqlx::query_as(
        r#"
        SELECT s.id, s.expires_at, u.id, u.username, u.role, u.quota_bytes, u.used_bytes
        FROM sessions s
        INNER JOIN users u ON u.id = s.user_id
        WHERE s.token = $1 AND s.expires_at > $2 AND u.status = 1
        LIMIT 1
        "#,
    )
    .bind(&token)
    .bind(now)
    .fetch_optional(state.pool())
    .await
    .map_err(map_sqlx_error)?;

    let Some((session_id, expires_at, user_id, username, role, quota_bytes, used_bytes)) = row
    else {
        return Ok(None);
    };

    let user = AuthenticatedUser {
        id: user_id,
        username,
        role,
        quota_bytes,
        used_bytes,
    };

    state
        .inner
        .session_cache
        .insert(
            token,
            CachedSession {
                session_id,
                user: user.clone(),
                expires_at,
            },
        )
        .await;

    if touch_activity {
        state.inner.dirty_sessions.insert(session_id, now);
    }

    Ok(Some(user))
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
    let token = generate_session_token();
    let expires_at = Utc::now() + ChronoDuration::seconds(SESSION_TTL_SECS);
    let ua_truncated = user_agent.map(|s| s.chars().take(512).collect::<String>());

    let (session_id,): (i64,) = sqlx::query_as(
        r#"
        INSERT INTO sessions (user_id, token, ip, user_agent, expires_at)
        VALUES ($1, $2, $3, $4, $5)
        RETURNING id
        "#,
    )
    .bind(user.id)
    .bind(&token)
    .bind(ip)
    .bind(ua_truncated.as_deref())
    .bind(expires_at)
    .fetch_one(state.pool())
    .await
    .map_err(map_sqlx_error)?;

    state
        .inner
        .session_cache
        .insert(
            token.clone(),
            CachedSession {
                session_id,
                user: user.clone(),
                expires_at,
            },
        )
        .await;

    Ok((token, expires_at))
}

pub async fn destroy_session_by_headers(state: &AppState, headers: &HeaderMap) -> AppResult<()> {
    if let Some(token) = extract_session_cookie(headers) {
        let deleted: Vec<(i64,)> =
            sqlx::query_as("DELETE FROM sessions WHERE token = $1 RETURNING id")
                .bind(&token)
                .fetch_all(state.pool())
                .await
                .map_err(map_sqlx_error)?;
        for (sid,) in deleted {
            state.inner.dirty_sessions.remove(&sid);
        }
        state.inner.session_cache.invalidate(&token).await;
        state.inner.session_cache.run_pending_tasks().await;
    }
    Ok(())
}

pub async fn invalidate_user_sessions(state: &AppState, user_id: i64) -> AppResult<()> {
    let rows: Vec<(i64, String)> =
        sqlx::query_as("DELETE FROM sessions WHERE user_id = $1 RETURNING id, token")
            .bind(user_id)
            .fetch_all(state.pool())
            .await
            .map_err(map_sqlx_error)?;
    for (sid, token) in rows {
        state.inner.dirty_sessions.remove(&sid);
        state.inner.session_cache.invalidate(&token).await;
    }
    state.inner.session_cache.invalidate_all();
    state.inner.session_cache.run_pending_tasks().await;
    Ok(())
}

pub async fn invalidate_cached_user_state(state: &AppState) {
    state.inner.session_cache.invalidate_all();
}

pub async fn flush_dirty_sessions(state: &AppState) -> AppResult<usize> {
    if state.inner.dirty_sessions.is_empty() {
        return Ok(0);
    }
    let ids: Vec<i64> = state
        .inner
        .dirty_sessions
        .iter()
        .map(|entry| *entry.key())
        .collect();
    for id in &ids {
        state.inner.dirty_sessions.remove(id);
    }
    if ids.is_empty() {
        return Ok(0);
    }
    sqlx::query("UPDATE sessions SET last_activity_at = NOW() WHERE id = ANY($1)")
        .bind(&ids)
        .execute(state.pool())
        .await
        .map_err(map_sqlx_error)?;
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
                    let _ = flush_dirty_sessions(&state).await;
                    let _ = cleanup_expired_sessions(&state).await;
                    state
                        .inner
                        .auth_limiter
                        .prune_idle(Duration::from_secs(600));
                    state
                        .inner
                        .upload_limiter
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
