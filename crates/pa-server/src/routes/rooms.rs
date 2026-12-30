use std::convert::Infallible;
use std::net::{IpAddr, SocketAddr};

use axum::Json;
use axum::Router;
use axum::body::Bytes;
use axum::extract::ws::{CloseFrame, Message, WebSocket, WebSocketUpgrade};
use axum::extract::{ConnectInfo, FromRequestParts, Path, Query, State};
use axum::response::Response;
use axum::routing::{get, patch, post};
use chrono::{DateTime, Utc};
use futures_util::{SinkExt, StreamExt};
use http::HeaderMap;
use http::request::Parts;
use pa_core::fingerprint::compute_compatibility_status;
use pa_core::policy::{
    PublicationInputs, generate_room_code, is_manual_build_details, publication_mode,
};
use pa_netplay::{OutboundWs, PeerUser, RoomLiveSnapshot};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::PgPool;

use crate::auth;
use crate::cookie::extract_client_ip_with_hops;
use crate::error::{AppError, AppResult};
use crate::state::{AppState, AuthenticatedUser, map_sqlx_error};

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

#[derive(Debug, Clone, sqlx::FromRow)]
pub(crate) struct RomForRoomRow {
    pub id: i64,
    pub user_id: i64,
    pub title: String,
    pub platform: String,
    pub is_public: bool,
    pub set_name_normalized: String,
    pub variant_kind: Option<String>,
    pub version_label: Option<String>,
    pub active_build_id: Option<i64>,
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
        rom_is_public: rom.is_public,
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
    status: i16,
    closed_at: Option<DateTime<Utc>>,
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
}

#[derive(Debug, Clone, sqlx::FromRow)]
struct WsRoomRow {
    host_user_id: i64,
    allow_play: bool,
    password_hash: Option<String>,
    closed_at: Option<DateTime<Utc>>,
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

impl JoinedRoomRow {
    fn into_response(
        self,
        publication_mode: Option<&'static str>,
        snapshot: RoomLiveSnapshot,
    ) -> RoomResponse {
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
    r.status,
    r.closed_at,
    r.host_user_id,
    u.username AS host_username,
    r.rom_id,
    r.rom_build_id,
    r.created_at,
    rom.user_id AS rom_user_id,
    rom.title AS rom_title,
    rom.platform AS rom_platform,
    rom.set_name_normalized AS rom_set_name,
    rom.version_label AS rom_version_label,
    rom.variant_kind AS rom_variant_kind,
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
"#;

#[derive(Debug, Serialize)]
struct RoomsListResponse {
    rooms: Vec<RoomResponse>,
}

async fn list_public_rooms(State(state): State<AppState>) -> AppResult<Json<RoomsListResponse>> {
    let sql = format!(
        "{JOINED_ROOM_SELECT} WHERE r.status = 1 AND r.closed_at IS NULL AND r.is_public = TRUE ORDER BY r.created_at DESC, r.id DESC"
    );
    let rows: Vec<JoinedRoomRow> = sqlx::query_as(&sql)
        .fetch_all(state.pool())
        .await
        .map_err(map_sqlx_error)?;

    let hub = state.room_hub();
    let rooms = rows
        .into_iter()
        .map(|row| {
            let snapshot = hub.room_snapshot(&row.code, row.allow_play);
            row.into_response(None, snapshot)
        })
        .collect();

    Ok(Json(RoomsListResponse { rooms }))
}

async fn list_my_rooms(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> AppResult<Json<RoomsListResponse>> {
    let me = auth::require_user(&state, &headers).await?;

    let sql = format!(
        "{JOINED_ROOM_SELECT} WHERE r.status = 1 AND r.closed_at IS NULL AND r.host_user_id = $1 ORDER BY r.created_at DESC, r.id DESC"
    );
    let rows: Vec<JoinedRoomRow> = sqlx::query_as(&sql)
        .bind(me.id)
        .fetch_all(state.pool())
        .await
        .map_err(map_sqlx_error)?;

    let hub = state.room_hub();
    let rooms = rows
        .into_iter()
        .map(|row| {
            let snapshot = hub.room_snapshot(&row.code, row.allow_play);
            row.into_response(None, snapshot)
        })
        .collect();

    Ok(Json(RoomsListResponse { rooms }))
}

#[derive(Debug, Serialize)]
struct QuickMatchResponse {
    room: RoomResponse,
}

struct ParsedQuickMatch {
    platform: Option<String>,
    rom_id: Option<i64>,
}

fn parse_quick_match_body(body: &Bytes) -> AppResult<ParsedQuickMatch> {
    if body.iter().all(|b| b.is_ascii_whitespace()) {
        return Ok(ParsedQuickMatch {
            platform: None,
            rom_id: None,
        });
    }

    let bad_req = || AppError::BadRequest("参数不合法".into());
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
    headers: HeaderMap,
    body: Bytes,
) -> AppResult<Json<QuickMatchResponse>> {
    let me = auth::optional_user(&state, &headers).await?;

    if state.get_setting("netplayEnabled").await? != "1"
        && me.as_ref().map(|u| u.role.as_str()) != Some("admin")
    {
        return Err(AppError::Forbidden("管理员已关闭对战功能".into()));
    }

    let filter = parse_quick_match_body(&body)?;

    let mut qb: sqlx::QueryBuilder<sqlx::Postgres> = sqlx::QueryBuilder::new(JOINED_ROOM_SELECT);
    qb.push(
        " WHERE r.status = 1 AND r.closed_at IS NULL AND r.is_public = TRUE AND r.password_hash IS NULL",
    );
    if let Some(ref platform) = filter.platform {
        qb.push(" AND rom.platform = ");
        qb.push_bind(platform);
    }
    if let Some(rom_id) = filter.rom_id {
        qb.push(" AND r.rom_id = ");
        qb.push_bind(rom_id);
    }
    qb.push(" ORDER BY r.created_at DESC, r.id DESC LIMIT 100");

    let rows: Vec<JoinedRoomRow> = qb
        .build_query_as()
        .fetch_all(state.pool())
        .await
        .map_err(map_sqlx_error)?;

    let hub = state.room_hub();
    let my_user_id = me.as_ref().map(|u| u.id);

    let mut best: Option<(u8, JoinedRoomRow, RoomLiveSnapshot)> = None;
    for row in rows {
        let snapshot = hub.room_snapshot(&row.code, row.allow_play);
        if my_user_id == Some(row.host_user_id) && snapshot.online_count <= 1 {
            continue;
        }

        let tier: u8 = if snapshot.host_online && snapshot.has_vacant_p2 {
            0
        } else if !snapshot.host_online && snapshot.has_vacant_p2 {
            1
        } else if snapshot.host_online {
            2
        } else {
            3
        };

        let should_replace = match &best {
            None => true,
            Some((best_tier, best_row, _)) => {
                (
                    tier,
                    std::cmp::Reverse(row.created_at),
                    std::cmp::Reverse(row.id),
                ) < (
                    *best_tier,
                    std::cmp::Reverse(best_row.created_at),
                    std::cmp::Reverse(best_row.id),
                )
            }
        };
        if should_replace {
            best = Some((tier, row, snapshot));
        }
    }

    let Some((_, row, snapshot)) = best else {
        return Err(AppError::NotFound(
            "当前暂无可直接加入的公开房间，快去开一间吧".into(),
        ));
    };

    Ok(Json(QuickMatchResponse {
        room: row.into_response(None, snapshot),
    }))
}

struct ParsedCreateRoom {
    name: String,
    rom_id: i64,
    is_public: bool,
    allow_play: bool,
    password: Option<String>,
}

fn parse_create_room_body(body: &Bytes) -> AppResult<ParsedCreateRoom> {
    let bad_req = || AppError::BadRequest("参数不合法".into());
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
    headers: HeaderMap,
    body: Bytes,
) -> AppResult<Json<RoomResponse>> {
    let me = auth::require_user(&state, &headers).await?;

    if me.role != "admin" && state.get_setting("netplayEnabled").await? != "1" {
        return Err(AppError::Forbidden("管理员已关闭对战功能".into()));
    }

    let input = parse_create_room_body(&body)?;

    let rom: Option<RomForRoomRow> = sqlx::query_as(
        r#"
        SELECT id, user_id, title, platform, is_public, set_name_normalized,
               variant_kind, version_label, active_build_id
        FROM roms
        WHERE id = $1 AND status = 1
        LIMIT 1
        "#,
    )
    .bind(input.rom_id)
    .fetch_optional(state.pool())
    .await
    .map_err(map_sqlx_error)?;

    let Some(rom) = rom else {
        return Err(AppError::NotFound("ROM 不存在".into()));
    };

    if rom.user_id != me.id && !rom.is_public && me.role != "admin" {
        return Err(AppError::Forbidden("无权使用该 ROM".into()));
    }

    let Some(ready) = ready_active_build(
        state.pool(),
        &rom,
        state.config().experimental_unverified_enabled,
    )
    .await?
    else {
        return Err(AppError::Conflict("ROM 当前构建尚未通过验证".into()));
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
                name, is_public, allow_play, password_hash
            )
            VALUES ($1, $2, $3, $4, $5, $6, $7, $8)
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
            Err(err) => return Err(map_sqlx_error(err)),
        }
    }

    let inserted = inserted_opt
        .ok_or_else(|| AppError::Internal("failed to allocate unique room code".into()))?;

    state
        .room_hub()
        .ensure_room(&inserted.code, me.id, inserted.allow_play);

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
) -> AppResult<Json<RoomResponse>> {
    let code = raw_code.to_ascii_uppercase();
    let password = serde_json::from_slice::<Value>(&body)
        .ok()
        .and_then(|v| v.get("password").and_then(Value::as_str).map(str::to_owned))
        .unwrap_or_default();

    let sql = format!("{JOINED_ROOM_SELECT} WHERE r.code = $1 LIMIT 1");
    let row: Option<JoinedRoomRow> = sqlx::query_as(&sql)
        .bind(&code)
        .fetch_optional(state.pool())
        .await
        .map_err(map_sqlx_error)?;

    let Some(row) = row else {
        return Err(AppError::NotFound("房间不存在或已关闭".into()));
    };
    if row.closed_at.is_some() || row.status != 1 {
        return Err(AppError::NotFound("房间不存在或已关闭".into()));
    }

    let me = auth::optional_user(&state, &headers).await?;
    let is_host_or_admin = me
        .as_ref()
        .is_some_and(|u| u.id == row.host_user_id || u.role == "admin");

    if let Some(hash) = &row.password_hash {
        if !is_host_or_admin {
            let client_ip = extract_client_ip_with_hops(
                &headers,
                peer_ip,
                state.config().trust_proxy_headers,
                state.config().trusted_proxy_hops,
            );
            if let Err(retry_after_secs) = state.inner.auth_limiter.check(&client_ip) {
                return Err(AppError::RateLimited { retry_after_secs });
            }
            if password.is_empty() {
                return Err(AppError::RoomPasswordRequired("此房间需要密码".into()));
            }
            let verified = pa_storage::verify_password(password, hash.clone()).await?;
            if !verified.valid {
                return Err(AppError::RoomPasswordRequired("密码不正确".into()));
            }
        }
    }

    let snapshot = state.room_hub().room_snapshot(&code, row.allow_play);

    Ok(Json(row.into_response(None, snapshot)))
}

struct ParsedPatchRoom {
    rom_id: Option<i64>,
    name: Option<String>,
    is_public: Option<bool>,
    allow_play: Option<bool>,
    password: Option<Option<String>>,
}

fn parse_patch_room_body(body: &Bytes) -> AppResult<ParsedPatchRoom> {
    let bad_req = || AppError::BadRequest("参数不合法".into());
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
) -> AppResult<Json<RoomResponse>> {
    let me = auth::require_user(&state, &headers).await?;
    let code = raw_code.to_ascii_uppercase();

    let row: Option<RoomLookupRow> = sqlx::query_as(
        r#"
        SELECT id, host_user_id, rom_id, name, is_public, allow_play,
               password_hash, status, closed_at
        FROM rooms
        WHERE code = $1
        LIMIT 1
        "#,
    )
    .bind(&code)
    .fetch_optional(state.pool())
    .await
    .map_err(map_sqlx_error)?;

    let Some(row) = row else {
        return Err(AppError::NotFound("房间不存在".into()));
    };
    if row.status != 1 {
        return Err(AppError::NotFound("房间不存在".into()));
    }
    if row.closed_at.is_some() {
        return Err(AppError::Gone("房间已关闭".into()));
    }
    if row.host_user_id != me.id && me.role != "admin" {
        return Err(AppError::Forbidden("无权修改该房间".into()));
    }

    let patch = parse_patch_room_body(&body)?;
    if let Some(requested_rom_id) = patch.rom_id {
        if requested_rom_id != row.rom_id {
            return Err(AppError::Conflict(
                "房间游戏和版本已锁定，请关闭后重新建房".into(),
            ));
        }
    }

    let has_changes = patch.name.is_some()
        || patch.is_public.is_some()
        || patch.allow_play.is_some()
        || patch.password.is_some();

    let allow_play_in_patch = patch.allow_play;

    if has_changes {
        let new_name = patch.name.unwrap_or(row.name);
        let new_is_public = patch.is_public.unwrap_or(row.is_public);
        let new_allow_play = patch.allow_play.unwrap_or(row.allow_play);
        let new_password_hash = match patch.password {
            None => row.password_hash,
            Some(None) => None,
            Some(Some(pw)) => Some(pa_storage::hash_password(pw).await?),
        };

        sqlx::query(
            r#"
            UPDATE rooms
            SET name = $1,
                is_public = $2,
                allow_play = $3,
                password_hash = $4,
                updated_at = NOW()
            WHERE id = $5
            "#,
        )
        .bind(&new_name)
        .bind(new_is_public)
        .bind(new_allow_play)
        .bind(new_password_hash.as_deref())
        .bind(row.id)
        .execute(state.pool())
        .await
        .map_err(map_sqlx_error)?;

        if let Some(updated_allow_play) = allow_play_in_patch {
            state
                .room_hub()
                .set_room_allow_play(&code, updated_allow_play);
        }
    }

    let sql = format!("{JOINED_ROOM_SELECT} WHERE r.code = $1 LIMIT 1");
    let joined: JoinedRoomRow = sqlx::query_as(&sql)
        .bind(&code)
        .fetch_one(state.pool())
        .await
        .map_err(map_sqlx_error)?;

    let snapshot = state.room_hub().room_snapshot(&code, joined.allow_play);
    Ok(Json(joined.into_response(None, snapshot)))
}

async fn close_room(
    State(state): State<AppState>,
    Path(raw_code): Path<String>,
    headers: HeaderMap,
) -> AppResult<Json<Value>> {
    let me = auth::require_user(&state, &headers).await?;
    let code = raw_code.to_ascii_uppercase();

    let row: Option<(i64,)> =
        sqlx::query_as("SELECT host_user_id FROM rooms WHERE code = $1 LIMIT 1")
            .bind(&code)
            .fetch_optional(state.pool())
            .await
            .map_err(map_sqlx_error)?;

    let Some((host_user_id,)) = row else {
        return Err(AppError::NotFound("房间不存在".into()));
    };

    if host_user_id != me.id && me.role != "admin" {
        return Err(AppError::Forbidden("无权关闭该房间".into()));
    }

    sqlx::query(
        "UPDATE rooms SET closed_at = NOW(), status = 0, updated_at = NOW() WHERE code = $1",
    )
    .bind(&code)
    .execute(state.pool())
    .await
    .map_err(map_sqlx_error)?;

    state.notify_room_closed(&code);

    Ok(Json(json!({ "ok": true })))
}

#[derive(Debug, Default, Deserialize)]
struct WsQuery {
    password: Option<String>,
    #[serde(rename = "clientId")]
    client_id: Option<String>,
}

async fn room_ws(
    State(state): State<AppState>,
    Path(raw_code): Path<String>,
    Query(query): Query<WsQuery>,
    headers: HeaderMap,
    ws: WebSocketUpgrade,
) -> AppResult<Response> {
    let code = raw_code.to_ascii_uppercase();
    let me = auth::optional_user(&state, &headers).await?;

    let netplay_enabled = state.get_setting("netplayEnabled").await? == "1";
    let is_admin = me.as_ref().is_some_and(|u| u.role == "admin");

    let mut room_meta: Option<WsRoomRow> = None;
    let reject_reason: Option<&'static str> = if !netplay_enabled && !is_admin {
        Some("netplay-disabled")
    } else {
        let row: Option<WsRoomRow> = sqlx::query_as(
            r#"
            SELECT host_user_id, allow_play, password_hash, closed_at
            FROM rooms
            WHERE code = $1 AND status = 1
            LIMIT 1
            "#,
        )
        .bind(&code)
        .fetch_optional(state.pool())
        .await
        .map_err(map_sqlx_error)?;

        match row {
            None => Some("room-not-found"),
            Some(r) if r.closed_at.is_some() => Some("room-not-found"),
            Some(r) => {
                let is_host_or_admin = me
                    .as_ref()
                    .is_some_and(|u| u.id == r.host_user_id || u.role == "admin");
                if let Some(hash) = &r.password_hash {
                    if !is_host_or_admin {
                        let pw = query.password.unwrap_or_default();
                        let verified = pa_storage::verify_password(pw, hash.clone()).await?;
                        if !verified.valid {
                            Some("bad-password")
                        } else {
                            room_meta = Some(r);
                            None
                        }
                    } else {
                        room_meta = Some(r);
                        None
                    }
                } else {
                    room_meta = Some(r);
                    None
                }
            }
        }
    };

    let client_id = query.client_id;
    Ok(ws.on_upgrade(move |socket| {
        handle_room_ws(socket, state, code, me, client_id, room_meta, reject_reason)
    }))
}

async fn handle_room_ws(
    mut socket: WebSocket,
    state: AppState,
    code: String,
    me: Option<AuthenticatedUser>,
    client_id: Option<String>,
    room_meta: Option<WsRoomRow>,
    reject_reason: Option<&'static str>,
) {
    if let Some(reason) = reject_reason {
        let err_json = pa_netplay::rejection_error_json(reason);
        let _ = socket.send(Message::Text(err_json.into())).await;
        let _ = socket.send(Message::Close(None)).await;
        return;
    }

    let Some(room) = room_meta else {
        return;
    };

    let ice_servers = if let Some(turn) = &state.config().turn {
        let who = me
            .as_ref()
            .map(|u| u.id.to_string())
            .unwrap_or_else(|| "guest".to_string());
        let subject = format!("room-{code}-{who}");
        turn.issue_ice_servers(&subject, Utc::now().timestamp())
    } else {
        Vec::new()
    };

    let peer_user = me.map(|u| PeerUser {
        id: u.id,
        username: u.username,
    });

    let mut close_rx = state.subscribe_room_close(&code);
    let (peer_id, mut outbound_rx) = state.room_hub().add_peer(
        &code,
        room.host_user_id,
        room.allow_play,
        peer_user,
        client_id,
        ice_servers,
    );

    let (mut ws_tx, mut ws_rx) = socket.split();
    loop {
        tokio::select! {
            biased;
            _ = close_rx.recv() => {
                let closed_json = json!({ "type": "room-closed" }).to_string();
                let _ = ws_tx.send(Message::Text(closed_json.into())).await;
                let _ = ws_tx.send(Message::Close(None)).await;
                break;
            }
            cmd = outbound_rx.recv() => {
                match cmd {
                    Some(OutboundWs::Text(t)) => {
                        if ws_tx.send(Message::Text(t.into())).await.is_err() {
                            break;
                        }
                    }
                    Some(OutboundWs::Close { code: c, reason }) => {
                        let _ = ws_tx
                            .send(Message::Close(Some(CloseFrame {
                                code: c,
                                reason: reason.into(),
                            })))
                            .await;
                        break;
                    }
                    None => break,
                }
            }
            incoming = ws_rx.next() => {
                match incoming {
                    Some(Ok(Message::Text(t))) => {
                        state.room_hub().handle_client_text(&code, &peer_id, &t);
                    }
                    Some(Ok(Message::Close(_))) | Some(Err(_)) | None => {
                        break;
                    }
                    _ => {}
                }
            }
        }
    }

    drop(close_rx);
    state.room_hub().remove_peer(&code, &peer_id);
    state.prune_room_close_channel_if_idle(&code);
}
