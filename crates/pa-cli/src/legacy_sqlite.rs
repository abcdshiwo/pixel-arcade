use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, anyhow, bail};
use chrono::{DateTime, Utc};
use pa_core::canonical::sha256_hex;
use pa_core::platforms::is_valid_png_magic;
use rusqlite::{Connection, OpenFlags};
use serde::{Deserialize, Serialize};

use crate::zip_det::validate_safe_zip_member_name;

pub const REQUIRED_MIGRATION_PHASE: &str = "contracted";
pub const SRAM_SLOT: i32 = -1;
pub const MAX_SAVE_COMPANION_PNG_BYTES: u64 = 2 * 1024 * 1024; // 2 MiB
pub const LEGACY_STATUS_DELETED: i32 = 0;
pub const LEGACY_STATUS_NORMAL: i32 = 1;

pub const REQUIRED_LEGACY_TABLES: [&str; 17] = [
    "library_migration_state",
    "settings",
    "users",
    "sessions",
    "assets",
    "core_artifacts",
    "import_batches",
    "roms",
    "rom_builds",
    "rom_asset_refs",
    "favorites",
    "rooms",
    "save_states",
    "build_validation_runs",
    "batch_build_refs",
    "build_source_members",
    "import_operations",
];

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LegacySetting {
    pub key: String,
    pub value: String,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LegacyUser {
    pub id: i64,
    pub username: String,
    pub password_hash: String,
    pub role: String,
    pub status: i32,
    pub used_bytes: i64,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

impl LegacyUser {
    pub fn is_active(&self) -> bool {
        self.status == LEGACY_STATUS_NORMAL
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LegacySession {
    pub id: i64,
    pub user_id: i64,
    pub token: String,
    pub ip: Option<String>,
    pub user_agent: Option<String>,
    pub expires_at: DateTime<Utc>,
    pub last_activity_at: DateTime<Utc>,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LegacyAsset {
    pub id: i64,
    pub kind: String,
    pub file_path: String,
    pub mime_type: Option<String>,
    pub file_size: i64,
    pub sha256: String,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LegacyCoreArtifact {
    pub id: i64,
    pub core_name: String,
    pub display_version: String,
    pub source_commit: Option<String>,
    pub js_asset_id: i64,
    pub js_sha256: String,
    pub wasm_asset_id: i64,
    pub wasm_sha256: String,
    pub dat_asset_id: Option<i64>,
    pub dat_sha256: Option<String>,
    pub bios_asset_id: Option<i64>,
    pub bios_manifest_sha256: Option<String>,
    pub artifact_fingerprint: String,
    pub provenance_json: Option<String>,
    pub is_enabled: bool,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LegacyImportBatch {
    pub id: String,
    pub owner_user_id: i64,
    pub cold_source_sha256: String,
    pub manifest_sha256: String,
    pub planned_count: i64,
    pub actual_count: i64,
    pub total_bytes: i64,
    pub status: String,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    pub published_at: Option<DateTime<Utc>>,
    pub rolled_back_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LegacyRom {
    pub id: i64,
    pub user_id: i64,
    pub title: String,
    pub platform: String,
    pub file_name: String,
    pub file_path: String,
    pub file_size: i64,
    pub is_public: bool,
    pub parent_rom_id: Option<i64>,
    pub set_name_normalized: String,
    pub variant_kind: Option<String>,
    pub dat_parent_set_name: Option<String>,
    pub family_root_set_name: Option<String>,
    pub version_label: Option<String>,
    pub active_build_id: Option<i64>,
    pub active_thumbnail_ref_id: Option<i64>,
    pub status: i32,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

impl LegacyRom {
    pub fn is_active(&self) -> bool {
        self.status == LEGACY_STATUS_NORMAL
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LegacyRomBuild {
    pub id: i64,
    pub rom_id: i64,
    pub core_artifact_id: i64,
    pub archive_asset_id: Option<i64>,
    pub archive_sha256: Option<String>,
    pub content_manifest_sha256: String,
    pub build_fingerprint: String,
    pub static_status: String,
    pub static_failure_code: Option<String>,
    pub static_failure_details_json: Option<String>,
    pub archive_layout: String,
    pub runtime_parent_build_id: Option<i64>,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LegacyRomAssetRef {
    pub id: i64,
    pub rom_id: i64,
    pub asset_id: i64,
    pub match_kind: String,
    pub source_set_name: Option<String>,
    pub source_file_sha256: Option<String>,
    pub import_batch_id: Option<String>,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LegacyFavorite {
    pub user_id: i64,
    pub rom_id: i64,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LegacyRoom {
    pub id: i64,
    pub code: String,
    pub host_user_id: i64,
    pub rom_id: i64,
    pub rom_build_id: i64,
    pub name: String,
    pub is_public: bool,
    pub allow_play: bool,
    pub password_hash: Option<String>,
    pub status: i32,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    pub closed_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LegacySaveState {
    pub id: i64,
    pub user_id: i64,
    pub rom_id: i64,
    pub rom_build_id: i64,
    pub build_fingerprint: String,
    pub core_artifact_fingerprint: String,
    pub content_manifest_sha256: String,
    pub slot: i32,
    pub file_path: String,
    pub file_size: i64,
    pub status: i32,
    pub updated_at: DateTime<Utc>,
}

impl LegacySaveState {
    pub fn is_active(&self) -> bool {
        self.status == LEGACY_STATUS_NORMAL
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LegacyBuildValidationRun {
    pub id: i64,
    pub rom_build_id: i64,
    pub browser_sha256: String,
    pub harness_version: String,
    pub core_artifact_fingerprint: String,
    pub bios_manifest_sha256: Option<String>,
    pub result: String,
    pub failure_code: Option<String>,
    pub log_asset_id: Option<i64>,
    pub frame_asset_id: Option<i64>,
    pub acceptance: String,
    pub accepted_at: Option<DateTime<Utc>>,
    pub accepted_by: Option<i64>,
    pub policy_version: Option<String>,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LegacyBatchBuildRef {
    pub import_batch_id: String,
    pub rom_build_id: i64,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LegacyBuildSourceMember {
    pub import_batch_id: String,
    pub rom_build_id: i64,
    pub source_archive_path: String,
    pub member_name: String,
    pub member_role: String,
    pub member_order: i64,
    pub member_size: i64,
    pub crc32: String,
    pub sha256: String,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LegacyImportOperation {
    pub id: i64,
    pub import_batch_id: String,
    pub sequence: i64,
    pub operation_kind: String,
    pub entity_type: String,
    pub entity_key: String,
    pub before_json: Option<String>,
    pub after_json: Option<String>,
    pub reverted_at: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResolvedCompanionPng {
    pub source_path: PathBuf,
    pub target_blob_key: String,
    pub file_size: u64,
    pub sha256: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResolvedLegacySaveState {
    pub row: LegacySaveState,
    pub is_active: bool,
    pub source_path: PathBuf,
    pub source_exists: bool,
    pub source_file_size: Option<u64>,
    pub source_sha256: Option<String>,
    pub target_blob_key: String,
    pub companion_png: Option<ResolvedCompanionPng>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LegacySnapshot {
    pub migration_phase: String,
    pub settings: Vec<LegacySetting>,
    pub users: Vec<LegacyUser>,
    pub sessions: Vec<LegacySession>,
    pub assets: Vec<LegacyAsset>,
    pub core_artifacts: Vec<LegacyCoreArtifact>,
    pub import_batches: Vec<LegacyImportBatch>,
    /// Topologically sorted so parent rows (`parent_rom_id IS NULL`) always precede children.
    pub roms: Vec<LegacyRom>,
    /// Topologically sorted so standalone rows (`runtime_parent_build_id IS NULL`) always precede split children.
    pub rom_builds: Vec<LegacyRomBuild>,
    pub rom_asset_refs: Vec<LegacyRomAssetRef>,
    pub favorites: Vec<LegacyFavorite>,
    pub rooms: Vec<LegacyRoom>,
    pub save_states: Vec<LegacySaveState>,
    pub resolved_save_states: Vec<ResolvedLegacySaveState>,
    pub build_validation_runs: Vec<LegacyBuildValidationRun>,
    pub batch_build_refs: Vec<LegacyBatchBuildRef>,
    pub build_source_members: Vec<LegacyBuildSourceMember>,
    pub import_operations: Vec<LegacyImportOperation>,
    pub user_used_bytes: BTreeMap<i64, i64>,
}

fn epoch_secs_to_utc(secs: i64, field: &str) -> anyhow::Result<DateTime<Utc>> {
    DateTime::from_timestamp(secs, 0)
        .ok_or_else(|| anyhow!("out-of-range Unix epoch timestamp {secs} for {field}"))
}

fn opt_epoch_secs_to_utc(secs: Option<i64>, field: &str) -> anyhow::Result<Option<DateTime<Utc>>> {
    secs.map(|s| epoch_secs_to_utc(s, field)).transpose()
}

fn int_to_bool(val: i64, field: &str) -> anyhow::Result<bool> {
    match val {
        0 => Ok(false),
        1 => Ok(true),
        other => bail!("expected 0 or 1 boolean integer for {field}, got {other}"),
    }
}

/// Level-order BFS topological sort:
/// - Wave 0 contains all root items (`parent_id(item) == None`) sorted by `id ASC`.
/// - Wave `k` contains all children whose parent was emitted in Wave `k - 1`, sorted by `id ASC`.
///
/// Guarantees every root precedes all children, every parent precedes its descendants across
/// arbitrary depth chains, deterministic `id ASC` tie-breaking, and clean cycle/missing-parent errors.
fn bfs_topological_sort<T, FId, FParent>(
    items: Vec<T>,
    label: &str,
    get_id: FId,
    get_parent_id: FParent,
) -> anyhow::Result<Vec<T>>
where
    FId: Fn(&T) -> i64,
    FParent: Fn(&T) -> Option<i64>,
{
    let total = items.len();
    let mut by_id: HashMap<i64, T> = HashMap::with_capacity(total);
    for item in items {
        let id = get_id(&item);
        if by_id.insert(id, item).is_some() {
            bail!("duplicate {label} id {id}");
        }
    }

    let mut children_of: HashMap<i64, Vec<i64>> = HashMap::new();
    let mut current_wave: Vec<i64> = Vec::new();

    for (&id, item) in &by_id {
        match get_parent_id(item) {
            None => current_wave.push(id),
            Some(parent_id) => {
                if parent_id == id {
                    bail!("{label} {id} has a self-referential parent cycle ({id} -> {id})");
                }
                if !by_id.contains_key(&parent_id) {
                    bail!("{label} {id} references missing parent {parent_id}");
                }
                children_of.entry(parent_id).or_default().push(id);
            }
        }
    }

    current_wave.sort_unstable();
    let mut ordered = Vec::with_capacity(total);

    while !current_wave.is_empty() {
        let mut next_wave = Vec::new();
        for id in current_wave {
            let item = by_id
                .remove(&id)
                .expect("each node visited at most once in tree/DAG BFS");
            ordered.push(item);
            if let Some(mut kids) = children_of.remove(&id) {
                next_wave.append(&mut kids);
            }
        }
        next_wave.sort_unstable();
        current_wave = next_wave;
    }

    if ordered.len() != total {
        let mut cyclic_ids: Vec<i64> = by_id.keys().copied().collect();
        cyclic_ids.sort_unstable();
        bail!(
            "cycle detected in {label} parent hierarchy involving IDs: {:?}",
            cyclic_ids
        );
    }

    Ok(ordered)
}

pub fn topological_sort_roms(roms: Vec<LegacyRom>) -> anyhow::Result<Vec<LegacyRom>> {
    bfs_topological_sort(roms, "roms", |r| r.id, |r| r.parent_rom_id)
}

pub fn topological_sort_rom_builds(
    builds: Vec<LegacyRomBuild>,
) -> anyhow::Result<Vec<LegacyRomBuild>> {
    for build in &builds {
        match (build.archive_layout.as_str(), build.runtime_parent_build_id) {
            ("standalone", None) | ("split", Some(_)) => {}
            ("standalone", Some(pid)) => {
                bail!(
                    "rom_build {} has standalone archive_layout with runtime_parent_build_id={pid}",
                    build.id
                );
            }
            ("split", None) => {
                bail!(
                    "rom_build {} has split archive_layout without runtime_parent_build_id",
                    build.id
                );
            }
            (other, _) => {
                bail!(
                    "rom_build {} has unknown archive_layout {other:?}",
                    build.id
                );
            }
        }
    }
    bfs_topological_sort(
        builds,
        "rom_builds",
        |b| b.id,
        |b| b.runtime_parent_build_id,
    )
}

/// Resolves a legacy `assets.file_path` (e.g. `sha256/ab/<64-hex>`) safely inside `legacy_asset_root`.
pub fn resolve_legacy_asset_path(
    legacy_asset_root: &Path,
    asset: &LegacyAsset,
) -> anyhow::Result<PathBuf> {
    validate_safe_zip_member_name(&asset.file_path)
        .with_context(|| format!("asset {} has unsafe relative file_path", asset.id))?;
    let mut path = legacy_asset_root.to_path_buf();
    for segment in asset.file_path.split('/') {
        path.push(segment);
    }
    Ok(path)
}

fn validate_safe_path_segment(segment: &str, label: &str) -> anyhow::Result<()> {
    if segment.is_empty()
        || segment == "."
        || segment == ".."
        || segment.contains('/')
        || segment.contains('\\')
        || segment.contains('\0')
    {
        bail!("{label} must be a single safe path segment, got {segment:?}");
    }
    Ok(())
}

/// Extracts a safe user-scoped relative path (`"<user_id>/..."`) from a legacy `save_states.file_path`
/// value (handling absolute Linux/Windows paths containing a `saves/` segment as well as relative paths),
/// rejecting traversal segments and cross-user references.
fn extract_safe_user_save_subpath(raw_file_path: &str, user_id: i64) -> Option<String> {
    let normalized = raw_file_path.trim().replace('\\', "/");
    if normalized.is_empty() {
        return None;
    }
    let stripped = normalized.strip_prefix("./").unwrap_or(&normalized);

    let segments: Vec<&str> = stripped.split('/').filter(|s| !s.is_empty()).collect();
    let candidate_rel = if let Some(saves_idx) = segments
        .iter()
        .rposition(|seg| seg.eq_ignore_ascii_case("saves"))
    {
        if saves_idx + 1 >= segments.len() {
            return None;
        }
        segments[saves_idx + 1..].join("/")
    } else if !stripped.starts_with('/') && !stripped.contains(':') {
        stripped.to_string()
    } else {
        return None;
    };

    if validate_safe_zip_member_name(&candidate_rel).is_err() {
        return None;
    }
    let expected_user_prefix = user_id.to_string();
    let first_seg = candidate_rel.split('/').next()?;
    if first_seg != expected_user_prefix {
        return None;
    }
    Some(candidate_rel)
}

/// Walks `rel_posix` under `base_dir` segment-by-segment, rejecting any symlinks along the path.
/// Returns `Ok(Some(full_path))` if a regular file exists at the leaf, `Ok(None)` if not found.
fn probe_non_symlink_regular_file(
    base_dir: &Path,
    rel_posix: &str,
    label: &str,
) -> anyhow::Result<Option<PathBuf>> {
    validate_safe_zip_member_name(rel_posix)
        .with_context(|| format!("{label} has unsafe relative path {rel_posix:?}"))?;

    if let Ok(root_meta) = fs::symlink_metadata(base_dir)
        && root_meta.file_type().is_symlink()
    {
        bail!(
            "{label} root directory must not be a symlink: {}",
            base_dir.display()
        );
    }

    let mut cursor = base_dir.to_path_buf();
    let parts: Vec<&str> = rel_posix.split('/').collect();
    for (idx, seg) in parts.iter().enumerate() {
        cursor.push(seg);
        let is_last = idx + 1 == parts.len();
        match fs::symlink_metadata(&cursor) {
            Ok(meta) => {
                if meta.file_type().is_symlink() {
                    bail!(
                        "{label} must not traverse or target a symlink: {}",
                        cursor.display()
                    );
                }
                if is_last && !meta.is_file() {
                    bail!(
                        "{label} must be a regular non-symlink file: {}",
                        cursor.display()
                    );
                }
                if !is_last && !meta.is_dir() {
                    return Ok(None);
                }
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                return Ok(None);
            }
            Err(err) => {
                return Err(err).with_context(|| {
                    format!("failed to stat {label} component {}", cursor.display())
                });
            }
        }
    }
    Ok(Some(cursor))
}

/// Resolves a `save_states` row against `legacy_saves_dir`:
/// - Probes primary contracted layout `<legacy_saves_dir>/<user_id>/<build_fingerprint>/{sram.sav | slot-<n>.state}`,
///   historical pre-backfill baseline layout `<legacy_saves_dir>/<user_id>/<rom_id>.s<n>.state`,
///   and any user-scoped relative suffix preserved in `row.file_path` (e.g. `saves/<uid>/<rom_id>/<n>.state`)
/// - Maps canonical target BlobStore key `"saves/{user_id}/{build_fingerprint}/{sram.sav | slot-<n>.state}"`
/// - Discovers optional companion `slot-<n>.png` (valid 8-byte PNG magic, `<= 2 MiB`) for `slot >= 0`
/// - Gracefully handles `status == 0` soft-deleted rows whose disk file was already unlinked
pub fn resolve_legacy_save_state(
    legacy_saves_dir: &Path,
    row: &LegacySaveState,
) -> anyhow::Result<ResolvedLegacySaveState> {
    if row.user_id <= 0 {
        bail!(
            "save_states {} has non-positive user_id {}",
            row.id,
            row.user_id
        );
    }
    validate_safe_path_segment(
        &row.build_fingerprint,
        &format!("save_states {} build_fingerprint", row.id),
    )?;
    if row.slot < SRAM_SLOT {
        bail!("save_states {} has invalid slot {}", row.id, row.slot);
    }

    let file_name = if row.slot == SRAM_SLOT {
        "sram.sav".to_string()
    } else {
        format!("slot-{}.state", row.slot)
    };

    let primary_rel = format!("{}/{}/{}", row.user_id, row.build_fingerprint, file_name);
    let primary_source_path = legacy_saves_dir
        .join(row.user_id.to_string())
        .join(&row.build_fingerprint)
        .join(&file_name);
    let target_blob_key = format!(
        "saves/{}/{}/{}",
        row.user_id, row.build_fingerprint, file_name
    );
    let is_active = row.is_active();

    let mut candidate_rels = vec![primary_rel.clone()];
    if row.slot >= 0 && row.rom_id > 0 {
        let baseline_rel = format!("{}/{}.s{}.state", row.user_id, row.rom_id, row.slot);
        if !candidate_rels.contains(&baseline_rel) {
            candidate_rels.push(baseline_rel);
        }
    }
    if let Some(extracted_rel) = extract_safe_user_save_subpath(&row.file_path, row.user_id)
        && !candidate_rels.contains(&extracted_rel)
    {
        candidate_rels.push(extracted_rel);
    }

    let mut matched: Option<(String, PathBuf)> = None;
    for rel in &candidate_rels {
        if let Some(found_path) = probe_non_symlink_regular_file(
            legacy_saves_dir,
            rel,
            &format!("save_states {} source file", row.id),
        )? {
            matched = Some((rel.clone(), found_path));
            break;
        }
    }

    let (matched_rel_opt, source_path, source_exists, source_file_size, source_sha256) =
        match matched {
            Some((matched_rel, found_path)) => {
                let bytes = fs::read(&found_path).with_context(|| {
                    format!(
                        "failed to read save_states {} file {}",
                        row.id,
                        found_path.display()
                    )
                })?;
                (
                    Some(matched_rel),
                    found_path,
                    true,
                    Some(bytes.len() as u64),
                    Some(sha256_hex(&bytes)),
                )
            }
            None => {
                if is_active {
                    bail!(
                        "live save_states {} (status={}) is missing its disk file: {}",
                        row.id,
                        row.status,
                        primary_source_path.display()
                    );
                }
                (None, primary_source_path, false, None, None)
            }
        };

    let companion_png = if row.slot >= 0 && source_exists {
        let png_name = format!("slot-{}.png", row.slot);
        let primary_png_rel = format!("{}/{}/{}", row.user_id, row.build_fingerprint, png_name);
        let mut png_candidates = vec![primary_png_rel];
        if let Some(ref matched_rel) = matched_rel_opt
            && let Some(stem_rel) = matched_rel.strip_suffix(".state")
        {
            let sibling_png_rel = format!("{stem_rel}.png");
            if !png_candidates.contains(&sibling_png_rel) {
                png_candidates.push(sibling_png_rel);
            }
        }

        let mut found_png_path: Option<PathBuf> = None;
        for png_rel in &png_candidates {
            if let Some(p) = probe_non_symlink_regular_file(
                legacy_saves_dir,
                png_rel,
                &format!("companion PNG for save_states {}", row.id),
            )? {
                found_png_path = Some(p);
                break;
            }
        }

        if let Some(png_path) = found_png_path {
            let meta = fs::symlink_metadata(&png_path).with_context(|| {
                format!(
                    "failed to stat companion PNG for save_states {}: {}",
                    row.id,
                    png_path.display()
                )
            })?;
            if meta.len() > MAX_SAVE_COMPANION_PNG_BYTES {
                bail!(
                    "companion PNG for save_states {} exceeds 2 MiB limit ({} bytes): {}",
                    row.id,
                    meta.len(),
                    png_path.display()
                );
            }
            let png_bytes = fs::read(&png_path).with_context(|| {
                format!(
                    "failed to read companion PNG for save_states {}: {}",
                    row.id,
                    png_path.display()
                )
            })?;
            if png_bytes.len() as u64 > MAX_SAVE_COMPANION_PNG_BYTES {
                bail!(
                    "companion PNG for save_states {} exceeds 2 MiB limit",
                    row.id
                );
            }
            if !is_valid_png_magic(&png_bytes) {
                bail!(
                    "companion PNG for save_states {} has invalid 8-byte PNG magic: {}",
                    row.id,
                    png_path.display()
                );
            }
            Some(ResolvedCompanionPng {
                source_path: png_path,
                target_blob_key: format!(
                    "saves/{}/{}/{}",
                    row.user_id, row.build_fingerprint, png_name
                ),
                file_size: png_bytes.len() as u64,
                sha256: sha256_hex(&png_bytes),
            })
        } else {
            None
        }
    } else {
        None
    };

    Ok(ResolvedLegacySaveState {
        row: row.clone(),
        is_active,
        source_path,
        source_exists,
        source_file_size,
        source_sha256,
        target_blob_key,
        companion_png,
    })
}

/// Computes per-user `used_bytes` across live owned ROM archives (`rom.status == 1`)
/// and manual thumbnails (`rom_asset_refs.import_batch_id IS NULL`).
pub fn compute_user_used_bytes(
    users: &[LegacyUser],
    roms: &[LegacyRom],
    rom_builds: &[LegacyRomBuild],
    rom_asset_refs: &[LegacyRomAssetRef],
    assets: &[LegacyAsset],
) -> BTreeMap<i64, i64> {
    let mut used_by_user: BTreeMap<i64, i64> = users.iter().map(|u| (u.id, 0_i64)).collect();
    let asset_by_id: HashMap<i64, &LegacyAsset> = assets.iter().map(|a| (a.id, a)).collect();
    let build_by_id: HashMap<i64, &LegacyRomBuild> = rom_builds.iter().map(|b| (b.id, b)).collect();
    let ref_by_id: HashMap<i64, &LegacyRomAssetRef> =
        rom_asset_refs.iter().map(|r| (r.id, r)).collect();

    for rom in roms {
        if !rom.is_active() {
            continue;
        }
        let archive_bytes = rom
            .active_build_id
            .and_then(|bid| build_by_id.get(&bid))
            .and_then(|build| build.archive_asset_id)
            .and_then(|aid| asset_by_id.get(&aid))
            .map(|asset| asset.file_size.max(0))
            .unwrap_or_else(|| rom.file_size.max(0));

        let manual_thumb_bytes = rom
            .active_thumbnail_ref_id
            .and_then(|rid| ref_by_id.get(&rid))
            .filter(|r| r.import_batch_id.is_none())
            .and_then(|r| asset_by_id.get(&r.asset_id))
            .map(|asset| asset.file_size.max(0))
            .unwrap_or(0);

        let entry = used_by_user.entry(rom.user_id).or_insert(0);
        *entry = entry
            .saturating_add(archive_bytes)
            .saturating_add(manual_thumb_bytes);
    }

    used_by_user
}

fn verify_contracted_database(conn: &Connection) -> anyhow::Result<String> {
    let mut stmt = conn
        .prepare("SELECT name FROM sqlite_master WHERE type = 'table'")
        .context("failed to query sqlite_master table list")?;
    let rows = stmt
        .query_map([], |row| row.get::<_, String>(0))
        .context("failed to iterate sqlite_master tables")?;
    let mut present = HashSet::new();
    for name in rows {
        present.insert(name.context("failed to read table name from sqlite_master")?);
    }

    let missing: Vec<&str> = REQUIRED_LEGACY_TABLES
        .iter()
        .copied()
        .filter(|t| !present.contains(*t))
        .collect();
    if !missing.is_empty() {
        bail!(
            "legacy SQLite database is missing required contracted tables: {}",
            missing.join(", ")
        );
    }

    let phase: Option<String> = conn
        .query_row(
            "SELECT phase FROM library_migration_state WHERE id = 1",
            [],
            |row| row.get(0),
        )
        .map(Some)
        .or_else(|err| match err {
            rusqlite::Error::QueryReturnedNoRows => Ok(None),
            other => Err(other),
        })
        .context("failed to read library_migration_state")?;

    match phase.as_deref() {
        Some(REQUIRED_MIGRATION_PHASE) => Ok(REQUIRED_MIGRATION_PHASE.to_string()),
        Some(other) => bail!(
            "legacy SQLite database must be in migration phase {:?}, got {:?}",
            REQUIRED_MIGRATION_PHASE,
            other
        ),
        None => {
            bail!("legacy SQLite database lacks singleton row in library_migration_state (id = 1)")
        }
    }
}

/// Opens a legacy `childhood-arcade` SQLite `app.db` in read-only mode (`SQLITE_OPEN_READ_ONLY`),
/// verifies `library_migration_state.phase == "contracted"`, loads all 16 data tables,
/// topologically orders `roms` and `rom_builds`, resolves save state files & companion PNGs,
/// and computes per-user `used_bytes`.
pub fn load_legacy_snapshot(
    db_path: &Path,
    legacy_saves_dir: &Path,
) -> anyhow::Result<LegacySnapshot> {
    let conn = Connection::open_with_flags(db_path, OpenFlags::SQLITE_OPEN_READ_ONLY)
        .with_context(|| {
            format!(
                "failed to open legacy SQLite database read-only: {}",
                db_path.display()
            )
        })?;
    load_legacy_snapshot_from_connection(&conn, legacy_saves_dir)
}

/// Reads and validates a legacy `childhood-arcade` snapshot from an open `rusqlite::Connection`.
pub fn load_legacy_snapshot_from_connection(
    conn: &Connection,
    legacy_saves_dir: &Path,
) -> anyhow::Result<LegacySnapshot> {
    let migration_phase = verify_contracted_database(conn)?;

    // 1. settings
    let settings = {
        let mut stmt =
            conn.prepare("SELECT key, value, updated_at FROM settings ORDER BY key ASC")?;
        let iter = stmt.query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, i64>(2)?,
            ))
        })?;
        let mut out = Vec::new();
        for item in iter {
            let (key, value, updated_at) = item?;
            out.push(LegacySetting {
                updated_at: epoch_secs_to_utc(updated_at, "settings.updated_at")?,
                key,
                value,
            });
        }
        out
    };

    // 2. users
    let mut users = {
        let mut stmt = conn.prepare(
            "SELECT id, username, password_hash, role, status, created_at, updated_at
             FROM users ORDER BY id ASC",
        )?;
        let iter = stmt.query_map([], |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
                row.get::<_, i32>(4)?,
                row.get::<_, i64>(5)?,
                row.get::<_, i64>(6)?,
            ))
        })?;
        let mut out = Vec::new();
        for item in iter {
            let (id, username, password_hash, role, status, created_at, updated_at) = item?;
            out.push(LegacyUser {
                id,
                username,
                password_hash,
                role,
                status,
                used_bytes: 0,
                created_at: epoch_secs_to_utc(created_at, "users.created_at")?,
                updated_at: epoch_secs_to_utc(updated_at, "users.updated_at")?,
            });
        }
        out
    };

    // 3. sessions
    let sessions = {
        let mut stmt = conn.prepare(
            "SELECT id, user_id, token, ip, user_agent, expires_at, last_activity_at, created_at
             FROM sessions ORDER BY id ASC",
        )?;
        let iter = stmt.query_map([], |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, i64>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, Option<String>>(3)?,
                row.get::<_, Option<String>>(4)?,
                row.get::<_, i64>(5)?,
                row.get::<_, i64>(6)?,
                row.get::<_, i64>(7)?,
            ))
        })?;
        let mut out = Vec::new();
        for item in iter {
            let (id, user_id, token, ip, user_agent, expires_at, last_activity_at, created_at) =
                item?;
            out.push(LegacySession {
                id,
                user_id,
                token,
                ip,
                user_agent,
                expires_at: epoch_secs_to_utc(expires_at, "sessions.expires_at")?,
                last_activity_at: epoch_secs_to_utc(last_activity_at, "sessions.last_activity_at")?,
                created_at: epoch_secs_to_utc(created_at, "sessions.created_at")?,
            });
        }
        out
    };

    // 4. assets
    let assets = {
        let mut stmt = conn.prepare(
            "SELECT id, kind, file_path, mime_type, file_size, sha256, created_at
             FROM assets ORDER BY id ASC",
        )?;
        let iter = stmt.query_map([], |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, Option<String>>(3)?,
                row.get::<_, i64>(4)?,
                row.get::<_, String>(5)?,
                row.get::<_, i64>(6)?,
            ))
        })?;
        let mut out = Vec::new();
        for item in iter {
            let (id, kind, file_path, mime_type, file_size, sha256, created_at) = item?;
            out.push(LegacyAsset {
                id,
                kind,
                file_path,
                mime_type,
                file_size,
                sha256,
                created_at: epoch_secs_to_utc(created_at, "assets.created_at")?,
            });
        }
        out
    };

    // 5. core_artifacts
    let core_artifacts = {
        let mut stmt = conn.prepare(
            "SELECT id, core_name, display_version, source_commit,
                    js_asset_id, js_sha256, wasm_asset_id, wasm_sha256,
                    dat_asset_id, dat_sha256, bios_asset_id, bios_manifest_sha256,
                    artifact_fingerprint, provenance_json, is_enabled, created_at
             FROM core_artifacts ORDER BY id ASC",
        )?;
        let iter = stmt.query_map([], |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, Option<String>>(3)?,
                row.get::<_, i64>(4)?,
                row.get::<_, String>(5)?,
                row.get::<_, i64>(6)?,
                row.get::<_, String>(7)?,
                row.get::<_, Option<i64>>(8)?,
                row.get::<_, Option<String>>(9)?,
                row.get::<_, Option<i64>>(10)?,
                row.get::<_, Option<String>>(11)?,
                row.get::<_, String>(12)?,
                row.get::<_, Option<String>>(13)?,
                row.get::<_, i64>(14)?,
                row.get::<_, i64>(15)?,
            ))
        })?;
        let mut out = Vec::new();
        for item in iter {
            let (
                id,
                core_name,
                display_version,
                source_commit,
                js_asset_id,
                js_sha256,
                wasm_asset_id,
                wasm_sha256,
                dat_asset_id,
                dat_sha256,
                bios_asset_id,
                bios_manifest_sha256,
                artifact_fingerprint,
                provenance_json,
                is_enabled,
                created_at,
            ) = item?;
            out.push(LegacyCoreArtifact {
                id,
                core_name,
                display_version,
                source_commit,
                js_asset_id,
                js_sha256,
                wasm_asset_id,
                wasm_sha256,
                dat_asset_id,
                dat_sha256,
                bios_asset_id,
                bios_manifest_sha256,
                artifact_fingerprint,
                provenance_json,
                is_enabled: int_to_bool(is_enabled, "core_artifacts.is_enabled")?,
                created_at: epoch_secs_to_utc(created_at, "core_artifacts.created_at")?,
            });
        }
        out
    };

    // 6. import_batches
    let import_batches = {
        let mut stmt = conn.prepare(
            "SELECT id, owner_user_id, cold_source_sha256, manifest_sha256,
                    planned_count, actual_count, total_bytes, status,
                    created_at, updated_at, published_at, rolled_back_at
             FROM import_batches ORDER BY id ASC",
        )?;
        let iter = stmt.query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, i64>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
                row.get::<_, i64>(4)?,
                row.get::<_, i64>(5)?,
                row.get::<_, i64>(6)?,
                row.get::<_, String>(7)?,
                row.get::<_, i64>(8)?,
                row.get::<_, i64>(9)?,
                row.get::<_, Option<i64>>(10)?,
                row.get::<_, Option<i64>>(11)?,
            ))
        })?;
        let mut out = Vec::new();
        for item in iter {
            let (
                id,
                owner_user_id,
                cold_source_sha256,
                manifest_sha256,
                planned_count,
                actual_count,
                total_bytes,
                status,
                created_at,
                updated_at,
                published_at,
                rolled_back_at,
            ) = item?;
            out.push(LegacyImportBatch {
                id,
                owner_user_id,
                cold_source_sha256,
                manifest_sha256,
                planned_count,
                actual_count,
                total_bytes,
                status,
                created_at: epoch_secs_to_utc(created_at, "import_batches.created_at")?,
                updated_at: epoch_secs_to_utc(updated_at, "import_batches.updated_at")?,
                published_at: opt_epoch_secs_to_utc(published_at, "import_batches.published_at")?,
                rolled_back_at: opt_epoch_secs_to_utc(
                    rolled_back_at,
                    "import_batches.rolled_back_at",
                )?,
            });
        }
        out
    };

    // 7. roms (loaded then topologically sorted!)
    let raw_roms = {
        let mut stmt = conn.prepare(
            "SELECT id, user_id, title, platform, file_name, file_path, file_size,
                    is_public, parent_rom_id, set_name_normalized, variant_kind,
                    dat_parent_set_name, family_root_set_name, version_label,
                    active_build_id, active_thumbnail_ref_id, status, created_at, updated_at
             FROM roms ORDER BY id ASC",
        )?;
        let iter = stmt.query_map([], |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, i64>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
                row.get::<_, String>(4)?,
                row.get::<_, String>(5)?,
                row.get::<_, i64>(6)?,
                row.get::<_, i64>(7)?,
                row.get::<_, Option<i64>>(8)?,
                row.get::<_, String>(9)?,
                row.get::<_, Option<String>>(10)?,
                row.get::<_, Option<String>>(11)?,
                row.get::<_, Option<String>>(12)?,
                row.get::<_, Option<String>>(13)?,
                row.get::<_, Option<i64>>(14)?,
                row.get::<_, Option<i64>>(15)?,
                row.get::<_, i32>(16)?,
                row.get::<_, i64>(17)?,
                row.get::<_, i64>(18)?,
            ))
        })?;
        let mut out = Vec::new();
        for item in iter {
            let (
                id,
                user_id,
                title,
                platform,
                file_name,
                file_path,
                file_size,
                is_public,
                parent_rom_id,
                set_name_normalized,
                variant_kind,
                dat_parent_set_name,
                family_root_set_name,
                version_label,
                active_build_id,
                active_thumbnail_ref_id,
                status,
                created_at,
                updated_at,
            ) = item?;
            out.push(LegacyRom {
                id,
                user_id,
                title,
                platform,
                file_name,
                file_path,
                file_size,
                is_public: int_to_bool(is_public, "roms.is_public")?,
                parent_rom_id,
                set_name_normalized,
                variant_kind,
                dat_parent_set_name,
                family_root_set_name,
                version_label,
                active_build_id,
                active_thumbnail_ref_id,
                status,
                created_at: epoch_secs_to_utc(created_at, "roms.created_at")?,
                updated_at: epoch_secs_to_utc(updated_at, "roms.updated_at")?,
            });
        }
        out
    };
    let roms = topological_sort_roms(raw_roms)?;

    // 8. rom_builds (loaded then topologically sorted!)
    let raw_rom_builds = {
        let mut stmt = conn.prepare(
            "SELECT id, rom_id, core_artifact_id, archive_asset_id, archive_sha256,
                    content_manifest_sha256, build_fingerprint, static_status,
                    static_failure_code, static_failure_details_json,
                    archive_layout, runtime_parent_build_id, created_at
             FROM rom_builds ORDER BY id ASC",
        )?;
        let iter = stmt.query_map([], |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, i64>(1)?,
                row.get::<_, i64>(2)?,
                row.get::<_, Option<i64>>(3)?,
                row.get::<_, Option<String>>(4)?,
                row.get::<_, String>(5)?,
                row.get::<_, String>(6)?,
                row.get::<_, String>(7)?,
                row.get::<_, Option<String>>(8)?,
                row.get::<_, Option<String>>(9)?,
                row.get::<_, String>(10)?,
                row.get::<_, Option<i64>>(11)?,
                row.get::<_, i64>(12)?,
            ))
        })?;
        let mut out = Vec::new();
        for item in iter {
            let (
                id,
                rom_id,
                core_artifact_id,
                archive_asset_id,
                archive_sha256,
                content_manifest_sha256,
                build_fingerprint,
                static_status,
                static_failure_code,
                static_failure_details_json,
                archive_layout,
                runtime_parent_build_id,
                created_at,
            ) = item?;
            out.push(LegacyRomBuild {
                id,
                rom_id,
                core_artifact_id,
                archive_asset_id,
                archive_sha256,
                content_manifest_sha256,
                build_fingerprint,
                static_status,
                static_failure_code,
                static_failure_details_json,
                archive_layout,
                runtime_parent_build_id,
                created_at: epoch_secs_to_utc(created_at, "rom_builds.created_at")?,
            });
        }
        out
    };
    let rom_builds = topological_sort_rom_builds(raw_rom_builds)?;

    // 9. rom_asset_refs
    let rom_asset_refs = {
        let mut stmt = conn.prepare(
            "SELECT id, rom_id, asset_id, match_kind, source_set_name,
                    source_file_sha256, import_batch_id, created_at
             FROM rom_asset_refs ORDER BY id ASC",
        )?;
        let iter = stmt.query_map([], |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, i64>(1)?,
                row.get::<_, i64>(2)?,
                row.get::<_, String>(3)?,
                row.get::<_, Option<String>>(4)?,
                row.get::<_, Option<String>>(5)?,
                row.get::<_, Option<String>>(6)?,
                row.get::<_, i64>(7)?,
            ))
        })?;
        let mut out = Vec::new();
        for item in iter {
            let (
                id,
                rom_id,
                asset_id,
                match_kind,
                source_set_name,
                source_file_sha256,
                import_batch_id,
                created_at,
            ) = item?;
            out.push(LegacyRomAssetRef {
                id,
                rom_id,
                asset_id,
                match_kind,
                source_set_name,
                source_file_sha256,
                import_batch_id,
                created_at: epoch_secs_to_utc(created_at, "rom_asset_refs.created_at")?,
            });
        }
        out
    };

    // 10. favorites
    let favorites = {
        let mut stmt = conn.prepare(
            "SELECT user_id, rom_id, created_at
             FROM favorites ORDER BY user_id ASC, rom_id ASC",
        )?;
        let iter = stmt.query_map([], |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, i64>(1)?,
                row.get::<_, i64>(2)?,
            ))
        })?;
        let mut out = Vec::new();
        for item in iter {
            let (user_id, rom_id, created_at) = item?;
            out.push(LegacyFavorite {
                user_id,
                rom_id,
                created_at: epoch_secs_to_utc(created_at, "favorites.created_at")?,
            });
        }
        out
    };

    // 11. rooms
    let rooms = {
        let mut stmt = conn.prepare(
            "SELECT id, code, host_user_id, rom_id, rom_build_id, name,
                    is_public, allow_play, password_hash, status,
                    created_at, updated_at, closed_at
             FROM rooms ORDER BY id ASC",
        )?;
        let iter = stmt.query_map([], |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, i64>(2)?,
                row.get::<_, i64>(3)?,
                row.get::<_, i64>(4)?,
                row.get::<_, String>(5)?,
                row.get::<_, i64>(6)?,
                row.get::<_, i64>(7)?,
                row.get::<_, Option<String>>(8)?,
                row.get::<_, i32>(9)?,
                row.get::<_, i64>(10)?,
                row.get::<_, i64>(11)?,
                row.get::<_, Option<i64>>(12)?,
            ))
        })?;
        let mut out = Vec::new();
        for item in iter {
            let (
                id,
                code,
                host_user_id,
                rom_id,
                rom_build_id,
                name,
                is_public,
                allow_play,
                password_hash,
                status,
                created_at,
                updated_at,
                closed_at,
            ) = item?;
            out.push(LegacyRoom {
                id,
                code,
                host_user_id,
                rom_id,
                rom_build_id,
                name,
                is_public: int_to_bool(is_public, "rooms.is_public")?,
                allow_play: int_to_bool(allow_play, "rooms.allow_play")?,
                password_hash,
                status,
                created_at: epoch_secs_to_utc(created_at, "rooms.created_at")?,
                updated_at: epoch_secs_to_utc(updated_at, "rooms.updated_at")?,
                closed_at: opt_epoch_secs_to_utc(closed_at, "rooms.closed_at")?,
            });
        }
        out
    };

    // 12. save_states + disk resolution
    let save_states = {
        let mut stmt = conn.prepare(
            "SELECT id, user_id, rom_id, rom_build_id, build_fingerprint,
                    core_artifact_fingerprint, content_manifest_sha256,
                    slot, file_path, file_size, status, updated_at
             FROM save_states ORDER BY id ASC",
        )?;
        let iter = stmt.query_map([], |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, i64>(1)?,
                row.get::<_, i64>(2)?,
                row.get::<_, i64>(3)?,
                row.get::<_, String>(4)?,
                row.get::<_, String>(5)?,
                row.get::<_, String>(6)?,
                row.get::<_, i32>(7)?,
                row.get::<_, String>(8)?,
                row.get::<_, i64>(9)?,
                row.get::<_, i32>(10)?,
                row.get::<_, i64>(11)?,
            ))
        })?;
        let mut out = Vec::new();
        for item in iter {
            let (
                id,
                user_id,
                rom_id,
                rom_build_id,
                build_fingerprint,
                core_artifact_fingerprint,
                content_manifest_sha256,
                slot,
                file_path,
                file_size,
                status,
                updated_at,
            ) = item?;
            out.push(LegacySaveState {
                id,
                user_id,
                rom_id,
                rom_build_id,
                build_fingerprint,
                core_artifact_fingerprint,
                content_manifest_sha256,
                slot,
                file_path,
                file_size,
                status,
                updated_at: epoch_secs_to_utc(updated_at, "save_states.updated_at")?,
            });
        }
        out
    };

    let mut resolved_save_states = Vec::with_capacity(save_states.len());
    for save in &save_states {
        resolved_save_states.push(resolve_legacy_save_state(legacy_saves_dir, save)?);
    }

    // 13. build_validation_runs
    let build_validation_runs = {
        let mut stmt = conn.prepare(
            "SELECT id, rom_build_id, browser_sha256, harness_version,
                    core_artifact_fingerprint, bios_manifest_sha256, result,
                    failure_code, log_asset_id, frame_asset_id, acceptance,
                    accepted_at, accepted_by, policy_version, created_at
             FROM build_validation_runs ORDER BY id ASC",
        )?;
        let iter = stmt.query_map([], |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, i64>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
                row.get::<_, String>(4)?,
                row.get::<_, Option<String>>(5)?,
                row.get::<_, String>(6)?,
                row.get::<_, Option<String>>(7)?,
                row.get::<_, Option<i64>>(8)?,
                row.get::<_, Option<i64>>(9)?,
                row.get::<_, String>(10)?,
                row.get::<_, Option<i64>>(11)?,
                row.get::<_, Option<i64>>(12)?,
                row.get::<_, Option<String>>(13)?,
                row.get::<_, i64>(14)?,
            ))
        })?;
        let mut out = Vec::new();
        for item in iter {
            let (
                id,
                rom_build_id,
                browser_sha256,
                harness_version,
                core_artifact_fingerprint,
                bios_manifest_sha256,
                result,
                failure_code,
                log_asset_id,
                frame_asset_id,
                acceptance,
                accepted_at,
                accepted_by,
                policy_version,
                created_at,
            ) = item?;
            out.push(LegacyBuildValidationRun {
                id,
                rom_build_id,
                browser_sha256,
                harness_version,
                core_artifact_fingerprint,
                bios_manifest_sha256,
                result,
                failure_code,
                log_asset_id,
                frame_asset_id,
                acceptance,
                accepted_at: opt_epoch_secs_to_utc(
                    accepted_at,
                    "build_validation_runs.accepted_at",
                )?,
                accepted_by,
                policy_version,
                created_at: epoch_secs_to_utc(created_at, "build_validation_runs.created_at")?,
            });
        }
        out
    };

    // 14. batch_build_refs
    let batch_build_refs = {
        let mut stmt = conn.prepare(
            "SELECT import_batch_id, rom_build_id, created_at
             FROM batch_build_refs ORDER BY import_batch_id ASC, rom_build_id ASC",
        )?;
        let iter = stmt.query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, i64>(1)?,
                row.get::<_, i64>(2)?,
            ))
        })?;
        let mut out = Vec::new();
        for item in iter {
            let (import_batch_id, rom_build_id, created_at) = item?;
            out.push(LegacyBatchBuildRef {
                import_batch_id,
                rom_build_id,
                created_at: epoch_secs_to_utc(created_at, "batch_build_refs.created_at")?,
            });
        }
        out
    };

    // 15. build_source_members
    let build_source_members = {
        let mut stmt = conn.prepare(
            "SELECT import_batch_id, rom_build_id, source_archive_path, member_name,
                    member_role, member_order, member_size, crc32, sha256, created_at
             FROM build_source_members
             ORDER BY import_batch_id ASC, rom_build_id ASC, member_order ASC,
                      source_archive_path ASC, member_name ASC",
        )?;
        let iter = stmt.query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, i64>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
                row.get::<_, String>(4)?,
                row.get::<_, i64>(5)?,
                row.get::<_, i64>(6)?,
                row.get::<_, String>(7)?,
                row.get::<_, String>(8)?,
                row.get::<_, i64>(9)?,
            ))
        })?;
        let mut out = Vec::new();
        for item in iter {
            let (
                import_batch_id,
                rom_build_id,
                source_archive_path,
                member_name,
                member_role,
                member_order,
                member_size,
                crc32,
                sha256,
                created_at,
            ) = item?;
            out.push(LegacyBuildSourceMember {
                import_batch_id,
                rom_build_id,
                source_archive_path,
                member_name,
                member_role,
                member_order,
                member_size,
                crc32,
                sha256,
                created_at: epoch_secs_to_utc(created_at, "build_source_members.created_at")?,
            });
        }
        out
    };

    // 16. import_operations
    let import_operations = {
        let mut stmt = conn.prepare(
            "SELECT id, import_batch_id, sequence, operation_kind, entity_type,
                    entity_key, before_json, after_json, reverted_at, created_at
             FROM import_operations ORDER BY id ASC",
        )?;
        let iter = stmt.query_map([], |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, i64>(2)?,
                row.get::<_, String>(3)?,
                row.get::<_, String>(4)?,
                row.get::<_, String>(5)?,
                row.get::<_, Option<String>>(6)?,
                row.get::<_, Option<String>>(7)?,
                row.get::<_, Option<i64>>(8)?,
                row.get::<_, i64>(9)?,
            ))
        })?;
        let mut out = Vec::new();
        for item in iter {
            let (
                id,
                import_batch_id,
                sequence,
                operation_kind,
                entity_type,
                entity_key,
                before_json,
                after_json,
                reverted_at,
                created_at,
            ) = item?;
            out.push(LegacyImportOperation {
                id,
                import_batch_id,
                sequence,
                operation_kind,
                entity_type,
                entity_key,
                before_json,
                after_json,
                reverted_at: opt_epoch_secs_to_utc(reverted_at, "import_operations.reverted_at")?,
                created_at: epoch_secs_to_utc(created_at, "import_operations.created_at")?,
            });
        }
        out
    };

    // Compute per-user used_bytes and populate `user.used_bytes`.
    let user_used_bytes =
        compute_user_used_bytes(&users, &roms, &rom_builds, &rom_asset_refs, &assets);
    for user in &mut users {
        if let Some(&used) = user_used_bytes.get(&user.id) {
            user.used_bytes = used;
        }
    }

    Ok(LegacySnapshot {
        migration_phase,
        settings,
        users,
        sessions,
        assets,
        core_artifacts,
        import_batches,
        roms,
        rom_builds,
        rom_asset_refs,
        favorites,
        rooms,
        save_states,
        resolved_save_states,
        build_validation_runs,
        batch_build_refs,
        build_source_members,
        import_operations,
        user_used_bytes,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    const CONTRACTED_DDL: &str = r#"
        CREATE TABLE library_migration_state (
            id INTEGER PRIMARY KEY DEFAULT 1,
            phase TEXT NOT NULL,
            updated_at INTEGER NOT NULL
        );
        CREATE TABLE settings (
            key TEXT PRIMARY KEY,
            value TEXT NOT NULL,
            updated_at INTEGER NOT NULL
        );
        CREATE TABLE users (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            username TEXT NOT NULL UNIQUE,
            password_hash TEXT NOT NULL,
            role TEXT NOT NULL DEFAULT 'user',
            status INTEGER NOT NULL DEFAULT 1,
            created_at INTEGER NOT NULL,
            updated_at INTEGER NOT NULL
        );
        CREATE TABLE sessions (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            user_id INTEGER NOT NULL,
            token TEXT NOT NULL UNIQUE,
            ip TEXT,
            user_agent TEXT,
            expires_at INTEGER NOT NULL,
            last_activity_at INTEGER NOT NULL,
            created_at INTEGER NOT NULL
        );
        CREATE TABLE assets (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            kind TEXT NOT NULL,
            file_path TEXT NOT NULL,
            mime_type TEXT,
            file_size INTEGER NOT NULL,
            sha256 TEXT NOT NULL,
            created_at INTEGER NOT NULL
        );
        CREATE TABLE core_artifacts (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            core_name TEXT NOT NULL,
            display_version TEXT NOT NULL,
            source_commit TEXT,
            js_asset_id INTEGER NOT NULL,
            js_sha256 TEXT NOT NULL,
            wasm_asset_id INTEGER NOT NULL,
            wasm_sha256 TEXT NOT NULL,
            dat_asset_id INTEGER,
            dat_sha256 TEXT,
            bios_asset_id INTEGER,
            bios_manifest_sha256 TEXT,
            artifact_fingerprint TEXT NOT NULL,
            provenance_json TEXT,
            is_enabled INTEGER NOT NULL DEFAULT 0,
            created_at INTEGER NOT NULL
        );
        CREATE TABLE import_batches (
            id TEXT PRIMARY KEY,
            owner_user_id INTEGER NOT NULL,
            cold_source_sha256 TEXT NOT NULL,
            manifest_sha256 TEXT NOT NULL,
            planned_count INTEGER NOT NULL DEFAULT 0,
            actual_count INTEGER NOT NULL DEFAULT 0,
            total_bytes INTEGER NOT NULL DEFAULT 0,
            status TEXT NOT NULL DEFAULT 'staged',
            created_at INTEGER NOT NULL,
            updated_at INTEGER NOT NULL,
            published_at INTEGER,
            rolled_back_at INTEGER
        );
        CREATE TABLE roms (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            user_id INTEGER NOT NULL,
            title TEXT NOT NULL,
            platform TEXT NOT NULL,
            file_name TEXT NOT NULL,
            file_path TEXT NOT NULL,
            file_size INTEGER NOT NULL,
            is_public INTEGER NOT NULL DEFAULT 0,
            parent_rom_id INTEGER,
            set_name_normalized TEXT NOT NULL,
            variant_kind TEXT,
            dat_parent_set_name TEXT,
            family_root_set_name TEXT,
            version_label TEXT,
            active_build_id INTEGER,
            active_thumbnail_ref_id INTEGER,
            status INTEGER NOT NULL DEFAULT 1,
            created_at INTEGER NOT NULL,
            updated_at INTEGER NOT NULL
        );
        CREATE TABLE rom_builds (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            rom_id INTEGER NOT NULL,
            core_artifact_id INTEGER NOT NULL,
            archive_asset_id INTEGER,
            archive_sha256 TEXT,
            content_manifest_sha256 TEXT NOT NULL,
            build_fingerprint TEXT NOT NULL,
            static_status TEXT NOT NULL,
            static_failure_code TEXT,
            static_failure_details_json TEXT,
            archive_layout TEXT NOT NULL,
            runtime_parent_build_id INTEGER,
            created_at INTEGER NOT NULL
        );
        CREATE TABLE rom_asset_refs (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            rom_id INTEGER NOT NULL,
            asset_id INTEGER NOT NULL,
            match_kind TEXT NOT NULL,
            source_set_name TEXT,
            source_file_sha256 TEXT,
            import_batch_id TEXT,
            created_at INTEGER NOT NULL
        );
        CREATE TABLE favorites (
            user_id INTEGER NOT NULL,
            rom_id INTEGER NOT NULL,
            created_at INTEGER NOT NULL,
            PRIMARY KEY (user_id, rom_id)
        );
        CREATE TABLE rooms (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            code TEXT NOT NULL UNIQUE,
            host_user_id INTEGER NOT NULL,
            rom_id INTEGER NOT NULL,
            rom_build_id INTEGER NOT NULL,
            name TEXT NOT NULL,
            is_public INTEGER NOT NULL DEFAULT 1,
            allow_play INTEGER NOT NULL DEFAULT 1,
            password_hash TEXT,
            status INTEGER NOT NULL DEFAULT 1,
            created_at INTEGER NOT NULL,
            updated_at INTEGER NOT NULL,
            closed_at INTEGER
        );
        CREATE TABLE save_states (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            user_id INTEGER NOT NULL,
            rom_id INTEGER NOT NULL,
            rom_build_id INTEGER NOT NULL,
            build_fingerprint TEXT NOT NULL,
            core_artifact_fingerprint TEXT NOT NULL,
            content_manifest_sha256 TEXT NOT NULL,
            slot INTEGER NOT NULL DEFAULT 0,
            file_path TEXT NOT NULL,
            file_size INTEGER NOT NULL,
            status INTEGER NOT NULL DEFAULT 1,
            updated_at INTEGER NOT NULL
        );
        CREATE TABLE build_validation_runs (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            rom_build_id INTEGER NOT NULL,
            browser_sha256 TEXT NOT NULL,
            harness_version TEXT NOT NULL,
            core_artifact_fingerprint TEXT NOT NULL,
            bios_manifest_sha256 TEXT,
            result TEXT NOT NULL,
            failure_code TEXT,
            log_asset_id INTEGER,
            frame_asset_id INTEGER,
            acceptance TEXT NOT NULL DEFAULT 'pending',
            accepted_at INTEGER,
            accepted_by INTEGER,
            policy_version TEXT,
            created_at INTEGER NOT NULL
        );
        CREATE TABLE batch_build_refs (
            import_batch_id TEXT NOT NULL,
            rom_build_id INTEGER NOT NULL,
            created_at INTEGER NOT NULL,
            PRIMARY KEY (import_batch_id, rom_build_id)
        );
        CREATE TABLE build_source_members (
            import_batch_id TEXT NOT NULL,
            rom_build_id INTEGER NOT NULL,
            source_archive_path TEXT NOT NULL,
            member_name TEXT NOT NULL,
            member_role TEXT NOT NULL,
            member_order INTEGER NOT NULL,
            member_size INTEGER NOT NULL,
            crc32 TEXT NOT NULL,
            sha256 TEXT NOT NULL,
            created_at INTEGER NOT NULL,
            PRIMARY KEY (import_batch_id, rom_build_id, source_archive_path, member_name)
        );
        CREATE TABLE import_operations (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            import_batch_id TEXT NOT NULL,
            sequence INTEGER NOT NULL,
            operation_kind TEXT NOT NULL,
            entity_type TEXT NOT NULL,
            entity_key TEXT NOT NULL,
            before_json TEXT,
            after_json TEXT,
            reverted_at INTEGER,
            created_at INTEGER NOT NULL
        );
    "#;

    #[test]
    fn loads_contracted_snapshot_toposorts_resolves_saves_and_computes_used_bytes() {
        let tmp = TempDir::new().unwrap();
        let db_path = tmp.path().join("app.db");
        let saves_dir = tmp.path().join("saves");
        let asset_root = tmp.path().join("library-assets");
        fs::create_dir_all(&saves_dir).unwrap();
        fs::create_dir_all(&asset_root).unwrap();

        let fp_parent = "a".repeat(64);
        let fp_split = "b".repeat(64);
        let fp_manual = "c".repeat(64);
        let fp_core = "d".repeat(64);
        let sha_manifest = "e".repeat(64);

        {
            let conn = Connection::open(&db_path).unwrap();
            conn.execute_batch(CONTRACTED_DDL).unwrap();

            let ts = 1_725_000_000_i64;
            conn.execute(
                "INSERT INTO library_migration_state (id, phase, updated_at) VALUES (1, 'contracted', ?1)",
                [ts],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO settings (key, value, updated_at) VALUES ('guestPlayEnabled', '1', ?1)",
                [ts],
            )
            .unwrap();

            // Users with bcrypt hashes
            let bcrypt_admin = "$2b$10$N9qo8uLOickgx2ZMRZoMyeIjZAgcfl7p92ldGxad68LJZdL17lhWy";
            let bcrypt_player = "$2b$10$CwTycUXWue0Thq9StjUM0uJ8p3tY3G5wA0v2Q9m0p0z0x0y0w0v0u";
            conn.execute(
                "INSERT INTO users (id, username, password_hash, role, status, created_at, updated_at)
                 VALUES (1, 'admin', ?1, 'admin', 1, ?2, ?2),
                        (2, 'player1', ?3, 'user', 1, ?2, ?2)",
                rusqlite::params![bcrypt_admin, ts, bcrypt_player],
            )
            .unwrap();

            conn.execute(
                "INSERT INTO sessions (id, user_id, token, ip, user_agent, expires_at, last_activity_at, created_at)
                 VALUES (1, 2, 'tok_abc123', '127.0.0.1', 'Mozilla/5.0', ?1, ?2, ?2)",
                [ts + 86400, ts],
            )
            .unwrap();

            // Assets: core JS/WASM, parent ROM, split clone ROM, batch thumbnail, manual ROM, manual thumbnail, deleted ROM
            let assets_rows = [
                (
                    1_i64,
                    "core_js",
                    "sha256/11/11",
                    "text/javascript",
                    10_000_i64,
                    "1".repeat(64),
                ),
                (
                    2,
                    "core_wasm",
                    "sha256/22/22",
                    "application/wasm",
                    200_000,
                    "2".repeat(64),
                ),
                (
                    3,
                    "rom",
                    "sha256/33/33",
                    "application/zip",
                    50_000,
                    "3".repeat(64),
                ),
                (
                    4,
                    "rom",
                    "sha256/44/44",
                    "application/zip",
                    12_000,
                    "4".repeat(64),
                ),
                (
                    5,
                    "thumbnail",
                    "sha256/55/55",
                    "image/webp",
                    4_000,
                    "5".repeat(64),
                ),
                (
                    6,
                    "rom",
                    "sha256/66/66",
                    "application/octet-stream",
                    40_960,
                    "6".repeat(64),
                ),
                (
                    7,
                    "thumbnail",
                    "sha256/77/77",
                    "image/png",
                    8_192,
                    "7".repeat(64),
                ),
                (
                    8,
                    "rom",
                    "sha256/88/88",
                    "application/octet-stream",
                    99_999,
                    "8".repeat(64),
                ),
            ];
            for (id, kind, path, mime, size, sha) in assets_rows {
                conn.execute(
                    "INSERT INTO assets (id, kind, file_path, mime_type, file_size, sha256, created_at)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                    rusqlite::params![id, kind, path, mime, size, sha, ts],
                )
                .unwrap();
            }

            conn.execute(
                "INSERT INTO core_artifacts
                 (id, core_name, display_version, source_commit, js_asset_id, js_sha256,
                  wasm_asset_id, wasm_sha256, artifact_fingerprint, is_enabled, created_at)
                 VALUES (1, 'fbneo', 'v1.0.0.03', '2f41022', 1, ?1, 2, ?2, ?3, 1, ?4)",
                rusqlite::params!["1".repeat(64), "2".repeat(64), fp_core, ts],
            )
            .unwrap();

            conn.execute(
                "INSERT INTO import_batches
                 (id, owner_user_id, cold_source_sha256, manifest_sha256, planned_count, actual_count, total_bytes, status, created_at, updated_at, published_at)
                 VALUES ('w165-batch1', 1, ?1, ?2, 2, 2, 66000, 'published', ?3, ?3, ?3)",
                rusqlite::params!["9".repeat(64), sha_manifest, ts],
            )
            .unwrap();

            // Insert ROMs with scrambled IDs so clones have LOWER IDs than their parents!
            // - ROM 5: grand-clone of ROM 10 (owned by user 1)
            // - ROM 10: split clone of ROM 20 (owned by user 1, batch thumbnail ref 101)
            // - ROM 20: top-level parent `kof97` (owned by user 1, circular active_build_id=200, active_thumbnail_ref_id=100)
            // - ROM 25: manual NES upload `contra` (owned by user 2, active_build_id=300, manual thumbnail ref 102)
            // - ROM 30: soft-deleted ROM (owned by user 2, status=0, should NOT count toward user 2 used_bytes!)
            conn.execute(
                "INSERT INTO roms
                 (id, user_id, title, platform, file_name, file_path, file_size, is_public, parent_rom_id,
                  set_name_normalized, variant_kind, dat_parent_set_name, family_root_set_name,
                  active_build_id, active_thumbnail_ref_id, status, created_at, updated_at)
                 VALUES
                 (5,  1, 'KOF 97 Hack', 'arcade', 'kof97h.zip',   'sha256/44/44', 12000, 1, 10,   'kof97h',   'hack',     'kof97pls', 'kof97', NULL, NULL, 1, ?1, ?1),
                 (10, 1, 'KOF 97 Plus', 'arcade', 'kof97pls.zip', 'sha256/44/44', 12000, 1, 20,   'kof97pls', 'bootleg',  'kof97',    'kof97', 100,  101,  1, ?1, ?1),
                 (20, 1, 'KOF 97',      'arcade', 'kof97.zip',    'sha256/33/33', 50000, 1, NULL, 'kof97',    'official', NULL,       'kof97', 200,  100,  1, ?1, ?1),
                 (25, 2, 'Contra',      'nes',    'contra.nes',   'sha256/66/66', 40960, 0, NULL, 'contra',   NULL,       NULL,       'contra',300,  102,  1, ?1, ?1),
                 (30, 2, 'Deleted ROM', 'nes',    'old.nes',      'sha256/88/88', 99999, 0, NULL, 'old',      NULL,       NULL,       'old',   400,  NULL, 0, ?1, ?1)",
                [ts],
            )
            .unwrap();

            // Insert rom_builds where split child build (id=100) has LOWER ID than its standalone parent build (id=200)!
            conn.execute(
                "INSERT INTO rom_builds
                 (id, rom_id, core_artifact_id, archive_asset_id, archive_sha256, content_manifest_sha256,
                  build_fingerprint, static_status, archive_layout, runtime_parent_build_id, created_at)
                 VALUES
                 (100, 10, 1, 4, ?1, ?2, ?3, 'complete', 'split',      200,  ?4),
                 (200, 20, 1, 3, ?5, ?2, ?6, 'complete', 'standalone', NULL, ?4),
                 (300, 25, 1, 6, ?7, ?2, ?8, 'complete', 'standalone', NULL, ?4),
                 (400, 30, 1, 8, ?9, ?2, ?10,'complete', 'standalone', NULL, ?4)",
                rusqlite::params![
                    "4".repeat(64),
                    sha_manifest,
                    fp_split,
                    ts,
                    "3".repeat(64),
                    fp_parent,
                    "6".repeat(64),
                    fp_manual,
                    "8".repeat(64),
                    "f".repeat(64),
                ],
            )
            .unwrap();

            // rom_asset_refs: 100 & 101 are batch-imported thumbnails (import_batch_id IS NOT NULL),
            // 102 is a manual thumbnail on user 2's Contra (import_batch_id IS NULL)
            conn.execute(
                "INSERT INTO rom_asset_refs
                 (id, rom_id, asset_id, match_kind, source_set_name, source_file_sha256, import_batch_id, created_at)
                 VALUES
                 (100, 20, 5, 'exact',  'kof97',  ?1, 'w165-batch1', ?2),
                 (101, 10, 5, 'parent', 'kof97',  ?1, 'w165-batch1', ?2),
                 (102, 25, 7, 'exact',  'contra', ?3, NULL,          ?2)",
                rusqlite::params!["5".repeat(64), ts, "7".repeat(64)],
            )
            .unwrap();

            conn.execute(
                "INSERT INTO favorites (user_id, rom_id, created_at) VALUES (2, 20, ?1)",
                [ts],
            )
            .unwrap();

            conn.execute(
                "INSERT INTO rooms (id, code, host_user_id, rom_id, rom_build_id, name, is_public, allow_play, status, created_at, updated_at)
                 VALUES (1, 'ABC234', 2, 20, 200, 'KOF Room', 1, 1, 1, ?1, ?1)",
                [ts],
            )
            .unwrap();

            conn.execute(
                "INSERT INTO build_validation_runs
                 (id, rom_build_id, browser_sha256, harness_version, core_artifact_fingerprint, result, acceptance, accepted_at, accepted_by, policy_version, created_at)
                 VALUES (1, 200, ?1, 'v1', ?2, 'passed', 'accepted', ?3, 1, 'p1', ?3)",
                rusqlite::params!["a".repeat(64), fp_core, ts],
            )
            .unwrap();

            conn.execute(
                "INSERT INTO batch_build_refs (import_batch_id, rom_build_id, created_at)
                 VALUES ('w165-batch1', 200, ?1), ('w165-batch1', 100, ?1)",
                [ts],
            )
            .unwrap();

            conn.execute(
                "INSERT INTO build_source_members
                 (import_batch_id, rom_build_id, source_archive_path, member_name, member_role, member_order, member_size, crc32, sha256, created_at)
                 VALUES ('w165-batch1', 200, 'roms/kof97.zip', '232-p1.p1', 'primary', 0, 50000, '12345678', ?1, ?2)",
                rusqlite::params!["3".repeat(64), ts],
            )
            .unwrap();

            conn.execute(
                "INSERT INTO import_operations
                 (id, import_batch_id, sequence, operation_kind, entity_type, entity_key, after_json, created_at)
                 VALUES (1, 'w165-batch1', 1, 'create', 'rom', '20', '{\"id\":20}', ?1)",
                [ts],
            )
            .unwrap();

            // Save states for user 2 on Contra (build 300, fp_manual):
            // 1. slot -1 SRAM (status=1, file exists)
            // 2. slot 1 state (status=1, file + valid companion slot-1.png exist)
            // 3. slot 2 state (status=0 soft-deleted, disk file already unlinked!)
            conn.execute(
                "INSERT INTO save_states
                 (id, user_id, rom_id, rom_build_id, build_fingerprint, core_artifact_fingerprint, content_manifest_sha256, slot, file_path, file_size, status, updated_at)
                 VALUES
                 (1, 2, 25, 300, ?1, ?2, ?3, -1, '/old/saves/2/sram.sav',     64,  1, ?4),
                 (2, 2, 25, 300, ?1, ?2, ?3,  1, '/old/saves/2/slot-1.state', 128, 1, ?4),
                 (3, 2, 25, 300, ?1, ?2, ?3,  2, '/old/saves/2/slot-2.state', 128, 0, ?4)",
                rusqlite::params![fp_manual, fp_core, sha_manifest, ts],
            )
            .unwrap();
        }

        // Write save files on disk under `<saves_dir>/2/<fp_manual>/`
        let user_save_dir = saves_dir.join("2").join(&fp_manual);
        fs::create_dir_all(&user_save_dir).unwrap();
        let sram_bytes = vec![0x55u8; 64];
        let slot1_bytes = vec![0x77u8; 128];
        let mut slot1_png = vec![0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a];
        slot1_png.extend_from_slice(b"minimal-png-payload");

        fs::write(user_save_dir.join("sram.sav"), &sram_bytes).unwrap();
        fs::write(user_save_dir.join("slot-1.state"), &slot1_bytes).unwrap();
        fs::write(user_save_dir.join("slot-1.png"), &slot1_png).unwrap();
        // Note: slot-2.state is deliberately NOT written on disk (unlinked when status=0)!

        let snapshot = load_legacy_snapshot(&db_path, &saves_dir).unwrap();
        assert_eq!(snapshot.migration_phase, "contracted");

        // Verify all 16 tables were loaded
        assert_eq!(snapshot.settings.len(), 1);
        assert_eq!(snapshot.users.len(), 2);
        assert!(snapshot.users[0].password_hash.starts_with("$2b$10$"));
        assert_eq!(snapshot.sessions.len(), 1);
        assert_eq!(snapshot.assets.len(), 8);
        assert_eq!(snapshot.core_artifacts.len(), 1);
        assert!(snapshot.core_artifacts[0].is_enabled);
        assert_eq!(snapshot.import_batches.len(), 1);
        assert_eq!(snapshot.rom_asset_refs.len(), 3);
        assert_eq!(snapshot.favorites.len(), 1);
        assert_eq!(snapshot.rooms.len(), 1);
        assert!(snapshot.rooms[0].is_public && snapshot.rooms[0].allow_play);
        assert_eq!(snapshot.save_states.len(), 3);
        assert_eq!(snapshot.build_validation_runs.len(), 1);
        assert_eq!(snapshot.batch_build_refs.len(), 2);
        assert_eq!(snapshot.build_source_members.len(), 1);
        assert_eq!(snapshot.import_operations.len(), 1);

        // Verify topological sort on `roms`:
        // Wave 0 (parent_rom_id IS NULL): [20, 25, 30]
        // Wave 1 (children of Wave 0): [10]
        // Wave 2 (children of Wave 1): [5]
        let rom_ids: Vec<i64> = snapshot.roms.iter().map(|r| r.id).collect();
        assert_eq!(rom_ids, vec![20, 25, 30, 10, 5]);
        // Circular references preserved on loaded structs
        let rom20 = snapshot.roms.iter().find(|r| r.id == 20).unwrap();
        assert_eq!(rom20.active_build_id, Some(200));
        assert_eq!(rom20.active_thumbnail_ref_id, Some(100));

        // Verify topological sort on `rom_builds`:
        // Wave 0 (standalone / runtime_parent_build_id IS NULL): [200, 300, 400]
        // Wave 1 (split children): [100]
        let build_ids: Vec<i64> = snapshot.rom_builds.iter().map(|b| b.id).collect();
        assert_eq!(build_ids, vec![200, 300, 400, 100]);

        // Verify per-user used_bytes:
        // - User 1: live ROM 20 (50_000, batch thumb ignored) + live ROM 10 (12_000, batch thumb ignored) + live ROM 5 (12_000, no build -> file_size 12_000) = 74_000
        // - User 2: live ROM 25 (archive asset 6 = 40_960 + manual thumb asset 7 = 8_192) = 49_152 (deleted ROM 30 excluded!)
        assert_eq!(snapshot.user_used_bytes[&1], 74_000);
        assert_eq!(snapshot.user_used_bytes[&2], 49_152);
        assert_eq!(snapshot.users[0].used_bytes, 74_000);
        assert_eq!(snapshot.users[1].used_bytes, 49_152);

        // Verify save state resolution & companion PNG discovery
        assert_eq!(snapshot.resolved_save_states.len(), 3);

        let sram_res = &snapshot.resolved_save_states[0];
        assert!(sram_res.is_active && sram_res.source_exists);
        assert_eq!(sram_res.source_file_size, Some(64));
        assert_eq!(sram_res.source_sha256, Some(sha256_hex(&sram_bytes)));
        assert_eq!(
            sram_res.target_blob_key,
            format!("saves/2/{fp_manual}/sram.sav")
        );
        assert!(sram_res.companion_png.is_none());

        let slot1_res = &snapshot.resolved_save_states[1];
        assert!(slot1_res.is_active && slot1_res.source_exists);
        assert_eq!(slot1_res.source_file_size, Some(128));
        assert_eq!(
            slot1_res.target_blob_key,
            format!("saves/2/{fp_manual}/slot-1.state")
        );
        let png = slot1_res.companion_png.as_ref().unwrap();
        assert_eq!(
            png.target_blob_key,
            format!("saves/2/{fp_manual}/slot-1.png")
        );
        assert_eq!(png.file_size, slot1_png.len() as u64);
        assert_eq!(png.sha256, sha256_hex(&slot1_png));

        let slot2_deleted = &snapshot.resolved_save_states[2];
        assert!(!slot2_deleted.is_active);
        assert!(!slot2_deleted.source_exists);
        assert!(slot2_deleted.source_file_size.is_none());
        assert!(slot2_deleted.companion_png.is_none());
        assert_eq!(
            slot2_deleted.target_blob_key,
            format!("saves/2/{fp_manual}/slot-2.state")
        );

        // Verify safe asset path resolution
        let resolved_asset = resolve_legacy_asset_path(&asset_root, &snapshot.assets[0]).unwrap();
        assert_eq!(
            resolved_asset,
            asset_root.join("sha256").join("11").join("11")
        );
    }

    #[test]
    fn rejects_non_contracted_phase_and_parent_cycles() {
        let tmp = TempDir::new().unwrap();
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(CONTRACTED_DDL).unwrap();
        conn.execute(
            "INSERT INTO library_migration_state (id, phase, updated_at) VALUES (1, 'backfilled', 1700000000)",
            [],
        )
        .unwrap();

        let err = load_legacy_snapshot_from_connection(&conn, tmp.path())
            .unwrap_err()
            .to_string();
        assert!(
            err.contains("contracted"),
            "expected phase error, got: {err}"
        );

        // Cycle in ROMs (1 -> 2 -> 1)
        let now = Utc::now();
        let make_rom = |id: i64, parent: Option<i64>| LegacyRom {
            id,
            user_id: 1,
            title: format!("rom-{id}"),
            platform: "arcade".into(),
            file_name: format!("{id}.zip"),
            file_path: "sha256/00/00".into(),
            file_size: 100,
            is_public: false,
            parent_rom_id: parent,
            set_name_normalized: format!("rom_{id}"),
            variant_kind: None,
            dat_parent_set_name: None,
            family_root_set_name: None,
            version_label: None,
            active_build_id: None,
            active_thumbnail_ref_id: None,
            status: 1,
            created_at: now,
            updated_at: now,
        };
        let cycle_err = topological_sort_roms(vec![make_rom(1, Some(2)), make_rom(2, Some(1))])
            .unwrap_err()
            .to_string();
        assert!(cycle_err.contains("cycle"), "got: {cycle_err}");

        // Cycle in rom_builds + invalid companion PNG magic / size > 2 MiB
        let make_build = |id: i64, parent: Option<i64>| LegacyRomBuild {
            id,
            rom_id: 1,
            core_artifact_id: 1,
            archive_asset_id: Some(1),
            archive_sha256: Some("1".repeat(64)),
            content_manifest_sha256: "2".repeat(64),
            build_fingerprint: format!("{id:0>64}"),
            static_status: "complete".into(),
            static_failure_code: None,
            static_failure_details_json: None,
            archive_layout: if parent.is_some() {
                "split".into()
            } else {
                "standalone".into()
            },
            runtime_parent_build_id: parent,
            created_at: now,
        };
        assert!(
            topological_sort_rom_builds(vec![make_build(10, Some(20)), make_build(20, Some(10))])
                .is_err()
        );

        let fp = "a".repeat(64);
        let save_dir = tmp.path().join("1").join(&fp);
        fs::create_dir_all(&save_dir).unwrap();
        fs::write(save_dir.join("slot-0.state"), b"state").unwrap();
        fs::write(save_dir.join("slot-0.png"), b"not-a-png-at-all").unwrap();

        let save_row = LegacySaveState {
            id: 99,
            user_id: 1,
            rom_id: 1,
            rom_build_id: 1,
            build_fingerprint: fp.clone(),
            core_artifact_fingerprint: "b".repeat(64),
            content_manifest_sha256: "c".repeat(64),
            slot: 0,
            file_path: "slot-0.state".into(),
            file_size: 5,
            status: 1,
            updated_at: now,
        };
        assert!(
            resolve_legacy_save_state(tmp.path(), &save_row)
                .unwrap_err()
                .to_string()
                .contains("PNG magic")
        );

        // > 2 MiB valid-magic PNG rejected
        let mut huge_png = vec![0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a];
        huge_png.resize((MAX_SAVE_COMPANION_PNG_BYTES as usize) + 1, 0);
        fs::write(save_dir.join("slot-0.png"), &huge_png).unwrap();
        assert!(
            resolve_legacy_save_state(tmp.path(), &save_row)
                .unwrap_err()
                .to_string()
                .contains("exceeds 2 MiB")
        );
    }

    #[test]
    fn resolves_historical_pre_backfill_save_layouts_and_rejects_cross_user_paths() {
        let tmp = TempDir::new().unwrap();
        let saves_dir = tmp.path().join("saves");
        fs::create_dir_all(saves_dir.join("7").join("42")).unwrap();
        fs::create_dir_all(saves_dir.join("99")).unwrap();

        let now = Utc::now();
        let fp = "a".repeat(64);
        let core_fp = "b".repeat(64);
        let content_sha = "c".repeat(64);

        // 1. Pre-backfill baseline layout `<saves_dir>/<uid>/<rom_id>.s<slot>.state` + `<rom_id>.s<slot>.png`
        let baseline_bytes = b"pre-backfill-slot-2-payload";
        let mut baseline_png = vec![0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a];
        baseline_png.extend_from_slice(b"baseline-png");
        fs::write(saves_dir.join("7/42.s2.state"), baseline_bytes).unwrap();
        fs::write(saves_dir.join("7/42.s2.png"), &baseline_png).unwrap();

        let row_baseline = LegacySaveState {
            id: 10,
            user_id: 7,
            rom_id: 42,
            rom_build_id: 100,
            build_fingerprint: fp.clone(),
            core_artifact_fingerprint: core_fp.clone(),
            content_manifest_sha256: content_sha.clone(),
            slot: 2,
            file_path: "/var/lib/childhood-arcade/data/saves/7/42.s2.state".into(),
            file_size: baseline_bytes.len() as i64,
            status: 1,
            updated_at: now,
        };
        let res_base = resolve_legacy_save_state(&saves_dir, &row_baseline).unwrap();
        assert!(res_base.source_exists);
        assert_eq!(res_base.source_file_size, Some(baseline_bytes.len() as u64));
        assert_eq!(
            res_base.target_blob_key,
            format!("saves/7/{fp}/slot-2.state")
        );
        assert_eq!(
            res_base.companion_png.as_ref().unwrap().target_blob_key,
            format!("saves/7/{fp}/slot-2.png")
        );

        // 2. Preserved `row.file_path` nested layout `saves/<uid>/<rom_id>/<slot>.state`
        let nested_bytes = b"nested-rom-dir-slot-3";
        fs::write(saves_dir.join("7/42/3.state"), nested_bytes).unwrap();
        let row_nested = LegacySaveState {
            id: 11,
            slot: 3,
            file_path: r"E:\ChildhoodArcade\data\saves\7\42\3.state".into(),
            file_size: nested_bytes.len() as i64,
            ..row_baseline.clone()
        };
        let res_nested = resolve_legacy_save_state(&saves_dir, &row_nested).unwrap();
        assert!(res_nested.source_exists);
        assert_eq!(res_nested.source_sha256, Some(sha256_hex(nested_bytes)));
        assert_eq!(
            res_nested.target_blob_key,
            format!("saves/7/{fp}/slot-3.state")
        );

        // 3. Cross-user `row.file_path` (`saves/99/...` for `user_id = 7`) MUST be rejected!
        fs::write(saves_dir.join("99/stolen.state"), b"other-user-save").unwrap();
        let row_cross_user = LegacySaveState {
            id: 12,
            slot: 4,
            file_path: "/data/saves/99/stolen.state".into(),
            file_size: 15,
            ..row_baseline
        };
        assert!(resolve_legacy_save_state(&saves_dir, &row_cross_user).is_err());
    }
}
