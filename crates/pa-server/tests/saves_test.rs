use std::net::SocketAddr;
use std::sync::Arc;

use base64::Engine;
use bytes::Bytes;
use http::StatusCode;
use pa_core::canonical::sha256_hex;
use pa_server::auth::create_session;
use pa_server::build_app;
use pa_server::config::ServerConfig;
use pa_server::cookie::SESSION_COOKIE_NAME;
use pa_server::routes::saves::{MAX_THUMBNAIL_BYTES, SRAM_SLOT, parse_build_id, parse_save_slot};
use pa_server::state::{AppState, AuthenticatedUser};
use pa_storage::{BlobStore, LocalFsBlobStore, connect_pool, ensure_asset_record, run_migrations};
use rand::RngCore;
use serde_json::{Value, json};
use sqlx::PgPool;
use tempfile::TempDir;
use tokio::net::TcpListener;
use tokio::task::JoinHandle;
use url::Url;

const SAMPLE_PNG_BASE64: &str =
    "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII=";

fn sample_png_bytes() -> Vec<u8> {
    base64::engine::general_purpose::STANDARD
        .decode(SAMPLE_PNG_BASE64)
        .expect("decode 1x1 PNG")
}

struct SeededRomBuild {
    rom_id: i64,
    build_id: i64,
    build_fingerprint: String,
    core_artifact_fingerprint: String,
    content_manifest_sha256: String,
}

struct SeededUser {
    user: AuthenticatedUser,
    cookie_header: String,
}

struct TestHarness {
    admin_url: String,
    db_name: String,
    pool: PgPool,
    state: AppState,
    base_url: String,
    client: reqwest::Client,
    server_task: JoinHandle<()>,
    _temp_dir: TempDir,
    cleaned_up: bool,
}

impl TestHarness {
    async fn start() -> Self {
        Self::start_with_max_state_bytes(16 * 1024 * 1024).await
    }

    async fn start_with_max_state_bytes(max_state_bytes: u64) -> Self {
        let admin_url = std::env::var("TEST_DATABASE_URL")
            .unwrap_or_else(|_| "postgres://postgres@127.0.0.1:25432/postgres".to_string());

        let mut rnd = [0u8; 8];
        rand::thread_rng().fill_bytes(&mut rnd);
        let db_name = format!("pa_srv_c_{}", hex::encode(rnd));

        let admin_pool = connect_pool(&admin_url, 2)
            .await
            .expect("connect to PostgreSQL 17 admin DB");
        sqlx::query(&format!("CREATE DATABASE {db_name}"))
            .execute(&admin_pool)
            .await
            .expect("create isolated pa_srv_c_* database");
        admin_pool.close().await;

        let mut db_url = Url::parse(&admin_url).expect("parse admin database URL");
        db_url.set_path(&format!("/{db_name}"));

        let pool = connect_pool(db_url.as_str(), 20)
            .await
            .expect("connect to isolated test database");
        run_migrations(&pool)
            .await
            .expect("apply PostgreSQL 17 schema migrations");

        let temp_dir = TempDir::new().expect("create temporary storage root");
        let asset_root = temp_dir.path().join("library-assets");
        let saves_dir = temp_dir.path().join("saves");
        std::fs::create_dir_all(&asset_root).expect("create asset_root");
        std::fs::create_dir_all(&saves_dir).expect("create saves_dir");

        let mut cfg = ServerConfig::default();
        cfg.database_url = db_url.to_string();
        cfg.asset_root = asset_root.clone();
        cfg.saves_dir = saves_dir.clone();
        cfg.max_state_bytes = max_state_bytes;

        let blob_store: Arc<dyn BlobStore> =
            Arc::new(LocalFsBlobStore::with_saves_dir(asset_root, saves_dir));
        let state = AppState::new(cfg, pool.clone(), blob_store);

        let app = build_app(state.clone());
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind ephemeral TCP port");
        let addr: SocketAddr = listener.local_addr().expect("read bound address");
        let server_task = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let client = reqwest::Client::builder()
            .no_proxy()
            .build()
            .expect("build reqwest HTTP client");

        Self {
            admin_url,
            db_name,
            pool,
            state,
            base_url: format!("http://{addr}"),
            client,
            server_task,
            _temp_dir: temp_dir,
            cleaned_up: false,
        }
    }

    async fn create_user(&self, username: &str, role: &str) -> SeededUser {
        let (id,): (i64,) = sqlx::query_as(
            "INSERT INTO users (username, password_hash, role, status)
             VALUES ($1, '$argon2id$v=19$m=19456,t=2,p=1$test$test', $2, 1)
             RETURNING id",
        )
        .bind(username)
        .bind(role)
        .fetch_one(&self.pool)
        .await
        .expect("insert user");

        let user = AuthenticatedUser {
            id,
            username: username.to_string(),
            role: role.to_string(),
            quota_bytes: None,
            used_bytes: 0,
        };

        let (token, _) = create_session(&self.state, &user, Some("127.0.0.1"), Some("saves_test"))
            .await
            .expect("create authenticated session");

        SeededUser {
            user,
            cookie_header: format!("{SESSION_COOKIE_NAME}={token}"),
        }
    }

    async fn seed_rom_and_build(
        &self,
        owner_id: i64,
        set_name: &str,
        is_public: bool,
    ) -> SeededRomBuild {
        let js_sha = sha256_hex(format!("core-js-{set_name}").as_bytes());
        let wasm_sha = sha256_hex(format!("core-wasm-{set_name}").as_bytes());
        let archive_sha = sha256_hex(format!("rom-archive-{set_name}-{owner_id}").as_bytes());
        let core_fp = sha256_hex(format!("core-fp-{set_name}-{owner_id}").as_bytes());
        let manifest_sha = sha256_hex(format!("manifest-{set_name}-{owner_id}").as_bytes());
        let build_fp = sha256_hex(format!("build-fp-{set_name}-{owner_id}").as_bytes());

        let js_asset = ensure_asset_record(
            &self.pool,
            "core_js",
            "local",
            &format!("sha256/{}/{js_sha}", &js_sha[..2]),
            Some("application/javascript"),
            64,
            &js_sha,
        )
        .await
        .expect("seed js asset");

        let wasm_asset = ensure_asset_record(
            &self.pool,
            "core_wasm",
            "local",
            &format!("sha256/{}/{wasm_sha}", &wasm_sha[..2]),
            Some("application/wasm"),
            128,
            &wasm_sha,
        )
        .await
        .expect("seed wasm asset");

        let archive_asset = ensure_asset_record(
            &self.pool,
            "rom_archive",
            "local",
            &format!("sha256/{}/{archive_sha}", &archive_sha[..2]),
            Some("application/octet-stream"),
            4096,
            &archive_sha,
        )
        .await
        .expect("seed archive asset");

        let (core_id,): (i64,) = sqlx::query_as(
            "INSERT INTO core_artifacts
               (core_name, display_version, js_asset_id, js_sha256, wasm_asset_id, wasm_sha256,
                artifact_fingerprint, is_enabled)
             VALUES ('fceumm', '1.0.0', $1, $2, $3, $4, $5, TRUE)
             RETURNING id",
        )
        .bind(js_asset.id)
        .bind(&js_sha)
        .bind(wasm_asset.id)
        .bind(&wasm_sha)
        .bind(&core_fp)
        .fetch_one(&self.pool)
        .await
        .expect("insert core_artifact");

        let (rom_id,): (i64,) = sqlx::query_as(
            "INSERT INTO roms
               (user_id, title, platform, file_name, file_path, file_size, is_public,
                set_name_normalized, status)
             VALUES ($1, $2, 'nes', $3, $4, 4096, $5, $6, 1)
             RETURNING id",
        )
        .bind(owner_id)
        .bind(format!("Title {set_name}"))
        .bind(format!("{set_name}.nes"))
        .bind(&archive_asset.file_path)
        .bind(is_public)
        .bind(set_name)
        .fetch_one(&self.pool)
        .await
        .expect("insert rom");

        let (build_id,): (i64,) = sqlx::query_as(
            "INSERT INTO rom_builds
               (rom_id, core_artifact_id, archive_asset_id, archive_sha256,
                content_manifest_sha256, build_fingerprint, static_status, archive_layout)
             VALUES ($1, $2, $3, $4, $5, $6, 'complete', 'standalone')
             RETURNING id",
        )
        .bind(rom_id)
        .bind(core_id)
        .bind(archive_asset.id)
        .bind(&archive_sha)
        .bind(&manifest_sha)
        .bind(&build_fp)
        .fetch_one(&self.pool)
        .await
        .expect("insert rom_build");

        SeededRomBuild {
            rom_id,
            build_id,
            build_fingerprint: build_fp,
            core_artifact_fingerprint: core_fp,
            content_manifest_sha256: manifest_sha,
        }
    }

    async fn cleanup(mut self) {
        self.cleaned_up = true;
        self.server_task.abort();
        self.pool.close().await;
        if let Ok(admin_pool) = connect_pool(&self.admin_url, 2).await {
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

impl Drop for TestHarness {
    fn drop(&mut self) {
        if !self.cleaned_up {
            self.server_task.abort();
            let admin_url = self.admin_url.clone();
            let db_name = self.db_name.clone();
            let _ = std::thread::spawn(move || {
                if let Ok(rt) = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                {
                    rt.block_on(async move {
                        if let Ok(admin_pool) = connect_pool(&admin_url, 1).await {
                            let _ = sqlx::query(&format!(
                                "DROP DATABASE IF EXISTS {db_name} WITH (FORCE)"
                            ))
                            .execute(&admin_pool)
                            .await;
                            admin_pool.close().await;
                        }
                    });
                }
            })
            .join();
        }
    }
}

#[test]
fn unit_parses_save_slots_and_build_ids() {
    assert_eq!(parse_save_slot(None, true).unwrap(), 0);
    assert_eq!(parse_save_slot(Some(""), false).unwrap(), 0);
    assert_eq!(parse_save_slot(Some("-1"), true).unwrap(), SRAM_SLOT);
    assert!(parse_save_slot(Some("-1"), false).is_err());
    for s in 0..=5 {
        assert_eq!(parse_save_slot(Some(&s.to_string()), false).unwrap(), s);
    }
    for bad in ["-2", "6", "abc", "1.5", "+1", "   "] {
        assert!(parse_save_slot(Some(bad), true).is_err(), "bad slot: {bad}");
    }

    assert_eq!(parse_build_id(Some("1")).unwrap(), 1);
    assert_eq!(parse_build_id(Some(" 42 ")).unwrap(), 42);
    for bad in [
        None,
        Some(""),
        Some("0"),
        Some("-3"),
        Some("abc"),
        Some("1.5"),
    ] {
        assert!(parse_build_id(bad).is_err(), "bad buildId: {bad:?}");
    }
}

#[tokio::test]
async fn full_multi_slot_lifecycle_sram_thumbnails_mine_delete_and_revival() {
    let h = TestHarness::start().await;
    let player = h.create_user("alice", "user").await;
    let rb = h
        .seed_rom_and_build(player.user.id, "zelda_nes", true)
        .await;
    let png = sample_png_bytes();

    // 0. Initial /slots shows empty slots and sram.exists = false
    let init_slots_resp = h
        .client
        .get(format!(
            "{}/api/saves/{}/slots?buildId={}",
            h.base_url, rb.rom_id, rb.build_id
        ))
        .header("Cookie", &player.cookie_header)
        .send()
        .await
        .unwrap();
    assert_eq!(init_slots_resp.status(), StatusCode::OK);
    let init_slots_json: Value = init_slots_resp.json().await.unwrap();
    assert_eq!(
        init_slots_json,
        json!({
            "slots": [],
            "sram": { "exists": false, "size": null, "updatedAt": null }
        })
    );

    // 1. Save Battery SRAM (slot = -1)
    let sram_payload = b"ZELDA-BATTERY-SRAM-8192B".to_vec();
    let sram_post = h
        .client
        .post(format!(
            "{}/api/saves/{}?buildId={}&slot=-1",
            h.base_url, rb.rom_id, rb.build_id
        ))
        .header("Cookie", &player.cookie_header)
        .body(sram_payload.clone())
        .send()
        .await
        .unwrap();
    assert_eq!(sram_post.status(), StatusCode::OK);
    let sram_view: Value = sram_post.json().await.unwrap();
    assert_eq!(sram_view["romId"], rb.rom_id);
    assert_eq!(sram_view["romBuildId"], rb.build_id);
    assert_eq!(sram_view["buildFingerprint"], rb.build_fingerprint);
    assert_eq!(
        sram_view["coreArtifactFingerprint"],
        rb.core_artifact_fingerprint
    );
    assert_eq!(
        sram_view["contentManifestSha256"],
        rb.content_manifest_sha256
    );
    assert_eq!(sram_view["slot"], -1);
    assert_eq!(sram_view["size"], sram_payload.len());
    assert!(sram_view["updatedAt"].as_str().unwrap().ends_with('Z'));

    // Download SRAM binary and check headers
    let sram_get = h
        .client
        .get(format!(
            "{}/api/saves/{}?buildId={}&slot=-1",
            h.base_url, rb.rom_id, rb.build_id
        ))
        .header("Cookie", &player.cookie_header)
        .send()
        .await
        .unwrap();
    assert_eq!(sram_get.status(), StatusCode::OK);
    assert_eq!(
        sram_get.headers().get("content-type").unwrap(),
        "application/octet-stream"
    );
    assert_eq!(
        sram_get.headers().get("content-length").unwrap(),
        &sram_payload.len().to_string()
    );
    assert!(sram_get.headers().get("x-save-updated-at").is_some());
    assert_eq!(sram_get.bytes().await.unwrap().as_ref(), sram_payload);

    // 2. Save Auto Slot 0 (via omitted slot query param!) and Manual Slots 1..=5
    let auto_payload = b"AUTO-SAVE-SLOT-0-DATA".to_vec();
    let auto_post = h
        .client
        .post(format!(
            "{}/api/saves/{}?buildId={}",
            h.base_url, rb.rom_id, rb.build_id
        ))
        .header("Cookie", &player.cookie_header)
        .body(auto_payload.clone())
        .send()
        .await
        .unwrap();
    assert_eq!(auto_post.status(), StatusCode::OK);
    let auto_json: Value = auto_post.json().await.unwrap();
    assert_eq!(auto_json["slot"], 0);
    assert_eq!(auto_json["size"], auto_payload.len());

    for slot in 1..=5i16 {
        let data = format!("MANUAL-SAVE-SLOT-{slot}-PAYLOAD").into_bytes();
        let res = h
            .client
            .post(format!(
                "{}/api/saves/{}?buildId={}&slot={slot}",
                h.base_url, rb.rom_id, rb.build_id
            ))
            .header("Cookie", &player.cookie_header)
            .body(data)
            .send()
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::OK);
        let body: Value = res.json().await.unwrap();
        assert_eq!(body["slot"], slot);
    }

    // 3. Upload companion PNG thumbnail for slot 2 (and slot 0 with default slot="")
    let put_thumb_2 = h
        .client
        .put(format!(
            "{}/api/saves/{}/thumbnail?buildId={}&slot=2",
            h.base_url, rb.rom_id, rb.build_id
        ))
        .header("Cookie", &player.cookie_header)
        .body(png.clone())
        .send()
        .await
        .unwrap();
    assert_eq!(put_thumb_2.status(), StatusCode::OK);
    let put_thumb_2_json: Value = put_thumb_2.json().await.unwrap();
    assert_eq!(put_thumb_2_json["ok"], true);
    assert_eq!(put_thumb_2_json["slot"], 2);
    let thumb_url_2 = put_thumb_2_json["thumbnailUrl"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(thumb_url_2.starts_with(&format!(
        "/api/saves/{}/thumbnail?buildId={}&slot=2&v=",
        rb.rom_id, rb.build_id
    )));

    // Fetch thumbnail 2 and verify headers + bytes
    let get_thumb_2 = h
        .client
        .get(format!("{}{}", h.base_url, thumb_url_2))
        .header("Cookie", &player.cookie_header)
        .send()
        .await
        .unwrap();
    assert_eq!(get_thumb_2.status(), StatusCode::OK);
    assert_eq!(
        get_thumb_2.headers().get("content-type").unwrap(),
        "image/png"
    );
    assert_eq!(
        get_thumb_2.headers().get("cache-control").unwrap(),
        "private, no-store"
    );
    assert_eq!(
        get_thumb_2.headers().get("content-length").unwrap(),
        &png.len().to_string()
    );
    assert_eq!(get_thumb_2.bytes().await.unwrap().as_ref(), png);

    // 4. Verify /slots lists slots 0..=5 in ascending order + SRAM summary + thumbnail metadata
    let slots_resp = h
        .client
        .get(format!(
            "{}/api/saves/{}/slots?buildId={}",
            h.base_url, rb.rom_id, rb.build_id
        ))
        .header("Cookie", &player.cookie_header)
        .send()
        .await
        .unwrap();
    assert_eq!(slots_resp.status(), StatusCode::OK);
    let slots_json: Value = slots_resp.json().await.unwrap();
    assert_eq!(slots_json["sram"]["exists"], true);
    assert_eq!(slots_json["sram"]["size"], sram_payload.len());
    assert!(slots_json["sram"]["updatedAt"].as_str().is_some());

    let slots_arr = slots_json["slots"].as_array().unwrap();
    assert_eq!(slots_arr.len(), 6);
    for (idx, item) in slots_arr.iter().enumerate() {
        assert_eq!(item["slot"], idx as i64);
        if idx == 2 {
            assert_eq!(item["hasThumbnail"], true);
            assert!(item["thumbnailUrl"].as_str().unwrap().contains("slot=2&v="));
        } else {
            assert_eq!(item["hasThumbnail"], false);
            assert!(item["thumbnailUrl"].is_null());
        }
    }

    // 5. Verify /api/saves/mine returns slots 0..=5 ordered by updated_at DESC and EXCLUDES slot = -1!
    let mine_resp = h
        .client
        .get(format!("{}/api/saves/mine", h.base_url))
        .header("Cookie", &player.cookie_header)
        .send()
        .await
        .unwrap();
    assert_eq!(mine_resp.status(), StatusCode::OK);
    let mine_json: Value = mine_resp.json().await.unwrap();
    let mine_arr = mine_json["saves"].as_array().unwrap();
    assert_eq!(mine_arr.len(), 6);
    assert!(
        mine_arr.iter().all(|s| s["slot"].as_i64().unwrap() >= 0),
        "SRAM slot = -1 must never appear in /api/saves/mine"
    );
    // Slot 5 was saved last, Slot 0 was saved earliest among 0..=5
    assert_eq!(mine_arr[0]["slot"], 5);
    assert_eq!(mine_arr[5]["slot"], 0);

    // 6. Overwriting slot 2 state invalidates and deletes the old companion PNG thumbnail!
    let overwritten_slot2 = b"UPDATED-SLOT-2-NEW-BOSS-FIGHT".to_vec();
    let overwrite_res = h
        .client
        .post(format!(
            "{}/api/saves/{}?buildId={}&slot=2",
            h.base_url, rb.rom_id, rb.build_id
        ))
        .header("Cookie", &player.cookie_header)
        .body(overwritten_slot2.clone())
        .send()
        .await
        .unwrap();
    assert_eq!(overwrite_res.status(), StatusCode::OK);
    let overwritten_id = overwrite_res.json::<Value>().await.unwrap()["id"]
        .as_i64()
        .unwrap();

    // GET thumbnail on slot 2 must now return 404 {"error":"无存档缩略图"}
    let stale_thumb_get = h
        .client
        .get(format!(
            "{}/api/saves/{}/thumbnail?buildId={}&slot=2",
            h.base_url, rb.rom_id, rb.build_id
        ))
        .header("Cookie", &player.cookie_header)
        .send()
        .await
        .unwrap();
    assert_eq!(stale_thumb_get.status(), StatusCode::NOT_FOUND);
    assert_eq!(
        stale_thumb_get.json::<Value>().await.unwrap(),
        json!({ "error": "无存档缩略图", "code": "not_found" })
    );

    // /slots must also report hasThumbnail: false for slot 2
    let slots_after_overwrite: Value = h
        .client
        .get(format!(
            "{}/api/saves/{}/slots?buildId={}",
            h.base_url, rb.rom_id, rb.build_id
        ))
        .header("Cookie", &player.cookie_header)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let slot2_after = slots_after_overwrite["slots"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["slot"] == 2)
        .unwrap();
    assert_eq!(slot2_after["hasThumbnail"], false);
    assert!(slot2_after["thumbnailUrl"].is_null());
    assert_eq!(slot2_after["size"], overwritten_slot2.len());

    // 7. Re-attach thumbnail to slot 2, then DELETE slot 2 (and repeat DELETE for idempotency)
    let re_thumb = h
        .client
        .put(format!(
            "{}/api/saves/{}/thumbnail?buildId={}&slot=2",
            h.base_url, rb.rom_id, rb.build_id
        ))
        .header("Cookie", &player.cookie_header)
        .body(png.clone())
        .send()
        .await
        .unwrap();
    assert_eq!(re_thumb.status(), StatusCode::OK);

    let data_key_2 = format!(
        "saves/{}/{}/slot-2.state",
        player.user.id, rb.build_fingerprint
    );
    let thumb_key_2 = format!(
        "saves/{}/{}/slot-2.png",
        player.user.id, rb.build_fingerprint
    );
    assert!(h.state.blob_store().key_exists(&data_key_2).await.unwrap());
    assert!(h.state.blob_store().key_exists(&thumb_key_2).await.unwrap());

    for _ in 0..2 {
        let del_res = h
            .client
            .delete(format!(
                "{}/api/saves/{}?buildId={}&slot=2",
                h.base_url, rb.rom_id, rb.build_id
            ))
            .header("Cookie", &player.cookie_header)
            .send()
            .await
            .unwrap();
        assert_eq!(del_res.status(), StatusCode::OK);
        assert_eq!(
            del_res.json::<Value>().await.unwrap(),
            json!({ "ok": true })
        );
    }

    assert!(!h.state.blob_store().key_exists(&data_key_2).await.unwrap());
    assert!(!h.state.blob_store().key_exists(&thumb_key_2).await.unwrap());

    // GET deleted slot 2 returns 404 {"error":"无存档"}
    let get_deleted = h
        .client
        .get(format!(
            "{}/api/saves/{}?buildId={}&slot=2",
            h.base_url, rb.rom_id, rb.build_id
        ))
        .header("Cookie", &player.cookie_header)
        .send()
        .await
        .unwrap();
    assert_eq!(get_deleted.status(), StatusCode::NOT_FOUND);
    assert_eq!(
        get_deleted.json::<Value>().await.unwrap(),
        json!({ "error": "无存档", "code": "not_found" })
    );

    // PUT thumbnail on deleted slot 2 returns 404 {"error":"请先保存该槽位状态再上传缩略图"}
    let thumb_on_deleted = h
        .client
        .put(format!(
            "{}/api/saves/{}/thumbnail?buildId={}&slot=2",
            h.base_url, rb.rom_id, rb.build_id
        ))
        .header("Cookie", &player.cookie_header)
        .body(png.clone())
        .send()
        .await
        .unwrap();
    assert_eq!(thumb_on_deleted.status(), StatusCode::NOT_FOUND);
    assert_eq!(
        thumb_on_deleted.json::<Value>().await.unwrap(),
        json!({ "error": "请先保存该槽位状态再上传缩略图", "code": "not_found" })
    );

    // 8. Re-save revival: POST slot 2 again revives the soft-deleted row (same unique row id, status = 1)!
    let revived_payload = b"REVIVED-SLOT-2-DATA-AFTER-DELETE".to_vec();
    let revive_res = h
        .client
        .post(format!(
            "{}/api/saves/{}?buildId={}&slot=2",
            h.base_url, rb.rom_id, rb.build_id
        ))
        .header("Cookie", &player.cookie_header)
        .body(revived_payload.clone())
        .send()
        .await
        .unwrap();
    assert_eq!(revive_res.status(), StatusCode::OK);
    let revive_json: Value = revive_res.json().await.unwrap();
    assert_eq!(revive_json["id"], overwritten_id);
    assert_eq!(revive_json["size"], revived_payload.len());

    let get_revived = h
        .client
        .get(format!(
            "{}/api/saves/{}?buildId={}&slot=2",
            h.base_url, rb.rom_id, rb.build_id
        ))
        .header("Cookie", &player.cookie_header)
        .send()
        .await
        .unwrap();
    assert_eq!(get_revived.status(), StatusCode::OK);
    assert_eq!(get_revived.bytes().await.unwrap().as_ref(), revived_payload);

    // 9. Missing file graceful filtering on /slots & 404 {"error":"存档文件缺失"} on GET
    let data_key_5 = format!(
        "saves/{}/{}/slot-5.state",
        player.user.id, rb.build_fingerprint
    );
    h.state.blob_store().delete_key(&data_key_5).await.unwrap();

    let get_missing_blob = h
        .client
        .get(format!(
            "{}/api/saves/{}?buildId={}&slot=5",
            h.base_url, rb.rom_id, rb.build_id
        ))
        .header("Cookie", &player.cookie_header)
        .send()
        .await
        .unwrap();
    assert_eq!(get_missing_blob.status(), StatusCode::NOT_FOUND);
    assert_eq!(
        get_missing_blob.json::<Value>().await.unwrap(),
        json!({ "error": "存档文件缺失", "code": "not_found" })
    );

    let slots_missing_filtered: Value = h
        .client
        .get(format!(
            "{}/api/saves/{}/slots?buildId={}",
            h.base_url, rb.rom_id, rb.build_id
        ))
        .header("Cookie", &player.cookie_header)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let remaining_slot_nums: Vec<i64> = slots_missing_filtered["slots"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["slot"].as_i64().unwrap())
        .collect();
    assert_eq!(remaining_slot_nums, vec![0, 1, 2, 3, 4]);

    h.cleanup().await;
}

#[tokio::test]
async fn high_concurrency_16_tasks_sram_upsert_stress_test() {
    let h = TestHarness::start().await;
    let player = h.create_user("speedrunner", "user").await;
    let rb = h
        .seed_rom_and_build(player.user.id, "metroid_nes", true)
        .await;

    let barrier = Arc::new(tokio::sync::Barrier::new(16));
    let mut handles = Vec::with_capacity(16);

    let mut expected_payloads = Vec::with_capacity(16);
    for task_idx in 0..16usize {
        // Distinct length per task so file_size & payload content uniquely identify the winner!
        let payload = format!(
            "SRAM-CONCURRENT-WRITER-{task_idx:02}-{}",
            "X".repeat((task_idx + 1) * 37)
        )
        .into_bytes();
        expected_payloads.push(payload.clone());

        let client = h.client.clone();
        let url = format!(
            "{}/api/saves/{}?buildId={}&slot=-1",
            h.base_url, rb.rom_id, rb.build_id
        );
        let cookie = player.cookie_header.clone();
        let b = barrier.clone();

        handles.push(tokio::spawn(async move {
            b.wait().await;
            let resp = client
                .post(&url)
                .header("Cookie", &cookie)
                .body(Bytes::from(payload.clone()))
                .send()
                .await
                .expect("concurrent POST request");
            let status = resp.status();
            let body: Value = resp.json().await.expect("parse POST JSON response");
            (status, body, payload.len())
        }));
    }

    for handle in handles {
        let (status, body, sent_len) = handle.await.expect("join concurrent task");
        assert_eq!(
            status,
            StatusCode::OK,
            "expected zero 500/deadlock errors, got {status}: {body}"
        );
        assert_eq!(body["slot"], -1);
        assert_eq!(body["size"], sent_len);
    }

    // Verify consistent final state across BlobStore, GET /api/saves/{romId}, GET /slots, and PostgreSQL!
    let final_get = h
        .client
        .get(format!(
            "{}/api/saves/{}?buildId={}&slot=-1",
            h.base_url, rb.rom_id, rb.build_id
        ))
        .header("Cookie", &player.cookie_header)
        .send()
        .await
        .unwrap();
    assert_eq!(final_get.status(), StatusCode::OK);
    let final_bytes = final_get.bytes().await.unwrap().to_vec();
    assert!(
        expected_payloads.contains(&final_bytes),
        "final SRAM blob must exactly match one complete writer payload without corruption"
    );

    let final_slots: Value = h
        .client
        .get(format!(
            "{}/api/saves/{}/slots?buildId={}",
            h.base_url, rb.rom_id, rb.build_id
        ))
        .header("Cookie", &player.cookie_header)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(final_slots["sram"]["exists"], true);
    assert_eq!(
        final_slots["sram"]["size"].as_u64().unwrap(),
        final_bytes.len() as u64,
        "PostgreSQL file_size must match final on-disk SRAM payload size"
    );

    let (row_count, db_size): (i64, i64) = sqlx::query_as(
        "SELECT COUNT(*), MAX(file_size)
         FROM save_states
         WHERE user_id = $1 AND rom_build_id = $2 AND slot = -1 AND status = 1",
    )
    .bind(player.user.id)
    .bind(rb.build_id)
    .fetch_one(&h.pool)
    .await
    .unwrap();
    assert_eq!(row_count, 1);
    assert_eq!(db_size as usize, final_bytes.len());

    h.cleanup().await;
}

#[tokio::test]
async fn enforces_auth_validation_permissions_conflicts_and_size_limits() {
    // Configure max_state_bytes = 1 MiB so we can test 413 {"error":"存档超过 1MB"} cleanly
    let h = TestHarness::start_with_max_state_bytes(1024 * 1024).await;
    let owner = h.create_user("owner_user", "user").await;
    let intruder = h.create_user("other_user", "user").await;
    let admin = h.create_user("root_admin", "admin").await;

    let private_rb = h
        .seed_rom_and_build(owner.user.id, "private_contra", false)
        .await;
    let public_rb = h
        .seed_rom_and_build(owner.user.id, "public_mario", true)
        .await;

    // 1. 401 Unauthorized when missing session cookie on all 7 endpoints
    let unauth_checks = vec![
        h.client.get(format!("{}/api/saves/mine", h.base_url)),
        h.client.get(format!(
            "{}/api/saves/{}/slots?buildId={}",
            h.base_url, public_rb.rom_id, public_rb.build_id
        )),
        h.client
            .post(format!(
                "{}/api/saves/{}?buildId={}",
                h.base_url, public_rb.rom_id, public_rb.build_id
            ))
            .body("abc"),
        h.client.get(format!(
            "{}/api/saves/{}?buildId={}",
            h.base_url, public_rb.rom_id, public_rb.build_id
        )),
        h.client
            .put(format!(
                "{}/api/saves/{}/thumbnail?buildId={}",
                h.base_url, public_rb.rom_id, public_rb.build_id
            ))
            .body(sample_png_bytes()),
        h.client.get(format!(
            "{}/api/saves/{}/thumbnail?buildId={}",
            h.base_url, public_rb.rom_id, public_rb.build_id
        )),
        h.client.delete(format!(
            "{}/api/saves/{}?buildId={}",
            h.base_url, public_rb.rom_id, public_rb.build_id
        )),
    ];
    for req in unauth_checks {
        let res = req.send().await.unwrap();
        assert_eq!(res.status(), StatusCode::UNAUTHORIZED);
        assert_eq!(
            res.json::<Value>().await.unwrap(),
            json!({ "error": "unauthorized", "code": "unauthorized" })
        );
    }

    // 2. 400 Bad Request: missing/invalid buildId
    for bad_q in ["", "?buildId=", "?buildId=0", "?buildId=-5", "?buildId=abc"] {
        let res = h
            .client
            .get(format!(
                "{}/api/saves/{}/slots{bad_q}",
                h.base_url, public_rb.rom_id
            ))
            .header("Cookie", &owner.cookie_header)
            .send()
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::BAD_REQUEST);
        assert_eq!(
            res.json::<Value>().await.unwrap(),
            json!({ "error": "缺少有效的 buildId", "code": "bad_request" })
        );
    }

    // 3. 400 Bad Request: invalid slot numbers & slot=-1 on thumbnail routes
    for bad_slot in ["-2", "6", "abc", "1.5", "%2B1"] {
        let res = h
            .client
            .post(format!(
                "{}/api/saves/{}?buildId={}&slot={bad_slot}",
                h.base_url, public_rb.rom_id, public_rb.build_id
            ))
            .header("Cookie", &owner.cookie_header)
            .body("state-bytes")
            .send()
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::BAD_REQUEST);
        assert_eq!(
            res.json::<Value>().await.unwrap(),
            json!({ "error": "无效的存档槽位", "code": "bad_request" })
        );
    }

    for method_is_put in [true, false] {
        let url = format!(
            "{}/api/saves/{}/thumbnail?buildId={}&slot=-1",
            h.base_url, public_rb.rom_id, public_rb.build_id
        );
        let req = if method_is_put {
            h.client.put(&url).body(sample_png_bytes())
        } else {
            h.client.get(&url)
        };
        let res = req
            .header("Cookie", &owner.cookie_header)
            .send()
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::BAD_REQUEST);
        assert_eq!(
            res.json::<Value>().await.unwrap(),
            json!({ "error": "无效的存档槽位", "code": "bad_request" })
        );
    }

    // 4. 400 Bad Request: empty save body & non-PNG magic on PUT /thumbnail
    let empty_save = h
        .client
        .post(format!(
            "{}/api/saves/{}?buildId={}&slot=0",
            h.base_url, public_rb.rom_id, public_rb.build_id
        ))
        .header("Cookie", &owner.cookie_header)
        .body(Vec::<u8>::new())
        .send()
        .await
        .unwrap();
    assert_eq!(empty_save.status(), StatusCode::BAD_REQUEST);
    assert_eq!(
        empty_save.json::<Value>().await.unwrap(),
        json!({ "error": "空存档", "code": "bad_request" })
    );

    // Save valid slot 0 first, then send non-PNG magic to PUT /thumbnail
    let ok_save = h
        .client
        .post(format!(
            "{}/api/saves/{}?buildId={}&slot=0",
            h.base_url, public_rb.rom_id, public_rb.build_id
        ))
        .header("Cookie", &owner.cookie_header)
        .body("VALID-SLOT-0")
        .send()
        .await
        .unwrap();
    assert_eq!(ok_save.status(), StatusCode::OK);

    for bad_img in [
        b"".as_slice(),
        b"short".as_slice(),
        b"\xff\xd8\xff\xe0JPEG-NOT-PNG-DATA".as_slice(),
    ] {
        let bad_png_res = h
            .client
            .put(format!(
                "{}/api/saves/{}/thumbnail?buildId={}&slot=0",
                h.base_url, public_rb.rom_id, public_rb.build_id
            ))
            .header("Cookie", &owner.cookie_header)
            .body(bad_img.to_vec())
            .send()
            .await
            .unwrap();
        assert_eq!(bad_png_res.status(), StatusCode::BAD_REQUEST);
        assert_eq!(
            bad_png_res.json::<Value>().await.unwrap(),
            json!({ "error": "缩略图必须为有效的 PNG 图像", "code": "bad_request" })
        );
    }

    // 5. 403 Forbidden: private ROM of another user (intruder rejected, admin allowed!)
    let forbidden_res = h
        .client
        .post(format!(
            "{}/api/saves/{}?buildId={}&slot=0",
            h.base_url, private_rb.rom_id, private_rb.build_id
        ))
        .header("Cookie", &intruder.cookie_header)
        .body("INTRUDER-SAVE")
        .send()
        .await
        .unwrap();
    assert_eq!(forbidden_res.status(), StatusCode::FORBIDDEN);
    assert_eq!(
        forbidden_res.json::<Value>().await.unwrap(),
        json!({ "error": "无权为该 ROM 存档", "code": "forbidden" })
    );

    let admin_allowed = h
        .client
        .post(format!(
            "{}/api/saves/{}?buildId={}&slot=0",
            h.base_url, private_rb.rom_id, private_rb.build_id
        ))
        .header("Cookie", &admin.cookie_header)
        .body("ADMIN-PRIVATE-ROM-SAVE")
        .send()
        .await
        .unwrap();
    assert_eq!(admin_allowed.status(), StatusCode::OK);

    // 6. 404 Not Found: non-existent ROM
    let missing_rom = h
        .client
        .get(format!(
            "{}/api/saves/999999/slots?buildId={}",
            h.base_url, public_rb.build_id
        ))
        .header("Cookie", &owner.cookie_header)
        .send()
        .await
        .unwrap();
    assert_eq!(missing_rom.status(), StatusCode::NOT_FOUND);
    assert_eq!(
        missing_rom.json::<Value>().await.unwrap(),
        json!({ "error": "ROM 不存在", "code": "not_found" })
    );

    // 7. 409 Conflict: buildId belongs to another ROM or does not exist
    for mismatched_build in [private_rb.build_id, 999_999] {
        let conflict_res = h
            .client
            .post(format!(
                "{}/api/saves/{}?buildId={mismatched_build}&slot=0",
                h.base_url, public_rb.rom_id
            ))
            .header("Cookie", &owner.cookie_header)
            .body("MISMATCHED-BUILD")
            .send()
            .await
            .unwrap();
        assert_eq!(conflict_res.status(), StatusCode::CONFLICT);
        assert_eq!(
            conflict_res.json::<Value>().await.unwrap(),
            json!({ "error": "构建与 ROM 不匹配", "code": "conflict" })
        );
    }

    // 8. 413 Payload Too Large: oversized save state (> 1 MiB) and oversized thumbnail (> 2 MiB)
    let oversized_state = vec![0xABu8; 1024 * 1024 + 1];
    let state_413 = h
        .client
        .post(format!(
            "{}/api/saves/{}?buildId={}&slot=1",
            h.base_url, public_rb.rom_id, public_rb.build_id
        ))
        .header("Cookie", &owner.cookie_header)
        .body(oversized_state)
        .send()
        .await
        .unwrap();
    assert_eq!(state_413.status(), StatusCode::PAYLOAD_TOO_LARGE);
    assert_eq!(
        state_413.json::<Value>().await.unwrap(),
        json!({ "error": "存档超过 1MB", "code": "payload_too_large" })
    );

    let mut oversized_png = vec![0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a];
    oversized_png.resize(MAX_THUMBNAIL_BYTES + 1, 0x00);
    let thumb_413 = h
        .client
        .put(format!(
            "{}/api/saves/{}/thumbnail?buildId={}&slot=0",
            h.base_url, public_rb.rom_id, public_rb.build_id
        ))
        .header("Cookie", &owner.cookie_header)
        .body(oversized_png)
        .send()
        .await
        .unwrap();
    assert_eq!(thumb_413.status(), StatusCode::PAYLOAD_TOO_LARGE);
    assert_eq!(
        thumb_413.json::<Value>().await.unwrap(),
        json!({ "error": "缩略图超过 2MB 上限", "code": "payload_too_large" })
    );

    h.cleanup().await;
}

#[tokio::test]
async fn multipart_save_state_with_companion_thumbnail_and_post_thumbnail_route() {
    use reqwest::multipart::{Form, Part};

    let h = TestHarness::start().await;
    let player = h.create_user("multipart_saver", "user").await;
    let rb = h
        .seed_rom_and_build(player.user.id, "castlevania_nes", true)
        .await;
    let png = sample_png_bytes();

    // 1. Multipart POST /api/saves/{romId} carrying both state ("file") and PNG ("thumbnail") + form buildId/slot
    let state_payload = b"CASTLEVANIA-STAGE-4-MULTIPART-STATE".to_vec();
    let form = Form::new()
        .text("buildId", rb.build_id.to_string())
        .text("slot", "3")
        .part(
            "file",
            Part::bytes(state_payload.clone())
                .file_name("slot-3.state")
                .mime_str("application/octet-stream")
                .unwrap(),
        )
        .part(
            "thumbnail",
            Part::bytes(png.clone())
                .file_name("slot-3.png")
                .mime_str("image/png")
                .unwrap(),
        );

    let mp_res = h
        .client
        .post(format!("{}/api/saves/{}", h.base_url, rb.rom_id))
        .header("Cookie", &player.cookie_header)
        .multipart(form)
        .send()
        .await
        .unwrap();
    assert_eq!(mp_res.status(), StatusCode::OK);
    let mp_json: Value = mp_res.json().await.unwrap();
    assert_eq!(mp_json["slot"], 3);
    assert_eq!(mp_json["size"], state_payload.len());

    // Verify slot 3 state bytes AND companion PNG thumbnail were stored atomically
    let slots_json: Value = h
        .client
        .get(format!(
            "{}/api/saves/{}/slots?buildId={}",
            h.base_url, rb.rom_id, rb.build_id
        ))
        .header("Cookie", &player.cookie_header)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let slot3 = slots_json["slots"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["slot"] == 3)
        .expect("slot 3 listed");
    assert_eq!(slot3["hasThumbnail"], true);
    let thumb_url_3 = slot3["thumbnailUrl"].as_str().unwrap();

    let dl_state = h
        .client
        .get(format!(
            "{}/api/saves/{}?buildId={}&slot=3",
            h.base_url, rb.rom_id, rb.build_id
        ))
        .header("Cookie", &player.cookie_header)
        .send()
        .await
        .unwrap();
    assert_eq!(dl_state.status(), StatusCode::OK);
    assert_eq!(dl_state.bytes().await.unwrap().as_ref(), state_payload);

    let dl_thumb = h
        .client
        .get(format!("{}{thumb_url_3}", h.base_url))
        .header("Cookie", &player.cookie_header)
        .send()
        .await
        .unwrap();
    assert_eq!(dl_thumb.status(), StatusCode::OK);
    assert_eq!(dl_thumb.bytes().await.unwrap().as_ref(), png);

    // 2. Save slot 4 raw binary, then attach thumbnail via POST + multipart/form-data on /thumbnail
    let save4_res = h
        .client
        .post(format!(
            "{}/api/saves/{}?buildId={}&slot=4",
            h.base_url, rb.rom_id, rb.build_id
        ))
        .header("Cookie", &player.cookie_header)
        .body(b"SLOT-4-RAW".to_vec())
        .send()
        .await
        .unwrap();
    assert_eq!(save4_res.status(), StatusCode::OK);

    let thumb_form = Form::new().part(
        "thumbnail",
        Part::bytes(png.clone())
            .file_name("slot-4.png")
            .mime_str("image/png")
            .unwrap(),
    );
    let post_thumb_res = h
        .client
        .post(format!(
            "{}/api/saves/{}/thumbnail?buildId={}&slot=4",
            h.base_url, rb.rom_id, rb.build_id
        ))
        .header("Cookie", &player.cookie_header)
        .multipart(thumb_form)
        .send()
        .await
        .unwrap();
    assert_eq!(post_thumb_res.status(), StatusCode::OK);
    let post_thumb_json: Value = post_thumb_res.json().await.unwrap();
    assert_eq!(post_thumb_json["ok"], true);
    assert_eq!(post_thumb_json["slot"], 4);

    h.cleanup().await;
}
