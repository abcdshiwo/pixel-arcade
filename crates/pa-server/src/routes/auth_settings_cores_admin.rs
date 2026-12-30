use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::path::Path as StdPath;

use axum::body::Bytes;
use axum::extract::{ConnectInfo, FromRequestParts, Path, Query, State};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, patch, post};
use axum::{Json, Router};
use chrono::{DateTime, Utc};
use http::request::Parts;
use http::{HeaderMap, HeaderValue, StatusCode, header};
use pa_core::policy::effective_user_quota_bytes;
use rand::Rng;
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::{Postgres, QueryBuilder};

use crate::auth;
use crate::blob_http::{ServeBlobOptions, serve_blob_asset};
use crate::cookie::{
    SESSION_TTL_SECS, extract_client_ip_with_hops, format_clear_session_cookie,
    format_set_session_cookie, should_use_secure_cookie_with_hops,
};
use crate::error::{AppError, AppResult};
use crate::query::{escape_ilike_pattern, parse_pagination_lenient};
use crate::state::{AppState, AuthenticatedUser, map_sqlx_error};

const WRITABLE_SETTINGS_KEYS: &[&str] = &[
    "siteTitle",
    "siteSubtitle",
    "netplayEnabled",
    "guestPlayEnabled",
    "allowUserPublicUpload",
    "registrationEnabled",
    "defaultUserQuotaBytes",
];

const BOOL_SETTINGS_KEYS: &[&str] = &[
    "netplayEnabled",
    "guestPlayEnabled",
    "allowUserPublicUpload",
    "registrationEnabled",
];

const RESERVED_USERNAMES: &[&str] = &[
    "admin",
    "administrator",
    "root",
    "system",
    "moderator",
    "official",
    "support",
];

const ONE_TIME_PW_ALPHABET: &[u8] = b"ABCDEFGHJKLMNPQRSTUVWXYZabcdefghijkmnopqrstuvwxyz23456789";
const ONE_TIME_PW_LEN: usize = 16;

#[derive(Debug, Clone, Copy)]
struct RequestMeta {
    peer_ip: Option<IpAddr>,
    scheme_is_https: bool,
}

impl<S: Send + Sync> FromRequestParts<S> for RequestMeta {
    type Rejection = std::convert::Infallible;

    async fn from_request_parts(parts: &mut Parts, _state: &S) -> Result<Self, Self::Rejection> {
        let peer_ip = parts
            .extensions
            .get::<ConnectInfo<SocketAddr>>()
            .map(|ci| ci.0.ip());
        let scheme_is_https = parts
            .uri
            .scheme_str()
            .is_some_and(|s| s.eq_ignore_ascii_case("https"));
        Ok(Self {
            peer_ip,
            scheme_is_https,
        })
    }
}

pub fn router() -> Router<AppState> {
    Router::new()
        // 1. Auth
        .route("/api/auth/register", post(register_handler))
        .route("/api/auth/login", post(login_handler))
        .route("/api/auth/logout", post(logout_handler))
        .route("/api/auth/me", get(me_handler))
        .route("/api/auth/password", post(change_password_handler))
        // 2. Settings
        .route("/api/settings", get(public_settings_handler))
        .route(
            "/api/admin/settings",
            get(admin_get_settings_handler).patch(admin_patch_settings_handler),
        )
        // 3. Cores & BIOS
        .route(
            "/api/cores/{fingerprint}/{sha}/{file}",
            get(serve_core_handler),
        )
        .route(
            "/api/bios/{fingerprint}/{sha}/{file}",
            get(serve_bios_handler),
        )
        // 4. Admin Stats, Users & Rooms (NOTE: /api/admin/roms belongs to roms_builds.rs)
        .route("/api/admin/stats", get(admin_stats_handler))
        .route("/api/admin/users", get(admin_list_users_handler))
        .route(
            "/api/admin/users/{id}",
            patch(admin_patch_user_handler).delete(admin_delete_user_handler),
        )
        .route(
            "/api/admin/users/{id}/reset-password",
            post(admin_reset_user_password_handler),
        )
        .route("/api/admin/rooms", get(admin_list_rooms_handler))
        .route("/api/admin/rooms/{code}", delete(admin_close_room_handler))
}

// ============================================================================
// Helpers
// ============================================================================

fn check_auth_rate_limit(
    state: &AppState,
    headers: &HeaderMap,
    peer_ip: Option<IpAddr>,
) -> AppResult<String> {
    let ip = extract_client_ip_with_hops(
        headers,
        peer_ip,
        state.config().trust_proxy_headers,
        state.config().trusted_proxy_hops,
    );
    if let Err(retry_after_secs) = state.inner.auth_limiter.check(&ip) {
        return Err(AppError::RateLimited { retry_after_secs });
    }
    Ok(ip)
}

fn is_valid_username(username: &str) -> bool {
    (3..=32).contains(&username.len())
        && username
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

fn is_reserved_username(username: &str) -> bool {
    let lower = username.to_ascii_lowercase();
    if RESERVED_USERNAMES.contains(&lower.as_str()) {
        return true;
    }
    lower.split(['_', '-']).any(|segment| {
        let stripped = segment.trim_end_matches(|c: char| c.is_ascii_digit());
        !stripped.is_empty() && RESERVED_USERNAMES.contains(&stripped)
    })
}

fn is_valid_password_len(password: &str, min_chars: usize, max_chars: usize) -> bool {
    if password.len() > max_chars.saturating_mul(4) {
        return false;
    }
    let char_count = password.chars().count();
    (min_chars..=max_chars).contains(&char_count)
}

fn is_valid_new_password(password: &str) -> bool {
    !password.trim().is_empty() && is_valid_password_len(password, 8, 128)
}

fn parse_register_credentials_body(body: &Bytes) -> AppResult<(String, String)> {
    let val: Value = serde_json::from_slice(body)
        .map_err(|_| AppError::BadRequest("用户名或密码格式不正确".into()))?;
    let Some(obj) = val.as_object() else {
        return Err(AppError::BadRequest("用户名或密码格式不正确".into()));
    };
    let Some(username) = obj.get("username").and_then(Value::as_str) else {
        return Err(AppError::BadRequest("用户名或密码格式不正确".into()));
    };
    let Some(password) = obj.get("password").and_then(Value::as_str) else {
        return Err(AppError::BadRequest("用户名或密码格式不正确".into()));
    };
    if !is_valid_username(username) {
        return Err(AppError::BadRequest(
            "用户名需为 3~32 位字母、数字、下划线或短横线".into(),
        ));
    }
    if !is_valid_new_password(password) {
        return Err(AppError::BadRequest(
            "密码至少需要 8 位，且不能全为空格".into(),
        ));
    }
    Ok((username.to_string(), password.to_string()))
}

fn parse_login_credentials_body(body: &Bytes) -> AppResult<(String, String)> {
    let val: Value = serde_json::from_slice(body)
        .map_err(|_| AppError::BadRequest("用户名或密码格式不正确".into()))?;
    let Some(obj) = val.as_object() else {
        return Err(AppError::BadRequest("用户名或密码格式不正确".into()));
    };
    let Some(username) = obj.get("username").and_then(Value::as_str) else {
        return Err(AppError::BadRequest("用户名或密码格式不正确".into()));
    };
    let Some(password) = obj.get("password").and_then(Value::as_str) else {
        return Err(AppError::BadRequest("用户名或密码格式不正确".into()));
    };
    if !is_valid_username(username) || !is_valid_password_len(password, 1, 128) {
        return Err(AppError::BadRequest("用户名或密码格式不正确".into()));
    }
    Ok((username.to_string(), password.to_string()))
}

fn parse_password_change_body(body: &Bytes) -> AppResult<(String, String)> {
    let val: Value = serde_json::from_slice(body)
        .map_err(|_| AppError::BadRequest("密码至少需要 8 位，且不能全为空格".into()))?;
    let Some(obj) = val.as_object() else {
        return Err(AppError::BadRequest(
            "密码至少需要 8 位，且不能全为空格".into(),
        ));
    };
    let Some(current_pw) = obj.get("currentPassword").and_then(Value::as_str) else {
        return Err(AppError::BadRequest(
            "密码至少需要 8 位，且不能全为空格".into(),
        ));
    };
    let Some(new_pw) = obj.get("newPassword").and_then(Value::as_str) else {
        return Err(AppError::BadRequest(
            "密码至少需要 8 位，且不能全为空格".into(),
        ));
    };
    if !is_valid_password_len(current_pw, 1, 128) || !is_valid_new_password(new_pw) {
        return Err(AppError::BadRequest(
            "密码至少需要 8 位，且不能全为空格".into(),
        ));
    }
    Ok((current_pw.to_string(), new_pw.to_string()))
}

fn generate_one_time_password() -> String {
    let mut rng = rand::thread_rng();
    (0..ONE_TIME_PW_LEN)
        .map(|_| {
            let idx = rng.gen_range(0..ONE_TIME_PW_ALPHABET.len());
            ONE_TIME_PW_ALPHABET[idx] as char
        })
        .collect()
}

fn is_unique_violation(err: &sqlx::Error) -> bool {
    err.as_database_error()
        .and_then(|db_err| db_err.code())
        .is_some_and(|code| code == "23505")
}

fn normalize_pagination(page: Option<i64>, limit: Option<i64>) -> (i64, i64, i64) {
    parse_pagination_lenient(page, limit)
}

fn json_response_with_cookie(payload: Value, cookie_header: &str) -> AppResult<Response> {
    let mut resp = (StatusCode::OK, Json(payload)).into_response();
    let hv = HeaderValue::from_str(cookie_header)
        .map_err(|e| AppError::Internal(format!("invalid Set-Cookie header value: {e}")))?;
    resp.headers_mut().insert(header::SET_COOKIE, hv);
    Ok(resp)
}

fn invalid_setting_response(field: &str, message: impl Into<String>) -> Response {
    (
        StatusCode::BAD_REQUEST,
        Json(json!({
            "error": message.into(),
            "code": "invalid_setting",
            "field": field,
        })),
    )
        .into_response()
}

fn format_iso8601(dt: DateTime<Utc>) -> String {
    dt.to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

fn serialize_effective_quota_json(
    role: &str,
    user_quota_bytes: Option<i64>,
    default_quota: i64,
) -> Value {
    if role == "admin" {
        return Value::Null;
    }
    if user_quota_bytes == Some(0) {
        return json!(0);
    }
    json!(effective_user_quota_bytes(
        role,
        user_quota_bytes,
        default_quota
    ))
}

/// Ensures at least one active administrator remains after disabling or demoting `target_id`.
/// Must be called inside the mutation transaction while holding row locks on active admins.
async fn ensure_not_last_active_admin(
    tx: &mut sqlx::Transaction<'_, Postgres>,
    target_id: i64,
    will_remove_admin_access: bool,
) -> AppResult<()> {
    if !will_remove_admin_access {
        return Ok(());
    }
    let active_admins: Vec<(i64,)> =
        sqlx::query_as("SELECT id FROM users WHERE role = 'admin' AND status = 1 FOR UPDATE")
            .fetch_all(&mut **tx)
            .await
            .map_err(map_sqlx_error)?;

    let target_is_active_admin = active_admins.iter().any(|(id,)| *id == target_id);
    if target_is_active_admin && active_admins.len() <= 1 {
        return Err(AppError::BadRequest(
            "不能禁用、删除或降级最后一个管理员".into(),
        ));
    }
    Ok(())
}

// ============================================================================
// 1. Auth Routes (`/api/auth/*`)
// ============================================================================

async fn register_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: RequestMeta,
    body: Bytes,
) -> AppResult<Response> {
    let ip = check_auth_rate_limit(&state, &headers, meta.peer_ip)?;

    let reg_setting = state.get_setting("registrationEnabled").await?;
    let reg_trimmed = reg_setting.trim();
    if reg_trimmed == "0" || reg_trimmed.eq_ignore_ascii_case("false") {
        return Err(AppError::Forbidden("当前站点已关闭公开注册".into()));
    }

    let (username, password) = parse_register_credentials_body(&body)?;

    if is_reserved_username(&username) {
        return Err(AppError::BadRequest("该用户名被系统保留，请换一个".into()));
    }

    // Check across all statuses case-insensitively to avoid leaking whether a username is banned.
    let existing: Option<(i64,)> =
        sqlx::query_as("SELECT id FROM users WHERE LOWER(username) = LOWER($1) LIMIT 1")
            .bind(&username)
            .fetch_optional(state.pool())
            .await
            .map_err(map_sqlx_error)?;
    if existing.is_some() {
        return Err(AppError::Conflict("用户名已被占用".into()));
    }

    let password_hash = pa_storage::hash_password(password).await?;
    // Self-registration NEVER grants admin privileges; initial admin is created only at bootstrap.
    let role = "user";

    let inserted: (i64, String, String, Option<i64>, i64) = sqlx::query_as(
        r#"
        INSERT INTO users (username, password_hash, role, status)
        VALUES ($1, $2, $3, 1)
        RETURNING id, username, role, quota_bytes, used_bytes
        "#,
    )
    .bind(&username)
    .bind(&password_hash)
    .bind(role)
    .fetch_one(state.pool())
    .await
    .map_err(|err| {
        if is_unique_violation(&err) {
            AppError::Conflict("用户名已被占用".into())
        } else {
            map_sqlx_error(err)
        }
    })?;

    state.invalidate_admin_stats_cache().await;

    let auth_user = AuthenticatedUser {
        id: inserted.0,
        username: inserted.1,
        role: inserted.2,
        quota_bytes: inserted.3,
        used_bytes: inserted.4,
    };

    let user_agent = headers
        .get(header::USER_AGENT)
        .and_then(|v| v.to_str().ok());
    let (token, _) = auth::create_session(&state, &auth_user, Some(&ip), user_agent).await?;

    let secure = should_use_secure_cookie_with_hops(
        &headers,
        meta.scheme_is_https,
        state.config().cookie_secure,
        state.config().trust_proxy_headers,
        state.config().trusted_proxy_hops,
    );
    let cookie_val = format_set_session_cookie(&token, SESSION_TTL_SECS, secure);

    let default_quota = state.effective_default_user_quota_bytes().await?;
    let effective_quota =
        serialize_effective_quota_json(&auth_user.role, auth_user.quota_bytes, default_quota);

    json_response_with_cookie(
        json!({
            "id": auth_user.id,
            "username": auth_user.username,
            "role": auth_user.role,
            "usedBytes": 0,
            "quotaBytes": effective_quota,
        }),
        &cookie_val,
    )
}

async fn login_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: RequestMeta,
    body: Bytes,
) -> AppResult<Response> {
    let ip = check_auth_rate_limit(&state, &headers, meta.peer_ip)?;
    let (username, password) = parse_login_credentials_body(&body)?;

    let row: Option<(i64, String, String, String, Option<i64>, i64)> = sqlx::query_as(
        r#"
        SELECT id, username, password_hash, role, quota_bytes, used_bytes
        FROM users
        WHERE LOWER(username) = LOWER($1) AND status = 1
        LIMIT 1
        "#,
    )
    .bind(&username)
    .fetch_optional(state.pool())
    .await
    .map_err(map_sqlx_error)?;

    let Some((id, db_username, password_hash, role, quota_bytes, used_bytes)) = row else {
        // Equalize timing with real account verification to prevent username enumeration.
        pa_storage::crypto::dummy_verify_password(password).await?;
        return Err(AppError::Unauthorized("用户名或密码错误".into()));
    };

    let outcome = pa_storage::verify_password(password.clone(), password_hash).await?;
    if !outcome.valid {
        return Err(AppError::Unauthorized("用户名或密码错误".into()));
    }

    if outcome.needs_rehash {
        let new_hash = pa_storage::hash_password(password).await?;
        sqlx::query("UPDATE users SET password_hash = $1, updated_at = NOW() WHERE id = $2")
            .bind(&new_hash)
            .bind(id)
            .execute(state.pool())
            .await
            .map_err(map_sqlx_error)?;
    }

    let auth_user = AuthenticatedUser {
        id,
        username: db_username,
        role,
        quota_bytes,
        used_bytes,
    };

    let user_agent = headers
        .get(header::USER_AGENT)
        .and_then(|v| v.to_str().ok());
    let (token, _) = auth::create_session(&state, &auth_user, Some(&ip), user_agent).await?;

    let secure = should_use_secure_cookie_with_hops(
        &headers,
        meta.scheme_is_https,
        state.config().cookie_secure,
        state.config().trust_proxy_headers,
        state.config().trusted_proxy_hops,
    );
    let cookie_val = format_set_session_cookie(&token, SESSION_TTL_SECS, secure);

    let default_quota = state.effective_default_user_quota_bytes().await?;
    let effective_quota =
        serialize_effective_quota_json(&auth_user.role, auth_user.quota_bytes, default_quota);

    json_response_with_cookie(
        json!({
            "id": auth_user.id,
            "username": auth_user.username,
            "role": auth_user.role,
            "usedBytes": auth_user.used_bytes,
            "quotaBytes": effective_quota,
        }),
        &cookie_val,
    )
}

async fn logout_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: RequestMeta,
) -> AppResult<Response> {
    auth::destroy_session_by_headers(&state, &headers).await?;

    let secure = should_use_secure_cookie_with_hops(
        &headers,
        meta.scheme_is_https,
        state.config().cookie_secure,
        state.config().trust_proxy_headers,
        state.config().trusted_proxy_hops,
    );
    let clear_cookie = format_clear_session_cookie(secure);

    json_response_with_cookie(json!({ "ok": true }), &clear_cookie)
}

async fn me_handler(State(state): State<AppState>, headers: HeaderMap) -> AppResult<Json<Value>> {
    let Some(u) = auth::optional_user(&state, &headers).await? else {
        return Ok(Json(json!({ "user": null })));
    };

    let default_quota = state.effective_default_user_quota_bytes().await?;
    let effective_quota = serialize_effective_quota_json(&u.role, u.quota_bytes, default_quota);

    Ok(Json(json!({
        "user": {
            "id": u.id,
            "username": u.username,
            "role": u.role,
            "usedBytes": u.used_bytes,
            "quotaBytes": effective_quota,
        }
    })))
}

async fn change_password_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    meta: RequestMeta,
    body: Bytes,
) -> AppResult<Response> {
    // Require auth before consuming the IP auth rate-limit bucket so anonymous traffic
    // cannot exhaust the limit for authenticated users behind a shared NAT.
    let me = auth::require_user(&state, &headers).await?;
    let ip = check_auth_rate_limit(&state, &headers, meta.peer_ip)?;
    let (current_password, new_password) = parse_password_change_body(&body)?;

    if new_password == current_password {
        return Err(AppError::BadRequest("新密码不能与当前密码相同".into()));
    }

    let row: Option<(String,)> =
        sqlx::query_as("SELECT password_hash FROM users WHERE id = $1 AND status = 1 LIMIT 1")
            .bind(me.id)
            .fetch_optional(state.pool())
            .await
            .map_err(map_sqlx_error)?;

    let Some((password_hash,)) = row else {
        return Err(AppError::Unauthorized("请先登录".into()));
    };

    let outcome = pa_storage::verify_password(current_password, password_hash).await?;
    if !outcome.valid {
        return Err(AppError::Unauthorized("当前密码不正确".into()));
    }

    let new_hash = pa_storage::hash_password(new_password).await?;
    sqlx::query("UPDATE users SET password_hash = $1, updated_at = NOW() WHERE id = $2")
        .bind(&new_hash)
        .bind(me.id)
        .execute(state.pool())
        .await
        .map_err(map_sqlx_error)?;

    // Revoke every existing session (including the old token) and issue a fresh one for the caller.
    auth::invalidate_user_sessions(&state, me.id).await?;
    state.kick_user_everywhere(me.id, false, &[]);

    let user_agent = headers
        .get(header::USER_AGENT)
        .and_then(|v| v.to_str().ok());
    let (new_token, _) = auth::create_session(&state, &me, Some(&ip), user_agent).await?;
    let secure = should_use_secure_cookie_with_hops(
        &headers,
        meta.scheme_is_https,
        state.config().cookie_secure,
        state.config().trust_proxy_headers,
        state.config().trusted_proxy_hops,
    );
    let cookie_val = format_set_session_cookie(&new_token, SESSION_TTL_SECS, secure);

    json_response_with_cookie(json!({ "ok": true }), &cookie_val)
}

// ============================================================================
// 2. Settings Routes (`/api/settings` & `/api/admin/settings`)
// ============================================================================

async fn public_settings_handler(State(state): State<AppState>) -> AppResult<Json<Value>> {
    let all = state.get_all_settings().await?;
    let default_quota_num = all
        .get("defaultUserQuotaBytes")
        .and_then(|raw| raw.trim().parse::<i64>().ok())
        .filter(|&v| v >= 0)
        .unwrap_or(state.config().default_user_quota_bytes);

    Ok(Json(json!({
        "siteTitle": all.get("siteTitle").cloned().unwrap_or_default(),
        "siteSubtitle": all.get("siteSubtitle").cloned().unwrap_or_default(),
        "netplayEnabled": all.get("netplayEnabled").cloned().unwrap_or_else(|| "1".into()),
        "guestPlayEnabled": all.get("guestPlayEnabled").cloned().unwrap_or_else(|| "0".into()),
        "allowUserPublicUpload": all.get("allowUserPublicUpload").cloned().unwrap_or_else(|| "0".into()),
        "registrationEnabled": all.get("registrationEnabled").cloned().unwrap_or_else(|| "1".into()),
        "defaultUserQuotaBytes": default_quota_num,
        "defaultUserQuotaNote": "默认 2 GB，设为 0 表示不限",
        "maxUploadBytes": state.config().max_upload_bytes,
        "maxStateBytes": state.config().max_state_bytes,
        "maxUserSaveQuotaBytes": state.config().max_user_save_quota_bytes,
    })))
}

async fn admin_get_settings_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> AppResult<Json<HashMap<String, String>>> {
    auth::require_admin(&state, &headers).await?;
    let all = state.get_all_settings().await?;
    Ok(Json(all))
}

fn validate_setting_value(key: &str, val: &Value) -> Result<String, String> {
    if !WRITABLE_SETTINGS_KEYS.contains(&key) {
        return Err("包含不支持的设置项".to_string());
    }

    if BOOL_SETTINGS_KEYS.contains(&key) {
        return match val {
            Value::Bool(true) => Ok("1".to_string()),
            Value::Bool(false) => Ok("0".to_string()),
            Value::String(s) => {
                let t = s.trim();
                if t == "1" || t.eq_ignore_ascii_case("true") {
                    Ok("1".to_string())
                } else if t == "0" || t.eq_ignore_ascii_case("false") {
                    Ok("0".to_string())
                } else {
                    Err("开关设置只能为开启或关闭".to_string())
                }
            }
            _ => Err("开关设置只接受布尔值".to_string()),
        };
    }

    if key == "defaultUserQuotaBytes" {
        let parsed = match val {
            Value::Number(num) => num
                .as_i64()
                .filter(|&n| n >= 0)
                .ok_or_else(|| "默认配额必须是大于或等于 0 的整数（0 表示不限）".to_string())?,
            Value::String(s) => s
                .trim()
                .parse::<i64>()
                .ok()
                .filter(|&n| n >= 0)
                .ok_or_else(|| "默认配额必须是大于或等于 0 的整数（0 表示不限）".to_string())?,
            _ => return Err("默认配额必须是大于或等于 0 的整数（0 表示不限）".to_string()),
        };
        return Ok(parsed.to_string());
    }

    // siteTitle / siteSubtitle
    let Some(raw_str) = val.as_str() else {
        return Err("站点文本设置必须是字符串".to_string());
    };
    let trimmed = raw_str.trim();
    if trimmed.is_empty() {
        return Err(match key {
            "siteTitle" => "网站名称不能为空".to_string(),
            "siteSubtitle" => "网站副标题不能为空".to_string(),
            _ => "设置值不能为空".to_string(),
        });
    }
    if trimmed.chars().count() > 200 {
        return Err("长度不能超过 200 个字符".to_string());
    }
    Ok(trimmed.to_string())
}

async fn admin_patch_settings_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Bytes,
) -> AppResult<Response> {
    auth::require_admin(&state, &headers).await?;

    let parsed: Value =
        serde_json::from_slice(&body).map_err(|_| AppError::BadRequest("格式不正确".into()))?;
    let Some(obj) = parsed.as_object() else {
        return Err(AppError::BadRequest("格式不正确".into()));
    };

    let mut validated: Vec<(String, String)> = Vec::with_capacity(obj.len());
    for (key, raw_val) in obj {
        match validate_setting_value(key, raw_val) {
            Ok(val) => validated.push((key.clone(), val)),
            Err(msg) => return Ok(invalid_setting_response(key, msg)),
        }
    }

    if !validated.is_empty() {
        let mut tx = state.pool().begin().await.map_err(map_sqlx_error)?;
        for (key, val) in &validated {
            sqlx::query(
                r#"
                INSERT INTO settings (key, value, updated_at)
                VALUES ($1, $2, NOW())
                ON CONFLICT (key) DO UPDATE
                SET value = EXCLUDED.value, updated_at = NOW()
                "#,
            )
            .bind(key)
            .bind(val)
            .execute(&mut *tx)
            .await
            .map_err(map_sqlx_error)?;
        }
        tx.commit().await.map_err(map_sqlx_error)?;
        state.invalidate_settings_cache().await;
    }

    let updated = state.get_all_settings().await?;
    Ok((StatusCode::OK, Json(updated)).into_response())
}

// ============================================================================
// 3. Cores & BIOS Routes (`/api/cores/...` & `/api/bios/...`)
// ============================================================================

async fn serve_core_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((raw_fingerprint, raw_sha, file)): Path<(String, String, String)>,
) -> AppResult<Response> {
    let fingerprint = raw_fingerprint.to_ascii_lowercase();
    let requested_sha = raw_sha.to_ascii_lowercase();
    if !pa_core::is_valid_sha256_hex(&fingerprint) || !pa_core::is_valid_sha256_hex(&requested_sha)
    {
        return Err(AppError::NotFoundText);
    }

    #[derive(sqlx::FromRow)]
    struct CoreArtifactRow {
        core_name: String,
        js_asset_id: i64,
        js_sha256: String,
        wasm_asset_id: i64,
        wasm_sha256: String,
        dat_asset_id: Option<i64>,
        dat_sha256: Option<String>,
    }

    let core_row: Option<CoreArtifactRow> = sqlx::query_as(
        r#"
        SELECT core_name,
               js_asset_id, js_sha256,
               wasm_asset_id, wasm_sha256,
               dat_asset_id, dat_sha256
        FROM core_artifacts
        WHERE artifact_fingerprint = $1
        LIMIT 1
        "#,
    )
    .bind(&fingerprint)
    .fetch_optional(state.pool())
    .await
    .map_err(map_sqlx_error)?;

    let Some(CoreArtifactRow {
        core_name,
        js_asset_id: js_id,
        js_sha256: js_sha,
        wasm_asset_id: wasm_id,
        wasm_sha256: wasm_sha,
        dat_asset_id: dat_id,
        dat_sha256: dat_sha,
    }) = core_row
    else {
        return Err(AppError::NotFoundText);
    };

    let candidates: [(&str, Option<i64>, Option<&str>); 3] = [
        ("js", Some(js_id), Some(js_sha.trim())),
        ("wasm", Some(wasm_id), Some(wasm_sha.trim())),
        ("dat", dat_id, dat_sha.as_deref().map(str::trim)),
    ];

    let matched = candidates
        .into_iter()
        .find_map(|(ext, asset_id_opt, sha_opt)| {
            let asset_id = asset_id_opt?;
            let sha = sha_opt?;
            if sha == requested_sha && file == format!("{core_name}.{ext}") {
                Some((ext, asset_id))
            } else {
                None
            }
        });

    let Some((extension, asset_id)) = matched else {
        return Err(AppError::NotFoundText);
    };

    let asset_row: Option<(String, Option<String>, String)> = sqlx::query_as(
        r#"
        SELECT file_path, mime_type, sha256
        FROM assets
        WHERE id = $1 AND sha256 = $2
        LIMIT 1
        "#,
    )
    .bind(asset_id)
    .bind(&requested_sha)
    .fetch_optional(state.pool())
    .await
    .map_err(map_sqlx_error)?;

    let Some((file_path, mime_type, asset_sha)) = asset_row else {
        return Err(AppError::NotFoundText);
    };
    let asset_sha_trimmed = asset_sha.trim();

    let default_ct = match extension {
        "js" => "application/javascript; charset=utf-8",
        "wasm" => "application/wasm",
        _ => "application/xml; charset=utf-8",
    };
    let content_type = mime_type
        .as_deref()
        .map(str::trim)
        .filter(|m| !m.is_empty())
        .unwrap_or(default_ct);

    match serve_blob_asset(
        state.blob_store().as_ref(),
        &headers,
        ServeBlobOptions {
            key: &file_path,
            content_type,
            etag_sha256: Some(asset_sha_trimmed),
            cache_control: "public, max-age=31536000, immutable",
            inline_filename: None,
            attachment: false,
            allow_public_cdn: true,
            nosniff: false,
            extra_headers: vec![],
        },
        true,
    )
    .await
    {
        Ok(resp) => Ok(resp),
        Err(AppError::BadRequest(_)) => Err(AppError::NotFoundText),
        Err(other) => Err(other),
    }
}

async fn serve_bios_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((raw_fingerprint, raw_sha, file)): Path<(String, String, String)>,
) -> AppResult<Response> {
    let guest_play = state.get_setting("guestPlayEnabled").await?;
    let guest_allowed = guest_play.trim() == "1" || guest_play.trim().eq_ignore_ascii_case("true");
    if !guest_allowed {
        auth::require_user(&state, &headers).await?;
    }

    let fingerprint = raw_fingerprint.to_ascii_lowercase();
    let requested_sha = raw_sha.to_ascii_lowercase();
    if !pa_core::is_valid_sha256_hex(&fingerprint) || !pa_core::is_valid_sha256_hex(&requested_sha)
    {
        return Err(AppError::NotFoundText);
    }

    let core_row: Option<(Option<Value>,)> = sqlx::query_as(
        "SELECT provenance_json FROM core_artifacts WHERE artifact_fingerprint = $1 LIMIT 1",
    )
    .bind(&fingerprint)
    .fetch_optional(state.pool())
    .await
    .map_err(map_sqlx_error)?;

    let Some((Some(provenance),)) = core_row else {
        return Err(AppError::NotFoundText);
    };

    let matched_asset_id = provenance
        .get("bios")
        .and_then(|b| b.get("members"))
        .and_then(Value::as_array)
        .and_then(|members| {
            members.iter().find_map(|member| {
                let fname = member.get("fileName").and_then(Value::as_str)?;
                let m_sha = member.get("sha256").and_then(Value::as_str)?;
                let asset_id = member.get("assetId").and_then(Value::as_i64)?;
                if fname == file && m_sha.eq_ignore_ascii_case(&requested_sha) && asset_id > 0 {
                    Some(asset_id)
                } else {
                    None
                }
            })
        });

    let Some(asset_id) = matched_asset_id else {
        return Err(AppError::NotFoundText);
    };

    let asset_row: Option<(String, String)> = sqlx::query_as(
        r#"
        SELECT file_path, sha256
        FROM assets
        WHERE id = $1 AND sha256 = $2
        LIMIT 1
        "#,
    )
    .bind(asset_id)
    .bind(&requested_sha)
    .fetch_optional(state.pool())
    .await
    .map_err(map_sqlx_error)?;

    let Some((file_path, asset_sha)) = asset_row else {
        return Err(AppError::NotFoundText);
    };
    let asset_sha_trimmed = asset_sha.trim();

    let content_type = if StdPath::new(&file)
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("zip"))
    {
        "application/zip"
    } else {
        "application/octet-stream"
    };

    match serve_blob_asset(
        state.blob_store().as_ref(),
        &headers,
        ServeBlobOptions {
            key: &file_path,
            content_type,
            etag_sha256: Some(asset_sha_trimmed),
            cache_control: "private, max-age=86400, must-revalidate",
            inline_filename: None,
            attachment: false,
            allow_public_cdn: false,
            nosniff: false,
            extra_headers: vec![],
        },
        true,
    )
    .await
    {
        Ok(resp) => Ok(resp),
        Err(AppError::BadRequest(_)) => Err(AppError::NotFoundText),
        Err(other) => Err(other),
    }
}

// ============================================================================
// 4. Admin Stats, Users & Rooms Routes
// ============================================================================

async fn admin_stats_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> AppResult<Json<Value>> {
    auth::require_admin(&state, &headers).await?;

    let pool = state.pool().clone();
    let mut cached = state
        .inner
        .admin_stats_cache
        .try_get_with("stats", async move {
            let (
                user_count,
                admin_count,
                disabled_user_count,
                total_used_bytes,
                rom_count,
                public_rom_count,
                active_room_count,
                save_count,
            ): (i64, i64, i64, i64, i64, i64, i64, i64) = sqlx::query_as(
                r#"
                WITH u AS (
                    SELECT
                        COUNT(*) FILTER (WHERE status = 1)::BIGINT AS user_count,
                        COUNT(*) FILTER (WHERE status = 1 AND role = 'admin')::BIGINT AS admin_count,
                        COUNT(*) FILTER (WHERE status = 0)::BIGINT AS disabled_user_count,
                        COALESCE(SUM(used_bytes) FILTER (WHERE status = 1), 0)::BIGINT AS total_used_bytes
                    FROM users
                ),
                r AS (
                    SELECT
                        COUNT(*) FILTER (WHERE status = 1)::BIGINT AS rom_count,
                        COUNT(*) FILTER (WHERE status = 1 AND is_public = TRUE)::BIGINT AS public_rom_count
                    FROM roms
                ),
                rm AS (
                    SELECT COUNT(*)::BIGINT AS active_room_count
                    FROM rooms
                    WHERE status = 1 AND closed_at IS NULL
                ),
                sv AS (
                    SELECT COUNT(*)::BIGINT AS save_count
                    FROM save_states
                    WHERE status = 1 AND slot >= 0
                )
                SELECT
                    u.user_count,
                    u.admin_count,
                    u.disabled_user_count,
                    u.total_used_bytes,
                    r.rom_count,
                    r.public_rom_count,
                    rm.active_room_count,
                    sv.save_count
                FROM u, r, rm, sv
                "#,
            )
            .fetch_one(&pool)
            .await
            .map_err(map_sqlx_error)?;

            Ok::<_, AppError>(json!({
                "userCount": user_count,
                "adminCount": admin_count,
                "disabledUserCount": disabled_user_count,
                "romCount": rom_count,
                "publicRomCount": public_rom_count,
                "activeRoomCount": active_room_count,
                "totalUsedBytes": total_used_bytes,
                "saveCount": save_count,
            }))
        })
        .await
        .map_err(|err| (*err).clone())?;

    if let Some(obj) = cached.as_object_mut() {
        obj.insert(
            "onlineRoomCount".into(),
            json!(state.room_hub().active_room_count()),
        );
    }

    Ok(Json(cached))
}

#[derive(Debug, Default, Deserialize)]
struct AdminUsersQuery {
    q: Option<String>,
    status: Option<String>,
    page: Option<i64>,
    limit: Option<i64>,
}

#[derive(sqlx::FromRow)]
struct AdminUserRow {
    id: i64,
    username: String,
    role: String,
    status: i16,
    used_bytes: i64,
    quota_bytes: Option<i64>,
    created_at: DateTime<Utc>,
}

async fn admin_list_users_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<AdminUsersQuery>,
) -> AppResult<Json<Value>> {
    auth::require_admin(&state, &headers).await?;

    let status_filter: Option<i16> = match query
        .status
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("all")
    {
        "all" => None,
        "active" => Some(1),
        "disabled" => Some(0),
        _ => {
            return Err(AppError::BadRequest("用户状态筛选参数无效".into()));
        }
    };

    let search_pattern = query
        .q
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| format!("%{}%", escape_ilike_pattern(s)));

    let (page, limit, offset) = normalize_pagination(query.page, query.limit);

    let mut count_qb: QueryBuilder<Postgres> =
        QueryBuilder::new("SELECT COUNT(*)::BIGINT FROM users WHERE TRUE");
    if let Some(st) = status_filter {
        count_qb.push(" AND status = ").push_bind(st);
    }
    if let Some(ref pat) = search_pattern {
        count_qb
            .push(" AND username ILIKE ")
            .push_bind(pat.as_str())
            .push(" ESCAPE '\\'");
    }
    let total: i64 = count_qb
        .build_query_scalar()
        .fetch_one(state.pool())
        .await
        .map_err(map_sqlx_error)?;

    let mut list_qb: QueryBuilder<Postgres> = QueryBuilder::new(
        "SELECT id, username, role, status, used_bytes, quota_bytes, created_at FROM users WHERE TRUE",
    );
    if let Some(st) = status_filter {
        list_qb.push(" AND status = ").push_bind(st);
    }
    if let Some(ref pat) = search_pattern {
        list_qb
            .push(" AND username ILIKE ")
            .push_bind(pat.as_str())
            .push(" ESCAPE '\\'");
    }
    list_qb
        .push(" ORDER BY created_at DESC, id DESC LIMIT ")
        .push_bind(limit)
        .push(" OFFSET ")
        .push_bind(offset);

    let rows: Vec<AdminUserRow> = list_qb
        .build_query_as()
        .fetch_all(state.pool())
        .await
        .map_err(map_sqlx_error)?;

    let users: Vec<Value> = rows
        .into_iter()
        .map(|u| {
            json!({
                "id": u.id,
                "username": u.username,
                "role": u.role,
                "status": u.status,
                "disabled": u.status == 0,
                "usedBytes": u.used_bytes,
                "quotaBytes": u.quota_bytes,
                "createdAt": format_iso8601(u.created_at),
            })
        })
        .collect();

    let has_more = offset.saturating_add(users.len() as i64) < total;

    Ok(Json(json!({
        "users": users,
        "total": total,
        "page": page,
        "limit": limit,
        "hasMore": has_more,
    })))
}

async fn admin_patch_user_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(raw_id): Path<String>,
    body: Bytes,
) -> AppResult<Json<Value>> {
    let me = auth::require_admin(&state, &headers).await?;
    let id: i64 = raw_id
        .parse()
        .map_err(|_| AppError::NotFound("用户不存在".into()))?;

    let parsed: Value = serde_json::from_slice(&body)
        .map_err(|_| AppError::BadRequest("没有可修改的字段".into()))?;
    let Some(obj) = parsed.as_object() else {
        return Err(AppError::BadRequest("没有可修改的字段".into()));
    };

    let mut new_role: Option<&str> = None;
    if let Some(role_val) = obj.get("role") {
        if id == me.id {
            return Err(AppError::BadRequest("不能修改自己的角色".into()));
        }
        match role_val.as_str() {
            Some("user") => new_role = Some("user"),
            Some("admin") => new_role = Some("admin"),
            _ => return Err(AppError::BadRequest("角色值不合法".into())),
        }
    }

    let mut update_quota: Option<Option<i64>> = None;
    if let Some(q_val) = obj.get("quotaBytes") {
        match q_val {
            Value::Null => {
                update_quota = Some(None);
            }
            Value::Number(num) => {
                if let Some(n) = num.as_i64() {
                    if n < 0 {
                        return Err(AppError::BadRequest("配额不能为负数".into()));
                    }
                    update_quota = Some(Some(n));
                } else if let Some(u) = num.as_u64() {
                    let clamped = i64::try_from(u)
                        .map_err(|_| AppError::BadRequest("配额数值超出范围".into()))?;
                    update_quota = Some(Some(clamped));
                } else {
                    return Err(AppError::BadRequest("配额必须是整数".into()));
                }
            }
            _ => return Err(AppError::BadRequest("配额必须是整数或留空".into())),
        }
    }

    let mut new_status: Option<i16> = None;
    if let Some(st_val) = obj.get("status") {
        let parsed_status = match st_val {
            Value::Number(n) if n.as_i64() == Some(0) => 0_i16,
            Value::Number(n) if n.as_i64() == Some(1) => 1_i16,
            Value::Bool(false) => 0_i16,
            Value::Bool(true) => 1_i16,
            _ => return Err(AppError::BadRequest("状态值不合法".into())),
        };
        new_status = Some(parsed_status);
    }

    if let Some(disabled_val) = obj.get("disabled") {
        let Some(disabled) = disabled_val.as_bool() else {
            return Err(AppError::BadRequest("禁用状态参数必须是开关值".into()));
        };
        let from_disabled = if disabled { 0_i16 } else { 1_i16 };
        if let Some(existing) = new_status
            && existing != from_disabled
        {
            return Err(AppError::BadRequest("账号状态与禁用参数相互冲突".into()));
        }
        new_status = Some(from_disabled);
    }

    if id == me.id && new_status == Some(0) {
        return Err(AppError::BadRequest("不能禁用自己".into()));
    }

    let mut new_password_hash: Option<String> = None;
    if let Some(pw_val) = obj.get("password") {
        let Some(pw_str) = pw_val.as_str() else {
            return Err(AppError::BadRequest(
                "密码至少需要 8 位，且不能全为空格".into(),
            ));
        };
        if !is_valid_new_password(pw_str) {
            return Err(AppError::BadRequest(
                "密码至少需要 8 位，且不能全为空格".into(),
            ));
        }
        new_password_hash = Some(pa_storage::hash_password(pw_str.to_string()).await?);
    }

    if new_role.is_none()
        && update_quota.is_none()
        && new_status.is_none()
        && new_password_hash.is_none()
    {
        return Err(AppError::BadRequest("没有可修改的字段".into()));
    }

    let allow_inactive_target = new_status == Some(1);
    let mut tx = state.pool().begin().await.map_err(map_sqlx_error)?;

    let will_remove_admin_access = new_role == Some("user") || new_status == Some(0);
    ensure_not_last_active_admin(&mut tx, id, will_remove_admin_access).await?;

    let updated: Option<AdminUserRow> = sqlx::query_as(
        r#"
        UPDATE users
        SET role = COALESCE($2, role),
            quota_bytes = CASE WHEN $3 THEN $4 ELSE quota_bytes END,
            status = COALESCE($5, status),
            password_hash = COALESCE($6, password_hash),
            updated_at = NOW()
        WHERE id = $1 AND ($7 OR status = 1)
        RETURNING id, username, role, status, used_bytes, quota_bytes, created_at
        "#,
    )
    .bind(id)
    .bind(new_role)
    .bind(update_quota.is_some())
    .bind(update_quota.flatten())
    .bind(new_status)
    .bind(new_password_hash.as_deref())
    .bind(allow_inactive_target)
    .fetch_optional(&mut *tx)
    .await
    .map_err(map_sqlx_error)?;

    let Some(AdminUserRow {
        id: uid,
        username,
        role,
        status,
        used_bytes,
        quota_bytes,
        created_at,
    }) = updated
    else {
        let _ = tx.rollback().await;
        return Err(AppError::NotFound("用户不存在".into()));
    };

    let mut closed_room_codes: Vec<String> = Vec::new();
    if new_status == Some(0) {
        let removed_rom_ids: Vec<(i64,)> = sqlx::query_as(
            "UPDATE roms SET status = 0, updated_at = NOW() WHERE user_id = $1 AND status = 1 RETURNING id",
        )
        .bind(id)
        .fetch_all(&mut *tx)
        .await
        .map_err(map_sqlx_error)?;
        let rom_ids: Vec<i64> = removed_rom_ids.into_iter().map(|(rid,)| rid).collect();
        if !rom_ids.is_empty() {
            let rom_closed_codes: Vec<(String,)> = sqlx::query_as(
                "UPDATE rooms
                 SET status = 0, closed_at = NOW(), updated_at = NOW()
                 WHERE rom_id = ANY($1) AND status = 1 AND closed_at IS NULL
                 RETURNING code",
            )
            .bind(&rom_ids)
            .fetch_all(&mut *tx)
            .await
            .map_err(map_sqlx_error)?;
            closed_room_codes.extend(rom_closed_codes.into_iter().map(|(c,)| c));
        }
        let hosted_codes = state.close_hosted_rooms_in_tx(&mut tx, id).await?;
        for code in hosted_codes {
            if !closed_room_codes.contains(&code) {
                closed_room_codes.push(code);
            }
        }
    }

    tx.commit().await.map_err(map_sqlx_error)?;

    if new_status == Some(0) {
        auth::invalidate_user_sessions(&state, id).await?;
        state.kick_user_everywhere(id, true, &closed_room_codes);
    } else if new_role.is_some() || new_password_hash.is_some() {
        auth::invalidate_user_sessions(&state, id).await?;
        state.kick_user_everywhere(id, false, &[]);
    } else {
        auth::invalidate_cached_user_state(&state, id).await;
    }

    state.invalidate_admin_stats_cache().await;

    Ok(Json(json!({
        "id": uid,
        "username": username,
        "role": role,
        "status": status,
        "disabled": status == 0,
        "usedBytes": used_bytes,
        "quotaBytes": quota_bytes,
        "createdAt": format_iso8601(created_at),
    })))
}

async fn admin_reset_user_password_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(raw_id): Path<String>,
) -> AppResult<Response> {
    auth::require_admin(&state, &headers).await?;
    let id: i64 = raw_id
        .parse()
        .map_err(|_| AppError::NotFound("用户不存在".into()))?;

    let one_time_password = generate_one_time_password();
    let new_hash = pa_storage::hash_password(one_time_password.clone()).await?;

    let res = sqlx::query("UPDATE users SET password_hash = $1, updated_at = NOW() WHERE id = $2")
        .bind(&new_hash)
        .bind(id)
        .execute(state.pool())
        .await
        .map_err(map_sqlx_error)?;

    if res.rows_affected() == 0 {
        return Err(AppError::NotFound("用户不存在".into()));
    }

    auth::invalidate_user_sessions(&state, id).await?;
    state.kick_user_everywhere(id, false, &[]);

    let mut resp = (
        StatusCode::OK,
        Json(json!({
            "ok": true,
            "password": one_time_password,
        })),
    )
        .into_response();
    resp.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    Ok(resp)
}

async fn admin_delete_user_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(raw_id): Path<String>,
) -> AppResult<Json<Value>> {
    let me = auth::require_admin(&state, &headers).await?;
    let id: i64 = raw_id
        .parse()
        .map_err(|_| AppError::NotFound("用户不存在".into()))?;

    if id == me.id {
        return Err(AppError::BadRequest("不能删除自己".into()));
    }

    let mut tx = state.pool().begin().await.map_err(map_sqlx_error)?;
    ensure_not_last_active_admin(&mut tx, id, true).await?;

    let res =
        sqlx::query("UPDATE users SET status = 0, updated_at = NOW() WHERE id = $1 AND status = 1")
            .bind(id)
            .execute(&mut *tx)
            .await
            .map_err(map_sqlx_error)?;

    if res.rows_affected() == 0 {
        let _ = tx.rollback().await;
        return Err(AppError::NotFound("用户不存在".into()));
    }

    let removed_rom_ids: Vec<(i64,)> = sqlx::query_as(
        "UPDATE roms SET status = 0, updated_at = NOW() WHERE user_id = $1 AND status = 1 RETURNING id",
    )
    .bind(id)
    .fetch_all(&mut *tx)
    .await
    .map_err(map_sqlx_error)?;
    let rom_ids: Vec<i64> = removed_rom_ids.into_iter().map(|(rid,)| rid).collect();
    let mut closed_room_codes = Vec::new();
    if !rom_ids.is_empty() {
        let rom_closed_codes: Vec<(String,)> = sqlx::query_as(
            "UPDATE rooms
             SET status = 0, closed_at = NOW(), updated_at = NOW()
             WHERE rom_id = ANY($1) AND status = 1 AND closed_at IS NULL
             RETURNING code",
        )
        .bind(&rom_ids)
        .fetch_all(&mut *tx)
        .await
        .map_err(map_sqlx_error)?;
        closed_room_codes.extend(rom_closed_codes.into_iter().map(|(c,)| c));
    }
    let hosted_codes = state.close_hosted_rooms_in_tx(&mut tx, id).await?;
    for code in hosted_codes {
        if !closed_room_codes.contains(&code) {
            closed_room_codes.push(code);
        }
    }

    tx.commit().await.map_err(map_sqlx_error)?;

    auth::invalidate_user_sessions(&state, id).await?;
    state.kick_user_everywhere(id, true, &closed_room_codes);
    state.invalidate_admin_stats_cache().await;

    Ok(Json(json!({ "ok": true })))
}

#[derive(Debug, Default, Deserialize)]
struct AdminRoomsQuery {
    q: Option<String>,
    platform: Option<String>,
    status: Option<String>,
    page: Option<i64>,
    limit: Option<i64>,
}

#[derive(Debug, sqlx::FromRow)]
struct AdminRoomRow {
    id: i64,
    code: String,
    name: String,
    is_public: bool,
    allow_play: bool,
    has_password: bool,
    status: i16,
    closed_at: Option<DateTime<Utc>>,
    created_at: DateTime<Utc>,
    host_user_id: i64,
    host_username: String,
    rom_id: i64,
    rom_title: String,
    rom_platform: String,
    rom_is_public: bool,
    rom_status: i16,
}

async fn admin_list_rooms_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<AdminRoomsQuery>,
) -> AppResult<Json<Value>> {
    auth::require_admin(&state, &headers).await?;

    let status_mode = query
        .status
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("open");
    if !matches!(status_mode, "open" | "closed" | "all") {
        return Err(AppError::BadRequest("房间状态筛选参数无效".into()));
    }

    let search_pattern = query
        .q
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| format!("%{}%", escape_ilike_pattern(s)));

    let platform_filter = query
        .platform
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);

    let (page, limit, offset) = normalize_pagination(query.page, query.limit);

    let push_filters = |qb: &mut QueryBuilder<'_, Postgres>| {
        match status_mode {
            "open" => {
                qb.push(" AND r.status = 1 AND r.closed_at IS NULL");
            }
            "closed" => {
                qb.push(" AND (r.status = 0 OR r.closed_at IS NOT NULL)");
            }
            _ => {}
        }
        if let Some(ref platform) = platform_filter {
            qb.push(" AND rom.platform = ").push_bind(platform.clone());
        }
        if let Some(ref pat) = search_pattern {
            let search_spec = crate::routes::roms_list::build_search_spec(query.q.as_deref());
            qb.push(" AND (r.code ILIKE ")
                .push_bind(pat.clone())
                .push(" ESCAPE '\\' OR r.name ILIKE ")
                .push_bind(pat.clone())
                .push(" ESCAPE '\\' OR u.username ILIKE ")
                .push_bind(pat.clone())
                .push(" ESCAPE '\\' OR rom.title ILIKE ")
                .push_bind(pat.clone())
                .push(" ESCAPE '\\'");
            if !search_spec.is_empty() {
                qb.push(" OR (TRUE");
                crate::routes::roms_list::push_search_predicates_for_alias(qb, "rom", &search_spec);
                qb.push(")");
            }
            qb.push(")");
        }
    };

    let mut count_qb: QueryBuilder<Postgres> = QueryBuilder::new(
        "SELECT COUNT(*)::BIGINT \
         FROM rooms r \
         INNER JOIN users u ON u.id = r.host_user_id \
         INNER JOIN roms rom ON rom.id = r.rom_id \
         WHERE TRUE",
    );
    push_filters(&mut count_qb);
    let total: i64 = count_qb
        .build_query_scalar()
        .fetch_one(state.pool())
        .await
        .map_err(map_sqlx_error)?;

    let mut list_qb: QueryBuilder<Postgres> = QueryBuilder::new(
        "SELECT r.id, r.code, r.name, r.is_public, r.allow_play, \
                (r.password_hash IS NOT NULL) AS has_password, \
                r.status, r.closed_at, r.created_at, \
                r.host_user_id, u.username AS host_username, \
                r.rom_id, rom.title AS rom_title, rom.platform AS rom_platform, \
                rom.is_public AS rom_is_public, rom.status AS rom_status \
         FROM rooms r \
         INNER JOIN users u ON u.id = r.host_user_id \
         INNER JOIN roms rom ON rom.id = r.rom_id \
         WHERE TRUE",
    );
    push_filters(&mut list_qb);
    list_qb
        .push(" ORDER BY r.created_at DESC, r.id DESC LIMIT ")
        .push_bind(limit)
        .push(" OFFSET ")
        .push_bind(offset);

    let rows: Vec<AdminRoomRow> = list_qb
        .build_query_as()
        .fetch_all(state.pool())
        .await
        .map_err(map_sqlx_error)?;

    let hub = state.room_hub();
    let rooms: Vec<Value> = rows
        .into_iter()
        .map(|row| {
            let snap = hub.room_snapshot(&row.code, row.allow_play);
            json!({
                "id": row.id,
                "code": row.code,
                "name": row.name,
                "isPublic": row.is_public,
                "allowPlay": row.allow_play,
                "hasPassword": row.has_password,
                "status": row.status,
                "closedAt": row.closed_at.map(format_iso8601),
                "createdAt": format_iso8601(row.created_at),
                "hostUserId": row.host_user_id,
                "hostUsername": row.host_username,
                "romId": row.rom_id,
                "romTitle": row.rom_title,
                "romPlatform": row.rom_platform,
                "romIsPublic": row.rom_is_public,
                "romStatus": row.rom_status,
                "hostOnline": snap.host_online,
                "onlineCount": snap.online_count,
                "p2Occupied": snap.p2_occupied,
                "hasVacantP2": snap.has_vacant_p2,
            })
        })
        .collect();

    let has_more = offset.saturating_add(rooms.len() as i64) < total;

    Ok(Json(json!({
        "rooms": rooms,
        "total": total,
        "page": page,
        "limit": limit,
        "hasMore": has_more,
    })))
}

async fn admin_close_room_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(raw_code): Path<String>,
) -> AppResult<Json<Value>> {
    auth::require_admin(&state, &headers).await?;
    let code = raw_code.trim().to_ascii_uppercase();
    if code.is_empty() {
        return Err(AppError::NotFound("房间不存在".into()));
    }

    let existing: Option<(i64, Option<DateTime<Utc>>)> =
        sqlx::query_as("SELECT id, closed_at FROM rooms WHERE code = $1 LIMIT 1")
            .bind(&code)
            .fetch_optional(state.pool())
            .await
            .map_err(map_sqlx_error)?;

    let Some((_, closed_at)) = existing else {
        return Err(AppError::NotFound("房间不存在".into()));
    };

    let already_closed = closed_at.is_some();
    if !already_closed {
        sqlx::query(
            "UPDATE rooms SET closed_at = NOW(), status = 0, updated_at = NOW() WHERE code = $1",
        )
        .bind(&code)
        .execute(state.pool())
        .await
        .map_err(map_sqlx_error)?;
    }

    state.notify_room_closed(&code);
    state.invalidate_admin_stats_cache().await;

    Ok(Json(json!({
        "ok": true,
        "code": code,
        "alreadyClosed": already_closed,
    })))
}
