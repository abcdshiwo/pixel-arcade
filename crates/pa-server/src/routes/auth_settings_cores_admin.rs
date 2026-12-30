use std::net::{IpAddr, SocketAddr};
use std::path::Path as StdPath;

use axum::body::Bytes;
use axum::extract::{ConnectInfo, FromRequestParts, Path, State};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, patch, post};
use axum::{Json, Router};
use chrono::{DateTime, Utc};
use http::request::Parts;
use http::{HeaderMap, HeaderValue, StatusCode, header};
use pa_core::policy::effective_user_quota_bytes;
use serde_json::{Value, json};

use crate::auth;
use crate::blob_http::{ServeBlobOptions, serve_blob_asset};
use crate::cookie::{
    SESSION_TTL_SECS, extract_client_ip_with_hops, format_clear_session_cookie,
    format_set_session_cookie, should_use_secure_cookie_with_hops,
};
use crate::error::{AppError, AppResult};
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
        // 4. Admin Stats & Users (NOTE: /api/admin/roms belongs to roms_builds.rs)
        .route("/api/admin/stats", get(admin_stats_handler))
        .route("/api/admin/users", get(admin_list_users_handler))
        .route(
            "/api/admin/users/{id}",
            patch(admin_patch_user_handler).delete(admin_delete_user_handler),
        )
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

fn is_valid_password_len(password: &str, min_chars: usize, max_chars: usize) -> bool {
    if password.len() > max_chars.saturating_mul(4) {
        return false;
    }
    let char_count = password.chars().count();
    (min_chars..=max_chars).contains(&char_count)
}

fn parse_credentials_body(body: &Bytes) -> AppResult<(String, String)> {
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
    if !is_valid_username(username) || !is_valid_password_len(password, 6, 128) {
        return Err(AppError::BadRequest("用户名或密码格式不正确".into()));
    }
    Ok((username.to_string(), password.to_string()))
}

fn parse_password_change_body(body: &Bytes) -> AppResult<(String, String)> {
    let val: Value = serde_json::from_slice(body)
        .map_err(|_| AppError::BadRequest("密码格式不正确（至少 6 位）".into()))?;
    let Some(obj) = val.as_object() else {
        return Err(AppError::BadRequest("密码格式不正确（至少 6 位）".into()));
    };
    let Some(current_pw) = obj.get("currentPassword").and_then(Value::as_str) else {
        return Err(AppError::BadRequest("密码格式不正确（至少 6 位）".into()));
    };
    let Some(new_pw) = obj.get("newPassword").and_then(Value::as_str) else {
        return Err(AppError::BadRequest("密码格式不正确（至少 6 位）".into()));
    };
    if !is_valid_password_len(current_pw, 1, 128) || !is_valid_password_len(new_pw, 6, 128) {
        return Err(AppError::BadRequest("密码格式不正确（至少 6 位）".into()));
    }
    Ok((current_pw.to_string(), new_pw.to_string()))
}

fn is_unique_violation(err: &sqlx::Error) -> bool {
    err.as_database_error()
        .and_then(|db_err| db_err.code())
        .is_some_and(|code| code == "23505")
}

fn json_response_with_cookie(payload: Value, cookie_header: &str) -> AppResult<Response> {
    let mut resp = (StatusCode::OK, Json(payload)).into_response();
    let hv = HeaderValue::from_str(cookie_header)
        .map_err(|e| AppError::Internal(format!("invalid Set-Cookie header value: {e}")))?;
    resp.headers_mut().insert(header::SET_COOKIE, hv);
    Ok(resp)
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

    let (username, password) = parse_credentials_body(&body)?;

    let existing: Option<(i64,)> =
        sqlx::query_as("SELECT id FROM users WHERE username = $1 AND status = 1 LIMIT 1")
            .bind(&username)
            .fetch_optional(state.pool())
            .await
            .map_err(map_sqlx_error)?;
    if existing.is_some() {
        return Err(AppError::Conflict("用户名已被占用".into()));
    }

    let password_hash = pa_storage::hash_password(password).await?;
    let role = if username == state.config().admin_username {
        "admin"
    } else {
        "user"
    };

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
    let (username, password) = parse_credentials_body(&body)?;

    let row: Option<(i64, String, String, String, Option<i64>, i64)> = sqlx::query_as(
        r#"
        SELECT id, username, password_hash, role, quota_bytes, used_bytes
        FROM users
        WHERE username = $1 AND status = 1
        LIMIT 1
        "#,
    )
    .bind(&username)
    .fetch_optional(state.pool())
    .await
    .map_err(map_sqlx_error)?;

    let Some((id, db_username, password_hash, role, quota_bytes, used_bytes)) = row else {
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
) -> AppResult<Json<Value>> {
    let _ip = check_auth_rate_limit(&state, &headers, meta.peer_ip)?;
    let me = auth::require_user(&state, &headers).await?;
    let (current_password, new_password) = parse_password_change_body(&body)?;

    let row: Option<(String,)> =
        sqlx::query_as("SELECT password_hash FROM users WHERE id = $1 AND status = 1 LIMIT 1")
            .bind(me.id)
            .fetch_optional(state.pool())
            .await
            .map_err(map_sqlx_error)?;

    let Some((password_hash,)) = row else {
        return Err(AppError::Unauthorized("unauthorized".into()));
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

    Ok(Json(json!({ "ok": true })))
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
        "maxUploadBytes": state.config().max_upload_bytes,
    })))
}

async fn admin_get_settings_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> AppResult<Json<std::collections::HashMap<String, String>>> {
    auth::require_admin(&state, &headers).await?;
    let all = state.get_all_settings().await?;
    Ok(Json(all))
}

fn coerce_setting_value(key: &str, val: &Value) -> Option<String> {
    let mut coerced = match val {
        Value::Bool(b) => {
            if *b {
                "1".to_string()
            } else {
                "0".to_string()
            }
        }
        Value::Number(num) if key == "defaultUserQuotaBytes" => {
            if let Some(n) = num.as_i64() {
                if n >= 0 {
                    n.to_string()
                } else {
                    return None;
                }
            } else if let Some(u) = num.as_u64() {
                u.min(i64::MAX as u64).to_string()
            } else if let Some(f) = num.as_f64() {
                if f.is_finite() && f >= 0.0 {
                    (f.floor() as i64).to_string()
                } else {
                    return None;
                }
            } else {
                return None;
            }
        }
        Value::String(s) => s.chars().take(200).collect::<String>(),
        _ => return None,
    };

    if key == "siteTitle" || key == "siteSubtitle" {
        coerced = coerced.trim().to_string();
        if coerced.is_empty() {
            return None;
        }
    } else if key == "defaultUserQuotaBytes" {
        // Ensure string inputs for defaultUserQuotaBytes are non-negative integers
        let parsed = coerced.trim().parse::<i64>().ok().filter(|&n| n >= 0)?;
        coerced = parsed.to_string();
    }

    Some(coerced)
}

async fn admin_patch_settings_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Bytes,
) -> AppResult<Json<std::collections::HashMap<String, String>>> {
    auth::require_admin(&state, &headers).await?;

    let parsed: Value =
        serde_json::from_slice(&body).map_err(|_| AppError::BadRequest("格式不正确".into()))?;
    let Some(obj) = parsed.as_object() else {
        return Err(AppError::BadRequest("格式不正确".into()));
    };

    for (key, raw_val) in obj {
        if !WRITABLE_SETTINGS_KEYS.contains(&key.as_str()) {
            continue;
        }
        let Some(val) = coerce_setting_value(key, raw_val) else {
            continue;
        };

        sqlx::query(
            r#"
            INSERT INTO settings (key, value, updated_at)
            VALUES ($1, $2, NOW())
            ON CONFLICT (key) DO UPDATE
            SET value = EXCLUDED.value, updated_at = NOW()
            "#,
        )
        .bind(key)
        .bind(&val)
        .execute(state.pool())
        .await
        .map_err(map_sqlx_error)?;
    }

    state.invalidate_settings_cache().await;
    let updated = state.get_all_settings().await?;
    Ok(Json(updated))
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

    let core_row: Option<(
        String,
        i64,
        String,
        i64,
        String,
        Option<i64>,
        Option<String>,
    )> = sqlx::query_as(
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

    let Some((core_name, js_id, js_sha, wasm_id, wasm_sha, dat_id, dat_sha)) = core_row else {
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
            cache_control: "public, max-age=31536000, immutable",
            inline_filename: None,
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
// 4. Admin Stats & Users Routes (`/api/admin/stats`, `/api/admin/users`, `/api/admin/users/{id}`)
// ============================================================================

async fn admin_stats_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> AppResult<Json<Value>> {
    auth::require_admin(&state, &headers).await?;

    let (
        user_count,
        admin_count,
        rom_count,
        public_rom_count,
        active_room_count,
        total_used_bytes,
        save_count,
    ): (i64, i64, i64, i64, i64, i64, i64) = sqlx::query_as(
        r#"
        SELECT
            (SELECT COUNT(*)::BIGINT FROM users WHERE status = 1),
            (SELECT COUNT(*)::BIGINT FROM users WHERE status = 1 AND role = 'admin'),
            (SELECT COUNT(*)::BIGINT FROM roms WHERE status = 1),
            (SELECT COUNT(*)::BIGINT FROM roms WHERE status = 1 AND is_public = TRUE),
            (SELECT COUNT(*)::BIGINT FROM rooms WHERE status = 1 AND closed_at IS NULL),
            (SELECT COALESCE(SUM(used_bytes), 0)::BIGINT FROM users WHERE status = 1),
            (SELECT COUNT(*)::BIGINT FROM save_states WHERE status = 1 AND slot >= 0)
        "#,
    )
    .fetch_one(state.pool())
    .await
    .map_err(map_sqlx_error)?;

    Ok(Json(json!({
        "userCount": user_count,
        "adminCount": admin_count,
        "romCount": rom_count,
        "publicRomCount": public_rom_count,
        "activeRoomCount": active_room_count,
        "onlineRoomCount": state.room_hub().active_room_count(),
        "totalUsedBytes": total_used_bytes,
        "saveCount": save_count,
    })))
}

async fn admin_list_users_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> AppResult<Json<Value>> {
    auth::require_admin(&state, &headers).await?;

    let rows: Vec<(i64, String, String, i64, Option<i64>, DateTime<Utc>)> = sqlx::query_as(
        r#"
        SELECT id, username, role, used_bytes, quota_bytes, created_at
        FROM users
        WHERE status = 1
        ORDER BY created_at DESC, id DESC
        "#,
    )
    .fetch_all(state.pool())
    .await
    .map_err(map_sqlx_error)?;

    let users: Vec<Value> = rows
        .into_iter()
        .map(
            |(id, username, role, used_bytes, quota_bytes, created_at)| {
                json!({
                    "id": id,
                    "username": username,
                    "role": role,
                    "usedBytes": used_bytes,
                    "quotaBytes": quota_bytes,
                    "createdAt": format_iso8601(created_at),
                })
            },
        )
        .collect();

    Ok(Json(json!({ "users": users })))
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
        .map_err(|_| AppError::NotFound("not found".into()))?;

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
            _ => return Err(AppError::BadRequest("没有可修改的字段".into())),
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
                        .map_err(|_| AppError::BadRequest("没有可修改的字段".into()))?;
                    update_quota = Some(Some(clamped));
                } else {
                    return Err(AppError::BadRequest("没有可修改的字段".into()));
                }
            }
            _ => return Err(AppError::BadRequest("没有可修改的字段".into())),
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
        if id == me.id && parsed_status == 0 {
            return Err(AppError::BadRequest("不能禁用自己".into()));
        }
        new_status = Some(parsed_status);
    }

    let mut new_password_hash: Option<String> = None;
    if let Some(pw_val) = obj.get("password") {
        let Some(pw_str) = pw_val.as_str() else {
            return Err(AppError::BadRequest("密码格式不正确（至少 6 位）".into()));
        };
        if !is_valid_password_len(pw_str, 6, 128) {
            return Err(AppError::BadRequest("密码格式不正确（至少 6 位）".into()));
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

    let updated: Option<(i64, String, String, i16, i64, Option<i64>, DateTime<Utc>)> =
        sqlx::query_as(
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

    let Some((uid, username, role, status, used_bytes, quota_bytes, created_at)) = updated else {
        let _ = tx.rollback().await;
        return Err(AppError::NotFound("not found".into()));
    };

    if new_status == Some(0) {
        sqlx::query("UPDATE roms SET status = 0, updated_at = NOW() WHERE user_id = $1")
            .bind(id)
            .execute(&mut *tx)
            .await
            .map_err(map_sqlx_error)?;
    }

    tx.commit().await.map_err(map_sqlx_error)?;

    if new_status == Some(0) || (new_password_hash.is_some() && id != me.id) {
        auth::invalidate_user_sessions(&state, id).await?;
    } else {
        auth::invalidate_cached_user_state(&state).await;
        let user_tokens: Vec<(String,)> =
            sqlx::query_as("SELECT token FROM sessions WHERE user_id = $1")
                .bind(id)
                .fetch_all(state.pool())
                .await
                .map_err(map_sqlx_error)?;
        for (token,) in user_tokens {
            state.inner.session_cache.invalidate(&token).await;
        }
        state.inner.session_cache.run_pending_tasks().await;
    }

    Ok(Json(json!({
        "id": uid,
        "username": username,
        "role": role,
        "status": status,
        "usedBytes": used_bytes,
        "quotaBytes": quota_bytes,
        "createdAt": format_iso8601(created_at),
    })))
}

async fn admin_delete_user_handler(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(raw_id): Path<String>,
) -> AppResult<Json<Value>> {
    let me = auth::require_admin(&state, &headers).await?;
    let id: i64 = raw_id
        .parse()
        .map_err(|_| AppError::NotFound("not found".into()))?;

    if id == me.id {
        return Err(AppError::BadRequest("不能删除自己".into()));
    }

    let mut tx = state.pool().begin().await.map_err(map_sqlx_error)?;

    let res =
        sqlx::query("UPDATE users SET status = 0, updated_at = NOW() WHERE id = $1 AND status = 1")
            .bind(id)
            .execute(&mut *tx)
            .await
            .map_err(map_sqlx_error)?;

    if res.rows_affected() == 0 {
        let _ = tx.rollback().await;
        return Err(AppError::NotFound("not found".into()));
    }

    sqlx::query("UPDATE roms SET status = 0, updated_at = NOW() WHERE user_id = $1")
        .bind(id)
        .execute(&mut *tx)
        .await
        .map_err(map_sqlx_error)?;

    tx.commit().await.map_err(map_sqlx_error)?;

    auth::invalidate_user_sessions(&state, id).await?;
    state.inner.session_cache.run_pending_tasks().await;

    Ok(Json(json!({ "ok": true })))
}
