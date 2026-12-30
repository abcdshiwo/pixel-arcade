use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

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
use pa_storage::{
    BlobStore, ByteStream, LocalFsBlobStore, RangeSlice, StorageError, StoredCasBlob, connect_pool,
    ensure_asset_record, run_migrations,
};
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

type BlobWrapper = Arc<dyn Fn(Arc<dyn BlobStore>) -> Arc<dyn BlobStore> + Send + Sync>;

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
        let cfg = ServerConfig {
            max_state_bytes,
            ..Default::default()
        };
        Self::start_with_config(cfg, None).await
    }

    async fn start_with_config(mut cfg: ServerConfig, blob_wrapper: Option<BlobWrapper>) -> Self {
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

        cfg.database_url = db_url.to_string();
        cfg.asset_root = asset_root.clone();
        cfg.saves_dir = saves_dir.clone();

        let base_store: Arc<dyn BlobStore> =
            Arc::new(LocalFsBlobStore::with_saves_dir(asset_root, saves_dir));
        let blob_store = match blob_wrapper {
            Some(wrap) => wrap(base_store),
            None => base_store,
        };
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
    for bad in ["-0", "-2", "6", "abc", "1.5", "+1", "   "] {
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
            "sram": { "exists": false, "size": null, "revision": null, "updatedAt": null, "deletedAt": null }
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
    assert_eq!(sram_view["revision"], 1);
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
    assert!(
        sram_get
            .headers()
            .get("x-save-updated-at")
            .unwrap()
            .to_str()
            .unwrap()
            .ends_with('Z')
    );
    assert_eq!(sram_get.headers().get("x-save-revision").unwrap(), "1");
    assert_eq!(sram_get.headers().get("etag").unwrap(), "\"rev-1\"");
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
    // Slot 2 had its thumbnail updated last (bumping updated_at), then slot 5..=0
    assert_eq!(mine_arr[0]["slot"], 2);
    assert_eq!(mine_arr[1]["slot"], 5);
    assert_eq!(mine_arr[5]["slot"], 0);

    // 6. Overwriting slot 2 state with matching baseRevision invalidates & deletes old companion PNG thumbnail!
    let slot2_rev_before: i64 = sqlx::query_scalar(
        "SELECT revision FROM save_states WHERE user_id = $1 AND rom_build_id = $2 AND slot = 2",
    )
    .bind(player.user.id)
    .bind(rb.build_id)
    .fetch_one(&h.pool)
    .await
    .unwrap();
    assert_eq!(slot2_rev_before, 2); // 1 (create) + 1 (put thumbnail)

    let overwritten_slot2 = b"UPDATED-SLOT-2-NEW-BOSS-FIGHT".to_vec();
    let overwrite_res = h
        .client
        .post(format!(
            "{}/api/saves/{}?buildId={}&slot=2&baseRevision={slot2_rev_before}",
            h.base_url, rb.rom_id, rb.build_id
        ))
        .header("Cookie", &player.cookie_header)
        .body(overwritten_slot2.clone())
        .send()
        .await
        .unwrap();
    assert_eq!(overwrite_res.status(), StatusCode::OK);
    let overwrite_json = overwrite_res.json::<Value>().await.unwrap();
    let overwritten_id = overwrite_json["id"].as_i64().unwrap();
    let overwritten_rev = overwrite_json["revision"].as_i64().unwrap();
    assert_eq!(overwritten_rev, 3);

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

    let (data_key_2, thumb_key_2): (String, Option<String>) = sqlx::query_as(
        "SELECT file_path, thumbnail_path
         FROM save_states
         WHERE user_id = $1 AND rom_build_id = $2 AND slot = 2",
    )
    .bind(player.user.id)
    .bind(rb.build_id)
    .fetch_one(&h.pool)
    .await
    .unwrap();
    let thumb_key_2 = thumb_key_2.expect("thumbnail_path populated");
    assert!(h.state.blob_store().key_exists(&data_key_2).await.unwrap());
    assert!(h.state.blob_store().key_exists(&thumb_key_2).await.unwrap());

    let mut del_rev: i64 = sqlx::query_scalar(
        "SELECT revision FROM save_states WHERE user_id = $1 AND rom_build_id = $2 AND slot = 2",
    )
    .bind(player.user.id)
    .bind(rb.build_id)
    .fetch_one(&h.pool)
    .await
    .unwrap();
    for _ in 0..2 {
        let del_res = h
            .client
            .delete(format!(
                "{}/api/saves/{}?buildId={}&slot=2&baseRevision={del_rev}",
                h.base_url, rb.rom_id, rb.build_id
            ))
            .header("Cookie", &player.cookie_header)
            .send()
            .await
            .unwrap();
        assert_eq!(del_res.status(), StatusCode::OK);
        let del_json: Value = del_res.json().await.unwrap();
        assert_eq!(del_json["ok"], true);
        assert!(del_json["deletedAt"].as_str().is_some());
        del_rev = del_json["revision"].as_i64().unwrap();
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

    // 8. Re-save revival: stale/missing baseRevision is rejected with 409 save_conflict;
    // passing the tombstone revision revives the row (same id, status = 1, deletedAt = null)!
    let revived_payload = b"REVIVED-SLOT-2-DATA-AFTER-DELETE".to_vec();
    let stale_revive = h
        .client
        .post(format!(
            "{}/api/saves/{}?buildId={}&slot=2&baseRevision={overwritten_rev}",
            h.base_url, rb.rom_id, rb.build_id
        ))
        .header("Cookie", &player.cookie_header)
        .body(revived_payload.clone())
        .send()
        .await
        .unwrap();
    assert_eq!(stale_revive.status(), StatusCode::CONFLICT);
    let stale_json: Value = stale_revive.json().await.unwrap();
    assert_eq!(stale_json["code"], "save_conflict");
    assert!(stale_json["current"]["deletedAt"].as_str().is_some());
    let tomb_rev = stale_json["current"]["revision"].as_i64().unwrap();

    let revive_res = h
        .client
        .post(format!(
            "{}/api/saves/{}?buildId={}&slot=2&baseRevision={tomb_rev}",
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
    assert_eq!(revive_json["revision"], tomb_rev + 1);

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

    // 9. Missing file returns 404 {"error":"存档文件缺失"} on GET; /slots trusts DB without probing storage
    let (data_key_5,): (String,) = sqlx::query_as(
        "SELECT file_path FROM save_states WHERE user_id = $1 AND rom_build_id = $2 AND slot = 5",
    )
    .bind(player.user.id)
    .bind(rb.build_id)
    .fetch_one(&h.pool)
    .await
    .unwrap();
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

    let slots_after_missing: Value = h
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
    let remaining_slot_nums: Vec<i64> = slots_after_missing["slots"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["slot"].as_i64().unwrap())
        .collect();
    assert_eq!(remaining_slot_nums, vec![0, 1, 2, 3, 4, 5]);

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
            "{}/api/saves/{}?buildId={}&slot=-1&force=1",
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
            json!({ "error": "请先登录", "code": "unauthorized" })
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
    // Use in-process ServiceExt::oneshot so early rejection (0 body bytes read) doesn't trigger
    // Windows loopback TCP RST (WSAECONNABORTED 10053) while asserting exact status & JSON body.
    use http_body_util::BodyExt as _;
    use tower::ServiceExt as _;
    let app = build_app(h.state.clone());

    let oversized_state = vec![0xABu8; 1024 * 1024 + 1];
    let state_req = http::Request::builder()
        .method("POST")
        .uri(format!(
            "/api/saves/{}?buildId={}&slot=1",
            public_rb.rom_id, public_rb.build_id
        ))
        .header("Cookie", &owner.cookie_header)
        .header("Content-Length", oversized_state.len().to_string())
        .body(axum::body::Body::from(oversized_state))
        .unwrap();
    let state_413 = app.clone().oneshot(state_req).await.unwrap();
    assert_eq!(state_413.status(), StatusCode::PAYLOAD_TOO_LARGE);
    let state_413_bytes = state_413.into_body().collect().await.unwrap().to_bytes();
    assert_eq!(
        serde_json::from_slice::<Value>(&state_413_bytes).unwrap(),
        json!({ "error": "存档超过 1MB", "code": "payload_too_large" })
    );

    let mut oversized_png = vec![0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a];
    oversized_png.resize(MAX_THUMBNAIL_BYTES + 1, 0x00);
    let thumb_req = http::Request::builder()
        .method("PUT")
        .uri(format!(
            "/api/saves/{}/thumbnail?buildId={}&slot=0",
            public_rb.rom_id, public_rb.build_id
        ))
        .header("Cookie", &owner.cookie_header)
        .header("Content-Length", oversized_png.len().to_string())
        .body(axum::body::Body::from(oversized_png))
        .unwrap();
    let thumb_413 = app.oneshot(thumb_req).await.unwrap();
    assert_eq!(thumb_413.status(), StatusCode::PAYLOAD_TOO_LARGE);
    let thumb_413_bytes = thumb_413.into_body().collect().await.unwrap().to_bytes();
    assert_eq!(
        serde_json::from_slice::<Value>(&thumb_413_bytes).unwrap(),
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

// ============================================================================
// Fault Injection & Fix-Round Regression Tests
// ============================================================================

struct FaultInjectingBlobStore {
    inner: Arc<dyn BlobStore>,
    fail_all_puts: Arc<AtomicBool>,
    fail_png_puts: Arc<AtomicBool>,
    key_exists_calls: Arc<AtomicUsize>,
    written_keys: Arc<tokio::sync::Mutex<Vec<String>>>,
}

#[async_trait::async_trait]
impl BlobStore for FaultInjectingBlobStore {
    fn backend_name(&self) -> &'static str {
        self.inner.backend_name()
    }

    async fn put_cas_stream(
        &self,
        stream: ByteStream,
        max_bytes: u64,
        content_type: Option<&str>,
    ) -> Result<StoredCasBlob, StorageError> {
        self.inner
            .put_cas_stream(stream, max_bytes, content_type)
            .await
    }

    async fn put_cas_bytes(
        &self,
        bytes: Bytes,
        expected_sha256: Option<&str>,
        content_type: Option<&str>,
    ) -> Result<StoredCasBlob, StorageError> {
        self.inner
            .put_cas_bytes(bytes, expected_sha256, content_type)
            .await
    }

    async fn put_keyed_bytes(
        &self,
        key: &str,
        bytes: Bytes,
        content_type: Option<&str>,
    ) -> Result<u64, StorageError> {
        if self.fail_all_puts.load(Ordering::SeqCst) {
            return Err(StorageError::Http("injected storage write failure".into()));
        }
        if self.fail_png_puts.load(Ordering::SeqCst) && key.ends_with(".png") {
            return Err(StorageError::Http(
                "injected thumbnail write failure".into(),
            ));
        }
        let n = self.inner.put_keyed_bytes(key, bytes, content_type).await?;
        self.written_keys.lock().await.push(key.to_string());
        Ok(n)
    }

    async fn get_keyed_bytes(&self, key: &str) -> Result<Option<Bytes>, StorageError> {
        self.inner.get_keyed_bytes(key).await
    }

    async fn key_exists(&self, key: &str) -> Result<bool, StorageError> {
        self.key_exists_calls.fetch_add(1, Ordering::SeqCst);
        self.inner.key_exists(key).await
    }

    async fn delete_key(&self, key: &str) -> Result<(), StorageError> {
        self.inner.delete_key(key).await
    }

    async fn open_range(
        &self,
        key: &str,
        range_header: Option<&str>,
    ) -> Result<RangeSlice, StorageError> {
        self.inner.open_range(key, range_header).await
    }

    fn redirect_download_url(
        &self,
        key: &str,
        inline_filename: Option<&str>,
        attachment: bool,
        allow_public_cdn: bool,
        response_content_type: Option<&str>,
    ) -> Result<Option<String>, StorageError> {
        self.inner.redirect_download_url(
            key,
            inline_filename,
            attachment,
            allow_public_cdn,
            response_content_type,
        )
    }
}

#[tokio::test]
async fn fault_injection_storage_write_failure_preserves_old_save() {
    use reqwest::multipart::{Form, Part};

    let fail_all_puts = Arc::new(AtomicBool::new(false));
    let fail_png_puts = Arc::new(AtomicBool::new(false));
    let key_exists_calls = Arc::new(AtomicUsize::new(0));
    let written_keys = Arc::new(tokio::sync::Mutex::new(Vec::<String>::new()));

    let fp_all = fail_all_puts.clone();
    let fp_png = fail_png_puts.clone();
    let ke = key_exists_calls.clone();
    let wk = written_keys.clone();
    let h = TestHarness::start_with_config(
        ServerConfig::default(),
        Some(Arc::new(move |inner| {
            Arc::new(FaultInjectingBlobStore {
                inner,
                fail_all_puts: fp_all.clone(),
                fail_png_puts: fp_png.clone(),
                key_exists_calls: ke.clone(),
                written_keys: wk.clone(),
            })
        })),
    )
    .await;

    let player = h.create_user("fault_storage_user", "user").await;
    let rb = h
        .seed_rom_and_build(player.user.id, "fault_game", true)
        .await;
    let png = sample_png_bytes();

    // Seed v1 with state + thumbnail atomically
    let v1_state = b"V1-INTACT-STATE-PAYLOAD".to_vec();
    let form1 = Form::new()
        .part("state", Part::bytes(v1_state.clone()).file_name("s.state"))
        .part("thumbnail", Part::bytes(png.clone()).file_name("s.png"));
    let r1 = h
        .client
        .post(format!(
            "{}/api/saves/{}?buildId={}&slot=1&baseRevision=0",
            h.base_url, rb.rom_id, rb.build_id
        ))
        .header("Cookie", &player.cookie_header)
        .multipart(form1)
        .send()
        .await
        .unwrap();
    assert_eq!(r1.status(), StatusCode::OK);
    let r1_json: Value = r1.json().await.unwrap();
    assert_eq!(r1_json["revision"], 1);
    let v1_keys_len = written_keys.lock().await.len();

    // Case A: Full storage write failure on overwrite
    fail_all_puts.store(true, Ordering::SeqCst);
    let r_fail_all = h
        .client
        .post(format!(
            "{}/api/saves/{}?buildId={}&slot=1&baseRevision=1",
            h.base_url, rb.rom_id, rb.build_id
        ))
        .header("Cookie", &player.cookie_header)
        .body(b"V2-SHOULD-FAIL".to_vec())
        .send()
        .await
        .unwrap();
    assert_eq!(r_fail_all.status(), StatusCode::INTERNAL_SERVER_ERROR);
    fail_all_puts.store(false, Ordering::SeqCst);

    // Case B: Partial multipart failure (state succeeds, thumbnail fails) -> new state cleaned up!
    fail_png_puts.store(true, Ordering::SeqCst);
    let form_partial = Form::new()
        .part(
            "state",
            Part::bytes(b"V2-PARTIAL-STATE".to_vec()).file_name("s.state"),
        )
        .part("thumbnail", Part::bytes(png.clone()).file_name("s.png"));
    let r_fail_png = h
        .client
        .post(format!(
            "{}/api/saves/{}?buildId={}&slot=1&baseRevision=1",
            h.base_url, rb.rom_id, rb.build_id
        ))
        .header("Cookie", &player.cookie_header)
        .multipart(form_partial)
        .send()
        .await
        .unwrap();
    assert_eq!(r_fail_png.status(), StatusCode::INTERNAL_SERVER_ERROR);
    fail_png_puts.store(false, Ordering::SeqCst);

    // Verify orphaned partial state blob was deleted
    let all_written = written_keys.lock().await.clone();
    assert_eq!(all_written.len(), v1_keys_len + 1);
    let orphan_key = all_written.last().unwrap();
    assert!(
        !h.state.blob_store().key_exists(orphan_key).await.unwrap(),
        "orphaned state blob from failed multipart must be cleaned up"
    );

    // Verify v1 state + thumbnail + revision are completely untouched
    let get_state = h
        .client
        .get(format!(
            "{}/api/saves/{}?buildId={}&slot=1",
            h.base_url, rb.rom_id, rb.build_id
        ))
        .header("Cookie", &player.cookie_header)
        .send()
        .await
        .unwrap();
    assert_eq!(get_state.status(), StatusCode::OK);
    assert_eq!(get_state.headers().get("x-save-revision").unwrap(), "1");
    assert_eq!(get_state.bytes().await.unwrap().as_ref(), v1_state);

    let get_thumb = h
        .client
        .get(format!(
            "{}/api/saves/{}/thumbnail?buildId={}&slot=1",
            h.base_url, rb.rom_id, rb.build_id
        ))
        .header("Cookie", &player.cookie_header)
        .send()
        .await
        .unwrap();
    assert_eq!(get_thumb.status(), StatusCode::OK);
    assert_eq!(get_thumb.bytes().await.unwrap().as_ref(), png);

    h.cleanup().await;
}

#[tokio::test]
async fn fault_injection_db_commit_failure_preserves_old_save_and_cleans_new_blob() {
    use reqwest::multipart::{Form, Part};

    let written_keys = Arc::new(tokio::sync::Mutex::new(Vec::<String>::new()));
    let wk = written_keys.clone();
    let h = TestHarness::start_with_config(
        ServerConfig::default(),
        Some(Arc::new(move |inner| {
            Arc::new(FaultInjectingBlobStore {
                inner,
                fail_all_puts: Arc::new(AtomicBool::new(false)),
                fail_png_puts: Arc::new(AtomicBool::new(false)),
                key_exists_calls: Arc::new(AtomicUsize::new(0)),
                written_keys: wk.clone(),
            })
        })),
    )
    .await;

    let player = h.create_user("fault_commit_user", "user").await;
    let rb = h
        .seed_rom_and_build(player.user.id, "commit_game", true)
        .await;
    let png = sample_png_bytes();

    // Seed v1 with state + thumbnail
    let v1_state = b"COMMIT-V1-MUST-SURVIVE".to_vec();
    let form1 = Form::new()
        .part("state", Part::bytes(v1_state.clone()).file_name("s.state"))
        .part("thumbnail", Part::bytes(png.clone()).file_name("s.png"));
    let r1 = h
        .client
        .post(format!(
            "{}/api/saves/{}?buildId={}&slot=1&baseRevision=0",
            h.base_url, rb.rom_id, rb.build_id
        ))
        .header("Cookie", &player.cookie_header)
        .multipart(form1)
        .send()
        .await
        .unwrap();
    assert_eq!(r1.status(), StatusCode::OK);
    let (v1_path, v1_thumb): (String, Option<String>) = sqlx::query_as(
        "SELECT file_path, thumbnail_path FROM save_states WHERE user_id = $1 AND rom_build_id = $2 AND slot = 1",
    )
    .bind(player.user.id)
    .bind(rb.build_id)
    .fetch_one(&h.pool)
    .await
    .unwrap();
    let v1_thumb = v1_thumb.expect("v1 thumb");

    // Install deferred constraint trigger so INSERT/UPDATE succeeds and COMMIT itself fails!
    sqlx::raw_sql(
        "CREATE TABLE pa_test_commit_fault (fail_now BOOLEAN NOT NULL);
         INSERT INTO pa_test_commit_fault (fail_now) VALUES (TRUE);
         CREATE OR REPLACE FUNCTION pa_test_fail_on_commit() RETURNS TRIGGER AS $$
         BEGIN
             IF EXISTS (SELECT 1 FROM pa_test_commit_fault WHERE fail_now = TRUE) THEN
                 RAISE EXCEPTION 'injected commit failure';
             END IF;
             RETURN NEW;
         END;
         $$ LANGUAGE plpgsql;
         CREATE CONSTRAINT TRIGGER trg_pa_test_fail_commit
         AFTER UPDATE ON save_states
         DEFERRABLE INITIALLY DEFERRED
         FOR EACH ROW EXECUTE FUNCTION pa_test_fail_on_commit();",
    )
    .execute(&h.pool)
    .await
    .unwrap();

    // 1. Overwrite commit fails -> v2 blob cleaned up, v1 state & thumb completely intact!
    let keys_before_overwrite = written_keys.lock().await.len();
    let r_ov = h
        .client
        .post(format!(
            "{}/api/saves/{}?buildId={}&slot=1&baseRevision=1",
            h.base_url, rb.rom_id, rb.build_id
        ))
        .header("Cookie", &player.cookie_header)
        .body(b"V2-COMMIT-ROLLED-BACK".to_vec())
        .send()
        .await
        .unwrap();
    assert_eq!(r_ov.status(), StatusCode::INTERNAL_SERVER_ERROR);

    let all_written = written_keys.lock().await.clone();
    assert_eq!(all_written.len(), keys_before_overwrite + 1);
    let rolled_back_v2_key = all_written.last().unwrap();
    assert!(
        !h.state
            .blob_store()
            .key_exists(rolled_back_v2_key)
            .await
            .unwrap(),
        "new immutable blob must be deleted when DB commit fails"
    );
    assert!(h.state.blob_store().key_exists(&v1_path).await.unwrap());
    assert!(h.state.blob_store().key_exists(&v1_thumb).await.unwrap());

    // 2. Delete commit fails -> v1 DB row and blobs must remain intact!
    let r_del = h
        .client
        .delete(format!(
            "{}/api/saves/{}?buildId={}&slot=1&baseRevision=1",
            h.base_url, rb.rom_id, rb.build_id
        ))
        .header("Cookie", &player.cookie_header)
        .send()
        .await
        .unwrap();
    assert_eq!(r_del.status(), StatusCode::INTERNAL_SERVER_ERROR);

    let (status_after, rev_after, path_after): (i16, i64, String) = sqlx::query_as(
        "SELECT status, revision, file_path FROM save_states WHERE user_id = $1 AND rom_build_id = $2 AND slot = 1",
    )
    .bind(player.user.id)
    .bind(rb.build_id)
    .fetch_one(&h.pool)
    .await
    .unwrap();
    assert_eq!(status_after, 1);
    assert_eq!(rev_after, 1);
    assert_eq!(path_after, v1_path);

    let get_state = h
        .client
        .get(format!(
            "{}/api/saves/{}?buildId={}&slot=1",
            h.base_url, rb.rom_id, rb.build_id
        ))
        .header("Cookie", &player.cookie_header)
        .send()
        .await
        .unwrap();
    assert_eq!(get_state.status(), StatusCode::OK);
    assert_eq!(get_state.bytes().await.unwrap().as_ref(), v1_state);

    let get_thumb = h
        .client
        .get(format!(
            "{}/api/saves/{}/thumbnail?buildId={}&slot=1",
            h.base_url, rb.rom_id, rb.build_id
        ))
        .header("Cookie", &player.cookie_header)
        .send()
        .await
        .unwrap();
    assert_eq!(get_thumb.status(), StatusCode::OK);
    assert_eq!(get_thumb.bytes().await.unwrap().as_ref(), png);

    h.cleanup().await;
}

#[tokio::test]
async fn concurrent_same_slot_optimistic_concurrency_and_tombstone_no_resurrect() {
    let h = TestHarness::start().await;
    let player = h.create_user("occ_player", "user").await;
    let rb = h.seed_rom_and_build(player.user.id, "occ_game", true).await;

    // Seed slot 1 at revision 1
    let init = h
        .client
        .post(format!(
            "{}/api/saves/{}?buildId={}&slot=1&baseRevision=0",
            h.base_url, rb.rom_id, rb.build_id
        ))
        .header("Cookie", &player.cookie_header)
        .body(b"REV-1".to_vec())
        .send()
        .await
        .unwrap();
    assert_eq!(init.status(), StatusCode::OK);
    assert_eq!(init.json::<Value>().await.unwrap()["revision"], 1);

    // 8 concurrent writers all claiming baseRevision=1 -> exactly 1 wins (200), 7 get 409 save_conflict
    let barrier = Arc::new(tokio::sync::Barrier::new(8));
    let mut handles = Vec::with_capacity(8);
    let mut payloads = Vec::with_capacity(8);
    for i in 0..8usize {
        let payload =
            format!("CONCURRENT-OCC-WRITER-{i:02}-{}", "Z".repeat((i + 1) * 19)).into_bytes();
        payloads.push(payload.clone());
        let client = h.client.clone();
        let url = format!(
            "{}/api/saves/{}?buildId={}&slot=1&baseRevision=1",
            h.base_url, rb.rom_id, rb.build_id
        );
        let cookie = player.cookie_header.clone();
        let b = barrier.clone();
        handles.push(tokio::spawn(async move {
            b.wait().await;
            let resp = client
                .post(&url)
                .header("Cookie", &cookie)
                .body(payload.clone())
                .send()
                .await
                .unwrap();
            let status = resp.status();
            let json: Value = resp.json().await.unwrap();
            (status, json, payload)
        }));
    }

    let mut winners = Vec::new();
    let mut conflicts = 0usize;
    for handle in handles {
        let (status, body, payload) = handle.await.unwrap();
        if status == StatusCode::OK {
            assert_eq!(body["revision"], 2);
            winners.push(payload);
        } else {
            assert_eq!(status, StatusCode::CONFLICT, "unexpected {status}: {body}");
            assert_eq!(body["code"], "save_conflict");
            assert_eq!(body["current"]["revision"], 2);
            assert!(body["current"]["deletedAt"].is_null());
            conflicts += 1;
        }
    }
    assert_eq!(winners.len(), 1);
    assert_eq!(conflicts, 7);

    // Winner's bytes are intact in storage
    let dl = h
        .client
        .get(format!(
            "{}/api/saves/{}?buildId={}&slot=1",
            h.base_url, rb.rom_id, rb.build_id
        ))
        .header("Cookie", &player.cookie_header)
        .send()
        .await
        .unwrap();
    assert_eq!(dl.status(), StatusCode::OK);
    assert_eq!(dl.bytes().await.unwrap().as_ref(), winners[0]);

    // Delete writes tombstone (revision 3)
    let del = h
        .client
        .delete(format!(
            "{}/api/saves/{}?buildId={}&slot=1&baseRevision=2",
            h.base_url, rb.rom_id, rb.build_id
        ))
        .header("Cookie", &player.cookie_header)
        .send()
        .await
        .unwrap();
    assert_eq!(del.status(), StatusCode::OK);
    let del_json: Value = del.json().await.unwrap();
    assert_eq!(del_json["revision"], 3);
    assert!(del_json["deletedAt"].as_str().is_some());

    // Old device cannot silently resurrect via missing baseRevision or stale baseRevision 0/1/2
    for q in ["", "&baseRevision=0", "&baseRevision=1", "&baseRevision=2"] {
        let attempt = h
            .client
            .post(format!(
                "{}/api/saves/{}?buildId={}&slot=1{q}",
                h.base_url, rb.rom_id, rb.build_id
            ))
            .header("Cookie", &player.cookie_header)
            .body(b"STALE-RESURRECT".to_vec())
            .send()
            .await
            .unwrap();
        assert_eq!(attempt.status(), StatusCode::CONFLICT, "query={q}");
        let body: Value = attempt.json().await.unwrap();
        assert_eq!(body["code"], "save_conflict");
        assert_eq!(body["current"]["revision"], 3);
        assert!(body["current"]["deletedAt"].as_str().is_some());
    }

    // /slots shows the tombstone
    let slots: Value = h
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
    let s1 = &slots["slots"][0];
    assert_eq!(s1["slot"], 1);
    assert_eq!(s1["revision"], 3);
    assert_eq!(s1["size"], 0);
    assert!(s1["deletedAt"].as_str().is_some());

    h.cleanup().await;
}

#[tokio::test]
async fn multipart_limits_auth_before_body_and_png_validation() {
    use reqwest::multipart::{Form, Part};

    let h = TestHarness::start_with_max_state_bytes(1024 * 1024).await;
    let alice = h.create_user("alice_mp", "user").await;
    let bob = h.create_user("bob_mp", "user").await;
    let private_rb = h
        .seed_rom_and_build(alice.user.id, "alice_priv_mp", false)
        .await;
    let public_rb = h
        .seed_rom_and_build(alice.user.id, "alice_pub_mp", true)
        .await;

    // 1. Unknown multipart field with 2 MiB junk -> rejected 400 (not 200!)
    // Use in-process ServiceExt::oneshot so early rejection without draining 2 MiB doesn't trigger
    // Windows loopback TCP RST (WSAECONNABORTED 10053).
    use tower::ServiceExt as _;
    let app = build_app(h.state.clone());

    let boundary = "----PaTestBoundaryJunk";
    let mut junk_mp = Vec::new();
    junk_mp.extend_from_slice(
        format!("--{boundary}\r\nContent-Disposition: form-data; name=\"junk\"\r\n\r\n").as_bytes(),
    );
    junk_mp.extend(std::iter::repeat_n(0x41u8, 2 * 1024 * 1024));
    junk_mp.extend_from_slice(
        format!(
            "\r\n--{boundary}\r\nContent-Disposition: form-data; name=\"state\"; filename=\"s.state\"\r\n\r\nVALID-SMALL\r\n--{boundary}--\r\n"
        )
        .as_bytes(),
    );
    let junk_req = http::Request::builder()
        .method("POST")
        .uri(format!(
            "/api/saves/{}?buildId={}&slot=0",
            public_rb.rom_id, public_rb.build_id
        ))
        .header("Cookie", &alice.cookie_header)
        .header(
            "Content-Type",
            format!("multipart/form-data; boundary={boundary}"),
        )
        .header("Content-Length", junk_mp.len().to_string())
        .body(axum::body::Body::from(junk_mp))
        .unwrap();
    let junk_res = app.clone().oneshot(junk_req).await.unwrap();
    assert_eq!(junk_res.status(), StatusCode::BAD_REQUEST);

    // 2. Auth/param check runs BEFORE body size check (0 bytes polled from stream!)
    let polled_bytes = Arc::new(AtomicUsize::new(0));
    let make_counting_body = |len: usize, counter: Arc<AtomicUsize>| {
        let stream = futures_util::stream::once(async move {
            counter.fetch_add(len, Ordering::SeqCst);
            Ok::<_, std::io::Error>(Bytes::from(vec![0x55u8; len]))
        });
        axum::body::Body::from_stream(stream)
    };
    let big_len = 1024 * 1024 + 1024;
    let bob_priv_req = http::Request::builder()
        .method("POST")
        .uri(format!(
            "/api/saves/{}?buildId={}&slot=0",
            private_rb.rom_id, private_rb.build_id
        ))
        .header("Cookie", &bob.cookie_header)
        .header("Content-Length", big_len.to_string())
        .body(make_counting_body(big_len, polled_bytes.clone()))
        .unwrap();
    let bob_priv_res = app.clone().oneshot(bob_priv_req).await.unwrap();
    assert_eq!(bob_priv_res.status(), StatusCode::FORBIDDEN);
    assert_eq!(
        polled_bytes.load(Ordering::SeqCst),
        0,
        "server must not read body bytes before auth check"
    );

    let bob_bad_slot_req = http::Request::builder()
        .method("POST")
        .uri(format!(
            "/api/saves/{}?buildId={}&slot=999",
            public_rb.rom_id, public_rb.build_id
        ))
        .header("Cookie", &bob.cookie_header)
        .header("Content-Length", big_len.to_string())
        .body(make_counting_body(big_len, polled_bytes.clone()))
        .unwrap();
    let bob_bad_slot = app.oneshot(bob_bad_slot_req).await.unwrap();
    assert_eq!(bob_bad_slot.status(), StatusCode::BAD_REQUEST);
    assert_eq!(
        polled_bytes.load(Ordering::SeqCst),
        0,
        "server must not read body bytes before slot validation"
    );

    // 3. Oversized text field in multipart -> rejected
    let big_slot_form = Form::new()
        .text("slot", "0".repeat(128))
        .part("state", Part::bytes(b"ABC".to_vec()));
    let big_slot_res = h
        .client
        .post(format!(
            "{}/api/saves/{}?buildId={}",
            h.base_url, public_rb.rom_id, public_rb.build_id
        ))
        .header("Cookie", &alice.cookie_header)
        .multipart(big_slot_form)
        .send()
        .await
        .unwrap();
    assert_eq!(big_slot_res.status(), StatusCode::PAYLOAD_TOO_LARGE);

    // 4. Fake PNG (magic bytes only + garbage) rejected on both multipart & PUT /thumbnail
    let fake_png = b"\x89PNG\r\n\x1a\nGARBAGE-NOT-A-REAL-PNG".to_vec();
    let bad_mp_png = Form::new()
        .part("state", Part::bytes(b"STATE-OK".to_vec()))
        .part(
            "thumbnail",
            Part::bytes(fake_png.clone()).file_name("fake.png"),
        );
    let bad_mp_res = h
        .client
        .post(format!(
            "{}/api/saves/{}?buildId={}&slot=0",
            h.base_url, public_rb.rom_id, public_rb.build_id
        ))
        .header("Cookie", &alice.cookie_header)
        .multipart(bad_mp_png)
        .send()
        .await
        .unwrap();
    assert_eq!(bad_mp_res.status(), StatusCode::BAD_REQUEST);

    // Save valid slot 0 then verify PUT /thumbnail rejects fake PNG & bumps ?v= on real PNG
    let ok_save = h
        .client
        .post(format!(
            "{}/api/saves/{}?buildId={}&slot=0",
            h.base_url, public_rb.rom_id, public_rb.build_id
        ))
        .header("Cookie", &alice.cookie_header)
        .body(b"VALID-0".to_vec())
        .send()
        .await
        .unwrap();
    assert_eq!(ok_save.status(), StatusCode::OK);

    let bad_put = h
        .client
        .put(format!(
            "{}/api/saves/{}/thumbnail?buildId={}&slot=0",
            h.base_url, public_rb.rom_id, public_rb.build_id
        ))
        .header("Cookie", &alice.cookie_header)
        .body(fake_png)
        .send()
        .await
        .unwrap();
    assert_eq!(bad_put.status(), StatusCode::BAD_REQUEST);

    let png = sample_png_bytes();
    let t1: Value = h
        .client
        .put(format!(
            "{}/api/saves/{}/thumbnail?buildId={}&slot=0",
            h.base_url, public_rb.rom_id, public_rb.build_id
        ))
        .header("Cookie", &alice.cookie_header)
        .body(png.clone())
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    let t2: Value = h
        .client
        .put(format!(
            "{}/api/saves/{}/thumbnail?buildId={}&slot=0",
            h.base_url, public_rb.rom_id, public_rb.build_id
        ))
        .header("Cookie", &alice.cookie_header)
        .body(png)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_ne!(t1["thumbnailUrl"], t2["thumbnailUrl"]);
    assert!(t2["revision"].as_i64().unwrap() > t1["revision"].as_i64().unwrap());

    h.cleanup().await;
}

#[tokio::test]
async fn private_or_deleted_rom_allows_own_save_list_download_delete_only() {
    use reqwest::multipart::{Form, Part};

    let h = TestHarness::start().await;
    let alice = h.create_user("alice_own", "user").await;
    let bob = h.create_user("bob_own", "user").await;
    let charlie = h.create_user("charlie_none", "user").await;
    let rb = h
        .seed_rom_and_build(alice.user.id, "shared_then_priv", true)
        .await;
    let png = sample_png_bytes();

    // Bob saves slot 1 (with thumbnail) and SRAM while ROM is public
    let bob_state = b"BOB-STATE-BEFORE-PRIV".to_vec();
    let form = Form::new()
        .part("state", Part::bytes(bob_state.clone()))
        .part("thumbnail", Part::bytes(png.clone()));
    assert_eq!(
        h.client
            .post(format!(
                "{}/api/saves/{}?buildId={}&slot=1&baseRevision=0",
                h.base_url, rb.rom_id, rb.build_id
            ))
            .header("Cookie", &bob.cookie_header)
            .multipart(form)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::OK
    );
    let bob_sram = b"BOB-SRAM-BEFORE-DEL".to_vec();
    assert_eq!(
        h.client
            .post(format!(
                "{}/api/saves/{}?buildId={}&slot=-1&baseRevision=0",
                h.base_url, rb.rom_id, rb.build_id
            ))
            .header("Cookie", &bob.cookie_header)
            .body(bob_sram.clone())
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::OK
    );

    // 1. Alice turns ROM private
    sqlx::query("UPDATE roms SET is_public = FALSE WHERE id = $1")
        .bind(rb.rom_id)
        .execute(&h.pool)
        .await
        .unwrap();

    // Bob can still list, download state, download thumbnail, and delete slot 1
    assert_eq!(
        h.client
            .get(format!(
                "{}/api/saves/{}/slots?buildId={}",
                h.base_url, rb.rom_id, rb.build_id
            ))
            .header("Cookie", &bob.cookie_header)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::OK
    );
    let dl1 = h
        .client
        .get(format!(
            "{}/api/saves/{}?buildId={}&slot=1",
            h.base_url, rb.rom_id, rb.build_id
        ))
        .header("Cookie", &bob.cookie_header)
        .send()
        .await
        .unwrap();
    assert_eq!(dl1.status(), StatusCode::OK);
    assert_eq!(dl1.bytes().await.unwrap().as_ref(), bob_state);

    let dl_t = h
        .client
        .get(format!(
            "{}/api/saves/{}/thumbnail?buildId={}&slot=1",
            h.base_url, rb.rom_id, rb.build_id
        ))
        .header("Cookie", &bob.cookie_header)
        .send()
        .await
        .unwrap();
    assert_eq!(dl_t.status(), StatusCode::OK);

    assert_eq!(
        h.client
            .delete(format!(
                "{}/api/saves/{}?buildId={}&slot=1&force=1",
                h.base_url, rb.rom_id, rb.build_id
            ))
            .header("Cookie", &bob.cookie_header)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::OK
    );

    // Bob CANNOT write new saves or thumbnails to private ROM
    assert_eq!(
        h.client
            .post(format!(
                "{}/api/saves/{}?buildId={}&slot=2&baseRevision=0",
                h.base_url, rb.rom_id, rb.build_id
            ))
            .header("Cookie", &bob.cookie_header)
            .body(b"BLOCKED".to_vec())
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::FORBIDDEN
    );

    // Charlie (no saves) gets 403
    assert_eq!(
        h.client
            .get(format!(
                "{}/api/saves/{}/slots?buildId={}",
                h.base_url, rb.rom_id, rb.build_id
            ))
            .header("Cookie", &charlie.cookie_header)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::FORBIDDEN
    );

    // 2. Alice soft-deletes ROM (status = 0)
    sqlx::query("UPDATE roms SET status = 0 WHERE id = $1")
        .bind(rb.rom_id)
        .execute(&h.pool)
        .await
        .unwrap();

    // Bob can still download and delete his SRAM
    let dl_sram = h
        .client
        .get(format!(
            "{}/api/saves/{}?buildId={}&slot=-1",
            h.base_url, rb.rom_id, rb.build_id
        ))
        .header("Cookie", &bob.cookie_header)
        .send()
        .await
        .unwrap();
    assert_eq!(dl_sram.status(), StatusCode::OK);
    assert_eq!(dl_sram.bytes().await.unwrap().as_ref(), bob_sram);

    assert_eq!(
        h.client
            .delete(format!(
                "{}/api/saves/{}?buildId={}&slot=-1&force=1",
                h.base_url, rb.rom_id, rb.build_id
            ))
            .header("Cookie", &bob.cookie_header)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::OK
    );

    // Bob cannot write new save to deleted ROM; Charlie gets 404
    assert_eq!(
        h.client
            .post(format!(
                "{}/api/saves/{}?buildId={}&slot=3&baseRevision=0",
                h.base_url, rb.rom_id, rb.build_id
            ))
            .header("Cookie", &bob.cookie_header)
            .body(b"BLOCKED".to_vec())
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        h.client
            .get(format!(
                "{}/api/saves/{}/slots?buildId={}",
                h.base_url, rb.rom_id, rb.build_id
            ))
            .header("Cookie", &charlie.cookie_header)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::NOT_FOUND
    );

    h.cleanup().await;
}

#[tokio::test]
async fn legacy_file_path_remains_readable_and_replaced_safely() {
    let h = TestHarness::start().await;
    let player = h.create_user("legacy_player", "user").await;
    let rb = h
        .seed_rom_and_build(player.user.id, "legacy_game", true)
        .await;
    let png = sample_png_bytes();

    let legacy_data_key = format!(
        "saves/{}/{}/slot-1.state",
        player.user.id, rb.build_fingerprint
    );
    let legacy_thumb_key = format!(
        "saves/{}/{}/slot-1.png",
        player.user.id, rb.build_fingerprint
    );
    let legacy_bytes = b"LEGACY-SAVE-FORMAT-BYTES".to_vec();
    h.state
        .blob_store()
        .put_keyed_bytes(&legacy_data_key, Bytes::from(legacy_bytes.clone()), None)
        .await
        .unwrap();
    h.state
        .blob_store()
        .put_keyed_bytes(
            &legacy_thumb_key,
            Bytes::from(png.clone()),
            Some("image/png"),
        )
        .await
        .unwrap();

    sqlx::query(
        "INSERT INTO save_states
           (user_id, rom_id, rom_build_id, build_fingerprint, core_artifact_fingerprint,
            content_manifest_sha256, slot, storage_backend, file_path, file_size,
            thumbnail_path, thumbnail_size, status, revision)
         VALUES ($1, $2, $3, $4, $5, $6, 1, 'local', $7, $8, $9, $10, 1, 1)",
    )
    .bind(player.user.id)
    .bind(rb.rom_id)
    .bind(rb.build_id)
    .bind(&rb.build_fingerprint)
    .bind(&rb.core_artifact_fingerprint)
    .bind(&rb.content_manifest_sha256)
    .bind(&legacy_data_key)
    .bind(legacy_bytes.len() as i64)
    .bind(&legacy_thumb_key)
    .bind(png.len() as i64)
    .execute(&h.pool)
    .await
    .unwrap();

    // Legacy state & thumbnail remain readable
    let dl = h
        .client
        .get(format!(
            "{}/api/saves/{}?buildId={}&slot=1",
            h.base_url, rb.rom_id, rb.build_id
        ))
        .header("Cookie", &player.cookie_header)
        .send()
        .await
        .unwrap();
    assert_eq!(dl.status(), StatusCode::OK);
    assert_eq!(dl.bytes().await.unwrap().as_ref(), legacy_bytes);

    let dl_t = h
        .client
        .get(format!(
            "{}/api/saves/{}/thumbnail?buildId={}&slot=1",
            h.base_url, rb.rom_id, rb.build_id
        ))
        .header("Cookie", &player.cookie_header)
        .send()
        .await
        .unwrap();
    assert_eq!(dl_t.status(), StatusCode::OK);
    assert_eq!(dl_t.bytes().await.unwrap().as_ref(), png);

    // Overwrite writes a NEW immutable key and deletes old legacy files post-commit
    let new_bytes = b"NEW-IMMUTABLE-KEY-BYTES".to_vec();
    let up = h
        .client
        .post(format!(
            "{}/api/saves/{}?buildId={}&slot=1&baseRevision=1",
            h.base_url, rb.rom_id, rb.build_id
        ))
        .header("Cookie", &player.cookie_header)
        .body(new_bytes.clone())
        .send()
        .await
        .unwrap();
    assert_eq!(up.status(), StatusCode::OK);
    assert_eq!(up.json::<Value>().await.unwrap()["revision"], 2);

    let (new_key,): (String,) = sqlx::query_as(
        "SELECT file_path FROM save_states WHERE user_id = $1 AND rom_build_id = $2 AND slot = 1",
    )
    .bind(player.user.id)
    .bind(rb.build_id)
    .fetch_one(&h.pool)
    .await
    .unwrap();
    assert_ne!(new_key, legacy_data_key);
    assert!(h.state.blob_store().key_exists(&new_key).await.unwrap());
    assert!(
        !h.state
            .blob_store()
            .key_exists(&legacy_data_key)
            .await
            .unwrap()
    );
    assert!(
        !h.state
            .blob_store()
            .key_exists(&legacy_thumb_key)
            .await
            .unwrap()
    );

    h.cleanup().await;
}

#[tokio::test]
async fn saves_mine_pagination_metadata_version_switch_and_zero_blob_probes() {
    let key_exists_calls = Arc::new(AtomicUsize::new(0));
    let ke = key_exists_calls.clone();
    let h = TestHarness::start_with_config(
        ServerConfig::default(),
        Some(Arc::new(move |inner| {
            Arc::new(FaultInjectingBlobStore {
                inner,
                fail_all_puts: Arc::new(AtomicBool::new(false)),
                fail_png_puts: Arc::new(AtomicBool::new(false)),
                key_exists_calls: ke.clone(),
                written_keys: Arc::new(tokio::sync::Mutex::new(Vec::new())),
            })
        })),
    )
    .await;

    let player = h.create_user("mine_user", "user").await;
    let rb1 = h
        .seed_rom_and_build(player.user.id, "contra_100", true)
        .await;
    let rb2 = h
        .seed_rom_and_build(player.user.id, "mario_other", true)
        .await;

    // Set special literal title with `%` and `_` to verify ILIKE escaping
    sqlx::query("UPDATE roms SET title = '魂斗罗_100%' WHERE id = $1")
        .bind(rb1.rom_id)
        .execute(&h.pool)
        .await
        .unwrap();

    // Create a second build for rb1 and switch active_build_id to simulate a version update
    let (core_id, asset_id, archive_sha): (i64, i64, String) = sqlx::query_as(
        "SELECT core_artifact_id, archive_asset_id, archive_sha256 FROM rom_builds WHERE id = $1",
    )
    .bind(rb1.build_id)
    .fetch_one(&h.pool)
    .await
    .unwrap();
    let new_fp = sha256_hex(b"build-2-fp");
    let new_manifest = sha256_hex(b"build-2-manifest");
    let (build2_id,): (i64,) = sqlx::query_as(
        "INSERT INTO rom_builds
           (rom_id, core_artifact_id, archive_asset_id, archive_sha256,
            content_manifest_sha256, build_fingerprint, static_status, archive_layout)
         VALUES ($1, $2, $3, $4, $5, $6, 'complete', 'standalone')
         RETURNING id",
    )
    .bind(rb1.rom_id)
    .bind(core_id)
    .bind(asset_id)
    .bind(&archive_sha)
    .bind(&new_manifest)
    .bind(&new_fp)
    .fetch_one(&h.pool)
    .await
    .unwrap();

    // Save 3 slots on rb1 build1 + 1 slot on rb2
    for slot in 0..3 {
        assert_eq!(
            h.client
                .post(format!(
                    "{}/api/saves/{}?buildId={}&slot={slot}&baseRevision=0",
                    h.base_url, rb1.rom_id, rb1.build_id
                ))
                .header("Cookie", &player.cookie_header)
                .body(format!("STATE-{slot}").into_bytes())
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::OK
        );
    }
    assert_eq!(
        h.client
            .post(format!(
                "{}/api/saves/{}?buildId={}&slot=0&baseRevision=0",
                h.base_url, rb2.rom_id, rb2.build_id
            ))
            .header("Cookie", &player.cookie_header)
            .body(b"MARIO-0".to_vec())
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::OK
    );

    // Switch rb1 active_build_id to build2
    sqlx::query("UPDATE roms SET active_build_id = $1, version_label = 'v2.0' WHERE id = $2")
        .bind(build2_id)
        .bind(rb1.rom_id)
        .execute(&h.pool)
        .await
        .unwrap();

    // /slots must NOT call blob_store.key_exists at all!
    key_exists_calls.store(0, Ordering::SeqCst);
    let slots_res = h
        .client
        .get(format!(
            "{}/api/saves/{}/slots?buildId={}",
            h.base_url, rb1.rom_id, rb1.build_id
        ))
        .header("Cookie", &player.cookie_header)
        .send()
        .await
        .unwrap();
    assert_eq!(slots_res.status(), StatusCode::OK);
    assert_eq!(key_exists_calls.load(Ordering::SeqCst), 0);

    // /api/saves/mine pagination + metadata
    let page1: Value = h
        .client
        .get(format!("{}/api/saves/mine?page=1&limit=2", h.base_url))
        .header("Cookie", &player.cookie_header)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(page1["total"], 4);
    assert_eq!(page1["page"], 1);
    assert_eq!(page1["limit"], 2);
    assert_eq!(page1["hasMore"], true);
    assert_eq!(page1["saves"].as_array().unwrap().len(), 2);

    // Limit is capped at 100
    let capped: Value = h
        .client
        .get(format!("{}/api/saves/mine?limit=999", h.base_url))
        .header("Cookie", &player.cookie_header)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(capped["limit"], 100);

    // Literal `%` search matches only `魂斗罗_100%` and shows old build metadata
    let filtered: Value = h
        .client
        .get(format!("{}/api/saves/mine?q=100%25", h.base_url))
        .header("Cookie", &player.cookie_header)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(filtered["total"], 3);
    let sample = &filtered["saves"][0];
    assert_eq!(sample["romTitle"], "魂斗罗_100%");
    assert_eq!(sample["platform"], "nes");
    assert_eq!(sample["coreName"], "fceumm");
    assert_eq!(sample["activeBuildId"], build2_id);
    assert_eq!(sample["isCurrentBuild"], false);
    assert_eq!(sample["romAvailable"], true);

    h.cleanup().await;
}

#[tokio::test]
async fn rate_limit_save_quota_and_settings_max_state_bytes() {
    let cfg = ServerConfig {
        max_state_bytes: 4096,
        max_user_save_quota_bytes: 2048,
        rate_limit_save_per_min: 4,
        ..Default::default()
    };

    let h = TestHarness::start_with_config(cfg, None).await;
    let user = h.create_user("quota_user", "user").await;
    let admin = h.create_user("quota_admin", "admin").await;
    let rb = h.seed_rom_and_build(user.user.id, "quota_game", true).await;

    // 1. /api/settings exposes maxStateBytes & maxUserSaveQuotaBytes
    let settings: Value = h
        .client
        .get(format!("{}/api/settings", h.base_url))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(settings["maxStateBytes"], 4096);
    assert_eq!(settings["maxUserSaveQuotaBytes"], 2048);

    // 2. Per-user save quota enforcement (slot 0 = 1500B OK, slot 1 = 1000B -> 413, overwrite slot 0 = 1800B OK)
    assert_eq!(
        h.client
            .post(format!(
                "{}/api/saves/{}?buildId={}&slot=0&baseRevision=0",
                h.base_url, rb.rom_id, rb.build_id
            ))
            .header("Cookie", &user.cookie_header)
            .body(vec![0x11u8; 1500])
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::OK
    );
    assert_eq!(
        h.client
            .post(format!(
                "{}/api/saves/{}?buildId={}&slot=1&baseRevision=0",
                h.base_url, rb.rom_id, rb.build_id
            ))
            .header("Cookie", &user.cookie_header)
            .body(vec![0x22u8; 1000])
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::PAYLOAD_TOO_LARGE
    );
    assert_eq!(
        h.client
            .post(format!(
                "{}/api/saves/{}?buildId={}&slot=0&baseRevision=1",
                h.base_url, rb.rom_id, rb.build_id
            ))
            .header("Cookie", &user.cookie_header)
            .body(vec![0x33u8; 1800])
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::OK
    );

    // 3. 5th rapid request triggers 429 rate limit
    assert_eq!(
        h.client
            .post(format!(
                "{}/api/saves/{}?buildId={}&slot=0&baseRevision=2",
                h.base_url, rb.rom_id, rb.build_id
            ))
            .header("Cookie", &user.cookie_header)
            .body(vec![0x44u8; 10])
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::OK
    );
    assert_eq!(
        h.client
            .post(format!(
                "{}/api/saves/{}?buildId={}&slot=0&baseRevision=3",
                h.base_url, rb.rom_id, rb.build_id
            ))
            .header("Cookie", &user.cookie_header)
            .body(vec![0x55u8; 10])
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::TOO_MANY_REQUESTS
    );

    // 4. Admin is exempt from save quota
    assert_eq!(
        h.client
            .post(format!(
                "{}/api/saves/{}?buildId={}&slot=0&baseRevision=0",
                h.base_url, rb.rom_id, rb.build_id
            ))
            .header("Cookie", &admin.cookie_header)
            .body(vec![0x66u8; 3000])
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::OK
    );

    h.cleanup().await;
}

#[tokio::test]
async fn delete_save_requires_base_revision_or_force() {
    let h = TestHarness::start().await;
    let owner = h.create_user("del_guard_owner", "user").await;
    let rb = h.seed_rom_and_build(owner.user.id, "del_guard", true).await;

    let up = h
        .client
        .post(format!(
            "{}/api/saves/{}?buildId={}&slot=1&baseRevision=0",
            h.base_url, rb.rom_id, rb.build_id
        ))
        .header("Cookie", &owner.cookie_header)
        .body(b"PROTECTED-SAVE-V1".to_vec())
        .send()
        .await
        .unwrap();
    assert_eq!(up.status(), StatusCode::OK);
    let up_json: Value = up.json().await.unwrap();
    assert_eq!(up_json["revision"], 1);

    let missing = h
        .client
        .delete(format!(
            "{}/api/saves/{}?buildId={}&slot=1",
            h.base_url, rb.rom_id, rb.build_id
        ))
        .header("Cookie", &owner.cookie_header)
        .send()
        .await
        .unwrap();
    assert_eq!(missing.status(), StatusCode::BAD_REQUEST);
    let missing_json: Value = missing.json().await.unwrap();
    assert_eq!(missing_json["code"], "base_revision_required");

    let still_there = h
        .client
        .get(format!(
            "{}/api/saves/{}?buildId={}&slot=1",
            h.base_url, rb.rom_id, rb.build_id
        ))
        .header("Cookie", &owner.cookie_header)
        .send()
        .await
        .unwrap();
    assert_eq!(still_there.status(), StatusCode::OK);
    assert_eq!(
        still_there.bytes().await.unwrap().as_ref(),
        b"PROTECTED-SAVE-V1"
    );

    let stale = h
        .client
        .delete(format!(
            "{}/api/saves/{}?buildId={}&slot=1&baseRevision=99",
            h.base_url, rb.rom_id, rb.build_id
        ))
        .header("Cookie", &owner.cookie_header)
        .send()
        .await
        .unwrap();
    assert_eq!(stale.status(), StatusCode::CONFLICT);
    assert_eq!(
        stale.json::<Value>().await.unwrap()["code"],
        "save_conflict"
    );

    let forced = h
        .client
        .delete(format!(
            "{}/api/saves/{}?buildId={}&slot=1&force=1",
            h.base_url, rb.rom_id, rb.build_id
        ))
        .header("Cookie", &owner.cookie_header)
        .send()
        .await
        .unwrap();
    assert_eq!(forced.status(), StatusCode::OK);
    assert_eq!(forced.json::<Value>().await.unwrap()["revision"], 2);

    let up2 = h
        .client
        .post(format!(
            "{}/api/saves/{}?buildId={}&slot=2&baseRevision=0",
            h.base_url, rb.rom_id, rb.build_id
        ))
        .header("Cookie", &owner.cookie_header)
        .body(b"SAVE-SLOT-2".to_vec())
        .send()
        .await
        .unwrap();
    assert_eq!(up2.status(), StatusCode::OK);

    let ok_del = h
        .client
        .delete(format!(
            "{}/api/saves/{}?buildId={}&slot=2&baseRevision=1",
            h.base_url, rb.rom_id, rb.build_id
        ))
        .header("Cookie", &owner.cookie_header)
        .send()
        .await
        .unwrap();
    assert_eq!(ok_del.status(), StatusCode::OK);
    assert_eq!(ok_del.json::<Value>().await.unwrap()["revision"], 2);

    h.cleanup().await;
}
