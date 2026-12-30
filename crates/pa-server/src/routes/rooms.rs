use std::borrow::Cow;
use std::convert::Infallible;
use std::net::{IpAddr, SocketAddr};
use std::time::{Duration, Instant};

use axum::Json;
use axum::Router;
use axum::body::Bytes;
use axum::extract::ws::{CloseFrame, Message, WebSocket, WebSocketUpgrade};
use axum::extract::{ConnectInfo, FromRequestParts, Path, Query, State};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, patch, post};
use chrono::{DateTime, Utc};
use futures_util::{SinkExt, StreamExt};
use http::request::Parts;
use http::{HeaderMap, HeaderValue, StatusCode, header};
use pa_core::fingerprint::compute_compatibility_status;
use pa_core::policy::{
    PublicationInputs, generate_room_code, is_manual_build_details, publication_mode,
};
use pa_core::titles::{LocalizedTitle, lookup_localized_title};
use pa_netplay::{
    AddPeerError, AddPeerOptions, HandleMessageOutcome, IpConnGuard, MAX_WS_HARD_MESSAGE_BYTES,
    MAX_WS_MESSAGE_BYTES, OutboundWs, PeerUser, RoomLiveSnapshot, TicketError, TokenBucket,
    WS_PING_INTERVAL, WS_PONG_TIMEOUT, WS_SEND_TIMEOUT, close_code, generate_guest_id,
    hub::rejection_error_with_code,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::PgPool;

use crate::auth;
use crate::error::{AppError, AppResult};
use crate::query::parse_pagination_lenient;
use crate::state::{AppState, AuthenticatedUser, map_sqlx_error};

const MAX_OPEN_ROOMS_PER_USER: i64 = 10;
const MAX_OPEN_ROOMS_PER_ADMIN: i64 = 50;
const WS_MSG_RATE_PER_SEC: f64 = 20.0;
const WS_MSG_BURST: u32 = 40;
pub(crate) const ROOM_SWEEP_INTERVAL: Duration = Duration::from_secs(60);

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/api/rooms", get(list_public_rooms).post(create_room))
        .route("/api/rooms/public", get(list_public_rooms))
        .route("/api/rooms/mine", get(list_my_rooms))
        .route("/api/rooms/quick-match", post(quick_match_room))
        .route("/api/rooms/{code}/join", post(join_room))
        .route("/api/rooms/{code}", patch(update_room).delete(close_room))
        .route("/api/rooms/{code}/ws", get(room_ws))
}

/// Room route error carrying a machine-readable `code` per CONTRACT.md §1
/// without requiring cross-branch edits to `crates/pa-server/src/error.rs`.
struct RoomApiError {
    status: StatusCode,
    code: Cow<'static, str>,
    message: String,
    needs_password: bool,
    retry_after_secs: Option<u64>,
}

impl RoomApiError {
    fn coded(
        status: StatusCode,
        code: impl Into<Cow<'static, str>>,
        message: impl Into<String>,
    ) -> Self {
        Self {
            status,
            code: code.into(),
            message: message.into(),
            needs_password: false,
            retry_after_secs: None,
        }
    }

    fn password_required(code: impl Into<Cow<'static, str>>, message: impl Into<String>) -> Self {
        Self {
            status: StatusCode::UNAUTHORIZED,
            code: code.into(),
            message: message.into(),
            needs_password: true,
            retry_after_secs: None,
        }
    }

    fn rate_limited(
        retry_after_secs: u64,
        code: impl Into<Cow<'static, str>>,
        message: impl Into<String>,
    ) -> Self {
        Self {
            status: StatusCode::TOO_MANY_REQUESTS,
            code: code.into(),
            message: message.into(),
            needs_password: false,
            retry_after_secs: Some(retry_after_secs.max(1)),
        }
    }
}

impl From<AppError> for RoomApiError {
    fn from(err: AppError) -> Self {
        match err {
            AppError::BadRequest(msg) => Self::coded(StatusCode::BAD_REQUEST, "bad_request", msg),
            AppError::Unauthorized(msg) => {
                Self::coded(StatusCode::UNAUTHORIZED, "unauthorized", msg)
            }
            AppError::RoomPasswordRequired(msg) => {
                Self::password_required("room_password_required", msg)
            }
            AppError::Forbidden(msg) => Self::coded(StatusCode::FORBIDDEN, "forbidden", msg),
            AppError::NotFound(msg) => Self::coded(StatusCode::NOT_FOUND, "not_found", msg),
            AppError::NotFoundText => Self::coded(StatusCode::NOT_FOUND, "not_found", "资源不存在"),
            AppError::Conflict(msg) => Self::coded(StatusCode::CONFLICT, "conflict", msg),
            AppError::Gone(msg) => Self::coded(StatusCode::GONE, "room_closed", msg),
            AppError::PayloadTooLarge(msg) => {
                Self::coded(StatusCode::PAYLOAD_TOO_LARGE, "payload_too_large", msg)
            }
            AppError::RangeNotSatisfiable { .. } => Self::coded(
                StatusCode::RANGE_NOT_SATISFIABLE,
                "bad_request",
                "请求范围不合法",
            ),
            AppError::RateLimited { retry_after_secs } => {
                Self::rate_limited(retry_after_secs, "rate_limited", "请求过于频繁，请稍后再试")
            }
            AppError::ServiceUnavailable(msg) => {
                Self::coded(StatusCode::SERVICE_UNAVAILABLE, "unavailable", msg)
            }
            AppError::Internal(internal_msg) => {
                tracing::error!(error = %internal_msg, "internal server error in rooms route");
                Self::coded(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "internal",
                    "服务器内部错误",
                )
            }
            AppError::Coded {
                status,
                code,
                message,
                retry_after_secs,
                ..
            } => Self {
                status,
                code: Cow::Owned(code),
                message,
                needs_password: false,
                retry_after_secs,
            },
        }
    }
}

impl From<pa_storage::StorageError> for RoomApiError {
    fn from(err: pa_storage::StorageError) -> Self {
        Self::from(AppError::from(err))
    }
}

impl IntoResponse for RoomApiError {
    fn into_response(self) -> Response {
        let mut body = json!({
            "error": self.message,
            "code": self.code,
        });
        if self.needs_password {
            body["needsPassword"] = json!(true);
        }
        let mut resp = (self.status, Json(body)).into_response();
        if let Some(secs) = self.retry_after_secs
            && let Ok(val) = HeaderValue::from_str(&secs.to_string())
        {
            resp.headers_mut().insert(header::RETRY_AFTER, val);
        }
        resp
    }
}

type RoomResult<T> = Result<T, RoomApiError>;

struct OptionalPeerIp(Option<IpAddr>);

impl<S> FromRequestParts<S> for OptionalPeerIp
where
    S: Send + Sync,
{
    type Rejection = Infallible;

    async fn from_request_parts(parts: &mut Parts, _state: &S) -> Result<Self, Self::Rejection> {
        let ip = parts
            .extensions
            .get::<ConnectInfo<SocketAddr>>()
            .map(|ci| ci.0.ip());
        Ok(Self(ip))
    }
}

/// Validates the `Origin` header (when present) using the shared `ServerConfig::is_allowed_origin`.
fn check_origin(state: &AppState, headers: &HeaderMap) -> RoomResult<()> {
    let Some(origin_hdr) = headers.get(header::ORIGIN) else {
        return Ok(());
    };
    let origin_str = origin_hdr.to_str().map_err(|_| {
        RoomApiError::coded(StatusCode::FORBIDDEN, "bad_origin", "请求来源不受信任")
    })?;
    let host_str = headers.get(header::HOST).and_then(|v| v.to_str().ok());
    if state.config().is_allowed_origin(origin_str, host_str) {
        return Ok(());
    }
    Err(RoomApiError::coded(
        StatusCode::FORBIDDEN,
        "bad_origin",
        "请求来源不受信任",
    ))
}

async fn is_netplay_enabled(state: &AppState) -> RoomResult<bool> {
    Ok(state.get_setting("netplayEnabled").await? == "1")
}

async fn is_guest_play_enabled(state: &AppState) -> RoomResult<bool> {
    Ok(state.get_setting("guestPlayEnabled").await? == "1")
}

/// Closes all leftover open rooms in PostgreSQL when the server starts up.
/// Must be called once before accepting traffic.
pub async fn close_all_open_rooms_on_startup(state: &AppState) -> AppResult<u64> {
    let res = sqlx::query(
        r#"
        UPDATE rooms
        SET status = 0, closed_at = COALESCE(closed_at, NOW()), updated_at = NOW()
        WHERE status = 1 AND closed_at IS NULL
        "#,
    )
    .execute(state.pool())
    .await
    .map_err(map_sqlx_error)?;
    let affected = res.rows_affected();
    if affected > 0 {
        tracing::info!(closed = affected, "closed leftover open rooms on startup");
    }
    Ok(affected)
}

/// Closes rooms whose host has been offline for more than 10 minutes (both DB and in-memory hub)
/// and prunes expired P2 reservations / idle rate-limiter keys.
pub async fn close_host_offline_rooms(state: &AppState) -> AppResult<u64> {
    let hub = state.room_hub();
    hub.prune_expired_state(Instant::now());

    let candidate_codes: Vec<String> = sqlx::query_scalar(
        r#"
        SELECT code
        FROM rooms
        WHERE status = 1
          AND closed_at IS NULL
          AND host_offline_since IS NOT NULL
          AND host_offline_since <= NOW() - INTERVAL '10 minutes'
        "#,
    )
    .fetch_all(state.pool())
    .await
    .map_err(map_sqlx_error)?;

    let mut closed = 0u64;
    for code in candidate_codes {
        // Double-check live hub state so a just-reconnected host isn't mistakenly evicted.
        if hub.is_host_online(&code) {
            let _ = sqlx::query(
                "UPDATE rooms SET host_offline_since = NULL WHERE code = $1 AND status = 1 AND closed_at IS NULL",
            )
            .bind(&code)
            .execute(state.pool())
            .await;
            continue;
        }
        let res = sqlx::query(
            r#"
            UPDATE rooms
            SET status = 0, closed_at = NOW(), updated_at = NOW()
            WHERE code = $1
              AND status = 1
              AND closed_at IS NULL
              AND host_offline_since IS NOT NULL
              AND host_offline_since <= NOW() - INTERVAL '10 minutes'
            "#,
        )
        .bind(&code)
        .execute(state.pool())
        .await
        .map_err(map_sqlx_error)?;
        if res.rows_affected() > 0 {
            closed += 1;
            hub.close_room(&code, "host-offline-timeout");
            state.notify_room_closed(&code);
        }
    }
    if closed > 0 {
        tracing::info!(closed, "auto-closed rooms with host offline > 10m");
    }
    Ok(closed)
}

/// Closes a room in both PostgreSQL and the in-memory `RoomHub` (for admin routes).
pub async fn admin_force_close_room(
    state: &AppState,
    raw_code: &str,
    reason: &str,
) -> AppResult<bool> {
    let code = raw_code.to_ascii_uppercase();
    let res = sqlx::query(
        r#"
        UPDATE rooms
        SET status = 0, closed_at = NOW(), updated_at = NOW()
        WHERE code = $1 AND status = 1 AND closed_at IS NULL
        "#,
    )
    .bind(&code)
    .execute(state.pool())
    .await
    .map_err(map_sqlx_error)?;
    state.room_hub().close_room(&code, reason);
    state.notify_room_closed(&code);
    Ok(res.rows_affected() > 0)
}

/// Background sweeper task is now registered on `MaintenanceScheduler` in `lib.rs`.

#[derive(Debug, Clone, sqlx::FromRow)]
pub(crate) struct RomForRoomRow {
    pub id: i64,
    pub user_id: i64,
    pub title: String,
    pub platform: String,
    pub rom_is_public: bool,
    pub set_name_normalized: String,
    pub variant_kind: Option<String>,
    pub version_label: Option<String>,
    pub active_build_id: Option<i64>,
    pub thumbnail_sha256: Option<String>,
}

#[derive(Debug, Clone, sqlx::FromRow)]
pub(crate) struct BuildForRoomRow {
    pub id: i64,
    pub core_artifact_id: i64,
    pub content_manifest_sha256: String,
    pub build_fingerprint: String,
    pub static_failure_details_json: Option<Value>,
    pub archive_layout: String,
}

#[derive(Debug, Clone, sqlx::FromRow)]
pub(crate) struct CoreForRoomRow {
    pub core_name: String,
    pub display_version: String,
    pub artifact_fingerprint: String,
}

#[derive(Debug, Clone)]
pub(crate) struct ReadyActiveBuild {
    pub build: BuildForRoomRow,
    pub core: CoreForRoomRow,
    pub publication_mode: &'static str,
}

pub(crate) async fn ready_active_build(
    pool: &PgPool,
    rom: &RomForRoomRow,
    experimental_enabled: bool,
) -> AppResult<Option<ReadyActiveBuild>> {
    let Some(build_id) = rom.active_build_id else {
        return Ok(None);
    };

    let build: Option<BuildForRoomRow> = sqlx::query_as(
        r#"
        SELECT id, core_artifact_id, content_manifest_sha256, build_fingerprint,
               static_failure_details_json, archive_layout
        FROM rom_builds
        WHERE id = $1 AND rom_id = $2 AND static_status = 'complete'
        LIMIT 1
        "#,
    )
    .bind(build_id)
    .bind(rom.id)
    .fetch_optional(pool)
    .await
    .map_err(map_sqlx_error)?;

    let Some(build) = build else {
        return Ok(None);
    };

    let accepted_result: Option<String> = sqlx::query_scalar(
        r#"
        SELECT result
        FROM build_validation_runs
        WHERE rom_build_id = $1 AND acceptance = 'accepted'
        LIMIT 1
        "#,
    )
    .bind(build.id)
    .fetch_optional(pool)
    .await
    .map_err(map_sqlx_error)?;

    let compat_status = compute_compatibility_status("complete", accepted_result.as_deref())?;

    let has_batch_reference = if compat_status == "unverified" {
        sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS(SELECT 1 FROM batch_build_refs WHERE rom_build_id = $1)",
        )
        .bind(build.id)
        .fetch_one(pool)
        .await
        .map_err(map_sqlx_error)?
    } else {
        false
    };

    let is_manual_build = is_manual_build_details(build.static_failure_details_json.as_ref());

    let Some(mode) = publication_mode(PublicationInputs {
        rom_is_public: rom.rom_is_public,
        static_status: "complete",
        compat_status,
        has_batch_reference,
        is_manual_build,
        experimental_enabled,
    }) else {
        return Ok(None);
    };

    let core: Option<CoreForRoomRow> = sqlx::query_as(
        r#"
        SELECT core_name, display_version, artifact_fingerprint
        FROM core_artifacts
        WHERE id = $1
        LIMIT 1
        "#,
    )
    .bind(build.core_artifact_id)
    .fetch_optional(pool)
    .await
    .map_err(map_sqlx_error)?;

    let Some(core) = core else {
        return Ok(None);
    };

    Ok(Some(ReadyActiveBuild {
        build,
        core,
        publication_mode: mode,
    }))
}

#[derive(Debug, Clone, sqlx::FromRow)]
struct JoinedRoomRow {
    id: i64,
    code: String,
    name: String,
    is_public: bool,
    allow_play: bool,
    password_hash: Option<String>,
    password_version: i32,
    status: i16,
    closed_at: Option<DateTime<Utc>>,
    host_user_id: i64,
    host_username: String,
    host_status: i16,
    rom_id: i64,
    rom_build_id: i64,
    created_at: DateTime<Utc>,
    rom_user_id: i64,
    rom_title: String,
    rom_platform: String,
    rom_set_name: String,
    rom_version_label: Option<String>,
    rom_variant_kind: Option<String>,
    rom_is_public: bool,
    rom_status: i16,
    rom_thumbnail_sha256: Option<String>,
    build_fingerprint: String,
    content_manifest_sha256: String,
    archive_layout: String,
    core_name: String,
    core_version: String,
    core_artifact_fingerprint: String,
}

#[derive(Debug, Clone, sqlx::FromRow)]
struct InsertedRoomRow {
    id: i64,
    code: String,
    host_user_id: i64,
    rom_id: i64,
    rom_build_id: i64,
    name: String,
    is_public: bool,
    allow_play: bool,
    password_hash: Option<String>,
    created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, sqlx::FromRow)]
struct RoomLookupRow {
    id: i64,
    host_user_id: i64,
    rom_id: i64,
    name: String,
    is_public: bool,
    allow_play: bool,
    password_hash: Option<String>,
    status: i16,
    closed_at: Option<DateTime<Utc>>,
    rom_is_public: bool,
    rom_status: i16,
}

#[derive(Debug, Clone, sqlx::FromRow)]
struct WsRoomRow {
    host_user_id: i64,
    is_public: bool,
    allow_play: bool,
    password_version: i32,
    closed_at: Option<DateTime<Utc>>,
    status: i16,
    updated_at: DateTime<Utc>,
    rom_user_id: i64,
    rom_is_public: bool,
    rom_status: i16,
    host_status: i16,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct RoomResponse {
    id: i64,
    code: String,
    name: String,
    is_public: bool,
    allow_play: bool,
    has_password: bool,
    host_user_id: i64,
    host_username: String,
    rom_id: i64,
    rom_build_id: i64,
    created_at: DateTime<Utc>,
    rom_user_id: i64,
    rom_title: String,
    rom_platform: String,
    rom_set_name: String,
    rom_version_label: Option<String>,
    rom_variant_kind: Option<String>,
    rom_is_public: bool,
    localized_title: Option<LocalizedTitle>,
    #[serde(skip_serializing_if = "Option::is_none")]
    thumbnail_url: Option<String>,
    build_fingerprint: String,
    content_manifest_sha256: String,
    archive_layout: String,
    core_name: String,
    core_version: String,
    core_artifact_fingerprint: String,
    publication_mode: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    host_online: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    online_count: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    p2_occupied: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    has_vacant_p2: Option<bool>,
}

fn format_thumbnail_url(rom_id: i64, sha: Option<&str>) -> Option<String> {
    sha.map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| format!("/api/roms/{rom_id}/thumbnail?v={s}"))
}

impl JoinedRoomRow {
    fn into_response(
        self,
        publication_mode: Option<&'static str>,
        snapshot: RoomLiveSnapshot,
        allow_private_rom_details: bool,
    ) -> RoomResponse {
        let can_show_rom_details =
            self.rom_status == 1 && (self.rom_is_public || allow_private_rom_details);
        let localized_title = can_show_rom_details
            .then(|| lookup_localized_title(Some(&self.core_name), &self.rom_set_name))
            .flatten();
        let thumbnail_url = can_show_rom_details
            .then(|| format_thumbnail_url(self.rom_id, self.rom_thumbnail_sha256.as_deref()))
            .flatten();
        RoomResponse {
            id: self.id,
            code: self.code,
            name: self.name,
            is_public: self.is_public,
            allow_play: self.allow_play,
            has_password: self.password_hash.is_some(),
            host_user_id: self.host_user_id,
            host_username: self.host_username,
            rom_id: self.rom_id,
            rom_build_id: self.rom_build_id,
            created_at: self.created_at,
            rom_user_id: self.rom_user_id,
            rom_title: self.rom_title,
            rom_platform: self.rom_platform,
            rom_set_name: self.rom_set_name,
            rom_version_label: self.rom_version_label,
            rom_variant_kind: self.rom_variant_kind,
            rom_is_public: self.rom_is_public,
            localized_title,
            thumbnail_url,
            build_fingerprint: self.build_fingerprint.trim().to_string(),
            content_manifest_sha256: self.content_manifest_sha256.trim().to_string(),
            archive_layout: self.archive_layout,
            core_name: self.core_name,
            core_version: self.core_version,
            core_artifact_fingerprint: self.core_artifact_fingerprint.trim().to_string(),
            publication_mode,
            host_online: Some(snapshot.host_online),
            online_count: Some(snapshot.online_count),
            p2_occupied: Some(snapshot.p2_occupied),
            has_vacant_p2: Some(snapshot.has_vacant_p2),
        }
    }
}

const JOINED_ROOM_SELECT: &str = r#"
SELECT
    r.id,
    r.code,
    r.name,
    r.is_public,
    r.allow_play,
    r.password_hash,
    r.password_version,
    r.status,
    r.closed_at,
    r.host_user_id,
    u.username AS host_username,
    u.status AS host_status,
    r.rom_id,
    r.rom_build_id,
    r.created_at,
    rom.user_id AS rom_user_id,
    rom.title AS rom_title,
    rom.platform AS rom_platform,
    rom.set_name_normalized AS rom_set_name,
    rom.version_label AS rom_version_label,
    rom.variant_kind AS rom_variant_kind,
    rom.is_public AS rom_is_public,
    rom.status AS rom_status,
    ta.sha256 AS rom_thumbnail_sha256,
    b.build_fingerprint,
    b.content_manifest_sha256,
    b.archive_layout,
    c.core_name,
    c.display_version AS core_version,
    c.artifact_fingerprint AS core_artifact_fingerprint
FROM rooms r
INNER JOIN users u ON u.id = r.host_user_id
INNER JOIN roms rom ON rom.id = r.rom_id
INNER JOIN rom_builds b ON b.id = r.rom_build_id AND b.rom_id = r.rom_id
INNER JOIN core_artifacts c ON c.id = b.core_artifact_id
LEFT JOIN rom_asset_refs rar ON rar.id = rom.active_thumbnail_ref_id AND rar.rom_id = rom.id
LEFT JOIN assets ta ON ta.id = rar.asset_id AND ta.kind = 'thumbnail'
"#;

#[derive(Debug, Default, Deserialize)]
struct RoomListQuery {
    page: Option<i64>,
    limit: Option<i64>,
    platform: Option<String>,
}

fn normalize_pagination(q: &RoomListQuery) -> (i64, i64, i64) {
    parse_pagination_lenient(q.page, q.limit)
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct RoomsListResponse {
    rooms: Vec<RoomResponse>,
    total: i64,
    page: i64,
    limit: i64,
    has_more: bool,
}

async fn list_public_rooms(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<RoomListQuery>,
) -> RoomResult<Json<RoomsListResponse>> {
    let me = auth::optional_user(&state, &headers).await?;
    if me.is_none() && !is_guest_play_enabled(&state).await? {
        return Err(RoomApiError::coded(
            StatusCode::UNAUTHORIZED,
            "guest_play_disabled",
            "请先登录后再查看联机大厅",
        ));
    }

    let (page, limit, offset) = normalize_pagination(&query);
    let platform_filter = query
        .platform
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());

    let mut count_qb: sqlx::QueryBuilder<sqlx::Postgres> = sqlx::QueryBuilder::new(
        r#"
        SELECT COUNT(*)::BIGINT
        FROM rooms r
        INNER JOIN users u ON u.id = r.host_user_id
        INNER JOIN roms rom ON rom.id = r.rom_id
        WHERE r.status = 1
          AND r.closed_at IS NULL
          AND r.is_public = TRUE
          AND rom.status = 1
          AND rom.is_public = TRUE
          AND u.status = 1
        "#,
    );
    if let Some(p) = platform_filter {
        count_qb.push(" AND rom.platform = ");
        count_qb.push_bind(p);
    }
    let total: i64 = count_qb
        .build_query_scalar()
        .fetch_one(state.pool())
        .await
        .map_err(map_sqlx_error)?;

    let mut qb: sqlx::QueryBuilder<sqlx::Postgres> = sqlx::QueryBuilder::new(JOINED_ROOM_SELECT);
    qb.push(
        " WHERE r.status = 1 AND r.closed_at IS NULL AND r.is_public = TRUE AND rom.status = 1 AND rom.is_public = TRUE AND u.status = 1",
    );
    if let Some(p) = platform_filter {
        qb.push(" AND rom.platform = ");
        qb.push_bind(p);
    }
    qb.push(" ORDER BY r.created_at DESC, r.id DESC LIMIT ");
    qb.push_bind(limit);
    qb.push(" OFFSET ");
    qb.push_bind(offset);

    let rows: Vec<JoinedRoomRow> = qb
        .build_query_as()
        .fetch_all(state.pool())
        .await
        .map_err(map_sqlx_error)?;

    let hub = state.room_hub();
    let rooms: Vec<RoomResponse> = rows
        .into_iter()
        .map(|row| {
            let snapshot = hub.room_snapshot(&row.code, row.allow_play);
            row.into_response(None, snapshot, false)
        })
        .collect();
    let has_more = offset.saturating_add(rooms.len() as i64) < total;

    Ok(Json(RoomsListResponse {
        rooms,
        total,
        page,
        limit,
        has_more,
    }))
}

async fn list_my_rooms(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<RoomListQuery>,
) -> RoomResult<Json<RoomsListResponse>> {
    let me = auth::require_user(&state, &headers).await?;
    let (page, limit, offset) = normalize_pagination(&query);

    let total: i64 = sqlx::query_scalar(
        r#"
        SELECT COUNT(*)::BIGINT
        FROM rooms r
        INNER JOIN roms rom ON rom.id = r.rom_id
        WHERE r.status = 1 AND r.closed_at IS NULL AND r.host_user_id = $1 AND rom.status = 1
        "#,
    )
    .bind(me.id)
    .fetch_one(state.pool())
    .await
    .map_err(map_sqlx_error)?;

    let sql = format!(
        "{JOINED_ROOM_SELECT} WHERE r.status = 1 AND r.closed_at IS NULL AND r.host_user_id = $1 AND rom.status = 1 ORDER BY r.created_at DESC, r.id DESC LIMIT $2 OFFSET $3"
    );
    let rows: Vec<JoinedRoomRow> = sqlx::query_as(&sql)
        .bind(me.id)
        .bind(limit)
        .bind(offset)
        .fetch_all(state.pool())
        .await
        .map_err(map_sqlx_error)?;

    let hub = state.room_hub();
    let rooms: Vec<RoomResponse> = rows
        .into_iter()
        .map(|row| {
            let snapshot = hub.room_snapshot(&row.code, row.allow_play);
            row.into_response(None, snapshot, true)
        })
        .collect();
    let has_more = offset.saturating_add(rooms.len() as i64) < total;

    Ok(Json(RoomsListResponse {
        rooms,
        total,
        page,
        limit,
        has_more,
    }))
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct QuickMatchResponse {
    room: RoomResponse,
    ticket: String,
    reserve_token: String,
}

#[derive(Debug, Serialize)]
struct JoinRoomResponse {
    room: RoomResponse,
    ticket: String,
}

struct ParsedQuickMatch {
    platform: Option<String>,
    rom_id: Option<i64>,
}

fn parse_quick_match_body(body: &Bytes) -> RoomResult<ParsedQuickMatch> {
    if body.iter().all(|b| b.is_ascii_whitespace()) {
        return Ok(ParsedQuickMatch {
            platform: None,
            rom_id: None,
        });
    }

    let bad_req = || RoomApiError::coded(StatusCode::BAD_REQUEST, "bad_request", "参数不合法");
    let val: Value = serde_json::from_slice(body).map_err(|_| bad_req())?;
    if val.is_null() {
        return Ok(ParsedQuickMatch {
            platform: None,
            rom_id: None,
        });
    }
    let Some(obj) = val.as_object() else {
        return Err(bad_req());
    };

    let platform = match obj.get("platform") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) => {
            let trimmed = s.trim();
            if trimmed.is_empty() {
                None
            } else {
                Some(trimmed.to_string())
            }
        }
        Some(_) => return Err(bad_req()),
    };

    let rom_id = match obj.get("romId") {
        None | Some(Value::Null) => None,
        Some(Value::Number(n)) => {
            let id = n.as_i64().ok_or_else(bad_req)?;
            if id > 0 { Some(id) } else { None }
        }
        Some(Value::String(s)) => {
            let trimmed = s.trim();
            if trimmed.is_empty() {
                None
            } else {
                let id = trimmed.parse::<i64>().map_err(|_| bad_req())?;
                if id > 0 { Some(id) } else { None }
            }
        }
        Some(_) => return Err(bad_req()),
    };

    Ok(ParsedQuickMatch { platform, rom_id })
}

async fn quick_match_room(
    State(state): State<AppState>,
    OptionalPeerIp(peer_ip): OptionalPeerIp,
    headers: HeaderMap,
    body: Bytes,
) -> RoomResult<Json<QuickMatchResponse>> {
    check_origin(&state, &headers)?;
    let me = auth::optional_user(&state, &headers).await?;

    let is_admin = me.as_ref().is_some_and(|u| u.role == "admin");
    if !is_netplay_enabled(&state).await? && !is_admin {
        return Err(RoomApiError::coded(
            StatusCode::FORBIDDEN,
            "netplay_disabled",
            "管理员已关闭对战功能",
        ));
    }
    if me.is_none() && !is_guest_play_enabled(&state).await? {
        return Err(RoomApiError::coded(
            StatusCode::UNAUTHORIZED,
            "guest_play_disabled",
            "请先登录后再快速匹配",
        ));
    }

    let my_user_id = me.as_ref().map(|u| u.id);
    let client_ip = state.client_ip(&headers, peer_ip);
    let hub = state.room_hub();
    if let Err(retry_after_secs) = hub.check_quick_match_quota(&client_ip, my_user_id) {
        return Err(RoomApiError::rate_limited(
            retry_after_secs,
            "rate_limited",
            "快速匹配过于频繁，请稍后再试",
        ));
    }

    let filter = parse_quick_match_body(&body)?;
    // Tie guest reservations to client IP (never a rotatable ticket/guest_id) so a guest cannot
    // exhaust all vacant seats by repeatedly matching with fresh identifiers.
    let holder_key = match my_user_id {
        Some(uid) => format!("u:{uid}"),
        None => format!("ip:{client_ip}"),
    };
    hub.release_p2_reservation_for_holder(&holder_key);
    let now_instant = Instant::now();
    // Query candidate rooms directly from RoomHub so older live rooms are never hidden
    // behind a LIMIT 100 slice of stale offline rooms in PostgreSQL.
    let candidate_codes = hub.candidate_rooms_for_quick_match(now_instant);
    if candidate_codes.is_empty() {
        return Err(RoomApiError::coded(
            StatusCode::NOT_FOUND,
            "no_vacant_room",
            "当前暂无在线缺 2P 的公开房间，快去开一间吧",
        ));
    }

    let mut qb: sqlx::QueryBuilder<sqlx::Postgres> = sqlx::QueryBuilder::new(JOINED_ROOM_SELECT);
    qb.push(" WHERE r.code = ANY(");
    qb.push_bind(&candidate_codes);
    qb.push(
        ") AND r.status = 1 AND r.closed_at IS NULL AND r.is_public = TRUE AND r.password_hash IS NULL AND rom.status = 1 AND rom.is_public = TRUE AND u.status = 1",
    );
    if let Some(ref platform) = filter.platform {
        qb.push(" AND rom.platform = ");
        qb.push_bind(platform);
    }
    if let Some(rom_id) = filter.rom_id {
        qb.push(" AND r.rom_id = ");
        qb.push_bind(rom_id);
    }
    qb.push(" ORDER BY r.created_at DESC, r.id DESC");

    let rows: Vec<JoinedRoomRow> = qb
        .build_query_as()
        .fetch_all(state.pool())
        .await
        .map_err(map_sqlx_error)?;

    for row in rows {
        if my_user_id == Some(row.host_user_id) {
            continue;
        }
        let snapshot_before = hub.room_snapshot_at(&row.code, row.allow_play, now_instant);
        if !snapshot_before.host_online || !snapshot_before.has_vacant_p2 {
            continue;
        }
        // Atomically reserve the P2 seat for 15s; on race loss try the next candidate room.
        if let Some(reserve_token) =
            hub.try_reserve_p2_seat_for_holder(&row.code, my_user_id, &holder_key, Instant::now())
        {
            let guest_id = if my_user_id.is_none() {
                Some(generate_guest_id())
            } else {
                None
            };
            let ticket = hub.tickets().issue(
                &row.code,
                row.password_version,
                my_user_id,
                guest_id,
                Some(reserve_token.clone()),
                Utc::now().timestamp(),
            );
            return Ok(Json(QuickMatchResponse {
                room: row.into_response(None, snapshot_before, false),
                ticket,
                reserve_token,
            }));
        }
    }

    Err(RoomApiError::coded(
        StatusCode::NOT_FOUND,
        "no_vacant_room",
        "当前暂无在线缺 2P 的公开房间，快去开一间吧",
    ))
}

struct ParsedCreateRoom {
    name: String,
    rom_id: i64,
    is_public: bool,
    allow_play: bool,
    password: Option<String>,
}

fn parse_create_room_body(body: &Bytes) -> RoomResult<ParsedCreateRoom> {
    let bad_req = || RoomApiError::coded(StatusCode::BAD_REQUEST, "bad_request", "参数不合法");
    let val: Value = serde_json::from_slice(body).map_err(|_| bad_req())?;
    let Some(obj) = val.as_object() else {
        return Err(bad_req());
    };

    let raw_name = obj
        .get("name")
        .and_then(Value::as_str)
        .ok_or_else(bad_req)?;
    let raw_name_chars = raw_name.chars().count();
    let trimmed_name = raw_name.trim();
    if !(1..=60).contains(&raw_name_chars) || trimmed_name.is_empty() {
        return Err(bad_req());
    }

    let rom_id = obj
        .get("romId")
        .and_then(Value::as_i64)
        .filter(|&id| id > 0)
        .ok_or_else(bad_req)?;

    let is_public = match obj.get("isPublic") {
        None => true,
        Some(Value::Bool(b)) => *b,
        Some(_) => return Err(bad_req()),
    };

    let allow_play = match obj.get("allowPlay") {
        None => true,
        Some(Value::Bool(b)) => *b,
        Some(_) => return Err(bad_req()),
    };

    let password = match obj.get("password") {
        None | Some(Value::Null) => None,
        Some(Value::String(pw)) => {
            if pw.chars().count() > 64 {
                return Err(bad_req());
            }
            if pw.is_empty() {
                None
            } else {
                Some(pw.clone())
            }
        }
        Some(_) => return Err(bad_req()),
    };

    Ok(ParsedCreateRoom {
        name: trimmed_name.to_string(),
        rom_id,
        is_public,
        allow_play,
        password,
    })
}

async fn create_room(
    State(state): State<AppState>,
    OptionalPeerIp(peer_ip): OptionalPeerIp,
    headers: HeaderMap,
    body: Bytes,
) -> RoomResult<Json<RoomResponse>> {
    check_origin(&state, &headers)?;
    let me = auth::require_user(&state, &headers).await?;

    if me.role != "admin" && !is_netplay_enabled(&state).await? {
        return Err(RoomApiError::coded(
            StatusCode::FORBIDDEN,
            "netplay_disabled",
            "管理员已关闭对战功能",
        ));
    }

    if let Err(retry_after_secs) = state.room_hub().check_create_room_quota(me.id) {
        return Err(RoomApiError::rate_limited(
            retry_after_secs,
            "rate_limited",
            "建房过于频繁，请稍后再试",
        ));
    }

    let input = parse_create_room_body(&body)?;

    if input.password.is_some() {
        let client_ip = state.client_ip(&headers, peer_ip);
        if let Err(retry_after_secs) = state.inner.auth_limiter.check(&client_ip) {
            return Err(RoomApiError::rate_limited(
                retry_after_secs,
                "rate_limited",
                "请求过于频繁，请稍后再试",
            ));
        }
    }

    let max_open_rooms = if me.role == "admin" {
        MAX_OPEN_ROOMS_PER_ADMIN
    } else {
        MAX_OPEN_ROOMS_PER_USER
    };
    let open_count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*)::BIGINT FROM rooms WHERE host_user_id = $1 AND status = 1 AND closed_at IS NULL",
    )
    .bind(me.id)
    .fetch_one(state.pool())
    .await
    .map_err(map_sqlx_error)?;
    if open_count >= max_open_rooms {
        return Err(RoomApiError::coded(
            StatusCode::CONFLICT,
            "too_many_rooms",
            format!("最多同时开启 {max_open_rooms} 个房间，请先关闭不用的房间"),
        ));
    }

    let rom: Option<RomForRoomRow> = sqlx::query_as(
        r#"
        SELECT rom.id, rom.user_id, rom.title, rom.platform, rom.is_public AS rom_is_public,
               rom.set_name_normalized, rom.variant_kind, rom.version_label,
               rom.active_build_id, ta.sha256 AS thumbnail_sha256
        FROM roms rom
        LEFT JOIN rom_asset_refs rar ON rar.id = rom.active_thumbnail_ref_id AND rar.rom_id = rom.id
        LEFT JOIN assets ta ON ta.id = rar.asset_id AND ta.kind = 'thumbnail'
        WHERE rom.id = $1 AND rom.status = 1
        LIMIT 1
        "#,
    )
    .bind(input.rom_id)
    .fetch_optional(state.pool())
    .await
    .map_err(map_sqlx_error)?;

    let Some(rom) = rom else {
        return Err(RoomApiError::coded(
            StatusCode::NOT_FOUND,
            "not_found",
            "游戏不存在",
        ));
    };

    if rom.user_id != me.id && !rom.rom_is_public && me.role != "admin" {
        return Err(RoomApiError::coded(
            StatusCode::FORBIDDEN,
            "forbidden",
            "无权使用该游戏",
        ));
    }

    if !rom.rom_is_public && input.is_public {
        return Err(RoomApiError::coded(
            StatusCode::BAD_REQUEST,
            "private_rom_public_room",
            "私密游戏不能创建公开房间",
        ));
    }

    let Some(ready) = ready_active_build(
        state.pool(),
        &rom,
        state.config().experimental_unverified_enabled,
    )
    .await?
    else {
        return Err(RoomApiError::coded(
            StatusCode::CONFLICT,
            "conflict",
            "该游戏当前版本尚未通过验证",
        ));
    };

    let password_hash = match input.password {
        Some(pw) => Some(pa_storage::hash_password(pw).await?),
        None => None,
    };

    let mut inserted_opt: Option<InsertedRoomRow> = None;
    for attempt in 0..5 {
        let code = generate_room_code();
        let res: Result<InsertedRoomRow, sqlx::Error> = sqlx::query_as(
            r#"
            INSERT INTO rooms (
                code, host_user_id, rom_id, rom_build_id,
                name, is_public, allow_play, password_hash, host_offline_since
            )
            VALUES ($1, $2, $3, $4, $5, $6, $7, $8, NOW())
            RETURNING id, code, host_user_id, rom_id, rom_build_id,
                      name, is_public, allow_play, password_hash, created_at
            "#,
        )
        .bind(&code)
        .bind(me.id)
        .bind(rom.id)
        .bind(ready.build.id)
        .bind(&input.name)
        .bind(input.is_public)
        .bind(input.allow_play)
        .bind(password_hash.as_deref())
        .fetch_one(state.pool())
        .await;

        match res {
            Ok(row) => {
                inserted_opt = Some(row);
                break;
            }
            Err(sqlx::Error::Database(db_err)) if db_err.is_unique_violation() && attempt < 4 => {
                continue;
            }
            Err(err) => return Err(map_sqlx_error(err).into()),
        }
    }

    let inserted = inserted_opt
        .ok_or_else(|| AppError::Internal("failed to allocate unique room code".into()))?;

    let localized_title =
        lookup_localized_title(Some(&ready.core.core_name), &rom.set_name_normalized);
    let thumbnail_url = format_thumbnail_url(inserted.rom_id, rom.thumbnail_sha256.as_deref());

    // Do NOT pre-insert empty RoomState into RoomHub here; add_peer creates it on demand
    // when the first WebSocket connects, preventing empty-room memory leaks.
    Ok(Json(RoomResponse {
        id: inserted.id,
        code: inserted.code,
        name: inserted.name,
        is_public: inserted.is_public,
        allow_play: inserted.allow_play,
        has_password: inserted.password_hash.is_some(),
        host_user_id: inserted.host_user_id,
        host_username: me.username,
        rom_id: inserted.rom_id,
        rom_build_id: inserted.rom_build_id,
        created_at: inserted.created_at,
        rom_user_id: rom.user_id,
        rom_title: rom.title,
        rom_platform: rom.platform,
        rom_set_name: rom.set_name_normalized,
        rom_version_label: rom.version_label,
        rom_variant_kind: rom.variant_kind,
        rom_is_public: rom.rom_is_public,
        localized_title,
        thumbnail_url,
        build_fingerprint: ready.build.build_fingerprint.trim().to_string(),
        content_manifest_sha256: ready.build.content_manifest_sha256.trim().to_string(),
        archive_layout: ready.build.archive_layout,
        core_name: ready.core.core_name,
        core_version: ready.core.display_version,
        core_artifact_fingerprint: ready.core.artifact_fingerprint.trim().to_string(),
        publication_mode: Some(ready.publication_mode),
        host_online: None,
        online_count: None,
        p2_occupied: None,
        has_vacant_p2: None,
    }))
}

async fn join_room(
    State(state): State<AppState>,
    Path(raw_code): Path<String>,
    OptionalPeerIp(peer_ip): OptionalPeerIp,
    headers: HeaderMap,
    body: Bytes,
) -> RoomResult<Json<JoinRoomResponse>> {
    check_origin(&state, &headers)?;
    let code = raw_code.to_ascii_uppercase();

    let me = auth::optional_user(&state, &headers).await?;
    let is_admin = me.as_ref().is_some_and(|u| u.role == "admin");
    if !is_netplay_enabled(&state).await? && !is_admin {
        return Err(RoomApiError::coded(
            StatusCode::FORBIDDEN,
            "netplay_disabled",
            "管理员已关闭对战功能",
        ));
    }
    if me.is_none() && !is_guest_play_enabled(&state).await? {
        return Err(RoomApiError::coded(
            StatusCode::UNAUTHORIZED,
            "guest_play_disabled",
            "请先登录后再加入房间",
        ));
    }

    let parsed_body = serde_json::from_slice::<Value>(&body).ok();
    let password = parsed_body
        .as_ref()
        .and_then(|v| v.get("password").and_then(Value::as_str))
        .unwrap_or_default()
        .to_string();
    let reserve_token = parsed_body
        .as_ref()
        .and_then(|v| v.get("reserveToken").and_then(Value::as_str))
        .map(str::trim)
        .filter(|s| !s.is_empty() && s.len() <= 128)
        .map(str::to_string);

    let sql = format!("{JOINED_ROOM_SELECT} WHERE r.code = $1 LIMIT 1");
    let row: Option<JoinedRoomRow> = sqlx::query_as(&sql)
        .bind(&code)
        .fetch_optional(state.pool())
        .await
        .map_err(map_sqlx_error)?;

    let Some(row) = row else {
        return Err(RoomApiError::coded(
            StatusCode::NOT_FOUND,
            "room_not_found",
            "房间不存在",
        ));
    };
    if row.closed_at.is_some() || row.status != 1 || row.rom_status != 1 || row.host_status != 1 {
        return Err(RoomApiError::coded(
            StatusCode::GONE,
            "room_closed",
            "房间已关闭",
        ));
    }

    let is_rom_owner_or_admin = me
        .as_ref()
        .is_some_and(|u| u.id == row.rom_user_id || u.role == "admin");
    if !row.rom_is_public
        && !is_rom_owner_or_admin
        && (row.is_public || row.host_user_id != row.rom_user_id)
    {
        return Err(RoomApiError::coded(
            StatusCode::GONE,
            "room_closed",
            "房间已关闭",
        ));
    }

    let is_host_or_admin = me
        .as_ref()
        .is_some_and(|u| u.id == row.host_user_id || u.role == "admin");

    if let Some(hash) = &row.password_hash
        && !is_host_or_admin
    {
        let client_ip = state.client_ip(&headers, peer_ip);
        if let Err(retry_after_secs) = state.inner.auth_limiter.check(&client_ip) {
            return Err(RoomApiError::rate_limited(
                retry_after_secs,
                "rate_limited",
                "请求过于频繁，请稍后再试",
            ));
        }
        if password.is_empty() {
            return Err(RoomApiError::password_required(
                "room_password_required",
                "此房间需要密码",
            ));
        }
        let verified = pa_storage::verify_password(password, hash.clone()).await?;
        if !verified.valid {
            return Err(RoomApiError::password_required(
                "bad_room_password",
                "密码不正确",
            ));
        }
    }

    let user_id = me.as_ref().map(|u| u.id);
    let guest_id = if user_id.is_none() {
        Some(generate_guest_id())
    } else {
        None
    };
    let ticket = state.room_hub().tickets().issue(
        &code,
        row.password_version,
        user_id,
        guest_id,
        reserve_token,
        Utc::now().timestamp(),
    );
    let snapshot = state.room_hub().room_snapshot(&code, row.allow_play);
    let rom_is_public = row.rom_is_public;
    let mut room_resp = row.into_response(None, snapshot, is_host_or_admin);
    if !is_rom_owner_or_admin && !rom_is_public {
        room_resp.rom_title = "好友邀你一起玩".to_string();
    }

    Ok(Json(JoinRoomResponse {
        room: room_resp,
        ticket,
    }))
}

struct ParsedPatchRoom {
    rom_id: Option<i64>,
    name: Option<String>,
    is_public: Option<bool>,
    allow_play: Option<bool>,
    password: Option<Option<String>>,
}

fn parse_patch_room_body(body: &Bytes) -> RoomResult<ParsedPatchRoom> {
    let bad_req = || RoomApiError::coded(StatusCode::BAD_REQUEST, "bad_request", "参数不合法");
    let val: Value = serde_json::from_slice(body).map_err(|_| bad_req())?;
    let Some(obj) = val.as_object() else {
        return Err(bad_req());
    };

    let rom_id = match obj.get("romId") {
        None => None,
        Some(v) => {
            let id = v.as_i64().filter(|&id| id > 0).ok_or_else(bad_req)?;
            Some(id)
        }
    };

    let name = match obj.get("name") {
        None => None,
        Some(v) => {
            let s = v.as_str().ok_or_else(bad_req)?;
            let raw_chars = s.chars().count();
            let trimmed = s.trim();
            if !(1..=60).contains(&raw_chars) || trimmed.is_empty() {
                return Err(bad_req());
            }
            Some(trimmed.to_string())
        }
    };

    let is_public = match obj.get("isPublic") {
        None => None,
        Some(Value::Bool(b)) => Some(*b),
        Some(_) => return Err(bad_req()),
    };

    let allow_play = match obj.get("allowPlay") {
        None => None,
        Some(Value::Bool(b)) => Some(*b),
        Some(_) => return Err(bad_req()),
    };

    let password = match obj.get("password") {
        None => None,
        Some(Value::Null) => Some(None),
        Some(Value::String(pw)) => {
            if pw.chars().count() > 64 {
                return Err(bad_req());
            }
            if pw.is_empty() {
                Some(None)
            } else {
                Some(Some(pw.clone()))
            }
        }
        Some(_) => return Err(bad_req()),
    };

    Ok(ParsedPatchRoom {
        rom_id,
        name,
        is_public,
        allow_play,
        password,
    })
}

async fn update_room(
    State(state): State<AppState>,
    Path(raw_code): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> RoomResult<Json<RoomResponse>> {
    check_origin(&state, &headers)?;
    let me = auth::require_user(&state, &headers).await?;
    let code = raw_code.to_ascii_uppercase();

    let row: Option<RoomLookupRow> = sqlx::query_as(
        r#"
        SELECT r.id, r.host_user_id, r.rom_id, r.name, r.is_public, r.allow_play,
               r.password_hash, r.status, r.closed_at,
               rom.is_public AS rom_is_public, rom.status AS rom_status
        FROM rooms r
        INNER JOIN roms rom ON rom.id = r.rom_id
        WHERE r.code = $1
        LIMIT 1
        "#,
    )
    .bind(&code)
    .fetch_optional(state.pool())
    .await
    .map_err(map_sqlx_error)?;

    let Some(row) = row else {
        return Err(RoomApiError::coded(
            StatusCode::NOT_FOUND,
            "room_not_found",
            "房间不存在",
        ));
    };
    if row.status != 1 || row.closed_at.is_some() || row.rom_status != 1 {
        return Err(RoomApiError::coded(
            StatusCode::GONE,
            "room_closed",
            "房间已关闭",
        ));
    }
    if row.host_user_id != me.id && me.role != "admin" {
        return Err(RoomApiError::coded(
            StatusCode::FORBIDDEN,
            "forbidden",
            "无权修改该房间",
        ));
    }

    let patch = parse_patch_room_body(&body)?;
    if let Some(requested_rom_id) = patch.rom_id
        && requested_rom_id != row.rom_id
    {
        return Err(RoomApiError::coded(
            StatusCode::CONFLICT,
            "conflict",
            "房间游戏和版本已锁定，请关闭后重新建房",
        ));
    }

    let new_is_public = patch.is_public.unwrap_or(row.is_public);
    if new_is_public && !row.rom_is_public {
        return Err(RoomApiError::coded(
            StatusCode::BAD_REQUEST,
            "private_rom_public_room",
            "私密游戏不能设为公开房间",
        ));
    }

    let has_changes = patch.name.is_some()
        || patch.is_public.is_some()
        || patch.allow_play.is_some()
        || patch.password.is_some();

    let allow_play_in_patch = patch.allow_play;
    let password_changed = patch.password.is_some();
    let password_set_or_rotated = matches!(patch.password, Some(Some(_)));

    if has_changes {
        let new_name = patch.name.unwrap_or(row.name);
        let new_allow_play = patch.allow_play.unwrap_or(row.allow_play);
        let new_password_hash = match patch.password {
            None => row.password_hash,
            Some(None) => None,
            Some(Some(pw)) => Some(pa_storage::hash_password(pw).await?),
        };
        let version_delta: i32 = if password_changed { 1 } else { 0 };

        let updated_at_opt: Option<(DateTime<Utc>,)> = sqlx::query_as(
            r#"
            UPDATE rooms
            SET name = $1,
                is_public = $2,
                allow_play = $3,
                password_hash = $4,
                password_version = password_version + $5,
                updated_at = GREATEST(NOW(), updated_at + INTERVAL '1 microsecond')
            WHERE id = $6 AND status = 1 AND closed_at IS NULL
            RETURNING updated_at
            "#,
        )
        .bind(&new_name)
        .bind(new_is_public)
        .bind(new_allow_play)
        .bind(new_password_hash.as_deref())
        .bind(version_delta)
        .bind(row.id)
        .fetch_optional(state.pool())
        .await
        .map_err(map_sqlx_error)?;

        let Some((updated_at,)) = updated_at_opt else {
            return Err(RoomApiError::coded(
                StatusCode::GONE,
                "room_closed",
                "房间已关闭",
            ));
        };

        if let Some(updated_allow_play) = allow_play_in_patch {
            state
                .room_hub()
                .set_room_allow_play(&code, updated_allow_play, Some(updated_at));
        }
        if password_set_or_rotated {
            state.room_hub().kick_non_privileged_peers(
                &code,
                close_code::FORBIDDEN,
                "password-changed",
            );
        }
    }

    let sql = format!("{JOINED_ROOM_SELECT} WHERE r.code = $1 LIMIT 1");
    let joined: JoinedRoomRow = sqlx::query_as(&sql)
        .bind(&code)
        .fetch_one(state.pool())
        .await
        .map_err(map_sqlx_error)?;

    let snapshot = state.room_hub().room_snapshot(&code, joined.allow_play);
    Ok(Json(joined.into_response(None, snapshot, true)))
}

async fn close_room(
    State(state): State<AppState>,
    Path(raw_code): Path<String>,
    headers: HeaderMap,
) -> RoomResult<Json<Value>> {
    check_origin(&state, &headers)?;
    let me = auth::require_user(&state, &headers).await?;
    let code = raw_code.to_ascii_uppercase();

    let row: Option<(i64,)> =
        sqlx::query_as("SELECT host_user_id FROM rooms WHERE code = $1 LIMIT 1")
            .bind(&code)
            .fetch_optional(state.pool())
            .await
            .map_err(map_sqlx_error)?;

    let Some((host_user_id,)) = row else {
        return Err(RoomApiError::coded(
            StatusCode::NOT_FOUND,
            "room_not_found",
            "房间不存在",
        ));
    };

    if host_user_id != me.id && me.role != "admin" {
        return Err(RoomApiError::coded(
            StatusCode::FORBIDDEN,
            "forbidden",
            "无权关闭该房间",
        ));
    }

    sqlx::query(
        "UPDATE rooms SET closed_at = COALESCE(closed_at, NOW()), status = 0, updated_at = NOW() WHERE code = $1",
    )
    .bind(&code)
    .execute(state.pool())
    .await
    .map_err(map_sqlx_error)?;

    state.room_hub().close_room(&code, "room-closed");
    state.notify_room_closed(&code);

    Ok(Json(json!({ "ok": true })))
}

#[derive(Debug, Default, Deserialize)]
struct WsQuery {
    #[serde(rename = "clientId")]
    client_id: Option<String>,
    ticket: Option<String>,
}

async fn room_ws(
    State(state): State<AppState>,
    Path(raw_code): Path<String>,
    Query(query): Query<WsQuery>,
    OptionalPeerIp(peer_ip): OptionalPeerIp,
    headers: HeaderMap,
    ws: WebSocketUpgrade,
) -> RoomResult<Response> {
    check_origin(&state, &headers)?;
    let code = raw_code.to_ascii_uppercase();
    let me = auth::optional_user(&state, &headers).await?;

    let is_admin = me.as_ref().is_some_and(|u| u.role == "admin");
    let netplay_enabled = is_netplay_enabled(&state).await?;
    if !netplay_enabled && !is_admin {
        return Err(RoomApiError::coded(
            StatusCode::FORBIDDEN,
            "netplay_disabled",
            "管理员已关闭对战功能",
        ));
    }
    let guest_play_enabled = is_guest_play_enabled(&state).await?;
    if me.is_none() && !guest_play_enabled {
        return Err(RoomApiError::coded(
            StatusCode::UNAUTHORIZED,
            "guest_play_disabled",
            "请先登录后再连接房间",
        ));
    }

    let client_ip = state.client_ip(&headers, peer_ip);
    let Some(ip_guard) = state.room_hub().try_acquire_ip_slot(&client_ip) else {
        return Err(RoomApiError::rate_limited(
            5,
            "too_many_connections",
            "当前 IP 连接数已达上限",
        ));
    };

    let client_id = query.client_id;
    let ticket = query.ticket;
    Ok(ws
        .max_message_size(MAX_WS_HARD_MESSAGE_BYTES)
        .max_frame_size(MAX_WS_HARD_MESSAGE_BYTES)
        .on_upgrade(move |socket| {
            handle_room_ws(
                socket, state, code, me, client_id, ticket, client_ip, ip_guard,
            )
        }))
}

async fn send_ws_error_and_close_split(
    ws_tx: &mut futures_util::stream::SplitSink<WebSocket, Message>,
    ws_rx: &mut futures_util::stream::SplitStream<WebSocket>,
    reason: &str,
    code: &str,
    ws_close_code: u16,
) {
    let payload = rejection_error_with_code(reason, code);
    let _ = tokio::time::timeout(WS_SEND_TIMEOUT, ws_tx.send(Message::Text(payload.into()))).await;
    let _ = tokio::time::timeout(
        WS_SEND_TIMEOUT,
        ws_tx.send(Message::Close(Some(CloseFrame {
            code: ws_close_code,
            reason: reason.to_string().into(),
        }))),
    )
    .await;
    let _ = tokio::time::timeout(Duration::from_millis(500), ws_tx.flush()).await;
    // Briefly drain already-buffered inbound frames so closing the TCP socket on Windows
    // does not emit a RST that discards the just-sent Close(4008) frame before the client reads it.
    let deadline = Instant::now() + Duration::from_millis(500);
    let mut drained = 0usize;
    while drained < 256 {
        let now = Instant::now();
        if now >= deadline {
            break;
        }
        match tokio::time::timeout(deadline - now, ws_rx.next()).await {
            Ok(Some(Ok(Message::Close(_)))) | Ok(Some(Err(_))) | Ok(None) | Err(_) => break,
            Ok(Some(Ok(_))) => drained += 1,
        }
    }
    let _ = tokio::time::timeout(Duration::from_millis(200), ws_tx.close()).await;
}

fn is_ws_message_too_large_error(err: &axum::Error) -> bool {
    let msg = err.to_string().to_ascii_lowercase();
    msg.contains("message too long")
        || msg.contains("space limit exceeded")
        || msg.contains("frame too large")
}

async fn send_ws_error_and_close(
    socket: &mut WebSocket,
    reason: &str,
    code: &str,
    ws_close_code: u16,
) {
    let payload = rejection_error_with_code(reason, code);
    let _ = tokio::time::timeout(WS_SEND_TIMEOUT, socket.send(Message::Text(payload.into()))).await;
    let _ = tokio::time::timeout(
        WS_SEND_TIMEOUT,
        socket.send(Message::Close(Some(CloseFrame {
            code: ws_close_code,
            reason: reason.to_string().into(),
        }))),
    )
    .await;
    let _ = tokio::time::timeout(Duration::from_millis(500), socket.flush()).await;
}

#[allow(clippy::too_many_arguments)]
async fn handle_room_ws(
    mut socket: WebSocket,
    state: AppState,
    code: String,
    me: Option<AuthenticatedUser>,
    client_id: Option<String>,
    ticket_raw: Option<String>,
    client_ip: String,
    _ip_guard: IpConnGuard,
) {
    // Subscribe BEFORE querying DB so any concurrent close_room() is guaranteed to notify us.
    let mut room_close_rx = state.subscribe_room_close(&code);

    let room_row: Result<Option<WsRoomRow>, sqlx::Error> = sqlx::query_as(
        r#"
        SELECT r.host_user_id, r.is_public, r.allow_play, r.password_version, r.closed_at,
               r.status, r.updated_at, rom.user_id AS rom_user_id,
               rom.is_public AS rom_is_public, rom.status AS rom_status,
               u.status AS host_status
        FROM rooms r
        INNER JOIN roms rom ON rom.id = r.rom_id
        INNER JOIN users u ON u.id = r.host_user_id
        WHERE r.code = $1
        LIMIT 1
        "#,
    )
    .bind(&code)
    .fetch_optional(state.pool())
    .await;

    let room = match room_row {
        Ok(Some(r)) => r,
        Ok(None) => {
            send_ws_error_and_close(
                &mut socket,
                "room-not-found",
                "room_not_found",
                close_code::ROOM_CLOSED,
            )
            .await;
            state.prune_room_close_channel_if_idle(&code);
            return;
        }
        Err(err) => {
            tracing::error!(error = %err, room = %code, "failed to query room on WS connect");
            send_ws_error_and_close(
                &mut socket,
                "internal",
                "internal",
                close_code::INTERNAL_ERROR,
            )
            .await;
            state.prune_room_close_channel_if_idle(&code);
            return;
        }
    };

    let is_rom_owner_or_admin = me
        .as_ref()
        .is_some_and(|u| u.id == room.rom_user_id || u.role == "admin");
    if room.status != 1
        || room.closed_at.is_some()
        || room.rom_status != 1
        || room.host_status != 1
        || (!room.rom_is_public
            && !is_rom_owner_or_admin
            && (room.is_public || room.host_user_id != room.rom_user_id))
    {
        send_ws_error_and_close(
            &mut socket,
            "room-closed",
            "room_closed",
            close_code::ROOM_CLOSED,
        )
        .await;
        state.prune_room_close_channel_if_idle(&code);
        return;
    }

    let is_host_or_admin = me
        .as_ref()
        .is_some_and(|u| u.id == room.host_user_id || u.role == "admin");
    let is_admin = me.as_ref().is_some_and(|u| u.role == "admin");

    // Non-host, non-admin connections (including passwordless rooms) MUST present a valid HMAC ticket.
    let mut guest_id: Option<String> = None;
    let mut reserve_token: Option<String> = None;
    if !is_host_or_admin {
        let Some(ref raw_ticket) = ticket_raw else {
            send_ws_error_and_close(
                &mut socket,
                "ticket-required",
                "invalid_ticket",
                close_code::INVALID_TICKET,
            )
            .await;
            state.prune_room_close_channel_if_idle(&code);
            return;
        };
        let claims =
            match state
                .room_hub()
                .tickets()
                .verify(raw_ticket, &code, Utc::now().timestamp())
            {
                Ok(c) => c,
                Err(TicketError::Expired) => {
                    send_ws_error_and_close(
                        &mut socket,
                        "ticket-expired",
                        "invalid_ticket",
                        close_code::INVALID_TICKET,
                    )
                    .await;
                    state.prune_room_close_channel_if_idle(&code);
                    return;
                }
                Err(_) => {
                    send_ws_error_and_close(
                        &mut socket,
                        "invalid-ticket",
                        "invalid_ticket",
                        close_code::INVALID_TICKET,
                    )
                    .await;
                    state.prune_room_close_channel_if_idle(&code);
                    return;
                }
            };
        if claims.password_version != room.password_version {
            send_ws_error_and_close(
                &mut socket,
                "password-changed",
                "password_changed",
                close_code::FORBIDDEN,
            )
            .await;
            state.prune_room_close_channel_if_idle(&code);
            return;
        }
        let caller_user_id = me.as_ref().map(|u| u.id);
        if claims.user_id != caller_user_id {
            send_ws_error_and_close(
                &mut socket,
                "ticket-identity-mismatch",
                "invalid_ticket",
                close_code::INVALID_TICKET,
            )
            .await;
            state.prune_room_close_channel_if_idle(&code);
            return;
        }
        if claims.user_id.is_none() {
            match is_guest_play_enabled(&state).await {
                Ok(true) => {}
                Ok(false) => {
                    send_ws_error_and_close(
                        &mut socket,
                        "guest-play-disabled",
                        "guest_play_disabled",
                        close_code::FORBIDDEN,
                    )
                    .await;
                    state.prune_room_close_channel_if_idle(&code);
                    return;
                }
                Err(err) => {
                    tracing::error!(
                        code = %err.code,
                        error = %err.message,
                        room = %code,
                        "failed to read guestPlayEnabled setting on WS connect"
                    );
                    send_ws_error_and_close(
                        &mut socket,
                        "internal",
                        "internal",
                        close_code::INTERNAL_ERROR,
                    )
                    .await;
                    state.prune_room_close_channel_if_idle(&code);
                    return;
                }
            }
        }
        guest_id = claims.guest_id;
        reserve_token = claims.reserve_token;
    }

    // Issue short-lived Coturn credentials only to authenticated users or valid ticket holders,
    // strictly rate-limited per IP and per user/guest identity.
    let ice_servers = if let Some(turn) = &state.config().turn {
        let (who, subject_key) = if let Some(ref u) = me {
            (u.id.to_string(), format!("u:{}", u.id))
        } else if let Some(ref gid) = guest_id {
            let short: String = gid.chars().take(12).collect();
            (format!("g-{short}"), format!("g:{gid}"))
        } else {
            // Unreachable because non-host/admin requires a valid ticket
            ("anon".to_string(), format!("ip:{client_ip}"))
        };
        if state.room_hub().check_turn_quota(&client_ip, &subject_key) {
            let subject = format!("room-{code}-{who}");
            turn.issue_ice_servers(&subject, Utc::now().timestamp())
        } else {
            tracing::warn!(room = %code, ip = %client_ip, "TURN credential quota exceeded; omitting TURN servers");
            Vec::new()
        }
    } else {
        Vec::new()
    };

    let caller_is_host_user = me.as_ref().is_some_and(|u| u.id == room.host_user_id);
    let peer_user = me.map(|u| PeerUser {
        id: u.id,
        username: u.username,
    });

    let added = state.room_hub().add_peer(
        &code,
        AddPeerOptions {
            host_user_id: room.host_user_id,
            allow_play: room.allow_play,
            config_updated_at: Some(room.updated_at),
            user: peer_user,
            is_admin,
            guest_id,
            client_id,
            reserve_token,
            ice_servers,
        },
    );

    let (peer_id, mut peer_ch) = match added {
        Ok(pair) => pair,
        Err(AddPeerError::RoomFull) => {
            send_ws_error_and_close(&mut socket, "room-full", "room_full", close_code::ROOM_FULL)
                .await;
            state.prune_room_close_channel_if_idle(&code);
            return;
        }
    };

    if caller_is_host_user && state.room_hub().is_host_online(&code) {
        let pool = state.pool().clone();
        let code_cl = code.clone();
        tokio::spawn(async move {
            let _ = sqlx::query(
                "UPDATE rooms SET host_offline_since = NULL WHERE code = $1 AND status = 1 AND closed_at IS NULL",
            )
            .bind(&code_cl)
            .execute(&pool)
            .await;
        });
    }

    let (mut ws_tx, mut ws_rx) = socket.split();
    let mut ping_interval = tokio::time::interval(WS_PING_INTERVAL);
    ping_interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    // Consume the immediate first tick so the first ping fires after 20s.
    ping_interval.tick().await;
    let mut last_activity = Instant::now();
    let mut msg_limiter = TokenBucket::new(WS_MSG_RATE_PER_SEC, WS_MSG_BURST);

    loop {
        tokio::select! {
            biased;
            _ = room_close_rx.recv() => {
                let closed_json = json!({ "type": "room-closed" }).to_string();
                let _ = tokio::time::timeout(WS_SEND_TIMEOUT, ws_tx.send(Message::Text(closed_json.into()))).await;
                let _ = tokio::time::timeout(
                    WS_SEND_TIMEOUT,
                    ws_tx.send(Message::Close(Some(CloseFrame {
                        code: close_code::ROOM_CLOSED,
                        reason: "room-closed".into(),
                    }))),
                ).await;
                let _ = tokio::time::timeout(Duration::from_millis(500), ws_tx.flush()).await;
                break;
            }
            notice = &mut peer_ch.close_rx => {
                if let Ok(n) = notice {
                    if let Some(final_text) = n.final_text {
                        let _ = tokio::time::timeout(WS_SEND_TIMEOUT, ws_tx.send(Message::Text(final_text.into()))).await;
                    }
                    let _ = tokio::time::timeout(
                        WS_SEND_TIMEOUT,
                        ws_tx.send(Message::Close(Some(CloseFrame {
                            code: n.code,
                            reason: n.reason.into(),
                        }))),
                    ).await;
                    let _ = tokio::time::timeout(Duration::from_millis(500), ws_tx.flush()).await;
                }
                break;
            }
            cmd = peer_ch.text_rx.recv() => {
                match cmd {
                    Some(OutboundWs::Text(t)) => {
                        match tokio::time::timeout(WS_SEND_TIMEOUT, ws_tx.send(Message::Text(t.into()))).await {
                            Ok(Ok(())) => {}
                            Ok(Err(_)) | Err(_) => break,
                        }
                    }
                    None => break,
                }
            }
            _ = ping_interval.tick() => {
                if last_activity.elapsed() >= WS_PONG_TIMEOUT {
                    let _ = tokio::time::timeout(WS_SEND_TIMEOUT, ws_tx.send(Message::Close(None))).await;
                    break;
                }
                match tokio::time::timeout(WS_SEND_TIMEOUT, ws_tx.send(Message::Ping(Bytes::new()))).await {
                    Ok(Ok(())) => {}
                    Ok(Err(_)) | Err(_) => break,
                }
            }
            incoming = ws_rx.next() => {
                match incoming {
                    Some(Ok(Message::Text(t))) => {
                        last_activity = Instant::now();
                        if t.len() > MAX_WS_MESSAGE_BYTES {
                            send_ws_error_and_close_split(
                                &mut ws_tx,
                                &mut ws_rx,
                                "message-too-large",
                                "payload_too_large",
                                close_code::RATE_LIMITED,
                            )
                            .await;
                            break;
                        }
                        if msg_limiter.try_consume().is_err() {
                            send_ws_error_and_close_split(
                                &mut ws_tx,
                                &mut ws_rx,
                                "rate-limited",
                                "rate_limited",
                                close_code::RATE_LIMITED,
                            )
                            .await;
                            break;
                        }
                        if state.room_hub().handle_client_text(&code, &peer_id, &t)
                            == HandleMessageOutcome::Leave
                        {
                            break;
                        }
                    }
                    Some(Ok(Message::Binary(b))) => {
                        last_activity = Instant::now();
                        if b.len() > MAX_WS_MESSAGE_BYTES {
                            send_ws_error_and_close_split(
                                &mut ws_tx,
                                &mut ws_rx,
                                "message-too-large",
                                "payload_too_large",
                                close_code::RATE_LIMITED,
                            )
                            .await;
                            break;
                        }
                    }
                    Some(Ok(Message::Pong(_))) | Some(Ok(Message::Ping(_))) => {
                        last_activity = Instant::now();
                    }
                    Some(Err(err)) => {
                        if is_ws_message_too_large_error(&err) {
                            send_ws_error_and_close_split(
                                &mut ws_tx,
                                &mut ws_rx,
                                "message-too-large",
                                "payload_too_large",
                                close_code::RATE_LIMITED,
                            )
                            .await;
                        }
                        break;
                    }
                    Some(Ok(Message::Close(_))) | None => {
                        break;
                    }
                }
            }
        }
    }

    drop(room_close_rx);
    let rm = state.room_hub().remove_peer(&code, &peer_id);
    state.prune_room_close_channel_if_idle(&code);

    if rm.was_host && !rm.host_still_online && !state.room_hub().is_host_online(&code) {
        let _ = sqlx::query(
            "UPDATE rooms SET host_offline_since = NOW(), updated_at = NOW() WHERE code = $1 AND status = 1 AND closed_at IS NULL",
        )
        .bind(&code)
        .execute(state.pool())
        .await;
    }
}
