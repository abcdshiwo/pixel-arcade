use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

use chrono::Utc;
use pa_cli::legacy_sqlite::{LegacySaveState, resolve_legacy_save_state};
use pa_cli::zip_det::build_deterministic_zip;
use pa_cli::{
    ImportBatchOptions, MigrateLegacyOptions, PrepareBatchOptions, RollbackBatchOptions,
    import_batch, migrate_legacy, prepare_batch, rollback_batch,
};
use pa_core::canonical::{canonicalize_library_json, hash_canonical_library_json, sha256_hex};
use pa_core::fingerprint::{CoreArtifactIdentity, compute_core_artifact_fingerprint};
use pa_storage::{
    BlobStore, LocalFsBlobStore, cas_key_for_sha256, connect_pool, ensure_initial_admin,
    hash_password_bcrypt_cost, run_migrations,
};
use rusqlite::Connection;
use serde_json::{Value, json};
use sqlx::{PgPool, Row};
use tempfile::TempDir;
use url::Url;

static DB_COUNTER: AtomicU64 = AtomicU64::new(1);

fn pg_admin_url() -> String {
    std::env::var("PA_TEST_PG_ADMIN_URL")
        .unwrap_or_else(|_| "postgres://postgres@127.0.0.1:25432/postgres".to_string())
}

fn db_url_for_database(admin_url: &str, db_name: &str) -> String {
    let mut url = Url::parse(admin_url).expect("valid PA_TEST_PG_ADMIN_URL");
    url.set_path(&format!("/{db_name}"));
    url.to_string()
}

struct EphemeralPgDb {
    admin_url: String,
    db_name: String,
    database_url: String,
    pool: Option<PgPool>,
}

impl EphemeralPgDb {
    async fn create() -> Self {
        let admin_url = pg_admin_url();
        let seq = DB_COUNTER.fetch_add(1, Ordering::Relaxed);
        let db_name = format!(
            "pa_fx_cli_{}_{}_{}",
            std::process::id(),
            Utc::now().timestamp_millis(),
            seq
        );
        let admin_pool = connect_pool(&admin_url, 2)
            .await
            .expect("connect to PostgreSQL admin DB");
        sqlx::query(&format!(r#"CREATE DATABASE "{db_name}""#))
            .execute(&admin_pool)
            .await
            .expect("create ephemeral DB");
        admin_pool.close().await;

        let database_url = db_url_for_database(&admin_url, &db_name);
        let pool = connect_pool(&database_url, 4)
            .await
            .expect("connect to ephemeral DB");
        run_migrations(&pool).await.expect("run migrations");
        Self {
            admin_url,
            db_name,
            database_url,
            pool: Some(pool),
        }
    }

    fn pool(&self) -> &PgPool {
        self.pool.as_ref().expect("pool active")
    }

    async fn cleanup(mut self) {
        if let Some(pool) = self.pool.take() {
            pool.close().await;
        }
        let Ok(admin_pool) = connect_pool(&self.admin_url, 1).await else {
            return;
        };
        let _ = sqlx::query(
            "SELECT pg_terminate_backend(pid) FROM pg_stat_activity WHERE datname = $1 AND pid <> pg_backend_pid()",
        )
        .bind(&self.db_name)
        .execute(&admin_pool)
        .await;
        let _ = sqlx::query(&format!(r#"DROP DATABASE IF EXISTS "{}""#, self.db_name))
            .execute(&admin_pool)
            .await;
        admin_pool.close().await;
    }
}

const CONTRACTED_LEGACY_SQLITE_DDL: &str = r#"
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
    file_path TEXT NOT NULL UNIQUE,
    mime_type TEXT,
    file_size INTEGER NOT NULL,
    sha256 TEXT NOT NULL UNIQUE,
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
    artifact_fingerprint TEXT NOT NULL UNIQUE,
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
    status TEXT NOT NULL,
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
    build_fingerprint TEXT NOT NULL UNIQUE,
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
    slot INTEGER NOT NULL,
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
    created_at INTEGER NOT NULL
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

fn write_cas_file(root: &Path, payload: &[u8]) -> (String, String, i64) {
    let sha = sha256_hex(payload);
    let rel = format!("sha256/{}/{}", &sha[..2], sha);
    let full = root.join("sha256").join(&sha[..2]).join(&sha);
    fs::create_dir_all(full.parent().unwrap()).unwrap();
    fs::write(&full, payload).unwrap();
    (rel, sha, payload.len() as i64)
}

fn count_files_recursive(dir: &Path) -> usize {
    if !dir.exists() {
        return 0;
    }
    let mut count = 0usize;
    for entry in fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            count += count_files_recursive(&path);
        } else {
            count += 1;
        }
    }
    count
}

struct LegacyFixture {
    _tmp: TempDir,
    sqlite_path: PathBuf,
    legacy_assets: PathBuf,
    legacy_saves: PathBuf,
    target_assets: PathBuf,
    target_saves: PathBuf,
    expected_rom_cas_key: String,
    save_build_fp: String,
}

async fn build_legacy_fixture(
    provenance_json: Option<&str>,
    rom_legacy_path: &str,
) -> LegacyFixture {
    let tmp = TempDir::new().unwrap();
    let sqlite_path = tmp.path().join("legacy/app.db");
    let legacy_assets = tmp.path().join("legacy/assets");
    let legacy_saves = tmp.path().join("legacy/saves");
    let target_assets = tmp.path().join("target/assets");
    let target_saves = tmp.path().join("target/saves");
    fs::create_dir_all(sqlite_path.parent().unwrap()).unwrap();
    fs::create_dir_all(&legacy_assets).unwrap();
    fs::create_dir_all(&legacy_saves).unwrap();
    fs::create_dir_all(&target_assets).unwrap();
    fs::create_dir_all(&target_saves).unwrap();

    let (js_path, js_sha, js_size) = write_cas_file(&legacy_assets, b"legacy-core-js");
    let (wasm_path, wasm_sha, wasm_size) = write_cas_file(&legacy_assets, b"\x00asm-legacy-wasm");
    let (rom_path, rom_sha, rom_size) = write_cas_file(&legacy_assets, b"NES\x1a-fx-cli-test-rom");
    let fp_core = sha256_hex(b"fx-cli-core-fp");
    let fp_build = sha256_hex(b"fx-cli-build-fp");
    let content_sha = sha256_hex(b"fx-cli-content");
    let admin_hash = hash_password_bcrypt_cost("LegacyPass!2026".into(), 4)
        .await
        .unwrap();

    let save_dir = legacy_saves.join("1").join(&fp_build);
    fs::create_dir_all(&save_dir).unwrap();
    let save_bytes = b"LEGACY-SAVE-PAYLOAD-1234";
    fs::write(save_dir.join("slot-0.state"), save_bytes).unwrap();

    let conn = Connection::open(&sqlite_path).unwrap();
    conn.execute_batch(CONTRACTED_LEGACY_SQLITE_DDL).unwrap();
    let ts = 1_735_000_000_i64;
    conn.execute(
        "INSERT INTO library_migration_state (id, phase, updated_at) VALUES (1, 'contracted', ?1)",
        [ts],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO settings (key, value, updated_at) VALUES ('registration_enabled', 'true', ?1)",
        [ts],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO users (id, username, password_hash, role, status, created_at, updated_at)
         VALUES (1, 'legacy_admin', ?1, 'admin', 1, ?2, ?2)",
        rusqlite::params![admin_hash, ts],
    )
    .unwrap();
    for (id, kind, path, mime, size, sha) in [
        (
            1_i64,
            "core_js",
            &js_path,
            "text/javascript",
            js_size,
            &js_sha,
        ),
        (
            2,
            "core_wasm",
            &wasm_path,
            "application/wasm",
            wasm_size,
            &wasm_sha,
        ),
        (
            3,
            "rom",
            &rom_path,
            "application/octet-stream",
            rom_size,
            &rom_sha,
        ),
    ] {
        conn.execute(
            "INSERT INTO assets (id, kind, file_path, mime_type, file_size, sha256, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            rusqlite::params![id, kind, path, mime, size, sha, ts],
        )
        .unwrap();
    }
    conn.execute(
        "INSERT INTO core_artifacts (id, core_name, display_version, js_asset_id, js_sha256, wasm_asset_id, wasm_sha256, artifact_fingerprint, provenance_json, is_enabled, created_at)
         VALUES (1, 'fceumm', 'v1.0', 1, ?1, 2, ?2, ?3, ?4, 1, ?5)",
        rusqlite::params![js_sha, wasm_sha, fp_core, provenance_json, ts],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO roms (id, user_id, title, platform, file_name, file_path, file_size, is_public, set_name_normalized, active_build_id, status, created_at, updated_at)
         VALUES (10, 1, 'Test Game', 'nes', 'game.nes', ?1, ?2, 1, 'testgame', 20, 1, ?3, ?3)",
        rusqlite::params![rom_legacy_path, rom_size, ts],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO rom_builds (id, rom_id, core_artifact_id, archive_asset_id, archive_sha256, content_manifest_sha256, build_fingerprint, static_status, archive_layout, created_at)
         VALUES (20, 10, 1, 3, ?1, ?2, ?3, 'complete', 'standalone', ?4)",
        rusqlite::params![rom_sha, content_sha, fp_build, ts],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO save_states (id, user_id, rom_id, rom_build_id, build_fingerprint, core_artifact_fingerprint, content_manifest_sha256, slot, file_path, file_size, status, updated_at)
         VALUES (5, 1, 10, 20, ?1, ?2, ?3, 0, 'slot-0.state', ?4, 1, ?5)",
        rusqlite::params![fp_build, fp_core, content_sha, save_bytes.len() as i64, ts],
    )
    .unwrap();

    LegacyFixture {
        _tmp: tmp,
        sqlite_path,
        legacy_assets,
        legacy_saves,
        target_assets,
        target_saves,
        expected_rom_cas_key: rom_path,
        save_build_fp: fp_build,
    }
}

#[tokio::test]
async fn migrate_legacy_preflight_blocks_orphan_uploads_on_bad_jsonb() {
    let db = EphemeralPgDb::create().await;
    let fx = build_legacy_fixture(Some("{bad json"), "old/non_cas_path/game.nes").await;
    let store = LocalFsBlobStore::with_saves_dir(&fx.target_assets, &fx.target_saves);

    let err = migrate_legacy(
        db.pool(),
        &store,
        &MigrateLegacyOptions {
            sqlite_path: fx.sqlite_path.clone(),
            assets_root: fx.legacy_assets.clone(),
            saves_root: fx.legacy_saves.clone(),
            dry_run: false,
            allow_non_empty: false,
        },
    )
    .await
    .expect_err("invalid JSONB must fail before uploading blobs");
    let msg = format!("{err:#}");
    assert!(msg.contains("JSONB"), "unexpected error: {msg}");
    assert_eq!(count_files_recursive(&fx.target_assets), 0);
    assert_eq!(count_files_recursive(&fx.target_saves), 0);

    db.cleanup().await;
}

#[tokio::test]
async fn migrate_legacy_non_empty_refusal_and_allow_preserves_admin_session_settings_and_normalizes_path()
 {
    let db = EphemeralPgDb::create().await;
    ensure_initial_admin(db.pool(), "fresh_admin", "FreshAdmin!2026")
        .await
        .unwrap();
    let admin_pw_before: String =
        sqlx::query_scalar("SELECT password_hash FROM users WHERE username = 'fresh_admin'")
            .fetch_one(db.pool())
            .await
            .unwrap();
    sqlx::query(
        "INSERT INTO sessions (user_id, token, expires_at) VALUES (1, 'keep_session_hash', NOW() + INTERVAL '1 day')",
    )
    .execute(db.pool())
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO settings (key, value) VALUES ('registration_enabled', 'false'), ('site_title', 'My Fresh Arcade')",
    )
    .execute(db.pool())
    .await
    .unwrap();

    let fx = build_legacy_fixture(None, "old/non_cas_path/game.nes").await;
    let store = LocalFsBlobStore::with_saves_dir(&fx.target_assets, &fx.target_saves);

    // 默认必须拒绝非空目标库
    let err = migrate_legacy(
        db.pool(),
        &store,
        &MigrateLegacyOptions {
            sqlite_path: fx.sqlite_path.clone(),
            assets_root: fx.legacy_assets.clone(),
            saves_root: fx.legacy_saves.clone(),
            dry_run: false,
            allow_non_empty: false,
        },
    )
    .await
    .expect_err("non-empty DB must be refused without allow_non_empty");
    assert!(
        err.to_string().contains("--allow-non-empty"),
        "expected hint about --allow-non-empty, got: {err}"
    );

    // 显式 allow_non_empty 迁移时：不得删除/覆盖现有管理员、会话、设置；且 roms.file_path 归一到 CAS 键
    let report = migrate_legacy(
        db.pool(),
        &store,
        &MigrateLegacyOptions {
            sqlite_path: fx.sqlite_path.clone(),
            assets_root: fx.legacy_assets.clone(),
            saves_root: fx.legacy_saves.clone(),
            dry_run: false,
            allow_non_empty: true,
        },
    )
    .await
    .expect("allow_non_empty migration must succeed");
    assert!(report.ok);

    let (admin_name, admin_pw_after): (String, String) =
        sqlx::query_as("SELECT username, password_hash FROM users WHERE id = 1")
            .fetch_one(db.pool())
            .await
            .unwrap();
    assert_eq!(admin_name, "fresh_admin");
    assert_eq!(admin_pw_after, admin_pw_before);

    let sess_exists: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM sessions WHERE token = 'keep_session_hash')",
    )
    .fetch_one(db.pool())
    .await
    .unwrap();
    assert!(sess_exists, "existing session must not be deleted");

    let reg_enabled: String =
        sqlx::query_scalar("SELECT value FROM settings WHERE key = 'registration_enabled'")
            .fetch_one(db.pool())
            .await
            .unwrap();
    assert_eq!(
        reg_enabled, "false",
        "existing setting must not be overwritten"
    );

    let (rom_owner_id, rom_file_path): (i64, String) =
        sqlx::query_as("SELECT user_id, file_path FROM roms WHERE id = 10")
            .fetch_one(db.pool())
            .await
            .unwrap();
    assert_ne!(
        rom_owner_id, 1,
        "legacy_admin must be remapped instead of overwriting fresh_admin"
    );
    assert_eq!(
        rom_file_path, fx.expected_rom_cas_key,
        "roms.file_path must be normalized to CAS key"
    );

    // 存档文件键必须使用映射后的 user_id
    let save_key = format!("saves/{rom_owner_id}/{}/slot-0.state", fx.save_build_fp);
    assert!(
        store.key_exists(&save_key).await.unwrap(),
        "migrated save blob must live under remapped user_id key {save_key}"
    );

    db.cleanup().await;
}

#[tokio::test]
async fn migrate_legacy_advisory_lock_rejects_concurrent_run() {
    let db = EphemeralPgDb::create().await;
    let fx = build_legacy_fixture(None, "old/game.nes").await;
    let store = LocalFsBlobStore::with_saves_dir(&fx.target_assets, &fx.target_saves);

    let mut lock_conn = db.pool().acquire().await.unwrap();
    let locked: bool = sqlx::query_scalar(
        "SELECT pg_try_advisory_lock(hashtextextended('pixel-arcade:migrate-legacy', 0))",
    )
    .fetch_one(&mut *lock_conn)
    .await
    .unwrap();
    assert!(locked);

    let err = migrate_legacy(
        db.pool(),
        &store,
        &MigrateLegacyOptions {
            sqlite_path: fx.sqlite_path.clone(),
            assets_root: fx.legacy_assets.clone(),
            saves_root: fx.legacy_saves.clone(),
            dry_run: true,
            allow_non_empty: false,
        },
    )
    .await
    .expect_err("concurrent migration must fail immediately on advisory lock");
    assert!(err.to_string().contains("并发"), "unexpected error: {err}");

    let _ = sqlx::query_scalar::<_, bool>(
        "SELECT pg_advisory_unlock(hashtextextended('pixel-arcade:migrate-legacy', 0))",
    )
    .fetch_one(&mut *lock_conn)
    .await;
    db.cleanup().await;
}

#[cfg(windows)]
#[tokio::test]
async fn migrate_legacy_rejects_intermediate_ntfs_junction() {
    let db = EphemeralPgDb::create().await;
    let fx = build_legacy_fixture(None, "old/game.nes").await;
    let external = fx._tmp.path().join("external_secret");
    fs::create_dir_all(&external).unwrap();

    // 将 legacy_assets/sha256 替换为指向外部目录的 NTFS Junction
    let sha_dir = fx.legacy_assets.join("sha256");
    let moved_dir = external.join("sha256_data");
    fs::rename(&sha_dir, &moved_dir).unwrap();
    let status = Command::new("powershell")
        .args([
            "-NoProfile",
            "-Command",
            &format!(
                "New-Item -ItemType Junction -Path '{}' -Target '{}' | Out-Null",
                sha_dir.display().to_string().replace('\'', "''"),
                moved_dir.display().to_string().replace('\'', "''")
            ),
        ])
        .status()
        .expect("invoke New-Item -ItemType Junction");
    assert!(status.success(), "create NTFS Junction failed");

    let store = LocalFsBlobStore::with_saves_dir(&fx.target_assets, &fx.target_saves);
    let err = migrate_legacy(
        db.pool(),
        &store,
        &MigrateLegacyOptions {
            sqlite_path: fx.sqlite_path.clone(),
            assets_root: fx.legacy_assets.clone(),
            saves_root: fx.legacy_saves.clone(),
            dry_run: true,
            allow_non_empty: false,
        },
    )
    .await
    .expect_err("intermediate NTFS junction must be rejected");
    let msg = format!("{err:#}");
    assert!(
        msg.contains("符号链接") || msg.contains("目录联接"),
        "unexpected error: {msg}"
    );

    db.cleanup().await;
}

#[test]
fn resolve_legacy_save_state_skips_soft_deleted_row_on_disk() {
    let tmp = TempDir::new().unwrap();
    let fp = "a".repeat(64);
    let save_dir = tmp.path().join("1").join(&fp);
    fs::create_dir_all(&save_dir).unwrap();
    // 放入非法/损坏文件（若被读取也会触发错误），验证软删除行完全跳过读盘
    fs::write(save_dir.join("slot-0.png"), b"not-a-png").unwrap();

    let row = LegacySaveState {
        id: 1,
        user_id: 1,
        rom_id: 10,
        rom_build_id: 20,
        build_fingerprint: fp,
        core_artifact_fingerprint: "b".repeat(64),
        content_manifest_sha256: "c".repeat(64),
        slot: 0,
        file_path: "slot-0.state".into(),
        file_size: 42,
        status: 0,
        updated_at: Utc::now(),
    };
    let resolved = resolve_legacy_save_state(tmp.path(), &row)
        .expect("inactive save_state should not probe or read disk");
    assert!(!resolved.is_active);
    assert!(!resolved.source_exists);
    assert!(resolved.companion_png.is_none());
}

struct ChainBatchFixture {
    _tmp: TempDir,
    batch_dir: PathBuf,
    contracts_dir: PathBuf,
    repo_root: PathBuf,
    batch_id: String,
    expected_cas_keys: Vec<String>,
}

/// 构造三层 split 继承链：`t:root` (standalone) -> `t:zzz_mid` (split) -> `t:aaa_leaf` (split)。
/// 故意令叶节点字典序小于中间节点，验证拓扑排序。
fn build_multilevel_split_fixture(batch_id: &str) -> ChainBatchFixture {
    let tmp = TempDir::new().unwrap();
    let batch_dir = tmp.path().join("batch");
    let contracts_dir = tmp.path().join("contracts");
    let repo_root = tmp.path().join("repo");
    fs::create_dir_all(batch_dir.join("archives/testcore_v1")).unwrap();
    fs::create_dir_all(&contracts_dir).unwrap();
    fs::create_dir_all(repo_root.join("data/cores")).unwrap();

    let js_raw = b"export const core = 1;\n";
    let wasm_raw = b"\x00asm\x01\x00\x00\x00chain";
    fs::write(repo_root.join("data/cores/testcore.js"), js_raw).unwrap();
    fs::write(repo_root.join("data/cores/testcore.wasm"), wasm_raw).unwrap();
    let js_sha = sha256_hex(js_raw);
    let wasm_sha = sha256_hex(wasm_raw);
    let dat_sha = sha256_hex(b"testcore-dat");
    let commit = "d618e992f33bc79d040f01e3b1589a05566725d9";
    let core_fp = compute_core_artifact_fingerprint(&CoreArtifactIdentity {
        core_name: "testcore".into(),
        display_version: "v1".into(),
        source_commit: commit.into(),
        js_sha256: js_sha.clone(),
        wasm_sha256: wasm_sha.clone(),
        dat_sha256: Some(dat_sha.clone()),
        bios_manifest_sha256: None,
    })
    .unwrap();

    let core_entry = json!({
        "id": "testcore_v1",
        "coreName": "testcore",
        "runtimeVersion": "v1",
        "contractEnabled": true,
        "artifactFingerprint": core_fp,
        "artifacts": {
            "js": { "path": "data/cores/testcore.js", "sha256": js_sha, "hashMode": "raw" },
            "wasm": { "path": "data/cores/testcore.wasm", "sha256": wasm_sha, "hashMode": "raw" }
        },
        "source": { "commit": commit },
        "contract": { "kind": "dat", "name": "test.dat", "sha256": dat_sha }
    });

    let b_root = b"root-bytes".to_vec();
    let b_mid = b"mid-bytes".to_vec();
    let b_leaf = b"leaf-bytes".to_vec();
    let (z_root, m_root) = build_deterministic_zip(&[("root.bin".into(), b_root.clone())]).unwrap();
    let (z_mid, m_mid) = build_deterministic_zip(&[("mid.bin".into(), b_mid.clone())]).unwrap();
    let (z_leaf, m_leaf) = build_deterministic_zip(&[("leaf.bin".into(), b_leaf.clone())]).unwrap();

    let sha_root = sha256_hex(&z_root);
    let sha_mid = sha256_hex(&z_mid);
    let sha_leaf = sha256_hex(&z_leaf);

    fs::write(batch_dir.join("archives/testcore_v1/root.zip"), &z_root).unwrap();
    fs::write(batch_dir.join("archives/testcore_v1/zzz_mid.zip"), &z_mid).unwrap();
    fs::write(batch_dir.join("archives/testcore_v1/aaa_leaf.zip"), &z_leaf).unwrap();

    let items = [
        (
            "t:aaa_leaf",
            "aaa_leaf",
            "split",
            Some("zzz_mid"),
            Some("t:zzz_mid"),
            &z_leaf,
            &m_leaf,
            &sha_leaf,
            &b_leaf,
        ),
        (
            "t:root",
            "root",
            "standalone",
            None,
            None,
            &z_root,
            &m_root,
            &sha_root,
            &b_root,
        ),
        (
            "t:zzz_mid",
            "zzz_mid",
            "split",
            Some("root"),
            Some("t:root"),
            &z_mid,
            &m_mid,
            &sha_mid,
            &b_mid,
        ),
    ];

    let mut cand_rows = Vec::new();
    let mut resolutions = Vec::new();
    let mut archives = Vec::new();
    let mut thumbnails = Vec::new();

    for (cid, set, layout, parent_set, parent_cid, z, members, z_sha, payload) in &items {
        let fp = sha256_hex(format!("fp-{cid}").as_bytes());
        let raw = sha256_hex(format!("raw-{cid}").as_bytes());
        let crc = format!("{:08x}", crc32fast::hash(payload));
        let m_name = members[0].name.clone();
        cand_rows.push(json!({
            "id": cid,
            "coreArtifactId": "testcore_v1",
            "setName": set,
            "title": format!("Title {set}"),
            "platform": "arcade",
            "relationKind": if parent_set.is_some() { "clone" } else { "parent" },
            "datParentSetName": parent_set,
            "archiveLayout": layout,
            "runtimeParentSetName": parent_set,
            "runtimeContractFingerprint": fp,
            "rawContentContractSha256": raw,
            "members": [[m_name, payload.len(), crc]]
        }));
        resolutions.push(json!({
            "candidateId": cid,
            "runtimeContractFingerprint": fp,
            "rawContentContractSha256": raw,
            "state": "ready",
            "reasons": []
        }));
        let mut mounts = Vec::new();
        if let (Some(pset), Some(pcid)) = (parent_set, parent_cid) {
            mounts.push(json!({
                "role": "parent",
                "candidateId": pcid,
                "path": format!("archives/testcore_v1/{pset}.zip")
            }));
        }
        mounts.push(json!({
            "role": "primary",
            "candidateId": cid,
            "path": format!("archives/testcore_v1/{set}.zip")
        }));
        archives.push(json!({
            "candidateId": cid,
            "coreArtifactId": "testcore_v1",
            "setName": set,
            "title": format!("Title {set}"),
            "platform": "arcade",
            "relationKind": if parent_set.is_some() { "clone" } else { "parent" },
            "datParentSetName": parent_set,
            "familyRootSetName": parent_set.unwrap_or(set),
            "archiveLayout": layout,
            "archivePath": format!("archives/testcore_v1/{set}.zip"),
            "archiveSha256": z_sha,
            "archiveSize": z.len(),
            "mounts": mounts,
            "members": members.iter().map(|m| json!({
                "name": m.name,
                "size": m.size,
                "crc32": m.crc32,
                "sha256": m.sha256,
                "sourcePath": format!("roms/{set}.zip!{}", m.name)
            })).collect::<Vec<_>>()
        }));
        thumbnails.push(json!({
            "candidateId": cid,
            "sourceSetName": set,
            "matchKind": "exact",
            "sourcePath": null,
            "sourceFileSha256": null,
            "sourceFileSize": 0,
            "assetPath": null,
            "sha256": null,
            "fileSize": 0
        }));
    }

    let contract_docs = [
        (
            "alias-folds.json",
            json!({ "schemaVersion": 1, "rows": [] }),
        ),
        (
            "candidates.json",
            json!({ "schemaVersion": 1, "rows": cand_rows }),
        ),
        (
            "cores.json",
            json!({ "schemaVersion": 1, "cores": [core_entry.clone()] }),
        ),
        ("sources.json", json!({ "schemaVersion": 1, "inputs": [] })),
    ];
    let mut sums_lines = Vec::new();
    let mut hashes = BTreeMap::new();
    for (name, doc) in &contract_docs {
        let bytes = format!("{}\n", serde_json::to_string_pretty(doc).unwrap()).into_bytes();
        let digest = sha256_hex(&bytes);
        fs::write(contracts_dir.join(name), &bytes).unwrap();
        sums_lines.push(format!("{digest}  {name}"));
        hashes.insert(*name, digest);
    }
    let sums_bytes = format!("{}\n", sums_lines.join("\n")).into_bytes();
    let sums_sha = sha256_hex(&sums_bytes);
    fs::write(contracts_dir.join("SHA256SUMS.txt"), &sums_bytes).unwrap();

    let mut manifest = json!({
        "schemaVersion": 1,
        "kind": "w165-import-batch-v1",
        "batchId": batch_id,
        "coldSource": { "sha256": sha256_hex(b"chain-cold"), "fileSize": 100 },
        "contracts": {
            "sha256sumsSha256": sums_sha,
            "alias-foldsSha256": hashes["alias-folds.json"],
            "candidatesSha256": hashes["candidates.json"],
            "coresSha256": hashes["cores.json"],
            "sourcesSha256": hashes["sources.json"]
        },
        "cores": [core_entry],
        "candidateResolutions": resolutions,
        "archives": archives,
        "thumbnails": thumbnails,
        "thumbnailSources": [],
        "summary": {
            "candidateRows": 3,
            "runtimeCoreScopedContracts": 3,
            "globalRawPayloadIdentities": 3,
            "generatedArchiveCount": 3
        }
    });
    let manifest_sha = hash_canonical_library_json(&manifest);
    manifest
        .as_object_mut()
        .unwrap()
        .insert("manifestSha256".into(), Value::String(manifest_sha));
    fs::write(
        batch_dir.join("manifest.json"),
        format!("{}\n", canonicalize_library_json(&manifest)),
    )
    .unwrap();

    ChainBatchFixture {
        _tmp: tmp,
        batch_dir,
        contracts_dir,
        repo_root,
        batch_id: batch_id.to_string(),
        expected_cas_keys: vec![
            cas_key_for_sha256(&js_sha).unwrap(),
            cas_key_for_sha256(&wasm_sha).unwrap(),
            cas_key_for_sha256(&sha_root).unwrap(),
            cas_key_for_sha256(&sha_mid).unwrap(),
            cas_key_for_sha256(&sha_leaf).unwrap(),
        ],
    }
}

#[tokio::test]
async fn import_batch_toposort_publish_upgrade_soft_delete_guard_and_rollback_fixes() {
    let db = EphemeralPgDb::create().await;
    ensure_initial_admin(db.pool(), "admin", "AdminSecret!2026")
        .await
        .unwrap();
    let owner_user_id: i64 = sqlx::query_scalar("SELECT id FROM users WHERE username = 'admin'")
        .fetch_one(db.pool())
        .await
        .unwrap();

    let tmp = TempDir::new().unwrap();
    let real_assets = tmp.path().join("real_assets");
    let wrong_assets = tmp.path().join("wrong_assets");
    fs::create_dir_all(&real_assets).unwrap();
    fs::create_dir_all(&wrong_assets).unwrap();
    let real_store = LocalFsBlobStore::new(&real_assets);
    let wrong_store = LocalFsBlobStore::new(&wrong_assets);

    let fx = build_multilevel_split_fixture("w165-chain-fixes");

    // 预置一个同键的已存在活跃 ROM（root）验证 rollback 三方比对只还原自己改过的字段
    sqlx::query(
        "INSERT INTO roms (user_id, title, platform, file_name, file_path, file_size, is_public, set_name_normalized, version_label, status)
         VALUES ($1, 'Existing Root', 'arcade', 'root.zip', 'existing/root.zip', 10, FALSE, 'root', 'OLD_LABEL', 1)",
    )
    .bind(owner_user_id)
    .execute(db.pool())
    .await
    .unwrap();

    // 1. 私有导入多层 split 链（t:aaa_leaf 字典序小于 t:zzz_mid）
    let priv_rep = import_batch(
        db.pool(),
        &real_store,
        &ImportBatchOptions {
            batch_dir: fx.batch_dir.clone(),
            owner_user_id,
            contracts_dir: Some(fx.contracts_dir.clone()),
            repo_root: Some(fx.repo_root.clone()),
            publish: false,
            dry_run: false,
        },
    )
    .await
    .expect("multilevel split import must succeed with topological sort");
    assert_eq!(priv_rep.status, "committed_private");
    assert_eq!(priv_rep.imported_candidates, Some(3));

    // 管理员在导入后修改了 root 的 version_label
    sqlx::query(
        "UPDATE roms SET version_label = 'ADMIN_EDITED_LABEL' WHERE set_name_normalized = 'root'",
    )
    .execute(db.pool())
    .await
    .unwrap();

    // 2. 在错误空目录执行 rollback-batch -> 必须 fail-closed，不修改 DB！
    let wrong_dir_err = rollback_batch(
        db.pool(),
        &wrong_store,
        &RollbackBatchOptions {
            batch_id: fx.batch_id.clone(),
            dry_run: false,
        },
    )
    .await
    .expect_err("rollback against wrong/empty asset dir must fail closed");
    assert!(
        wrong_dir_err.to_string().contains("LIBRARY_ASSET_ROOT"),
        "unexpected error: {wrong_dir_err}"
    );
    let still_priv: String = sqlx::query_scalar("SELECT status FROM import_batches WHERE id = $1")
        .bind(&fx.batch_id)
        .fetch_one(db.pool())
        .await
        .unwrap();
    assert_eq!(still_priv, "committed_private");

    // 3. 在正确目录执行 rollback-batch -> 只解除 DB 引用，不删 CAS 文件，不覆盖 ADMIN_EDITED_LABEL
    let rb = rollback_batch(
        db.pool(),
        &real_store,
        &RollbackBatchOptions {
            batch_id: fx.batch_id.clone(),
            dry_run: false,
        },
    )
    .await
    .expect("rollback against real asset dir must succeed");
    assert_eq!(rb.status, "rolled_back");
    assert_eq!(rb.deleted_blobs, 0);
    assert_eq!(rb.unreferenced_blobs, 5);
    for key in &fx.expected_cas_keys {
        assert!(
            real_store.key_exists(key).await.unwrap(),
            "CAS blob {key} must be retained for gc"
        );
    }
    let label_after_rb: String =
        sqlx::query_scalar("SELECT version_label FROM roms WHERE set_name_normalized = 'root'")
            .fetch_one(db.pool())
            .await
            .unwrap();
    assert_eq!(
        label_after_rb, "ADMIN_EDITED_LABEL",
        "rollback must not clobber admin-edited unrelated field"
    );

    // 4. 回滚后重新私有导入 -> 必须成功且保留连续的 import_operations.sequence
    let reimport = import_batch(
        db.pool(),
        &real_store,
        &ImportBatchOptions {
            batch_dir: fx.batch_dir.clone(),
            owner_user_id,
            contracts_dir: Some(fx.contracts_dir.clone()),
            repo_root: Some(fx.repo_root.clone()),
            publish: false,
            dry_run: false,
        },
    )
    .await
    .expect("reimport after rollback must succeed");
    assert_eq!(reimport.status, "committed_private");
    assert!(!reimport.noop);

    // 5. 对已 committed_private 批次执行 `--publish` -> 必须真正发布升级！
    let upgraded = import_batch(
        db.pool(),
        &real_store,
        &ImportBatchOptions {
            batch_dir: fx.batch_dir.clone(),
            owner_user_id,
            contracts_dir: Some(fx.contracts_dir.clone()),
            repo_root: Some(fx.repo_root.clone()),
            publish: true,
            dry_run: false,
        },
    )
    .await
    .expect("--publish on committed_private batch must upgrade to published");
    assert_eq!(upgraded.status, "published");
    assert!(!upgraded.noop);
    assert!(upgraded.writes > 0);

    let public_count: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM roms WHERE is_public = TRUE AND status = 1")
            .fetch_one(db.pool())
            .await
            .unwrap();
    assert_eq!(public_count, 3);
    let accepted_runs: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM build_validation_runs WHERE acceptance = 'accepted'",
    )
    .fetch_one(db.pool())
    .await
    .unwrap();
    assert_eq!(accepted_runs, 3);

    // 再次执行 `--publish` 应为幂等 noop
    let noop_pub = import_batch(
        db.pool(),
        &real_store,
        &ImportBatchOptions {
            batch_dir: fx.batch_dir.clone(),
            owner_user_id,
            contracts_dir: Some(fx.contracts_dir.clone()),
            repo_root: Some(fx.repo_root.clone()),
            publish: true,
            dry_run: false,
        },
    )
    .await
    .unwrap();
    assert!(noop_pub.noop && noop_pub.status == "published");

    // 验证 import_operations 序号连续
    let seqs: Vec<i32> = sqlx::query_scalar(
        "SELECT sequence FROM import_operations WHERE import_batch_id = $1 ORDER BY sequence ASC",
    )
    .bind(&fx.batch_id)
    .fetch_all(db.pool())
    .await
    .unwrap();
    for (idx, seq) in seqs.iter().enumerate() {
        assert_eq!(*seq, (idx as i32) + 1);
    }

    db.cleanup().await;
}

#[tokio::test]
async fn import_batch_refuses_soft_deleted_rom_collision() {
    let db = EphemeralPgDb::create().await;
    ensure_initial_admin(db.pool(), "admin", "AdminSecret!2026")
        .await
        .unwrap();
    let owner_user_id: i64 = sqlx::query_scalar("SELECT id FROM users WHERE username = 'admin'")
        .fetch_one(db.pool())
        .await
        .unwrap();

    // 预置回收站（status = 0）同名 ROM
    sqlx::query(
        "INSERT INTO roms (user_id, title, platform, file_name, file_path, file_size, is_public, set_name_normalized, status)
         VALUES ($1, 'Trashed Root', 'arcade', 'root.zip', 'old/root.zip', 10, FALSE, 'root', 0)",
    )
    .bind(owner_user_id)
    .execute(db.pool())
    .await
    .unwrap();

    let tmp = TempDir::new().unwrap();
    let store = LocalFsBlobStore::new(tmp.path().join("cas"));
    let fx = build_multilevel_split_fixture("w165-trashed-guard");

    let err = import_batch(
        db.pool(),
        &store,
        &ImportBatchOptions {
            batch_dir: fx.batch_dir.clone(),
            owner_user_id,
            contracts_dir: Some(fx.contracts_dir.clone()),
            repo_root: Some(fx.repo_root.clone()),
            publish: true,
            dry_run: false,
        },
    )
    .await
    .expect_err("import onto soft-deleted ROM must fail closed");
    assert!(
        err.to_string().contains("回收站"),
        "expected trash conflict message, got: {err}"
    );

    let row = sqlx::query(
        "SELECT status, is_public, active_build_id FROM roms WHERE set_name_normalized = 'root'",
    )
    .fetch_one(db.pool())
    .await
    .unwrap();
    assert_eq!(row.get::<i16, _>("status"), 0);
    assert!(!row.get::<bool, _>("is_public"));
    assert!(row.get::<Option<i64>, _>("active_build_id").is_none());

    db.cleanup().await;
}

#[test]
fn prepare_batch_rejects_duplicate_core_set_pair() {
    let tmp = TempDir::new().unwrap();
    let source_root = tmp.path().join("source");
    let contracts_dir = tmp.path().join("contracts");
    let output_dir = tmp.path().join("out");
    let cold_source = tmp.path().join("cold.7z");
    fs::create_dir_all(source_root.join("roms")).unwrap();
    fs::create_dir_all(&contracts_dir).unwrap();
    fs::write(&cold_source, b"cold-archive").unwrap();

    let rom_bytes = b"dup-rom-bytes";
    let (z, _) = build_deterministic_zip(&[("a.bin".into(), rom_bytes.to_vec())]).unwrap();
    fs::write(source_root.join("roms/gamea.zip"), &z).unwrap();
    let crc = format!("{:08x}", crc32fast::hash(rom_bytes));
    let fp = sha256_hex(b"dup-fp");
    let raw = sha256_hex(b"dup-raw");

    let cands = json!({
        "schemaVersion": 1,
        "rows": [
            {
                "id": "t:gamea_1",
                "coreArtifactId": "testcore_v1",
                "setName": "gamea",
                "title": "Game A 1",
                "platform": "arcade",
                "relationKind": "parent",
                "datParentSetName": null,
                "archiveLayout": "standalone",
                "runtimeParentSetName": null,
                "runtimeContractFingerprint": fp,
                "rawContentContractSha256": raw,
                "members": [["a.bin", rom_bytes.len(), crc]]
            },
            {
                "id": "t:gamea_2",
                "coreArtifactId": "testcore_v1",
                "setName": "gamea",
                "title": "Game A 2",
                "platform": "arcade",
                "relationKind": "parent",
                "datParentSetName": null,
                "archiveLayout": "standalone",
                "runtimeParentSetName": null,
                "runtimeContractFingerprint": fp,
                "rawContentContractSha256": raw,
                "members": [["a.bin", rom_bytes.len(), crc]]
            }
        ]
    });
    let js_sha = sha256_hex(b"js");
    let wasm_sha = sha256_hex(b"wasm");
    let dat_sha = sha256_hex(b"dat");
    let commit = "d618e992f33bc79d040f01e3b1589a05566725d9";
    let dup_core_fp = compute_core_artifact_fingerprint(&CoreArtifactIdentity {
        core_name: "testcore".into(),
        display_version: "v1".into(),
        source_commit: commit.into(),
        js_sha256: js_sha.clone(),
        wasm_sha256: wasm_sha.clone(),
        dat_sha256: Some(dat_sha.clone()),
        bios_manifest_sha256: None,
    })
    .unwrap();
    let core_entry = json!({
        "id": "testcore_v1",
        "coreName": "testcore",
        "runtimeVersion": "v1",
        "contractEnabled": true,
        "artifactFingerprint": dup_core_fp,
        "artifacts": {
            "js": { "path": "data/cores/testcore.js", "sha256": js_sha, "hashMode": "raw" },
            "wasm": { "path": "data/cores/testcore.wasm", "sha256": wasm_sha, "hashMode": "raw" }
        },
        "source": { "commit": commit },
        "contract": { "kind": "dat", "name": "test.dat", "sha256": dat_sha }
    });
    let docs = [
        (
            "alias-folds.json",
            json!({ "schemaVersion": 1, "rows": [] }),
        ),
        ("candidates.json", cands),
        (
            "cores.json",
            json!({ "schemaVersion": 1, "cores": [core_entry] }),
        ),
        ("sources.json", json!({ "schemaVersion": 1, "inputs": [] })),
    ];
    let mut sums = Vec::new();
    for (name, val) in &docs {
        let bytes = format!("{}\n", serde_json::to_string_pretty(val).unwrap()).into_bytes();
        let sha = sha256_hex(&bytes);
        fs::write(contracts_dir.join(name), &bytes).unwrap();
        sums.push(format!("{sha}  {name}"));
    }
    fs::write(
        contracts_dir.join("SHA256SUMS.txt"),
        format!("{}\n", sums.join("\n")),
    )
    .unwrap();

    let err = prepare_batch(&PrepareBatchOptions {
        source_root,
        cold_source,
        contracts_dir,
        output_dir,
        batch_id: None,
        dry_run: true,
    })
    .expect_err("duplicate (coreArtifactId, setName) must be rejected early");
    let msg = err.to_string();
    assert!(
        msg.contains("重复") && msg.contains("t:gamea_1") && msg.contains("t:gamea_2"),
        "unexpected error: {msg}"
    );
}

#[tokio::test]
async fn cli_binary_help_hides_password_dry_run_skips_storage_and_gc_placeholder() {
    let bin = env!("CARGO_BIN_EXE_pixel-arcade-cli");
    let secret_url = "postgres://postgres:SUPER_SECRET_PW_9876@127.0.0.1:25432/nonexistent";

    for sub in ["migrate-legacy", "import-batch", "rollback-batch", "gc"] {
        let out = Command::new(bin)
            .env("DATABASE_URL", secret_url)
            .args([sub, "--help"])
            .output()
            .expect("run --help");
        assert!(out.status.success(), "{sub} --help failed");
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert!(
            !stdout.contains("SUPER_SECRET_PW_9876"),
            "{sub} --help leaked DATABASE_URL password: {stdout}"
        );
    }

    let root_help = Command::new(bin)
        .arg("--help")
        .output()
        .expect("root --help");
    let root_stdout = String::from_utf8_lossy(&root_help.stdout);
    assert!(root_stdout.contains("STORAGE_BACKEND"));
    assert!(root_stdout.contains("LIBRARY_ASSET_ROOT"));
    assert!(root_stdout.contains("SAVES_DIR"));

    // `--dry-run` 不得因 STORAGE_BACKEND=bogus 而失败
    let db = EphemeralPgDb::create().await;
    let fx = build_legacy_fixture(None, "old/game.nes").await;
    let dry_out = Command::new(bin)
        .env("STORAGE_BACKEND", "bogus")
        .env("DATABASE_URL", &db.database_url)
        .args([
            "migrate-legacy",
            "--sqlite",
            fx.sqlite_path.to_str().unwrap(),
            "--assets",
            fx.legacy_assets.to_str().unwrap(),
            "--saves",
            fx.legacy_saves.to_str().unwrap(),
            "--dry-run",
        ])
        .output()
        .expect("run migrate-legacy --dry-run");
    assert!(
        dry_out.status.success(),
        "migrate-legacy --dry-run must ignore bogus STORAGE_BACKEND, stderr: {}",
        String::from_utf8_lossy(&dry_out.stderr)
    );

    // `gc` 子命令直接调用 pa_storage::gc::run_gc，dry-run 正常返回 JSON 报告
    let gc_out = Command::new(bin)
        .env("STORAGE_BACKEND", "local")
        .env("LIBRARY_ASSET_ROOT", &fx.target_assets)
        .env("DATABASE_URL", &db.database_url)
        .args(["gc", "--min-age-secs", "60", "--dry-run"])
        .output()
        .expect("run gc dry-run");
    assert!(
        gc_out.status.success(),
        "gc --dry-run must succeed, stderr: {}",
        String::from_utf8_lossy(&gc_out.stderr)
    );
    let gc_report: serde_json::Value =
        serde_json::from_slice(&gc_out.stdout).expect("gc stdout must be valid JSON");
    assert_eq!(gc_report["dry_run"], true);

    db.cleanup().await;
}

#[tokio::test]
async fn migrate_legacy_merges_registration_setting_keys_and_no_duplicate_save_indexes() {
    let db = EphemeralPgDb::create().await;

    // 1. Verify no duplicate index definitions exist across public schema (e.g. save_states)
    let dups: Vec<String> = sqlx::query_scalar(
        "SELECT string_agg(indexname, ', ' ORDER BY indexname)
         FROM pg_indexes
         WHERE schemaname = 'public'
         GROUP BY regexp_replace(indexdef, '^CREATE (UNIQUE )?INDEX \\S+ ON ', '')
         HAVING COUNT(*) > 1",
    )
    .fetch_all(db.pool())
    .await
    .unwrap();
    assert!(
        dups.is_empty(),
        "duplicate indexes found after migration: {dups:?}"
    );

    // 2. Target DB already has canonical camelCase `registrationEnabled = '0'`,
    //    legacy SQLite has snake_case `registration_enabled = 'true'`.
    //    Migration MUST NOT insert a second `registration_enabled` row or overwrite `'0'`.
    sqlx::query("INSERT INTO settings (key, value) VALUES ('registrationEnabled', '0')")
        .execute(db.pool())
        .await
        .unwrap();
    let fx = build_legacy_fixture(None, "old/reg_merge.nes").await;
    let store = LocalFsBlobStore::with_saves_dir(&fx.target_assets, &fx.target_saves);
    let report = migrate_legacy(
        db.pool(),
        &store,
        &MigrateLegacyOptions {
            sqlite_path: fx.sqlite_path.clone(),
            assets_root: fx.legacy_assets.clone(),
            saves_root: fx.legacy_saves.clone(),
            dry_run: false,
            allow_non_empty: true,
        },
    )
    .await
    .expect("allow_non_empty migration must succeed");
    assert!(report.ok);

    let keys: Vec<(String, String)> =
        sqlx::query_as("SELECT key, value FROM settings ORDER BY key ASC")
            .fetch_all(db.pool())
            .await
            .unwrap();
    assert_eq!(
        keys,
        vec![("registrationEnabled".to_string(), "0".to_string())],
        "legacy registration_enabled must merge cleanly with existing registrationEnabled"
    );

    // 3. On a clean empty target DB, legacy `registration_enabled = 'true'` is written as
    //    canonical `registrationEnabled = '1'`.
    let db_empty = EphemeralPgDb::create().await;
    let fx2 = build_legacy_fixture(None, "old/reg_empty.nes").await;
    let store2 = LocalFsBlobStore::with_saves_dir(&fx2.target_assets, &fx2.target_saves);
    migrate_legacy(
        db_empty.pool(),
        &store2,
        &MigrateLegacyOptions {
            sqlite_path: fx2.sqlite_path.clone(),
            assets_root: fx2.legacy_assets.clone(),
            saves_root: fx2.legacy_saves.clone(),
            dry_run: false,
            allow_non_empty: false,
        },
    )
    .await
    .expect("empty migration must succeed");
    let empty_keys: Vec<(String, String)> =
        sqlx::query_as("SELECT key, value FROM settings ORDER BY key ASC")
            .fetch_all(db_empty.pool())
            .await
            .unwrap();
    assert_eq!(
        empty_keys,
        vec![("registrationEnabled".to_string(), "1".to_string())]
    );

    db.cleanup().await;
    db_empty.cleanup().await;
}
