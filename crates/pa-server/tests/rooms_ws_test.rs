use std::collections::HashSet;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use http::StatusCode;
use pa_core::turn::TurnConfig;
use pa_netplay::{MAX_CONNECTIONS_PER_IP, MAX_WS_MESSAGE_BYTES, close_code};
use pa_server::auth::create_session;
use pa_server::build_app;
use pa_server::config::ServerConfig;
use pa_server::routes::rooms::{
    admin_force_close_room, close_all_open_rooms_on_startup, close_host_offline_rooms,
};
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
use tokio_tungstenite::tungstenite;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use url::Url;

struct TestHarness {
    admin_db_url: String,
    db_name: String,
    pool: PgPool,
    state: AppState,
    base_url: String,
    ws_base_url: String,
    server_task: JoinHandle<()>,
    _temp_dir: TempDir,
}

impl TestHarness {
    async fn start(rate_limit_auth_per_min: u32, with_turn: bool) -> Self {
        let admin_db_url = std::env::var("PA_TEST_PG_ADMIN_URL")
            .or_else(|_| std::env::var("TEST_DATABASE_URL"))
            .unwrap_or_else(|_| "postgres://postgres@127.0.0.1:25432/postgres".to_string());

        let mut rnd = [0u8; 6];
        rand::thread_rng().fill_bytes(&mut rnd);
        let db_name = format!("pa_srv_r_{}", hex::encode(rnd));

        let admin_pool = connect_pool(&admin_db_url, 2)
            .await
            .expect("connect to PostgreSQL 17 admin DB");
        sqlx::query(&format!("CREATE DATABASE {db_name}"))
            .execute(&admin_pool)
            .await
            .expect("create isolated test DB");
        admin_pool.close().await;

        let mut db_url = Url::parse(&admin_db_url).expect("parse admin DB URL");
        db_url.set_path(&format!("/{db_name}"));

        let pool = connect_pool(db_url.as_str(), 12)
            .await
            .expect("connect to isolated test DB");
        run_migrations(&pool).await.expect("run migrations");

        let temp_dir = TempDir::new().expect("create temp dir");
        let asset_root = temp_dir.path().join("library-assets");
        tokio::fs::create_dir_all(&asset_root)
            .await
            .expect("create asset root");
        let blob_store: Arc<dyn BlobStore> = Arc::new(LocalFsBlobStore::new(&asset_root));

        let mut config = ServerConfig {
            database_url: db_url.to_string(),
            asset_root,
            cores_dir: temp_dir.path().join("cores"),
            bios_dir: temp_dir.path().join("bios"),
            saves_dir: temp_dir.path().join("saves"),
            web_dist_dir: temp_dir.path().join("dist"),
            rate_limit_auth_per_min,
            trust_proxy_headers: true,
            ..ServerConfig::default()
        };
        if with_turn {
            config.turn = TurnConfig::from_env_values(
                Some(
                    "turn:203.0.113.10:3478?transport=udp, turns:arcade.example.com:5349?transport=tcp",
                ),
                Some("arcade-turn-shared-secret"),
                Some("600"),
            )
            .expect("valid TURN config");
        }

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

        Self {
            admin_db_url,
            db_name,
            pool,
            state,
            base_url: format!("http://{addr}"),
            ws_base_url: format!("ws://{addr}"),
            server_task,
            _temp_dir: temp_dir,
        }
    }

    async fn set_setting(&self, key: &str, value: &str) {
        sqlx::query(
            "INSERT INTO settings (key, value) VALUES ($1, $2) ON CONFLICT (key) DO UPDATE SET value = EXCLUDED.value",
        )
        .bind(key)
        .bind(value)
        .execute(&self.pool)
        .await
        .expect("upsert setting");
        self.state.invalidate_settings_cache().await;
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
        let (token, _) = create_session(&self.state, &user, Some("127.0.0.1"), Some("test-agent"))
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

    #[allow(clippy::too_many_arguments)]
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
            .expect("insert accepted passed validation run");
        }

        (rom_id, build_id)
    }

    async fn create_room(&self, client: &reqwest::Client, cookie: &str, body: Value) -> Value {
        let res = client
            .post(format!("{}/api/rooms", self.base_url))
            .header("Cookie", cookie)
            .json(&body)
            .send()
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::OK, "create_room failed");
        res.json().await.unwrap()
    }

    async fn join_ticket(
        &self,
        client: &reqwest::Client,
        code: &str,
        cookie: Option<&str>,
        body: Value,
    ) -> (Value, String) {
        let mut req = client
            .post(format!("{}/api/rooms/{code}/join", self.base_url))
            .json(&body);
        if let Some(c) = cookie {
            req = req.header("Cookie", c);
        }
        let res = req.send().await.unwrap();
        assert_eq!(res.status(), StatusCode::OK, "join_room failed for {code}");
        let v: Value = res.json().await.unwrap();
        let ticket = v["ticket"].as_str().expect("ticket string").to_string();
        (v["room"].clone(), ticket)
    }

    async fn cleanup(self) {
        self.server_task.abort();
        let _ = self.server_task.await;
        self.pool.close().await;
        if let Ok(admin_pool) = connect_pool(&self.admin_db_url, 2).await {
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

type WsStream =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

async fn connect_ws(url: &str, cookie: Option<&str>) -> WsStream {
    let mut req = url.into_client_request().expect("build ws client request");
    if let Some(c) = cookie {
        req.headers_mut().insert(
            http::header::COOKIE,
            c.parse().expect("valid cookie header"),
        );
    }
    let (stream, _) = tokio_tungstenite::connect_async(req)
        .await
        .expect("connect_async ws");
    stream
}

async fn recv_ws_json(ws: &mut WsStream) -> Value {
    let msg = tokio::time::timeout(Duration::from_secs(5), ws.next())
        .await
        .expect("timed out waiting for WS frame")
        .expect("WS stream ended unexpectedly")
        .expect("WS read error");
    match msg {
        tungstenite::Message::Text(text) => {
            serde_json::from_str(&text).expect("valid JSON WS text frame")
        }
        other => panic!("expected WS Text frame, got {other:?}"),
    }
}

async fn expect_ws_close_code(ws: &mut WsStream, expected_code: u16) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        let rem = deadline.saturating_duration_since(tokio::time::Instant::now());
        let next = tokio::time::timeout(rem, ws.next())
            .await
            .expect("timed out waiting for WS close frame");
        match next {
            Some(Ok(tungstenite::Message::Close(Some(cf)))) => {
                assert_eq!(u16::from(cf.code), expected_code);
                return;
            }
            Some(Ok(tungstenite::Message::Text(_))) | Some(Ok(tungstenite::Message::Ping(_))) => {
                continue;
            }
            other => panic!("expected Close({expected_code}), got {other:?}"),
        }
    }
}

#[tokio::test]
async fn ticket_flow_password_versioning_and_error_codes() {
    let harness = TestHarness::start(3, false).await;
    harness.set_setting("guestPlayEnabled", "1").await;
    let client = reqwest::Client::new();

    let (host, host_cookie) = harness.create_user_with_cookie("t_host", "user").await;
    let (_alice, alice_cookie) = harness.create_user_with_cookie("t_alice", "user").await;
    let (_admin, admin_cookie) = harness.create_user_with_cookie("t_admin", "admin").await;
    let core_id = harness.seed_core_artifact("fbneo", "1.0.0.3", 'a').await;
    let (pub_rom, _) = harness
        .seed_rom_with_build(
            host.id,
            core_id,
            "拳皇 97",
            "arcade",
            "kof97t",
            true,
            "verified",
            0x11,
        )
        .await;
    let (priv_rom, _) = harness
        .seed_rom_with_build(
            host.id,
            core_id,
            "绝密私游",
            "arcade",
            "privt",
            false,
            "manual",
            0x12,
        )
        .await;

    // 1. Private ROM cannot open a public room
    let priv_pub = client
        .post(format!("{}/api/rooms", harness.base_url))
        .header("Cookie", &host_cookie)
        .json(&json!({ "name": "leak", "romId": priv_rom, "isPublic": true }))
        .send()
        .await
        .unwrap();
    assert_eq!(priv_pub.status(), StatusCode::BAD_REQUEST);
    let body: Value = priv_pub.json().await.unwrap();
    assert_eq!(body["code"], "private_rom_public_room");

    // Create a private room on private ROM and confirm it cannot be patched to public
    let priv_room = harness
        .create_room(
            &client,
            &host_cookie,
            json!({ "name": "私密房", "romId": priv_rom, "isPublic": false }),
        )
        .await;
    let priv_code = priv_room["code"].as_str().unwrap().to_string();
    let patch_pub = client
        .patch(format!("{}/api/rooms/{priv_code}", harness.base_url))
        .header("Cookie", &host_cookie)
        .json(&json!({ "isPublic": true }))
        .send()
        .await
        .unwrap();
    assert_eq!(patch_pub.status(), StatusCode::BAD_REQUEST);
    assert_eq!(
        patch_pub.json::<Value>().await.unwrap()["code"],
        "private_rom_public_room"
    );
    // Must not appear in public list
    let pub_list: Value = client
        .get(format!("{}/api/rooms/public", harness.base_url))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(pub_list["total"], 0);
    assert_eq!(pub_list["rooms"], json!([]));

    // 2. Non-existent room returns room_not_found
    let missing_join = client
        .post(format!("{}/api/rooms/ZZZZZZ/join", harness.base_url))
        .json(&json!({}))
        .send()
        .await
        .unwrap();
    assert_eq!(missing_join.status(), StatusCode::NOT_FOUND);
    assert_eq!(
        missing_join.json::<Value>().await.unwrap()["code"],
        "room_not_found"
    );

    // 3. Create passwordless public room — non-host STILL needs a ticket on WS!
    let room = harness
        .create_room(
            &client,
            &host_cookie,
            json!({ "name": "无密房", "romId": pub_rom, "isPublic": true }),
        )
        .await;
    let code = room["code"].as_str().unwrap().to_string();
    assert_eq!(harness.state.room_hub().active_room_count(), 0); // no empty-room leak!

    // Host connects WITHOUT ticket
    let mut host_ws = connect_ws(
        &format!("{}/api/rooms/{code}/ws?clientId=h1", harness.ws_base_url),
        Some(&host_cookie),
    )
    .await;
    let hw = recv_ws_json(&mut host_ws).await;
    assert_eq!(hw["isHost"], true);

    // Admin connects WITHOUT ticket
    let mut admin_ws = connect_ws(
        &format!("{}/api/rooms/{code}/ws?clientId=adm1", harness.ws_base_url),
        Some(&admin_cookie),
    )
    .await;
    assert_eq!(recv_ws_json(&mut admin_ws).await["type"], "welcome");
    let _ = recv_ws_json(&mut host_ws).await; // peer-joined

    // Alice tries WS WITHOUT ticket -> Close(4001)
    let mut no_ticket_ws = connect_ws(
        &format!("{}/api/rooms/{code}/ws?clientId=a1", harness.ws_base_url),
        Some(&alice_cookie),
    )
    .await;
    expect_ws_close_code(&mut no_ticket_ws, close_code::INVALID_TICKET).await;

    // Alice gets ticket via POST /join and connects
    let (_jr, alice_ticket) = harness
        .join_ticket(&client, &code, Some(&alice_cookie), json!({}))
        .await;
    let mut alice_ws = connect_ws(
        &format!(
            "{}/api/rooms/{code}/ws?clientId=a1&ticket={alice_ticket}",
            harness.ws_base_url
        ),
        Some(&alice_cookie),
    )
    .await;
    assert_eq!(recv_ws_json(&mut alice_ws).await["type"], "welcome");

    // 4. Setting a password kicks Alice (Close 4003) and invalidates her old ticket!
    let set_pw = client
        .patch(format!("{}/api/rooms/{code}", harness.base_url))
        .header("Cookie", &host_cookie)
        .json(&json!({ "password": "secret-pw" }))
        .send()
        .await
        .unwrap();
    assert_eq!(set_pw.status(), StatusCode::OK);
    expect_ws_close_code(&mut alice_ws, close_code::FORBIDDEN).await;

    let mut old_ticket_ws = connect_ws(
        &format!(
            "{}/api/rooms/{code}/ws?clientId=a2&ticket={alice_ticket}",
            harness.ws_base_url
        ),
        Some(&alice_cookie),
    )
    .await;
    expect_ws_close_code(&mut old_ticket_ws, close_code::FORBIDDEN).await;

    // WS ?password=secret-pw WITHOUT ticket is rejected (password only via POST)
    let mut pw_in_ws = connect_ws(
        &format!(
            "{}/api/rooms/{code}/ws?password=secret-pw",
            harness.ws_base_url
        ),
        Some(&alice_cookie),
    )
    .await;
    expect_ws_close_code(&mut pw_in_ws, close_code::INVALID_TICKET).await;

    // POST /join password rate limit still works (limit = 3)
    for _ in 0..3 {
        let r = client
            .post(format!("{}/api/rooms/{code}/join", harness.base_url))
            .header("X-Forwarded-For", "198.51.100.77")
            .json(&json!({ "password": "wrong" }))
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), StatusCode::UNAUTHORIZED);
    }
    let rl = client
        .post(format!("{}/api/rooms/{code}/join", harness.base_url))
        .header("X-Forwarded-For", "198.51.100.77")
        .json(&json!({ "password": "wrong" }))
        .send()
        .await
        .unwrap();
    assert_eq!(rl.status(), StatusCode::TOO_MANY_REQUESTS);

    // 5. Closing room sends 4004, subsequent /join returns 410 room_closed
    let del = client
        .delete(format!("{}/api/rooms/{code}", harness.base_url))
        .header("Cookie", &host_cookie)
        .send()
        .await
        .unwrap();
    assert_eq!(del.status(), StatusCode::OK);
    expect_ws_close_code(&mut host_ws, close_code::ROOM_CLOSED).await;
    expect_ws_close_code(&mut admin_ws, close_code::ROOM_CLOSED).await;
    assert_eq!(harness.state.room_hub().active_room_count(), 0);

    let join_closed = client
        .post(format!("{}/api/rooms/{code}/join", harness.base_url))
        .json(&json!({}))
        .send()
        .await
        .unwrap();
    assert_eq!(join_closed.status(), StatusCode::GONE);
    assert_eq!(
        join_closed.json::<Value>().await.unwrap()["code"],
        "room_closed"
    );

    harness.cleanup().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn quick_match_20_concurrent_one_seat_and_two_seats_plus_zombie_immunity() {
    let harness = TestHarness::start(60, false).await;
    harness.set_setting("guestPlayEnabled", "1").await;
    let client = reqwest::Client::new();

    let (host1, host1_cookie) = harness.create_user_with_cookie("qm_h1", "user").await;
    let (_host2, host2_cookie) = harness.create_user_with_cookie("qm_h2", "user").await;
    let (zombie_owner, _) = harness.create_user_with_cookie("qm_zombie", "user").await;
    let core_id = harness.seed_core_artifact("fceumm", "2024.10", 'b').await;
    let (rom_id, _) = harness
        .seed_rom_with_build(
            host1.id,
            core_id,
            "双截龙",
            "nes",
            "dd2qm",
            true,
            "verified",
            0x22,
        )
        .await;

    // 1. Live vacant room A (host1 online)
    let room_a = harness
        .create_room(
            &client,
            &host1_cookie,
            json!({ "name": "在线房 A", "romId": rom_id, "isPublic": true, "allowPlay": true }),
        )
        .await;
    let code_a = room_a["code"].as_str().unwrap().to_string();
    let mut host1_ws = connect_ws(
        &format!("{}/api/rooms/{code_a}/ws?clientId=h1", harness.ws_base_url),
        Some(&host1_cookie),
    )
    .await;
    let _ = recv_ws_json(&mut host1_ws).await;

    // Insert 105 newer offline zombie rooms directly in DB (must NOT hide live room A!)
    let build_id: i64 = sqlx::query_scalar("SELECT active_build_id FROM roms WHERE id = $1")
        .bind(rom_id)
        .fetch_one(&harness.pool)
        .await
        .unwrap();
    for i in 0..105 {
        sqlx::query(
            r#"
            INSERT INTO rooms (code, host_user_id, rom_id, rom_build_id, name, is_public, allow_play, status)
            VALUES ($1, $2, $3, $4, 'zombie', TRUE, TRUE, 1)
            "#,
        )
        .bind(format!("ZMB{i:03}"))
        .bind(zombie_owner.id)
        .bind(rom_id)
        .bind(build_id)
        .execute(&harness.pool)
        .await
        .unwrap();
    }

    // 2. 20 concurrent players race for the 1 vacant seat in room A!
    let mut handles = Vec::new();
    let base = harness.base_url.clone();
    for i in 0..20 {
        let c = client.clone();
        let u = format!("{base}/api/rooms/quick-match");
        let xff = format!("203.0.113.{}", i + 1);
        handles.push(tokio::spawn(async move {
            let res = c
                .post(u)
                .header("X-Forwarded-For", xff)
                .json(&json!({}))
                .send()
                .await
                .unwrap();
            let status = res.status();
            let body: Value = res.json().await.unwrap();
            (status, body)
        }));
    }

    let mut wins = Vec::new();
    let mut misses = 0;
    for h in handles {
        let (status, body) = h.await.unwrap();
        if status == StatusCode::OK {
            assert_eq!(body["room"]["code"], code_a);
            wins.push(body);
        } else {
            assert_eq!(status, StatusCode::NOT_FOUND);
            assert_eq!(body["code"], "no_vacant_room");
            misses += 1;
        }
    }
    assert_eq!(wins.len(), 1, "exactly 1 out of 20 must win the seat");
    assert_eq!(misses, 19);

    // Non-winner joining directly during reservation lands as spectator
    let (_jr, intruder_ticket) = harness.join_ticket(&client, &code_a, None, json!({})).await;
    let mut intruder_ws = connect_ws(
        &format!(
            "{}/api/rooms/{code_a}/ws?clientId=intr&ticket={intruder_ticket}",
            harness.ws_base_url
        ),
        None,
    )
    .await;
    let intr_welcome = recv_ws_json(&mut intruder_ws).await;
    assert_eq!(intr_welcome["p2PeerId"], Value::Null);

    // Winner joins with quick-match ticket and claims P2!
    let winner_ticket = wins[0]["ticket"].as_str().unwrap();
    let mut winner_ws = connect_ws(
        &format!(
            "{}/api/rooms/{code_a}/ws?clientId=win&ticket={winner_ticket}",
            harness.ws_base_url
        ),
        None,
    )
    .await;
    let win_welcome = recv_ws_json(&mut winner_ws).await;
    assert_eq!(win_welcome["p2PeerId"], win_welcome["peerId"]);

    // 3. Open 2 fresh vacant rooms and race 20 players -> exactly 2 win, 1 per room!
    let _ = winner_ws.close(None).await;
    let _ = intruder_ws.close(None).await;
    let _ = host1_ws.close(None).await;

    let room_b = harness
        .create_room(
            &client,
            &host1_cookie,
            json!({ "name": "在线房 B", "romId": rom_id, "isPublic": true, "allowPlay": true }),
        )
        .await;
    let room_c = harness
        .create_room(
            &client,
            &host2_cookie,
            json!({ "name": "在线房 C", "romId": rom_id, "isPublic": true, "allowPlay": true }),
        )
        .await;
    let code_b = room_b["code"].as_str().unwrap().to_string();
    let code_c = room_c["code"].as_str().unwrap().to_string();

    let mut hb = connect_ws(
        &format!("{}/api/rooms/{code_b}/ws?clientId=hb", harness.ws_base_url),
        Some(&host1_cookie),
    )
    .await;
    let mut hc = connect_ws(
        &format!("{}/api/rooms/{code_c}/ws?clientId=hc", harness.ws_base_url),
        Some(&host2_cookie),
    )
    .await;
    let _ = recv_ws_json(&mut hb).await;
    let _ = recv_ws_json(&mut hc).await;

    let mut handles2 = Vec::new();
    for i in 0..20 {
        let c = client.clone();
        let u = format!("{base}/api/rooms/quick-match");
        let xff = format!("198.51.100.{}", i + 1);
        handles2.push(tokio::spawn(async move {
            let res = c
                .post(u)
                .header("X-Forwarded-For", xff)
                .json(&json!({}))
                .send()
                .await
                .unwrap();
            (res.status(), res.json::<Value>().await.unwrap())
        }));
    }
    let mut won_codes = HashSet::new();
    let mut win_count2 = 0;
    let mut miss_count2 = 0;
    for h in handles2 {
        let (st, body) = h.await.unwrap();
        if st == StatusCode::OK {
            win_count2 += 1;
            won_codes.insert(body["room"]["code"].as_str().unwrap().to_string());
        } else {
            assert_eq!(st, StatusCode::NOT_FOUND);
            assert_eq!(body["code"], "no_vacant_room");
            miss_count2 += 1;
        }
    }
    assert_eq!(win_count2, 2);
    assert_eq!(miss_count2, 18);
    assert_eq!(won_codes.len(), 2);
    assert!(won_codes.contains(&code_b) && won_codes.contains(&code_c));

    let _ = hb.close(None).await;
    let _ = hc.close(None).await;
    harness.cleanup().await;
}

#[tokio::test]
async fn guest_play_disabled_origin_check_limits_and_cleanup_helpers() {
    let harness = TestHarness::start(60, true).await;
    // guestPlayEnabled defaults to 0!
    let client = reqwest::Client::new();

    let (host, host_cookie) = harness.create_user_with_cookie("g_host", "user").await;
    let (user2, user2_cookie) = harness.create_user_with_cookie("g_u2", "user").await;
    let core_id = harness.seed_core_artifact("snes9x", "1.62.3", 'c').await;
    let (rom_id, _) = harness
        .seed_rom_with_build(
            host.id,
            core_id,
            "马里奥",
            "snes",
            "smw",
            true,
            "verified",
            0x33,
        )
        .await;

    let room = harness
        .create_room(
            &client,
            &host_cookie,
            json!({ "name": "访客关闭测试", "romId": rom_id, "isPublic": true }),
        )
        .await;
    let code = room["code"].as_str().unwrap().to_string();

    // 1. guestPlayEnabled=0 blocks guest list/quick-match/join/ws
    assert_eq!(
        client
            .get(format!("{}/api/rooms", harness.base_url))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        client
            .post(format!("{}/api/rooms/quick-match", harness.base_url))
            .json(&json!({}))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        client
            .post(format!("{}/api/rooms/{code}/join", harness.base_url))
            .json(&json!({}))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::UNAUTHORIZED
    );
    let mut gws_req = format!("{}/api/rooms/{code}/ws", harness.ws_base_url)
        .into_client_request()
        .unwrap();
    gws_req
        .headers_mut()
        .insert("X-Forwarded-For", "198.51.100.1".parse().unwrap());
    let gws_err = tokio_tungstenite::connect_async(gws_req).await;
    assert!(
        gws_err.is_err(),
        "guest WS must be rejected when guestPlayEnabled=0"
    );

    // 2. Evil Origin header rejected with 403 bad_origin on HTTP write and WS upgrade
    let evil_http = client
        .post(format!("{}/api/rooms/{code}/join", harness.base_url))
        .header("Cookie", &user2_cookie)
        .header("Origin", "https://evil.example")
        .json(&json!({}))
        .send()
        .await
        .unwrap();
    assert_eq!(evil_http.status(), StatusCode::FORBIDDEN);
    assert_eq!(
        evil_http.json::<Value>().await.unwrap()["code"],
        "bad_origin"
    );

    let mut evil_ws_req = format!("{}/api/rooms/{code}/ws", harness.ws_base_url)
        .into_client_request()
        .unwrap();
    evil_ws_req
        .headers_mut()
        .insert("Cookie", host_cookie.parse().unwrap());
    evil_ws_req
        .headers_mut()
        .insert("Origin", "https://evil.example".parse().unwrap());
    assert!(tokio_tungstenite::connect_async(evil_ws_req).await.is_err());

    // 3. Room capacity (8 -> 4009) and per-IP connection limit (20 -> HTTP 429) across 3 rooms
    let room2 = harness
        .create_room(
            &client,
            &host_cookie,
            json!({ "name": "限流测试房2", "romId": rom_id, "isPublic": true }),
        )
        .await;
    let room3 = harness
        .create_room(
            &client,
            &host_cookie,
            json!({ "name": "限流测试房3", "romId": rom_id, "isPublic": true }),
        )
        .await;
    let code2 = room2["code"].as_str().unwrap().to_string();
    let code3 = room3["code"].as_str().unwrap().to_string();

    let mut ip_sockets = Vec::new();
    for (idx, rcode) in [code.as_str(), code2.as_str(), code3.as_str()]
        .iter()
        .enumerate()
    {
        let target = if idx < 2 { 8 } else { 4 }; // 8 + 8 + 4 = 20 live connections
        for i in 0..target {
            let mut req = format!(
                "{}/api/rooms/{rcode}/ws?clientId=h-{idx}-{i}",
                harness.ws_base_url
            )
            .into_client_request()
            .unwrap();
            req.headers_mut()
                .insert("Cookie", host_cookie.parse().unwrap());
            req.headers_mut()
                .insert("X-Forwarded-For", "203.0.113.99".parse().unwrap());
            let (mut ws, _) = tokio_tungstenite::connect_async(req).await.unwrap();
            let _ = recv_ws_json(&mut ws).await; // welcome
            ip_sockets.push(ws);
        }
    }
    assert_eq!(ip_sockets.len(), MAX_CONNECTIONS_PER_IP);

    let mut req_21 = format!("{}/api/rooms/{code3}/ws?clientId=h-21", harness.ws_base_url)
        .into_client_request()
        .unwrap();
    req_21
        .headers_mut()
        .insert("Cookie", host_cookie.parse().unwrap());
    req_21
        .headers_mut()
        .insert("X-Forwarded-For", "203.0.113.99".parse().unwrap());
    assert!(
        tokio_tungstenite::connect_async(req_21).await.is_err(),
        "21st WS connection from same IP must be rejected"
    );

    // 9th peer on full room `code` (from a different IP) gets Close(4009)
    let mut req_full = format!("{}/api/rooms/{code}/ws?clientId=h-9th", harness.ws_base_url)
        .into_client_request()
        .unwrap();
    req_full
        .headers_mut()
        .insert("Cookie", host_cookie.parse().unwrap());
    req_full
        .headers_mut()
        .insert("X-Forwarded-For", "198.51.100.55".parse().unwrap());
    let (mut full_ws, _) = tokio_tungstenite::connect_async(req_full).await.unwrap();
    expect_ws_close_code(&mut full_ws, close_code::ROOM_FULL).await;

    for mut s in ip_sockets {
        let _ = s.close(None).await;
    }
    // Wait briefly for server tasks to release ip_guards
    tokio::time::sleep(Duration::from_millis(100)).await;
    let _ = admin_force_close_room(&harness.state, &code2, "cleanup").await;
    let _ = admin_force_close_room(&harness.state, &code3, "cleanup").await;

    // 4. Guest TURN subjects are isolated (not shared "guest"), max message size 64 KiB & rate limit 4008
    harness.set_setting("guestPlayEnabled", "1").await;
    let (_jr1, gt1) = harness.join_ticket(&client, &code, None, json!({})).await;
    let (_jr2, gt2) = harness.join_ticket(&client, &code, None, json!({})).await;
    let mut g1_ws = connect_ws(
        &format!(
            "{}/api/rooms/{code}/ws?clientId=g1&ticket={gt1}",
            harness.ws_base_url
        ),
        None,
    )
    .await;
    let mut g2_ws = connect_ws(
        &format!(
            "{}/api/rooms/{code}/ws?clientId=g2&ticket={gt2}",
            harness.ws_base_url
        ),
        None,
    )
    .await;
    let g1_w = recv_ws_json(&mut g1_ws).await;
    let g2_w = recv_ws_json(&mut g2_ws).await;
    let s1 = g1_w["iceServers"][0]["username"].as_str().unwrap();
    let s2 = g2_w["iceServers"][0]["username"].as_str().unwrap();
    assert_ne!(s1, s2, "guests must receive distinct TURN subjects");
    assert!(!s1.ends_with("-guest"));

    // Flood beyond burst (40) -> Close(4008)
    for i in 0..60 {
        let _ = g1_ws
            .send(tungstenite::Message::Text(
                json!({ "type": "chat", "text": format!("spam-{i}") })
                    .to_string()
                    .into(),
            ))
            .await;
    }
    expect_ws_close_code(&mut g1_ws, close_code::RATE_LIMITED).await;

    // Oversized message (> 64 KiB) MUST receive explicit Close(4008)
    let huge = format!(
        r#"{{"type":"chat","text":"{}"}}"#,
        "A".repeat(MAX_WS_MESSAGE_BYTES + 1024)
    );
    let _ = g2_ws.send(tungstenite::Message::Text(huge.into())).await;
    expect_ws_close_code(&mut g2_ws, close_code::RATE_LIMITED).await;

    // 5. disconnect_user disconnects user2 with 4010
    let (_jr3, u2_ticket) = harness
        .join_ticket(&client, &code, Some(&user2_cookie), json!({}))
        .await;
    let mut u2_ws = connect_ws(
        &format!(
            "{}/api/rooms/{code}/ws?clientId=u2&ticket={u2_ticket}",
            harness.ws_base_url
        ),
        Some(&user2_cookie),
    )
    .await;
    let _ = recv_ws_json(&mut u2_ws).await;
    assert_eq!(
        harness.state.room_hub().disconnect_user(
            user2.id,
            close_code::ACCOUNT_DISABLED,
            "account-disabled"
        ),
        1
    );
    expect_ws_close_code(&mut u2_ws, close_code::ACCOUNT_DISABLED).await;

    // 6. Host offline > 10m auto-close & startup leftover room cleanup
    let stale_room = harness
        .create_room(
            &client,
            &host_cookie,
            json!({ "name": "离线超时房", "romId": rom_id, "isPublic": true }),
        )
        .await;
    let stale_code = stale_room["code"].as_str().unwrap().to_string();
    sqlx::query(
        "UPDATE rooms SET host_offline_since = NOW() - INTERVAL '11 minutes' WHERE code = $1",
    )
    .bind(&stale_code)
    .execute(&harness.pool)
    .await
    .unwrap();
    let swept = close_host_offline_rooms(&harness.state).await.unwrap();
    assert_eq!(swept, 1);

    // room `code` is still open; admin_force_close_room closes it cleanly
    assert!(
        admin_force_close_room(&harness.state, &code, "admin")
            .await
            .unwrap()
    );

    // Startup cleanup closes any remaining open rooms in DB
    let _leftover = harness
        .create_room(
            &client,
            &host_cookie,
            json!({ "name": "重启遗留房", "romId": rom_id, "isPublic": true }),
        )
        .await;
    let startup_closed = close_all_open_rooms_on_startup(&harness.state)
        .await
        .unwrap();
    assert_eq!(startup_closed, 1);

    harness.cleanup().await;
}

#[tokio::test]
async fn handle_room_ws_db_error_closes_with_retryable_1011_not_4004() {
    let harness = TestHarness::start(100, false).await;
    let client = reqwest::Client::new();
    let (host, host_cookie) = harness.create_user_with_cookie("host_dberr", "user").await;
    let core_id = harness.seed_core_artifact("fceumm", "1.0", 'a').await;
    let (rom_id, _) = harness
        .seed_rom_with_build(
            host.id,
            core_id,
            "DB故障测试",
            "nes",
            "dberr",
            true,
            "verified",
            0x42,
        )
        .await;
    harness.set_setting("netplayEnabled", "1").await;
    harness.set_setting("guestPlayEnabled", "1").await;

    let created = harness
        .create_room(
            &client,
            &host_cookie,
            json!({ "name": "DB故障房", "romId": rom_id, "isPublic": true }),
        )
        .await;
    let code = created["code"].as_str().unwrap().to_string();

    // Warm settings cache so the HTTP upgrade gate passes while the post-upgrade room query fails.
    harness.state.get_setting("netplayEnabled").await.unwrap();
    sqlx::query("ALTER TABLE rooms RENAME TO rooms_unavailable_for_test")
        .execute(&harness.pool)
        .await
        .unwrap();

    let mut ws = connect_ws(
        &format!(
            "{}/api/rooms/{code}/ws?clientId=guest-dberr",
            harness.ws_base_url
        ),
        None,
    )
    .await;
    let err_msg = recv_ws_json(&mut ws).await;
    assert_eq!(err_msg["type"], "error");
    assert_eq!(err_msg["code"], "internal");
    expect_ws_close_code(&mut ws, close_code::INTERNAL_ERROR).await;

    sqlx::query("ALTER TABLE rooms_unavailable_for_test RENAME TO rooms")
        .execute(&harness.pool)
        .await
        .unwrap();
    harness.cleanup().await;
}

#[tokio::test]
async fn quick_match_rate_limit_and_single_seat_for_user_and_guest() {
    let harness = TestHarness::start(60, false).await;
    harness.set_setting("guestPlayEnabled", "1").await;
    let client = reqwest::Client::new();

    let (host, host_cookie) = harness.create_user_with_cookie("qmr_host", "user").await;
    let (_attacker, attacker_cookie) = harness.create_user_with_cookie("qmr_atk", "user").await;
    let (_victim, victim_cookie) = harness.create_user_with_cookie("qmr_vic", "user").await;
    let core_id = harness.seed_core_artifact("fceumm", "2024.10", '1').await;
    let (rom_id, _) = harness
        .seed_rom_with_build(
            host.id,
            core_id,
            "魂斗罗",
            "nes",
            "contra_qmr",
            true,
            "verified",
            0x33,
        )
        .await;

    let mut host_sockets = Vec::new();
    for i in 0..3 {
        let room = harness
            .create_room(
                &client,
                &host_cookie,
                json!({ "name": format!("空位房 {i}"), "romId": rom_id, "isPublic": true, "allowPlay": true }),
            )
            .await;
        let code = room["code"].as_str().unwrap().to_string();
        let mut ws = connect_ws(
            &format!("{}/api/rooms/{code}/ws?clientId=h{i}", harness.ws_base_url),
            Some(&host_cookie),
        )
        .await;
        let _ = recv_ws_json(&mut ws).await;
        host_sockets.push(ws);
    }

    // 1. Logged-in user calls quick-match 4 times without joining WS -> still holds at most 1 seat.
    for _ in 0..4 {
        let res = client
            .post(format!("{}/api/rooms/quick-match", harness.base_url))
            .header("Cookie", &attacker_cookie)
            .header("X-Forwarded-For", "203.0.113.10")
            .json(&json!({}))
            .send()
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::OK);
    }
    let victim_res = client
        .post(format!("{}/api/rooms/quick-match", harness.base_url))
        .header("Cookie", &victim_cookie)
        .header("X-Forwarded-For", "198.51.100.20")
        .json(&json!({}))
        .send()
        .await
        .unwrap();
    assert_eq!(
        victim_res.status(),
        StatusCode::OK,
        "innocent victim must still find a vacant room"
    );

    // Release user reservations before testing guest rotation across the same 3 rooms.
    harness
        .state
        .room_hub()
        .release_p2_reservation_for_holder(&format!("u:{}", _attacker.id));
    harness
        .state
        .room_hub()
        .release_p2_reservation_for_holder(&format!("u:{}", _victim.id));

    // 2. Guest rotating arbitrary identifiers from the same IP holds at most 1 seat.
    for i in 0..4 {
        let res = client
            .post(format!("{}/api/rooms/quick-match", harness.base_url))
            .header("X-Forwarded-For", "203.0.113.55")
            .header("X-Guest-Id", format!("fake-guest-{i}"))
            .header("Cookie", format!("guest_id=fake-{i}"))
            .json(&json!({}))
            .send()
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::OK);
    }
    let guest_victim = client
        .post(format!("{}/api/rooms/quick-match", harness.base_url))
        .header("X-Forwarded-For", "198.51.100.77")
        .json(&json!({}))
        .send()
        .await
        .unwrap();
    assert_eq!(guest_victim.status(), StatusCode::OK);

    // 3. Exceeding 10 quick-match requests/min from same IP returns 429 rate_limited + Retry-After.
    let mut got_429 = false;
    for _ in 0..12 {
        let res = client
            .post(format!("{}/api/rooms/quick-match", harness.base_url))
            .header("X-Forwarded-For", "203.0.113.88")
            .json(&json!({}))
            .send()
            .await
            .unwrap();
        if res.status() == StatusCode::TOO_MANY_REQUESTS {
            assert!(res.headers().contains_key(http::header::RETRY_AFTER));
            let body: Value = res.json().await.unwrap();
            assert_eq!(body["code"], "rate_limited");
            got_429 = true;
            break;
        }
    }
    assert!(got_429, "quick-match must rate-limit repeated callers");

    for mut ws in host_sockets {
        let _ = ws.close(None).await;
    }
    harness.cleanup().await;
}

#[tokio::test]
async fn rom_turned_private_closes_public_and_non_owner_rooms_and_redacts_join_title() {
    let harness = TestHarness::start(60, false).await;
    harness.set_setting("guestPlayEnabled", "1").await;
    let client = reqwest::Client::new();

    let (alice, alice_cookie) = harness.create_user_with_cookie("priv_alice", "user").await;
    let (_bob, bob_cookie) = harness.create_user_with_cookie("priv_bob", "user").await;
    let (_charlie, charlie_cookie) = harness
        .create_user_with_cookie("priv_charlie", "user")
        .await;
    let core_id = harness.seed_core_artifact("fceumm", "2024.10", '2').await;
    let (rom_id, _) = harness
        .seed_rom_with_build(
            alice.id,
            core_id,
            "Alice Secret Title",
            "nes",
            "alice_secret",
            true,
            "verified",
            0x44,
        )
        .await;

    let owner_pub = harness
        .create_room(
            &client,
            &alice_cookie,
            json!({ "name": "OwnerPub", "romId": rom_id, "isPublic": true, "allowPlay": true }),
        )
        .await;
    let owner_priv = harness
        .create_room(
            &client,
            &alice_cookie,
            json!({ "name": "OwnerPriv", "romId": rom_id, "isPublic": false, "allowPlay": true }),
        )
        .await;
    let bob_pub = harness
        .create_room(
            &client,
            &bob_cookie,
            json!({ "name": "BobPub", "romId": rom_id, "isPublic": true, "allowPlay": true }),
        )
        .await;
    let bob_priv = harness
        .create_room(
            &client,
            &bob_cookie,
            json!({ "name": "BobPriv", "romId": rom_id, "isPublic": false, "allowPlay": true }),
        )
        .await;

    let owner_pub_code = owner_pub["code"].as_str().unwrap().to_string();
    let owner_priv_code = owner_priv["code"].as_str().unwrap().to_string();
    let bob_pub_code = bob_pub["code"].as_str().unwrap().to_string();
    let bob_priv_code = bob_priv["code"].as_str().unwrap().to_string();

    let mut bob_pub_ws = connect_ws(
        &format!(
            "{}/api/rooms/{bob_pub_code}/ws?clientId=bp",
            harness.ws_base_url
        ),
        Some(&bob_cookie),
    )
    .await;
    let _ = recv_ws_json(&mut bob_pub_ws).await;

    // Alice turns the game private.
    let patch_res = client
        .patch(format!("{}/api/roms/{rom_id}", harness.base_url))
        .header("Cookie", &alice_cookie)
        .json(&json!({ "isPublic": false }))
        .send()
        .await
        .unwrap();
    assert_eq!(patch_res.status(), StatusCode::OK);

    // Bob's live WS on the now-private ROM receives 4004 room-closed.
    expect_ws_close_code(&mut bob_pub_ws, close_code::ROOM_CLOSED).await;

    // Public rooms and non-owner rooms are closed in DB; owner's private room stays open.
    for closed_code in [&owner_pub_code, &bob_pub_code, &bob_priv_code] {
        let status: i16 = sqlx::query_scalar("SELECT status FROM rooms WHERE code = $1")
            .bind(closed_code)
            .fetch_one(&harness.pool)
            .await
            .unwrap();
        assert_eq!(status, 0, "room {closed_code} must be closed");

        let join_res = client
            .post(format!("{}/api/rooms/{closed_code}/join", harness.base_url))
            .header("Cookie", &charlie_cookie)
            .json(&json!({}))
            .send()
            .await
            .unwrap();
        assert_eq!(join_res.status(), StatusCode::GONE);
        let text = join_res.text().await.unwrap();
        assert!(!text.contains("Alice Secret Title"));
        let body: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(body["code"], "room_closed");
    }

    let owner_priv_status: i16 = sqlx::query_scalar("SELECT status FROM rooms WHERE code = $1")
        .bind(&owner_priv_code)
        .fetch_one(&harness.pool)
        .await
        .unwrap();
    assert_eq!(owner_priv_status, 1, "owner's own private room stays open");

    // Non-owner joining owner's private room does not see the private game title.
    let (charlie_room, _) = harness
        .join_ticket(&client, &owner_priv_code, Some(&charlie_cookie), json!({}))
        .await;
    assert_eq!(charlie_room["romTitle"], "好友邀你一起玩");

    // Owner still sees real title.
    let (alice_room, _) = harness
        .join_ticket(&client, &owner_priv_code, Some(&alice_cookie), json!({}))
        .await;
    assert_eq!(alice_room["romTitle"], "Alice Secret Title");

    // Even if a non-owner room row is somehow left open in DB, join refuses to issue ticket or leak title.
    sqlx::query("UPDATE rooms SET status = 1, closed_at = NULL WHERE code = $1")
        .bind(&bob_pub_code)
        .execute(&harness.pool)
        .await
        .unwrap();
    let forced_join = client
        .post(format!(
            "{}/api/rooms/{bob_pub_code}/join",
            harness.base_url
        ))
        .header("Cookie", &charlie_cookie)
        .json(&json!({}))
        .send()
        .await
        .unwrap();
    assert_eq!(forced_join.status(), StatusCode::GONE);
    let forced_text = forced_join.text().await.unwrap();
    assert!(!forced_text.contains("Alice Secret Title"));

    harness.cleanup().await;
}

#[tokio::test]
async fn ws_oversized_text_binary_and_flood_return_4008_close_code() {
    let harness = TestHarness::start(60, false).await;
    harness.set_setting("guestPlayEnabled", "1").await;
    let client = reqwest::Client::new();

    let (host, host_cookie) = harness.create_user_with_cookie("ws4008_h", "user").await;
    let core_id = harness.seed_core_artifact("fceumm", "2024.10", '3').await;
    let (rom_id, _) = harness
        .seed_rom_with_build(
            host.id,
            core_id,
            "WS Limit Game",
            "nes",
            "wslimit",
            true,
            "verified",
            0x55,
        )
        .await;
    let room = harness
        .create_room(
            &client,
            &host_cookie,
            json!({ "name": "WS4008", "romId": rom_id, "isPublic": true, "allowPlay": true }),
        )
        .await;
    let code = room["code"].as_str().unwrap().to_string();

    // 1. 80 KiB text payload -> Close(4008)
    let (_, t1) = harness.join_ticket(&client, &code, None, json!({})).await;
    let mut ws1 = connect_ws(
        &format!(
            "{}/api/rooms/{code}/ws?clientId=bigtxt&ticket={t1}",
            harness.ws_base_url
        ),
        None,
    )
    .await;
    let _ = recv_ws_json(&mut ws1).await;
    let big_txt = format!(r#"{{"type":"chat","text":"{}"}}"#, "A".repeat(80_000));
    let _ = ws1.send(tungstenite::Message::Text(big_txt.into())).await;
    expect_ws_close_code(&mut ws1, close_code::RATE_LIMITED).await;

    // 2. 80 KiB binary payload -> Close(4008)
    let (_, t2) = harness.join_ticket(&client, &code, None, json!({})).await;
    let mut ws2 = connect_ws(
        &format!(
            "{}/api/rooms/{code}/ws?clientId=bigbin&ticket={t2}",
            harness.ws_base_url
        ),
        None,
    )
    .await;
    let _ = recv_ws_json(&mut ws2).await;
    let _ = ws2
        .send(tungstenite::Message::Binary(vec![0u8; 80_000].into()))
        .await;
    expect_ws_close_code(&mut ws2, close_code::RATE_LIMITED).await;

    // 3. 200 KiB text payload (> 128 KiB hard transport limit): must be rejected immediately
    //    without buffering unbounded payload (either Close(4008) or transport abort).
    let (_, t3) = harness.join_ticket(&client, &code, None, json!({})).await;
    let mut ws3 = connect_ws(
        &format!(
            "{}/api/rooms/{code}/ws?clientId=hugetxt&ticket={t3}",
            harness.ws_base_url
        ),
        None,
    )
    .await;
    let _ = recv_ws_json(&mut ws3).await;
    let huge_txt = format!(r#"{{"type":"chat","text":"{}"}}"#, "B".repeat(200_000));
    let _ = ws3.send(tungstenite::Message::Text(huge_txt.into())).await;
    let huge_res = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            match ws3.next().await {
                Some(Ok(tungstenite::Message::Text(t))) => {
                    assert!(!t.contains("BBB"), "huge payload must never be echoed");
                }
                Some(Ok(tungstenite::Message::Ping(_))) => continue,
                Some(Ok(tungstenite::Message::Close(Some(cf)))) => {
                    assert_eq!(u16::from(cf.code), close_code::RATE_LIMITED);
                    return;
                }
                Some(Ok(tungstenite::Message::Close(None))) | Some(Err(_)) | None => return,
                other => panic!("unexpected frame after 200 KiB payload: {other:?}"),
            }
        }
    })
    .await;
    assert!(
        huge_res.is_ok(),
        "server must reject 200 KiB payload promptly"
    );

    // 4. 60-message flood -> Close(4008)
    let (_, t4) = harness.join_ticket(&client, &code, None, json!({})).await;
    let mut ws4 = connect_ws(
        &format!(
            "{}/api/rooms/{code}/ws?clientId=flood&ticket={t4}",
            harness.ws_base_url
        ),
        None,
    )
    .await;
    let _ = recv_ws_json(&mut ws4).await;
    for i in 0..60 {
        let _ = ws4
            .send(tungstenite::Message::Text(
                json!({ "type": "chat", "text": format!("flood-{i}") })
                    .to_string()
                    .into(),
            ))
            .await;
    }
    expect_ws_close_code(&mut ws4, close_code::RATE_LIMITED).await;

    harness.cleanup().await;
}
