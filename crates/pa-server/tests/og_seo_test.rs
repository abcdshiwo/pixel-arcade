use std::collections::HashSet;
use std::io::Cursor;
use std::net::SocketAddr;
use std::sync::Arc;

use http::{StatusCode, header};
use image::{ImageFormat, Rgba, RgbaImage};
use pa_netplay::PeerUser;
use pa_server::auth::create_session;
use pa_server::build_app;
use pa_server::config::ServerConfig;
use pa_server::state::{AppState, AuthenticatedUser};
use pa_storage::{
    BlobStore, LocalFsBlobStore, connect_pool, ensure_asset_record, hash_password, run_migrations,
};
use rand::RngCore;
use serde_json::{Value, json};
use sqlx::PgPool;
use tempfile::TempDir;
use tokio::net::TcpListener;
use tokio::task::JoinHandle;
use url::Url;

const SPA_INDEX_TEMPLATE: &str = r##"<!DOCTYPE html>
<html lang="zh-CN">
<head>
  <meta charset="UTF-8">
  <meta name="viewport" content="width=device-width, initial-scale=1.0">
  <meta name="theme-color" content="#0D1117">
  <title>像素游戏厅 · Pixel Arcade</title>
</head>
<body>
  <div id="app"></div>
  <script type="module" src="/assets/main.js"></script>
</body>
</html>
"##;

struct TestHarness {
    admin_db_url: String,
    db_name: String,
    pool: PgPool,
    state: AppState,
    base_url: String,
    client: reqwest::Client,
    server_task: JoinHandle<()>,
    _temp_dir: TempDir,
}

impl TestHarness {
    async fn start() -> Self {
        let admin_db_url = std::env::var("TEST_DATABASE_URL")
            .or_else(|_| std::env::var("PA_TEST_PG_ADMIN_URL"))
            .unwrap_or_else(|_| "postgres://postgres@127.0.0.1:25432/postgres".to_string());

        let mut rnd = [0u8; 6];
        rand::thread_rng().fill_bytes(&mut rnd);
        let db_name = format!("pa_srv_og_{}", hex::encode(rnd));

        let admin_pool = connect_pool(&admin_db_url, 2)
            .await
            .expect("connect to PostgreSQL 17 admin DB");
        sqlx::query(&format!("CREATE DATABASE {db_name}"))
            .execute(&admin_pool)
            .await
            .expect("create isolated pa_srv_og_* test DB");
        admin_pool.close().await;

        let mut db_url = Url::parse(&admin_db_url).expect("parse admin DB URL");
        db_url.set_path(&format!("/{db_name}"));

        let pool = connect_pool(db_url.as_str(), 8)
            .await
            .expect("connect to isolated test DB");
        run_migrations(&pool).await.expect("run migrations");

        let temp_dir = TempDir::new().expect("create temp dir");
        let asset_root = temp_dir.path().join("library-assets");
        let saves_dir = temp_dir.path().join("saves");
        let web_dist_dir = temp_dir.path().join("dist");
        tokio::fs::create_dir_all(&asset_root)
            .await
            .expect("create asset root");
        tokio::fs::create_dir_all(&saves_dir)
            .await
            .expect("create saves dir");
        tokio::fs::create_dir_all(&web_dist_dir)
            .await
            .expect("create web dist dir");
        tokio::fs::write(web_dist_dir.join("index.html"), SPA_INDEX_TEMPLATE)
            .await
            .expect("write SPA index.html template");
        tokio::fs::create_dir_all(web_dist_dir.join("assets"))
            .await
            .expect("create static assets dir");
        tokio::fs::write(
            web_dist_dir.join("assets").join("main.js"),
            "console.log('spa-boot');\n",
        )
        .await
        .expect("write static js asset");

        let blob_store: Arc<dyn BlobStore> =
            Arc::new(LocalFsBlobStore::with_saves_dir(&asset_root, &saves_dir));

        let mut config = ServerConfig::default();
        config.database_url = db_url.to_string();
        config.asset_root = asset_root;
        config.saves_dir = saves_dir;
        config.cores_dir = temp_dir.path().join("cores");
        config.bios_dir = temp_dir.path().join("bios");
        config.web_dist_dir = web_dist_dir;
        config.trust_proxy_headers = true;
        config.rate_limit_upload_per_min = 0;

        let state = AppState::new(config, pool.clone(), blob_store);
        let app = build_app(state.clone());

        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind random localhost TCP port");
        let addr = listener.local_addr().expect("listener local_addr");

        let server_task = tokio::spawn(async move {
            let _ = axum::serve(
                listener,
                app.into_make_service_with_connect_info::<SocketAddr>(),
            )
            .await;
        });

        let client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .expect("build reqwest client");

        Self {
            admin_db_url,
            db_name,
            pool,
            state,
            base_url: format!("http://{addr}"),
            client,
            server_task,
            _temp_dir: temp_dir,
        }
    }

    async fn create_user_with_cookie(
        &self,
        username: &str,
        role: &str,
    ) -> (AuthenticatedUser, String) {
        let pw_hash = hash_password("pass1234".to_string())
            .await
            .expect("hash user password");
        let (id,): (i64,) = sqlx::query_as(
            "INSERT INTO users (username, password_hash, role, status) VALUES ($1, $2, $3, 1) RETURNING id",
        )
        .bind(username)
        .bind(&pw_hash)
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
        let (token, _) = create_session(&self.state, &user, Some("127.0.0.1"), Some("og-test"))
            .await
            .expect("create session");
        (user, format!("session={token}"))
    }

    async fn seed_core_artifact(
        &self,
        core_name: &str,
        display_version: &str,
        hex_char: char,
    ) -> i64 {
        let js_sha = hex_char.to_string().repeat(64);
        let wasm_sha = format!("f{}", &js_sha[1..]);
        let fp = format!("e{}", &js_sha[1..]);

        let js_asset = ensure_asset_record(
            &self.pool,
            "core_js",
            "local",
            &format!("cores/{core_name}.js"),
            Some("application/javascript"),
            128,
            &js_sha,
        )
        .await
        .expect("insert js asset");

        let wasm_asset = ensure_asset_record(
            &self.pool,
            "core_wasm",
            "local",
            &format!("cores/{core_name}.wasm"),
            Some("application/wasm"),
            256,
            &wasm_sha,
        )
        .await
        .expect("insert wasm asset");

        let (core_id,): (i64,) = sqlx::query_as(
            r#"
            INSERT INTO core_artifacts (
                core_name, display_version, source_commit,
                js_asset_id, js_sha256, wasm_asset_id, wasm_sha256,
                artifact_fingerprint, is_enabled
            )
            VALUES ($1, $2, 'abc1234', $3, $4, $5, $6, $7, TRUE)
            RETURNING id
            "#,
        )
        .bind(core_name)
        .bind(display_version)
        .bind(js_asset.id)
        .bind(&js_sha)
        .bind(wasm_asset.id)
        .bind(&wasm_sha)
        .bind(&fp)
        .fetch_one(&self.pool)
        .await
        .expect("insert core_artifact");

        core_id
    }

    async fn seed_rom_with_build(
        &self,
        owner_id: i64,
        core_id: i64,
        title: &str,
        platform: &str,
        set_name: &str,
        is_public: bool,
        flavor: &str,
        seed_byte: u8,
    ) -> (i64, i64) {
        let hex_prefix = format!("{seed_byte:02x}");
        let archive_sha = hex_prefix.repeat(32);
        let manifest_sha = format!("{:02x}", seed_byte.wrapping_add(1)).repeat(32);
        let build_fp = format!("{:02x}", seed_byte.wrapping_add(2)).repeat(32);

        let archive_asset = ensure_asset_record(
            &self.pool,
            "rom_archive",
            "local",
            &format!("cas/{set_name}_{seed_byte}.zip"),
            Some("application/zip"),
            4096,
            &archive_sha,
        )
        .await
        .expect("insert archive asset");

        let (rom_id,): (i64,) = sqlx::query_as(
            r#"
            INSERT INTO roms (
                user_id, title, platform, file_name, file_path, file_size,
                is_public, set_name_normalized, variant_kind, version_label, status
            )
            VALUES ($1, $2, $3, $4, $5, 4096, $6, $7, 'official', 'Rev A', 1)
            RETURNING id
            "#,
        )
        .bind(owner_id)
        .bind(title)
        .bind(platform)
        .bind(format!("{set_name}.zip"))
        .bind(format!("cas/{set_name}_{seed_byte}.zip"))
        .bind(is_public)
        .bind(set_name)
        .fetch_one(&self.pool)
        .await
        .expect("insert rom");

        let details_json: Option<Value> = if flavor == "manual" {
            Some(json!({ "sourceKind": "manual" }))
        } else {
            None
        };

        let (build_id,): (i64,) = sqlx::query_as(
            r#"
            INSERT INTO rom_builds (
                rom_id, core_artifact_id, archive_asset_id, archive_sha256,
                content_manifest_sha256, build_fingerprint, static_status,
                static_failure_details_json, archive_layout
            )
            VALUES ($1, $2, $3, $4, $5, $6, 'complete', $7, 'standalone')
            RETURNING id
            "#,
        )
        .bind(rom_id)
        .bind(core_id)
        .bind(archive_asset.id)
        .bind(&archive_sha)
        .bind(&manifest_sha)
        .bind(&build_fp)
        .bind(details_json)
        .fetch_one(&self.pool)
        .await
        .expect("insert rom_build");

        sqlx::query("UPDATE roms SET active_build_id = $1 WHERE id = $2")
            .bind(build_id)
            .bind(rom_id)
            .execute(&self.pool)
            .await
            .expect("pin active_build_id");

        if flavor == "verified" || flavor == "unverified_batch" {
            let batch_id = format!("batch_{set_name}_{seed_byte}");
            sqlx::query(
                r#"
                INSERT INTO import_batches (
                    id, owner_user_id, cold_source_sha256, manifest_sha256, status
                )
                VALUES ($1, $2, $3, $4, 'published')
                "#,
            )
            .bind(&batch_id)
            .bind(owner_id)
            .bind(&archive_sha)
            .bind(&manifest_sha)
            .execute(&self.pool)
            .await
            .expect("insert import_batch");

            sqlx::query(
                "INSERT INTO batch_build_refs (import_batch_id, rom_build_id) VALUES ($1, $2)",
            )
            .bind(&batch_id)
            .bind(build_id)
            .execute(&self.pool)
            .await
            .expect("insert batch_build_ref");
        }

        if flavor == "verified" {
            let core_fp: String =
                sqlx::query_scalar("SELECT artifact_fingerprint FROM core_artifacts WHERE id = $1")
                    .bind(core_id)
                    .fetch_one(&self.pool)
                    .await
                    .expect("fetch core fp");

            sqlx::query(
                r#"
                INSERT INTO build_validation_runs (
                    rom_build_id, browser_sha256, harness_version,
                    core_artifact_fingerprint, result, acceptance,
                    accepted_at, accepted_by, policy_version
                )
                VALUES ($1, $2, '1.0.0', $3, 'passed', 'accepted', NOW(), $4, 'v1')
                "#,
            )
            .bind(build_id)
            .bind("c".repeat(64))
            .bind(core_fp.trim())
            .bind(owner_id)
            .execute(&self.pool)
            .await
            .expect("insert accepted passed validation");
        }

        (rom_id, build_id)
    }

    async fn insert_room(
        &self,
        code: &str,
        host_user_id: i64,
        rom_id: i64,
        rom_build_id: i64,
        is_public: bool,
        allow_play: bool,
        password_hash: Option<&str>,
    ) {
        sqlx::query(
            r#"
            INSERT INTO rooms (
                code, host_user_id, rom_id, rom_build_id, name,
                is_public, allow_play, password_hash, status
            )
            VALUES ($1, $2, $3, $4, '一起来玩联机房', $5, $6, $7, 1)
            "#,
        )
        .bind(code)
        .bind(host_user_id)
        .bind(rom_id)
        .bind(rom_build_id)
        .bind(is_public)
        .bind(allow_play)
        .bind(password_hash)
        .execute(&self.pool)
        .await
        .expect("insert room");
    }

    async fn shutdown(self) {
        self.server_task.abort();
        self.pool.close().await;

        if let Ok(admin_pool) = connect_pool(&self.admin_db_url, 1).await {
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

fn make_vibrant_test_thumbnail_png(width: u32, height: u32) -> Vec<u8> {
    let mut img = RgbaImage::new(width, height);
    for y in 0..height {
        for x in 0..width {
            // Vivid crimson / gold diagonal arcade flyer pattern
            let r = 235;
            let g = ((x * 220) / width.max(1)) as u8;
            let b = ((y * 80) / height.max(1)) as u8;
            img.put_pixel(x, y, Rgba([r, g, b, 255]));
        }
    }
    let mut out = Vec::new();
    img.write_to(&mut Cursor::new(&mut out), ImageFormat::Png)
        .expect("encode test PNG thumbnail");
    out
}

fn assert_friendly_coop_copy(html: &str) {
    assert!(
        !html.contains("挑战书") && !html.contains("挑战者"),
        "HTML must never contain adversarial '挑战书' or '挑战者' wording: {html}"
    );
    assert!(
        html.contains("一起玩"),
        "HTML must contain friendly co-op '一起玩' wording: {html}"
    );
}

#[tokio::test]
async fn spa_routes_inject_dynamic_og_twitter_canonical_meta_and_respect_privacy_and_xss() {
    let h = TestHarness::start().await;
    let (host_user, _host_cookie) = h.create_user_with_cookie("arcade_host", "admin").await;
    let core_id = h.seed_core_artifact("fbneo", "1.0.0.3", 'a').await;

    let (public_rom_id, public_build_id) = h
        .seed_rom_with_build(
            host_user.id,
            core_id,
            "合金弹头 X",
            "arcade",
            "mslugx",
            true,
            "verified",
            0x11,
        )
        .await;

    let (private_rom_id, _) = h
        .seed_rom_with_build(
            host_user.id,
            core_id,
            "绝密私人测试版 SECRET_PRIVATE_ROM_99",
            "arcade",
            "secret99",
            false,
            "manual",
            0x21,
        )
        .await;

    let (unverified_batch_rom_id, _) = h
        .seed_rom_with_build(
            host_user.id,
            core_id,
            "未验证批次隐藏游戏 UNVERIFIED_BATCH_77",
            "arcade",
            "unv77",
            true,
            "unverified_batch",
            0x31,
        )
        .await;

    let (xss_rom_id, xss_build_id) = h
        .seed_rom_with_build(
            host_user.id,
            core_id,
            r#"恐龙快打"><script>alert('xss'&1)</script>"#,
            "arcade",
            "dino",
            true,
            "manual",
            0x41,
        )
        .await;

    // Seed 2 public open rooms + 1 unlisted open room + 1 closed room
    h.insert_room(
        "AB23CD",
        host_user.id,
        public_rom_id,
        public_build_id,
        true,
        true,
        None,
    )
    .await;
    h.insert_room(
        "WATCH9",
        host_user.id,
        public_rom_id,
        public_build_id,
        true,
        false,
        None,
    )
    .await;
    h.insert_room(
        "XSS777",
        host_user.id,
        xss_rom_id,
        xss_build_id,
        false,
        true,
        None,
    )
    .await;
    h.insert_room(
        "DEAD00",
        host_user.id,
        public_rom_id,
        public_build_id,
        true,
        true,
        None,
    )
    .await;
    sqlx::query("UPDATE rooms SET status = 0, closed_at = NOW() WHERE code = 'DEAD00'")
        .execute(&h.pool)
        .await
        .expect("close DEAD00 room");

    // 1. GET / with proxy headers -> https://arcade.example.com
    let home_res = h
        .client
        .get(format!("{}/", h.base_url))
        .header("X-Forwarded-Proto", "https")
        .header("Host", "arcade.example.com")
        .send()
        .await
        .expect("GET /");
    assert_eq!(home_res.status(), StatusCode::OK);
    let home_html = home_res.text().await.unwrap();
    assert!(home_html.contains("<title>像素游戏厅 · Pixel Arcade 在线怀旧游戏厅</title>"));
    assert!(home_html.contains(r#"<link rel="canonical" href="https://arcade.example.com/">"#));
    assert!(home_html.contains(
        r#"<meta property="og:title" content="像素游戏厅 · Pixel Arcade 在线怀旧游戏厅">"#
    ));
    assert!(home_html.contains(
        r#"<meta property="og:image" content="https://arcade.example.com/api/og/site.png">"#
    ));
    assert!(home_html.contains(r#"<meta property="og:image:width" content="1200">"#));
    assert!(home_html.contains(r#"<meta property="og:image:height" content="630">"#));
    assert!(home_html.contains(r#"<meta name="twitter:card" content="summary_large_image">"#));
    assert_friendly_coop_copy(&home_html);

    // Static bundle files in web/dist must continue being served unmodified
    let static_js = h
        .client
        .get(format!("{}/assets/main.js", h.base_url))
        .send()
        .await
        .expect("GET /assets/main.js");
    assert_eq!(static_js.status(), StatusCode::OK);
    assert_eq!(
        static_js.text().await.unwrap(),
        "console.log('spa-boot');\n"
    );

    // 2. GET /rooms -> reflects exact open public room count (AB23CD + WATCH9 = 2)
    let rooms_html = h
        .client
        .get(format!("{}/rooms", h.base_url))
        .header("X-Forwarded-Proto", "https")
        .header("Host", "arcade.example.com")
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(rooms_html.contains("<title>联机对战大厅 · 像素游戏厅</title>"));
    assert!(rooms_html.contains("当前 2 个公开房间在线"));
    assert!(
        rooms_html.contains(r#"<link rel="canonical" href="https://arcade.example.com/rooms">"#)
    );
    assert_friendly_coop_copy(&rooms_html);

    // 3. GET /play/{public_id} -> exact ROM title, platform, og:image, canonical
    let play_html = h
        .client
        .get(format!("{}/play/{public_rom_id}", h.base_url))
        .header("X-Forwarded-Proto", "https")
        .header("Host", "arcade.example.com")
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(play_html.contains("<title>合金弹头 X (ARCADE) · 在线游玩 | 像素游戏厅</title>"));
    assert!(play_html.contains(&format!(
        r#"<meta property="og:image" content="https://arcade.example.com/api/og/rom/{public_rom_id}.png">"#
    )));
    assert!(play_html.contains(&format!(
        r#"<link rel="canonical" href="https://arcade.example.com/play/{public_rom_id}">"#
    )));
    assert_friendly_coop_copy(&play_html);

    // 4. GET /join/{code} & GET /play/{id}?room={code} -> friendly co-op invite + live seat state
    let join_html = h
        .client
        .get(format!("{}/join/ab23cd", h.base_url))
        .header("X-Forwarded-Proto", "https")
        .header("Host", "arcade.example.com")
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(join_html.contains("<title>一起来玩《合金弹头 X》 · 房间 AB23CD | 像素游戏厅</title>"));
    assert!(join_html.contains(
        "房主 @arcade_host 正在《合金弹头 X》等你一起玩（缺 2P · 来一起玩 · 房间码 AB23CD）"
    ));
    assert!(join_html.contains(
        r#"<meta property="og:image" content="https://arcade.example.com/api/og/room/AB23CD.png">"#
    ));
    assert!(
        join_html
            .contains(r#"<link rel="canonical" href="https://arcade.example.com/join/AB23CD">"#)
    );
    assert_friendly_coop_copy(&join_html);

    // Simulate 2 online peers in RoomHub -> seat_hint transitions to "多人同房游玩中"
    let (_p1, _rx1) = h
        .state
        .room_hub()
        .add_peer(
            "AB23CD",
            pa_netplay::AddPeerOptions {
                host_user_id: host_user.id,
                allow_play: true,
                config_updated_at: None,
                user: Some(PeerUser {
                    id: host_user.id,
                    username: host_user.username.clone(),
                }),
                is_admin: false,
                guest_id: None,
                client_id: Some("tab-1".into()),
                reserve_token: None,
                ice_servers: Vec::new(),
            },
        )
        .expect("add host peer");
    let (_p2, _rx2) = h
        .state
        .room_hub()
        .add_peer(
            "AB23CD",
            pa_netplay::AddPeerOptions {
                host_user_id: host_user.id,
                allow_play: true,
                config_updated_at: None,
                user: None,
                is_admin: false,
                guest_id: Some("guest-test-2".into()),
                client_id: Some("tab-2".into()),
                reserve_token: None,
                ice_servers: Vec::new(),
            },
        )
        .expect("add guest peer");

    let play_with_room_html = h
        .client
        .get(format!("{}/play/{public_rom_id}?room=ab23cd", h.base_url))
        .header("X-Forwarded-Proto", "https")
        .header("Host", "arcade.example.com")
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(play_with_room_html.contains("多人同房游玩中 · 房间码 AB23CD"));
    assert!(
        play_with_room_html
            .contains(r#"<link rel="canonical" href="https://arcade.example.com/join/AB23CD">"#)
    );

    // Spectator-only room -> seat_hint is "围观联机"
    let watch_html = h
        .client
        .get(format!("{}/join/WATCH9", h.base_url))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(watch_html.contains("围观联机 · 房间码 WATCH9"));

    // Closed room -> graceful fallback "房间已结束 · 像素游戏厅"
    let closed_html = h
        .client
        .get(format!("{}/join/DEAD00", h.base_url))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(closed_html.contains("<title>房间已结束 · 像素游戏厅</title>"));

    // 5. Privacy Guard: Private ROM & Unverified Batch ROM must NEVER leak titles in HTML meta!
    let private_play_html = h
        .client
        .get(format!("{}/play/{private_rom_id}", h.base_url))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(
        !private_play_html.contains("SECRET_PRIVATE_ROM_99")
            && !private_play_html.contains("绝密私人测试版"),
        "Private ROM title leaked in unauthenticated HTML: {private_play_html}"
    );
    assert!(private_play_html.contains("<title>像素游戏厅 · Pixel Arcade 在线怀旧游戏厅</title>"));

    let unv_play_html = h
        .client
        .get(format!("{}/play/{unverified_batch_rom_id}", h.base_url))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(
        !unv_play_html.contains("UNVERIFIED_BATCH_77")
            && !unv_play_html.contains("未验证批次隐藏游戏"),
        "Unverified batch ROM title leaked in unauthenticated HTML: {unv_play_html}"
    );

    // 6. Strict HTML & Header XSS Escaping: malicious ROM title + malicious X-Forwarded-Host
    let xss_play_html = h
        .client
        .get(format!("{}/play/{xss_rom_id}", h.base_url))
        .header(
            "X-Forwarded-Host",
            r#"evil.example"><script>alert(999)</script>"#,
        )
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(
        !xss_play_html.contains("<script>alert("),
        "Raw <script> tag must NEVER appear in rendered HTML: {xss_play_html}"
    );
    assert!(
        !xss_play_html.contains("evil.example"),
        "Invalid X-Forwarded-Host characters must be rejected: {xss_play_html}"
    );
    assert!(
        xss_play_html.contains("&quot;&gt;&lt;script&gt;alert(&#39;xss&#39;&amp;1)&lt;/script&gt;")
    );

    let xss_join_html = h
        .client
        .get(format!("{}/join/XSS777", h.base_url))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(!xss_join_html.contains("<script>alert("));
    assert!(
        xss_join_html.contains("&quot;&gt;&lt;script&gt;alert(&#39;xss&#39;&amp;1)&lt;/script&gt;")
    );

    h.shutdown().await;
}

#[tokio::test]
async fn og_png_endpoints_render_valid_1200x630_cards_with_thumbnails_qr_etag_and_privacy_404() {
    let h = TestHarness::start().await;
    let (admin_user, admin_cookie) = h.create_user_with_cookie("pixel_master", "admin").await;
    let core_id = h.seed_core_artifact("fbneo", "1.0.0.3", 'b').await;

    let (public_rom_id, public_build_id) = h
        .seed_rom_with_build(
            admin_user.id,
            core_id,
            "恐龙快打 (Cadillacs and Dinosaurs)",
            "arcade",
            "dino",
            true,
            "verified",
            0x51,
        )
        .await;

    let (private_rom_id, _) = h
        .seed_rom_with_build(
            admin_user.id,
            core_id,
            "私人隐藏ROM",
            "arcade",
            "priv01",
            false,
            "manual",
            0x61,
        )
        .await;

    let pw_hash = hash_password("1234".to_string()).await.unwrap();
    h.insert_room(
        "COOP88",
        admin_user.id,
        public_rom_id,
        public_build_id,
        true,
        true,
        Some(&pw_hash),
    )
    .await;
    h.insert_room(
        "CLOSED",
        admin_user.id,
        public_rom_id,
        public_build_id,
        true,
        true,
        None,
    )
    .await;
    sqlx::query("UPDATE rooms SET status = 0, closed_at = NOW() WHERE code = 'CLOSED'")
        .execute(&h.pool)
        .await
        .unwrap();

    // 1. GET /api/og/site.png -> 200 image/png, 1200x630, rich non-uniform pixels + ETag 304
    let site_res = h
        .client
        .get(format!("{}/api/og/site.png", h.base_url))
        .header("X-Forwarded-Proto", "https")
        .header("Host", "arcade.example.com")
        .send()
        .await
        .expect("GET /api/og/site.png");
    assert_eq!(site_res.status(), StatusCode::OK);
    assert_eq!(
        site_res
            .headers()
            .get(header::CONTENT_TYPE)
            .unwrap()
            .to_str()
            .unwrap(),
        "image/png"
    );
    let site_etag = site_res
        .headers()
        .get(header::ETAG)
        .expect("ETag header present")
        .to_str()
        .unwrap()
        .to_string();
    assert!(
        site_res
            .headers()
            .get(header::CACHE_CONTROL)
            .unwrap()
            .to_str()
            .unwrap()
            .contains("max-age=300")
    );
    let site_bytes = site_res.bytes().await.unwrap();
    let site_img = image::load_from_memory(&site_bytes)
        .expect("decode site.png")
        .to_rgba8();
    assert_eq!(site_img.dimensions(), (1200, 630));
    let unique_site_colors: HashSet<[u8; 4]> = site_img.pixels().map(|p| p.0).collect();
    assert!(
        unique_site_colors.len() > 100,
        "expected rich multi-color poster, got only {} colors",
        unique_site_colors.len()
    );

    // Conditional request with matching If-None-Match -> 304 Not Modified
    let site_304 = h
        .client
        .get(format!("{}/api/og/site.png", h.base_url))
        .header("X-Forwarded-Proto", "https")
        .header("Host", "arcade.example.com")
        .header(header::IF_NONE_MATCH, &site_etag)
        .send()
        .await
        .unwrap();
    assert_eq!(site_304.status(), StatusCode::NOT_MODIFIED);

    // 2. GET /api/og/rom/{public_id}.png BEFORE thumbnail upload (stylized pixel-arcade CRT art)
    let rom_no_thumb_bytes = h
        .client
        .get(format!("{}/api/og/rom/{public_rom_id}.png", h.base_url))
        .send()
        .await
        .unwrap()
        .bytes()
        .await
        .unwrap();
    let rom_no_thumb_img = image::load_from_memory(&rom_no_thumb_bytes)
        .expect("decode fallback rom.png")
        .to_rgba8();
    assert_eq!(rom_no_thumb_img.dimensions(), (1200, 630));

    // Upload a real vibrant PNG thumbnail via POST /api/roms/{id}/thumbnail
    let thumb_png = make_vibrant_test_thumbnail_png(240, 180);
    let upload_thumb_res = h
        .client
        .post(format!("{}/api/roms/{public_rom_id}/thumbnail", h.base_url))
        .header(header::COOKIE, &admin_cookie)
        .header(header::CONTENT_TYPE, "image/png")
        .body(thumb_png)
        .send()
        .await
        .expect("upload thumbnail");
    assert_eq!(upload_thumb_res.status(), StatusCode::OK);

    // GET /api/og/rom/{public_id}.png AFTER thumbnail upload -> incorporates vibrant crimson cover in CRT panel
    let rom_with_thumb_res = h
        .client
        .get(format!("{}/api/og/rom/{public_rom_id}.png", h.base_url))
        .send()
        .await
        .unwrap();
    assert_eq!(rom_with_thumb_res.status(), StatusCode::OK);
    assert_eq!(
        rom_with_thumb_res
            .headers()
            .get(header::CONTENT_TYPE)
            .unwrap()
            .to_str()
            .unwrap(),
        "image/png"
    );
    let rom_with_thumb_bytes = rom_with_thumb_res.bytes().await.unwrap();
    assert_ne!(
        rom_no_thumb_bytes, rom_with_thumb_bytes,
        "OG poster must update immediately when ROM thumbnail changes"
    );
    let rom_thumb_img = image::load_from_memory(&rom_with_thumb_bytes)
        .expect("decode rom.png with uploaded thumbnail")
        .to_rgba8();
    assert_eq!(rom_thumb_img.dimensions(), (1200, 630));

    // Sample center of the CRT viewport (x=276, y=298) -> must show bright crimson red channel from uploaded PNG
    let center_crt_px = rom_thumb_img.get_pixel(276, 298);
    assert!(
        center_crt_px[0] > 160,
        "CRT showcase center pixel should reflect uploaded crimson thumbnail, got {:?}",
        center_crt_px
    );

    // 3. GET /api/og/room/{code}.png -> 200 image/png, 1200x630, crisp QR code box at bottom-right
    let room_res = h
        .client
        .get(format!("{}/api/og/room/coop88.png", h.base_url))
        .header("X-Forwarded-Proto", "https")
        .header("Host", "arcade.example.com")
        .send()
        .await
        .expect("GET /api/og/room/coop88.png");
    assert_eq!(room_res.status(), StatusCode::OK);
    assert_eq!(
        room_res
            .headers()
            .get(header::CONTENT_TYPE)
            .unwrap()
            .to_str()
            .unwrap(),
        "image/png"
    );
    assert!(
        room_res
            .headers()
            .get(header::CACHE_CONTROL)
            .unwrap()
            .to_str()
            .unwrap()
            .contains("max-age=60")
    );
    let room_bytes = room_res.bytes().await.unwrap();
    let room_img = image::load_from_memory(&room_bytes)
        .expect("decode room.png")
        .to_rgba8();
    assert_eq!(room_img.dimensions(), (1200, 630));

    // Verify bottom-right 136x136 QR code box (x: 1008..1144, y: 410..546) contains crisp white quiet-zone & dark QR modules
    let mut white_qr_pixels = 0usize;
    let mut dark_qr_pixels = 0usize;
    for y in 416..540 {
        for x in 1014..1138 {
            let p = room_img.get_pixel(x, y);
            if p[0] > 240 && p[1] > 240 && p[2] > 240 {
                white_qr_pixels += 1;
            } else if p[0] < 30 && p[1] < 30 && p[2] < 50 {
                dark_qr_pixels += 1;
            }
        }
    }
    assert!(
        white_qr_pixels > 2500 && dark_qr_pixels > 1500,
        "Expected crisp high-contrast QR modules inside 136x136 box (white={white_qr_pixels}, dark={dark_qr_pixels})"
    );

    // 4. Privacy & Missing 404 guards
    let priv_og_res = h
        .client
        .get(format!("{}/api/og/rom/{private_rom_id}.png", h.base_url))
        .send()
        .await
        .unwrap();
    assert_eq!(priv_og_res.status(), StatusCode::NOT_FOUND);

    let missing_rom_og = h
        .client
        .get(format!("{}/api/og/rom/999999.png", h.base_url))
        .send()
        .await
        .unwrap();
    assert_eq!(missing_rom_og.status(), StatusCode::NOT_FOUND);

    let closed_room_og = h
        .client
        .get(format!("{}/api/og/room/CLOSED.png", h.base_url))
        .send()
        .await
        .unwrap();
    assert_eq!(closed_room_og.status(), StatusCode::NOT_FOUND);

    let missing_room_og = h
        .client
        .get(format!("{}/api/og/room/NOPE99.png", h.base_url))
        .send()
        .await
        .unwrap();
    assert_eq!(missing_room_og.status(), StatusCode::NOT_FOUND);

    h.shutdown().await;
}

#[tokio::test]
async fn robots_txt_and_sitemap_xml_expose_public_roms_and_exclude_private_or_deleted() {
    let h = TestHarness::start().await;
    let (owner, _) = h.create_user_with_cookie("catalog_admin", "admin").await;
    let core_id = h.seed_core_artifact("fceumm", "2024.1", 'c').await;

    let (pub_verified_id, _) = h
        .seed_rom_with_build(
            owner.id,
            core_id,
            "魂斗罗 (Contra)",
            "nes",
            "contra",
            true,
            "verified",
            0x71,
        )
        .await;

    let (pub_manual_id, _) = h
        .seed_rom_with_build(
            owner.id,
            core_id,
            "双截龙 II (Double Dragon II)",
            "nes",
            "ddragon2",
            true,
            "manual",
            0x81,
        )
        .await;

    let (private_id, _) = h
        .seed_rom_with_build(
            owner.id,
            core_id,
            "私有ROM",
            "nes",
            "privnes",
            false,
            "manual",
            0x91,
        )
        .await;

    let (deleted_public_id, _) = h
        .seed_rom_with_build(
            owner.id,
            core_id,
            "已删除公开ROM",
            "nes",
            "delnes",
            true,
            "manual",
            0xA1,
        )
        .await;
    sqlx::query("UPDATE roms SET status = 0 WHERE id = $1")
        .bind(deleted_public_id)
        .execute(&h.pool)
        .await
        .unwrap();

    let (unverified_batch_id, _) = h
        .seed_rom_with_build(
            owner.id,
            core_id,
            "未验证导入ROM",
            "nes",
            "unvnes",
            true,
            "unverified_batch",
            0xB1,
        )
        .await;

    // 1. GET /robots.txt
    let robots_res = h
        .client
        .get(format!("{}/robots.txt", h.base_url))
        .header("X-Forwarded-Proto", "https")
        .header("Host", "play.pixelarcade.test")
        .send()
        .await
        .expect("GET /robots.txt");
    assert_eq!(robots_res.status(), StatusCode::OK);
    assert!(
        robots_res
            .headers()
            .get(header::CONTENT_TYPE)
            .unwrap()
            .to_str()
            .unwrap()
            .starts_with("text/plain")
    );
    let robots_txt = robots_res.text().await.unwrap();
    assert!(robots_txt.contains("User-agent: *"));
    assert!(robots_txt.contains("Allow: /play/"));
    assert!(robots_txt.contains("Allow: /join/"));
    assert!(robots_txt.contains("Allow: /api/og/"));
    assert!(robots_txt.contains("Disallow: /api/admin"));
    assert!(robots_txt.contains("Disallow: /my"));
    assert!(robots_txt.contains("Sitemap: https://play.pixelarcade.test/sitemap.xml"));

    // 2. GET /sitemap.xml
    let sitemap_res = h
        .client
        .get(format!("{}/sitemap.xml", h.base_url))
        .header("X-Forwarded-Proto", "https")
        .header("Host", "play.pixelarcade.test")
        .send()
        .await
        .expect("GET /sitemap.xml");
    assert_eq!(sitemap_res.status(), StatusCode::OK);
    assert!(
        sitemap_res
            .headers()
            .get(header::CONTENT_TYPE)
            .unwrap()
            .to_str()
            .unwrap()
            .starts_with("application/xml")
    );
    let sitemap_xml = sitemap_res.text().await.unwrap();
    assert!(sitemap_xml.starts_with("<?xml version=\"1.0\" encoding=\"UTF-8\"?>"));
    assert!(sitemap_xml.contains("<urlset xmlns=\"http://www.sitemaps.org/schemas/sitemap/0.9\">"));
    assert!(sitemap_xml.contains("<loc>https://play.pixelarcade.test/</loc>"));
    assert!(sitemap_xml.contains("<loc>https://play.pixelarcade.test/rooms</loc>"));
    assert!(sitemap_xml.contains(&format!(
        "<loc>https://play.pixelarcade.test/play/{pub_verified_id}</loc>"
    )));
    assert!(sitemap_xml.contains(&format!(
        "<loc>https://play.pixelarcade.test/play/{pub_manual_id}</loc>"
    )));
    assert!(sitemap_xml.contains("<lastmod>"));

    // Must exclude private, soft-deleted, and unverified batch ROMs
    assert!(!sitemap_xml.contains(&format!("/play/{private_id}</loc>")));
    assert!(!sitemap_xml.contains(&format!("/play/{deleted_public_id}</loc>")));
    assert!(!sitemap_xml.contains(&format!("/play/{unverified_batch_id}</loc>")));

    h.shutdown().await;
}
