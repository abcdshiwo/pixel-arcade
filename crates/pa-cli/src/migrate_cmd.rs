use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};

use anyhow::{Context, anyhow, bail};
use bytes::Bytes;
use futures_util::TryStreamExt;
use futures_util::stream::{self, StreamExt};
use pa_core::normalize_sha256;
use pa_storage::{BlobStore, STREAM_CHUNK_CAPACITY, cas_key_for_sha256, run_migrations};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sqlx::PgPool;
use sqlx::types::Json;
use tokio_util::io::ReaderStream;

use crate::fs_safe::{
    ensure_regular_non_symlink_dir, probe_non_symlink_regular_file, stream_sha256_file,
};
use crate::legacy_sqlite::{
    LegacyAsset, LegacySnapshot, ResolvedLegacySaveState, load_legacy_snapshot,
};
use crate::zip_det::normalize_crc32_hex;

pub const BIGSERIAL_TABLES: [&str; 11] = [
    "users",
    "sessions",
    "assets",
    "core_artifacts",
    "roms",
    "rom_builds",
    "rom_asset_refs",
    "rooms",
    "save_states",
    "build_validation_runs",
    "import_operations",
];

const BLOB_UPLOAD_CONCURRENCY: usize = 8;
const MIGRATE_ADVISORY_LOCK_KEY: &str = "pixel-arcade:migrate-legacy";

#[derive(Debug, Clone)]
pub struct MigrateLegacyOptions {
    pub sqlite_path: PathBuf,
    pub assets_root: PathBuf,
    pub saves_root: PathBuf,
    pub dry_run: bool,
    /// 目标库存在引导/运行期行（如初始管理员、设置、内置核心、会话）时，需显式开启才允许继续迁移，
    /// 且迁移过程中不会删除或覆盖现有管理员、会话与设置。
    pub allow_non_empty: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MigratedTableCounts {
    pub settings: usize,
    pub users: usize,
    pub sessions: usize,
    pub assets: usize,
    pub core_artifacts: usize,
    pub import_batches: usize,
    pub roms: usize,
    pub rom_builds: usize,
    pub rom_asset_refs: usize,
    pub favorites: usize,
    pub rooms: usize,
    pub save_states: usize,
    pub deduplicated_save_states_dropped: usize,
    pub build_validation_runs: usize,
    pub batch_build_refs: usize,
    pub build_source_members: usize,
    pub import_operations: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MigrateLegacyReport {
    pub ok: bool,
    pub kind: String,
    pub dry_run: bool,
    pub storage_backend: String,
    pub tables: MigratedTableCounts,
    pub asset_blobs_transferred: usize,
    pub asset_bytes_transferred: u64,
    pub save_blobs_transferred: usize,
    pub save_companion_pngs_transferred: usize,
    pub save_bytes_transferred: u64,
    pub total_blob_bytes_transferred: u64,
    pub sequences_reset: Vec<String>,
}

/// 仅保存元数据与文件路径，避免大库校验/上传期间将全部资产正文驻留内存。
struct VerifiedLegacyAsset {
    row: LegacyAsset,
    normalized_sha256: String,
    cas_key: String,
    disk_path: PathBuf,
    file_size: u64,
}

/// 仅保存存档元数据与期望校验值，避免将全部存档正文驻留内存。
struct VerifiedSaveUpload {
    resolved: ResolvedLegacySaveState,
    save_file_size: Option<u64>,
    companion_png_file_size: Option<u64>,
}

#[derive(Debug, Default)]
struct IdRemapPlan {
    user_id_map: HashMap<i64, i64>,
    asset_id_map: HashMap<i64, i64>,
    core_id_map: HashMap<i64, i64>,
}

#[derive(Debug, Default)]
struct TargetDbCounts {
    app_data_tables: Vec<&'static str>,
    bootstrap_tables: Vec<&'static str>,
}

struct SessionAdvisoryLockGuard {
    conn: Option<sqlx::pool::PoolConnection<sqlx::Postgres>>,
}

impl SessionAdvisoryLockGuard {
    async fn try_acquire(pool: &PgPool) -> anyhow::Result<Self> {
        let mut conn = pool
            .acquire()
            .await
            .context("无法从 PostgreSQL 连接池获取迁移锁连接")?;
        let acquired: bool =
            sqlx::query_scalar("SELECT pg_try_advisory_lock(hashtextextended($1, 0))")
                .bind(MIGRATE_ADVISORY_LOCK_KEY)
                .fetch_one(&mut *conn)
                .await
                .context("获取 migrate-legacy PostgreSQL 咨询锁失败")?;
        if !acquired {
            bail!("已有另一个 migrate-legacy 进程正在运行，请勿并发执行");
        }
        Ok(Self { conn: Some(conn) })
    }

    async fn release(mut self) {
        if let Some(mut conn) = self.conn.take() {
            let _ =
                sqlx::query_scalar::<_, bool>("SELECT pg_advisory_unlock(hashtextextended($1, 0))")
                    .bind(MIGRATE_ADVISORY_LOCK_KEY)
                    .fetch_one(&mut *conn)
                    .await;
        }
    }
}

fn parse_optional_json(raw: &Option<String>, label: &str) -> anyhow::Result<Option<Json<Value>>> {
    match raw {
        None => Ok(None),
        Some(text) if text.trim().is_empty() => Ok(None),
        Some(text) => {
            let parsed: Value = serde_json::from_str(text)
                .with_context(|| format!("JSONB 字段解析失败（{label}）"))?;
            Ok(Some(Json(parsed)))
        }
    }
}

fn norm_sha_field(value: &str, label: &str) -> anyhow::Result<String> {
    normalize_sha256(value, label).map_err(|e| anyhow!("{label}: {e}"))
}

fn norm_opt_sha_field(value: &Option<String>, label: &str) -> anyhow::Result<Option<String>> {
    match value {
        None => Ok(None),
        Some(s) if s.trim().is_empty() => Ok(None),
        Some(s) => Ok(Some(norm_sha_field(s, label)?)),
    }
}

fn remap_json_asset_ids(value: &mut Value, asset_id_map: &HashMap<i64, i64>) {
    match value {
        Value::Object(map) => {
            for (k, v) in map.iter_mut() {
                if k == "assetId"
                    && let Some(old_id) = v.as_i64()
                    && let Some(&new_id) = asset_id_map.get(&old_id)
                {
                    *v = Value::from(new_id);
                } else {
                    remap_json_asset_ids(v, asset_id_map);
                }
            }
        }
        Value::Array(arr) => {
            for item in arr.iter_mut() {
                remap_json_asset_ids(item, asset_id_map);
            }
        }
        _ => {}
    }
}

fn save_file_name_for_slot(slot: i32) -> String {
    if slot == -1 {
        "sram.sav".to_string()
    } else {
        format!("slot-{slot}.state")
    }
}

fn save_blob_key_for(mapped_user_id: i64, build_fingerprint: &str, slot: i32) -> String {
    format!(
        "saves/{mapped_user_id}/{build_fingerprint}/{}",
        save_file_name_for_slot(slot)
    )
}

fn save_png_blob_key_for(mapped_user_id: i64, build_fingerprint: &str, slot: i32) -> String {
    format!("saves/{mapped_user_id}/{build_fingerprint}/slot-{slot}.png")
}

/// Deduplicates legacy `save_states` rows by `(user_id, rom_build_id, slot)` to satisfy
/// PostgreSQL's `save_states_user_build_slot_unique` constraint, preferring live (`status == 1`)
/// rows over soft-deleted (`status == 0`) rows, then latest `updated_at`, then highest `id`.
pub fn deduplicate_resolved_save_states(
    resolved_rows: Vec<ResolvedLegacySaveState>,
) -> (Vec<ResolvedLegacySaveState>, usize) {
    let total = resolved_rows.len();
    let mut winners: BTreeMap<(i64, i64, i32), ResolvedLegacySaveState> = BTreeMap::new();

    for candidate in resolved_rows {
        let key = (
            candidate.row.user_id,
            candidate.row.rom_build_id,
            candidate.row.slot,
        );
        match winners.get(&key) {
            None => {
                winners.insert(key, candidate);
            }
            Some(incumbent) => {
                let cand_rank = (
                    candidate.is_active,
                    candidate.row.updated_at,
                    candidate.row.id,
                );
                let inc_rank = (
                    incumbent.is_active,
                    incumbent.row.updated_at,
                    incumbent.row.id,
                );
                if cand_rank > inc_rank {
                    winners.insert(key, candidate);
                }
            }
        }
    }

    let mut deduped: Vec<ResolvedLegacySaveState> = winners.into_values().collect();
    deduped.sort_by_key(|s| s.row.id);
    let dropped = total.saturating_sub(deduped.len());
    (deduped, dropped)
}

async fn inspect_target_db_state<'e, E>(executor: E) -> anyhow::Result<TargetDbCounts>
where
    E: sqlx::Executor<'e, Database = sqlx::Postgres>,
{
    let flags: Vec<(String, bool)> = sqlx::query_as(
        "SELECT 'roms', EXISTS(SELECT 1 FROM roms)
         UNION ALL SELECT 'rom_builds', EXISTS(SELECT 1 FROM rom_builds)
         UNION ALL SELECT 'rom_asset_refs', EXISTS(SELECT 1 FROM rom_asset_refs)
         UNION ALL SELECT 'import_batches', EXISTS(SELECT 1 FROM import_batches)
         UNION ALL SELECT 'import_operations', EXISTS(SELECT 1 FROM import_operations)
         UNION ALL SELECT 'batch_build_refs', EXISTS(SELECT 1 FROM batch_build_refs)
         UNION ALL SELECT 'build_source_members', EXISTS(SELECT 1 FROM build_source_members)
         UNION ALL SELECT 'build_validation_runs', EXISTS(SELECT 1 FROM build_validation_runs)
         UNION ALL SELECT 'favorites', EXISTS(SELECT 1 FROM favorites)
         UNION ALL SELECT 'rooms', EXISTS(SELECT 1 FROM rooms)
         UNION ALL SELECT 'save_states', EXISTS(SELECT 1 FROM save_states)
         UNION ALL SELECT 'users', EXISTS(SELECT 1 FROM users)
         UNION ALL SELECT 'sessions', EXISTS(SELECT 1 FROM sessions)
         UNION ALL SELECT 'settings', EXISTS(SELECT 1 FROM settings)
         UNION ALL SELECT 'assets', EXISTS(SELECT 1 FROM assets)
         UNION ALL SELECT 'core_artifacts', EXISTS(SELECT 1 FROM core_artifacts)",
    )
    .fetch_all(executor)
    .await?;

    let mut counts = TargetDbCounts::default();
    for (table, exists) in flags {
        if !exists {
            continue;
        }
        match table.as_str() {
            "roms" => counts.app_data_tables.push("roms"),
            "rom_builds" => counts.app_data_tables.push("rom_builds"),
            "rom_asset_refs" => counts.app_data_tables.push("rom_asset_refs"),
            "import_batches" => counts.app_data_tables.push("import_batches"),
            "import_operations" => counts.app_data_tables.push("import_operations"),
            "batch_build_refs" => counts.app_data_tables.push("batch_build_refs"),
            "build_source_members" => counts.app_data_tables.push("build_source_members"),
            "build_validation_runs" => counts.app_data_tables.push("build_validation_runs"),
            "favorites" => counts.app_data_tables.push("favorites"),
            "rooms" => counts.app_data_tables.push("rooms"),
            "save_states" => counts.app_data_tables.push("save_states"),
            "users" => counts.bootstrap_tables.push("users"),
            "sessions" => counts.bootstrap_tables.push("sessions"),
            "settings" => counts.bootstrap_tables.push("settings"),
            "assets" => counts.bootstrap_tables.push("assets"),
            "core_artifacts" => counts.bootstrap_tables.push("core_artifacts"),
            _ => {}
        }
    }

    Ok(counts)
}

fn ensure_target_db_allowed(state: &TargetDbCounts, allow_non_empty: bool) -> anyhow::Result<()> {
    if !state.app_data_tables.is_empty() {
        bail!(
            "目标 PostgreSQL 数据库已包含业务数据（{}），拒绝执行 migrate-legacy 以防覆盖现有数据",
            state.app_data_tables.join("、")
        );
    }
    if !state.bootstrap_tables.is_empty() && !allow_non_empty {
        bail!(
            "目标 PostgreSQL 数据库非空（检测到现有数据表：{}）。为保护现有管理员、会话和设置，默认拒绝迁移；请先停止服务并确认目标库无误，若确需在保留现有管理员/会话/设置的前提下继续迁移，请显式传入 --allow-non-empty",
            state.bootstrap_tables.join("、")
        );
    }
    Ok(())
}

async fn verify_legacy_assets_on_disk(
    assets_root: &Path,
    assets: &[LegacyAsset],
) -> anyhow::Result<Vec<VerifiedLegacyAsset>> {
    ensure_regular_non_symlink_dir(assets_root, "旧版资产目录")?;

    let mut out = Vec::with_capacity(assets.len());
    let mut seen_sha: HashMap<String, i64> = HashMap::with_capacity(assets.len());

    for asset in assets {
        if asset.file_size < 0 {
            bail!(
                "旧版资产 id={} 的 file_size 为负数：{}",
                asset.id,
                asset.file_size
            );
        }
        let normalized_sha256 =
            norm_sha_field(&asset.sha256, &format!("assets[id={}].sha256", asset.id))?;
        if let Some(prev_id) = seen_sha.insert(normalized_sha256.clone(), asset.id) {
            bail!(
                "旧版 assets 表存在重复 SHA-256（{normalized_sha256}）：id={prev_id} 与 id={}",
                asset.id
            );
        }

        // 逐段校验 assets_root 及其所有中间目录与目标文件，拒绝路径穿越、符号链接与 Windows Junction。
        let disk_path = probe_non_symlink_regular_file(
            assets_root,
            &asset.file_path,
            &format!("旧版资产 id={}", asset.id),
        )?
        .ok_or_else(|| {
            anyhow!(
                "旧版资产 id={} 对应的磁盘文件不存在：{}/{}",
                asset.id,
                assets_root.display(),
                asset.file_path
            )
        })?;

        let label = format!("旧版资产 id={}", asset.id);
        let disk_path_clone = disk_path.clone();
        let (actual_sha, actual_size) =
            tokio::task::spawn_blocking(move || stream_sha256_file(&disk_path_clone, &label))
                .await
                .context("流式校验旧版资产线程异常")??;

        if actual_size != asset.file_size as u64 {
            bail!(
                "旧版资产 id={} 文件大小不一致（{}）：数据库记录 {} 字节，磁盘实际 {} 字节",
                asset.id,
                disk_path.display(),
                asset.file_size,
                actual_size
            );
        }
        if actual_sha != normalized_sha256 {
            bail!(
                "旧版资产 id={} SHA-256 校验失败（{}）：期望 {}，实际 {}",
                asset.id,
                disk_path.display(),
                normalized_sha256,
                actual_sha
            );
        }

        let cas_key = cas_key_for_sha256(&normalized_sha256)
            .map_err(|e| anyhow!("旧版资产 id={} 生成 CAS 键失败：{e}", asset.id))?;

        out.push(VerifiedLegacyAsset {
            row: asset.clone(),
            normalized_sha256,
            cas_key,
            disk_path,
            file_size: actual_size,
        });
    }

    Ok(out)
}

async fn verify_deduped_saves_on_disk(
    saves_root: &Path,
    deduped_saves: Vec<ResolvedLegacySaveState>,
) -> anyhow::Result<Vec<VerifiedSaveUpload>> {
    ensure_regular_non_symlink_dir(saves_root, "旧版存档目录")?;

    let mut out = Vec::with_capacity(deduped_saves.len());
    for resolved in deduped_saves {
        if !(resolved.row.slot >= -1 && resolved.row.slot <= 5) {
            bail!(
                "save_states id={} 的 slot={} 超出 PostgreSQL 允许范围 [-1, 5]",
                resolved.row.id,
                resolved.row.slot
            );
        }

        if resolved.is_active {
            let expected_size = resolved.source_file_size.ok_or_else(|| {
                anyhow!(
                    "有效存档 save_states id={} 缺少源文件大小元数据",
                    resolved.row.id
                )
            })?;
            let expected_sha = resolved.source_sha256.as_ref().ok_or_else(|| {
                anyhow!(
                    "有效存档 save_states id={} 缺少源文件 SHA-256 元数据",
                    resolved.row.id
                )
            })?;

            let save_path = resolved.source_path.clone();
            let save_label = format!("有效存档 save_states id={}", resolved.row.id);
            let (actual_sha, actual_size) =
                tokio::task::spawn_blocking(move || stream_sha256_file(&save_path, &save_label))
                    .await
                    .context("流式校验旧版存档线程异常")??;

            if actual_size != expected_size || &actual_sha != expected_sha {
                bail!(
                    "有效存档 save_states id={} 在迁移期间被并发修改：{}",
                    resolved.row.id,
                    resolved.source_path.display()
                );
            }

            let companion_png_file_size = if let Some(png) = &resolved.companion_png {
                let png_path = png.source_path.clone();
                let png_label = format!("存档伴生 PNG save_states id={}", resolved.row.id);
                let (png_sha, png_size) =
                    tokio::task::spawn_blocking(move || stream_sha256_file(&png_path, &png_label))
                        .await
                        .context("流式校验存档伴生 PNG 线程异常")??;
                if png_size != png.file_size || png_sha != png.sha256 {
                    bail!(
                        "存档伴生 PNG save_states id={} 在迁移期间被并发修改：{}",
                        resolved.row.id,
                        png.source_path.display()
                    );
                }
                Some(png_size)
            } else {
                None
            };

            out.push(VerifiedSaveUpload {
                resolved,
                save_file_size: Some(actual_size),
                companion_png_file_size,
            });
        } else {
            out.push(VerifiedSaveUpload {
                resolved,
                save_file_size: None,
                companion_png_file_size: None,
            });
        }
    }

    Ok(out)
}

fn canonical_setting_key(key: &str) -> &str {
    match key.trim() {
        "site_title" => "siteTitle",
        "site_subtitle" => "siteSubtitle",
        "netplay_enabled" => "netplayEnabled",
        "guest_play_enabled" => "guestPlayEnabled",
        "allow_user_public_upload" => "allowUserPublicUpload",
        "registration_enabled" => "registrationEnabled",
        "default_user_quota_bytes" => "defaultUserQuotaBytes",
        other => other,
    }
}

fn legacy_setting_alias(canonical_key: &str) -> Option<&'static str> {
    match canonical_key {
        "siteTitle" => Some("site_title"),
        "siteSubtitle" => Some("site_subtitle"),
        "netplayEnabled" => Some("netplay_enabled"),
        "guestPlayEnabled" => Some("guest_play_enabled"),
        "allowUserPublicUpload" => Some("allow_user_public_upload"),
        "registrationEnabled" => Some("registration_enabled"),
        "defaultUserQuotaBytes" => Some("default_user_quota_bytes"),
        _ => None,
    }
}

fn normalize_legacy_setting_value(canonical_key: &str, raw_value: &str) -> String {
    let is_bool = matches!(
        canonical_key,
        "netplayEnabled" | "guestPlayEnabled" | "allowUserPublicUpload" | "registrationEnabled"
    );
    if !is_bool {
        return raw_value.to_string();
    }
    match raw_value.trim().to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" | "on" => "1".to_string(),
        "0" | "false" | "no" | "off" => "0".to_string(),
        _ => raw_value.to_string(),
    }
}

async fn execute_migration_inserts(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    snapshot: &LegacySnapshot,
    verified_assets: &[VerifiedLegacyAsset],
    verified_saves: &[VerifiedSaveUpload],
    storage_backend: &str,
    blob_store_for_check: Option<&dyn BlobStore>,
    old_to_cas_path: &HashMap<&str, &str>,
) -> anyhow::Result<IdRemapPlan> {
    let mut plan = IdRemapPlan::default();

    // 1. settings：映射旧版 snake_case 键为新版 camelCase 并规范布尔值；
    //    若目标库已存在新键或旧键（如关闭的注册开关、站点标题等），绝不覆盖或产生双键冲突。
    for setting in &snapshot.settings {
        let canonical_key = canonical_setting_key(&setting.key);
        let legacy_key = legacy_setting_alias(canonical_key);
        let existing_canonical: bool =
            sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM settings WHERE key = $1)")
                .bind(canonical_key)
                .fetch_one(&mut **tx)
                .await
                .with_context(|| format!("检查设置项 {canonical_key:?} 失败"))?;
        let existing_legacy: bool = if let Some(alias) = legacy_key {
            if alias != canonical_key {
                sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM settings WHERE key = $1)")
                    .bind(alias)
                    .fetch_one(&mut **tx)
                    .await
                    .with_context(|| format!("检查旧版设置项 {alias:?} 失败"))?
            } else {
                false
            }
        } else {
            false
        };
        if existing_canonical || existing_legacy {
            continue;
        }
        let normalized_value = normalize_legacy_setting_value(canonical_key, &setting.value);
        sqlx::query(
            "INSERT INTO settings (key, value, updated_at)
             VALUES ($1, $2, $3)
             ON CONFLICT (key) DO NOTHING",
        )
        .bind(canonical_key)
        .bind(&normalized_value)
        .bind(setting.updated_at)
        .execute(&mut **tx)
        .await
        .with_context(|| format!("写入设置项 {:?} 失败", canonical_key))?;
    }

    // 2. users：绝不删除或修改目标库已有用户（特别是现有管理员）
    let existing_users: Vec<(i64, String)> = sqlx::query_as("SELECT id, username FROM users")
        .fetch_all(&mut **tx)
        .await?;
    let mut used_user_ids: HashSet<i64> = existing_users.iter().map(|(id, _)| *id).collect();
    let existing_user_by_name: HashMap<String, i64> = existing_users
        .into_iter()
        .map(|(id, name)| (name, id))
        .collect();
    let mut next_user_id = used_user_ids
        .iter()
        .copied()
        .chain(snapshot.users.iter().map(|u| u.id))
        .max()
        .unwrap_or(0)
        + 1;

    for user in &snapshot.users {
        let status_i16 = i16::try_from(user.status)
            .with_context(|| format!("用户 id={} 的 status 超出范围：{}", user.id, user.status))?;
        if let Some(&existing_id) = existing_user_by_name.get(&user.username) {
            plan.user_id_map.insert(user.id, existing_id);
            continue;
        }
        let target_id = if used_user_ids.insert(user.id) {
            user.id
        } else {
            let allocated = next_user_id;
            next_user_id += 1;
            used_user_ids.insert(allocated);
            allocated
        };
        sqlx::query(
            "INSERT INTO users (id, username, password_hash, role, status, used_bytes, created_at, updated_at)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8)",
        )
        .bind(target_id)
        .bind(&user.username)
        .bind(&user.password_hash)
        .bind(&user.role)
        .bind(status_i16)
        .bind(user.used_bytes)
        .bind(user.created_at)
        .bind(user.updated_at)
        .execute(&mut **tx)
        .await
        .with_context(|| format!("写入用户 id={}（{}）失败", user.id, user.username))?;
        plan.user_id_map.insert(user.id, target_id);
    }

    // 3. sessions：跳过迁移旧版明文会话令牌（CONTRACT §5/§10 规定库内仅存 SHA-256，旧会话由用户重新登录）
    if !snapshot.sessions.is_empty() {
        tracing::warn!(
            skipped_legacy_sessions = snapshot.sessions.len(),
            "skipping migration of legacy plaintext session tokens; users must re-login"
        );
    }

    // 4. assets：按 sha256 排序加咨询锁防 GC 竞态，且提交前复核文件存在
    let existing_assets: Vec<(i64, String, i64)> =
        sqlx::query_as("SELECT id, sha256, file_size FROM assets")
            .fetch_all(&mut **tx)
            .await?;
    let mut used_asset_ids: HashSet<i64> = existing_assets.iter().map(|(id, _, _)| *id).collect();
    let existing_asset_by_sha: HashMap<String, (i64, i64)> = existing_assets
        .into_iter()
        .map(|(id, sha, size)| (sha.trim().to_string(), (id, size)))
        .collect();
    let mut next_asset_id = used_asset_ids
        .iter()
        .copied()
        .chain(verified_assets.iter().map(|a| a.row.id))
        .max()
        .unwrap_or(0)
        + 1;

    let mut sorted_assets: Vec<&VerifiedLegacyAsset> = verified_assets.iter().collect();
    sorted_assets.sort_by(|a, b| a.normalized_sha256.cmp(&b.normalized_sha256));

    if let Some(store) = blob_store_for_check {
        for asset in &sorted_assets {
            sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended('asset:' || $1, 0))")
                .bind(&asset.normalized_sha256)
                .execute(&mut **tx)
                .await
                .with_context(|| format!("获取资产 {} 咨询锁失败", asset.normalized_sha256))?;
            if !store
                .key_exists(&asset.cas_key)
                .await
                .with_context(|| format!("复核资产文件 {} 存在性失败", asset.cas_key))?
            {
                bail!(
                    "提交前复核失败：目标存储缺少 CAS 资产文件 {}（可能被并发回收）",
                    asset.cas_key
                );
            }
        }
    }

    let mut legacy_asset_id_to_cas_key: HashMap<i64, &str> =
        HashMap::with_capacity(verified_assets.len());
    for asset in verified_assets {
        legacy_asset_id_to_cas_key.insert(asset.row.id, asset.cas_key.as_str());
        if let Some(&(existing_id, existing_size)) =
            existing_asset_by_sha.get(&asset.normalized_sha256)
        {
            if existing_size != asset.row.file_size {
                bail!(
                    "目标库已存在 SHA-256={} 的资产 id={}，但文件大小冲突（目标库 {}，旧库 {}）",
                    asset.normalized_sha256,
                    existing_id,
                    existing_size,
                    asset.row.file_size
                );
            }
            plan.asset_id_map.insert(asset.row.id, existing_id);
            continue;
        }
        let target_id = if used_asset_ids.insert(asset.row.id) {
            asset.row.id
        } else {
            let allocated = next_asset_id;
            next_asset_id += 1;
            used_asset_ids.insert(allocated);
            allocated
        };
        sqlx::query(
            "INSERT INTO assets (id, kind, storage_backend, file_path, mime_type, file_size, sha256, created_at)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8)",
        )
        .bind(target_id)
        .bind(&asset.row.kind)
        .bind(storage_backend)
        .bind(&asset.cas_key)
        .bind(&asset.row.mime_type)
        .bind(asset.row.file_size)
        .bind(&asset.normalized_sha256)
        .bind(asset.row.created_at)
        .execute(&mut **tx)
        .await
        .with_context(|| format!("写入资产 id={} 失败", asset.row.id))?;
        plan.asset_id_map.insert(asset.row.id, target_id);
    }

    // 5. core_artifacts：绝不删除目标库已有内置核心
    let existing_cores: Vec<(i64, String)> =
        sqlx::query_as("SELECT id, artifact_fingerprint FROM core_artifacts")
            .fetch_all(&mut **tx)
            .await?;
    let mut used_core_ids: HashSet<i64> = existing_cores.iter().map(|(id, _)| *id).collect();
    let existing_core_by_fp: HashMap<String, i64> = existing_cores
        .into_iter()
        .map(|(id, fp)| (fp.trim().to_string(), id))
        .collect();
    let mut next_core_id = used_core_ids
        .iter()
        .copied()
        .chain(snapshot.core_artifacts.iter().map(|c| c.id))
        .max()
        .unwrap_or(0)
        + 1;

    for core in &snapshot.core_artifacts {
        let js_sha = norm_sha_field(
            &core.js_sha256,
            &format!("core_artifacts[id={}].js_sha256", core.id),
        )?;
        let wasm_sha = norm_sha_field(
            &core.wasm_sha256,
            &format!("core_artifacts[id={}].wasm_sha256", core.id),
        )?;
        let dat_sha = norm_opt_sha_field(
            &core.dat_sha256,
            &format!("core_artifacts[id={}].dat_sha256", core.id),
        )?;
        let bios_sha = norm_opt_sha_field(
            &core.bios_manifest_sha256,
            &format!("core_artifacts[id={}].bios_manifest_sha256", core.id),
        )?;
        let fp = norm_sha_field(
            &core.artifact_fingerprint,
            &format!("core_artifacts[id={}].artifact_fingerprint", core.id),
        )?;
        let mut provenance = parse_optional_json(
            &core.provenance_json,
            &format!("core_artifacts[id={}].provenance_json", core.id),
        )?;

        if let Some(&existing_id) = existing_core_by_fp.get(&fp) {
            plan.core_id_map.insert(core.id, existing_id);
            continue;
        }

        let js_asset_id = *plan.asset_id_map.get(&core.js_asset_id).ok_or_else(|| {
            anyhow!(
                "core_artifacts id={} 引用了不存在的 js_asset_id={}",
                core.id,
                core.js_asset_id
            )
        })?;
        let wasm_asset_id = *plan.asset_id_map.get(&core.wasm_asset_id).ok_or_else(|| {
            anyhow!(
                "core_artifacts id={} 引用了不存在的 wasm_asset_id={}",
                core.id,
                core.wasm_asset_id
            )
        })?;
        let dat_asset_id = match core.dat_asset_id {
            Some(old_id) => Some(*plan.asset_id_map.get(&old_id).ok_or_else(|| {
                anyhow!(
                    "core_artifacts id={} 引用了不存在的 dat_asset_id={old_id}",
                    core.id
                )
            })?),
            None => None,
        };
        let bios_asset_id = match core.bios_asset_id {
            Some(old_id) => Some(*plan.asset_id_map.get(&old_id).ok_or_else(|| {
                anyhow!(
                    "core_artifacts id={} 引用了不存在的 bios_asset_id={old_id}",
                    core.id
                )
            })?),
            None => None,
        };
        if let Some(Json(ref mut val)) = provenance {
            remap_json_asset_ids(val, &plan.asset_id_map);
        }

        let target_id = if used_core_ids.insert(core.id) {
            core.id
        } else {
            let allocated = next_core_id;
            next_core_id += 1;
            used_core_ids.insert(allocated);
            allocated
        };

        sqlx::query(
            "INSERT INTO core_artifacts (
                id, core_name, display_version, source_commit,
                js_asset_id, js_sha256, wasm_asset_id, wasm_sha256,
                dat_asset_id, dat_sha256, bios_asset_id, bios_manifest_sha256,
                artifact_fingerprint, provenance_json, is_enabled, created_at
             )
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16)",
        )
        .bind(target_id)
        .bind(&core.core_name)
        .bind(&core.display_version)
        .bind(&core.source_commit)
        .bind(js_asset_id)
        .bind(&js_sha)
        .bind(wasm_asset_id)
        .bind(&wasm_sha)
        .bind(dat_asset_id)
        .bind(&dat_sha)
        .bind(bios_asset_id)
        .bind(&bios_sha)
        .bind(&fp)
        .bind(provenance)
        .bind(core.is_enabled)
        .bind(core.created_at)
        .execute(&mut **tx)
        .await
        .with_context(|| format!("写入 core_artifacts id={} 失败", core.id))?;
        plan.core_id_map.insert(core.id, target_id);
    }

    // 6. import_batches
    for batch in &snapshot.import_batches {
        let cold_sha = norm_sha_field(
            &batch.cold_source_sha256,
            &format!("import_batches[id={}].cold_source_sha256", batch.id),
        )?;
        let manifest_sha = norm_sha_field(
            &batch.manifest_sha256,
            &format!("import_batches[id={}].manifest_sha256", batch.id),
        )?;
        let planned_i32 = i32::try_from(batch.planned_count).with_context(|| {
            format!(
                "import_batches id={} planned_count 溢出 i32：{}",
                batch.id, batch.planned_count
            )
        })?;
        let actual_i32 = i32::try_from(batch.actual_count).with_context(|| {
            format!(
                "import_batches id={} actual_count 溢出 i32：{}",
                batch.id, batch.actual_count
            )
        })?;
        let owner_user_id = *plan.user_id_map.get(&batch.owner_user_id).ok_or_else(|| {
            anyhow!(
                "import_batches id={} 引用了不存在的 owner_user_id={}",
                batch.id,
                batch.owner_user_id
            )
        })?;

        sqlx::query(
            "INSERT INTO import_batches (
                id, owner_user_id, cold_source_sha256, manifest_sha256,
                planned_count, actual_count, total_bytes, status,
                created_at, updated_at, published_at, rolled_back_at
             )
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12)",
        )
        .bind(&batch.id)
        .bind(owner_user_id)
        .bind(&cold_sha)
        .bind(&manifest_sha)
        .bind(planned_i32)
        .bind(actual_i32)
        .bind(batch.total_bytes)
        .bind(&batch.status)
        .bind(batch.created_at)
        .bind(batch.updated_at)
        .bind(batch.published_at)
        .bind(batch.rolled_back_at)
        .execute(&mut **tx)
        .await
        .with_context(|| format!("写入 import_batches id={} 失败", batch.id))?;
    }

    // 预构建 build_id -> archive_asset_id 映射，用于归一 `roms.file_path`
    let build_archive_asset_by_id: HashMap<i64, i64> = snapshot
        .rom_builds
        .iter()
        .filter_map(|b| b.archive_asset_id.map(|aid| (b.id, aid)))
        .collect();

    // 7. roms Pass 1（优先通过 active_build_id -> archive_asset_id -> cas_key 对齐 file_path）
    let mut affected_user_ids: HashSet<i64> = HashSet::new();
    for rom in &snapshot.roms {
        let status_i16 = i16::try_from(rom.status)
            .with_context(|| format!("roms id={} status 超出范围：{}", rom.id, rom.status))?;
        let user_id = *plan
            .user_id_map
            .get(&rom.user_id)
            .ok_or_else(|| anyhow!("roms id={} 引用了不存在的 user_id={}", rom.id, rom.user_id))?;
        affected_user_ids.insert(user_id);

        let set_name_norm = rom.set_name_normalized.trim().to_ascii_lowercase();
        let dat_parent_norm = rom
            .dat_parent_set_name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_ascii_lowercase);
        let family_root_norm = rom
            .family_root_set_name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_ascii_lowercase);

        let file_path = rom
            .active_build_id
            .and_then(|bid| build_archive_asset_by_id.get(&bid))
            .and_then(|aid| legacy_asset_id_to_cas_key.get(aid))
            .copied()
            .or_else(|| old_to_cas_path.get(rom.file_path.as_str()).copied())
            .unwrap_or(rom.file_path.as_str());

        sqlx::query(
            "INSERT INTO roms (
                id, user_id, title, platform, file_name, file_path, file_size,
                is_public, parent_rom_id, set_name_normalized, variant_kind,
                dat_parent_set_name, family_root_set_name, version_label,
                active_build_id, active_thumbnail_ref_id, status, created_at, updated_at
             )
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, NULL, NULL, $15, $16, $17)",
        )
        .bind(rom.id)
        .bind(user_id)
        .bind(&rom.title)
        .bind(&rom.platform)
        .bind(&rom.file_name)
        .bind(file_path)
        .bind(rom.file_size)
        .bind(rom.is_public)
        .bind(rom.parent_rom_id)
        .bind(&set_name_norm)
        .bind(&rom.variant_kind)
        .bind(&dat_parent_norm)
        .bind(&family_root_norm)
        .bind(&rom.version_label)
        .bind(status_i16)
        .bind(rom.created_at)
        .bind(rom.updated_at)
        .execute(&mut **tx)
        .await
        .with_context(|| format!("写入 roms id={}（第一阶段）失败", rom.id))?;
    }

    // 8. rom_builds（已按 runtime_parent_build_id 拓扑排序）
    for build in &snapshot.rom_builds {
        let archive_sha = norm_opt_sha_field(
            &build.archive_sha256,
            &format!("rom_builds[id={}].archive_sha256", build.id),
        )?;
        let content_sha = norm_sha_field(
            &build.content_manifest_sha256,
            &format!("rom_builds[id={}].content_manifest_sha256", build.id),
        )?;
        let build_fp = norm_sha_field(
            &build.build_fingerprint,
            &format!("rom_builds[id={}].build_fingerprint", build.id),
        )?;
        let details_json = parse_optional_json(
            &build.static_failure_details_json,
            &format!("rom_builds[id={}].static_failure_details_json", build.id),
        )?;
        let core_artifact_id = *plan
            .core_id_map
            .get(&build.core_artifact_id)
            .ok_or_else(|| {
                anyhow!(
                    "rom_builds id={} 引用了不存在的 core_artifact_id={}",
                    build.id,
                    build.core_artifact_id
                )
            })?;
        let archive_asset_id = match build.archive_asset_id {
            Some(old_id) => Some(*plan.asset_id_map.get(&old_id).ok_or_else(|| {
                anyhow!(
                    "rom_builds id={} 引用了不存在的 archive_asset_id={old_id}",
                    build.id
                )
            })?),
            None => None,
        };

        sqlx::query(
            "INSERT INTO rom_builds (
                id, rom_id, core_artifact_id, archive_asset_id, archive_sha256,
                content_manifest_sha256, build_fingerprint, static_status,
                static_failure_code, static_failure_details_json,
                archive_layout, runtime_parent_build_id, created_at
             )
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13)",
        )
        .bind(build.id)
        .bind(build.rom_id)
        .bind(core_artifact_id)
        .bind(archive_asset_id)
        .bind(&archive_sha)
        .bind(&content_sha)
        .bind(&build_fp)
        .bind(&build.static_status)
        .bind(&build.static_failure_code)
        .bind(details_json)
        .bind(&build.archive_layout)
        .bind(build.runtime_parent_build_id)
        .bind(build.created_at)
        .execute(&mut **tx)
        .await
        .with_context(|| format!("写入 rom_builds id={} 失败", build.id))?;
    }

    // 9. rom_asset_refs
    for rref in &snapshot.rom_asset_refs {
        let source_sha = norm_opt_sha_field(
            &rref.source_file_sha256,
            &format!("rom_asset_refs[id={}].source_file_sha256", rref.id),
        )?;
        let asset_id = *plan.asset_id_map.get(&rref.asset_id).ok_or_else(|| {
            anyhow!(
                "rom_asset_refs id={} 引用了不存在的 asset_id={}",
                rref.id,
                rref.asset_id
            )
        })?;

        sqlx::query(
            "INSERT INTO rom_asset_refs (
                id, rom_id, asset_id, match_kind, source_set_name,
                source_file_sha256, import_batch_id, created_at
             )
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8)",
        )
        .bind(rref.id)
        .bind(rref.rom_id)
        .bind(asset_id)
        .bind(&rref.match_kind)
        .bind(&rref.source_set_name)
        .bind(&source_sha)
        .bind(&rref.import_batch_id)
        .bind(rref.created_at)
        .execute(&mut **tx)
        .await
        .with_context(|| format!("写入 rom_asset_refs id={} 失败", rref.id))?;
    }

    // 10. roms Pass 2（回填循环引用的 active_build_id / active_thumbnail_ref_id 与 search_text）
    let core_name_by_legacy_id: HashMap<i64, &str> = snapshot
        .core_artifacts
        .iter()
        .map(|c| (c.id, c.core_name.as_str()))
        .collect();
    let core_name_by_build_id: HashMap<i64, &str> = snapshot
        .rom_builds
        .iter()
        .filter_map(|b| {
            core_name_by_legacy_id
                .get(&b.core_artifact_id)
                .map(|name| (b.id, *name))
        })
        .collect();

    for rom in &snapshot.roms {
        let set_name_norm = rom.set_name_normalized.trim().to_ascii_lowercase();
        let core_name = rom
            .active_build_id
            .and_then(|bid| core_name_by_build_id.get(&bid).copied());
        let corpus = pa_core::titles::build_search_corpus(&rom.title, &set_name_norm, core_name);

        sqlx::query(
            "UPDATE roms
             SET active_build_id = $1,
                 active_thumbnail_ref_id = $2,
                 search_text = $3,
                 search_base_text = $4,
                 search_initials = $5,
                 search_text_version = $6
             WHERE id = $7",
        )
        .bind(rom.active_build_id)
        .bind(rom.active_thumbnail_ref_id)
        .bind(&corpus.search_text)
        .bind(&corpus.base_text)
        .bind(&corpus.initials)
        .bind(pa_core::titles::SEARCH_TEXT_VERSION)
        .bind(rom.id)
        .execute(&mut **tx)
        .await
        .with_context(|| format!("更新 roms id={} 指针与 search_text 失败", rom.id))?;
    }

    // 11. favorites
    for fav in &snapshot.favorites {
        let user_id = *plan.user_id_map.get(&fav.user_id).ok_or_else(|| {
            anyhow!(
                "favorites (user_id={}, rom_id={}) 引用了不存在的用户",
                fav.user_id,
                fav.rom_id
            )
        })?;
        sqlx::query(
            "INSERT INTO favorites (user_id, rom_id, created_at)
             VALUES ($1, $2, $3)
             ON CONFLICT (user_id, rom_id) DO NOTHING",
        )
        .bind(user_id)
        .bind(fav.rom_id)
        .bind(fav.created_at)
        .execute(&mut **tx)
        .await
        .with_context(|| {
            format!(
                "写入 favorites (user_id={}, rom_id={}) 失败",
                fav.user_id, fav.rom_id
            )
        })?;
    }

    // 12. rooms
    for room in &snapshot.rooms {
        let status_i16 = i16::try_from(room.status)
            .with_context(|| format!("rooms id={} status 超出范围：{}", room.id, room.status))?;
        let host_user_id = *plan.user_id_map.get(&room.host_user_id).ok_or_else(|| {
            anyhow!(
                "rooms id={} 引用了不存在的 host_user_id={}",
                room.id,
                room.host_user_id
            )
        })?;
        sqlx::query(
            "INSERT INTO rooms (
                id, code, host_user_id, rom_id, rom_build_id, name,
                is_public, allow_play, password_hash, status,
                created_at, updated_at, closed_at
             )
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13)",
        )
        .bind(room.id)
        .bind(&room.code)
        .bind(host_user_id)
        .bind(room.rom_id)
        .bind(room.rom_build_id)
        .bind(&room.name)
        .bind(room.is_public)
        .bind(room.allow_play)
        .bind(&room.password_hash)
        .bind(status_i16)
        .bind(room.created_at)
        .bind(room.updated_at)
        .bind(room.closed_at)
        .execute(&mut **tx)
        .await
        .with_context(|| format!("写入 rooms id={} 失败", room.id))?;
    }

    // 13. save_states（使用映射后的 user_id 生成目标对象键）
    for item in verified_saves {
        let row = &item.resolved.row;
        let mapped_user_id = *plan.user_id_map.get(&row.user_id).ok_or_else(|| {
            anyhow!(
                "save_states id={} 引用了不存在的 user_id={}",
                row.id,
                row.user_id
            )
        })?;
        let build_fp = norm_sha_field(
            &row.build_fingerprint,
            &format!("save_states[id={}].build_fingerprint", row.id),
        )?;
        let core_fp = norm_sha_field(
            &row.core_artifact_fingerprint,
            &format!("save_states[id={}].core_artifact_fingerprint", row.id),
        )?;
        let content_sha = norm_sha_field(
            &row.content_manifest_sha256,
            &format!("save_states[id={}].content_manifest_sha256", row.id),
        )?;
        let slot_i16 = i16::try_from(row.slot)
            .with_context(|| format!("save_states id={} slot 溢出 i16", row.id))?;
        let status_i16 = i16::try_from(row.status)
            .with_context(|| format!("save_states id={} status 溢出 i16", row.id))?;
        let file_size = item
            .save_file_size
            .map(|s| s as i64)
            .unwrap_or_else(|| row.file_size.max(0));
        let target_key = save_blob_key_for(mapped_user_id, &row.build_fingerprint, row.slot);
        let thumbnail_path = if item.resolved.is_active && item.resolved.companion_png.is_some() {
            Some(save_png_blob_key_for(
                mapped_user_id,
                &row.build_fingerprint,
                row.slot,
            ))
        } else {
            None
        };

        sqlx::query(
            "INSERT INTO save_states (
                id, user_id, rom_id, rom_build_id, build_fingerprint,
                core_artifact_fingerprint, content_manifest_sha256,
                slot, storage_backend, file_path, file_size, thumbnail_path,
                status, updated_at
             )
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14)",
        )
        .bind(row.id)
        .bind(mapped_user_id)
        .bind(row.rom_id)
        .bind(row.rom_build_id)
        .bind(&build_fp)
        .bind(&core_fp)
        .bind(&content_sha)
        .bind(slot_i16)
        .bind(storage_backend)
        .bind(&target_key)
        .bind(file_size)
        .bind(thumbnail_path.as_deref())
        .bind(status_i16)
        .bind(row.updated_at)
        .execute(&mut **tx)
        .await
        .with_context(|| format!("写入 save_states id={} 失败", row.id))?;
    }

    // 14. build_validation_runs
    for run in &snapshot.build_validation_runs {
        let browser_sha = norm_sha_field(
            &run.browser_sha256,
            &format!("build_validation_runs[id={}].browser_sha256", run.id),
        )?;
        let core_fp = norm_sha_field(
            &run.core_artifact_fingerprint,
            &format!(
                "build_validation_runs[id={}].core_artifact_fingerprint",
                run.id
            ),
        )?;
        let bios_sha = norm_opt_sha_field(
            &run.bios_manifest_sha256,
            &format!("build_validation_runs[id={}].bios_manifest_sha256", run.id),
        )?;
        let log_asset_id = match run.log_asset_id {
            Some(old_id) => Some(*plan.asset_id_map.get(&old_id).ok_or_else(|| {
                anyhow!(
                    "build_validation_runs id={} 引用了不存在的 log_asset_id={old_id}",
                    run.id
                )
            })?),
            None => None,
        };
        let frame_asset_id = match run.frame_asset_id {
            Some(old_id) => Some(*plan.asset_id_map.get(&old_id).ok_or_else(|| {
                anyhow!(
                    "build_validation_runs id={} 引用了不存在的 frame_asset_id={old_id}",
                    run.id
                )
            })?),
            None => None,
        };
        let accepted_by = match run.accepted_by {
            Some(old_id) => Some(*plan.user_id_map.get(&old_id).ok_or_else(|| {
                anyhow!(
                    "build_validation_runs id={} 引用了不存在的 accepted_by={old_id}",
                    run.id
                )
            })?),
            None => None,
        };

        sqlx::query(
            "INSERT INTO build_validation_runs (
                id, rom_build_id, browser_sha256, harness_version,
                core_artifact_fingerprint, bios_manifest_sha256, result,
                failure_code, log_asset_id, frame_asset_id, acceptance,
                accepted_at, accepted_by, policy_version, created_at
             )
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15)",
        )
        .bind(run.id)
        .bind(run.rom_build_id)
        .bind(&browser_sha)
        .bind(&run.harness_version)
        .bind(&core_fp)
        .bind(&bios_sha)
        .bind(&run.result)
        .bind(&run.failure_code)
        .bind(log_asset_id)
        .bind(frame_asset_id)
        .bind(&run.acceptance)
        .bind(run.accepted_at)
        .bind(accepted_by)
        .bind(&run.policy_version)
        .bind(run.created_at)
        .execute(&mut **tx)
        .await
        .with_context(|| format!("写入 build_validation_runs id={} 失败", run.id))?;
    }

    // 15. batch_build_refs
    for bref in &snapshot.batch_build_refs {
        sqlx::query(
            "INSERT INTO batch_build_refs (import_batch_id, rom_build_id, created_at)
             VALUES ($1, $2, $3)",
        )
        .bind(&bref.import_batch_id)
        .bind(bref.rom_build_id)
        .bind(bref.created_at)
        .execute(&mut **tx)
        .await
        .with_context(|| {
            format!(
                "写入 batch_build_refs ({}, {}) 失败",
                bref.import_batch_id, bref.rom_build_id
            )
        })?;
    }

    // 16. build_source_members
    for member in &snapshot.build_source_members {
        let order_i32 = i32::try_from(member.member_order).with_context(|| {
            format!(
                "build_source_members {}!{} order 溢出 i32",
                member.source_archive_path, member.member_name
            )
        })?;
        let crc_norm = normalize_crc32_hex(
            &member.crc32,
            &format!("build_source_members[build={}].crc32", member.rom_build_id),
        )?;
        let sha_norm = norm_sha_field(
            &member.sha256,
            &format!("build_source_members[build={}].sha256", member.rom_build_id),
        )?;

        sqlx::query(
            "INSERT INTO build_source_members (
                import_batch_id, rom_build_id, source_archive_path, member_name,
                member_role, member_order, member_size, crc32, sha256, created_at
             )
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10)",
        )
        .bind(&member.import_batch_id)
        .bind(member.rom_build_id)
        .bind(&member.source_archive_path)
        .bind(&member.member_name)
        .bind(&member.member_role)
        .bind(order_i32)
        .bind(member.member_size)
        .bind(&crc_norm)
        .bind(&sha_norm)
        .bind(member.created_at)
        .execute(&mut **tx)
        .await
        .with_context(|| {
            format!(
                "写入 build_source_members ({}, {}, {}, {}) 失败",
                member.import_batch_id,
                member.rom_build_id,
                member.source_archive_path,
                member.member_name
            )
        })?;
    }

    // 17. import_operations
    for op in &snapshot.import_operations {
        let seq_i32 = i32::try_from(op.sequence).with_context(|| {
            format!(
                "import_operations id={} sequence 溢出 i32：{}",
                op.id, op.sequence
            )
        })?;
        let before_json = parse_optional_json(
            &op.before_json,
            &format!("import_operations[id={}].before_json", op.id),
        )?;
        let after_json = parse_optional_json(
            &op.after_json,
            &format!("import_operations[id={}].after_json", op.id),
        )?;

        sqlx::query(
            "INSERT INTO import_operations (
                id, import_batch_id, sequence, operation_kind, entity_type,
                entity_key, before_json, after_json, reverted_at, created_at
             )
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10)",
        )
        .bind(op.id)
        .bind(&op.import_batch_id)
        .bind(seq_i32)
        .bind(&op.operation_kind)
        .bind(&op.entity_type)
        .bind(&op.entity_key)
        .bind(before_json)
        .bind(after_json)
        .bind(op.reverted_at)
        .bind(op.created_at)
        .execute(&mut **tx)
        .await
        .with_context(|| format!("写入 import_operations id={} 失败", op.id))?;
    }

    // 若迁移用户合并到目标库现有管理员，按其实际拥有的活跃游戏重新汇总 used_bytes
    for user_id in affected_user_ids {
        sqlx::query(
            "UPDATE users
             SET used_bytes = COALESCE((
                 SELECT SUM(
                     COALESCE(a_arch.file_size, r.file_size, 0) +
                     COALESCE(a_thumb.file_size, 0)
                 )::BIGINT
                 FROM roms r
                 LEFT JOIN rom_builds rb ON rb.id = r.active_build_id
                 LEFT JOIN assets a_arch ON a_arch.id = rb.archive_asset_id
                 LEFT JOIN rom_asset_refs rar ON rar.id = r.active_thumbnail_ref_id AND rar.import_batch_id IS NULL
                 LEFT JOIN assets a_thumb ON a_thumb.id = rar.asset_id
                 WHERE r.user_id = $1 AND r.status = 1
             ), 0)
             WHERE id = $1",
        )
        .bind(user_id)
        .execute(&mut **tx)
        .await
        .with_context(|| format!("重算用户 id={user_id} used_bytes 失败"))?;
    }

    sqlx::query("SET CONSTRAINTS ALL IMMEDIATE")
        .execute(&mut **tx)
        .await
        .context("延迟外键约束校验失败")?;

    Ok(plan)
}

/// 迁移旧版 `childhood-arcade` SQLite 库与资产/存档目录至 PostgreSQL 17 和 `BlobStore`。
pub async fn migrate_legacy(
    pool: &PgPool,
    blob_store: &dyn BlobStore,
    options: &MigrateLegacyOptions,
) -> anyhow::Result<MigrateLegacyReport> {
    migrate_legacy_with_optional_store(pool, Some(blob_store), options).await
}

/// 支持 `--dry-run` 时不初始化对象存储的迁移入口。
pub async fn migrate_legacy_with_optional_store(
    pool: &PgPool,
    blob_store: Option<&dyn BlobStore>,
    options: &MigrateLegacyOptions,
) -> anyhow::Result<MigrateLegacyReport> {
    if !options.dry_run && blob_store.is_none() {
        bail!("非 dry-run 迁移必须提供目标 BlobStore");
    }

    run_migrations(pool)
        .await
        .context("应用 PostgreSQL 17 数据库迁移失败")?;

    let lock_guard = SessionAdvisoryLockGuard::try_acquire(pool).await?;
    let result = migrate_legacy_locked(pool, blob_store, options).await;
    lock_guard.release().await;
    result
}

async fn migrate_legacy_locked(
    pool: &PgPool,
    blob_store: Option<&dyn BlobStore>,
    options: &MigrateLegacyOptions,
) -> anyhow::Result<MigrateLegacyReport> {
    let target_state = inspect_target_db_state(pool)
        .await
        .context("检查目标 PostgreSQL 数据库状态失败")?;
    ensure_target_db_allowed(&target_state, options.allow_non_empty)?;

    let snapshot = load_legacy_snapshot(&options.sqlite_path, &options.saves_root)
        .context("读取旧版 SQLite 快照失败")?;

    let verified_assets = verify_legacy_assets_on_disk(&options.assets_root, &snapshot.assets)
        .await
        .context("旧版资产磁盘校验失败")?;

    let (deduped_saves, deduplicated_save_states_dropped) =
        deduplicate_resolved_save_states(snapshot.resolved_save_states.clone());
    let verified_saves = verify_deduped_saves_on_disk(&options.saves_root, deduped_saves)
        .await
        .context("旧版存档磁盘校验失败")?;

    let storage_backend = blob_store
        .map(|s| s.backend_name().to_string())
        .unwrap_or_else(|| "dry-run".to_string());

    let asset_blobs_transferred = verified_assets.len();
    let asset_bytes_transferred: u64 = verified_assets.iter().map(|a| a.file_size).sum();

    let mut save_blobs_transferred = 0usize;
    let mut save_companion_pngs_transferred = 0usize;
    let mut save_bytes_transferred = 0u64;
    for item in &verified_saves {
        if let Some(size) = item.save_file_size {
            save_blobs_transferred += 1;
            save_bytes_transferred += size;
        }
        if let Some(size) = item.companion_png_file_size {
            save_companion_pngs_transferred += 1;
            save_bytes_transferred += size;
        }
    }

    let old_to_cas_path: HashMap<&str, &str> = verified_assets
        .iter()
        .map(|a| (a.row.file_path.as_str(), a.cas_key.as_str()))
        .collect();

    // 先在可回滚事务中完成全量 JSONB / SHA / CRC / 范围 / 外键预检，并得到确定性的 ID 映射计划。
    // 只有预检完全通过后，才允许开始上传 Blob，避免部分失败留下孤儿文件。
    let mut preflight_tx = pool
        .begin()
        .await
        .context("开启 migrate-legacy 预检事务失败")?;
    sqlx::query("SET CONSTRAINTS ALL DEFERRED")
        .execute(&mut *preflight_tx)
        .await
        .context("设置预检事务延迟约束失败")?;
    let preflight_plan = execute_migration_inserts(
        &mut preflight_tx,
        &snapshot,
        &verified_assets,
        &verified_saves,
        if options.dry_run {
            "local"
        } else {
            storage_backend.as_str()
        },
        None,
        &old_to_cas_path,
    )
    .await
    .context("迁移前数据库校验未通过，未上传任何文件")?;
    preflight_tx
        .rollback()
        .await
        .context("回滚 migrate-legacy 预检事务失败")?;

    let migrated_save_states_count = verified_saves.len();
    let mut sequences_reset = Vec::new();

    if !options.dry_run {
        let store = blob_store.expect("checked non-None above");

        // 流式并发上传 CAS 资产（每文件 64 KiB 缓冲，内存恒定）
        stream::iter(verified_assets.iter())
            .map(|asset| async move {
                let file = tokio::fs::File::open(&asset.disk_path)
                    .await
                    .with_context(|| {
                        format!(
                            "打开旧版资产 id={} 失败：{}",
                            asset.row.id,
                            asset.disk_path.display()
                        )
                    })?;
                let byte_stream =
                    Box::pin(ReaderStream::with_capacity(file, STREAM_CHUNK_CAPACITY));
                let stored = store
                    .put_cas_stream(byte_stream, asset.file_size, asset.row.mime_type.as_deref())
                    .await
                    .with_context(|| {
                        format!(
                            "流式上传旧版资产 id={}（{}）失败",
                            asset.row.id, asset.normalized_sha256
                        )
                    })?;
                if stored.key != asset.cas_key
                    || stored.sha256 != asset.normalized_sha256
                    || stored.size != asset.file_size
                {
                    bail!(
                        "旧版资产 id={} 上传后摘要/大小不一致：期望 ({}, {})，实际 ({}, {})",
                        asset.row.id,
                        asset.cas_key,
                        asset.file_size,
                        stored.key,
                        stored.size
                    );
                }
                Ok::<(), anyhow::Error>(())
            })
            .buffer_unordered(BLOB_UPLOAD_CONCURRENCY)
            .try_collect::<Vec<()>>()
            .await?;

        // 按有限并发逐个读取并上传活跃存档与伴生 PNG（上传完即释放内存，使用映射后的 user_id）
        stream::iter(verified_saves.iter())
            .map(|item| {
                let mapped_user_id = preflight_plan
                    .user_id_map
                    .get(&item.resolved.row.user_id)
                    .copied()
                    .ok_or_else(|| {
                        anyhow!(
                            "save_states id={} 缺少用户映射（user_id={}）",
                            item.resolved.row.id,
                            item.resolved.row.user_id
                        )
                    });
                async move {
                    let mapped_user_id = mapped_user_id?;
                    if let (Some(expected_size), Some(expected_sha)) =
                        (item.save_file_size, item.resolved.source_sha256.as_deref())
                    {
                        let raw = tokio::fs::read(&item.resolved.source_path)
                            .await
                            .with_context(|| {
                                format!(
                                    "读取存档 save_states id={} 失败：{}",
                                    item.resolved.row.id,
                                    item.resolved.source_path.display()
                                )
                            })?;
                        if raw.len() as u64 != expected_size
                            || pa_core::canonical::sha256_hex(&raw) != expected_sha
                        {
                            bail!(
                                "存档 save_states id={} 在上传期间发生变化：{}",
                                item.resolved.row.id,
                                item.resolved.source_path.display()
                            );
                        }
                        let target_key = save_blob_key_for(
                            mapped_user_id,
                            &item.resolved.row.build_fingerprint,
                            item.resolved.row.slot,
                        );
                        store
                            .put_keyed_bytes(
                                &target_key,
                                Bytes::from(raw),
                                Some("application/octet-stream"),
                            )
                            .await
                            .with_context(|| {
                                format!(
                                    "上传存档 save_states id={}（{}）失败",
                                    item.resolved.row.id, target_key
                                )
                            })?;
                    }
                    if let (Some(png_meta), Some(expected_png_size)) =
                        (&item.resolved.companion_png, item.companion_png_file_size)
                    {
                        let png_raw =
                            tokio::fs::read(&png_meta.source_path)
                                .await
                                .with_context(|| {
                                    format!(
                                        "读取存档伴生 PNG save_states id={} 失败：{}",
                                        item.resolved.row.id,
                                        png_meta.source_path.display()
                                    )
                                })?;
                        if png_raw.len() as u64 != expected_png_size
                            || pa_core::canonical::sha256_hex(&png_raw) != png_meta.sha256
                        {
                            bail!(
                                "存档伴生 PNG save_states id={} 在上传期间发生变化：{}",
                                item.resolved.row.id,
                                png_meta.source_path.display()
                            );
                        }
                        let target_png_key = save_png_blob_key_for(
                            mapped_user_id,
                            &item.resolved.row.build_fingerprint,
                            item.resolved.row.slot,
                        );
                        store
                            .put_keyed_bytes(
                                &target_png_key,
                                Bytes::from(png_raw),
                                Some("image/png"),
                            )
                            .await
                            .with_context(|| {
                                format!(
                                    "上传存档伴生 PNG save_states id={}（{}）失败",
                                    item.resolved.row.id, target_png_key
                                )
                            })?;
                    }
                    Ok::<(), anyhow::Error>(())
                }
            })
            .buffer_unordered(BLOB_UPLOAD_CONCURRENCY)
            .try_collect::<Vec<()>>()
            .await?;

        // 正式提交事务：再次校验目标库状态、加资产咨询锁并复核文件存在，全部成功后再提交并重置序列
        let mut tx = pool
            .begin()
            .await
            .context("开启 migrate-legacy 正式提交事务失败")?;
        sqlx::query("SET CONSTRAINTS ALL DEFERRED")
            .execute(&mut *tx)
            .await
            .context("设置正式提交事务延迟约束失败")?;

        let fresh_state = inspect_target_db_state(&mut *tx).await?;
        ensure_target_db_allowed(&fresh_state, options.allow_non_empty)?;

        execute_migration_inserts(
            &mut tx,
            &snapshot,
            &verified_assets,
            &verified_saves,
            &storage_backend,
            Some(store),
            &old_to_cas_path,
        )
        .await?;

        for table in BIGSERIAL_TABLES {
            let sql = format!(
                "SELECT setval(
                    pg_get_serial_sequence('{table}', 'id'),
                    GREATEST(COALESCE((SELECT MAX(id) FROM {table}), 1), 1),
                    COALESCE((SELECT MAX(id) FROM {table}) >= 1, FALSE)
                )"
            );
            sqlx::query(&sql)
                .execute(&mut *tx)
                .await
                .with_context(|| format!("重置表 {table} 的 BIGSERIAL 序列失败"))?;
            sequences_reset.push(table.to_string());
        }

        tx.commit()
            .await
            .context("提交 migrate-legacy 正式事务失败")?;
    }

    let total_blob_bytes_transferred = asset_bytes_transferred + save_bytes_transferred;
    tracing::info!(
        dry_run = options.dry_run,
        storage_backend = %storage_backend,
        users = snapshot.users.len(),
        roms = snapshot.roms.len(),
        rom_builds = snapshot.rom_builds.len(),
        assets = verified_assets.len(),
        save_states = migrated_save_states_count,
        total_blob_bytes_transferred,
        "completed legacy SQLite to PostgreSQL 17 migration"
    );

    Ok(MigrateLegacyReport {
        ok: true,
        kind: "pixel-arcade-legacy-migration-v1".to_string(),
        dry_run: options.dry_run,
        storage_backend,
        tables: MigratedTableCounts {
            settings: snapshot.settings.len(),
            users: snapshot.users.len(),
            sessions: 0,
            assets: verified_assets.len(),
            core_artifacts: snapshot.core_artifacts.len(),
            import_batches: snapshot.import_batches.len(),
            roms: snapshot.roms.len(),
            rom_builds: snapshot.rom_builds.len(),
            rom_asset_refs: snapshot.rom_asset_refs.len(),
            favorites: snapshot.favorites.len(),
            rooms: snapshot.rooms.len(),
            save_states: migrated_save_states_count,
            deduplicated_save_states_dropped,
            build_validation_runs: snapshot.build_validation_runs.len(),
            batch_build_refs: snapshot.batch_build_refs.len(),
            build_source_members: snapshot.build_source_members.len(),
            import_operations: snapshot.import_operations.len(),
        },
        asset_blobs_transferred: if options.dry_run {
            0
        } else {
            asset_blobs_transferred
        },
        asset_bytes_transferred: if options.dry_run {
            0
        } else {
            asset_bytes_transferred
        },
        save_blobs_transferred: if options.dry_run {
            0
        } else {
            save_blobs_transferred
        },
        save_companion_pngs_transferred: if options.dry_run {
            0
        } else {
            save_companion_pngs_transferred
        },
        save_bytes_transferred: if options.dry_run {
            0
        } else {
            save_bytes_transferred
        },
        total_blob_bytes_transferred: if options.dry_run {
            0
        } else {
            total_blob_bytes_transferred
        },
        sequences_reset,
    })
}
