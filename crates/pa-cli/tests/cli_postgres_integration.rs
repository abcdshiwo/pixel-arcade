use std::collections::BTreeMap;
use std::fs;
use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use image::{DynamicImage, ImageFormat, Rgb, RgbImage};
use pa_cli::batch_cmd::{
    ImportBatchOptions, ImportBatchReport, RollbackBatchOptions, VerifyBatchReport, import_batch,
    rollback_batch, verify_batch,
};
use pa_cli::migrate_cmd::{
    BIGSERIAL_TABLES, MigrateLegacyOptions, MigrateLegacyReport, migrate_legacy,
};
use pa_cli::prepare_cmd::{PrepareBatchOptions, PrepareBatchReport, prepare_batch};
use pa_cli::zip_det::{build_deterministic_zip, transcode_thumbnail_to_webp};
use pa_core::canonical::{canonicalize_library_json, hash_canonical_library_json, sha256_hex};
use pa_core::fingerprint::{CoreArtifactIdentity, compute_core_artifact_fingerprint};
use pa_storage::{
    BlobStore, LocalFsBlobStore, cas_key_for_sha256, connect_pool, count_asset_references,
    ensure_initial_admin, hash_password_bcrypt_cost, run_migrations, verify_password,
};
use rusqlite::Connection;
use serde_json::{Value, json};
use sqlx::PgPool;
use tempfile::TempDir;

static DB_COUNTER: AtomicU64 = AtomicU64::new(1);

fn pg_admin_url() -> String {
    std::env::var("TEST_DATABASE_URL")
        .or_else(|_| std::env::var("PA_TEST_PG_ADMIN_URL"))
        .unwrap_or_else(|_| "postgres://postgres@127.0.0.1:25432/postgres".to_string())
}

fn db_url_for_database(admin_url: &str, db_name: &str) -> String {
    let mut parsed = url::Url::parse(admin_url).expect("parse PostgreSQL test admin URL");
    parsed.set_path(&format!("/{db_name}"));
    parsed.to_string()
}

fn next_ephemeral_db_name() -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let seq = DB_COUNTER.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();
    let seed = format!("{nanos}-{pid}-{seq}");
    let hex16 = &sha256_hex(seed.as_bytes())[..16];
    format!("pa_cli_test_{hex16}")
}

struct EphemeralPgDb {
    db_name: String,
    database_url: String,
    pool: Option<PgPool>,
    cleaned_up: bool,
}

impl EphemeralPgDb {
    async fn create() -> Self {
        let admin_url = pg_admin_url();
        let admin_pool = connect_pool(&admin_url, 2)
            .await
            .expect("connect to PostgreSQL 17 admin DB at 127.0.0.1:25432");

        let db_name = next_ephemeral_db_name();
        let create_sql = format!("CREATE DATABASE {db_name}");
        sqlx::query(&create_sql)
            .execute(&admin_pool)
            .await
            .expect("create isolated ephemeral test database");
        admin_pool.close().await;

        let database_url = db_url_for_database(&admin_url, &db_name);
        let pool = connect_pool(&database_url, 5)
            .await
            .expect("connect to ephemeral test database");

        Self {
            db_name,
            database_url,
            pool: Some(pool),
            cleaned_up: false,
        }
    }

    fn pool(&self) -> &PgPool {
        self.pool.as_ref().expect("pool active")
    }

    async fn cleanup(mut self) {
        if let Some(pool) = self.pool.take() {
            pool.close().await;
        }
        if let Ok(admin_pool) = connect_pool(&pg_admin_url(), 2).await {
            let drop_sql = format!("DROP DATABASE IF EXISTS {} WITH (FORCE)", self.db_name);
            let _ = sqlx::query(&drop_sql).execute(&admin_pool).await;
            admin_pool.close().await;
        }
        self.cleaned_up = true;
    }
}

impl Drop for EphemeralPgDb {
    fn drop(&mut self) {
        if self.cleaned_up {
            return;
        }
        let db_name = self.db_name.clone();
        let admin_url = pg_admin_url();
        let pool_opt = self.pool.take();
        let _ = std::thread::spawn(move || {
            if let Ok(rt) = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            {
                rt.block_on(async move {
                    if let Some(pool) = pool_opt {
                        pool.close().await;
                    }
                    if let Ok(admin_pool) = connect_pool(&admin_url, 1).await {
                        let drop_sql = format!("DROP DATABASE IF EXISTS {db_name} WITH (FORCE)");
                        let _ = sqlx::query(&drop_sql).execute(&admin_pool).await;
                        admin_pool.close().await;
                    }
                });
            }
        })
        .join();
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

fn make_sample_png_bytes(r: u8, g: u8, b: u8) -> Vec<u8> {
    let mut img = RgbImage::new(8, 8);
    for y in 0..8 {
        for x in 0..8 {
            img.put_pixel(
                x,
                y,
                Rgb([r.wrapping_add(x as u8), g.wrapping_add(y as u8), b]),
            );
        }
    }
    let mut buf = Vec::new();
    DynamicImage::ImageRgb8(img)
        .write_to(&mut Cursor::new(&mut buf), ImageFormat::Png)
        .expect("encode sample PNG");
    buf
}

fn write_legacy_cas_file(legacy_assets_root: &Path, payload: &[u8]) -> (String, String, i64) {
    let sha = sha256_hex(payload);
    let rel = format!("sha256/{}/{}", &sha[..2], sha);
    let full = legacy_assets_root.join("sha256").join(&sha[..2]).join(&sha);
    fs::create_dir_all(full.parent().unwrap()).unwrap();
    fs::write(&full, payload).unwrap();
    (rel, sha, payload.len() as i64)
}

#[tokio::test]
async fn end_to_end_migrate_legacy_sqlite_to_postgres17_and_blob_store() {
    let db = EphemeralPgDb::create().await;
    let tmp = TempDir::new().unwrap();

    let sqlite_path = tmp.path().join("legacy/app.db");
    let legacy_assets_dir = tmp.path().join("legacy/library-assets");
    let legacy_saves_dir = tmp.path().join("legacy/saves");
    let target_blob_assets = tmp.path().join("target/library-assets");
    let target_blob_saves = tmp.path().join("target/saves");

    fs::create_dir_all(sqlite_path.parent().unwrap()).unwrap();
    fs::create_dir_all(&legacy_assets_dir).unwrap();
    fs::create_dir_all(&legacy_saves_dir).unwrap();
    fs::create_dir_all(&target_blob_assets).unwrap();
    fs::create_dir_all(&target_blob_saves).unwrap();

    // Generate genuine Bcrypt user hashes (`$2b$04$...`)
    let admin_plain = "RetroAdmin#2026";
    let player_plain = "Hadouken!99";
    let admin_bcrypt = hash_password_bcrypt_cost(admin_plain.to_string(), 4)
        .await
        .unwrap();
    let player_bcrypt = hash_password_bcrypt_cost(player_plain.to_string(), 4)
        .await
        .unwrap();
    assert!(admin_bcrypt.starts_with("$2b$"));

    // Create real CAS files on disk in `legacy/library-assets`
    let js_bytes = b"console.log('fbneo legacy core');\n".to_vec();
    let wasm_bytes = b"\x00asm\x01\x00\x00\x00fbneo-wasm-payload".to_vec();
    let bios_member_bytes = b"neogeo-bios-sp-s2.sp1-bytes".to_vec();

    let (js_path, js_sha, js_size) = write_legacy_cas_file(&legacy_assets_dir, &js_bytes);
    let (wasm_path, wasm_sha, wasm_size) = write_legacy_cas_file(&legacy_assets_dir, &wasm_bytes);
    let (bios_path, bios_sha, bios_size) =
        write_legacy_cas_file(&legacy_assets_dir, &bios_member_bytes);

    let bios_manifest_json = canonicalize_library_json(&json!({
        "schemaVersion": 1,
        "kind": "core-bios-manifest-v1",
        "members": [{
            "fileName": "neogeo.zip",
            "sha256": bios_sha,
            "fileSize": bios_size,
            "filePath": bios_path,
        }]
    }));
    let (bios_manifest_path, bios_manifest_sha, bios_manifest_size) =
        write_legacy_cas_file(&legacy_assets_dir, bios_manifest_json.as_bytes());

    let (parent_zip, _) = build_deterministic_zip(&[
        ("232-p1.p1".into(), b"kof97-main-program-rom".to_vec()),
        ("232-c1.c1".into(), b"kof97-shared-sprite-rom".to_vec()),
    ])
    .unwrap();
    let (clone_zip, _) =
        build_deterministic_zip(&[("232-p1sp.p1".into(), b"kof97pls-clone-patch-rom".to_vec())])
            .unwrap();

    let png_cover = make_sample_png_bytes(40, 120, 220);
    let webp_cover = transcode_thumbnail_to_webp(&png_cover).unwrap();

    let (parent_rom_path, parent_rom_sha, parent_rom_size) =
        write_legacy_cas_file(&legacy_assets_dir, &parent_zip);
    let (clone_rom_path, clone_rom_sha, clone_rom_size) =
        write_legacy_cas_file(&legacy_assets_dir, &clone_zip);
    let (thumb_path, thumb_sha, thumb_size) =
        write_legacy_cas_file(&legacy_assets_dir, &webp_cover);

    let fp_core = compute_core_artifact_fingerprint(&CoreArtifactIdentity {
        core_name: "fbneo".into(),
        display_version: "v1.0.0.03".into(),
        source_commit: "2f41022".into(),
        js_sha256: js_sha.clone(),
        wasm_sha256: wasm_sha.clone(),
        dat_sha256: None,
        bios_manifest_sha256: Some(bios_manifest_sha.clone()),
    })
    .unwrap();

    let fp_parent_build = sha256_hex(b"build-kof97-parent");
    let fp_split_build = sha256_hex(b"build-kof97pls-split");
    let content_sha_parent = sha256_hex(b"content-kof97");
    let content_sha_split = sha256_hex(b"content-kof97pls");
    let batch_manifest_sha = sha256_hex(b"w165-legacy-batch-manifest");
    let cold_source_sha = sha256_hex(b"w165-legacy-cold-source");

    // Write legacy save state files on disk: SRAM (`slot -1`), slot 1 + companion `.png`
    let player_save_dir = legacy_saves_dir.join("2").join(&fp_parent_build);
    fs::create_dir_all(&player_save_dir).unwrap();
    let sram_bytes = b"NEOGEO-BACKUP-SRAM-DATA-64B".to_vec();
    let slot1_bytes = b"FBNEO-SAVESTATE-SLOT-1-BINARY-PAYLOAD".to_vec();
    let slot1_png_bytes = make_sample_png_bytes(200, 80, 50);

    fs::write(player_save_dir.join("sram.sav"), &sram_bytes).unwrap();
    fs::write(player_save_dir.join("slot-1.state"), &slot1_bytes).unwrap();
    fs::write(player_save_dir.join("slot-1.png"), &slot1_png_bytes).unwrap();

    // Populate contracted legacy SQLite DB
    {
        let conn = Connection::open(&sqlite_path).unwrap();
        conn.execute_batch(CONTRACTED_LEGACY_SQLITE_DDL).unwrap();
        let ts = 1_730_000_000_i64;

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

        conn.execute(
            "INSERT INTO users (id, username, password_hash, role, status, created_at, updated_at)
             VALUES (1, 'admin', ?1, 'admin', 1, ?3, ?3),
                    (2, 'player1', ?2, 'user', 1, ?3, ?3)",
            rusqlite::params![admin_bcrypt, player_bcrypt, ts],
        )
        .unwrap();

        conn.execute(
            "INSERT INTO sessions (id, user_id, token, ip, user_agent, expires_at, last_activity_at, created_at)
             VALUES (10, 2, 'tok_legacy_player1', '10.0.0.8', 'PixelArcadeTest/1.0', ?1, ?2, ?2)",
            [ts + 86400, ts],
        )
        .unwrap();

        let assets_to_insert = [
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
                "bios",
                &bios_path,
                "application/octet-stream",
                bios_size,
                &bios_sha,
            ),
            (
                4,
                "bios_manifest",
                &bios_manifest_path,
                "application/json",
                bios_manifest_size,
                &bios_manifest_sha,
            ),
            (
                5,
                "rom",
                &parent_rom_path,
                "application/zip",
                parent_rom_size,
                &parent_rom_sha,
            ),
            (
                6,
                "rom",
                &clone_rom_path,
                "application/zip",
                clone_rom_size,
                &clone_rom_sha,
            ),
            (
                7,
                "thumbnail",
                &thumb_path,
                "image/webp",
                thumb_size,
                &thumb_sha,
            ),
        ];
        for (id, kind, path, mime, size, sha) in assets_to_insert {
            conn.execute(
                "INSERT INTO assets (id, kind, file_path, mime_type, file_size, sha256, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                rusqlite::params![id, kind, path, mime, size, sha, ts],
            )
            .unwrap();
        }

        let core_provenance = canonicalize_library_json(&json!({
            "schemaVersion": 1,
            "kind": "builtin-core-seed-v1",
            "coreName": "fbneo",
            "bios": {
                "manifestAssetId": 4,
                "manifestSha256": bios_manifest_sha,
                "members": [{
                    "fileName": "neogeo.zip",
                    "assetId": 3,
                    "sha256": bios_sha,
                    "fileSize": bios_size,
                    "filePath": bios_path,
                }]
            }
        }));

        conn.execute(
            "INSERT INTO core_artifacts
             (id, core_name, display_version, source_commit, js_asset_id, js_sha256,
              wasm_asset_id, wasm_sha256, bios_asset_id, bios_manifest_sha256,
              artifact_fingerprint, provenance_json, is_enabled, created_at)
             VALUES (12, 'fbneo', 'v1.0.0.03', '2f41022', 1, ?1, 2, ?2, 4, ?3, ?4, ?5, 1, ?6)",
            rusqlite::params![
                js_sha,
                wasm_sha,
                bios_manifest_sha,
                fp_core,
                core_provenance,
                ts
            ],
        )
        .unwrap();

        conn.execute(
            "INSERT INTO import_batches
             (id, owner_user_id, cold_source_sha256, manifest_sha256, planned_count, actual_count, total_bytes, status, created_at, updated_at, published_at)
             VALUES ('w165-legacy', 1, ?1, ?2, 2, 2, ?3, 'published', ?4, ?4, ?4)",
            rusqlite::params![
                cold_source_sha,
                batch_manifest_sha,
                parent_rom_size + clone_rom_size + thumb_size,
                ts
            ],
        )
        .unwrap();

        // Deliberately give split clone ROM (id=5) a LOWER ID than its parent ROM (id=20)
        // AND circular active_build_id + active_thumbnail_ref_id!
        conn.execute(
            "INSERT INTO roms
             (id, user_id, title, platform, file_name, file_path, file_size, is_public, parent_rom_id,
              set_name_normalized, variant_kind, dat_parent_set_name, family_root_set_name, version_label,
              active_build_id, active_thumbnail_ref_id, status, created_at, updated_at)
             VALUES
             (5,  1, 'The King of Fighters 97 Plus', 'arcade', 'kof97pls.zip', ?1, ?2, 1, 20,   'kof97pls', 'bootleg',  'kof97', 'kof97', 'Bootleg', 100, 51, 1, ?5, ?5),
             (20, 1, 'The King of Fighters 97',      'arcade', 'kof97.zip',    ?3, ?4, 1, NULL, 'kof97',    'official', NULL,    'kof97', 'NGM-232', 200, 50, 1, ?5, ?5)",
            rusqlite::params![clone_rom_path, clone_rom_size, parent_rom_path, parent_rom_size, ts],
        )
        .unwrap();

        // Deliberately give split child build (id=100) a LOWER ID than its standalone parent build (id=200)!
        conn.execute(
            "INSERT INTO rom_builds
             (id, rom_id, core_artifact_id, archive_asset_id, archive_sha256, content_manifest_sha256,
              build_fingerprint, static_status, static_failure_details_json, archive_layout, runtime_parent_build_id, created_at)
             VALUES
             (100, 5,  12, 6, ?1, ?2, ?3, 'complete', '{\"candidateId\":\"fbneo:kof97pls\",\"hardwareFamily\":\"neogeo\"}', 'split',      200,  ?7),
             (200, 20, 12, 5, ?4, ?5, ?6, 'complete', '{\"candidateId\":\"fbneo:kof97\",\"hardwareFamily\":\"neogeo\"}',    'standalone', NULL, ?7)",
            rusqlite::params![
                clone_rom_sha,
                content_sha_split,
                fp_split_build,
                parent_rom_sha,
                content_sha_parent,
                fp_parent_build,
                ts
            ],
        )
        .unwrap();

        conn.execute(
            "INSERT INTO rom_asset_refs
             (id, rom_id, asset_id, match_kind, source_set_name, source_file_sha256, import_batch_id, created_at)
             VALUES
             (50, 20, 7, 'exact',  'kof97', ?1, 'w165-legacy', ?2),
             (51, 5,  7, 'parent', 'kof97', ?1, 'w165-legacy', ?2)",
            rusqlite::params![thumb_sha, ts],
        )
        .unwrap();

        conn.execute(
            "INSERT INTO favorites (user_id, rom_id, created_at) VALUES (2, 20, ?1)",
            [ts],
        )
        .unwrap();

        conn.execute(
            "INSERT INTO rooms
             (id, code, host_user_id, rom_id, rom_build_id, name, is_public, allow_play, status, created_at, updated_at)
             VALUES (9, 'KOF97A', 2, 20, 200, 'NeoGeo Lobby', 1, 1, 1, ?1, ?1)",
            [ts],
        )
        .unwrap();

        // Include a soft-deleted duplicate on (user_id=2, rom_build_id=200, slot=1) + live row + unlinked deleted slot 2!
        conn.execute(
            "INSERT INTO save_states
             (id, user_id, rom_id, rom_build_id, build_fingerprint, core_artifact_fingerprint,
              content_manifest_sha256, slot, file_path, file_size, status, updated_at)
             VALUES
             (1, 2, 20, 200, ?1, ?2, ?3, -1, '/legacy/saves/2/sram.sav',     ?4, 1, ?6),
             (2, 2, 20, 200, ?1, ?2, ?3,  1, '/legacy/saves/2/old-s1.state', 10, 0, ?6 - 100),
             (3, 2, 20, 200, ?1, ?2, ?3,  1, '/legacy/saves/2/slot-1.state', ?5, 1, ?6),
             (4, 2, 20, 200, ?1, ?2, ?3,  2, '/legacy/saves/2/slot-2.state', 99, 0, ?6 - 50)",
            rusqlite::params![
                fp_parent_build,
                fp_core,
                content_sha_parent,
                sram_bytes.len() as i64,
                slot1_bytes.len() as i64,
                ts
            ],
        )
        .unwrap();

        conn.execute(
            "INSERT INTO build_validation_runs
             (id, rom_build_id, browser_sha256, harness_version, core_artifact_fingerprint, bios_manifest_sha256,
              result, acceptance, accepted_at, accepted_by, policy_version, created_at)
             VALUES (15, 200, ?1, 'v1.0', ?2, ?3, 'passed', 'accepted', ?4, 1, 'policy-v1', ?4)",
            rusqlite::params![sha256_hex(b"chromium"), fp_core, bios_manifest_sha, ts],
        )
        .unwrap();

        conn.execute(
            "INSERT INTO batch_build_refs (import_batch_id, rom_build_id, created_at)
             VALUES ('w165-legacy', 200, ?1), ('w165-legacy', 100, ?1)",
            [ts],
        )
        .unwrap();

        conn.execute(
            "INSERT INTO build_source_members
             (import_batch_id, rom_build_id, source_archive_path, member_name, member_role, member_order, member_size, crc32, sha256, created_at)
             VALUES ('w165-legacy', 200, 'roms/kof97.zip', '232-p1.p1', 'primary', 0, 22, 'abcd1234', ?1, ?2)",
            rusqlite::params![sha256_hex(b"kof97-main-program-rom"), ts],
        )
        .unwrap();

        conn.execute(
            "INSERT INTO import_operations
             (id, import_batch_id, sequence, operation_kind, entity_type, entity_key, after_json, created_at)
             VALUES (21, 'w165-legacy', 1, 'create', 'rom', '20', '{\"id\":20,\"set\":\"kof97\"}', ?1)",
            [ts],
        )
        .unwrap();
    }

    let blob_store = LocalFsBlobStore::with_saves_dir(&target_blob_assets, &target_blob_saves);

    // 1. Dry-run first: must verify all files & PostgreSQL deferred constraints and roll back cleanly
    let dry_report = migrate_legacy(
        db.pool(),
        &blob_store,
        &MigrateLegacyOptions {
            sqlite_path: sqlite_path.clone(),
            assets_root: legacy_assets_dir.clone(),
            saves_root: legacy_saves_dir.clone(),
            dry_run: true,
            allow_non_empty: false,
        },
    )
    .await
    .expect("dry-run migrate_legacy must succeed");
    assert!(dry_report.ok && dry_report.dry_run);
    assert_eq!(dry_report.total_blob_bytes_transferred, 0);
    let user_count_after_dry: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM users")
        .fetch_one(db.pool())
        .await
        .unwrap();
    assert_eq!(user_count_after_dry, 0);
    assert!(!blob_store.key_exists(&parent_rom_path).await.unwrap());

    // 2. Real migration
    let report = migrate_legacy(
        db.pool(),
        &blob_store,
        &MigrateLegacyOptions {
            sqlite_path,
            assets_root: legacy_assets_dir,
            saves_root: legacy_saves_dir,
            dry_run: false,
            allow_non_empty: false,
        },
    )
    .await
    .expect("live migrate_legacy must succeed");

    assert!(report.ok && !report.dry_run);
    assert_eq!(report.tables.users, 2);
    assert_eq!(report.tables.assets, 7);
    assert_eq!(report.tables.core_artifacts, 1);
    assert_eq!(report.tables.roms, 2);
    assert_eq!(report.tables.rom_builds, 2);
    assert_eq!(report.tables.rom_asset_refs, 2);
    assert_eq!(report.tables.favorites, 1);
    assert_eq!(report.tables.rooms, 1);
    assert_eq!(report.tables.save_states, 3);
    assert_eq!(report.tables.deduplicated_save_states_dropped, 1);
    assert_eq!(report.asset_blobs_transferred, 7);
    assert_eq!(report.save_blobs_transferred, 2);
    assert_eq!(report.save_companion_pngs_transferred, 1);
    assert_eq!(report.sequences_reset.len(), 11);

    // 3. Verify circular ROM -> build & thumbnail FKs and split clone hierarchy in PostgreSQL 17
    let parent_pointers: (Option<i64>, Option<i64>, Option<i64>) = sqlx::query_as(
        "SELECT parent_rom_id, active_build_id, active_thumbnail_ref_id FROM roms WHERE id = 20",
    )
    .fetch_one(db.pool())
    .await
    .unwrap();
    assert_eq!(parent_pointers, (None, Some(200), Some(50)));

    let clone_pointers: (Option<i64>, Option<i64>, Option<i64>) = sqlx::query_as(
        "SELECT parent_rom_id, active_build_id, active_thumbnail_ref_id FROM roms WHERE id = 5",
    )
    .fetch_one(db.pool())
    .await
    .unwrap();
    assert_eq!(clone_pointers, (Some(20), Some(100), Some(51)));

    let split_parent_build_id: Option<i64> =
        sqlx::query_scalar("SELECT runtime_parent_build_id FROM rom_builds WHERE id = 100")
            .fetch_one(db.pool())
            .await
            .unwrap();
    assert_eq!(split_parent_build_id, Some(200));

    // Verify BIOS member assetId inside JSONB `core_artifacts.provenance_json` is counted by `count_asset_references`
    let bios_member_refs = count_asset_references(db.pool(), 3).await.unwrap();
    assert_eq!(bios_member_refs, 1);

    // 4. Verify Bcrypt user authentication via `pa_storage::verify_password`
    let migrated_admin_hash: String =
        sqlx::query_scalar("SELECT password_hash FROM users WHERE id = 1")
            .fetch_one(db.pool())
            .await
            .unwrap();
    let outcome = verify_password(admin_plain.to_string(), migrated_admin_hash.clone())
        .await
        .unwrap();
    assert!(outcome.valid, "Bcrypt password must verify out-of-the-box");
    assert!(
        outcome.needs_rehash,
        "Bcrypt verification must flag needs_rehash = true for Argon2id upgrade"
    );
    let bad_outcome = verify_password("wrong-password".to_string(), migrated_admin_hash)
        .await
        .unwrap();
    assert!(!bad_outcome.valid);

    // 5. Verify all 11 BIGSERIAL sequences were reset properly (no PK collision on new INSERTs!)
    let next_user_id: i64 = sqlx::query_scalar(
        "INSERT INTO users (username, password_hash, role, status)
         VALUES ('post_migration_user', 'argon2_placeholder', 'user', 1)
         RETURNING id",
    )
    .fetch_one(db.pool())
    .await
    .expect("INSERT INTO users after migration must not collide with migrated PKs");
    assert_eq!(next_user_id, 3);

    let next_room_id: i64 = sqlx::query_scalar(
        "INSERT INTO rooms (code, host_user_id, rom_id, rom_build_id, name)
         VALUES ('NEW234', 1, 20, 200, 'Post Migration Room')
         RETURNING id",
    )
    .fetch_one(db.pool())
    .await
    .expect("INSERT INTO rooms after migration must advance past MAX(id)=9");
    assert_eq!(next_room_id, 10);

    // 6. Verify BlobStore CAS and keyed save/PNG contents byte-for-byte
    assert_eq!(
        blob_store
            .get_keyed_bytes(&parent_rom_path)
            .await
            .unwrap()
            .unwrap()
            .as_ref(),
        parent_zip.as_slice()
    );
    assert_eq!(
        blob_store
            .get_keyed_bytes(&thumb_path)
            .await
            .unwrap()
            .unwrap()
            .as_ref(),
        webp_cover.as_slice()
    );

    let sram_key = format!("saves/2/{fp_parent_build}/sram.sav");
    let slot1_key = format!("saves/2/{fp_parent_build}/slot-1.state");
    let slot1_png_key = format!("saves/2/{fp_parent_build}/slot-1.png");

    let db_slot1_paths: (String, Option<String>) = sqlx::query_as(
        "SELECT file_path, thumbnail_path FROM save_states WHERE user_id = 2 AND rom_build_id = 200 AND slot = 1",
    )
    .fetch_one(db.pool())
    .await
    .unwrap();
    assert_eq!(db_slot1_paths.0, slot1_key);
    assert_eq!(db_slot1_paths.1.as_deref(), Some(slot1_png_key.as_str()));

    assert_eq!(
        blob_store
            .get_keyed_bytes(&sram_key)
            .await
            .unwrap()
            .unwrap()
            .as_ref(),
        sram_bytes.as_slice()
    );
    assert_eq!(
        blob_store
            .get_keyed_bytes(&slot1_key)
            .await
            .unwrap()
            .unwrap()
            .as_ref(),
        slot1_bytes.as_slice()
    );
    assert_eq!(
        blob_store
            .get_keyed_bytes(&slot1_png_key)
            .await
            .unwrap()
            .unwrap()
            .as_ref(),
        slot1_png_bytes.as_slice()
    );

    db.cleanup().await;
}

struct DeterministicBatchFixture {
    _tmp: TempDir,
    batch_dir: PathBuf,
    contracts_dir: PathBuf,
    repo_root: PathBuf,
    batch_id: String,
    expected_cas_keys: Vec<String>,
}

fn build_deterministic_multi_rom_batch_fixture(batch_id: &str) -> DeterministicBatchFixture {
    let tmp = TempDir::new().unwrap();
    let batch_dir = tmp.path().join("batch");
    let contracts_dir = tmp.path().join("contracts");
    let repo_root = tmp.path().join("repo");

    fs::create_dir_all(batch_dir.join("archives/fbalpha2012_cps2_028")).unwrap();
    fs::create_dir_all(&contracts_dir).unwrap();
    fs::create_dir_all(repo_root.join("data/cores")).unwrap();

    // Write core JS (with CRLF to exercise `lf-normalized-text` hashMode!) and WASM in `repo_root`
    let js_lf = b"export function bootCps2() {\n  return 'ready';\n}\n";
    let js_crlf = b"export function bootCps2() {\r\n  return 'ready';\r\n}\r\n";
    let wasm_raw = b"\x00asm\x01\x00\x00\x00cps2-deterministic-core-wasm";

    fs::write(repo_root.join("data/cores/fbalpha2012_cps2.js"), js_crlf).unwrap();
    fs::write(repo_root.join("data/cores/fbalpha2012_cps2.wasm"), wasm_raw).unwrap();

    let js_sha = sha256_hex(js_lf);
    let wasm_sha = sha256_hex(wasm_raw);
    let dat_sha = sha256_hex(b"fbalpha2012_cps2_dat_v1");
    let commit = "d618e992f33bc79d040f01e3b1589a05566725d9";

    let core_fp = compute_core_artifact_fingerprint(&CoreArtifactIdentity {
        core_name: "fbalpha2012_cps2".into(),
        display_version: "v0.2.97.28".into(),
        source_commit: commit.into(),
        js_sha256: js_sha.clone(),
        wasm_sha256: wasm_sha.clone(),
        dat_sha256: Some(dat_sha.clone()),
        bios_manifest_sha256: None,
    })
    .unwrap();

    let core_entry = json!({
        "id": "fbalpha2012_cps2_028",
        "coreName": "fbalpha2012_cps2",
        "runtimeVersion": "v0.2.97.28",
        "contractEnabled": true,
        "artifactFingerprint": core_fp,
        "artifacts": {
            "js": {
                "path": "data/cores/fbalpha2012_cps2.js",
                "sha256": js_sha,
                "hashMode": "lf-normalized-text"
            },
            "wasm": {
                "path": "data/cores/fbalpha2012_cps2.wasm",
                "sha256": wasm_sha,
                "hashMode": "raw"
            }
        },
        "source": { "commit": commit },
        "contract": { "kind": "dat", "name": "cps2.dat", "sha256": dat_sha }
    });

    // Build deterministic standalone parent (`1944`) and split child (`1944j`)
    let shared_gfx = b"cps2-1944-shared-graphics-bank".to_vec();
    let parent_prg = b"cps2-1944-usa-program-bank".to_vec();
    let clone_prg = b"cps2-1944j-japan-program-bank".to_vec();

    let (parent_zip, parent_members) = build_deterministic_zip(&[
        ("nff.13m".into(), shared_gfx.clone()),
        ("nffu.03".into(), parent_prg.clone()),
    ])
    .unwrap();
    let (clone_zip, clone_members) =
        build_deterministic_zip(&[("nffj.03".into(), clone_prg.clone())]).unwrap();

    let parent_zip_sha = sha256_hex(&parent_zip);
    let clone_zip_sha = sha256_hex(&clone_zip);

    fs::write(
        batch_dir.join("archives/fbalpha2012_cps2_028/1944.zip"),
        &parent_zip,
    )
    .unwrap();
    fs::write(
        batch_dir.join("archives/fbalpha2012_cps2_028/1944j.zip"),
        &clone_zip,
    )
    .unwrap();

    // Build real lossless WebP thumbnail
    let source_png = make_sample_png_bytes(16, 180, 96);
    let source_png_sha = sha256_hex(&source_png);
    let webp_bytes = transcode_thumbnail_to_webp(&source_png).unwrap();
    let webp_sha = sha256_hex(&webp_bytes);
    let thumb_rel_path = format!("thumbnails/sha256/{}/{}.webp", &webp_sha[..2], webp_sha);
    let thumb_full_path = batch_dir
        .join("thumbnails/sha256")
        .join(&webp_sha[..2])
        .join(format!("{webp_sha}.webp"));
    fs::create_dir_all(thumb_full_path.parent().unwrap()).unwrap();
    fs::write(&thumb_full_path, &webp_bytes).unwrap();

    let shared_crc = format!("{:08x}", crc32fast::hash(&shared_gfx));
    let parent_crc = format!("{:08x}", crc32fast::hash(&parent_prg));
    let clone_crc = format!("{:08x}", crc32fast::hash(&clone_prg));

    let fp_p = sha256_hex(b"contract-fp-1944");
    let raw_p = sha256_hex(b"raw-contract-1944");
    let fp_c = sha256_hex(b"contract-fp-1944j");
    let raw_c = sha256_hex(b"raw-contract-1944j");

    let candidates_json = json!({
        "schemaVersion": 1,
        "rows": [
            {
                "id": "fbalpha2012:1944",
                "coreArtifactId": "fbalpha2012_cps2_028",
                "setName": "1944",
                "title": "1944: The Loop Master (USA 000620)",
                "platform": "CPS2",
                "relationKind": "parent",
                "datParentSetName": null,
                "archiveLayout": "standalone",
                "runtimeParentSetName": null,
                "runtimeContractFingerprint": fp_p,
                "rawContentContractSha256": raw_p,
                "members": [
                    ["nff.13m", shared_gfx.len(), shared_crc],
                    ["nffu.03", parent_prg.len(), parent_crc]
                ],
                "thumbnail": {
                    "matchKind": "direct-or-alias",
                    "sourceSetName": "1944",
                    "evidence": "exact screenshot"
                }
            },
            {
                "id": "fbalpha2012:1944j",
                "coreArtifactId": "fbalpha2012_cps2_028",
                "setName": "1944j",
                "title": "1944: The Loop Master (Japan 000620)",
                "platform": "CPS2",
                "relationKind": "clone",
                "datParentSetName": "1944",
                "archiveLayout": "split",
                "runtimeParentSetName": "1944",
                "runtimeContractFingerprint": fp_c,
                "rawContentContractSha256": raw_c,
                "members": [
                    ["nff.13m", shared_gfx.len(), shared_crc],
                    ["nffj.03", clone_prg.len(), clone_crc]
                ],
                "thumbnail": {
                    "matchKind": "parent",
                    "sourceSetName": "1944",
                    "evidence": "inherited parent screenshot"
                }
            }
        ]
    });

    let contract_docs = [
        (
            "alias-folds.json",
            json!({ "schemaVersion": 1, "rows": [] }),
        ),
        ("candidates.json", candidates_json),
        (
            "cores.json",
            json!({ "schemaVersion": 1, "cores": [core_entry.clone()] }),
        ),
        ("sources.json", json!({ "schemaVersion": 1, "inputs": [] })),
    ];

    let mut sums_lines = Vec::new();
    let mut contract_hashes = BTreeMap::new();
    for (name, doc) in &contract_docs {
        let bytes = format!("{}\n", serde_json::to_string_pretty(doc).unwrap()).into_bytes();
        let digest = sha256_hex(&bytes);
        fs::write(contracts_dir.join(name), &bytes).unwrap();
        sums_lines.push(format!("{digest}  {name}"));
        contract_hashes.insert(*name, digest);
    }
    let sums_bytes = format!("{}\n", sums_lines.join("\n")).into_bytes();
    let sums_sha = sha256_hex(&sums_bytes);
    fs::write(contracts_dir.join("SHA256SUMS.txt"), &sums_bytes).unwrap();

    let thumb_source_obj = json!({
        "basename": "1944",
        "sourcePath": "thumbs/1944.png",
        "sourceFileSha256": source_png_sha,
        "sourceFileSize": source_png.len(),
        "assetPath": thumb_rel_path,
        "sha256": webp_sha,
        "fileSize": webp_bytes.len()
    });

    let mut manifest_body = json!({
        "schemaVersion": 1,
        "kind": "w165-import-batch-v1",
        "batchId": batch_id,
        "coldSource": {
            "sha256": sha256_hex(b"cold-7z-archive"),
            "fileSize": 1048576
        },
        "contracts": {
            "sha256sumsSha256": sums_sha,
            "alias-foldsSha256": contract_hashes["alias-folds.json"],
            "candidatesSha256": contract_hashes["candidates.json"],
            "coresSha256": contract_hashes["cores.json"],
            "sourcesSha256": contract_hashes["sources.json"]
        },
        "cores": [core_entry],
        "candidateResolutions": [
            {
                "candidateId": "fbalpha2012:1944",
                "runtimeContractFingerprint": fp_p,
                "rawContentContractSha256": raw_p,
                "state": "ready",
                "reasons": []
            },
            {
                "candidateId": "fbalpha2012:1944j",
                "runtimeContractFingerprint": fp_c,
                "rawContentContractSha256": raw_c,
                "state": "unverified",
                "reasons": []
            }
        ],
        "archives": [
            {
                "candidateId": "fbalpha2012:1944",
                "coreArtifactId": "fbalpha2012_cps2_028",
                "setName": "1944",
                "title": "1944: The Loop Master (USA 000620)",
                "platform": "cps2",
                "relationKind": "parent",
                "datParentSetName": null,
                "familyRootSetName": "1944",
                "archiveLayout": "standalone",
                "archivePath": "archives/fbalpha2012_cps2_028/1944.zip",
                "archiveSha256": parent_zip_sha,
                "archiveSize": parent_zip.len(),
                "mounts": [
                    {
                        "role": "primary",
                        "candidateId": "fbalpha2012:1944",
                        "path": "archives/fbalpha2012_cps2_028/1944.zip"
                    }
                ],
                "members": parent_members.iter().map(|m| json!({
                    "name": m.name,
                    "size": m.size,
                    "crc32": m.crc32,
                    "sha256": m.sha256,
                    "sourcePath": format!("roms/1944.zip!{}", m.name)
                })).collect::<Vec<_>>()
            },
            {
                "candidateId": "fbalpha2012:1944j",
                "coreArtifactId": "fbalpha2012_cps2_028",
                "setName": "1944j",
                "title": "1944: The Loop Master (Japan 000620)",
                "platform": "cps2",
                "relationKind": "clone",
                "datParentSetName": "1944",
                "familyRootSetName": "1944",
                "archiveLayout": "split",
                "archivePath": "archives/fbalpha2012_cps2_028/1944j.zip",
                "archiveSha256": clone_zip_sha,
                "archiveSize": clone_zip.len(),
                "mounts": [
                    {
                        "role": "parent",
                        "candidateId": "fbalpha2012:1944",
                        "path": "archives/fbalpha2012_cps2_028/1944.zip"
                    },
                    {
                        "role": "primary",
                        "candidateId": "fbalpha2012:1944j",
                        "path": "archives/fbalpha2012_cps2_028/1944j.zip"
                    }
                ],
                "members": clone_members.iter().map(|m| json!({
                    "name": m.name,
                    "size": m.size,
                    "crc32": m.crc32,
                    "sha256": m.sha256,
                    "sourcePath": format!("roms/1944j.zip!{}", m.name)
                })).collect::<Vec<_>>()
            }
        ],
        "thumbnails": [
            {
                "candidateId": "fbalpha2012:1944",
                "sourceSetName": "1944",
                "matchKind": "exact",
                "sourcePath": "thumbs/1944.png",
                "sourceFileSha256": source_png_sha,
                "sourceFileSize": source_png.len(),
                "assetPath": thumb_rel_path,
                "sha256": webp_sha,
                "fileSize": webp_bytes.len()
            },
            {
                "candidateId": "fbalpha2012:1944j",
                "sourceSetName": "1944",
                "matchKind": "parent",
                "sourcePath": "thumbs/1944.png",
                "sourceFileSha256": source_png_sha,
                "sourceFileSize": source_png.len(),
                "assetPath": thumb_rel_path,
                "sha256": webp_sha,
                "fileSize": webp_bytes.len()
            }
        ],
        "thumbnailSources": [thumb_source_obj],
        "summary": {
            "candidateRows": 2,
            "runtimeCoreScopedContracts": 2,
            "globalRawPayloadIdentities": 2,
            "generatedArchiveCount": 2
        }
    });

    let manifest_sha = hash_canonical_library_json(&manifest_body);
    manifest_body
        .as_object_mut()
        .unwrap()
        .insert("manifestSha256".into(), Value::String(manifest_sha));

    fs::write(
        batch_dir.join("manifest.json"),
        format!("{}\n", canonicalize_library_json(&manifest_body)),
    )
    .unwrap();

    let expected_cas_keys = vec![
        cas_key_for_sha256(&js_sha).unwrap(),
        cas_key_for_sha256(&wasm_sha).unwrap(),
        cas_key_for_sha256(&parent_zip_sha).unwrap(),
        cas_key_for_sha256(&clone_zip_sha).unwrap(),
        cas_key_for_sha256(&webp_sha).unwrap(),
    ];

    DeterministicBatchFixture {
        _tmp: tmp,
        batch_dir,
        contracts_dir,
        repo_root,
        batch_id: batch_id.to_string(),
        expected_cas_keys,
    }
}

#[tokio::test]
async fn end_to_end_import_batch_idempotency_and_rollback_batch() {
    let db = EphemeralPgDb::create().await;
    run_migrations(db.pool()).await.unwrap();
    ensure_initial_admin(db.pool(), "admin", "AdminSecret!2026")
        .await
        .unwrap();
    let owner_user_id: i64 = sqlx::query_scalar("SELECT id FROM users WHERE username = 'admin'")
        .fetch_one(db.pool())
        .await
        .unwrap();

    let blob_tmp = TempDir::new().unwrap();
    let blob_store = LocalFsBlobStore::new(blob_tmp.path().join("cas"));

    let fixture = build_deterministic_multi_rom_batch_fixture("w165-cps2-1944");

    // 1. Verify batch (multi-core ZIP verification + WebP verification + contract ledger binding)
    let verify_report = verify_batch(&fixture.batch_dir, Some(&fixture.contracts_dir))
        .expect("verify_batch must succeed");
    assert!(verify_report.ok);
    assert_eq!(verify_report.verified_archives, 2);
    assert_eq!(verify_report.verified_thumbnails, 1);
    assert!(verify_report.contracts_verified);

    // 2. Dry-run import-batch: zero DB rows & zero blobs written
    let dry_import = import_batch(
        db.pool(),
        &blob_store,
        &ImportBatchOptions {
            batch_dir: fixture.batch_dir.clone(),
            owner_user_id,
            contracts_dir: Some(fixture.contracts_dir.clone()),
            repo_root: Some(fixture.repo_root.clone()),
            publish: false,
            dry_run: true,
        },
    )
    .await
    .expect("dry-run import_batch must succeed");
    assert_eq!(dry_import.dry_run, Some(true));
    assert_eq!(dry_import.writes, 0);
    assert_eq!(dry_import.planned_assets, Some(5));
    assert_eq!(dry_import.planned_candidates, Some(2));
    for key in &fixture.expected_cas_keys {
        assert!(!blob_store.key_exists(key).await.unwrap());
    }

    // 3. Live import-batch (`committed_private`)
    let commit_report = import_batch(
        db.pool(),
        &blob_store,
        &ImportBatchOptions {
            batch_dir: fixture.batch_dir.clone(),
            owner_user_id,
            contracts_dir: Some(fixture.contracts_dir.clone()),
            repo_root: Some(fixture.repo_root.clone()),
            publish: false,
            dry_run: false,
        },
    )
    .await
    .expect("live import_batch must succeed");

    assert_eq!(commit_report.kind, "w165-import-commit-evidence-v1");
    assert_eq!(commit_report.status, "committed_private");
    assert!(!commit_report.noop);
    assert_eq!(commit_report.imported_candidates, Some(2));
    assert!(commit_report.writes > 0);

    // Verify all 5 deduplicated blobs (2 ROM ZIPs + 1 WebP thumbnail + 1 core JS + 1 core WASM) exist in BlobStore
    for key in &fixture.expected_cas_keys {
        assert!(
            blob_store.key_exists(key).await.unwrap(),
            "expected CAS blob {key} in BlobStore"
        );
    }

    // Verify PostgreSQL rows: normalized platform ("cps2" -> "arcade"), preserved hardwareFamily ("cps2"),
    // standalone parent -> split child hierarchy, active build & thumbnail pointers!
    type ImportedRomSummaryRow = (
        i64,
        String,
        String,
        Option<i64>,
        Option<i64>,
        Option<i64>,
        bool,
    );
    let rom_rows: Vec<ImportedRomSummaryRow> =
        sqlx::query_as(
            "SELECT id, set_name_normalized, platform, parent_rom_id, active_build_id, active_thumbnail_ref_id, is_public
             FROM roms ORDER BY id ASC",
        )
        .fetch_all(db.pool())
        .await
        .unwrap();
    assert_eq!(rom_rows.len(), 2);
    assert_eq!(rom_rows[0].1, "1944");
    assert_eq!(rom_rows[0].2, "arcade");
    assert_eq!(rom_rows[0].3, None);
    assert!(rom_rows[0].4.is_some() && rom_rows[0].5.is_some());
    assert!(!rom_rows[0].6);

    assert_eq!(rom_rows[1].1, "1944j");
    assert_eq!(rom_rows[1].2, "arcade");
    assert_eq!(rom_rows[1].3, Some(rom_rows[0].0));
    assert!(rom_rows[1].4.is_some() && rom_rows[1].5.is_some());

    let build_details: Vec<(String, Option<i64>, sqlx::types::Json<Value>)> = sqlx::query_as(
        "SELECT archive_layout, runtime_parent_build_id, static_failure_details_json
         FROM rom_builds ORDER BY id ASC",
    )
    .fetch_all(db.pool())
    .await
    .unwrap();
    assert_eq!(build_details.len(), 2);
    assert_eq!(build_details[0].0, "standalone");
    assert_eq!(build_details[0].1, None);
    assert_eq!(
        build_details[0]
            .2
            .0
            .get("hardwareFamily")
            .and_then(Value::as_str),
        Some("cps2")
    );
    assert_eq!(build_details[1].0, "split");
    assert_eq!(build_details[1].1, rom_rows[0].4);

    // 4. Re-run `import_batch` -> idempotent `noop: true, writes: 0`
    let idempotent_report = import_batch(
        db.pool(),
        &blob_store,
        &ImportBatchOptions {
            batch_dir: fixture.batch_dir.clone(),
            owner_user_id,
            contracts_dir: Some(fixture.contracts_dir.clone()),
            repo_root: Some(fixture.repo_root.clone()),
            publish: false,
            dry_run: false,
        },
    )
    .await
    .expect("idempotent re-run of import_batch must succeed");
    assert!(idempotent_report.noop);
    assert_eq!(idempotent_report.writes, 0);
    assert_eq!(idempotent_report.status, "committed_private");

    // 5. Dry-run `rollback_batch` -> leaves DB & blobs intact
    let dry_rollback = rollback_batch(
        db.pool(),
        &blob_store,
        &RollbackBatchOptions {
            batch_id: fixture.batch_id.clone(),
            dry_run: true,
        },
    )
    .await
    .expect("dry-run rollback_batch must succeed");
    assert_eq!(dry_rollback.dry_run, Some(true));
    assert_eq!(dry_rollback.writes, 0);
    let rom_count_after_dry_rb: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM roms")
        .fetch_one(db.pool())
        .await
        .unwrap();
    assert_eq!(rom_count_after_dry_rb, 2);

    // 6. Live `rollback_batch` -> reverses operations in `sequence DESC`, deletes unreferenced rows & blobs
    let rb_report = rollback_batch(
        db.pool(),
        &blob_store,
        &RollbackBatchOptions {
            batch_id: fixture.batch_id.clone(),
            dry_run: false,
        },
    )
    .await
    .expect("live rollback_batch must succeed");
    assert_eq!(rb_report.kind, "w165-import-rollback-evidence-v1");
    assert_eq!(rb_report.status, "rolled_back");
    assert!(!rb_report.noop);
    assert_eq!(rb_report.deleted_blobs, 0);
    assert_eq!(rb_report.unreferenced_blobs, 5);
    assert!(rb_report.preserved.is_empty());

    for table in [
        "roms",
        "rom_builds",
        "rom_asset_refs",
        "batch_build_refs",
        "build_source_members",
        "core_artifacts",
        "assets",
    ] {
        let count: i64 = sqlx::query_scalar(&format!("SELECT COUNT(*) FROM {table}"))
            .fetch_one(db.pool())
            .await
            .unwrap();
        assert_eq!(count, 0, "expected {table} to be empty after rollback");
    }

    let batch_status: String =
        sqlx::query_scalar("SELECT status FROM import_batches WHERE id = $1")
            .bind(&fixture.batch_id)
            .fetch_one(db.pool())
            .await
            .unwrap();
    assert_eq!(batch_status, "rolled_back");

    // 按统一约定：回滚仅解除数据库引用，不直接删除 CAS 文件（留给 pa_storage::gc 宽限期后回收）
    for key in &fixture.expected_cas_keys {
        assert!(
            blob_store.key_exists(key).await.unwrap(),
            "expected CAS blob {key} to remain on disk until gc runs"
        );
    }

    // 7. Re-run `rollback_batch` -> idempotent `noop: true, writes: 0`
    let rb_noop = rollback_batch(
        db.pool(),
        &blob_store,
        &RollbackBatchOptions {
            batch_id: fixture.batch_id.clone(),
            dry_run: false,
        },
    )
    .await
    .expect("second rollback_batch must be idempotent no-op");
    assert!(rb_noop.noop);
    assert_eq!(rb_noop.writes, 0);
    assert_eq!(rb_noop.status, "rolled_back");

    db.cleanup().await;
}

#[tokio::test]
async fn cli_binary_publish_flow_and_fail_closed_published_rollback() {
    let db = EphemeralPgDb::create().await;
    run_migrations(db.pool()).await.unwrap();
    ensure_initial_admin(db.pool(), "admin", "AdminSecret!2026")
        .await
        .unwrap();
    let owner_user_id: i64 = sqlx::query_scalar("SELECT id FROM users WHERE username = 'admin'")
        .fetch_one(db.pool())
        .await
        .unwrap();

    let blob_tmp = TempDir::new().unwrap();
    let asset_root = blob_tmp.path().join("cli-library-assets");
    fs::create_dir_all(&asset_root).unwrap();

    let fixture = build_deterministic_multi_rom_batch_fixture("w165-cli-published");
    let bin = env!("CARGO_BIN_EXE_pixel-arcade-cli");

    // 1. Invoke `pixel-arcade-cli verify-batch`
    let verify_out = Command::new(bin)
        .args([
            "verify-batch",
            "--batch-dir",
            fixture.batch_dir.to_str().unwrap(),
            "--contracts-dir",
            fixture.contracts_dir.to_str().unwrap(),
        ])
        .output()
        .expect("spawn pixel-arcade-cli verify-batch");
    assert!(
        verify_out.status.success(),
        "verify-batch stderr: {}",
        String::from_utf8_lossy(&verify_out.stderr)
    );
    let parsed_verify: VerifyBatchReport =
        serde_json::from_slice(&verify_out.stdout).expect("parse verify-batch stdout JSON");
    assert!(parsed_verify.ok && parsed_verify.verified_archives == 2);

    // 2. Invoke `pixel-arcade-cli import-batch --publish`
    let import_out = Command::new(bin)
        .env("STORAGE_BACKEND", "local")
        .env("LIBRARY_ASSET_ROOT", &asset_root)
        .args([
            "import-batch",
            "--batch-dir",
            fixture.batch_dir.to_str().unwrap(),
            "--owner-user-id",
            &owner_user_id.to_string(),
            "--contracts-dir",
            fixture.contracts_dir.to_str().unwrap(),
            "--repo-root",
            fixture.repo_root.to_str().unwrap(),
            "--database-url",
            &db.database_url,
            "--publish",
        ])
        .output()
        .expect("spawn pixel-arcade-cli import-batch --publish");
    assert!(
        import_out.status.success(),
        "import-batch stderr: {}",
        String::from_utf8_lossy(&import_out.stderr)
    );
    let parsed_import: ImportBatchReport =
        serde_json::from_slice(&import_out.stdout).expect("parse import-batch stdout JSON");
    assert_eq!(parsed_import.status, "published");
    assert!(!parsed_import.noop);

    // Confirm ROMs are public and accepted 'passed' validation runs were inserted
    let public_roms: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM roms WHERE is_public = TRUE AND status = 1")
            .fetch_one(db.pool())
            .await
            .unwrap();
    assert_eq!(public_roms, 2);

    let accepted_runs: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM build_validation_runs WHERE result = 'passed' AND acceptance = 'accepted'",
    )
    .fetch_one(db.pool())
    .await
    .unwrap();
    assert_eq!(accepted_runs, 2);

    // 3. Invoke `pixel-arcade-cli rollback-batch` on `published` batch -> MUST refuse fail-closed!
    let rb_out = Command::new(bin)
        .env("STORAGE_BACKEND", "local")
        .env("LIBRARY_ASSET_ROOT", &asset_root)
        .args([
            "rollback-batch",
            "--batch-id",
            &fixture.batch_id,
            "--database-url",
            &db.database_url,
        ])
        .output()
        .expect("spawn pixel-arcade-cli rollback-batch");
    assert!(
        !rb_out.status.success(),
        "rollback-batch on a published batch must fail closed"
    );
    let stderr = String::from_utf8_lossy(&rb_out.stderr);
    assert!(
        stderr.contains("published"),
        "expected published refusal message, got: {stderr}"
    );

    // Verify public ROMs were NOT removed
    let remaining_roms: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM roms")
        .fetch_one(db.pool())
        .await
        .unwrap();
    assert_eq!(remaining_roms, 2);

    db.cleanup().await;
}

#[tokio::test]
async fn rollback_batch_preserves_shared_assets_and_cores_referenced_elsewhere() {
    let db = EphemeralPgDb::create().await;
    run_migrations(db.pool()).await.unwrap();
    ensure_initial_admin(db.pool(), "admin", "AdminSecret!2026")
        .await
        .unwrap();
    let owner_user_id: i64 = sqlx::query_scalar("SELECT id FROM users WHERE username = 'admin'")
        .fetch_one(db.pool())
        .await
        .unwrap();

    let blob_tmp = TempDir::new().unwrap();
    let blob_store = LocalFsBlobStore::new(blob_tmp.path().join("cas"));

    // Import Batch A (`w165-batch-a`) which creates core `fbalpha2012_cps2` + 2 ROMs + 1 WebP thumbnail
    let fixture_a = build_deterministic_multi_rom_batch_fixture("w165-batch-a");
    let report_a = import_batch(
        db.pool(),
        &blob_store,
        &ImportBatchOptions {
            batch_dir: fixture_a.batch_dir.clone(),
            owner_user_id,
            contracts_dir: Some(fixture_a.contracts_dir.clone()),
            repo_root: Some(fixture_a.repo_root.clone()),
            publish: false,
            dry_run: false,
        },
    )
    .await
    .unwrap();
    assert_eq!(report_a.status, "committed_private");

    // Simulate an external manual ROM + rom_build referencing the same `core_artifact` and thumbnail `asset`
    let core_id: i64 = sqlx::query_scalar("SELECT id FROM core_artifacts LIMIT 1")
        .fetch_one(db.pool())
        .await
        .unwrap();
    let thumb_asset_id: i64 =
        sqlx::query_scalar("SELECT id FROM assets WHERE kind = 'thumbnail' LIMIT 1")
            .fetch_one(db.pool())
            .await
            .unwrap();
    let thumb_file_path: String = sqlx::query_scalar("SELECT file_path FROM assets WHERE id = $1")
        .bind(thumb_asset_id)
        .fetch_one(db.pool())
        .await
        .unwrap();

    let manual_rom_id: i64 = sqlx::query_scalar(
        "INSERT INTO roms (user_id, title, platform, file_name, file_path, file_size, is_public, set_name_normalized, status)
         VALUES ($1, 'External Manual ROM', 'arcade', 'manual.zip', $2, 100, FALSE, 'manual_ext', 1)
         RETURNING id",
    )
    .bind(owner_user_id)
    .bind(&thumb_file_path)
    .fetch_one(db.pool())
    .await
    .unwrap();

    sqlx::query(
        "INSERT INTO rom_builds (rom_id, core_artifact_id, archive_asset_id, archive_sha256, content_manifest_sha256, build_fingerprint, static_status, archive_layout)
         VALUES ($1, $2, $3, $4, $5, $6, 'complete', 'standalone')",
    )
    .bind(manual_rom_id)
    .bind(core_id)
    .bind(thumb_asset_id)
    .bind(sha256_hex(b"dummy-ext-sha"))
    .bind(sha256_hex(b"dummy-ext-content"))
    .bind(sha256_hex(b"dummy-ext-fp"))
    .execute(db.pool())
    .await
    .unwrap();

    // Roll back Batch A: must delete the 2 batch ROMs & their 2 ROM ZIP blobs, while preserving
    // `core_artifact` + `core_js` + `core_wasm` + shared `thumbnail` asset (`count_asset_references > 0`)!
    let rb = rollback_batch(
        db.pool(),
        &blob_store,
        &RollbackBatchOptions {
            batch_id: fixture_a.batch_id.clone(),
            dry_run: false,
        },
    )
    .await
    .expect("rollback with shared core/asset references must succeed");

    assert_eq!(rb.status, "rolled_back");
    assert_eq!(
        rb.deleted_blobs, 0,
        "rollback must not delete CAS blobs directly (gc owns deletion)"
    );
    assert_eq!(
        rb.unreferenced_blobs, 2,
        "only the 2 unreferenced ROM ZIP assets should be unreferenced from DB"
    );
    assert_eq!(
        rb.preserved.len(),
        4,
        "core_artifact + core_js + core_wasm + shared thumbnail asset must be preserved"
    );
    assert!(blob_store.key_exists(&thumb_file_path).await.unwrap());

    let remaining_roms: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM roms")
        .fetch_one(db.pool())
        .await
        .unwrap();
    assert_eq!(remaining_roms, 1, "only external manual ROM should remain");

    db.cleanup().await;
}

fn make_sample_bmp_bytes(r: u8, g: u8, b: u8) -> Vec<u8> {
    // Construct a genuine 24-bit uncompressed Windows BMP (8x6, BGR rows, 4-byte aligned stride = 24)
    let width: u32 = 8;
    let height: u32 = 6;
    let row_stride: u32 = 24;
    let pixel_bytes = (row_stride * height) as usize;
    let file_size = 54 + pixel_bytes as u32;
    let mut bmp = Vec::with_capacity(file_size as usize);
    bmp.extend_from_slice(b"BM");
    bmp.extend_from_slice(&file_size.to_le_bytes());
    bmp.extend_from_slice(&0u32.to_le_bytes());
    bmp.extend_from_slice(&54u32.to_le_bytes()); // pixel data offset
    bmp.extend_from_slice(&40u32.to_le_bytes()); // BITMAPINFOHEADER
    bmp.extend_from_slice(&(width as i32).to_le_bytes());
    bmp.extend_from_slice(&(height as i32).to_le_bytes());
    bmp.extend_from_slice(&1u16.to_le_bytes()); // planes
    bmp.extend_from_slice(&24u16.to_le_bytes()); // 24 bpp
    bmp.extend_from_slice(&0u32.to_le_bytes()); // BI_RGB
    bmp.extend_from_slice(&(pixel_bytes as u32).to_le_bytes());
    bmp.extend_from_slice(&2835u32.to_le_bytes());
    bmp.extend_from_slice(&2835u32.to_le_bytes());
    bmp.extend_from_slice(&0u32.to_le_bytes());
    bmp.extend_from_slice(&0u32.to_le_bytes());
    for y in 0..height {
        for x in 0..width {
            bmp.push(b);
            bmp.push(g.wrapping_add(y as u8));
            bmp.push(r.wrapping_add(x as u8));
        }
    }
    bmp
}

fn make_valid_kawaks_rle_srm() -> Vec<u8> {
    // 65,536 bytes total: 1040 * 63 (= 65,520) + 16 (= 65,536)
    let mut payload = Vec::with_capacity(2082);
    for _ in 0..1040 {
        payload.push(0xff); // repeat 63
        payload.push(0x42);
    }
    payload.push(0xc0 + 16);
    payload.push(0x99);
    let mut out = Vec::with_capacity(4 + payload.len());
    out.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    out.extend_from_slice(&payload);
    out
}

#[tokio::test]
async fn end_to_end_prepare_batch_verify_import_and_rollback_pipeline() {
    let db = EphemeralPgDb::create().await;
    run_migrations(db.pool()).await.unwrap();
    ensure_initial_admin(db.pool(), "admin", "AdminSecret!2026")
        .await
        .unwrap();
    let owner_user_id: i64 = sqlx::query_scalar("SELECT id FROM users WHERE username = 'admin'")
        .fetch_one(db.pool())
        .await
        .unwrap();

    let tmp = TempDir::new().unwrap();
    let source_root = tmp.path().join("extracted-source");
    let cold_source = tmp.path().join("w165-cold-source.7z");
    let contracts_dir = tmp.path().join("contracts");
    let repo_root = tmp.path().join("repo");
    let output_dir = tmp.path().join("prepared-batch");
    let blob_root = tmp.path().join("cas-blobs");

    fs::create_dir_all(source_root.join("roms")).unwrap();
    fs::create_dir_all(source_root.join("sshots")).unwrap();
    fs::create_dir_all(source_root.join("eeprom")).unwrap();
    fs::create_dir_all(source_root.join("saves")).unwrap();
    fs::create_dir_all(&contracts_dir).unwrap();
    fs::create_dir_all(repo_root.join("data/cores")).unwrap();
    fs::write(&cold_source, b"7z-cold-source-archive-fixture-payload").unwrap();

    // Write core JS & WASM in `repo_root` for `fbneo` and `mame2003_plus`
    let fbneo_js = b"export function bootFbneo() { return 1; }\n";
    let fbneo_wasm = b"\x00asm\x01\x00\x00\x00fbneo-core-wasm";
    let mame_js = b"export function bootMame2003() { return 1; }\n";
    let mame_wasm = b"\x00asm\x01\x00\x00\x00mame2003-core-wasm";

    fs::write(repo_root.join("data/cores/fbneo.js"), fbneo_js).unwrap();
    fs::write(repo_root.join("data/cores/fbneo.wasm"), fbneo_wasm).unwrap();
    fs::write(repo_root.join("data/cores/mame2003_plus.js"), mame_js).unwrap();
    fs::write(repo_root.join("data/cores/mame2003_plus.wasm"), mame_wasm).unwrap();

    let fbneo_fp = compute_core_artifact_fingerprint(&CoreArtifactIdentity {
        core_name: "fbneo".into(),
        display_version: "v1.0.0.03".into(),
        source_commit: "2f41022".into(),
        js_sha256: sha256_hex(fbneo_js),
        wasm_sha256: sha256_hex(fbneo_wasm),
        dat_sha256: None,
        bios_manifest_sha256: None,
    })
    .unwrap();

    let mame_fp = compute_core_artifact_fingerprint(&CoreArtifactIdentity {
        core_name: "mame2003_plus".into(),
        display_version: "v0.78-plus".into(),
        source_commit: "a1b2c3d".into(),
        js_sha256: sha256_hex(mame_js),
        wasm_sha256: sha256_hex(mame_wasm),
        dat_sha256: None,
        bios_manifest_sha256: None,
    })
    .unwrap();

    // Populate source ROM ZIPs (unsplit source ZIPs containing shared parent members),
    // BMP screenshot (`sshots/1944.bmp`), raw 128B EEPROM (`eeprom/dino.epm`), and Kawaks RLE SRAM (`saves/1944.srm`).
    let shared_gfx = b"1944-shared-tile-graphics-rom".to_vec();
    let parent_prg = b"1944-usa-main-program-rom".to_vec();
    let clone_prg = b"1944j-japan-main-program-rom".to_vec();

    let (src_parent_zip, _) = build_deterministic_zip(&[
        ("nff.13m".into(), shared_gfx.clone()),
        ("nffu.03".into(), parent_prg.clone()),
    ])
    .unwrap();
    // Source clone ZIP contains BOTH the shared parent member AND the clone patch member;
    // `prepare-batch` must subtract `nff.13m` when packaging the split child archive!
    let (src_clone_zip, _) = build_deterministic_zip(&[
        ("nff.13m".into(), shared_gfx.clone()),
        ("nffj.03".into(), clone_prg.clone()),
    ])
    .unwrap();

    fs::write(source_root.join("roms/1944.zip"), &src_parent_zip).unwrap();
    fs::write(source_root.join("roms/1944j.zip"), &src_clone_zip).unwrap();
    fs::write(
        source_root.join("sshots/1944.bmp"),
        make_sample_bmp_bytes(32, 144, 220),
    )
    .unwrap();
    fs::write(source_root.join("eeprom/dino.epm"), vec![0xa5u8; 128]).unwrap();
    fs::write(
        source_root.join("saves/1944.srm"),
        make_valid_kawaks_rle_srm(),
    )
    .unwrap();

    let shared_crc = format!("{:08x}", crc32fast::hash(&shared_gfx));
    let parent_crc = format!("{:08x}", crc32fast::hash(&parent_prg));
    let clone_crc = format!("{:08x}", crc32fast::hash(&clone_prg));

    let cores_json = json!({
        "schemaVersion": 1,
        "cores": [
            {
                "id": "fbneo_10003",
                "coreName": "fbneo",
                "runtimeVersion": "v1.0.0.03",
                "contractEnabled": true,
                "artifactFingerprint": fbneo_fp,
                "artifacts": {
                    "js": { "path": "data/cores/fbneo.js", "sha256": sha256_hex(fbneo_js), "hashMode": "raw" },
                    "wasm": { "path": "data/cores/fbneo.wasm", "sha256": sha256_hex(fbneo_wasm), "hashMode": "raw" }
                },
                "source": { "commit": "2f41022" }
            },
            {
                "id": "mame2003_plus_078",
                "coreName": "mame2003_plus",
                "runtimeVersion": "v0.78-plus",
                "contractEnabled": true,
                "artifactFingerprint": mame_fp,
                "artifacts": {
                    "js": { "path": "data/cores/mame2003_plus.js", "sha256": sha256_hex(mame_js), "hashMode": "raw" },
                    "wasm": { "path": "data/cores/mame2003_plus.wasm", "sha256": sha256_hex(mame_wasm), "hashMode": "raw" }
                },
                "source": { "commit": "a1b2c3d" }
            }
        ]
    });

    let candidates_json = json!({
        "schemaVersion": 1,
        "rows": [
            {
                "id": "fbneo:1944",
                "coreArtifactId": "fbneo_10003",
                "setName": "1944",
                "title": "1944: The Loop Master (USA 000620)",
                "platform": "CPS2",
                "relationKind": "parent",
                "datParentSetName": null,
                "archiveLayout": "standalone",
                "runtimeParentSetName": null,
                "runtimeContractFingerprint": sha256_hex(b"rt-fp-1944"),
                "rawContentContractSha256": sha256_hex(b"raw-sha-1944"),
                "members": [
                    ["nff.13m", shared_gfx.len(), shared_crc],
                    ["nffu.03", parent_prg.len(), parent_crc]
                ],
                "thumbnail": { "matchKind": "direct-or-alias", "sourceSetName": "1944" }
            },
            {
                "id": "fbneo:1944j",
                "coreArtifactId": "fbneo_10003",
                "setName": "1944j",
                "title": "1944: The Loop Master (Japan 000620)",
                "platform": "CPS2",
                "relationKind": "clone",
                "datParentSetName": "1944",
                "archiveLayout": "split",
                "runtimeParentSetName": "1944",
                "runtimeContractFingerprint": sha256_hex(b"rt-fp-1944j"),
                "rawContentContractSha256": sha256_hex(b"raw-sha-1944j"),
                "members": [
                    ["nff.13m", shared_gfx.len(), shared_crc],
                    ["nffj.03", clone_prg.len(), clone_crc]
                ],
                "thumbnail": { "matchKind": "parent", "sourceSetName": "1944" }
            }
        ]
    });

    let contract_docs = [
        (
            "alias-folds.json",
            json!({ "schemaVersion": 1, "rows": [] }),
        ),
        ("candidates.json", candidates_json),
        ("cores.json", cores_json),
        ("sources.json", json!({ "schemaVersion": 1, "inputs": [] })),
    ];
    let mut sums_lines = Vec::new();
    for (name, doc) in &contract_docs {
        let bytes = format!("{}\n", serde_json::to_string_pretty(doc).unwrap()).into_bytes();
        let digest = sha256_hex(&bytes);
        fs::write(contracts_dir.join(name), &bytes).unwrap();
        sums_lines.push(format!("{digest}  {name}"));
    }
    fs::write(
        contracts_dir.join("SHA256SUMS.txt"),
        format!("{}\n", sums_lines.join("\n")),
    )
    .unwrap();

    // 1. Dry-run `prepare_batch`: builds & hashes manifest in memory without creating `output_dir`
    let (_dry_manifest, dry_prep) = prepare_batch(&PrepareBatchOptions {
        source_root: source_root.clone(),
        cold_source: cold_source.clone(),
        contracts_dir: contracts_dir.clone(),
        output_dir: output_dir.clone(),
        batch_id: Some("w165-prepared-e2e".into()),
        dry_run: true,
    })
    .expect("dry-run prepare_batch must succeed");
    assert!(dry_prep.ok && dry_prep.dry_run && !dry_prep.created);
    assert_eq!(dry_prep.generated_archives, 2);
    assert_eq!(dry_prep.thumbnail_sources, 1);
    assert_eq!(dry_prep.blocked, 0);
    assert_eq!(dry_prep.unverified, 2);
    assert!(!output_dir.exists());

    // 2. Live `pixel-arcade-cli prepare-batch` via compiled CLI binary
    let bin = env!("CARGO_BIN_EXE_pixel-arcade-cli");
    let prep_out = Command::new(bin)
        .args([
            "prepare-batch",
            "--source-root",
            source_root.to_str().unwrap(),
            "--cold-source",
            cold_source.to_str().unwrap(),
            "--contracts-dir",
            contracts_dir.to_str().unwrap(),
            "--output-dir",
            output_dir.to_str().unwrap(),
            "--batch-id",
            "w165-prepared-e2e",
        ])
        .output()
        .expect("spawn pixel-arcade-cli prepare-batch");
    assert!(
        prep_out.status.success(),
        "prepare-batch stderr: {}",
        String::from_utf8_lossy(&prep_out.stderr)
    );
    let live_prep: PrepareBatchReport =
        serde_json::from_slice(&prep_out.stdout).expect("parse prepare-batch stdout JSON");
    assert!(live_prep.ok && live_prep.created && !live_prep.noop);
    assert_eq!(live_prep.manifest_sha256, dry_prep.manifest_sha256);

    // 3. Re-run `prepare_batch` on identical `output_dir` -> idempotent `noop: true`
    let (prepared_manifest, noop_prep) = prepare_batch(&PrepareBatchOptions {
        source_root: source_root.clone(),
        cold_source: cold_source.clone(),
        contracts_dir: contracts_dir.clone(),
        output_dir: output_dir.clone(),
        batch_id: Some("w165-prepared-e2e".into()),
        dry_run: false,
    })
    .expect("idempotent prepare_batch must succeed");
    assert!(noop_prep.ok && noop_prep.noop && !noop_prep.created);

    // Verify split child archive subtracted `nff.13m` and only contains `nffj.03`
    let split_archive = prepared_manifest
        .archives
        .iter()
        .find(|a| a.candidate_id == "fbneo:1944j")
        .unwrap();
    assert_eq!(split_archive.members.len(), 1);
    assert_eq!(split_archive.members[0].name, "nffj.03");

    // Verify archival NVRAM evidence decoded in memory (128B `.epm` + 65,536B `.srm`) with ZERO `.fs`/`.nv` files on disk
    assert_eq!(prepared_manifest.save_sample_evidence.len(), 2);
    assert!(
        prepared_manifest
            .save_sample_evidence
            .iter()
            .all(|s| s.archival_only && !s.runtime_write_allowed && s.mapping_state == "exact")
    );
    assert!(output_dir.join("report.md").is_file());

    // Fail-closed check: adding an unexpected file inside `output_dir` MUST make `prepare_batch` error!
    let stray_file = output_dir.join("stray.txt");
    fs::write(&stray_file, b"tamper").unwrap();
    assert!(
        prepare_batch(&PrepareBatchOptions {
            source_root: source_root.clone(),
            cold_source: cold_source.clone(),
            contracts_dir: contracts_dir.clone(),
            output_dir: output_dir.clone(),
            batch_id: Some("w165-prepared-e2e".into()),
            dry_run: false,
        })
        .is_err(),
        "prepare_batch must fail closed when output_dir contains unexpected files"
    );
    fs::remove_file(&stray_file).unwrap();

    // 4. Feed `output_dir` directly into `verify_batch` -> `import_batch` -> `rollback_batch`!
    let verify_rep = verify_batch(&output_dir, Some(&contracts_dir)).unwrap();
    assert!(verify_rep.ok);
    assert_eq!(verify_rep.verified_archives, 2);
    assert_eq!(verify_rep.verified_thumbnails, 1);

    let blob_store = LocalFsBlobStore::new(&blob_root);
    let import_rep = import_batch(
        db.pool(),
        &blob_store,
        &ImportBatchOptions {
            batch_dir: output_dir.clone(),
            owner_user_id,
            contracts_dir: Some(contracts_dir.clone()),
            repo_root: Some(repo_root.clone()),
            publish: false,
            dry_run: false,
        },
    )
    .await
    .expect("import_batch on prepare-batch output must succeed");
    assert_eq!(import_rep.status, "committed_private");
    assert_eq!(import_rep.imported_candidates, Some(2));

    let rb_rep = rollback_batch(
        db.pool(),
        &blob_store,
        &RollbackBatchOptions {
            batch_id: "w165-prepared-e2e".into(),
            dry_run: false,
        },
    )
    .await
    .expect("rollback_batch on prepare-batch output must succeed");
    assert_eq!(rb_rep.status, "rolled_back");
    // 2 ROM ZIPs + 1 WebP thumbnail + 2 cores * (JS + WASM) = 7 CAS assets unreferenced in DB (retained for gc)
    assert_eq!(rb_rep.deleted_blobs, 0);
    assert_eq!(rb_rep.unreferenced_blobs, 7);

    db.cleanup().await;
}

#[tokio::test]
async fn migrate_legacy_over_bootstrap_seed_with_empty_sequences_and_historical_saves() {
    let db = EphemeralPgDb::create().await;
    run_migrations(db.pool()).await.unwrap();

    // Simulate a freshly booted `pa-server` container that ran `ensure_initial_admin` and seeded a builtin core
    ensure_initial_admin(db.pool(), "bootstrap_admin", "BootstrapPass!123")
        .await
        .unwrap();
    let boot_js_sha = sha256_hex(b"bootstrap-core-js");
    let boot_wasm_sha = sha256_hex(b"bootstrap-core-wasm");
    let boot_js_id: i64 = sqlx::query_scalar(
        "INSERT INTO assets (kind, storage_backend, file_path, mime_type, file_size, sha256)
         VALUES ('core_js', 'local', $1, 'text/javascript', 17, $2) RETURNING id",
    )
    .bind(cas_key_for_sha256(&boot_js_sha).unwrap())
    .bind(&boot_js_sha)
    .fetch_one(db.pool())
    .await
    .unwrap();
    let boot_wasm_id: i64 = sqlx::query_scalar(
        "INSERT INTO assets (kind, storage_backend, file_path, mime_type, file_size, sha256)
         VALUES ('core_wasm', 'local', $1, 'application/wasm', 19, $2) RETURNING id",
    )
    .bind(cas_key_for_sha256(&boot_wasm_sha).unwrap())
    .bind(&boot_wasm_sha)
    .fetch_one(db.pool())
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO core_artifacts (core_name, display_version, js_asset_id, js_sha256, wasm_asset_id, wasm_sha256, artifact_fingerprint, is_enabled)
         VALUES ('fceumm', 'boot-v1', $1, $2, $3, $4, $5, TRUE)",
    )
    .bind(boot_js_id)
    .bind(&boot_js_sha)
    .bind(boot_wasm_id)
    .bind(&boot_wasm_sha)
    .bind(sha256_hex(b"bootstrap-core-fp"))
    .execute(db.pool())
    .await
    .unwrap();

    let tmp = TempDir::new().unwrap();
    let sqlite_path = tmp.path().join("legacy/app.db");
    let legacy_assets_dir = tmp.path().join("legacy/library-assets");
    let legacy_saves_dir = tmp.path().join("legacy/saves");
    let target_assets_dir = tmp.path().join("target/library-assets");
    let target_saves_dir = tmp.path().join("target/saves");

    fs::create_dir_all(sqlite_path.parent().unwrap()).unwrap();
    fs::create_dir_all(&legacy_assets_dir).unwrap();
    fs::create_dir_all(&legacy_saves_dir).unwrap();
    fs::create_dir_all(&target_assets_dir).unwrap();
    fs::create_dir_all(&target_saves_dir).unwrap();

    let admin_bcrypt = hash_password_bcrypt_cost("LegacyAdmin!2026".into(), 4)
        .await
        .unwrap();
    let uploader_bcrypt = hash_password_bcrypt_cost("Uploader!2026".into(), 4)
        .await
        .unwrap();

    let (js_path, js_sha, js_size) =
        write_legacy_cas_file(&legacy_assets_dir, b"legacy-nes-core-js");
    let (wasm_path, wasm_sha, wasm_size) = write_legacy_cas_file(
        &legacy_assets_dir,
        b"\x00asm\x01\x00\x00\x00legacy-nes-wasm",
    );
    let (manual_rom_path, manual_rom_sha, manual_rom_size) =
        write_legacy_cas_file(&legacy_assets_dir, b"NES\x1a-contra-manual-rom-bytes");
    let manual_thumb_png = make_sample_png_bytes(90, 40, 200);
    let (manual_thumb_path, manual_thumb_sha, manual_thumb_size) =
        write_legacy_cas_file(&legacy_assets_dir, &manual_thumb_png);
    let (deleted_rom_path, deleted_rom_sha, deleted_rom_size) = write_legacy_cas_file(
        &legacy_assets_dir,
        b"NES\x1a-deleted-rom-bytes-should-not-count",
    );

    let fp_core = sha256_hex(b"legacy-fceumm-core-fp");
    let fp_manual_build = sha256_hex(b"legacy-contra-manual-build-fp");
    let fp_deleted_build = sha256_hex(b"legacy-deleted-build-fp");
    let content_sha = sha256_hex(b"legacy-contra-content");

    // Historical pre-backfill save layout on disk: `<saves_dir>/2/25.s1.state` + `25.s1.png`!
    fs::create_dir_all(legacy_saves_dir.join("2")).unwrap();
    let hist_save_bytes = b"FCEUMM-HISTORICAL-PRE-BACKFILL-SLOT1-STATE".to_vec();
    let hist_png_bytes = make_sample_png_bytes(10, 200, 120);
    fs::write(legacy_saves_dir.join("2/25.s1.state"), &hist_save_bytes).unwrap();
    fs::write(legacy_saves_dir.join("2/25.s1.png"), &hist_png_bytes).unwrap();

    // Populate legacy SQLite leaving `sessions`, `rooms`, `build_validation_runs`, and `import_operations` EMPTY!
    {
        let conn = Connection::open(&sqlite_path).unwrap();
        conn.execute_batch(CONTRACTED_LEGACY_SQLITE_DDL).unwrap();
        let ts = 1_735_000_000_i64;

        conn.execute(
            "INSERT INTO library_migration_state (id, phase, updated_at) VALUES (1, 'contracted', ?1)",
            [ts],
        )
        .unwrap();

        conn.execute(
            "INSERT INTO users (id, username, password_hash, role, status, created_at, updated_at)
             VALUES (1, 'legacy_admin', ?1, 'admin', 1, ?3, ?3),
                    (2, 'retro_uploader', ?2, 'user', 1, ?3, ?3)",
            rusqlite::params![admin_bcrypt, uploader_bcrypt, ts],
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
                &manual_rom_path,
                "application/octet-stream",
                manual_rom_size,
                &manual_rom_sha,
            ),
            (
                4,
                "thumbnail",
                &manual_thumb_path,
                "image/png",
                manual_thumb_size,
                &manual_thumb_sha,
            ),
            (
                5,
                "rom",
                &deleted_rom_path,
                "application/octet-stream",
                deleted_rom_size,
                &deleted_rom_sha,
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
            "INSERT INTO core_artifacts
             (id, core_name, display_version, source_commit, js_asset_id, js_sha256, wasm_asset_id, wasm_sha256, artifact_fingerprint, is_enabled, created_at)
             VALUES (1, 'fceumm', 'v1.0', 'abc1234', 1, ?1, 2, ?2, ?3, 1, ?4)",
            rusqlite::params![js_sha, wasm_sha, fp_core, ts],
        )
        .unwrap();

        // Include mixed-case `dat_parent_set_name` / `family_root_set_name` + manual active_thumbnail_ref_id + soft-deleted ROM
        conn.execute(
            "INSERT INTO roms
             (id, user_id, title, platform, file_name, file_path, file_size, is_public, parent_rom_id,
              set_name_normalized, dat_parent_set_name, family_root_set_name, active_build_id, active_thumbnail_ref_id, status, created_at, updated_at)
             VALUES
             (25, 2, 'Contra Manual', 'nes', 'contra.nes', ?1, ?2, 0, NULL, 'CONTRA', NULL, 'CONTRA', 300, 102, 1, ?5, ?5),
             (30, 2, 'Deleted NES',   'nes', 'deleted.nes',?3, ?4, 0, NULL, 'deleted',NULL, 'deleted',400, NULL,0, ?5, ?5)",
            rusqlite::params![manual_rom_path, manual_rom_size, deleted_rom_path, deleted_rom_size, ts],
        )
        .unwrap();

        conn.execute(
            "INSERT INTO rom_builds
             (id, rom_id, core_artifact_id, archive_asset_id, archive_sha256, content_manifest_sha256, build_fingerprint, static_status, archive_layout, created_at)
             VALUES
             (300, 25, 1, 3, ?1, ?2, ?3, 'complete', 'standalone', ?6),
             (400, 30, 1, 5, ?4, ?2, ?5, 'complete', 'standalone', ?6)",
            rusqlite::params![manual_rom_sha, content_sha, fp_manual_build, deleted_rom_sha, fp_deleted_build, ts],
        )
        .unwrap();

        // Manual thumbnail ref (`import_batch_id IS NULL`)
        conn.execute(
            "INSERT INTO rom_asset_refs
             (id, rom_id, asset_id, match_kind, source_set_name, source_file_sha256, import_batch_id, created_at)
             VALUES (102, 25, 4, 'exact', 'contra', ?1, NULL, ?2)",
            rusqlite::params![manual_thumb_sha, ts],
        )
        .unwrap();

        conn.execute(
            "INSERT INTO save_states
             (id, user_id, rom_id, rom_build_id, build_fingerprint, core_artifact_fingerprint, content_manifest_sha256, slot, file_path, file_size, status, updated_at)
             VALUES (7, 2, 25, 300, ?1, ?2, ?3, 1, '/app/data/saves/2/25.s1.state', ?4, 1, ?5)",
            rusqlite::params![fp_manual_build, fp_core, content_sha, hist_save_bytes.len() as i64, ts],
        )
        .unwrap();
    }

    let blob_store = LocalFsBlobStore::with_saves_dir(&target_assets_dir, &target_saves_dir);

    // 1a. Without `--allow-non-empty`, migrating over a DB with bootstrap rows MUST fail closed!
    let refused = migrate_legacy(
        db.pool(),
        &blob_store,
        &MigrateLegacyOptions {
            sqlite_path: sqlite_path.clone(),
            assets_root: legacy_assets_dir.clone(),
            saves_root: legacy_saves_dir.clone(),
            dry_run: true,
            allow_non_empty: false,
        },
    )
    .await;
    assert!(
        refused.is_err(),
        "migrate_legacy without allow_non_empty must refuse non-empty DB"
    );

    // 1b. Dry-run WITH `allow_non_empty: true` MUST succeed and roll back leaving `bootstrap_admin` intact!
    let dry_rep = migrate_legacy(
        db.pool(),
        &blob_store,
        &MigrateLegacyOptions {
            sqlite_path: sqlite_path.clone(),
            assets_root: legacy_assets_dir.clone(),
            saves_root: legacy_saves_dir.clone(),
            dry_run: true,
            allow_non_empty: true,
        },
    )
    .await
    .expect("dry-run over bootstrap seed with allow_non_empty must succeed");
    assert!(dry_rep.ok && dry_rep.dry_run);
    let still_boot_admin: String = sqlx::query_scalar("SELECT username FROM users WHERE id = 1")
        .fetch_one(db.pool())
        .await
        .unwrap();
    assert_eq!(still_boot_admin, "bootstrap_admin");

    // 2. Live migration via `pixel-arcade-cli migrate-legacy --allow-non-empty`
    let bin = env!("CARGO_BIN_EXE_pixel-arcade-cli");
    let mig_out = Command::new(bin)
        .env("STORAGE_BACKEND", "local")
        .env("LIBRARY_ASSET_ROOT", &target_assets_dir)
        .env("SAVES_DIR", &target_saves_dir)
        .args([
            "migrate-legacy",
            "--sqlite",
            sqlite_path.to_str().unwrap(),
            "--assets",
            legacy_assets_dir.to_str().unwrap(),
            "--saves",
            legacy_saves_dir.to_str().unwrap(),
            "--database-url",
            &db.database_url,
            "--allow-non-empty",
        ])
        .output()
        .expect("spawn pixel-arcade-cli migrate-legacy");
    assert!(
        mig_out.status.success(),
        "migrate-legacy stderr: {}",
        String::from_utf8_lossy(&mig_out.stderr)
    );
    let mig_rep: MigrateLegacyReport =
        serde_json::from_slice(&mig_out.stdout).expect("parse migrate-legacy stdout JSON");
    assert!(mig_rep.ok && !mig_rep.dry_run);
    assert_eq!(mig_rep.sequences_reset.len(), BIGSERIAL_TABLES.len());
    assert_eq!(mig_rep.tables.sessions, 0);
    assert_eq!(mig_rep.tables.rooms, 0);
    assert_eq!(mig_rep.tables.build_validation_runs, 0);
    assert_eq!(mig_rep.tables.import_operations, 0);

    // 3. Verify `bootstrap_admin` (id=1) was preserved untouched, and `legacy_admin` was migrated without overwriting it!
    let preserved_boot_admin: String =
        sqlx::query_scalar("SELECT username FROM users WHERE id = 1")
            .fetch_one(db.pool())
            .await
            .unwrap();
    assert_eq!(preserved_boot_admin, "bootstrap_admin");
    let legacy_admin_exists: bool =
        sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM users WHERE username = 'legacy_admin')")
            .fetch_one(db.pool())
            .await
            .unwrap();
    assert!(legacy_admin_exists);

    // Verify migrated `users.used_bytes` for `retro_uploader` (manual ROM + manual thumbnail, excluding deleted ROM)
    let (admin_used, uploader_used): (i64, i64) = sqlx::query_as(
        "SELECT
            (SELECT used_bytes FROM users WHERE id = 1),
            (SELECT used_bytes FROM users WHERE id = 2)",
    )
    .fetch_one(db.pool())
    .await
    .unwrap();
    assert_eq!(admin_used, 0);
    assert_eq!(uploader_used, manual_rom_size + manual_thumb_size);

    // Verify normalized lowercase `set_name_normalized` and `family_root_set_name`
    let (set_norm, fam_norm): (String, Option<String>) =
        sqlx::query_as("SELECT set_name_normalized, family_root_set_name FROM roms WHERE id = 25")
            .fetch_one(db.pool())
            .await
            .unwrap();
    assert_eq!(set_norm, "contra");
    assert_eq!(fam_norm.as_deref(), Some("contra"));

    // Verify historical `<saves>/2/25.s1.state` + `.png` migrated to canonical `saves/2/<fp>/slot-1.{state,png}`
    let expected_save_key = format!("saves/2/{fp_manual_build}/slot-1.state");
    let expected_png_key = format!("saves/2/{fp_manual_build}/slot-1.png");
    assert_eq!(
        blob_store
            .get_keyed_bytes(&expected_save_key)
            .await
            .unwrap()
            .unwrap()
            .as_ref(),
        hist_save_bytes.as_slice()
    );
    assert_eq!(
        blob_store
            .get_keyed_bytes(&expected_png_key)
            .await
            .unwrap()
            .unwrap()
            .as_ref(),
        hist_png_bytes.as_slice()
    );

    // 4. Verify `setval` on EMPTY BIGSERIAL tables yields `id = 1` without error, and populated tables advance past MAX(id)!
    let first_session_id: i64 = sqlx::query_scalar(
        "INSERT INTO sessions (user_id, token, expires_at)
         VALUES (2, 'post_mig_session_tok', NOW() + INTERVAL '1 day')
         RETURNING id",
    )
    .fetch_one(db.pool())
    .await
    .expect("INSERT into previously empty sessions table must yield id = 1");
    assert_eq!(first_session_id, 1);

    let first_room_id: i64 = sqlx::query_scalar(
        "INSERT INTO rooms (code, host_user_id, rom_id, rom_build_id, name)
         VALUES ('CONTRA', 2, 25, 300, 'Contra Co-op')
         RETURNING id",
    )
    .fetch_one(db.pool())
    .await
    .expect("INSERT into previously empty rooms table must yield id = 1");
    assert_eq!(first_room_id, 1);

    let next_rom_id: i64 = sqlx::query_scalar(
        "INSERT INTO roms (user_id, title, platform, file_name, file_path, file_size, set_name_normalized)
         VALUES (2, 'New Upload', 'nes', 'new.nes', $1, 16, 'new_nes')
         RETURNING id",
    )
    .bind(&manual_rom_path)
    .fetch_one(db.pool())
    .await
    .expect("INSERT into populated roms table must advance past MAX(id)=30");
    assert_eq!(next_rom_id, 31);

    // 5. Re-running `migrate_legacy` on the now-populated database MUST fail closed!
    let second_attempt = migrate_legacy(
        db.pool(),
        &blob_store,
        &MigrateLegacyOptions {
            sqlite_path,
            assets_root: legacy_assets_dir,
            saves_root: legacy_saves_dir,
            dry_run: false,
            allow_non_empty: true,
        },
    )
    .await;
    assert!(
        second_attempt.is_err(),
        "second migrate_legacy against a populated database must fail closed"
    );

    db.cleanup().await;
}
