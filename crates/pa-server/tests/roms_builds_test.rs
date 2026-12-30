use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use axum::Router;
use axum::extract::DefaultBodyLimit;
use bytes::Bytes;
use futures_util::stream;
use http::{StatusCode, header};
use pa_core::canonical::sha256_hex;
use pa_server::auth::create_session;
use pa_server::config::ServerConfig;
use pa_server::state::{AppState, AuthenticatedUser};
use pa_storage::{
    BlobStore, LocalFsBlobStore, S3BlobStore, S3Config, connect_pool, hash_password,
    run_migrations, seed_builtin_cores,
};
use rand::RngCore;
use reqwest::multipart::{Form, Part};
use serde_json::{Value, json};
use sqlx::PgPool;
use tempfile::TempDir;
use url::Url;

const PNG_1X1_A_HEX: &str = "89504e470d0a1a0a0000000d49484452000000010000000108060000001f15c4890000000a49444154789c63000100000500010d0a2db40000000049454e44ae426082";

fn make_test_zip(entry_name: &str, data: &[u8]) -> Vec<u8> {
    use std::io::Write;
    let mut buf = std::io::Cursor::new(Vec::new());
    {
        let mut writer = zip::ZipWriter::new(&mut buf);
        let options = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Stored);
        writer.start_file(entry_name, options).unwrap();
        writer.write_all(data).unwrap();
        writer.finish().unwrap();
    }
    buf.into_inner()
}

fn make_test_png(width: u32, height: u32, seed: u8) -> Vec<u8> {
    let img = image::RgbaImage::from_fn(width, height, |x, y| {
        image::Rgba([
            (x as u8).wrapping_add(seed),
            (y as u8).wrapping_add(seed),
            seed,
            255,
        ])
    });
    let mut out = Vec::new();
    img.write_to(&mut std::io::Cursor::new(&mut out), image::ImageFormat::Png)
        .unwrap();
    out
}

fn make_test_webp(width: u32, height: u32, seed: u8) -> Vec<u8> {
    let img = image::RgbaImage::from_fn(width, height, |x, y| {
        image::Rgba([
            (x as u8).wrapping_add(seed),
            (y as u8).wrapping_add(seed),
            seed,
            255,
        ])
    });
    let mut out = Vec::new();
    img.write_to(
        &mut std::io::Cursor::new(&mut out),
        image::ImageFormat::WebP,
    )
    .unwrap();
    out
}

struct TestHarness {
    admin_pg_url: String,
    db_name: String,
    db_url: String,
    temp_dir: TempDir,
    state: AppState,
    base_url: String,
    client: reqwest::Client,
    server_handle: tokio::task::JoinHandle<()>,
}

impl TestHarness {
    async fn start_with_max_upload(max_upload_bytes: u64) -> Self {
        let admin_pg_url = std::env::var("TEST_DATABASE_URL")
            .unwrap_or_else(|_| "postgres://postgres@127.0.0.1:25432/postgres".to_string());

        let mut rnd = [0u8; 8];
        rand::thread_rng().fill_bytes(&mut rnd);
        let db_name = format!("pa_srv_b_{}", hex::encode(rnd));

        let admin_pool = connect_pool(&admin_pg_url, 2)
            .await
            .expect("connect to PostgreSQL 17 admin DB");
        sqlx::query(&format!("CREATE DATABASE {db_name}"))
            .execute(&admin_pool)
            .await
            .expect("create isolated pa_srv_b_* test DB");
        admin_pool.close().await;

        let mut parsed_url = Url::parse(&admin_pg_url).expect("valid postgres URL");
        parsed_url.set_path(&format!("/{db_name}"));
        let db_url = parsed_url.to_string();

        let pool = connect_pool(&db_url, 8)
            .await
            .expect("connect to isolated test DB");
        run_migrations(&pool).await.expect("run migrations");

        let temp_dir = TempDir::new().expect("create tempdir");
        let asset_root = temp_dir.path().join("library-assets");
        let saves_dir = temp_dir.path().join("saves");
        let cores_dir = temp_dir.path().join("cores");
        let bios_dir = temp_dir.path().join("bios");

        std::fs::create_dir_all(&cores_dir).unwrap();
        std::fs::create_dir_all(bios_dir.join("arcade")).unwrap();

        // Seed minimal builtin cores for nes (fceumm) and arcade (fbneo)
        std::fs::write(cores_dir.join("fceumm.js"), b"console.log('fceumm');\n").unwrap();
        std::fs::write(cores_dir.join("fceumm.wasm"), b"\0asm\x01\0\0\0fceumm").unwrap();
        std::fs::write(cores_dir.join("fbneo.js"), b"console.log('fbneo');\n").unwrap();
        std::fs::write(cores_dir.join("fbneo.wasm"), b"\0asm\x01\0\0\0fbneo").unwrap();
        std::fs::write(
            bios_dir.join("arcade").join("neogeo.zip"),
            b"NEOGEO_BIOS_DATA",
        )
        .unwrap();

        let local_store = LocalFsBlobStore::with_saves_dir(&asset_root, &saves_dir);
        seed_builtin_cores(&pool, &local_store, &cores_dir, &bios_dir)
            .await
            .expect("seed builtin cores");

        let cfg = ServerConfig {
            database_url: db_url.clone(),
            asset_root,
            saves_dir,
            cores_dir,
            bios_dir,
            max_upload_bytes,
            rate_limit_upload_per_min: 0, // disable rate limit unless explicitly tested
            ..Default::default()
        };

        let blob_store: Arc<dyn BlobStore> = Arc::new(local_store);
        let state = AppState::new(cfg, pool, blob_store);

        let body_limit = (max_upload_bytes as usize).saturating_add(4 * 1024 * 1024);
        let app = Router::new()
            .merge(pa_server::routes::roms_list::router())
            .merge(pa_server::routes::roms_builds::router())
            .layer(DefaultBodyLimit::max(body_limit))
            .with_state(state.clone());

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind ephemeral HTTP port");
        let addr = listener.local_addr().unwrap();
        let server_handle = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .expect("build reqwest client");

        Self {
            admin_pg_url,
            db_name,
            db_url,
            temp_dir,
            state,
            base_url: format!("http://{addr}"),
            client,
            server_handle,
        }
    }

    fn pool(&self) -> &PgPool {
        self.state.pool()
    }

    async fn create_user_with_cookie(
        &self,
        username: &str,
        role: &str,
        quota_bytes: Option<i64>,
    ) -> (i64, String) {
        let pw_hash = hash_password("secret123".to_string()).await.unwrap();
        let (user_id,): (i64,) = sqlx::query_as(
            "INSERT INTO users (username, password_hash, role, status, quota_bytes)
             VALUES ($1, $2, $3, 1, $4)
             RETURNING id",
        )
        .bind(username)
        .bind(pw_hash)
        .bind(role)
        .bind(quota_bytes)
        .fetch_one(self.pool())
        .await
        .expect("insert user");

        let auth_user = AuthenticatedUser {
            id: user_id,
            username: username.to_string(),
            role: role.to_string(),
            quota_bytes,
            used_bytes: 0,
        };
        let (token, _) = create_session(&self.state, &auth_user, Some("127.0.0.1"), Some("test"))
            .await
            .expect("create session");
        (user_id, format!("session={token}"))
    }

    async fn set_setting(&self, key: &str, value: &str) {
        sqlx::query(
            "INSERT INTO settings (key, value, updated_at)
             VALUES ($1, $2, NOW())
             ON CONFLICT (key) DO UPDATE SET value = EXCLUDED.value, updated_at = NOW()",
        )
        .bind(key)
        .bind(value)
        .execute(self.pool())
        .await
        .expect("upsert setting");
        self.state.invalidate_settings_cache().await;
    }

    #[allow(clippy::too_many_arguments)]
    async fn upload_rom_form_with_conflict(
        &self,
        cookie: &str,
        file_name: &str,
        payload: Vec<u8>,
        platform: &str,
        title: &str,
        is_public: bool,
        parent_rom_id: Option<i64>,
        version_label: Option<&str>,
        on_conflict: Option<&str>,
    ) -> reqwest::Response {
        let file_part = Part::bytes(payload)
            .file_name(file_name.to_string())
            .mime_str("application/octet-stream")
            .unwrap();
        let mut form = Form::new();
        if let Some(oc) = on_conflict {
            form = form.text("onConflict", oc.to_string());
        }
        form = form
            .part("file", file_part)
            .text("platform", platform.to_string())
            .text("title", title.to_string())
            .text("isPublic", if is_public { "true" } else { "false" });
        if let Some(pid) = parent_rom_id {
            form = form.text("parentRomId", pid.to_string());
        }
        if let Some(vlabel) = version_label {
            form = form.text("versionLabel", vlabel.to_string());
        }

        self.client
            .post(format!("{}/api/roms/upload", self.base_url))
            .header(header::COOKIE, cookie)
            .multipart(form)
            .send()
            .await
            .expect("send upload request")
    }

    #[allow(clippy::too_many_arguments)]
    async fn upload_rom_form(
        &self,
        cookie: &str,
        file_name: &str,
        payload: Vec<u8>,
        platform: &str,
        title: &str,
        is_public: bool,
        parent_rom_id: Option<i64>,
        version_label: Option<&str>,
    ) -> reqwest::Response {
        self.upload_rom_form_with_conflict(
            cookie,
            file_name,
            payload,
            platform,
            title,
            is_public,
            parent_rom_id,
            version_label,
            None,
        )
        .await
    }

    async fn cleanup(self) {
        self.server_handle.abort();
        let _ = &self.db_url;
        let _ = &self.temp_dir;
        self.state.pool().close().await;

        if let Ok(admin_pool) = connect_pool(&self.admin_pg_url, 2).await {
            let _ = sqlx::query(&format!(
                "DROP DATABASE IF EXISTS {} WITH (FORCE)",
                self.db_name
            ))
            .execute(&admin_pool)
            .await;
            admin_pool.close().await;
        }
    }
}

// ============================================================================
// 1. Streaming Upload + pg_trgm Search + Manual Publication Policy + Favorites & Admin ROMs
// ============================================================================

#[tokio::test]
async fn streaming_upload_trgm_search_manual_publication_policy_favorites_and_admin() {
    let h = TestHarness::start_with_max_upload(64 * 1024 * 1024).await;

    let (user_id, user_cookie) = h.create_user_with_cookie("player_one", "user", None).await;
    let (_stranger_id, stranger_cookie) =
        h.create_user_with_cookie("player_two", "user", None).await;
    let (_admin_id, admin_cookie) = h
        .create_user_with_cookie("arcade_admin", "admin", None)
        .await;

    // Regular user uploads NES ROM requesting isPublic=true while allowUserPublicUpload="0" -> clamped to false
    let mario_bytes = b"NES\x1aSUPER_MARIO_BROS_PAYLOAD_DATA".to_vec();
    let res = h
        .upload_rom_form(
            &user_cookie,
            "Super Mario Bros.nes",
            mario_bytes.clone(),
            "nes",
            "超级马力欧兄弟",
            true,
            None,
            None,
        )
        .await;
    assert_eq!(res.status(), StatusCode::OK);
    let mario: Value = res.json().await.unwrap();
    let mario_id = mario["id"].as_i64().unwrap();
    assert_eq!(mario["isPublic"], json!(false));
    assert_eq!(mario["compatStatus"], json!("unverified"));
    assert_eq!(mario["publicationMode"], json!("manual"));
    assert_eq!(mario["coreName"], json!("fceumm"));
    assert_eq!(mario["archiveLayout"], json!("standalone"));
    assert_eq!(mario["setNameNormalized"], json!("super_mario_bros"));
    assert_eq!(mario["fileName"], json!("Super Mario Bros.nes"));
    assert_eq!(mario["fileSize"], json!(mario_bytes.len()));
    assert!(
        mario.get("filePath").is_none(),
        "must never expose disk filePath"
    );

    // Public list is empty because Mario was clamped to private
    let pub_empty: Value = h
        .client
        .get(format!("{}/api/roms/public", h.base_url))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(pub_empty["roms"], json!([]));

    // Regular user cannot PATCH manual unverified ROM to public while allowUserPublicUpload="0"
    let patch_denied = h
        .client
        .patch(format!("{}/api/roms/{mario_id}", h.base_url))
        .header(header::COOKIE, &user_cookie)
        .json(&json!({ "isPublic": true }))
        .send()
        .await
        .unwrap();
    assert_eq!(patch_denied.status(), StatusCode::FORBIDDEN);
    let denied_body: Value = patch_denied.json().await.unwrap();
    assert_eq!(
        denied_body["error"],
        json!("当前仅管理员可公开未验证的手动上传 ROM")
    );

    // Admin uploads Arcade ROM requesting isPublic=true -> immediately public with BIOS metadata!
    let contra_bytes = make_test_zip("contra.rom", b"CONTRA_ARCADE_ZIP_DATA");
    let admin_up = h
        .upload_rom_form(
            &admin_cookie,
            "contra_arcade.zip",
            contra_bytes.clone(),
            "arcade",
            "魂斗罗街机版",
            true,
            None,
            None,
        )
        .await;
    assert_eq!(admin_up.status(), StatusCode::OK);
    let contra: Value = admin_up.json().await.unwrap();
    let contra_id = contra["id"].as_i64().unwrap();
    assert_eq!(contra["isPublic"], json!(true));
    assert_eq!(contra["publicationMode"], json!("manual"));
    assert_eq!(contra["coreName"], json!("fbneo"));
    assert_eq!(
        contra["activeBuild"]["core"]["bios"][0]["fileName"],
        json!("neogeo.zip")
    );

    // Enable allowUserPublicUpload="1" -> regular user can now publish & rename their manual ROM
    h.set_setting("allowUserPublicUpload", "1").await;
    let patch_ok = h
        .client
        .patch(format!("{}/api/roms/{mario_id}", h.base_url))
        .header(header::COOKIE, &user_cookie)
        .json(&json!({ "isPublic": true, "title": "超级马力欧兄弟（典藏版）" }))
        .send()
        .await
        .unwrap();
    assert_eq!(patch_ok.status(), StatusCode::OK);
    let mario_pub: Value = patch_ok.json().await.unwrap();
    assert_eq!(mario_pub["isPublic"], json!(true));
    assert_eq!(mario_pub["title"], json!("超级马力欧兄弟（典藏版）"));

    // Verify batch-imported unverified build STILL cannot be published even by admin (409)
    let batch_up = h
        .upload_rom_form(
            &user_cookie,
            "batch_unverified.nes",
            b"BATCH_SAMPLE".to_vec(),
            "nes",
            "批量未验证样本",
            false,
            None,
            None,
        )
        .await;
    let batch_rom: Value = batch_up.json().await.unwrap();
    let batch_rom_id = batch_rom["id"].as_i64().unwrap();
    let batch_build_id = batch_rom["buildId"].as_i64().unwrap();
    sqlx::query(
        "INSERT INTO import_batches (id, owner_user_id, cold_source_sha256, manifest_sha256, status)
         VALUES ('batch-1', $1, $2, $3, 'committed_private')",
    )
    .bind(user_id)
    .bind("a".repeat(64))
    .bind("b".repeat(64))
    .execute(h.pool())
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO batch_build_refs (import_batch_id, rom_build_id) VALUES ('batch-1', $1)",
    )
    .bind(batch_build_id)
    .execute(h.pool())
    .await
    .unwrap();

    let batch_patch = h
        .client
        .patch(format!("{}/api/roms/{batch_rom_id}", h.base_url))
        .header(header::COOKIE, &admin_cookie)
        .json(&json!({ "isPublic": true }))
        .send()
        .await
        .unwrap();
    assert_eq!(batch_patch.status(), StatusCode::CONFLICT);
    let batch_err: Value = batch_patch.json().await.unwrap();
    assert_eq!(batch_err["error"], json!("构建尚未通过验证，不能公开"));

    // Test PostgreSQL pg_trgm search (?q=... and ?platform=...)
    let all_pub: Value = h
        .client
        .get(format!("{}/api/roms/public", h.base_url))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let pub_ids: Vec<i64> = all_pub["roms"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["id"].as_i64().unwrap())
        .collect();
    assert_eq!(pub_ids, vec![contra_id, mario_id]);
    assert_eq!(
        all_pub["roms"][0]["owner"]["username"],
        json!("arcade_admin")
    );
    assert_eq!(all_pub["roms"][1]["owner"]["username"], json!("player_one"));

    // Chinese title substring search via pg_trgm ILIKE
    let search_zh: Value = h
        .client
        .get(format!("{}/api/roms/public?q=马力欧", h.base_url))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(search_zh["roms"].as_array().unwrap().len(), 1);
    assert_eq!(search_zh["roms"][0]["id"], json!(mario_id));

    // Normalized set_name substring search via pg_trgm ILIKE
    let search_set: Value = h
        .client
        .get(format!("{}/api/roms/public?q=contra_arc", h.base_url))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(search_set["roms"].as_array().unwrap().len(), 1);
    assert_eq!(search_set["roms"][0]["id"], json!(contra_id));

    // Platform filter + combined mismatch
    let search_plat: Value = h
        .client
        .get(format!("{}/api/roms/public?platform=nes", h.base_url))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(search_plat["roms"].as_array().unwrap().len(), 1);
    assert_eq!(search_plat["roms"][0]["id"], json!(mario_id));

    let search_none: Value = h
        .client
        .get(format!(
            "{}/api/roms/public?q=魂斗罗&platform=nes",
            h.base_url
        ))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(search_none["roms"], json!([]));

    // Favorites flow: stranger cannot favorite private batch_rom (403), can favorite public contra
    let fav_priv = h
        .client
        .post(format!("{}/api/roms/{batch_rom_id}/favorite", h.base_url))
        .header(header::COOKIE, &stranger_cookie)
        .send()
        .await
        .unwrap();
    assert_eq!(fav_priv.status(), StatusCode::FORBIDDEN);

    let fav_ok: Value = h
        .client
        .post(format!("{}/api/roms/{contra_id}/favorite", h.base_url))
        .header(header::COOKIE, &stranger_cookie)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(fav_ok, json!({ "ok": true, "isFavorite": true }));

    let fav_list: Value = h
        .client
        .get(format!("{}/api/roms/favorites", h.base_url))
        .header(header::COOKIE, &stranger_cookie)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(fav_list["roms"].as_array().unwrap().len(), 1);
    assert_eq!(fav_list["roms"][0]["id"], json!(contra_id));
    assert_eq!(fav_list["roms"][0]["isFavorite"], json!(true));
    assert_eq!(
        fav_list["roms"][0]["owner"]["username"],
        json!("arcade_admin")
    );

    let unfav_ok: Value = h
        .client
        .delete(format!("{}/api/roms/{contra_id}/favorite", h.base_url))
        .header(header::COOKIE, &stranger_cookie)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(unfav_ok, json!({ "ok": true, "isFavorite": false }));

    // GET /api/admin/roms: 403 for user, 200 with all 3 live ROMs + owner for admin
    let admin_denied = h
        .client
        .get(format!("{}/api/admin/roms", h.base_url))
        .header(header::COOKIE, &user_cookie)
        .send()
        .await
        .unwrap();
    assert_eq!(admin_denied.status(), StatusCode::FORBIDDEN);

    let admin_roms: Value = h
        .client
        .get(format!("{}/api/admin/roms", h.base_url))
        .header(header::COOKIE, &admin_cookie)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(admin_roms["roms"].as_array().unwrap().len(), 3);

    h.cleanup().await;
}

// ============================================================================
// 2. Per-User Storage Quota Enforcement (413 Mid-Stream Abort, Admin Exempt, Purge Frees Quota)
// ============================================================================

#[tokio::test]
async fn per_user_storage_quota_mid_stream_abort_admin_exempt_and_purge_recovery() {
    // Set max_upload_bytes = 250 KiB
    let h = TestHarness::start_with_max_upload(250 * 1024).await;
    h.set_setting("defaultUserQuotaBytes", "100000").await; // 100,000 B default quota

    let (_user_id, user_cookie) = h.create_user_with_cookie("quota_user", "user", None).await;
    let (_admin_id, admin_cookie) = h
        .create_user_with_cookie("exempt_admin", "admin", None)
        .await;

    // 1. Regular user uploads 60,000 B ROM -> succeeds, usedBytes = 60,000, quotaBytes = 100,000
    let rom1_res = h
        .upload_rom_form(
            &user_cookie,
            "rom_one.nes",
            vec![0x11; 60_000],
            "nes",
            "ROM 1",
            false,
            None,
            None,
        )
        .await;
    assert_eq!(rom1_res.status(), StatusCode::OK);
    let rom1: Value = rom1_res.json().await.unwrap();
    let rom1_id = rom1["id"].as_i64().unwrap();

    let mine1: Value = h
        .client
        .get(format!("{}/api/roms/mine", h.base_url))
        .header(header::COOKIE, &user_cookie)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(mine1["usedBytes"], json!(60_000));
    assert_eq!(mine1["quotaBytes"], json!(100_000));

    // 2. Regular user streams a 160,000 B multipart body (10 chunks * 16,000 B) when remaining is 40,000 B
    // Must abort mid-stream with 413 "超出剩余存储配额" and leave zero temp files!
    let boundary = "----PixelArcadeQuotaStreamBoundary";
    let head = format!(
        "--{boundary}\r\nContent-Disposition: form-data; name=\"platform\"\r\n\r\nnes\r\n--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"oversized_quota.nes\"\r\nContent-Type: application/octet-stream\r\n\r\n"
    );
    let tail = format!("\r\n--{boundary}--\r\n");

    let sent_chunks = Arc::new(AtomicUsize::new(0));
    let sent_clone = Arc::clone(&sent_chunks);
    let mut parts: Vec<Bytes> = Vec::new();
    parts.push(Bytes::from(head));
    for _ in 0..10 {
        parts.push(Bytes::from(vec![0x42u8; 16_000]));
    }
    parts.push(Bytes::from(tail));

    let body_stream = stream::iter(parts.into_iter().map(move |chunk| {
        sent_clone.fetch_add(1, Ordering::SeqCst);
        Ok::<Bytes, std::io::Error>(chunk)
    }));

    let over_res = h
        .client
        .post(format!("{}/api/roms/upload", h.base_url))
        .header(header::COOKIE, &user_cookie)
        .header(
            header::CONTENT_TYPE,
            format!("multipart/form-data; boundary={boundary}"),
        )
        .body(reqwest::Body::wrap_stream(body_stream))
        .send()
        .await;

    // Server either responds 413 mid-stream or resets connection while returning 413
    if let Ok(resp) = over_res {
        assert_eq!(resp.status(), StatusCode::PAYLOAD_TOO_LARGE);
        let err_json: Value = resp.json().await.unwrap();
        assert_eq!(err_json["error"], json!("超出剩余存储配额"));
    }

    // Verify zero leftover .tmp files and unchanged usedBytes
    let tmp_dir = h.state.config().asset_root.join(".tmp");
    if tmp_dir.exists() {
        assert_eq!(
            std::fs::read_dir(&tmp_dir).unwrap().count(),
            0,
            "zero leftover temp files after mid-stream quota abort"
        );
    }

    let mine_after_abort: Value = h
        .client
        .get(format!("{}/api/roms/mine", h.base_url))
        .header(header::COOKIE, &user_cookie)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(mine_after_abort["usedBytes"], json!(60_000));

    // 3. Regular user uploads exact remaining 40,000 B -> hits 100,000 B full quota
    let rom2_res = h
        .upload_rom_form(
            &user_cookie,
            "rom_two.nes",
            vec![0x22; 40_000],
            "nes",
            "ROM 2",
            false,
            None,
            None,
        )
        .await;
    assert_eq!(rom2_res.status(), StatusCode::OK);

    // 4. Next upload when remaining == 0 fails immediately with 413 "存储配额已满"
    let full_res = h
        .upload_rom_form(
            &user_cookie,
            "rom_three.nes",
            vec![0x33; 128],
            "nes",
            "ROM 3",
            false,
            None,
            None,
        )
        .await;
    assert_eq!(full_res.status(), StatusCode::PAYLOAD_TOO_LARGE);
    let full_json: Value = full_res.json().await.unwrap();
    assert_eq!(full_json["error"], json!("存储配额已满"));

    // 5. Admin is exempt from user storage quota (150,000 B > 100,000 B quota succeeds!),
    //    but still bounded by max_upload_bytes (260 KiB > 250 KiB -> 413 "文件超过 1MB")
    let admin_ok = h
        .upload_rom_form(
            &admin_cookie,
            "admin_big.nes",
            vec![0x55; 150_000],
            "nes",
            "Admin Exempt ROM",
            false,
            None,
            None,
        )
        .await;
    assert_eq!(admin_ok.status(), StatusCode::OK);

    let admin_mine: Value = h
        .client
        .get(format!("{}/api/roms/mine", h.base_url))
        .header(header::COOKIE, &admin_cookie)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(admin_mine["usedBytes"], json!(150_000));
    assert_eq!(admin_mine["quotaBytes"], json!(0));

    let admin_over_max = h
        .upload_rom_form(
            &admin_cookie,
            "admin_too_huge.nes",
            vec![0x66; 260 * 1024],
            "nes",
            "Over Max Upload",
            false,
            None,
            None,
        )
        .await;
    assert_eq!(admin_over_max.status(), StatusCode::PAYLOAD_TOO_LARGE);
    let max_err: Value = admin_over_max.json().await.unwrap();
    assert_eq!(max_err["error"], json!("文件超过 1MB"));

    // 6. Permanent delete of rom1 (60,000 B) frees user quota down to 40,000 B so 50,000 B upload succeeds!
    let purge_res = h
        .client
        .delete(format!("{}/api/roms/{rom1_id}?permanent=1", h.base_url))
        .header(header::COOKIE, &user_cookie)
        .send()
        .await
        .unwrap();
    assert_eq!(purge_res.status(), StatusCode::OK);

    let mine_freed: Value = h
        .client
        .get(format!("{}/api/roms/mine", h.base_url))
        .header(header::COOKIE, &user_cookie)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(mine_freed["usedBytes"], json!(40_000));

    let rom4_res = h
        .upload_rom_form(
            &user_cookie,
            "rom_four.nes",
            vec![0x44; 50_000],
            "nes",
            "ROM 4 After Purge",
            false,
            None,
            None,
        )
        .await;
    assert_eq!(rom4_res.status(), StatusCode::OK);

    h.cleanup().await;
}

// ============================================================================
// 3. Parent + Split Variant Upload, /versions, Range 206/416, guestPlayEnabled & Live Room Host Rule
// ============================================================================

#[tokio::test]
async fn parent_split_variant_versions_http_range_206_and_guest_play_auth() {
    let h = TestHarness::start_with_max_upload(64 * 1024 * 1024).await;
    h.set_setting("allowUserPublicUpload", "1").await;
    h.set_setting("guestPlayEnabled", "0").await;

    let (owner_id, owner_cookie) = h.create_user_with_cookie("snk_owner", "user", None).await;
    let (_player_id, player_cookie) = h.create_user_with_cookie("snk_player", "user", None).await;

    let parent_payload = make_test_zip("parent.rom", b"PARENT_ARCHIVE_0123456789");
    let expected_parent_slice = parent_payload[4..=11].to_vec();
    let expected_parent_len = parent_payload.len();
    let parent_res = h
        .upload_rom_form(
            &owner_cookie,
            "kof97.zip",
            parent_payload.clone(),
            "arcade",
            "拳皇97",
            true,
            None,
            None,
        )
        .await;
    assert_eq!(parent_res.status(), StatusCode::OK);
    let parent_rom: Value = parent_res.json().await.unwrap();
    let parent_id = parent_rom["id"].as_i64().unwrap();
    let parent_build_id = parent_rom["buildId"].as_i64().unwrap();

    // Upload public split variant referencing parent_id
    let child_payload = make_test_zip("child.rom", b"SPLIT_CHILD_ABCDEFGHIJ");
    let child_res = h
        .upload_rom_form(
            &owner_cookie,
            "kof97pls.zip",
            child_payload.clone(),
            "arcade",
            "拳皇97风云再起",
            true,
            Some(parent_id),
            Some("Plus 加强版"),
        )
        .await;
    assert_eq!(child_res.status(), StatusCode::OK);
    let child_rom: Value = child_res.json().await.unwrap();
    let child_id = child_rom["id"].as_i64().unwrap();
    let child_build_id = child_rom["buildId"].as_i64().unwrap();

    assert_eq!(child_rom["parentRomId"], json!(parent_id));
    assert_eq!(child_rom["familyRootSetName"], json!("kof97"));
    assert_eq!(child_rom["datParentSetName"], json!("kof97"));
    assert_eq!(child_rom["versionLabel"], json!("Plus 加强版"));
    assert_eq!(child_rom["archiveLayout"], json!("split"));
    assert_eq!(
        child_rom["activeBuild"]["runtimeParentBuildId"],
        json!(parent_build_id)
    );

    let archives = child_rom["activeBuild"]["archives"].as_array().unwrap();
    assert_eq!(archives.len(), 2);
    assert_eq!(archives[0]["role"], json!("parent"));
    assert_eq!(archives[0]["buildId"], json!(parent_build_id));
    assert_eq!(archives[0]["fileName"], json!("kof97.zip"));
    assert_eq!(archives[1]["role"], json!("primary"));
    assert_eq!(archives[1]["buildId"], json!(child_build_id));
    assert_eq!(archives[1]["fileName"], json!("kof97pls.zip"));

    // Upload a private sibling variant to verify /versions visibility filtering
    let priv_child_res = h
        .upload_rom_form(
            &owner_cookie,
            "kof97_priv_hack.zip",
            make_test_zip("hack.rom", b"PRIVATE_HACK"),
            "arcade",
            "拳皇97私密改版",
            false,
            Some(parent_id),
            None, // defaults to "变体"
        )
        .await;
    assert_eq!(priv_child_res.status(), StatusCode::OK);
    let priv_child: Value = priv_child_res.json().await.unwrap();
    assert_eq!(priv_child["versionLabel"], json!("变体"));

    // Public list only counts visible child versions: anonymous sees versionCount = 1, owner sees 2
    let pub_list: Value = h
        .client
        .get(format!("{}/api/roms/public", h.base_url))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let parent_in_pub = pub_list["roms"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["id"].as_i64() == Some(parent_id))
        .unwrap();
    assert_eq!(parent_in_pub["versionCount"], json!(1));
    assert!(
        parent_in_pub.get("activeBuild").is_none(),
        "public list card must not inline full activeBuild"
    );
    let owner_parent_pub: Value = h
        .client
        .get(format!("{}/api/roms/public", h.base_url))
        .header(header::COOKIE, &owner_cookie)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let parent_for_owner = owner_parent_pub["roms"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["id"].as_i64() == Some(parent_id))
        .unwrap();
    assert_eq!(parent_for_owner["versionCount"], json!(2));

    // GET /api/roms/{child_id}/versions: stranger sees [parent, public child], owner sees all 3
    let stranger_versions: Value = h
        .client
        .get(format!("{}/api/roms/{child_id}/versions", h.base_url))
        .header(header::COOKIE, &player_cookie)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(stranger_versions["parentId"], json!(parent_id));
    let sv_ids: Vec<i64> = stranger_versions["versions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["id"].as_i64().unwrap())
        .collect();
    assert_eq!(sv_ids, vec![parent_id, child_id]);
    assert_eq!(
        stranger_versions["versions"][0]["owner"]["username"],
        json!("snk_owner")
    );

    let owner_versions: Value = h
        .client
        .get(format!("{}/api/roms/{child_id}/versions", h.base_url))
        .header(header::COOKIE, &owner_cookie)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(owner_versions["versions"].as_array().unwrap().len(), 3);

    // Build file endpoint via ?forBuild={child_build_id} with HTTP Range: bytes=4-11 (206 Partial Content)
    let parent_file_url = format!("{}{}", h.base_url, archives[0]["url"].as_str().unwrap());

    // Anonymous guest denied with 401 when guestPlayEnabled == "0"
    let guest_denied = h.client.get(&parent_file_url).send().await.unwrap();
    assert_eq!(guest_denied.status(), StatusCode::UNAUTHORIZED);
    let guest_err: Value = guest_denied.json().await.unwrap();
    assert_eq!(guest_err["error"], json!("请先登录"));

    // Authenticated player gets 206 Partial Content for Range: bytes=4-11
    let range_res = h
        .client
        .get(&parent_file_url)
        .header(header::COOKIE, &player_cookie)
        .header(header::RANGE, "bytes=4-11")
        .send()
        .await
        .unwrap();
    assert_eq!(range_res.status(), StatusCode::PARTIAL_CONTENT);
    assert_eq!(
        range_res.headers().get(header::CONTENT_RANGE).unwrap(),
        &format!("bytes 4-11/{expected_parent_len}")
    );
    assert_eq!(
        range_res.headers().get(header::CONTENT_LENGTH).unwrap(),
        "8"
    );
    assert_eq!(
        range_res.headers().get(header::CACHE_CONTROL).unwrap(),
        "private, max-age=31536000, immutable"
    );
    assert_eq!(
        range_res.headers().get(header::CONTENT_TYPE).unwrap(),
        "application/octet-stream"
    );
    assert_eq!(
        range_res
            .headers()
            .get(header::X_CONTENT_TYPE_OPTIONS)
            .unwrap(),
        "nosniff"
    );
    assert!(
        range_res
            .headers()
            .get(header::CONTENT_DISPOSITION)
            .unwrap()
            .to_str()
            .unwrap()
            .starts_with("attachment;")
    );
    let slice_bytes = range_res.bytes().await.unwrap();
    assert_eq!(slice_bytes.as_ref(), expected_parent_slice.as_slice());

    // Out-of-bounds Range returns 416 Range Not Satisfiable
    let range_416 = h
        .client
        .get(&parent_file_url)
        .header(header::COOKIE, &player_cookie)
        .header(header::RANGE, "bytes=50000-60000")
        .send()
        .await
        .unwrap();
    assert_eq!(range_416.status(), StatusCode::RANGE_NOT_SATISFIABLE);
    assert_eq!(
        range_416.headers().get(header::CONTENT_RANGE).unwrap(),
        &format!("bytes */{expected_parent_len}")
    );

    // Enable guestPlayEnabled == "1" -> anonymous guest can fetch build JSON & 206 Range!
    h.set_setting("guestPlayEnabled", "1").await;
    let guest_build = h
        .client
        .get(format!("{}/api/rom-builds/{child_build_id}", h.base_url))
        .send()
        .await
        .unwrap();
    assert_eq!(guest_build.status(), StatusCode::OK);

    let guest_range = h
        .client
        .get(&parent_file_url)
        .header(header::RANGE, "bytes=4-11")
        .send()
        .await
        .unwrap();
    assert_eq!(guest_range.status(), StatusCode::PARTIAL_CONTENT);
    assert_eq!(
        guest_range.bytes().await.unwrap().as_ref(),
        expected_parent_slice.as_slice()
    );

    // Live open room host rule: lock child_build_id in an open room, re-upload kof97pls.zip to retire child_build_id,
    // verify host can still read retired child_build_id while other players get 404!
    sqlx::query(
        "INSERT INTO rooms (code, host_user_id, rom_id, rom_build_id, name, is_public, allow_play, status)
         VALUES ('KOF97P', $1, $2, $3, '拳皇房间', TRUE, TRUE, 1)",
    )
    .bind(owner_id)
    .bind(child_id)
    .bind(child_build_id)
    .execute(h.pool())
    .await
    .unwrap();

    let reupload_res = h
        .upload_rom_form_with_conflict(
            &owner_cookie,
            "kof97pls.zip",
            make_test_zip("child_v2.rom", b"SPLIT_CHILD_V2_UPDATED_BYTES"),
            "arcade",
            "拳皇97风云再起",
            true,
            Some(parent_id),
            Some("Plus v2"),
            Some("overwrite"),
        )
        .await;
    assert_eq!(reupload_res.status(), StatusCode::OK);
    let reuploaded: Value = reupload_res.json().await.unwrap();
    assert_eq!(reuploaded["id"], json!(child_id));
    assert_ne!(reuploaded["buildId"], json!(child_build_id));

    let host_retired = h
        .client
        .get(format!("{}/api/rom-builds/{child_build_id}", h.base_url))
        .header(header::COOKIE, &owner_cookie)
        .send()
        .await
        .unwrap();
    assert_eq!(host_retired.status(), StatusCode::OK);

    let stranger_retired = h
        .client
        .get(format!("{}/api/rom-builds/{child_build_id}", h.base_url))
        .header(header::COOKIE, &player_cookie)
        .send()
        .await
        .unwrap();
    assert_eq!(stranger_retired.status(), StatusCode::NOT_FOUND);

    h.cleanup().await;
}

// ============================================================================
// 4. Custom Thumbnail Upload (Magic Check, Replacement GC) & 3-Tier Cache + 304 Not Modified
// ============================================================================

#[tokio::test]
async fn custom_thumbnail_magic_validation_replacement_gc_and_304_caching() {
    let h = TestHarness::start_with_max_upload(64 * 1024 * 1024).await;
    h.set_setting("allowUserPublicUpload", "1").await;

    let (owner_id, owner_cookie) = h.create_user_with_cookie("thumb_owner", "user", None).await;
    let (_other_id, other_cookie) = h.create_user_with_cookie("thumb_other", "user", None).await;

    let rom_bytes = b"NES_ROM_FOR_THUMBNAIL_TEST".to_vec();
    let rom_res = h
        .upload_rom_form(
            &owner_cookie,
            "zelda.nes",
            rom_bytes,
            "nes",
            "塞尔达传说",
            false,
            None,
            None,
        )
        .await;
    let rom: Value = rom_res.json().await.unwrap();
    let rom_id = rom["id"].as_i64().unwrap();
    assert_eq!(rom["thumbnailUrl"], Value::Null);

    let png_bytes = make_test_png(2, 2, 10);
    let webp_bytes = make_test_webp(2, 2, 90);

    // 1. Stranger forbidden (403)
    let forbidden_res = h
        .client
        .post(format!("{}/api/roms/{rom_id}/thumbnail", h.base_url))
        .header(header::COOKIE, &other_cookie)
        .header(header::CONTENT_TYPE, "image/png")
        .body(png_bytes.clone())
        .send()
        .await
        .unwrap();
    assert_eq!(forbidden_res.status(), StatusCode::FORBIDDEN);

    // 2. Non-image SVG disguised as image/png rejected with 400
    let svg_res = h
        .client
        .post(format!("{}/api/roms/{rom_id}/thumbnail", h.base_url))
        .header(header::COOKIE, &owner_cookie)
        .header(header::CONTENT_TYPE, "image/png")
        .body("<svg><script>alert(1)</script></svg>")
        .send()
        .await
        .unwrap();
    assert_eq!(svg_res.status(), StatusCode::BAD_REQUEST);
    let svg_err: Value = svg_res.json().await.unwrap();
    assert_eq!(svg_err["error"], json!("仅支持 PNG、JPG 或 WebP 格式图片"));

    // 3. > 5 MiB payload rejected with 413
    let mut oversized_png = png_bytes.clone();
    oversized_png.resize(5 * 1024 * 1024 + 64, 0);
    let huge_res = h
        .client
        .post(format!("{}/api/roms/{rom_id}/thumbnail", h.base_url))
        .header(header::COOKIE, &owner_cookie)
        .header(header::CONTENT_TYPE, "image/png")
        .body(oversized_png)
        .send()
        .await
        .unwrap();
    assert_eq!(huge_res.status(), StatusCode::PAYLOAD_TOO_LARGE);

    // 4. Valid PNG raw binary upload succeeds and transcodes to WebP
    let png_up = h
        .client
        .post(format!("{}/api/roms/{rom_id}/thumbnail", h.base_url))
        .header(header::COOKIE, &owner_cookie)
        .header(header::CONTENT_TYPE, "image/png")
        .body(png_bytes.clone())
        .send()
        .await
        .unwrap();
    assert_eq!(png_up.status(), StatusCode::OK);
    let updated1: Value = png_up.json().await.unwrap();
    let thumb_url_1 = updated1["thumbnailUrl"].as_str().unwrap().to_string();
    let png_sha = thumb_url_1.split("?v=").nth(1).unwrap().to_string();
    assert_eq!(updated1["thumbnailMatchKind"], json!("exact"));

    // Private ROM thumbnail: guest -> 401, stranger -> 403, owner -> 200 with Cache-Control: private, no-store + nosniff
    let guest_thumb = h
        .client
        .get(format!("{}{thumb_url_1}", h.base_url))
        .send()
        .await
        .unwrap();
    assert_eq!(guest_thumb.status(), StatusCode::UNAUTHORIZED);

    let stranger_thumb = h
        .client
        .get(format!("{}{thumb_url_1}", h.base_url))
        .header(header::COOKIE, &other_cookie)
        .send()
        .await
        .unwrap();
    assert_eq!(stranger_thumb.status(), StatusCode::FORBIDDEN);

    let owner_thumb = h
        .client
        .get(format!("{}{thumb_url_1}", h.base_url))
        .header(header::COOKIE, &owner_cookie)
        .send()
        .await
        .unwrap();
    assert_eq!(owner_thumb.status(), StatusCode::OK);
    assert_eq!(
        owner_thumb.headers().get(header::CONTENT_TYPE).unwrap(),
        "image/webp"
    );
    assert_eq!(
        owner_thumb
            .headers()
            .get(header::X_CONTENT_TYPE_OPTIONS)
            .unwrap(),
        "nosniff"
    );
    assert_eq!(
        owner_thumb.headers().get(header::CACHE_CONTROL).unwrap(),
        "private, no-store"
    );
    let etag_1 = owner_thumb
        .headers()
        .get(header::ETAG)
        .unwrap()
        .to_str()
        .unwrap()
        .to_string();
    assert_eq!(etag_1, format!("\"{png_sha}\""));
    let transcoded_bytes_1 = owner_thumb.bytes().await.unwrap();
    assert_eq!(&transcoded_bytes_1[..4], b"RIFF");
    assert_eq!(&transcoded_bytes_1[8..12], b"WEBP");

    // If-None-Match returns 304 Not Modified
    let not_mod = h
        .client
        .get(format!("{}{thumb_url_1}", h.base_url))
        .header(header::COOKIE, &owner_cookie)
        .header(header::IF_NONE_MATCH, &etag_1)
        .send()
        .await
        .unwrap();
    assert_eq!(not_mod.status(), StatusCode::NOT_MODIFIED);
    assert!(not_mod.bytes().await.unwrap().is_empty());

    // 5. Replace thumbnail via multipart/form-data WebP -> old ref removed immediately,
    //    asset row & CAS blob cleaned up only by `pa_storage::gc::run_gc` after grace period!
    let webp_form = Form::new().part(
        "file",
        Part::bytes(webp_bytes.clone())
            .file_name("cover.webp")
            .mime_str("image/webp")
            .unwrap(),
    );
    let webp_up = h
        .client
        .post(format!("{}/api/roms/{rom_id}/thumbnail", h.base_url))
        .header(header::COOKIE, &owner_cookie)
        .multipart(webp_form)
        .send()
        .await
        .unwrap();
    assert_eq!(webp_up.status(), StatusCode::OK);
    let updated2: Value = webp_up.json().await.unwrap();
    let thumb_url_2 = updated2["thumbnailUrl"].as_str().unwrap().to_string();
    let webp_sha = thumb_url_2.split("?v=").nth(1).unwrap().to_string();
    assert_ne!(webp_sha, png_sha);

    let old_asset_still_exists: bool =
        sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM assets WHERE sha256 = $1)")
            .bind(&png_sha)
            .fetch_one(h.pool())
            .await
            .unwrap();
    assert!(
        old_asset_still_exists,
        "upload_rom_thumbnail must NOT delete CAS asset directly; only GC deletes"
    );

    let gc_report = pa_storage::run_gc(
        h.pool(),
        h.state.blob_store().as_ref(),
        &pa_storage::GcOptions {
            grace_period: std::time::Duration::ZERO,
            dry_run: false,
        },
    )
    .await
    .unwrap();
    assert!(gc_report.deleted_db_assets >= 1);

    let old_asset_after_gc: bool =
        sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM assets WHERE sha256 = $1)")
            .bind(&png_sha)
            .fetch_one(h.pool())
            .await
            .unwrap();
    assert!(
        !old_asset_after_gc,
        "superseded thumbnail asset row must be removed by GC"
    );
    let old_cas_key = format!("sha256/{}/{}", &png_sha[..2], png_sha);
    assert!(
        !h.state.blob_store().key_exists(&old_cas_key).await.unwrap(),
        "superseded thumbnail blob must be deleted from BlobStore by GC"
    );

    // 6. Publish ROM -> anonymous GET returns Cache-Control: public, max-age=31536000, immutable
    h.client
        .patch(format!("{}/api/roms/{rom_id}", h.base_url))
        .header(header::COOKIE, &owner_cookie)
        .json(&json!({ "isPublic": true }))
        .send()
        .await
        .unwrap();

    let pub_manual_thumb = h
        .client
        .get(format!("{}{thumb_url_2}", h.base_url))
        .send()
        .await
        .unwrap();
    assert_eq!(pub_manual_thumb.status(), StatusCode::OK);
    assert_eq!(
        pub_manual_thumb
            .headers()
            .get(header::CACHE_CONTROL)
            .unwrap(),
        "public, max-age=31536000, immutable"
    );

    // 7. Attach catalog import_batch_id -> anonymous GET returns Cache-Control: public, max-age=31536000, immutable
    sqlx::query(
        "INSERT INTO import_batches (id, owner_user_id, cold_source_sha256, manifest_sha256, status)
         VALUES ('catalog-b1', $1, $2, $3, 'published')",
    )
    .bind(owner_id)
    .bind("1".repeat(64))
    .bind("2".repeat(64))
    .execute(h.pool())
    .await
    .unwrap();
    sqlx::query("UPDATE rom_asset_refs SET import_batch_id = 'catalog-b1' WHERE rom_id = $1")
        .bind(rom_id)
        .execute(h.pool())
        .await
        .unwrap();

    let catalog_thumb = h
        .client
        .get(format!("{}{thumb_url_2}", h.base_url))
        .send()
        .await
        .unwrap();
    assert_eq!(catalog_thumb.status(), StatusCode::OK);
    assert_eq!(
        catalog_thumb.headers().get(header::CACHE_CONTROL).unwrap(),
        "public, max-age=31536000, immutable"
    );

    // Conditional 304 on public catalog thumbnail
    let catalog_304 = h
        .client
        .get(format!("{}{thumb_url_2}", h.base_url))
        .header(header::IF_NONE_MATCH, format!("\"{webp_sha}\""))
        .send()
        .await
        .unwrap();
    assert_eq!(catalog_304.status(), StatusCode::NOT_MODIFIED);

    h.cleanup().await;
}

// ============================================================================
// 5. Soft Delete, /trash, /restore, Mutation Lock 503, Blockers & Permanent Delete Purge
// ============================================================================

#[tokio::test]
async fn soft_delete_trash_restore_permanent_delete_blockers_and_blob_purge() {
    let h = TestHarness::start_with_max_upload(64 * 1024 * 1024).await;

    let (owner_id, owner_cookie) = h.create_user_with_cookie("del_owner", "user", None).await;

    let unique_bytes = b"UNIQUE_DISPOSABLE_ROM_BYTES_999".to_vec();
    let unique_sha = sha256_hex(&unique_bytes);
    let unique_cas_key = format!("sha256/{}/{}", &unique_sha[..2], unique_sha);

    let up_res = h
        .upload_rom_form(
            &owner_cookie,
            "disposable_game.nes",
            unique_bytes,
            "nes",
            "可清理测试游戏",
            false,
            None,
            None,
        )
        .await;
    assert_eq!(up_res.status(), StatusCode::OK);
    let rom: Value = up_res.json().await.unwrap();
    let rom_id = rom["id"].as_i64().unwrap();
    let build_id = rom["buildId"].as_i64().unwrap();
    let file_url = rom["activeBuild"]["archives"][0]["url"]
        .as_str()
        .unwrap()
        .to_string();

    assert!(
        h.state
            .blob_store()
            .key_exists(&unique_cas_key)
            .await
            .unwrap()
    );

    // 1. Soft delete -> moves from /mine to /trash and hides build file (404)
    let soft_res = h
        .client
        .delete(format!("{}/api/roms/{rom_id}", h.base_url))
        .header(header::COOKIE, &owner_cookie)
        .send()
        .await
        .unwrap();
    assert_eq!(soft_res.status(), StatusCode::OK);
    let soft_json: Value = soft_res.json().await.unwrap();
    assert_eq!(
        soft_json,
        json!({ "ok": true, "mode": "soft", "takenDown": false })
    );

    let mine_empty: Value = h
        .client
        .get(format!("{}/api/roms/mine", h.base_url))
        .header(header::COOKIE, &owner_cookie)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(mine_empty["roms"], json!([]));

    let trash_list: Value = h
        .client
        .get(format!("{}/api/roms/trash", h.base_url))
        .header(header::COOKIE, &owner_cookie)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(trash_list["roms"].as_array().unwrap().len(), 1);
    assert_eq!(trash_list["roms"][0]["id"], json!(rom_id));

    let hidden_file = h
        .client
        .get(format!("{}{file_url}", h.base_url))
        .header(header::COOKIE, &owner_cookie)
        .send()
        .await
        .unwrap();
    assert_eq!(hidden_file.status(), StatusCode::NOT_FOUND);

    // 2. Restore -> returns to /mine and build file returns 200 OK
    let restore_res = h
        .client
        .post(format!("{}/api/roms/{rom_id}/restore", h.base_url))
        .header(header::COOKIE, &owner_cookie)
        .send()
        .await
        .unwrap();
    assert_eq!(restore_res.status(), StatusCode::OK);

    let restored_file = h
        .client
        .get(format!("{}{file_url}", h.base_url))
        .header(header::COOKIE, &owner_cookie)
        .send()
        .await
        .unwrap();
    assert_eq!(restored_file.status(), StatusCode::OK);

    // 3. No global mutation_lock exists anymore (concurrent writes are guarded by DB row locks)

    // 4. Hard delete blockers: child version -> room -> import_operations
    let child_res = h
        .upload_rom_form(
            &owner_cookie,
            "disposable_child.nes",
            b"CHILD_VARIANT".to_vec(),
            "nes",
            "子版本",
            false,
            Some(rom_id),
            None,
        )
        .await;
    let child_rom: Value = child_res.json().await.unwrap();
    let child_id = child_rom["id"].as_i64().unwrap();

    let blocked_by_child = h
        .client
        .delete(format!("{}/api/roms/{rom_id}?permanent=1", h.base_url))
        .header(header::COOKIE, &owner_cookie)
        .send()
        .await
        .unwrap();
    assert_eq!(blocked_by_child.status(), StatusCode::CONFLICT);
    assert_eq!(
        blocked_by_child.json::<Value>().await.unwrap()["error"],
        json!("存在引用该 ROM 的版本")
    );

    // Purge child first
    let purge_child = h
        .client
        .delete(format!("{}/api/roms/{child_id}?permanent=1", h.base_url))
        .header(header::COOKIE, &owner_cookie)
        .send()
        .await
        .unwrap();
    assert_eq!(purge_child.status(), StatusCode::OK);

    // Room blocker
    let (room_id,): (i64,) = sqlx::query_as(
        "INSERT INTO rooms (code, host_user_id, rom_id, rom_build_id, name, status)
         VALUES ('BLKRM1', $1, $2, $3, 'Blocker Room', 1)
         RETURNING id",
    )
    .bind(owner_id)
    .bind(rom_id)
    .bind(build_id)
    .fetch_one(h.pool())
    .await
    .unwrap();

    let blocked_by_room = h
        .client
        .delete(format!("{}/api/roms/{rom_id}?permanent=1", h.base_url))
        .header(header::COOKIE, &owner_cookie)
        .send()
        .await
        .unwrap();
    assert_eq!(blocked_by_room.status(), StatusCode::CONFLICT);
    assert_eq!(
        blocked_by_room.json::<Value>().await.unwrap()["error"],
        json!("存在引用该构建的房间")
    );

    sqlx::query("DELETE FROM rooms WHERE id = $1")
        .bind(room_id)
        .execute(h.pool())
        .await
        .unwrap();

    // Import operation history blocker
    sqlx::query(
        "INSERT INTO import_batches (id, owner_user_id, cold_source_sha256, manifest_sha256, status)
         VALUES ('hist-b1', $1, $2, $3, 'committed_private')",
    )
    .bind(owner_id)
    .bind("3".repeat(64))
    .bind("4".repeat(64))
    .execute(h.pool())
    .await
    .unwrap();
    let (op_id,): (i64,) = sqlx::query_as(
        "INSERT INTO import_operations (import_batch_id, sequence, operation_kind, entity_type, entity_key, after_json)
         VALUES ('hist-b1', 1, 'create', 'rom_build', $1, $2)
         RETURNING id",
    )
    .bind(build_id.to_string())
    .bind(sqlx::types::Json(json!({ "id": build_id, "romId": rom_id })))
    .fetch_one(h.pool())
    .await
    .unwrap();

    let blocked_by_history = h
        .client
        .delete(format!("{}/api/roms/{rom_id}?permanent=1", h.base_url))
        .header(header::COOKIE, &owner_cookie)
        .send()
        .await
        .unwrap();
    assert_eq!(blocked_by_history.status(), StatusCode::CONFLICT);
    assert_eq!(
        blocked_by_history.json::<Value>().await.unwrap()["error"],
        json!("存在引用该构建的导入或回滚历史")
    );

    sqlx::query("DELETE FROM import_operations WHERE id = $1")
        .bind(op_id)
        .execute(h.pool())
        .await
        .unwrap();

    // 5. All blockers cleared -> permanent delete purges ROM & build; CAS asset row/blob remain
    //    until `pa_storage::gc::run_gc` removes them after the grace period.
    let perm_res = h
        .client
        .delete(format!("{}/api/roms/{rom_id}?permanent=1", h.base_url))
        .header(header::COOKIE, &owner_cookie)
        .send()
        .await
        .unwrap();
    assert_eq!(perm_res.status(), StatusCode::OK);
    assert_eq!(
        perm_res.json::<Value>().await.unwrap(),
        json!({ "ok": true, "mode": "permanent", "purgedCount": 1 })
    );

    let rom_exists: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM roms WHERE id = $1)")
        .bind(rom_id)
        .fetch_one(h.pool())
        .await
        .unwrap();
    assert!(!rom_exists);

    let asset_still_exists: bool =
        sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM assets WHERE sha256 = $1)")
            .bind(&unique_sha)
            .fetch_one(h.pool())
            .await
            .unwrap();
    assert!(
        asset_still_exists,
        "permanent delete must NOT delete CAS asset directly; GC handles deletion"
    );

    let gc_report = pa_storage::run_gc(
        h.pool(),
        h.state.blob_store().as_ref(),
        &pa_storage::GcOptions {
            grace_period: std::time::Duration::ZERO,
            dry_run: false,
        },
    )
    .await
    .unwrap();
    assert!(gc_report.deleted_db_assets >= 1);

    let asset_exists: bool =
        sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM assets WHERE sha256 = $1)")
            .bind(&unique_sha)
            .fetch_one(h.pool())
            .await
            .unwrap();
    assert!(
        !asset_exists,
        "unreferenced asset row must be deleted by GC"
    );
    assert!(
        !h.state
            .blob_store()
            .key_exists(&unique_cas_key)
            .await
            .unwrap(),
        "unreferenced CAS blob must be deleted from disk by GC"
    );

    h.cleanup().await;
}

// ============================================================================
// 6. S3 307 Redirect, Rate Limiter 429, Asset Kind Conflict 409, Shared CAS Dedup & Remaining Blockers
// ============================================================================

#[tokio::test]
async fn s3_307_redirect_rate_limit_429_asset_kind_conflict_shared_dedup_and_remaining_blockers() {
    let h = TestHarness::start_with_max_upload(64 * 1024 * 1024).await;
    let (owner_id, owner_cookie) = h.create_user_with_cookie("edge_owner", "user", None).await;

    // 1. Upload identical bytes that thumbnail transcoding will produce as a ROM asset, then
    //    try uploading the same image as a thumbnail -> 409 conflict with friendly Chinese message!
    let png_bytes = hex::decode(PNG_1X1_A_HEX).unwrap();
    let img_1x1 = image::load_from_memory(&png_bytes).unwrap();
    let mut transcoded_webp = Vec::new();
    img_1x1
        .write_to(
            &mut std::io::Cursor::new(&mut transcoded_webp),
            image::ImageFormat::WebP,
        )
        .unwrap();
    let shared_rom_a = h
        .upload_rom_form(
            &owner_cookie,
            "shared_a.nes",
            transcoded_webp.clone(),
            "nes",
            "Shared Bytes A",
            false,
            None,
            None,
        )
        .await
        .json::<Value>()
        .await
        .unwrap();
    let rom_a_id = shared_rom_a["id"].as_i64().unwrap();
    let build_a_id = shared_rom_a["buildId"].as_i64().unwrap();
    let core_fp = shared_rom_a["coreArtifactFingerprint"]
        .as_str()
        .unwrap()
        .to_string();

    let kind_conflict_res = h
        .client
        .post(format!("{}/api/roms/{rom_a_id}/thumbnail", h.base_url))
        .header(header::COOKIE, &owner_cookie)
        .header(header::CONTENT_TYPE, "image/png")
        .body(png_bytes.clone())
        .send()
        .await
        .unwrap();
    assert_eq!(kind_conflict_res.status(), StatusCode::CONFLICT);
    assert_eq!(
        kind_conflict_res.json::<Value>().await.unwrap()["error"],
        json!("该图片内容与已有游戏文件重复，请换一张图片")
    );

    // 2. Upload second ROM with identical bytes (CAS deduplication), permanently delete second ROM,
    //    verify shared asset & blob remain intact and readable for first ROM!
    let shared_rom_b = h
        .upload_rom_form(
            &owner_cookie,
            "shared_b.nes",
            transcoded_webp.clone(),
            "nes",
            "Shared Bytes B",
            false,
            None,
            None,
        )
        .await
        .json::<Value>()
        .await
        .unwrap();
    let rom_b_id = shared_rom_b["id"].as_i64().unwrap();

    let del_b = h
        .client
        .delete(format!("{}/api/roms/{rom_b_id}?permanent=1", h.base_url))
        .header(header::COOKIE, &owner_cookie)
        .send()
        .await
        .unwrap();
    assert_eq!(del_b.status(), StatusCode::OK);

    let file_a_url = shared_rom_a["activeBuild"]["archives"][0]["url"]
        .as_str()
        .unwrap();
    let read_a = h
        .client
        .get(format!("{}{file_a_url}", h.base_url))
        .header(header::COOKIE, &owner_cookie)
        .send()
        .await
        .unwrap();
    assert_eq!(read_a.status(), StatusCode::OK);
    assert_eq!(read_a.bytes().await.unwrap().as_ref(), transcoded_webp);

    // 3. Remaining permanent-delete blockers: save_states, batch_build_refs, build_source_members, build_validation_runs
    let (save_id,): (i64,) = sqlx::query_as(
        "INSERT INTO save_states (
            user_id, rom_id, rom_build_id, build_fingerprint,
            core_artifact_fingerprint, content_manifest_sha256,
            slot, file_path, file_size
         )
         VALUES ($1, $2, $3, $4, $5, $6, 0, 'saves/test.state', 16)
         RETURNING id",
    )
    .bind(owner_id)
    .bind(rom_a_id)
    .bind(build_a_id)
    .bind("a".repeat(64))
    .bind(&core_fp)
    .bind("b".repeat(64))
    .fetch_one(h.pool())
    .await
    .unwrap();

    let blk_save = h
        .client
        .delete(format!("{}/api/roms/{rom_a_id}?permanent=1", h.base_url))
        .header(header::COOKIE, &owner_cookie)
        .send()
        .await
        .unwrap();
    assert_eq!(blk_save.status(), StatusCode::CONFLICT);
    assert_eq!(
        blk_save.json::<Value>().await.unwrap()["error"],
        json!("存在引用该构建的存档")
    );
    sqlx::query("DELETE FROM save_states WHERE id = $1")
        .bind(save_id)
        .execute(h.pool())
        .await
        .unwrap();

    sqlx::query(
        "INSERT INTO import_batches (id, owner_user_id, cold_source_sha256, manifest_sha256, status)
         VALUES ('blk-batch', $1, $2, $3, 'committed_private')",
    )
    .bind(owner_id)
    .bind("c".repeat(64))
    .bind("d".repeat(64))
    .execute(h.pool())
    .await
    .unwrap();

    sqlx::query(
        "INSERT INTO batch_build_refs (import_batch_id, rom_build_id) VALUES ('blk-batch', $1)",
    )
    .bind(build_a_id)
    .execute(h.pool())
    .await
    .unwrap();
    let blk_batch = h
        .client
        .delete(format!("{}/api/roms/{rom_a_id}?permanent=1", h.base_url))
        .header(header::COOKIE, &owner_cookie)
        .send()
        .await
        .unwrap();
    assert_eq!(blk_batch.status(), StatusCode::CONFLICT);
    assert_eq!(
        blk_batch.json::<Value>().await.unwrap()["error"],
        json!("存在引用该构建的导入批次")
    );
    sqlx::query("DELETE FROM batch_build_refs WHERE rom_build_id = $1")
        .bind(build_a_id)
        .execute(h.pool())
        .await
        .unwrap();

    sqlx::query(
        "INSERT INTO build_source_members (
            import_batch_id, rom_build_id, source_archive_path, member_name,
            member_role, member_order, member_size, crc32, sha256
         )
         VALUES ('blk-batch', $1, 'rom.zip', 'prg.rom', 'rom', 0, 16, '12345678', $2)",
    )
    .bind(build_a_id)
    .bind("e".repeat(64))
    .execute(h.pool())
    .await
    .unwrap();
    let blk_src = h
        .client
        .delete(format!("{}/api/roms/{rom_a_id}?permanent=1", h.base_url))
        .header(header::COOKIE, &owner_cookie)
        .send()
        .await
        .unwrap();
    assert_eq!(blk_src.status(), StatusCode::CONFLICT);
    assert_eq!(
        blk_src.json::<Value>().await.unwrap()["error"],
        json!("存在引用该构建的来源历史")
    );
    sqlx::query("DELETE FROM build_source_members WHERE rom_build_id = $1")
        .bind(build_a_id)
        .execute(h.pool())
        .await
        .unwrap();

    let (val_id,): (i64,) = sqlx::query_as(
        "INSERT INTO build_validation_runs (
            rom_build_id, browser_sha256, harness_version, core_artifact_fingerprint,
            result, acceptance
         )
         VALUES ($1, $2, 'v1', $3, 'passed', 'pending')
         RETURNING id",
    )
    .bind(build_a_id)
    .bind("f".repeat(64))
    .bind(&core_fp)
    .fetch_one(h.pool())
    .await
    .unwrap();
    let blk_val = h
        .client
        .delete(format!("{}/api/roms/{rom_a_id}?permanent=1", h.base_url))
        .header(header::COOKIE, &owner_cookie)
        .send()
        .await
        .unwrap();
    assert_eq!(blk_val.status(), StatusCode::CONFLICT);
    assert_eq!(
        blk_val.json::<Value>().await.unwrap()["error"],
        json!("存在引用该构建的验证历史")
    );
    sqlx::query("DELETE FROM build_validation_runs WHERE id = $1")
        .bind(val_id)
        .execute(h.pool())
        .await
        .unwrap();

    // 4. Mount router with S3BlobStore + upload rate limiter = 1 req/min to verify 307 Redirect & 429 Rate Limit!
    let s3_staging = TempDir::new().unwrap();
    let s3_store = S3BlobStore::with_temp_dir(
        S3Config {
            endpoint: "https://s3.example.invalid".to_string(),
            region: "auto".to_string(),
            bucket: "pa-bucket".to_string(),
            access_key: "ak-test".to_string(),
            secret_key: "sk-test-secret".to_string(),
            public_base_url: None,
            presign_ttl_secs: 900,
            force_path_style: true,
        },
        s3_staging.path(),
    )
    .unwrap();

    let mut s3_cfg = h.state.config().clone();
    s3_cfg.rate_limit_upload_per_min = 1;
    let s3_state = AppState::new(s3_cfg, h.pool().clone(), Arc::new(s3_store));
    let s3_app = Router::new()
        .merge(pa_server::routes::roms_list::router())
        .merge(pa_server::routes::roms_builds::router())
        .with_state(s3_state);
    let s3_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let s3_addr = s3_listener.local_addr().unwrap();
    let s3_handle = tokio::spawn(async move {
        let _ = axum::serve(s3_listener, s3_app).await;
    });

    // S3 307 Temporary Redirect with SigV4 presigned Location header!
    let redirect_res = h
        .client
        .get(format!("http://{s3_addr}{file_a_url}"))
        .header(header::COOKIE, &owner_cookie)
        .send()
        .await
        .unwrap();
    assert_eq!(redirect_res.status(), StatusCode::TEMPORARY_REDIRECT);
    let loc = redirect_res
        .headers()
        .get(header::LOCATION)
        .unwrap()
        .to_str()
        .unwrap();
    assert!(
        loc.contains("X-Amz-Signature="),
        "expected SigV4 presigned redirect URL, got {loc}"
    );

    // Rate limit 429 on second upload attempt within 1 minute
    let first_attempt = h
        .client
        .post(format!("http://{s3_addr}/api/roms/upload"))
        .header(header::COOKIE, &owner_cookie)
        .send()
        .await
        .unwrap();
    assert_eq!(first_attempt.status(), StatusCode::BAD_REQUEST); // consumed 1 token

    let second_attempt = h
        .client
        .post(format!("http://{s3_addr}/api/roms/upload"))
        .header(header::COOKIE, &owner_cookie)
        .send()
        .await
        .unwrap();
    assert_eq!(second_attempt.status(), StatusCode::TOO_MANY_REQUESTS);
    assert!(second_attempt.headers().contains_key(header::RETRY_AFTER));
    assert_eq!(
        second_attempt.json::<Value>().await.unwrap()["error"],
        json!("请求过于频繁，请稍后再试")
    );

    s3_handle.abort();
    h.cleanup().await;
}

// ============================================================================
// 7. GET /api/roms/{id} Detail, GET /api/roms/{id}/thumbnail/{sha}, & Case-Insensitive ?platform=
// ============================================================================

#[tokio::test]
async fn rom_detail_endpoint_thumbnail_sha_route_and_case_insensitive_platform_filter() {
    let h = TestHarness::start_with_max_upload(64 * 1024 * 1024).await;
    h.set_setting("allowUserPublicUpload", "1").await;

    let (_owner_id, owner_cookie) = h
        .create_user_with_cookie("detail_owner", "user", None)
        .await;
    let (_stranger_id, stranger_cookie) = h
        .create_user_with_cookie("detail_stranger", "user", None)
        .await;
    let (_admin_id, admin_cookie) = h
        .create_user_with_cookie("detail_admin", "admin", None)
        .await;

    let priv_rom: Value = h
        .upload_rom_form(
            &owner_cookie,
            "secret_stage.nes",
            b"NES\x1aPRIVATE_STAGE_DATA".to_vec(),
            "nes",
            "隐藏关卡私密版",
            false,
            None,
            None,
        )
        .await
        .json()
        .await
        .unwrap();
    let priv_id = priv_rom["id"].as_i64().unwrap();

    let pub_rom: Value = h
        .upload_rom_form(
            &owner_cookie,
            "rockman2.nes",
            b"NES\x1aROCKMAN2_PUBLIC_DATA".to_vec(),
            "nes",
            "洛克人 2",
            true,
            None,
            None,
        )
        .await
        .json()
        .await
        .unwrap();
    let pub_id = pub_rom["id"].as_i64().unwrap();

    // 1. Private ROM detail auth: anonymous -> 401, stranger -> 403, owner -> 200, admin -> 200
    let anon_priv = h
        .client
        .get(format!("{}/api/roms/{priv_id}", h.base_url))
        .send()
        .await
        .unwrap();
    assert_eq!(anon_priv.status(), StatusCode::UNAUTHORIZED);

    let stranger_priv = h
        .client
        .get(format!("{}/api/roms/{priv_id}", h.base_url))
        .header(header::COOKIE, &stranger_cookie)
        .send()
        .await
        .unwrap();
    assert_eq!(stranger_priv.status(), StatusCode::FORBIDDEN);

    let owner_priv: Value = h
        .client
        .get(format!("{}/api/roms/{priv_id}", h.base_url))
        .header(header::COOKIE, &owner_cookie)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(owner_priv["id"], priv_id);
    assert_eq!(owner_priv["title"], "隐藏关卡私密版");
    assert_eq!(owner_priv["owner"]["username"], "detail_owner");

    let admin_priv = h
        .client
        .get(format!("{}/api/roms/{priv_id}", h.base_url))
        .header(header::COOKIE, &admin_cookie)
        .send()
        .await
        .unwrap();
    assert_eq!(admin_priv.status(), StatusCode::OK);

    // 2. Public ROM detail accessible anonymously + attach thumbnail and fetch via /api/roms/{id}/thumbnail/{sha}
    let png_bytes = make_test_png(2, 2, 33);
    let thumb_up = h
        .client
        .post(format!("{}/api/roms/{pub_id}/thumbnail", h.base_url))
        .header(header::COOKIE, &owner_cookie)
        .header(header::CONTENT_TYPE, "image/png")
        .body(png_bytes.clone())
        .send()
        .await
        .unwrap();
    assert_eq!(thumb_up.status(), StatusCode::OK);
    let thumb_up_json: Value = thumb_up.json().await.unwrap();
    let png_sha = thumb_up_json["thumbnailUrl"]
        .as_str()
        .unwrap()
        .split("?v=")
        .nth(1)
        .unwrap()
        .to_string();

    let anon_pub: Value = h
        .client
        .get(format!("{}/api/roms/{pub_id}", h.base_url))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(anon_pub["id"], pub_id);
    assert_eq!(anon_pub["isPublic"], true);
    assert!(anon_pub["activeBuild"]["id"].as_i64().is_some());

    let by_sha_res = h
        .client
        .get(format!(
            "{}/api/roms/{pub_id}/thumbnail/{png_sha}",
            h.base_url
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(by_sha_res.status(), StatusCode::OK);
    assert_eq!(
        by_sha_res.headers().get(header::CONTENT_TYPE).unwrap(),
        "image/webp"
    );
    assert_eq!(
        by_sha_res.headers().get(header::ETAG).unwrap(),
        &format!("\"{png_sha}\"")
    );
    let body_bytes = by_sha_res.bytes().await.unwrap();
    assert_eq!(&body_bytes[..4], b"RIFF");
    assert_eq!(&body_bytes[8..12], b"WEBP");

    let by_sha_304 = h
        .client
        .get(format!(
            "{}/api/roms/{pub_id}/thumbnail/{png_sha}",
            h.base_url
        ))
        .header(header::IF_NONE_MATCH, format!("\"{png_sha}\""))
        .send()
        .await
        .unwrap();
    assert_eq!(by_sha_304.status(), StatusCode::NOT_MODIFIED);

    let wrong_sha = "0".repeat(64);
    let by_wrong_sha = h
        .client
        .get(format!(
            "{}/api/roms/{pub_id}/thumbnail/{wrong_sha}",
            h.base_url
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(by_wrong_sha.status(), StatusCode::NOT_FOUND);

    // 3. Case-insensitive ?platform=NES filter on GET /api/roms/public
    let upper_plat: Value = h
        .client
        .get(format!("{}/api/roms/public?platform=NES", h.base_url))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let matched_ids: Vec<i64> = upper_plat["roms"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["id"].as_i64().unwrap())
        .collect();
    assert_eq!(matched_ids, vec![pub_id]);

    h.cleanup().await;
}

// ============================================================================
// 8. Upload Conflicts, Validation, Quota, Takedown, Split Authz, Concurrent Writes & GC
// ============================================================================

#[tokio::test]
async fn upload_conflicts_validation_security_headers_and_chinese_names() {
    let h = TestHarness::start_with_max_upload(8 * 1024 * 1024).await;
    h.set_setting("allowUserPublicUpload", "1").await;

    let (_u_id, user_cookie) = h.create_user_with_cookie("up_user", "user", None).await;

    // 1. Different Chinese names with identical ASCII digits never collide
    let k1 = h
        .upload_rom_form(
            &user_cookie,
            "拳皇97风云再起.zip",
            make_test_zip("k1.rom", b"KOF97_FENGYUN"),
            "arcade",
            "拳皇97风云再起",
            true,
            None,
            None,
        )
        .await;
    assert_eq!(k1.status(), StatusCode::OK);
    let k1_json: Value = k1.json().await.unwrap();

    let k2 = h
        .upload_rom_form(
            &user_cookie,
            "拳皇97大蛇版.zip",
            make_test_zip("k2.rom", b"KOF97_OROCHI"),
            "arcade",
            "拳皇97大蛇版",
            true,
            None,
            None,
        )
        .await;
    assert_eq!(k2.status(), StatusCode::OK);
    let k2_json: Value = k2.json().await.unwrap();
    assert_ne!(k1_json["id"], k2_json["id"]);
    assert_ne!(k1_json["setNameNormalized"], k2_json["setNameNormalized"]);

    // 2. Client Content-Type is ignored; download forces octet-stream + nosniff + attachment + filename*
    let evil_form = Form::new()
        .text("platform", "nes")
        .text("title", "XSS Test")
        .text("isPublic", "true")
        .part(
            "file",
            Part::bytes(b"<script>alert(1)</script>".to_vec())
                .file_name("超级马里奥.nes")
                .mime_str("text/html; charset=utf-8")
                .unwrap(),
        );
    let evil_up = h
        .client
        .post(format!("{}/api/roms/upload", h.base_url))
        .header(header::COOKIE, &user_cookie)
        .multipart(evil_form)
        .send()
        .await
        .unwrap();
    assert_eq!(evil_up.status(), StatusCode::OK);
    let evil_rom: Value = evil_up.json().await.unwrap();
    let evil_url = evil_rom["activeBuild"]["archives"][0]["url"]
        .as_str()
        .unwrap();
    let evil_dl = h
        .client
        .get(format!("{}{evil_url}", h.base_url))
        .header(header::COOKIE, &user_cookie)
        .send()
        .await
        .unwrap();
    assert_eq!(evil_dl.status(), StatusCode::OK);
    assert_eq!(
        evil_dl.headers().get(header::CONTENT_TYPE).unwrap(),
        "application/octet-stream"
    );
    assert_eq!(
        evil_dl
            .headers()
            .get(header::X_CONTENT_TYPE_OPTIONS)
            .unwrap(),
        "nosniff"
    );
    let cd = evil_dl
        .headers()
        .get(header::CONTENT_DISPOSITION)
        .unwrap()
        .to_str()
        .unwrap();
    assert!(cd.starts_with("attachment;"), "got {cd}");
    assert!(cd.contains("filename*=UTF-8''"), "got {cd}");

    // 3. Reject empty file, wrong extension, fake ZIP, overlong filename, multiple files, late onConflict
    let empty_res = h
        .upload_rom_form(
            &user_cookie,
            "empty.nes",
            Vec::new(),
            "nes",
            "Empty",
            false,
            None,
            None,
        )
        .await;
    assert_eq!(empty_res.status(), StatusCode::BAD_REQUEST);

    let wrong_ext = h
        .upload_rom_form(
            &user_cookie,
            "notes.txt",
            b"hello".to_vec(),
            "nes",
            "Notes",
            false,
            None,
            None,
        )
        .await;
    assert_eq!(wrong_ext.status(), StatusCode::BAD_REQUEST);

    let fake_zip = h
        .upload_rom_form(
            &user_cookie,
            "bomb.zip",
            b"NOT_A_ZIP_AT_ALL".to_vec(),
            "arcade",
            "FakeZip",
            false,
            None,
            None,
        )
        .await;
    assert_eq!(fake_zip.status(), StatusCode::BAD_REQUEST);

    let long_name = format!("{}.nes", "a".repeat(300));
    let long_res = h
        .upload_rom_form(
            &user_cookie,
            &long_name,
            b"DATA".to_vec(),
            "nes",
            "ok",
            false,
            None,
            None,
        )
        .await;
    assert_eq!(long_res.status(), StatusCode::BAD_REQUEST);

    let multi_file_form = Form::new()
        .text("platform", "nes")
        .part("file", Part::bytes(b"ONE".to_vec()).file_name("one.nes"))
        .part("file", Part::bytes(b"TWO".to_vec()).file_name("two.nes"));
    let multi_res = h
        .client
        .post(format!("{}/api/roms/upload", h.base_url))
        .header(header::COOKIE, &user_cookie)
        .multipart(multi_file_form)
        .send()
        .await
        .unwrap();
    assert_eq!(multi_res.status(), StatusCode::BAD_REQUEST);

    let late_conflict_form = Form::new()
        .part(
            "file",
            Part::bytes(b"ONE".to_vec()).file_name("late_oc.nes"),
        )
        .text("onConflict", "rename")
        .text("platform", "nes");
    let late_res = h
        .client
        .post(format!("{}/api/roms/upload", h.base_url))
        .header(header::COOKIE, &user_cookie)
        .multipart(late_conflict_form)
        .send()
        .await
        .unwrap();
    assert_eq!(late_res.status(), StatusCode::BAD_REQUEST);

    // 4. onConflict: ask (409 rom_exists), overwrite (preserves isPublic), rename (new game)
    let orig: Value = h
        .upload_rom_form(
            &user_cookie,
            "dup.nes",
            b"DUP_V1".to_vec(),
            "nes",
            "Original Dup",
            true,
            None,
            None,
        )
        .await
        .json()
        .await
        .unwrap();
    let orig_id = orig["id"].as_i64().unwrap();

    let ask_res = h
        .upload_rom_form_with_conflict(
            &user_cookie,
            "dup.nes",
            b"DUP_V2".to_vec(),
            "nes",
            "Conflict Dup",
            false,
            None,
            None,
            Some("ask"),
        )
        .await;
    assert_eq!(ask_res.status(), StatusCode::CONFLICT);
    let ask_body: Value = ask_res.json().await.unwrap();
    assert_eq!(ask_body["code"], json!("rom_exists"));
    assert_eq!(ask_body["existing"]["id"], json!(orig_id));
    assert_eq!(ask_body["existing"]["isPublic"], json!(true));

    // Overwrite without passing isPublic preserves isPublic=true
    let ow_form = Form::new()
        .text("onConflict", "overwrite")
        .text("platform", "nes")
        .text("title", "Overwritten Dup")
        .part("file", Part::bytes(b"DUP_V2".to_vec()).file_name("dup.nes"));
    let ow_res = h
        .client
        .post(format!("{}/api/roms/upload", h.base_url))
        .header(header::COOKIE, &user_cookie)
        .multipart(ow_form)
        .send()
        .await
        .unwrap();
    assert_eq!(ow_res.status(), StatusCode::OK);
    let ow_body: Value = ow_res.json().await.unwrap();
    assert_eq!(ow_body["id"], json!(orig_id));
    assert_eq!(ow_body["isPublic"], json!(true));

    let ren_res = h
        .upload_rom_form_with_conflict(
            &user_cookie,
            "dup.nes",
            b"DUP_V3".to_vec(),
            "nes",
            "Renamed Dup",
            false,
            None,
            None,
            Some("rename"),
        )
        .await;
    assert_eq!(ren_res.status(), StatusCode::OK);
    let ren_body: Value = ren_res.json().await.unwrap();
    assert_ne!(ren_body["id"], json!(orig_id));

    // 5. Uploading same name as trashed game creates a NEW game (no resurrection), restoring old returns 409 rom_exists
    h.client
        .delete(format!("{}/api/roms/{orig_id}", h.base_url))
        .header(header::COOKIE, &user_cookie)
        .send()
        .await
        .unwrap();
    let fresh_res = h
        .upload_rom_form(
            &user_cookie,
            "dup.nes",
            b"DUP_V4_FRESH".to_vec(),
            "nes",
            "Fresh Dup",
            false,
            None,
            None,
        )
        .await;
    assert_eq!(fresh_res.status(), StatusCode::OK);
    let fresh_body: Value = fresh_res.json().await.unwrap();
    assert_ne!(fresh_body["id"], json!(orig_id));

    let restore_conflict = h
        .client
        .post(format!("{}/api/roms/{orig_id}/restore", h.base_url))
        .header(header::COOKIE, &user_cookie)
        .send()
        .await
        .unwrap();
    assert_eq!(restore_conflict.status(), StatusCode::CONFLICT);
    let rc_body: Value = restore_conflict.json().await.unwrap();
    assert_eq!(rc_body["code"], json!("rom_exists"));

    // 6. Malformed JSON on PATCH /api/roms/{id} returns 400
    let bad_patch = h
        .client
        .patch(format!("{}/api/roms/{}", h.base_url, fresh_body["id"]))
        .header(header::COOKIE, &user_cookie)
        .header(header::CONTENT_TYPE, "application/json")
        .body("{not-valid-json")
        .send()
        .await
        .unwrap();
    assert_eq!(bad_patch.status(), StatusCode::BAD_REQUEST);

    h.cleanup().await;
}

#[tokio::test]
async fn unified_quota_covers_old_builds_covers_trash_concurrent_uploads_and_thumbnail_resize() {
    let h = TestHarness::start_with_max_upload(8 * 1024 * 1024).await;
    let (user_id, user_cookie) = h
        .create_user_with_cookie("q_user", "user", Some(200_000))
        .await;

    // Upload 900 B ROM, overwrite with 16 B ROM -> old build still retained so used_bytes == 916 B!
    let r1: Value = h
        .upload_rom_form(
            &user_cookie,
            "same.nes",
            vec![0xAA; 900],
            "nes",
            "Same v1",
            false,
            None,
            None,
        )
        .await
        .json()
        .await
        .unwrap();
    let r1_id = r1["id"].as_i64().unwrap();

    let r2 = h
        .upload_rom_form_with_conflict(
            &user_cookie,
            "same.nes",
            vec![0xBB; 16],
            "nes",
            "Same v2",
            false,
            None,
            None,
            Some("overwrite"),
        )
        .await;
    assert_eq!(r2.status(), StatusCode::OK);

    let used_after_overwrite: i64 =
        sqlx::query_scalar("SELECT used_bytes FROM users WHERE id = $1")
            .bind(user_id)
            .fetch_one(h.pool())
            .await
            .unwrap();
    assert_eq!(used_after_overwrite, 916);

    // Upload 1200x800 PNG cover -> transcoded to <=640 wide WebP & counted in used_bytes!
    let big_png = make_test_png(1200, 800, 42);
    let thumb_res = h
        .client
        .post(format!("{}/api/roms/{r1_id}/thumbnail", h.base_url))
        .header(header::COOKIE, &user_cookie)
        .header(header::CONTENT_TYPE, "image/png")
        .body(big_png)
        .send()
        .await
        .unwrap();
    assert_eq!(thumb_res.status(), StatusCode::OK);
    let thumb_json: Value = thumb_res.json().await.unwrap();
    let thumb_url = thumb_json["thumbnailUrl"].as_str().unwrap();

    let thumb_dl = h
        .client
        .get(format!("{}{thumb_url}", h.base_url))
        .header(header::COOKIE, &user_cookie)
        .send()
        .await
        .unwrap();
    assert_eq!(
        thumb_dl.headers().get(header::CONTENT_TYPE).unwrap(),
        "image/webp"
    );
    let thumb_bytes = thumb_dl.bytes().await.unwrap();
    let decoded = image::load_from_memory(&thumb_bytes).unwrap();
    assert!(decoded.width() <= 640);
    assert!(decoded.height() <= 640);

    let expected_used = 916 + thumb_bytes.len() as i64;
    let used_after_thumb: i64 = sqlx::query_scalar("SELECT used_bytes FROM users WHERE id = $1")
        .bind(user_id)
        .fetch_one(h.pool())
        .await
        .unwrap();
    assert_eq!(used_after_thumb, expected_used);

    // Soft delete -> trash still counts toward quota!
    h.client
        .delete(format!("{}/api/roms/{r1_id}", h.base_url))
        .header(header::COOKIE, &user_cookie)
        .send()
        .await
        .unwrap();
    let used_in_trash: i64 = sqlx::query_scalar("SELECT used_bytes FROM users WHERE id = $1")
        .bind(user_id)
        .fetch_one(h.pool())
        .await
        .unwrap();
    assert_eq!(used_in_trash, expected_used);

    // Calibration corrects drift
    sqlx::query("UPDATE users SET used_bytes = 0 WHERE id = $1")
        .bind(user_id)
        .execute(h.pool())
        .await
        .unwrap();
    let fixed_rows = pa_storage::calibrate_all_users_used_bytes(h.pool())
        .await
        .unwrap();
    assert_eq!(fixed_rows, 1);
    let calibrated: i64 = sqlx::query_scalar("SELECT used_bytes FROM users WHERE id = $1")
        .bind(user_id)
        .fetch_one(h.pool())
        .await
        .unwrap();
    assert_eq!(calibrated, expected_used);

    // 8 concurrent uploads from 8 different users all succeed with zero 503s!
    let mut handles = Vec::new();
    for i in 0..8 {
        let (_, cookie) = h
            .create_user_with_cookie(&format!("conc_u_{i}"), "user", None)
            .await;
        let client = h.client.clone();
        let base_url = h.base_url.clone();
        handles.push(tokio::spawn(async move {
            let form = Form::new().text("platform", "nes").part(
                "file",
                Part::bytes(vec![i as u8; 1024]).file_name(format!("c_{i}.nes")),
            );
            client
                .post(format!("{base_url}/api/roms/upload"))
                .header(header::COOKIE, cookie)
                .multipart(form)
                .send()
                .await
                .unwrap()
                .status()
        }));
    }
    for jh in handles {
        assert_eq!(jh.await.unwrap(), StatusCode::OK);
    }

    h.cleanup().await;
}

#[tokio::test]
async fn admin_takedown_force_delete_and_variant_split_room_host_authz() {
    let h = TestHarness::start_with_max_upload(8 * 1024 * 1024).await;
    h.set_setting("allowUserPublicUpload", "1").await;
    h.set_setting("guestPlayEnabled", "1").await;

    let (alice_id, alice_cookie) = h.create_user_with_cookie("alice_auth", "user", None).await;
    let (bob_id, bob_cookie) = h.create_user_with_cookie("bob_auth", "user", None).await;
    let (_admin_id, admin_cookie) = h.create_user_with_cookie("admin_auth", "admin", None).await;

    // 1. Alice uploads public parent ROM
    let parent_rom: Value = h
        .upload_rom_form(
            &alice_cookie,
            "alice_pub.zip",
            make_test_zip("alice.rom", b"ALICE_PUBLIC_ROM_SECRET"),
            "arcade",
            "Alice Public",
            true,
            None,
            None,
        )
        .await
        .json()
        .await
        .unwrap();
    let parent_id = parent_rom["id"].as_i64().unwrap();
    let parent_build_id = parent_rom["buildId"].as_i64().unwrap();

    // 2. Bob CANNOT attach a variant under Alice's game (403)
    let bob_variant = h
        .upload_rom_form(
            &bob_cookie,
            "bob_hijack.zip",
            make_test_zip("bob.rom", b"BOB_HIJACK"),
            "arcade",
            "Bob Hijack",
            true,
            Some(parent_id),
            Some("hack"),
        )
        .await;
    assert_eq!(bob_variant.status(), StatusCode::FORBIDDEN);

    // 3. Admin creates split variant under Alice's game; when Alice turns parent private,
    //    Bob and guest CANNOT download parent archive via ?forBuild=adminVariant!
    let admin_variant: Value = h
        .upload_rom_form(
            &admin_cookie,
            "admin_var.zip",
            make_test_zip("adm.rom", b"ADMIN_VAR"),
            "arcade",
            "Admin Var",
            true,
            Some(parent_id),
            Some("alt"),
        )
        .await
        .json()
        .await
        .unwrap();
    let admin_var_build_id = admin_variant["buildId"].as_i64().unwrap();
    let split_parent_url = admin_variant["activeBuild"]["archives"][0]["url"]
        .as_str()
        .unwrap()
        .to_string();

    // Bob opens a room on Alice's public ROM
    sqlx::query(
        "INSERT INTO rooms (code, host_user_id, rom_id, rom_build_id, name, is_public, allow_play, status)
         VALUES ('BOBRM1', $1, $2, $3, 'Bob Room', TRUE, TRUE, 1)",
    )
    .bind(bob_id)
    .bind(parent_id)
    .bind(parent_build_id)
    .execute(h.pool())
    .await
    .unwrap();

    // Alice turns ROM private -> Bob loses room-host read AND split-parent download!
    h.client
        .patch(format!("{}/api/roms/{parent_id}", h.base_url))
        .header(header::COOKIE, &alice_cookie)
        .json(&json!({ "isPublic": false }))
        .send()
        .await
        .unwrap();

    let bob_room_read = h
        .client
        .get(format!("{}/api/rom-builds/{parent_build_id}", h.base_url))
        .header(header::COOKIE, &bob_cookie)
        .send()
        .await
        .unwrap();
    assert_eq!(bob_room_read.status(), StatusCode::FORBIDDEN);

    let bob_split_dl = h
        .client
        .get(format!("{}{split_parent_url}", h.base_url))
        .header(header::COOKIE, &bob_cookie)
        .send()
        .await
        .unwrap();
    assert_eq!(bob_split_dl.status(), StatusCode::FORBIDDEN);

    let guest_split_dl = h
        .client
        .get(format!("{}{split_parent_url}", h.base_url))
        .send()
        .await
        .unwrap();
    assert_eq!(guest_split_dl.status(), StatusCode::UNAUTHORIZED);

    // Build metadata for split variant hides parent archive from Bob
    let bob_var_meta: Value = h
        .client
        .get(format!(
            "{}/api/rom-builds/{admin_var_build_id}",
            h.base_url
        ))
        .header(header::COOKIE, &bob_cookie)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let archives = bob_var_meta["build"]["archives"].as_array().unwrap();
    assert!(
        archives
            .iter()
            .all(|a| a["buildId"].as_i64() != Some(parent_build_id))
    );

    // 4. Admin takedown of Alice's game: closes room, marks removedByAdminAt, blocks Alice restore (403 removed_by_admin), allows admin restore!
    let td_rom: Value = h
        .upload_rom_form(
            &alice_cookie,
            "takedown_me.nes",
            b"BAD_CONTENT".to_vec(),
            "nes",
            "Bad Game",
            true,
            None,
            None,
        )
        .await
        .json()
        .await
        .unwrap();
    let td_id = td_rom["id"].as_i64().unwrap();
    let td_build_id = td_rom["buildId"].as_i64().unwrap();

    sqlx::query(
        "INSERT INTO rooms (code, host_user_id, rom_id, rom_build_id, name, is_public, allow_play, status)
         VALUES ('TDRM01', $1, $2, $3, 'TD Room', TRUE, TRUE, 1)",
    )
    .bind(alice_id)
    .bind(td_id)
    .bind(td_build_id)
    .execute(h.pool())
    .await
    .unwrap();

    let mut close_rx = h.state.subscribe_room_close("TDRM01");
    let td_res: Value = h
        .client
        .delete(format!("{}/api/roms/{td_id}", h.base_url))
        .header(header::COOKIE, &admin_cookie)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(td_res["takenDown"], json!(true));
    assert!(
        close_rx.try_recv().is_ok(),
        "room close signal must be sent on takedown"
    );

    let alice_restore = h
        .client
        .post(format!("{}/api/roms/{td_id}/restore", h.base_url))
        .header(header::COOKIE, &alice_cookie)
        .send()
        .await
        .unwrap();
    assert_eq!(alice_restore.status(), StatusCode::FORBIDDEN);
    assert_eq!(
        alice_restore.json::<Value>().await.unwrap()["code"],
        json!("removed_by_admin")
    );

    let admin_restore = h
        .client
        .post(format!("{}/api/roms/{td_id}/restore", h.base_url))
        .header(header::COOKIE, &admin_cookie)
        .send()
        .await
        .unwrap();
    assert_eq!(admin_restore.status(), StatusCode::OK);

    // 5. Admin permanent delete automatically cleans up associated rooms & save_states
    let save_key = format!("saves/{alice_id}/fp_td/slot_0.state");
    h.state
        .blob_store()
        .put_keyed_bytes(&save_key, Bytes::from_static(b"SAVE_DATA"), None)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO save_states (user_id, rom_id, rom_build_id, build_fingerprint, core_artifact_fingerprint, content_manifest_sha256, slot, file_path, file_size)
         VALUES ($1, $2, $3, $4, $5, $6, 0, $7, 9)",
    )
    .bind(alice_id)
    .bind(td_id)
    .bind(td_build_id)
    .bind("1".repeat(64))
    .bind("2".repeat(64))
    .bind("3".repeat(64))
    .bind(&save_key)
    .execute(h.pool())
    .await
    .unwrap();

    let alice_perm = h
        .client
        .delete(format!("{}/api/roms/{td_id}?permanent=1", h.base_url))
        .header(header::COOKIE, &alice_cookie)
        .send()
        .await
        .unwrap();
    assert_eq!(alice_perm.status(), StatusCode::CONFLICT);

    let admin_perm = h
        .client
        .delete(format!("{}/api/roms/{td_id}?permanent=1", h.base_url))
        .header(header::COOKIE, &admin_cookie)
        .send()
        .await
        .unwrap();
    assert_eq!(admin_perm.status(), StatusCode::OK);
    assert!(
        !h.state.blob_store().key_exists(&save_key).await.unwrap(),
        "admin permanent delete should remove save state file"
    );

    // 6. Trash list exposes removedByAdminAt for admin-takedown games
    let td2_res = h
        .upload_rom_form(
            &alice_cookie,
            "takedown2.nes",
            b"TD2_CONTENT".to_vec(),
            "nes",
            "Takedown Trash View",
            true,
            None,
            None,
        )
        .await;
    assert_eq!(td2_res.status(), StatusCode::OK);
    let td2_id = td2_res.json::<Value>().await.unwrap()["id"]
        .as_i64()
        .unwrap();
    let admin_td2 = h
        .client
        .delete(format!("{}/api/roms/{td2_id}", h.base_url))
        .header(header::COOKIE, &admin_cookie)
        .send()
        .await
        .unwrap();
    assert_eq!(admin_td2.status(), StatusCode::OK);
    let trash_body: Value = h
        .client
        .get(format!("{}/api/roms/trash", h.base_url))
        .header(header::COOKIE, &alice_cookie)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let trash_item = trash_body["roms"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["id"].as_i64() == Some(td2_id))
        .expect("taken-down ROM visible in owner's trash");
    assert!(
        trash_item["removedByAdminAt"].is_string(),
        "trash view must include removedByAdminAt: {trash_item}"
    );

    // 7. Soft-deleted save (status = 0) must NOT block owner permanent ROM delete
    let soft_res = h
        .upload_rom_form(
            &alice_cookie,
            "softsave.nes",
            b"SOFT_SAVE_CONTENT".to_vec(),
            "nes",
            "Soft Save Delete Test",
            false,
            None,
            None,
        )
        .await;
    assert_eq!(soft_res.status(), StatusCode::OK);
    let soft_json: Value = soft_res.json().await.unwrap();
    let soft_rom_id = soft_json["id"].as_i64().unwrap();
    let soft_build_id = soft_json["activeBuildId"].as_i64().unwrap();
    let soft_save_key = format!("saves/{alice_id}/fp_soft/slot_0.state");
    h.state
        .blob_store()
        .put_keyed_bytes(&soft_save_key, Bytes::from_static(b"TOMBSTONE"), None)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO save_states (user_id, rom_id, rom_build_id, build_fingerprint, core_artifact_fingerprint, content_manifest_sha256, slot, file_path, file_size, status)
         VALUES ($1, $2, $3, $4, $5, $6, 0, $7, 9, 0)",
    )
    .bind(alice_id)
    .bind(soft_rom_id)
    .bind(soft_build_id)
    .bind("4".repeat(64))
    .bind("5".repeat(64))
    .bind("6".repeat(64))
    .bind(&soft_save_key)
    .execute(h.pool())
    .await
    .unwrap();
    let owner_perm_ok = h
        .client
        .delete(format!("{}/api/roms/{soft_rom_id}?permanent=1", h.base_url))
        .header(header::COOKIE, &alice_cookie)
        .send()
        .await
        .unwrap();
    assert_eq!(owner_perm_ok.status(), StatusCode::OK);
    assert!(
        !h.state
            .blob_store()
            .key_exists(&soft_save_key)
            .await
            .unwrap(),
        "soft-deleted save tombstone file should be cleaned after permanent delete"
    );

    h.cleanup().await;
}

#[tokio::test]
async fn rejects_small_zip_bomb_and_handles_quoted_multipart_filename() {
    let h = TestHarness::start_with_max_upload(8 * 1024 * 1024).await;
    let (_user_id, user_cookie) = h
        .create_user_with_cookie("zip_quote_user", "user", None)
        .await;

    let mut cursor = std::io::Cursor::new(Vec::new());
    {
        let mut writer = zip::ZipWriter::new(&mut cursor);
        let opts = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated);
        writer.start_file("zero.bin", opts).unwrap();
        std::io::Write::write_all(&mut writer, &vec![0u8; 1024 * 1024]).unwrap();
        writer.finish().unwrap();
    }
    let bomb_zip = cursor.into_inner();
    let bomb_res = h
        .upload_rom_form(
            &user_cookie,
            "small_bomb.zip",
            bomb_zip,
            "arcade",
            "SmallBomb",
            false,
            None,
            None,
        )
        .await;
    assert_eq!(bomb_res.status(), StatusCode::BAD_REQUEST);
    let bomb_json: Value = bomb_res.json().await.unwrap();
    assert!(
        bomb_json["error"]
            .as_str()
            .unwrap_or("")
            .contains("解压比例异常"),
        "expected zip bomb rejection, got {bomb_json}"
    );

    let q_res = h
        .upload_rom_form(
            &user_cookie,
            "quote%22name.nes",
            b"NES\x1a\x01\x00QUOTE".to_vec(),
            "nes",
            "QuoteTest",
            false,
            None,
            None,
        )
        .await;
    assert_eq!(q_res.status(), StatusCode::OK);
    let q_json: Value = q_res.json().await.unwrap();
    let q_build_id = q_json["activeBuildId"].as_i64().unwrap();
    let q_stored_name = q_json["activeBuild"]["archives"][0]["fileName"]
        .as_str()
        .unwrap();
    assert_eq!(q_stored_name, "quote\"name.nes");

    let q_dl = h
        .client
        .get(format!(
            "{}/api/rom-builds/{q_build_id}/file/quote%22name.nes",
            h.base_url
        ))
        .header(header::COOKIE, &user_cookie)
        .send()
        .await
        .unwrap();
    assert_eq!(q_dl.status(), StatusCode::OK);
    let q_cd = q_dl
        .headers()
        .get(header::CONTENT_DISPOSITION)
        .unwrap()
        .to_str()
        .unwrap();
    assert!(
        q_cd.contains("filename*=UTF-8''quote%22name.nes"),
        "unexpected Content-Disposition: {q_cd}"
    );
    assert!(
        !q_cd.contains("%2522"),
        "filename* must not double-encode %22: {q_cd}"
    );

    let mix_res = h
        .upload_rom_form(
            &user_cookie,
            "a%22b%20c.nes",
            b"NES\x1a\x01\x00MIXED".to_vec(),
            "nes",
            "MixedTest",
            false,
            None,
            None,
        )
        .await;
    assert_eq!(mix_res.status(), StatusCode::OK);
    let mix_json: Value = mix_res.json().await.unwrap();
    assert_eq!(
        mix_json["activeBuild"]["archives"][0]["fileName"],
        "a\"b%20c.nes"
    );

    let crlf_res = h
        .upload_rom_form(
            &user_cookie,
            "bad%0D%0Aname.nes",
            b"NES\x1a\x01\x00CRLF".to_vec(),
            "nes",
            "BadCrlf",
            false,
            None,
            None,
        )
        .await;
    assert_eq!(crlf_res.status(), StatusCode::BAD_REQUEST);

    h.cleanup().await;
}
