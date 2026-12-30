use std::collections::{HashMap, HashSet};

use axum::extract::{Path, Query, State};
use axum::routing::get;
use axum::{Json, Router};
use chrono::{DateTime, Utc};
use http::HeaderMap;
use pa_core::fingerprint::compute_compatibility_status;
use pa_core::platforms::sanitize_hardware_family;
use pa_core::policy::{PublicationInputs, is_manual_build_details, publication_mode};
use pa_core::titles::{
    LocalizedTitle, SEARCH_TEXT_VERSION, build_search_corpus, lookup_localized_title,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::types::Json as SqlxJson;
use sqlx::{PgPool, Postgres, QueryBuilder};
use tokio_util::sync::CancellationToken;

use crate::auth;
use crate::error::{AppError, AppResult};
use crate::query::{escape_ilike_pattern, parse_pagination_lenient};
use crate::routes::roms_builds::{OwnerView, STATUS_DELETED, STATUS_NORMAL, parse_positive_id};
use crate::state::{AppState, AuthenticatedUser, map_sqlx_error};

const MAX_IDS_PARAM: usize = 50;
const MAX_SEARCH_TOKENS: usize = 8;
pub const BACKFILL_BATCH_SIZE: i64 = 500;

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/api/roms/public", get(list_public_roms))
        .route("/api/roms/mine", get(list_my_roms))
        .route("/api/roms/trash", get(list_trashed_roms))
        .route("/api/roms/favorites", get(list_favorite_roms))
        .route("/api/roms/{id}/versions", get(list_rom_versions))
        .route("/api/admin/roms", get(list_admin_roms))
}

// ============================================================================
// Card View Model & Row Mapping
// ============================================================================

#[derive(Debug, Clone, Serialize)]
pub struct RomCardView {
    pub id: i64,
    pub title: String,
    #[serde(rename = "localizedTitle")]
    pub localized_title: Option<LocalizedTitle>,
    pub platform: String,
    #[serde(rename = "hardwareFamily", skip_serializing_if = "Option::is_none")]
    pub hardware_family: Option<String>,
    #[serde(rename = "setName")]
    pub set_name: String,
    #[serde(rename = "setNameNormalized")]
    pub set_name_normalized: String,
    #[serde(rename = "variantKind", skip_serializing_if = "Option::is_none")]
    pub variant_kind: Option<String>,
    #[serde(rename = "datParentSetName", skip_serializing_if = "Option::is_none")]
    pub dat_parent_set_name: Option<String>,
    #[serde(rename = "familyRootSetName", skip_serializing_if = "Option::is_none")]
    pub family_root_set_name: Option<String>,
    #[serde(rename = "versionLabel", skip_serializing_if = "Option::is_none")]
    pub version_label: Option<String>,
    #[serde(rename = "isPublic")]
    pub is_public: bool,
    #[serde(rename = "userId")]
    pub user_id: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub owner: Option<OwnerView>,
    #[serde(rename = "parentRomId", skip_serializing_if = "Option::is_none")]
    pub parent_rom_id: Option<i64>,
    #[serde(rename = "versionCount", skip_serializing_if = "Option::is_none")]
    pub version_count: Option<i64>,
    #[serde(rename = "isFavorite")]
    pub is_favorite: bool,
    #[serde(rename = "buildId")]
    pub build_id: Option<i64>,
    #[serde(rename = "activeBuildId")]
    pub active_build_id: Option<i64>,
    #[serde(rename = "coreName")]
    pub core_name: Option<String>,
    #[serde(rename = "compatStatus")]
    pub compat_status: Option<String>,
    #[serde(rename = "publicationMode")]
    pub publication_mode: Option<String>,
    #[serde(rename = "archiveLayout", skip_serializing_if = "Option::is_none")]
    pub archive_layout: Option<String>,
    #[serde(rename = "canNetplay")]
    pub can_netplay: bool,
    #[serde(rename = "thumbnailUrl", skip_serializing_if = "Option::is_none")]
    pub thumbnail_url: Option<String>,
    #[serde(rename = "fileName", skip_serializing_if = "Option::is_none")]
    pub file_name: Option<String>,
    #[serde(rename = "fileSize", skip_serializing_if = "Option::is_none")]
    pub file_size: Option<i64>,
    #[serde(rename = "createdAt")]
    pub created_at: DateTime<Utc>,
    #[serde(rename = "updatedAt")]
    pub updated_at: DateTime<Utc>,
    #[serde(rename = "removedByAdminAt", skip_serializing_if = "Option::is_none")]
    pub removed_by_admin_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, Serialize)]
pub struct PlatformFacet {
    pub id: String,
    pub count: i64,
}

#[derive(Debug, Clone, Serialize)]
pub struct CoreFacet {
    pub name: String,
    pub count: i64,
}

#[derive(Debug, Clone, Serialize)]
pub struct ListingFacets {
    pub platforms: Vec<PlatformFacet>,
    pub cores: Vec<CoreFacet>,
}

#[derive(Debug, Clone, sqlx::FromRow)]
struct RomCardRow {
    id: i64,
    user_id: i64,
    owner_username: String,
    title: String,
    platform: String,
    file_name: String,
    file_size: i64,
    is_public: bool,
    parent_rom_id: Option<i64>,
    set_name_normalized: String,
    variant_kind: Option<String>,
    dat_parent_set_name: Option<String>,
    family_root_set_name: Option<String>,
    version_label: Option<String>,
    created_at: DateTime<Utc>,
    updated_at: DateTime<Utc>,
    removed_by_admin_at: Option<DateTime<Utc>>,
    build_id: Option<i64>,
    build_static_status: Option<String>,
    build_details_json: Option<SqlxJson<Value>>,
    archive_layout: Option<String>,
    core_name: Option<String>,
    accepted_result: Option<String>,
    has_batch_ref: bool,
    archive_chain_valid: bool,
    thumbnail_sha256: Option<String>,
    is_favorite: bool,
}

impl RomCardRow {
    fn compute_build_state(&self, experimental_enabled: bool) -> (Option<String>, Option<String>) {
        if !self.archive_chain_valid {
            return (None, None);
        }
        let (Some(_build_id), Some(static_status), Some(_core_name)) = (
            self.build_id,
            self.build_static_status.as_deref(),
            self.core_name.as_deref(),
        ) else {
            return (None, None);
        };
        let Ok(compat_status) =
            compute_compatibility_status(static_status, self.accepted_result.as_deref())
        else {
            return (None, None);
        };
        let is_manual = is_manual_build_details(self.build_details_json.as_ref().map(|j| &j.0));
        let mode = publication_mode(PublicationInputs {
            rom_is_public: self.is_public,
            static_status,
            compat_status,
            has_batch_reference: self.has_batch_ref,
            is_manual_build: is_manual,
            experimental_enabled,
        });
        (
            Some(compat_status.to_string()),
            mode.map(ToString::to_string),
        )
    }

    fn is_public_playable(&self, experimental_enabled: bool) -> bool {
        if !self.is_public {
            return false;
        }
        let (_, mode) = self.compute_build_state(experimental_enabled);
        mode.is_some()
    }

    fn into_card_view(
        self,
        experimental_enabled: bool,
        include_owner: bool,
        version_count: Option<i64>,
    ) -> RomCardView {
        let (compat_status, publication_mode) = self.compute_build_state(experimental_enabled);
        let valid_build_id = if self.archive_chain_valid && compat_status.is_some() {
            self.build_id
        } else {
            None
        };
        let core_name = valid_build_id.and(self.core_name);
        let localized_title =
            lookup_localized_title(core_name.as_deref(), &self.set_name_normalized);
        let hardware_family = self
            .build_details_json
            .as_ref()
            .and_then(|j| j.0.get("hardwareFamily"))
            .and_then(Value::as_str)
            .and_then(sanitize_hardware_family);
        let thumbnail_url = self
            .thumbnail_sha256
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|sha| format!("/api/roms/{}/thumbnail?v={sha}", self.id));
        let can_netplay = valid_build_id.is_some() && publication_mode.is_some();

        RomCardView {
            id: self.id,
            title: self.title,
            localized_title,
            platform: self.platform,
            hardware_family,
            set_name: self.set_name_normalized.clone(),
            set_name_normalized: self.set_name_normalized,
            variant_kind: self.variant_kind,
            dat_parent_set_name: self.dat_parent_set_name,
            family_root_set_name: self.family_root_set_name,
            version_label: self.version_label,
            is_public: self.is_public,
            user_id: self.user_id,
            owner: include_owner.then_some(OwnerView {
                id: self.user_id,
                username: self.owner_username,
            }),
            parent_rom_id: self.parent_rom_id,
            version_count,
            is_favorite: self.is_favorite,
            build_id: valid_build_id,
            active_build_id: valid_build_id,
            core_name,
            compat_status,
            publication_mode,
            archive_layout: valid_build_id.and(self.archive_layout),
            can_netplay,
            thumbnail_url,
            file_name: (!self.file_name.is_empty()).then_some(self.file_name),
            file_size: Some(self.file_size),
            created_at: self.created_at,
            updated_at: self.updated_at,
            removed_by_admin_at: self.removed_by_admin_at,
        }
    }
}

// ============================================================================
// Query Helpers
// ============================================================================

#[derive(Debug, Default, Deserialize)]
struct BaseListQuery {
    q: Option<String>,
    platform: Option<String>,
    page: Option<i64>,
    limit: Option<i64>,
}

#[derive(Debug, Default, Deserialize)]
struct PublicRomsQuery {
    q: Option<String>,
    platform: Option<String>,
    core: Option<String>,
    sort: Option<String>,
    ids: Option<String>,
    facets: Option<String>,
    page: Option<i64>,
    limit: Option<i64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PublicSort {
    New,
    Name,
}

fn parse_pagination(page: Option<i64>, limit: Option<i64>) -> (i64, i64, i64) {
    parse_pagination_lenient(page, limit)
}

fn normalize_filter(raw: Option<&str>, ignore_all: bool) -> Option<String> {
    let trimmed = raw?.trim();
    if trimmed.is_empty() {
        return None;
    }
    if ignore_all && trimmed.eq_ignore_ascii_case("all") {
        return None;
    }
    Some(trimmed.to_ascii_lowercase())
}

fn parse_bool_flag(raw: Option<&str>) -> bool {
    raw.map(str::trim)
        .is_some_and(|v| v == "1" || v.eq_ignore_ascii_case("true"))
}

fn parse_sort(raw: Option<&str>) -> PublicSort {
    match raw.map(str::trim).map(str::to_ascii_lowercase).as_deref() {
        Some("name") => PublicSort::Name,
        _ => PublicSort::New,
    }
}

fn parse_ids_param(raw: Option<&str>) -> Option<Vec<i64>> {
    let s = raw?.trim();
    if s.is_empty() {
        return None;
    }
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for part in s.split(',') {
        let Some(id) = parse_positive_id(part) else {
            continue;
        };
        if seen.insert(id) {
            out.push(id);
            if out.len() >= MAX_IDS_PARAM {
                break;
            }
        }
    }
    Some(out)
}

#[derive(Debug, Clone, Default)]
pub(crate) struct SearchSpec {
    pub raw_lower: String,
    pub tokens: Vec<String>,
    pub joined_ascii: Option<String>,
}

impl SearchSpec {
    pub fn is_empty(&self) -> bool {
        self.tokens.is_empty()
    }

    pub fn phrase_key(&self) -> &str {
        self.joined_ascii.as_deref().unwrap_or(&self.raw_lower)
    }
}

pub(crate) fn build_search_spec(raw: Option<&str>) -> SearchSpec {
    let Some(text) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return SearchSpec::default();
    };
    let raw_lower = text.to_lowercase();
    let mut tokens = Vec::new();
    for tok in raw_lower.split_whitespace() {
        if !tok.is_empty() && !tokens.iter().any(|existing| existing == tok) {
            tokens.push(tok.to_string());
            if tokens.len() >= MAX_SEARCH_TOKENS {
                break;
            }
        }
    }
    let all_ascii_alnum = tokens.len() >= 2
        && tokens
            .iter()
            .all(|t| !t.is_empty() && t.bytes().all(|b| b.is_ascii_alphanumeric()));
    let joined_ascii = if all_ascii_alnum {
        let joined: String = raw_lower.split_whitespace().collect::<Vec<_>>().join("");
        (joined.len() >= 2).then_some(joined)
    } else {
        None
    };

    SearchSpec {
        raw_lower,
        tokens,
        joined_ascii,
    }
}

fn is_single_ascii_char(tok: &str) -> bool {
    tok.len() == 1 && tok.is_ascii()
}

fn push_card_select(qb: &mut QueryBuilder<'_, Postgres>, viewer_user_id: Option<i64>) {
    qb.push(
        "SELECT
            r.id,
            r.user_id,
            u.username AS owner_username,
            r.title,
            r.platform,
            r.file_name,
            r.file_size,
            r.is_public,
            r.parent_rom_id,
            r.set_name_normalized,
            r.variant_kind,
            r.dat_parent_set_name,
            r.family_root_set_name,
            r.version_label,
            r.created_at,
            r.updated_at,
            r.removed_by_admin_at,
            rb.id AS build_id,
            rb.static_status AS build_static_status,
            rb.static_failure_details_json AS build_details_json,
            rb.archive_layout AS archive_layout,
            ca.core_name AS core_name,
            bvr.result AS accepted_result,
            EXISTS(SELECT 1 FROM batch_build_refs bbr WHERE bbr.rom_build_id = rb.id) AS has_batch_ref,
            (
                aa.id IS NOT NULL
                AND rb.archive_sha256 = aa.sha256
                AND aa.file_size >= 0
                AND (
                    rb.archive_layout <> 'split'
                    OR EXISTS (
                        SELECT 1
                        FROM rom_builds prb
                        INNER JOIN assets paa ON paa.id = prb.archive_asset_id
                        WHERE prb.id = rb.runtime_parent_build_id
                          AND prb.archive_sha256 = paa.sha256
                          AND paa.file_size >= 0
                    )
                )
            ) AS archive_chain_valid,
            ta.sha256 AS thumbnail_sha256,
            ",
    );
    if let Some(uid) = viewer_user_id {
        qb.push("EXISTS(SELECT 1 FROM favorites fav WHERE fav.user_id = ");
        qb.push_bind(uid);
        qb.push(" AND fav.rom_id = r.id) AS is_favorite ");
    } else {
        qb.push("FALSE AS is_favorite ");
    }
}

fn push_card_joins(qb: &mut QueryBuilder<'_, Postgres>) {
    qb.push(
        "FROM roms r
         INNER JOIN users u ON u.id = r.user_id
         LEFT JOIN rom_builds rb ON rb.id = r.active_build_id AND rb.rom_id = r.id
         LEFT JOIN core_artifacts ca ON ca.id = rb.core_artifact_id
         LEFT JOIN assets aa ON aa.id = rb.archive_asset_id
         LEFT JOIN build_validation_runs bvr ON bvr.rom_build_id = rb.id AND bvr.acceptance = 'accepted'
         LEFT JOIN rom_asset_refs rar ON rar.id = r.active_thumbnail_ref_id AND rar.rom_id = r.id
         LEFT JOIN assets ta ON ta.id = rar.asset_id AND ta.kind = 'thumbnail' ",
    );
}

/// Exact single-table predicate backed by trigger-maintained `roms.public_mode` & `roms.public_core_name`.
fn push_public_mode_predicate(qb: &mut QueryBuilder<'_, Postgres>, experimental_enabled: bool) {
    if experimental_enabled {
        qb.push("r.public_mode IN ('verified', 'manual', 'experimental')");
    } else {
        qb.push("r.public_mode IN ('verified', 'manual')");
    }
}

fn push_token_ilike(qb: &mut QueryBuilder<'_, Postgres>, alias: &str, tok: &str) {
    let pattern = format!("%{}%", escape_ilike_pattern(tok));
    if is_single_ascii_char(tok) {
        qb.push("COALESCE(")
            .push(alias)
            .push(".search_base_text, ")
            .push(alias)
            .push(".search_text) ILIKE ");
    } else {
        qb.push(alias).push(".search_text ILIKE ");
    }
    qb.push_bind(pattern);
    qb.push(" ESCAPE '\\'");
}

pub(crate) fn push_search_predicates_for_alias(
    qb: &mut QueryBuilder<'_, Postgres>,
    alias: &str,
    spec: &SearchSpec,
) {
    if spec.is_empty() {
        return;
    }

    if let Some(ref joined) = spec.joined_ascii {
        qb.push(" AND ((");
        for (idx, tok) in spec.tokens.iter().enumerate() {
            if idx > 0 {
                qb.push(" AND ");
            }
            push_token_ilike(qb, alias, tok);
        }
        qb.push(") OR ").push(alias).push(".search_text ILIKE ");
        qb.push_bind(format!("%{}%", escape_ilike_pattern(joined)));
        qb.push(" ESCAPE '\\')");
        return;
    }

    for tok in &spec.tokens {
        qb.push(" AND ");
        push_token_ilike(qb, alias, tok);
    }
}

fn push_search_predicates(qb: &mut QueryBuilder<'_, Postgres>, spec: &SearchSpec) {
    push_search_predicates_for_alias(qb, "r", spec);
}

/// Pushes a relevance tier expression (lower = better) so direct title / English / Chinese
/// hits always rank ahead of pinyin and initials hits.
fn push_search_rank_order(qb: &mut QueryBuilder<'_, Postgres>, spec: &SearchSpec) {
    if spec.is_empty() {
        return;
    }
    let raw_pat = format!("%{}%", escape_ilike_pattern(&spec.raw_lower));
    let phrase = spec.phrase_key();
    let phrase_escaped = escape_ilike_pattern(phrase);
    let exact_word_pat = format!("% {phrase_escaped} %");
    let prefix_word_pat = format!("% {phrase_escaped}%");
    let joined_sub_pat = format!("%{phrase_escaped}%");

    qb.push("CASE WHEN lower(r.title) = ");
    qb.push_bind(spec.raw_lower.clone());
    qb.push(" OR lower(r.set_name_normalized) = ");
    qb.push_bind(spec.raw_lower.clone());
    qb.push(" THEN 0 WHEN r.title ILIKE ");
    qb.push_bind(raw_pat.clone());
    qb.push(" ESCAPE '\\' OR r.set_name_normalized ILIKE ");
    qb.push_bind(raw_pat.clone());
    qb.push(" ESCAPE '\\' THEN 1 WHEN COALESCE(r.search_base_text, r.search_text, '') ILIKE ");
    qb.push_bind(raw_pat);
    qb.push(" ESCAPE '\\' THEN 2 ");

    if spec.tokens.len() >= 2 {
        qb.push("WHEN ");
        for (idx, tok) in spec.tokens.iter().enumerate() {
            if idx > 0 {
                qb.push(" AND ");
            }
            qb.push("COALESCE(r.search_base_text, r.search_text, '') ILIKE ");
            qb.push_bind(format!("%{}%", escape_ilike_pattern(tok)));
            qb.push(" ESCAPE '\\'");
        }
        qb.push(" THEN 3 ");
    }

    qb.push("WHEN (' ' || COALESCE(r.search_initials, '') || ' ') ILIKE ");
    qb.push_bind(exact_word_pat.clone());
    qb.push(" ESCAPE '\\' OR (' ' || COALESCE(r.search_text, '') || ' ') ILIKE ");
    qb.push_bind(exact_word_pat);
    qb.push(" ESCAPE '\\' THEN 4 WHEN (' ' || COALESCE(r.search_initials, '') || ' ') ILIKE ");
    qb.push_bind(prefix_word_pat);
    qb.push(" ESCAPE '\\' OR r.search_text ILIKE ");
    qb.push_bind(joined_sub_pat);
    qb.push(" ESCAPE '\\' THEN 5 ELSE 6 END ASC, ");
}

fn push_public_single_table_filters(
    qb: &mut QueryBuilder<'_, Postgres>,
    experimental_enabled: bool,
    spec: &SearchSpec,
    platform: Option<&str>,
    core: Option<&str>,
    root_only: bool,
) {
    qb.push("WHERE r.status = ");
    qb.push_bind(STATUS_NORMAL);
    qb.push(" AND r.is_public = TRUE");
    if root_only {
        qb.push(" AND r.parent_rom_id IS NULL");
    }
    qb.push(" AND ");
    push_public_mode_predicate(qb, experimental_enabled);
    if let Some(plat) = platform {
        qb.push(" AND r.platform = ");
        qb.push_bind(plat.to_string());
    }
    if let Some(c) = core {
        qb.push(" AND lower(r.public_core_name) = ");
        qb.push_bind(c.to_string());
    }
    push_search_predicates(qb, spec);
}

/// Counts only child ROMs visible to `viewer` (admin sees all live children;
/// owner sees own private + any public playable children; others see only public playable children).
/// Uses the trigger-maintained `public_mode` column and `idx_roms_parent_public` index.
pub(crate) async fn child_counts_for_viewer(
    pool: &PgPool,
    parent_ids: &[i64],
    viewer: Option<&AuthenticatedUser>,
    experimental_enabled: bool,
) -> AppResult<HashMap<i64, i64>> {
    if parent_ids.is_empty() {
        return Ok(HashMap::new());
    }

    let is_admin = viewer.is_some_and(|u| u.role == "admin");
    if is_admin {
        let rows: Vec<(i64, i64)> = sqlx::query_as(
            "SELECT parent_rom_id, COUNT(*)::BIGINT
             FROM roms
             WHERE status = $1 AND parent_rom_id = ANY($2)
             GROUP BY parent_rom_id",
        )
        .bind(STATUS_NORMAL)
        .bind(parent_ids)
        .fetch_all(pool)
        .await
        .map_err(map_sqlx_error)?;
        return Ok(rows.into_iter().collect());
    }

    let mut qb = QueryBuilder::<Postgres>::new(
        "SELECT r.parent_rom_id, COUNT(*)::BIGINT
         FROM roms r
         WHERE r.status = ",
    );
    qb.push_bind(STATUS_NORMAL);
    qb.push(" AND r.parent_rom_id = ANY(");
    qb.push_bind(parent_ids);
    qb.push(") AND (");
    if let Some(u) = viewer {
        qb.push("r.user_id = ");
        qb.push_bind(u.id);
        qb.push(" OR ");
    }
    push_public_mode_predicate(&mut qb, experimental_enabled);
    qb.push(") GROUP BY r.parent_rom_id");

    let rows: Vec<(i64, i64)> = qb
        .build_query_as()
        .fetch_all(pool)
        .await
        .map_err(map_sqlx_error)?;
    Ok(rows.into_iter().collect())
}

async fn hydrate_cards_by_ids(
    pool: &PgPool,
    ordered_ids: &[i64],
    viewer: Option<&AuthenticatedUser>,
    experimental_enabled: bool,
    include_owner: bool,
    load_version_counts: bool,
) -> AppResult<Vec<RomCardView>> {
    if ordered_ids.is_empty() {
        return Ok(Vec::new());
    }

    let mut qb = QueryBuilder::<Postgres>::new("");
    push_card_select(&mut qb, viewer.map(|u| u.id));
    push_card_joins(&mut qb);
    qb.push("WHERE r.id = ANY(");
    qb.push_bind(ordered_ids);
    qb.push(")");

    let mut rows: Vec<RomCardRow> = qb
        .build_query_as()
        .fetch_all(pool)
        .await
        .map_err(map_sqlx_error)?;

    let order_map: HashMap<i64, usize> = ordered_ids
        .iter()
        .copied()
        .enumerate()
        .map(|(idx, id)| (id, idx))
        .collect();
    rows.sort_by_key(|r| order_map.get(&r.id).copied().unwrap_or(usize::MAX));

    hydrate_card_views(
        pool,
        rows,
        viewer,
        experimental_enabled,
        include_owner,
        load_version_counts,
    )
    .await
}

async fn hydrate_card_views(
    pool: &PgPool,
    rows: Vec<RomCardRow>,
    viewer: Option<&AuthenticatedUser>,
    experimental_enabled: bool,
    include_owner: bool,
    load_version_counts: bool,
) -> AppResult<Vec<RomCardView>> {
    if rows.is_empty() {
        return Ok(Vec::new());
    }
    let version_counts = if load_version_counts {
        let root_ids: Vec<i64> = rows
            .iter()
            .filter(|r| r.parent_rom_id.is_none())
            .map(|r| r.id)
            .collect();
        child_counts_for_viewer(pool, &root_ids, viewer, experimental_enabled).await?
    } else {
        HashMap::new()
    };

    Ok(rows
        .into_iter()
        .map(|row| {
            let vc = version_counts.get(&row.id).copied();
            row.into_card_view(experimental_enabled, include_owner, vc)
        })
        .collect())
}

async fn compute_public_facets(
    pool: &PgPool,
    experimental_enabled: bool,
    spec: &SearchSpec,
) -> AppResult<ListingFacets> {
    let mut qb = QueryBuilder::<Postgres>::new(
        "SELECT r.platform, r.public_core_name, COUNT(*)::BIGINT FROM roms r ",
    );
    push_public_single_table_filters(&mut qb, experimental_enabled, spec, None, None, true);
    qb.push(" GROUP BY r.platform, r.public_core_name");

    let rows: Vec<(String, Option<String>, i64)> = qb
        .build_query_as()
        .fetch_all(pool)
        .await
        .map_err(map_sqlx_error)?;

    let mut plat_counts: HashMap<String, i64> = HashMap::new();
    let mut core_counts: HashMap<String, i64> = HashMap::new();
    for (plat, core_opt, cnt) in rows {
        *plat_counts.entry(plat).or_insert(0) += cnt;
        if let Some(core_name) = core_opt {
            *core_counts.entry(core_name).or_insert(0) += cnt;
        }
    }

    let mut platforms: Vec<PlatformFacet> = plat_counts
        .into_iter()
        .map(|(id, count)| PlatformFacet { id, count })
        .collect();
    platforms.sort_by(|a, b| b.count.cmp(&a.count).then_with(|| a.id.cmp(&b.id)));

    let mut cores: Vec<CoreFacet> = core_counts
        .into_iter()
        .map(|(name, count)| CoreFacet { name, count })
        .collect();
    cores.sort_by(|a, b| b.count.cmp(&a.count).then_with(|| a.name.cmp(&b.name)));

    Ok(ListingFacets { platforms, cores })
}

// ============================================================================
// Versioned Backfill for roms.search_text (with pinyin + initials)
// ============================================================================

/// Recomputes one bounded batch of rows whose `search_text` is `NULL` or older than
/// `SEARCH_TEXT_VERSION`. Returns the number of rows updated.
pub async fn backfill_search_text_batch(pool: &PgPool, batch_size: i64) -> AppResult<u64> {
    let limit = batch_size.clamp(1, 2000);
    let rows: Vec<(i64, String, String, Option<String>)> = sqlx::query_as(
        "SELECT r.id, r.title, r.set_name_normalized, ca.core_name
         FROM roms r
         LEFT JOIN rom_builds rb ON rb.id = r.active_build_id AND rb.rom_id = r.id
         LEFT JOIN core_artifacts ca ON ca.id = rb.core_artifact_id
         WHERE r.search_text IS NULL OR r.search_text_version < $1
         ORDER BY r.id ASC
         LIMIT $2",
    )
    .bind(SEARCH_TEXT_VERSION)
    .bind(limit)
    .fetch_all(pool)
    .await
    .map_err(map_sqlx_error)?;

    if rows.is_empty() {
        return Ok(0);
    }

    let mut ids = Vec::with_capacity(rows.len());
    let mut texts = Vec::with_capacity(rows.len());
    let mut base_texts = Vec::with_capacity(rows.len());
    let mut initials_list = Vec::with_capacity(rows.len());
    for (id, title, set_name, core_name) in rows {
        let corpus = build_search_corpus(&title, &set_name, core_name.as_deref());
        ids.push(id);
        texts.push(corpus.search_text);
        base_texts.push(corpus.base_text);
        initials_list.push(corpus.initials);
    }

    let res = sqlx::query(
        "UPDATE roms r
         SET search_text = v.search_text,
             search_base_text = v.search_base_text,
             search_initials = v.search_initials,
             search_text_version = $5
         FROM UNNEST($1::BIGINT[], $2::TEXT[], $3::TEXT[], $4::TEXT[])
              AS v(id, search_text, search_base_text, search_initials)
         WHERE r.id = v.id
           AND (r.search_text IS NULL OR r.search_text_version < $5)",
    )
    .bind(&ids)
    .bind(&texts)
    .bind(&base_texts)
    .bind(&initials_list)
    .bind(SEARCH_TEXT_VERSION)
    .execute(pool)
    .await
    .map_err(map_sqlx_error)?;

    Ok(res.rows_affected())
}

/// Computes and persists `roms.search_text` for all stale rows until none remain.
pub async fn backfill_search_text(pool: &PgPool) -> AppResult<u64> {
    let mut total_updated: u64 = 0;
    loop {
        let updated = backfill_search_text_batch(pool, BACKFILL_BATCH_SIZE).await?;
        if updated == 0 {
            break;
        }
        total_updated = total_updated.saturating_add(updated);
    }
    Ok(total_updated)
}

/// Background-friendly versioned backfill that yields between batches and stops promptly
/// when `cancel` is triggered.
pub async fn backfill_search_text_cancellable(
    pool: &PgPool,
    cancel: CancellationToken,
) -> AppResult<u64> {
    let mut total_updated: u64 = 0;
    loop {
        if cancel.is_cancelled() {
            break;
        }
        let updated = backfill_search_text_batch(pool, BACKFILL_BATCH_SIZE).await?;
        if updated == 0 {
            break;
        }
        total_updated = total_updated.saturating_add(updated);
        tokio::select! {
            _ = cancel.cancelled() => break,
            _ = tokio::time::sleep(std::time::Duration::from_millis(10)) => {}
        }
    }
    Ok(total_updated)
}

// ============================================================================
// Route 1: GET /api/roms/public
// ============================================================================

async fn list_public_roms(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<PublicRomsQuery>,
) -> AppResult<Json<Value>> {
    let me = auth::optional_user(&state, &headers).await?;
    let experimental_enabled = state.config().experimental_unverified_enabled;
    let pool = state.pool();

    let (page, limit, offset) = parse_pagination(query.page, query.limit);
    let search = build_search_spec(query.q.as_deref());
    let platform = normalize_filter(query.platform.as_deref(), true);
    let core = normalize_filter(query.core.as_deref(), true);
    let sort = parse_sort(query.sort.as_deref());
    let want_facets = parse_bool_flag(query.facets.as_deref());

    // Special mode: ?ids=1,2,3 (used for "最近游玩"), preserves input order, max 50,
    // includes child variants, omits missing/private/unplayable IDs.
    if let Some(ids) = parse_ids_param(query.ids.as_deref()) {
        if ids.is_empty() {
            let mut body = json!({
                "roms": [],
                "total": 0,
                "page": 1,
                "limit": limit,
                "hasMore": false,
            });
            if want_facets {
                let facets = compute_public_facets(pool, experimental_enabled, &search).await?;
                body["facets"] = serde_json::to_value(facets).unwrap_or(json!({}));
            }
            return Ok(Json(body));
        }

        let mut id_qb = QueryBuilder::<Postgres>::new("SELECT r.id FROM roms r WHERE r.status = ");
        id_qb.push_bind(STATUS_NORMAL);
        id_qb.push(" AND r.is_public = TRUE AND r.id = ANY(");
        id_qb.push_bind(&ids);
        id_qb.push(") AND ");
        push_public_mode_predicate(&mut id_qb, experimental_enabled);

        let visible_set: HashSet<i64> = id_qb
            .build_query_scalar::<i64>()
            .fetch_all(pool)
            .await
            .map_err(map_sqlx_error)?
            .into_iter()
            .collect();
        let ordered_visible: Vec<i64> = ids
            .into_iter()
            .filter(|id| visible_set.contains(id))
            .collect();

        let cards = hydrate_cards_by_ids(
            pool,
            &ordered_visible,
            me.as_ref(),
            experimental_enabled,
            true,
            true,
        )
        .await?;
        let total = cards.len() as i64;
        let mut body = json!({
            "roms": cards,
            "total": total,
            "page": 1,
            "limit": limit,
            "hasMore": false,
        });
        if want_facets {
            let facets = compute_public_facets(pool, experimental_enabled, &search).await?;
            body["facets"] = serde_json::to_value(facets).unwrap_or(json!({}));
        }
        return Ok(Json(body));
    }

    // Standard public gallery browse (folds child versions under parent_rom_id IS NULL).
    // Step 1: single-table index-only scan for page IDs and exact total (plus facets when requested).
    let mut ids_qb = QueryBuilder::<Postgres>::new("SELECT r.id FROM roms r ");
    push_public_single_table_filters(
        &mut ids_qb,
        experimental_enabled,
        &search,
        platform.as_deref(),
        core.as_deref(),
        true,
    );
    ids_qb.push(" ORDER BY ");
    push_search_rank_order(&mut ids_qb, &search);
    match sort {
        PublicSort::New => ids_qb.push("r.created_at DESC, r.id DESC"),
        PublicSort::Name => ids_qb.push("lower(r.title) ASC, r.id ASC"),
    };
    ids_qb.push(" LIMIT ");
    ids_qb.push_bind(limit);
    ids_qb.push(" OFFSET ");
    ids_qb.push_bind(offset);

    let mut count_qb = QueryBuilder::<Postgres>::new("SELECT COUNT(*)::BIGINT FROM roms r ");
    push_public_single_table_filters(
        &mut count_qb,
        experimental_enabled,
        &search,
        platform.as_deref(),
        core.as_deref(),
        true,
    );

    let (page_ids, total): (Vec<i64>, i64) = tokio::try_join!(
        async {
            ids_qb
                .build_query_scalar::<i64>()
                .fetch_all(pool)
                .await
                .map_err(map_sqlx_error)
        },
        async {
            count_qb
                .build_query_scalar::<i64>()
                .fetch_one(pool)
                .await
                .map_err(map_sqlx_error)
        }
    )?;

    // Step 2: hydrate only the <= limit page rows (PK lookups, zero N+1).
    let cards = hydrate_cards_by_ids(
        pool,
        &page_ids,
        me.as_ref(),
        experimental_enabled,
        true,
        true,
    )
    .await?;
    let has_more = offset.saturating_add(cards.len() as i64) < total;

    let mut body = json!({
        "roms": cards,
        "total": total,
        "page": page,
        "limit": limit,
        "hasMore": has_more,
    });
    if want_facets {
        let facets = compute_public_facets(pool, experimental_enabled, &search).await?;
        body["facets"] = serde_json::to_value(facets).unwrap_or(json!({}));
    }

    Ok(Json(body))
}

// ============================================================================
// Route 2: GET /api/roms/mine
// ============================================================================

async fn list_my_roms(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<BaseListQuery>,
) -> AppResult<Json<Value>> {
    let me = auth::require_user(&state, &headers).await?;
    let experimental_enabled = state.config().experimental_unverified_enabled;
    let pool = state.pool();
    let (page, limit, offset) = parse_pagination(query.page, query.limit);
    let search = build_search_spec(query.q.as_deref());
    let platform = normalize_filter(query.platform.as_deref(), true);

    let user_quota_row: Option<(i64, Option<i64>, String)> =
        sqlx::query_as("SELECT used_bytes, quota_bytes, role FROM users WHERE id = $1 LIMIT 1")
            .bind(me.id)
            .fetch_optional(pool)
            .await
            .map_err(map_sqlx_error)?;
    let (fresh_used_bytes, fresh_quota_bytes, fresh_role) =
        user_quota_row.unwrap_or((me.used_bytes, me.quota_bytes, me.role.clone()));
    let default_quota = state.effective_default_user_quota_bytes().await?;
    let effective_quota =
        pa_core::policy::effective_user_quota_bytes(&fresh_role, fresh_quota_bytes, default_quota)
            .unwrap_or(0);

    let mut ids_qb = QueryBuilder::<Postgres>::new("SELECT r.id FROM roms r WHERE r.status = ");
    ids_qb.push_bind(STATUS_NORMAL);
    ids_qb.push(" AND r.user_id = ");
    ids_qb.push_bind(me.id);
    if let Some(ref plat) = platform {
        ids_qb.push(" AND r.platform = ");
        ids_qb.push_bind(plat);
    }
    push_search_predicates(&mut ids_qb, &search);
    ids_qb.push(" ORDER BY ");
    push_search_rank_order(&mut ids_qb, &search);
    ids_qb.push("r.created_at DESC, r.id DESC LIMIT ");
    ids_qb.push_bind(limit);
    ids_qb.push(" OFFSET ");
    ids_qb.push_bind(offset);

    let mut count_qb =
        QueryBuilder::<Postgres>::new("SELECT COUNT(*)::BIGINT FROM roms r WHERE r.status = ");
    count_qb.push_bind(STATUS_NORMAL);
    count_qb.push(" AND r.user_id = ");
    count_qb.push_bind(me.id);
    if let Some(ref plat) = platform {
        count_qb.push(" AND r.platform = ");
        count_qb.push_bind(plat);
    }
    push_search_predicates(&mut count_qb, &search);

    let (page_ids, total, trash_count): (Vec<i64>, i64, i64) = tokio::try_join!(
        async {
            ids_qb
                .build_query_scalar::<i64>()
                .fetch_all(pool)
                .await
                .map_err(map_sqlx_error)
        },
        async {
            count_qb
                .build_query_scalar::<i64>()
                .fetch_one(pool)
                .await
                .map_err(map_sqlx_error)
        },
        async {
            sqlx::query_scalar::<_, i64>(
                "SELECT COUNT(*)::BIGINT FROM roms WHERE user_id = $1 AND status = $2",
            )
            .bind(me.id)
            .bind(STATUS_DELETED)
            .fetch_one(pool)
            .await
            .map_err(map_sqlx_error)
        }
    )?;

    let cards = hydrate_cards_by_ids(
        pool,
        &page_ids,
        Some(&me),
        experimental_enabled,
        false,
        true,
    )
    .await?;
    let has_more = offset.saturating_add(cards.len() as i64) < total;

    Ok(Json(json!({
        "roms": cards,
        "total": total,
        "page": page,
        "limit": limit,
        "hasMore": has_more,
        "usedBytes": fresh_used_bytes,
        "quotaBytes": effective_quota,
        "trashCount": trash_count,
    })))
}

// ============================================================================
// Route 3: GET /api/roms/trash
// ============================================================================

async fn list_trashed_roms(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<BaseListQuery>,
) -> AppResult<Json<Value>> {
    let me = auth::require_user(&state, &headers).await?;
    let experimental_enabled = state.config().experimental_unverified_enabled;
    let pool = state.pool();
    let (page, limit, offset) = parse_pagination(query.page, query.limit);
    let search = build_search_spec(query.q.as_deref());
    let platform = normalize_filter(query.platform.as_deref(), true);

    let mut ids_qb = QueryBuilder::<Postgres>::new("SELECT r.id FROM roms r WHERE r.status = ");
    ids_qb.push_bind(STATUS_DELETED);
    ids_qb.push(" AND r.user_id = ");
    ids_qb.push_bind(me.id);
    if let Some(ref plat) = platform {
        ids_qb.push(" AND r.platform = ");
        ids_qb.push_bind(plat);
    }
    push_search_predicates(&mut ids_qb, &search);
    ids_qb.push(" ORDER BY ");
    push_search_rank_order(&mut ids_qb, &search);
    ids_qb.push("r.updated_at DESC, r.id DESC LIMIT ");
    ids_qb.push_bind(limit);
    ids_qb.push(" OFFSET ");
    ids_qb.push_bind(offset);

    let mut count_qb =
        QueryBuilder::<Postgres>::new("SELECT COUNT(*)::BIGINT FROM roms r WHERE r.status = ");
    count_qb.push_bind(STATUS_DELETED);
    count_qb.push(" AND r.user_id = ");
    count_qb.push_bind(me.id);
    if let Some(ref plat) = platform {
        count_qb.push(" AND r.platform = ");
        count_qb.push_bind(plat);
    }
    push_search_predicates(&mut count_qb, &search);

    let (page_ids, total): (Vec<i64>, i64) = tokio::try_join!(
        async {
            ids_qb
                .build_query_scalar::<i64>()
                .fetch_all(pool)
                .await
                .map_err(map_sqlx_error)
        },
        async {
            count_qb
                .build_query_scalar::<i64>()
                .fetch_one(pool)
                .await
                .map_err(map_sqlx_error)
        }
    )?;

    let cards = hydrate_cards_by_ids(
        pool,
        &page_ids,
        Some(&me),
        experimental_enabled,
        false,
        false,
    )
    .await?;
    let has_more = offset.saturating_add(cards.len() as i64) < total;

    Ok(Json(json!({
        "roms": cards,
        "total": total,
        "page": page,
        "limit": limit,
        "hasMore": has_more,
    })))
}

// ============================================================================
// Route 4: GET /api/roms/favorites
// ============================================================================

fn push_favorites_visibility(
    qb: &mut QueryBuilder<'_, Postgres>,
    me: &AuthenticatedUser,
    experimental_enabled: bool,
) {
    if me.role == "admin" {
        return;
    }
    qb.push(" AND (r.user_id = ");
    qb.push_bind(me.id);
    qb.push(" OR ");
    push_public_mode_predicate(qb, experimental_enabled);
    qb.push(")");
}

async fn list_favorite_roms(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<BaseListQuery>,
) -> AppResult<Json<Value>> {
    let me = auth::require_user(&state, &headers).await?;
    let experimental_enabled = state.config().experimental_unverified_enabled;
    let pool = state.pool();
    let (page, limit, offset) = parse_pagination(query.page, query.limit);
    let search = build_search_spec(query.q.as_deref());
    let platform = normalize_filter(query.platform.as_deref(), true);

    let mut ids_qb = QueryBuilder::<Postgres>::new(
        "SELECT r.id
         FROM favorites f
         INNER JOIN roms r ON r.id = f.rom_id
         WHERE f.user_id = ",
    );
    ids_qb.push_bind(me.id);
    ids_qb.push(" AND r.status = ");
    ids_qb.push_bind(STATUS_NORMAL);
    push_favorites_visibility(&mut ids_qb, &me, experimental_enabled);
    if let Some(ref plat) = platform {
        ids_qb.push(" AND r.platform = ");
        ids_qb.push_bind(plat);
    }
    push_search_predicates(&mut ids_qb, &search);
    ids_qb.push(" ORDER BY ");
    push_search_rank_order(&mut ids_qb, &search);
    ids_qb.push("f.created_at DESC, r.id DESC LIMIT ");
    ids_qb.push_bind(limit);
    ids_qb.push(" OFFSET ");
    ids_qb.push_bind(offset);

    let mut count_qb = QueryBuilder::<Postgres>::new(
        "SELECT COUNT(*)::BIGINT
         FROM favorites f
         INNER JOIN roms r ON r.id = f.rom_id
         WHERE f.user_id = ",
    );
    count_qb.push_bind(me.id);
    count_qb.push(" AND r.status = ");
    count_qb.push_bind(STATUS_NORMAL);
    push_favorites_visibility(&mut count_qb, &me, experimental_enabled);
    if let Some(ref plat) = platform {
        count_qb.push(" AND r.platform = ");
        count_qb.push_bind(plat);
    }
    push_search_predicates(&mut count_qb, &search);

    let (page_ids, total): (Vec<i64>, i64) = tokio::try_join!(
        async {
            ids_qb
                .build_query_scalar::<i64>()
                .fetch_all(pool)
                .await
                .map_err(map_sqlx_error)
        },
        async {
            count_qb
                .build_query_scalar::<i64>()
                .fetch_one(pool)
                .await
                .map_err(map_sqlx_error)
        }
    )?;

    let cards =
        hydrate_cards_by_ids(pool, &page_ids, Some(&me), experimental_enabled, true, true).await?;
    let has_more = offset.saturating_add(cards.len() as i64) < total;

    Ok(Json(json!({
        "roms": cards,
        "total": total,
        "page": page,
        "limit": limit,
        "hasMore": has_more,
    })))
}

// ============================================================================
// Route 5: GET /api/roms/{id}/versions
// ============================================================================

async fn list_rom_versions(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(raw_id): Path<String>,
) -> AppResult<Json<Value>> {
    let Some(id) = parse_positive_id(&raw_id) else {
        return Ok(Json(json!({ "versions": [] })));
    };

    let me = auth::optional_user(&state, &headers).await?;
    let viewer_id = me.as_ref().map(|u| u.id);
    let is_admin = me.as_ref().is_some_and(|u| u.role == "admin");
    let experimental_enabled = state.config().experimental_unverified_enabled;
    let pool = state.pool();

    let mut seed_qb = QueryBuilder::<Postgres>::new("");
    push_card_select(&mut seed_qb, viewer_id);
    push_card_joins(&mut seed_qb);
    seed_qb.push("WHERE r.id = ");
    seed_qb.push_bind(id);
    seed_qb.push(" AND r.status = ");
    seed_qb.push_bind(STATUS_NORMAL);
    seed_qb.push(" LIMIT 1");

    let seed: Option<RomCardRow> = seed_qb
        .build_query_as()
        .fetch_optional(pool)
        .await
        .map_err(map_sqlx_error)?;

    let Some(seed) = seed else {
        return Ok(Json(json!({ "versions": [] })));
    };

    // Hide existence & parentId of private ROMs from unauthorized callers
    let can_view_seed = is_admin
        || Some(seed.user_id) == viewer_id
        || seed.is_public_playable(experimental_enabled);
    if !can_view_seed {
        return Ok(Json(json!({ "versions": [] })));
    }

    let parent_id = seed.parent_rom_id.unwrap_or(seed.id);

    let mut family_qb = QueryBuilder::<Postgres>::new("");
    push_card_select(&mut family_qb, viewer_id);
    push_card_joins(&mut family_qb);
    family_qb.push("WHERE r.status = ");
    family_qb.push_bind(STATUS_NORMAL);
    family_qb.push(" AND (r.id = ");
    family_qb.push_bind(parent_id);
    family_qb.push(" OR r.parent_rom_id = ");
    family_qb.push_bind(parent_id);
    family_qb.push(") ORDER BY r.id ASC");

    let family_rows: Vec<RomCardRow> = family_qb
        .build_query_as()
        .fetch_all(pool)
        .await
        .map_err(map_sqlx_error)?;

    let visible_rows: Vec<RomCardRow> = family_rows
        .into_iter()
        .filter(|r| {
            is_admin || Some(r.user_id) == viewer_id || r.is_public_playable(experimental_enabled)
        })
        .collect();

    let parent_visible = visible_rows.iter().any(|r| r.id == parent_id);
    let versions: Vec<RomCardView> = visible_rows
        .into_iter()
        .map(|row| row.into_card_view(experimental_enabled, true, None))
        .collect();

    if parent_visible {
        Ok(Json(json!({
            "parentId": parent_id,
            "versions": versions,
        })))
    } else {
        Ok(Json(json!({
            "versions": versions,
        })))
    }
}

// ============================================================================
// Route 6: GET /api/admin/roms
// ============================================================================

#[derive(Debug, Default, Deserialize)]
struct AdminRomsQuery {
    q: Option<String>,
    platform: Option<String>,
    status: Option<String>,
    page: Option<i64>,
    limit: Option<i64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AdminRomStatus {
    Active,
    Trash,
    Removed,
}

fn parse_admin_rom_status(raw: Option<&str>) -> AppResult<AdminRomStatus> {
    match raw
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_ascii_lowercase)
        .as_deref()
    {
        None | Some("active") => Ok(AdminRomStatus::Active),
        Some("trash") => Ok(AdminRomStatus::Trash),
        Some("removed") => Ok(AdminRomStatus::Removed),
        Some(_) => Err(AppError::BadRequest("游戏状态筛选参数无效".into())),
    }
}

fn push_admin_rom_status_predicate(qb: &mut QueryBuilder<'_, Postgres>, status: AdminRomStatus) {
    match status {
        AdminRomStatus::Active => {
            qb.push("r.status = ");
            qb.push_bind(STATUS_NORMAL);
        }
        AdminRomStatus::Trash => {
            qb.push("r.status = ");
            qb.push_bind(STATUS_DELETED);
            qb.push(" AND r.removed_by_admin_at IS NULL");
        }
        AdminRomStatus::Removed => {
            qb.push("r.status = ");
            qb.push_bind(STATUS_DELETED);
            qb.push(" AND r.removed_by_admin_at IS NOT NULL");
        }
    }
}

async fn list_admin_roms(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<AdminRomsQuery>,
) -> AppResult<Json<Value>> {
    let admin = auth::require_admin(&state, &headers).await?;
    let status_filter = parse_admin_rom_status(query.status.as_deref())?;
    let experimental_enabled = state.config().experimental_unverified_enabled;
    let pool = state.pool();
    let (page, limit, offset) = parse_pagination(query.page, query.limit);
    let search = build_search_spec(query.q.as_deref());
    let platform = normalize_filter(query.platform.as_deref(), true);

    let mut ids_qb = QueryBuilder::<Postgres>::new("SELECT r.id FROM roms r WHERE ");
    push_admin_rom_status_predicate(&mut ids_qb, status_filter);
    if let Some(ref plat) = platform {
        ids_qb.push(" AND r.platform = ");
        ids_qb.push_bind(plat);
    }
    push_search_predicates(&mut ids_qb, &search);
    ids_qb.push(" ORDER BY ");
    push_search_rank_order(&mut ids_qb, &search);
    match status_filter {
        AdminRomStatus::Active => ids_qb.push("r.created_at DESC, r.id DESC"),
        AdminRomStatus::Trash => ids_qb.push("r.updated_at DESC, r.id DESC"),
        AdminRomStatus::Removed => ids_qb.push("r.removed_by_admin_at DESC, r.id DESC"),
    };
    ids_qb.push(" LIMIT ");
    ids_qb.push_bind(limit);
    ids_qb.push(" OFFSET ");
    ids_qb.push_bind(offset);

    let mut count_qb = QueryBuilder::<Postgres>::new("SELECT COUNT(*)::BIGINT FROM roms r WHERE ");
    push_admin_rom_status_predicate(&mut count_qb, status_filter);
    if let Some(ref plat) = platform {
        count_qb.push(" AND r.platform = ");
        count_qb.push_bind(plat);
    }
    push_search_predicates(&mut count_qb, &search);

    let (page_ids, total): (Vec<i64>, i64) = tokio::try_join!(
        async {
            ids_qb
                .build_query_scalar::<i64>()
                .fetch_all(pool)
                .await
                .map_err(map_sqlx_error)
        },
        async {
            count_qb
                .build_query_scalar::<i64>()
                .fetch_one(pool)
                .await
                .map_err(map_sqlx_error)
        }
    )?;

    let load_version_counts = status_filter == AdminRomStatus::Active;
    let cards = hydrate_cards_by_ids(
        pool,
        &page_ids,
        Some(&admin),
        experimental_enabled,
        true,
        load_version_counts,
    )
    .await?;
    let has_more = offset.saturating_add(cards.len() as i64) < total;

    Ok(Json(json!({
        "roms": cards,
        "total": total,
        "page": page,
        "limit": limit,
        "hasMore": has_more,
    })))
}
