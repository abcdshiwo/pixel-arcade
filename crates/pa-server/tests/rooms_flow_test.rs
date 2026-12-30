use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use http::StatusCode;
use pa_core::turn::TurnConfig;
use pa_netplay::close_code;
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
        let db_name = format!("pa_srv_rf_{}", hex::encode(rnd));

        let admin_pool = connect_pool(&admin_db_url, 2)
            .await
            .expect("connect to PostgreSQL 17 admin DB");
        sqlx::query(&format!("CREATE DATABASE {db_name}"))
            .execute(&admin_pool)
            .await
            .expect("create isolated pa_srv_rf_* test DB");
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

async fn expect_ws_close(ws: &mut WsStream, expected_code: u16, expected_reason: Option<&str>) {
    let msg = tokio::time::timeout(Duration::from_secs(5), ws.next())
        .await
        .expect("timed out waiting for WS close frame")
        .expect("expected Close frame");
    match msg.expect("clean close frame") {
        tungstenite::Message::Close(Some(cf)) => {
            assert_eq!(u16::from(cf.code), expected_code);
            if let Some(reason) = expected_reason {
                assert_eq!(cf.reason.as_str(), reason);
            }
        }
        other => panic!("expected Close({expected_code}, {expected_reason:?}), got {other:?}"),
    }
}

#[tokio::test]
async fn rooms_crud_build_gating_live_patch_seat_broadcast_and_delete() {
    let harness = TestHarness::start(60, false).await;
    harness.set_setting("guestPlayEnabled", "1").await;
    let client = reqwest::Client::new();

    let (admin, admin_cookie) = harness.create_user_with_cookie("admin", "admin").await;
    let (alice, alice_cookie) = harness.create_user_with_cookie("alice", "user").await;
    let (_bob, bob_cookie) = harness.create_user_with_cookie("bob", "user").await;

    let core_id = harness.seed_core_artifact("fceumm", "2024.10", 'a').await;

    let (manual_rom_id, manual_build_id) = harness
        .seed_rom_with_build(
            alice.id,
            core_id,
            "魂斗罗 手动上传",
            "nes",
            "contra_manual",
            false,
            "manual",
            0x10,
        )
        .await;
    let (verified_rom_id, verified_build_id) = harness
        .seed_rom_with_build(
            admin.id,
            core_id,
            "拳皇 97",
            "arcade",
            "kof97",
            true,
            "verified",
            0x20,
        )
        .await;
    let (unverified_rom_id, _) = harness
        .seed_rom_with_build(
            admin.id,
            core_id,
            "未验证街机",
            "arcade",
            "unverified99",
            true,
            "unverified_batch",
            0x30,
        )
        .await;

    // 1. Unverified batch build MUST be rejected with 409
    let unverified_res = client
        .post(format!("{}/api/rooms", harness.base_url))
        .header("Cookie", &alice_cookie)
        .json(&json!({
            "name": "未验证房间",
            "romId": unverified_rom_id,
            "isPublic": true,
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(unverified_res.status(), StatusCode::CONFLICT);
    assert_eq!(
        unverified_res.json::<Value>().await.unwrap(),
        json!({ "error": "该游戏当前版本尚未通过验证", "code": "conflict" })
    );

    // 2. Private ROM owned by Alice cannot be used by Bob (403)
    let forbidden_rom_res = client
        .post(format!("{}/api/rooms", harness.base_url))
        .header("Cookie", &bob_cookie)
        .json(&json!({
            "name": "偷用私有游戏",
            "romId": manual_rom_id,
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(forbidden_rom_res.status(), StatusCode::FORBIDDEN);
    assert_eq!(
        forbidden_rom_res.json::<Value>().await.unwrap(),
        json!({ "error": "无权使用该游戏", "code": "forbidden" })
    );

    // 3. Malformed JSON / invalid name returns 400 参数不合法
    let bad_body_res = client
        .post(format!("{}/api/rooms", harness.base_url))
        .header("Cookie", &alice_cookie)
        .header("Content-Type", "application/json")
        .body("{not-valid-json")
        .send()
        .await
        .unwrap();
    assert_eq!(bad_body_res.status(), StatusCode::BAD_REQUEST);
    assert_eq!(
        bad_body_res.json::<Value>().await.unwrap(),
        json!({ "error": "参数不合法", "code": "bad_request" })
    );

    let bad_name_res = client
        .post(format!("{}/api/rooms", harness.base_url))
        .header("Cookie", &alice_cookie)
        .json(&json!({ "name": "   ", "romId": manual_rom_id, "isPublic": false }))
        .send()
        .await
        .unwrap();
    assert_eq!(bad_name_res.status(), StatusCode::BAD_REQUEST);
    assert_eq!(
        bad_name_res.json::<Value>().await.unwrap(),
        json!({ "error": "参数不合法", "code": "bad_request" })
    );

    // 4. Alice creates a PRIVATE room with her manual build -> 200 publicationMode = "manual"
    let manual_room_res = client
        .post(format!("{}/api/rooms", harness.base_url))
        .header("Cookie", &alice_cookie)
        .json(&json!({
            "name": "  Alice 私密魂斗罗  ",
            "romId": manual_rom_id,
            "isPublic": false,
            "allowPlay": true,
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(manual_room_res.status(), StatusCode::OK);
    let manual_room: Value = manual_room_res.json().await.unwrap();
    let manual_code = manual_room["code"].as_str().unwrap().to_string();
    assert_eq!(manual_code.len(), 6);
    assert_eq!(manual_room["name"], "Alice 私密魂斗罗");
    assert_eq!(manual_room["isPublic"], false);
    assert_eq!(manual_room["allowPlay"], true);
    assert_eq!(manual_room["hasPassword"], false);
    assert_eq!(manual_room["hostUserId"], alice.id);
    assert_eq!(manual_room["hostUsername"], "alice");
    assert_eq!(manual_room["romId"], manual_rom_id);
    assert_eq!(manual_room["romBuildId"], manual_build_id);
    assert_eq!(manual_room["romTitle"], "魂斗罗 手动上传");
    assert_eq!(manual_room["romPlatform"], "nes");
    assert_eq!(manual_room["romSetName"], "contra_manual");
    assert_eq!(manual_room["coreName"], "fceumm");
    assert_eq!(manual_room["coreVersion"], "2024.10");
    assert_eq!(manual_room["publicationMode"], "manual");

    // 5. Alice creates a PUBLIC room with verified build -> 200 publicationMode = "verified"
    let verified_room_res = client
        .post(format!("{}/api/rooms", harness.base_url))
        .header("Cookie", &alice_cookie)
        .json(&json!({
            "name": "拳皇公开对战",
            "romId": verified_rom_id,
            "isPublic": true,
            "allowPlay": true,
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(verified_room_res.status(), StatusCode::OK);
    let verified_room: Value = verified_room_res.json().await.unwrap();
    let verified_code = verified_room["code"].as_str().unwrap().to_string();
    assert_eq!(verified_room["romBuildId"], verified_build_id);
    assert_eq!(verified_room["publicationMode"], "verified");

    // 6. GET /api/rooms lists ONLY the public room with publicationMode: null, hostOnline: false, onlineCount: 0, pagination
    let public_list: Value = client
        .get(format!("{}/api/rooms", harness.base_url))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let pub_rooms = public_list["rooms"].as_array().unwrap();
    assert_eq!(pub_rooms.len(), 1);
    assert_eq!(public_list["total"], 1);
    assert_eq!(public_list["page"], 1);
    assert_eq!(public_list["limit"], 60);
    assert_eq!(public_list["hasMore"], false);
    assert_eq!(pub_rooms[0]["code"], verified_code);
    assert_eq!(pub_rooms[0]["publicationMode"], Value::Null);
    assert_eq!(pub_rooms[0]["hostOnline"], false);
    assert_eq!(pub_rooms[0]["onlineCount"], 0);

    // 7. GET /api/rooms/mine lists BOTH Alice's public and private rooms
    let mine_list: Value = client
        .get(format!("{}/api/rooms/mine", harness.base_url))
        .header("Cookie", &alice_cookie)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let my_rooms = mine_list["rooms"].as_array().unwrap();
    assert_eq!(my_rooms.len(), 2);
    assert_eq!(mine_list["total"], 2);
    assert_eq!(mine_list["page"], 1);
    assert_eq!(mine_list["limit"], 60);
    assert_eq!(mine_list["hasMore"], false);
    assert_eq!(my_rooms[0]["code"], verified_code);
    assert_eq!(my_rooms[1]["code"], manual_code);

    // 8. Connect Alice (Host, no ticket) and Bob (2P Guest, with ticket) via WS to verified_code,
    //    then PATCH allowPlay=false and verify live `seat-updated` broadcast + locked romId 409!
    let mut host_ws = connect_ws(
        &format!(
            "{}/api/rooms/{verified_code}/ws?clientId=alice-host",
            harness.ws_base_url
        ),
        Some(&alice_cookie),
    )
    .await;
    let host_welcome = recv_ws_json(&mut host_ws).await;
    assert_eq!(host_welcome["type"], "welcome");
    assert_eq!(host_welcome["isHost"], true);

    let (_bob_join, bob_ticket) = harness
        .join_ticket(&client, &verified_code, Some(&bob_cookie), json!({}))
        .await;
    let mut bob_ws = connect_ws(
        &format!(
            "{}/api/rooms/{verified_code}/ws?clientId=bob-p2&ticket={bob_ticket}",
            harness.ws_base_url
        ),
        Some(&bob_cookie),
    )
    .await;
    let bob_welcome = recv_ws_json(&mut bob_ws).await;
    let bob_peer_id = bob_welcome["peerId"].as_str().unwrap().to_string();
    assert_eq!(bob_welcome["isHost"], false);
    assert_eq!(bob_welcome["p2PeerId"], bob_peer_id);

    let host_joined = recv_ws_json(&mut host_ws).await;
    assert_eq!(host_joined["type"], "peer-joined");
    assert_eq!(host_joined["p2PeerId"], bob_peer_id);

    // Locked romId PATCH -> 409
    let locked_rom_res = client
        .patch(format!("{}/api/rooms/{verified_code}", harness.base_url))
        .header("Cookie", &alice_cookie)
        .json(&json!({ "romId": manual_rom_id }))
        .send()
        .await
        .unwrap();
    assert_eq!(locked_rom_res.status(), StatusCode::CONFLICT);
    assert_eq!(
        locked_rom_res.json::<Value>().await.unwrap(),
        json!({ "error": "房间游戏和版本已锁定，请关闭后重新建房", "code": "conflict" })
    );

    // Non-owner Bob cannot PATCH Alice's room -> 403
    let bob_patch_res = client
        .patch(format!("{}/api/rooms/{verified_code}", harness.base_url))
        .header("Cookie", &bob_cookie)
        .json(&json!({ "name": "篡改房名" }))
        .send()
        .await
        .unwrap();
    assert_eq!(bob_patch_res.status(), StatusCode::FORBIDDEN);
    assert_eq!(
        bob_patch_res.json::<Value>().await.unwrap()["code"],
        "forbidden"
    );

    // Alice PATCHes allowPlay=false and renames room -> revokes Bob's P2 seat over live WS!
    let patch_res = client
        .patch(format!("{}/api/rooms/{verified_code}", harness.base_url))
        .header("Cookie", &alice_cookie)
        .json(&json!({
            "name": "拳皇纯观战房",
            "allowPlay": false,
            "romId": verified_rom_id,
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(patch_res.status(), StatusCode::OK);
    let patched_body: Value = patch_res.json().await.unwrap();
    assert_eq!(patched_body["name"], "拳皇纯观战房");
    assert_eq!(patched_body["allowPlay"], false);
    assert_eq!(patched_body["onlineCount"], 2);

    let host_seat_evt = recv_ws_json(&mut host_ws).await;
    let bob_seat_evt = recv_ws_json(&mut bob_ws).await;
    let expected_seat_evt = json!({
        "type": "seat-updated",
        "p2PeerId": null,
        "allowPlay": false,
    });
    assert_eq!(host_seat_evt, expected_seat_evt);
    assert_eq!(bob_seat_evt, expected_seat_evt);

    let _ = host_ws.close(None).await;
    let _ = bob_ws.close(None).await;

    // 9. Netplay kill-switch blocks non-admin room creation & WS upgrade (HTTP 403), while admin bypasses
    harness.set_setting("netplayEnabled", "0").await;

    let killswitch_create = client
        .post(format!("{}/api/rooms", harness.base_url))
        .header("Cookie", &alice_cookie)
        .json(&json!({ "name": "被禁建房", "romId": verified_rom_id }))
        .send()
        .await
        .unwrap();
    assert_eq!(killswitch_create.status(), StatusCode::FORBIDDEN);
    assert_eq!(
        killswitch_create.json::<Value>().await.unwrap(),
        json!({ "error": "管理员已关闭对战功能", "code": "netplay_disabled" })
    );

    let mut disabled_req = format!("{}/api/rooms/{verified_code}/ws", harness.ws_base_url)
        .into_client_request()
        .unwrap();
    disabled_req
        .headers_mut()
        .insert(http::header::COOKIE, alice_cookie.parse().unwrap());
    let disabled_err = tokio_tungstenite::connect_async(disabled_req)
        .await
        .expect_err("non-admin WS upgrade must be rejected when netplayEnabled=0");
    match disabled_err {
        tungstenite::Error::Http(resp) => {
            assert_eq!(resp.status(), StatusCode::FORBIDDEN);
            let body: Value = serde_json::from_slice(resp.body().as_deref().unwrap()).unwrap();
            assert_eq!(
                body,
                json!({ "error": "管理员已关闭对战功能", "code": "netplay_disabled" })
            );
        }
        other => panic!("expected HTTP 403 for disabled netplay WS upgrade, got {other:?}"),
    }

    // Admin bypasses netplayEnabled = 0!
    let admin_create = client
        .post(format!("{}/api/rooms", harness.base_url))
        .header("Cookie", &admin_cookie)
        .json(&json!({ "name": "管理员特权房", "romId": verified_rom_id }))
        .send()
        .await
        .unwrap();
    assert_eq!(admin_create.status(), StatusCode::OK);

    // Re-enable netplay
    harness.set_setting("netplayEnabled", "1").await;

    // 10. DELETE /api/rooms/{code}: Bob gets 403, Alice deletes -> 200 {"ok": true},
    //     subsequent join -> 410 room_closed, subsequent WS -> room-closed + Close(4004);
    //     non-existent WS -> room-not-found + Close(4004)!
    let bob_del = client
        .delete(format!("{}/api/rooms/{verified_code}", harness.base_url))
        .header("Cookie", &bob_cookie)
        .send()
        .await
        .unwrap();
    assert_eq!(bob_del.status(), StatusCode::FORBIDDEN);
    assert_eq!(bob_del.json::<Value>().await.unwrap()["code"], "forbidden");

    let alice_del = client
        .delete(format!("{}/api/rooms/{verified_code}", harness.base_url))
        .header("Cookie", &alice_cookie)
        .send()
        .await
        .unwrap();
    assert_eq!(alice_del.status(), StatusCode::OK);
    assert_eq!(
        alice_del.json::<Value>().await.unwrap(),
        json!({ "ok": true })
    );

    let join_closed = client
        .post(format!(
            "{}/api/rooms/{verified_code}/join",
            harness.base_url
        ))
        .json(&json!({}))
        .send()
        .await
        .unwrap();
    assert_eq!(join_closed.status(), StatusCode::GONE);
    assert_eq!(
        join_closed.json::<Value>().await.unwrap()["code"],
        "room_closed"
    );

    let mut closed_ws = connect_ws(
        &format!("{}/api/rooms/{verified_code}/ws", harness.ws_base_url),
        None,
    )
    .await;
    assert_eq!(
        recv_ws_json(&mut closed_ws).await,
        json!({ "type": "error", "reason": "room-closed", "code": "room_closed" })
    );
    expect_ws_close(&mut closed_ws, close_code::ROOM_CLOSED, Some("room-closed")).await;

    let mut missing_ws = connect_ws(
        &format!("{}/api/rooms/ZZZZZZ/ws", harness.ws_base_url),
        None,
    )
    .await;
    assert_eq!(
        recv_ws_json(&mut missing_ws).await,
        json!({ "type": "error", "reason": "room-not-found", "code": "room_not_found" })
    );
    expect_ws_close(
        &mut missing_ws,
        close_code::ROOM_CLOSED,
        Some("room-not-found"),
    )
    .await;

    harness.cleanup().await;
}

#[tokio::test]
async fn password_room_guest_enforcement_host_bypass_ws_rejection_and_rate_limit() {
    // Configure auth_limiter to 3 attempts/min to verify 429 rate limiting on password brute-force
    let harness = TestHarness::start(3, false).await;
    harness.set_setting("guestPlayEnabled", "1").await;
    let client = reqwest::Client::new();

    let (host, host_cookie) = harness.create_user_with_cookie("host_user", "user").await;
    let (_admin, admin_cookie) = harness.create_user_with_cookie("root_admin", "admin").await;
    let core_id = harness.seed_core_artifact("fbneo", "1.0.0.3", 'b').await;
    let (rom_id, _) = harness
        .seed_rom_with_build(
            host.id,
            core_id,
            "合金弹头 X",
            "arcade",
            "mslugx",
            true,
            "manual",
            0x40,
        )
        .await;

    let create_res = client
        .post(format!("{}/api/rooms", harness.base_url))
        .header("Cookie", &host_cookie)
        .json(&json!({
            "name": "密码开黑房",
            "romId": rom_id,
            "isPublic": true,
            "password": "2p-secret-password",
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(create_res.status(), StatusCode::OK);
    let room: Value = create_res.json().await.unwrap();
    assert_eq!(room["hasPassword"], true);
    let code = room["code"].as_str().unwrap().to_lowercase(); // test case-insensitive path handling too!

    // 1. Host POST /join without password -> 200 bypass (and does NOT consume guest rate-limit bucket!)
    let host_join = client
        .post(format!("{}/api/rooms/{code}/join", harness.base_url))
        .header("Cookie", &host_cookie)
        .body("")
        .send()
        .await
        .unwrap();
    assert_eq!(host_join.status(), StatusCode::OK);
    let host_join_body: Value = host_join.json().await.unwrap();
    assert_eq!(host_join_body["room"]["hasPassword"], true);
    assert_eq!(host_join_body["room"]["hostOnline"], false);
    assert!(
        host_join_body["ticket"]
            .as_str()
            .is_some_and(|s| !s.is_empty())
    );

    // Admin also bypasses password on POST /join
    let admin_join = client
        .post(format!("{}/api/rooms/{code}/join", harness.base_url))
        .header("Cookie", &admin_cookie)
        .json(&json!({}))
        .send()
        .await
        .unwrap();
    assert_eq!(admin_join.status(), StatusCode::OK);
    let admin_join_body: Value = admin_join.json().await.unwrap();
    assert!(
        admin_join_body["ticket"]
            .as_str()
            .is_some_and(|s| !s.is_empty())
    );

    // 2. Guest POST /join without password -> 401 room_password_required (attempt 1 of 3 for IP 198.51.100.7)
    let guest_no_pw = client
        .post(format!("{}/api/rooms/{code}/join", harness.base_url))
        .header("X-Forwarded-For", "198.51.100.7")
        .json(&json!({}))
        .send()
        .await
        .unwrap();
    assert_eq!(guest_no_pw.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(
        guest_no_pw.json::<Value>().await.unwrap(),
        json!({
            "error": "此房间需要密码",
            "code": "room_password_required",
            "needsPassword": true,
        })
    );

    // 3. Guest POST /join with wrong password -> 401 bad_room_password (attempt 2 of 3)
    let guest_wrong_pw = client
        .post(format!("{}/api/rooms/{code}/join", harness.base_url))
        .header("X-Forwarded-For", "198.51.100.7")
        .json(&json!({ "password": "wrong-password" }))
        .send()
        .await
        .unwrap();
    assert_eq!(guest_wrong_pw.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(
        guest_wrong_pw.json::<Value>().await.unwrap(),
        json!({
            "error": "密码不正确",
            "code": "bad_room_password",
            "needsPassword": true,
        })
    );

    // 4. Guest POST /join with right password -> 200 + ticket (attempt 3 of 3)
    let guest_right_pw = client
        .post(format!("{}/api/rooms/{code}/join", harness.base_url))
        .header("X-Forwarded-For", "198.51.100.7")
        .json(&json!({ "password": "2p-secret-password" }))
        .send()
        .await
        .unwrap();
    assert_eq!(guest_right_pw.status(), StatusCode::OK);
    let guest_right_body: Value = guest_right_pw.json().await.unwrap();
    let guest_ticket = guest_right_body["ticket"].as_str().unwrap().to_string();

    // 5. 4th immediate password check from same IP -> 429 Too Many Requests with Retry-After!
    let guest_rate_limited = client
        .post(format!("{}/api/rooms/{code}/join", harness.base_url))
        .header("X-Forwarded-For", "198.51.100.7")
        .json(&json!({ "password": "wrong" }))
        .send()
        .await
        .unwrap();
    assert_eq!(guest_rate_limited.status(), StatusCode::TOO_MANY_REQUESTS);
    assert!(
        guest_rate_limited
            .headers()
            .contains_key(http::header::RETRY_AFTER)
    );
    assert_eq!(
        guest_rate_limited.json::<Value>().await.unwrap()["code"],
        "rate_limited"
    );

    // 6. Guest WS with ?password=wrong-password (no ticket) -> rejected with ticket-required / Close(4001)
    let mut bad_ws = connect_ws(
        &format!(
            "{}/api/rooms/{code}/ws?password=wrong-password&clientId=g1",
            harness.ws_base_url
        ),
        None,
    )
    .await;
    assert_eq!(
        recv_ws_json(&mut bad_ws).await,
        json!({
            "type": "error",
            "reason": "ticket-required",
            "code": "invalid_ticket",
        })
    );
    expect_ws_close(
        &mut bad_ws,
        close_code::INVALID_TICKET,
        Some("ticket-required"),
    )
    .await;

    // Guest WS with the valid ticket issued in step 4 connects successfully!
    let mut good_guest_ws = connect_ws(
        &format!(
            "{}/api/rooms/{code}/ws?clientId=g1&ticket={guest_ticket}",
            harness.ws_base_url
        ),
        None,
    )
    .await;
    let guest_welcome = recv_ws_json(&mut good_guest_ws).await;
    assert_eq!(guest_welcome["type"], "welcome");
    assert_eq!(guest_welcome["isHost"], false);
    let _ = good_guest_ws.close(None).await;

    // 7. Host WS WITHOUT password query param or ticket succeeds via session cookie bypass!
    let mut host_ws = connect_ws(
        &format!(
            "{}/api/rooms/{code}/ws?clientId=host-tab",
            harness.ws_base_url
        ),
        Some(&host_cookie),
    )
    .await;
    let host_welcome = recv_ws_json(&mut host_ws).await;
    assert_eq!(host_welcome["type"], "welcome");
    assert_eq!(host_welcome["isHost"], true);
    let _ = host_ws.close(None).await;

    // 8. PATCH password: null clears room password so fresh guest IP joins without password & connects WS
    let clear_pw_res = client
        .patch(format!("{}/api/rooms/{code}", harness.base_url))
        .header("Cookie", &host_cookie)
        .json(&json!({ "password": null }))
        .send()
        .await
        .unwrap();
    assert_eq!(clear_pw_res.status(), StatusCode::OK);
    assert_eq!(
        clear_pw_res.json::<Value>().await.unwrap()["hasPassword"],
        false
    );

    let unlocked_join = client
        .post(format!("{}/api/rooms/{code}/join", harness.base_url))
        .header("X-Forwarded-For", "198.51.100.88")
        .json(&json!({}))
        .send()
        .await
        .unwrap();
    assert_eq!(unlocked_join.status(), StatusCode::OK);
    let unlocked_body: Value = unlocked_join.json().await.unwrap();
    let unlocked_ticket = unlocked_body["ticket"].as_str().unwrap();

    let mut unlocked_ws = connect_ws(
        &format!(
            "{}/api/rooms/{code}/ws?clientId=g-unlocked&ticket={unlocked_ticket}",
            harness.ws_base_url
        ),
        None,
    )
    .await;
    assert_eq!(recv_ws_json(&mut unlocked_ws).await["type"], "welcome");
    let _ = unlocked_ws.close(None).await;

    harness.cleanup().await;
}

#[tokio::test]
async fn live_tcp_ws_multi_tab_signaling_chat_supersede_offline_host_and_coturn_ice() {
    let harness = TestHarness::start(60, true).await;
    harness.set_setting("guestPlayEnabled", "1").await;
    let client = reqwest::Client::new();

    let (admin, admin_cookie) = harness.create_user_with_cookie("admin", "admin").await;
    let (_bob, bob_cookie) = harness.create_user_with_cookie("bob_spoof", "user").await;
    let core_id = harness.seed_core_artifact("snes9x", "1.62.3", 'c').await;
    let (rom_id, _) = harness
        .seed_rom_with_build(
            admin.id,
            core_id,
            "街头霸王 II Turbo",
            "snes",
            "sf2turbo",
            true,
            "verified",
            0x50,
        )
        .await;

    // =========================================================================
    // Part A: Same account two browser tabs (?clientId=tabA & ?clientId=tabB)
    // =========================================================================
    let room_a: Value = client
        .post(format!("{}/api/rooms", harness.base_url))
        .header("Cookie", &admin_cookie)
        .json(&json!({
            "name": "同账号双开联机测试",
            "romId": rom_id,
            "isPublic": true,
            "allowPlay": true,
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let code_a = room_a["code"].as_str().unwrap().to_string();

    let mut tab_a = connect_ws(
        &format!(
            "{}/api/rooms/{code_a}/ws?clientId=tabA",
            harness.ws_base_url
        ),
        Some(&admin_cookie),
    )
    .await;
    let welcome_a = recv_ws_json(&mut tab_a).await;
    let peer_a = welcome_a["peerId"].as_str().unwrap().to_string();
    assert_eq!(welcome_a["type"], "welcome");
    assert_eq!(welcome_a["isHost"], true);
    assert_eq!(welcome_a["p2PeerId"], Value::Null);
    assert_eq!(welcome_a["peers"][0]["username"], "admin");
    assert_eq!(welcome_a["peers"][0]["isHost"], true);
    // Verify Coturn iceServers in welcome
    let ice_a = welcome_a["iceServers"].as_array().unwrap();
    assert_eq!(ice_a.len(), 1);
    assert!(
        ice_a[0]["username"]
            .as_str()
            .unwrap()
            .ends_with(&format!(":room-{code_a}-{}", admin.id))
    );
    assert!(!ice_a[0]["credential"].as_str().unwrap().is_empty());

    // Second tab of SAME account connects with ?clientId=tabB -> admin (2P) auto-claims P2!
    let mut tab_b = connect_ws(
        &format!(
            "{}/api/rooms/{code_a}/ws?clientId=tabB",
            harness.ws_base_url
        ),
        Some(&admin_cookie),
    )
    .await;
    let welcome_b = recv_ws_json(&mut tab_b).await;
    let peer_b = welcome_b["peerId"].as_str().unwrap().to_string();
    assert_ne!(peer_a, peer_b);
    assert_eq!(welcome_b["type"], "welcome");
    assert_eq!(welcome_b["isHost"], false);
    assert_eq!(welcome_b["p2PeerId"], peer_b);
    assert_eq!(welcome_b["peers"].as_array().unwrap().len(), 2);
    assert_eq!(welcome_b["peers"][0]["username"], "admin");
    assert_eq!(welcome_b["peers"][1]["username"], "admin (2P)");

    // Tab A receives peer-joined (and is NOT kicked!)
    let joined_on_a = recv_ws_json(&mut tab_a).await;
    assert_eq!(joined_on_a["type"], "peer-joined");
    assert_eq!(joined_on_a["peer"]["id"], peer_b);
    assert_eq!(joined_on_a["peer"]["username"], "admin (2P)");
    assert_eq!(joined_on_a["p2PeerId"], peer_b);

    // Connect a third peer (Bob with ticket) spoofing host's clientId=tabA:
    // MUST NOT kick host tabA, and lets us verify guest->guest signaling blocking over TCP WS!
    let (_bob_jr, bob_ticket) = harness
        .join_ticket(&client, &code_a, Some(&bob_cookie), json!({}))
        .await;
    let mut bob_ws = connect_ws(
        &format!(
            "{}/api/rooms/{code_a}/ws?clientId=tabA&ticket={bob_ticket}",
            harness.ws_base_url
        ),
        Some(&bob_cookie),
    )
    .await;
    let bob_welcome = recv_ws_json(&mut bob_ws).await;
    let bob_peer_id = bob_welcome["peerId"].as_str().unwrap().to_string();
    assert_eq!(bob_welcome["isHost"], false);
    assert_eq!(recv_ws_json(&mut tab_a).await["type"], "peer-joined");
    assert_eq!(recv_ws_json(&mut tab_b).await["type"], "peer-joined");

    // Exchange WebRTC offer / answer / ice frames in real time!
    // Also verify forged `from` is overwritten and unknown `extraMeta` is stripped.
    tab_a
        .send(tungstenite::Message::Text(
            json!({
                "type": "offer",
                "to": peer_b,
                "from": "forged-sender",
                "sdp": { "type": "offer", "sdp": "v=0\r\no=- 1 1 IN IP4 127.0.0.1\r\n" },
                "negotiationId": "neg-42",
                "extraMeta": "must-be-stripped",
            })
            .to_string()
            .into(),
        ))
        .await
        .unwrap();
    let offer_on_b = recv_ws_json(&mut tab_b).await;
    assert_eq!(
        offer_on_b,
        json!({
            "type": "offer",
            "from": peer_a,
            "sdp": { "type": "offer", "sdp": "v=0\r\no=- 1 1 IN IP4 127.0.0.1\r\n" },
            "negotiationId": "neg-42",
        })
    );

    tab_b
        .send(tungstenite::Message::Text(
            json!({
                "type": "answer",
                "to": peer_a,
                "sdp": { "type": "answer", "sdp": "v=0\r\no=- 2 2 IN IP4 127.0.0.1\r\n" },
                "negotiationId": "neg-42",
            })
            .to_string()
            .into(),
        ))
        .await
        .unwrap();
    let answer_on_a = recv_ws_json(&mut tab_a).await;
    assert_eq!(
        answer_on_a,
        json!({
            "type": "answer",
            "from": peer_b,
            "sdp": { "type": "answer", "sdp": "v=0\r\no=- 2 2 IN IP4 127.0.0.1\r\n" },
            "negotiationId": "neg-42",
        })
    );

    tab_a
        .send(tungstenite::Message::Text(
            json!({
                "type": "ice",
                "to": peer_b,
                "candidate": { "candidate": "candidate:1 1 UDP 2122252543 127.0.0.1 54321 typ host" },
                "negotiationId": "neg-42",
            })
            .to_string()
            .into(),
        ))
        .await
        .unwrap();
    let ice_on_b = recv_ws_json(&mut tab_b).await;
    assert_eq!(ice_on_b["type"], "ice");
    assert_eq!(ice_on_b["from"], peer_a);
    assert_eq!(ice_on_b["negotiationId"], "neg-42");

    // Guest->Guest signaling (tabB -> bob) and wrong-direction (tabB offer -> host) must be dropped!
    tab_b
        .send(tungstenite::Message::Text(
            json!({ "type": "offer", "to": bob_peer_id, "sdp": { "sdp": "blocked" } })
                .to_string()
                .into(),
        ))
        .await
        .unwrap();
    tab_b
        .send(tungstenite::Message::Text(
            json!({ "type": "ice", "to": bob_peer_id, "candidate": { "candidate": "blocked" } })
                .to_string()
                .into(),
        ))
        .await
        .unwrap();
    tab_b
        .send(tungstenite::Message::Text(
            json!({ "type": "offer", "to": peer_a, "sdp": { "sdp": "wrong-dir" } })
                .to_string()
                .into(),
        ))
        .await
        .unwrap();

    // Real-time chat broadcast to all tabs (also acts as a barrier proving prior signaling was dropped!)
    tab_b
        .send(tungstenite::Message::Text(
            json!({
                "type": "chat",
                "text": "2P 已就绪，发波！",
            })
            .to_string()
            .into(),
        ))
        .await
        .unwrap();
    let chat_on_a = recv_ws_json(&mut tab_a).await;
    let chat_on_b = recv_ws_json(&mut tab_b).await;
    let chat_on_bob = recv_ws_json(&mut bob_ws).await;
    assert_eq!(chat_on_a["type"], "chat");
    assert_eq!(chat_on_a["from"], peer_b);
    assert_eq!(chat_on_a["fromName"], "admin (2P)");
    assert_eq!(chat_on_a["text"], "2P 已就绪，发波！");
    assert_eq!(chat_on_b, chat_on_a);
    assert_eq!(chat_on_bob, chat_on_a);

    // Tab A refreshes with same ?clientId=tabA -> old tabA receives Close(4000, "superseded")
    let mut tab_a_refreshed = connect_ws(
        &format!(
            "{}/api/rooms/{code_a}/ws?clientId=tabA",
            harness.ws_base_url
        ),
        Some(&admin_cookie),
    )
    .await;
    expect_ws_close(&mut tab_a, close_code::SUPERSEDED, Some("superseded")).await;

    let welcome_a2 = recv_ws_json(&mut tab_a_refreshed).await;
    assert_eq!(welcome_a2["isHost"], true);
    assert_eq!(welcome_a2["p2PeerId"], peer_b);
    assert_eq!(welcome_a2["chat"][0]["text"], "2P 已就绪，发波！");

    let _ = tab_a_refreshed.close(None).await;
    let _ = tab_b.close(None).await;
    let _ = bob_ws.close(None).await;

    // =========================================================================
    // Part B: Guest joins while host is offline (hostOnline: false), then host arrives later
    // =========================================================================
    let room_b: Value = client
        .post(format!("{}/api/rooms", harness.base_url))
        .header("Cookie", &admin_cookie)
        .json(&json!({
            "name": "房主稍后上线房间",
            "romId": rom_id,
            "isPublic": true,
            "allowPlay": true,
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let code_b = room_b["code"].as_str().unwrap().to_string();

    // Anonymous guest calls POST /join before host WS connects -> 200 with room.hostOnline: false
    let (guest_join_room, guest_ticket) =
        harness.join_ticket(&client, &code_b, None, json!({})).await;
    assert_eq!(guest_join_room["code"], code_b);
    assert_eq!(guest_join_room["hostOnline"], false);
    assert_eq!(guest_join_room["onlineCount"], 0);

    // Anonymous guest connects WS first (with ticket) -> auto-claims P2 & gets isolated guest Coturn credentials
    let mut guest_ws = connect_ws(
        &format!(
            "{}/api/rooms/{code_b}/ws?clientId=guest-early&ticket={guest_ticket}",
            harness.ws_base_url
        ),
        None,
    )
    .await;
    let guest_welcome = recv_ws_json(&mut guest_ws).await;
    let guest_peer_id = guest_welcome["peerId"].as_str().unwrap().to_string();
    assert_eq!(guest_welcome["isHost"], false);
    assert_eq!(guest_welcome["p2PeerId"], guest_peer_id);
    assert_eq!(guest_welcome["peers"][0]["isGuest"], true);
    let guest_turn_user = guest_welcome["iceServers"][0]["username"].as_str().unwrap();
    assert!(
        guest_turn_user.contains(&format!(":room-{code_b}-g-")),
        "guest TURN subject should be isolated per guest ticket, got {guest_turn_user}"
    );
    assert!(!guest_turn_user.ends_with("-guest"));

    // A different guest ticket reusing the same clientId MUST NOT supersede guest_ws!
    let (_g2_room, guest2_ticket) = harness.join_ticket(&client, &code_b, None, json!({})).await;
    let mut guest2_ws = connect_ws(
        &format!(
            "{}/api/rooms/{code_b}/ws?clientId=guest-early&ticket={guest2_ticket}",
            harness.ws_base_url
        ),
        None,
    )
    .await;
    assert_eq!(recv_ws_json(&mut guest2_ws).await["type"], "welcome");
    assert_eq!(recv_ws_json(&mut guest_ws).await["type"], "peer-joined");

    // Host connects WS later -> receives welcome with isHost: true AND guest already in p2PeerId!
    let mut late_host_ws = connect_ws(
        &format!(
            "{}/api/rooms/{code_b}/ws?clientId=host-late",
            harness.ws_base_url
        ),
        Some(&admin_cookie),
    )
    .await;
    let late_host_welcome = recv_ws_json(&mut late_host_ws).await;
    assert_eq!(late_host_welcome["type"], "welcome");
    assert_eq!(late_host_welcome["isHost"], true);
    assert_eq!(late_host_welcome["p2PeerId"], guest_peer_id);
    assert_eq!(late_host_welcome["peers"].as_array().unwrap().len(), 3);
    assert!(
        late_host_welcome["iceServers"][0]["username"]
            .as_str()
            .unwrap()
            .ends_with(&format!(":room-{code_b}-{}", admin.id))
    );

    let guest_saw_host = recv_ws_json(&mut guest_ws).await;
    assert_eq!(guest_saw_host["type"], "peer-joined");
    assert_eq!(guest_saw_host["peer"]["isHost"], true);
    assert_eq!(guest_saw_host["p2PeerId"], guest_peer_id);

    // Same guest ticket + same clientId DOES supersede old guest_ws with Close(4000, "superseded")!
    let mut guest_ws_refreshed = connect_ws(
        &format!(
            "{}/api/rooms/{code_b}/ws?clientId=guest-early&ticket={guest_ticket}",
            harness.ws_base_url
        ),
        None,
    )
    .await;
    expect_ws_close(&mut guest_ws, close_code::SUPERSEDED, Some("superseded")).await;
    assert_eq!(
        recv_ws_json(&mut guest_ws_refreshed).await["type"],
        "welcome"
    );

    // Verify POST /join reflects live hostOnline: true & onlineCount: 3
    let (live_join_room, _) = harness.join_ticket(&client, &code_b, None, json!({})).await;
    assert_eq!(live_join_room["hostOnline"], true);
    assert_eq!(live_join_room["onlineCount"], 3);

    let _ = late_host_ws.close(None).await;
    let _ = guest_ws_refreshed.close(None).await;
    let _ = guest2_ws.close(None).await;

    harness.cleanup().await;
}

#[tokio::test]
async fn public_rooms_alias_and_live_ws_room_closed_broadcast_on_delete() {
    let harness = TestHarness::start(60, false).await;
    harness.set_setting("guestPlayEnabled", "1").await;
    let client = reqwest::Client::new();

    let (host, host_cookie) = harness.create_user_with_cookie("close_host", "user").await;
    let (_guest, guest_cookie) = harness.create_user_with_cookie("close_guest", "user").await;
    let core_id = harness.seed_core_artifact("fbneo", "1.0.0.3", 'd').await;
    let (rom_id, _) = harness
        .seed_rom_with_build(
            host.id,
            core_id,
            "三国战纪",
            "arcade",
            "kov",
            true,
            "verified",
            0x60,
        )
        .await;

    let created: Value = client
        .post(format!("{}/api/rooms", harness.base_url))
        .header("Cookie", &host_cookie)
        .json(&json!({
            "name": "三国战纪联机房",
            "romId": rom_id,
            "isPublic": true,
            "allowPlay": true,
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let code = created["code"].as_str().unwrap().to_string();

    // 1. GET /api/rooms/public alias matches GET /api/rooms
    let list_root: Value = client
        .get(format!("{}/api/rooms", harness.base_url))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let list_public: Value = client
        .get(format!("{}/api/rooms/public", harness.base_url))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(list_public, list_root);
    assert_eq!(list_public["rooms"].as_array().unwrap().len(), 1);
    assert_eq!(list_public["rooms"][0]["code"], code);
    assert_eq!(list_public["total"], 1);
    assert_eq!(list_public["page"], 1);
    assert_eq!(list_public["limit"], 60);
    assert_eq!(list_public["hasMore"], false);

    // 2. Connect both Host and Guest (with ticket) over WS
    let mut host_ws = connect_ws(
        &format!(
            "{}/api/rooms/{code}/ws?clientId=host-c1",
            harness.ws_base_url
        ),
        Some(&host_cookie),
    )
    .await;
    let host_welcome = recv_ws_json(&mut host_ws).await;
    assert_eq!(host_welcome["type"], "welcome");
    assert_eq!(host_welcome["isHost"], true);

    let (_jr, guest_ticket) = harness
        .join_ticket(&client, &code, Some(&guest_cookie), json!({}))
        .await;
    let mut guest_ws = connect_ws(
        &format!(
            "{}/api/rooms/{code}/ws?clientId=guest-c2&ticket={guest_ticket}",
            harness.ws_base_url
        ),
        Some(&guest_cookie),
    )
    .await;
    let guest_welcome = recv_ws_json(&mut guest_ws).await;
    assert_eq!(guest_welcome["type"], "welcome");
    assert_eq!(guest_welcome["isHost"], false);

    let joined_evt = recv_ws_json(&mut host_ws).await;
    assert_eq!(joined_evt["type"], "peer-joined");

    // 3. Host deletes room while both peers are connected -> both receive {"type":"room-closed"} + Close(4004)
    let del_res = client
        .delete(format!("{}/api/rooms/{code}", harness.base_url))
        .header("Cookie", &host_cookie)
        .send()
        .await
        .unwrap();
    assert_eq!(del_res.status(), StatusCode::OK);

    assert_eq!(
        recv_ws_json(&mut host_ws).await,
        json!({ "type": "room-closed" })
    );
    assert_eq!(
        recv_ws_json(&mut guest_ws).await,
        json!({ "type": "room-closed" })
    );

    expect_ws_close(&mut host_ws, close_code::ROOM_CLOSED, Some("room-closed")).await;
    expect_ws_close(&mut guest_ws, close_code::ROOM_CLOSED, Some("room-closed")).await;

    let list_after: Value = client
        .get(format!("{}/api/rooms/public", harness.base_url))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(list_after["rooms"], json!([]));
    assert_eq!(list_after["total"], 0);

    harness.cleanup().await;
}

#[tokio::test]
async fn seat_snapshot_fields_and_quick_match_tier_prioritization() {
    let harness = TestHarness::start(60, false).await;
    harness.set_setting("guestPlayEnabled", "1").await;
    let client = reqwest::Client::new();

    let (admin, admin_cookie) = harness.create_user_with_cookie("qm_admin", "admin").await;
    let (_alice, alice_cookie) = harness.create_user_with_cookie("qm_alice", "user").await;
    let (_bob, bob_cookie) = harness.create_user_with_cookie("qm_bob", "user").await;
    let (_carol, carol_cookie) = harness.create_user_with_cookie("qm_carol", "user").await;

    let arcade_core = harness.seed_core_artifact("fbneo", "1.0.0.3", '7').await;
    let nes_core = harness.seed_core_artifact("fceumm", "2024.10", '8').await;

    let (arcade_rom_id, _) = harness
        .seed_rom_with_build(
            admin.id,
            arcade_core,
            "合金弹头 3",
            "arcade",
            "mslug3",
            true,
            "verified",
            0x71,
        )
        .await;
    let (nes_rom_id, _) = harness
        .seed_rom_with_build(
            admin.id,
            nes_core,
            "双截龙 II",
            "nes",
            "dd2",
            true,
            "verified",
            0x78,
        )
        .await;

    // 1. Empty lobby -> 404 no_vacant_room (both empty body and {})
    let empty_qm = client
        .post(format!("{}/api/rooms/quick-match", harness.base_url))
        .header("X-Forwarded-For", "203.0.113.1")
        .body("")
        .send()
        .await
        .unwrap();
    assert_eq!(empty_qm.status(), StatusCode::NOT_FOUND);
    assert_eq!(
        empty_qm.json::<Value>().await.unwrap(),
        json!({
            "error": "当前暂无在线缺 2P 的公开房间，快去开一间吧",
            "code": "no_vacant_room",
        })
    );

    // 2. Private, password-protected, and closed public rooms are all excluded from quick-match
    let _private_room: Value = client
        .post(format!("{}/api/rooms", harness.base_url))
        .header("Cookie", &alice_cookie)
        .json(&json!({
            "name": "私密一起玩",
            "romId": arcade_rom_id,
            "isPublic": false,
            "allowPlay": true,
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();

    let _pw_room: Value = client
        .post(format!("{}/api/rooms", harness.base_url))
        .header("Cookie", &alice_cookie)
        .json(&json!({
            "name": "加密一起玩",
            "romId": arcade_rom_id,
            "isPublic": true,
            "allowPlay": true,
            "password": "coop-password",
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();

    let closed_room: Value = client
        .post(format!("{}/api/rooms", harness.base_url))
        .header("Cookie", &alice_cookie)
        .json(&json!({
            "name": "即将关闭房间",
            "romId": arcade_rom_id,
            "isPublic": true,
            "allowPlay": true,
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let closed_code = closed_room["code"].as_str().unwrap();
    let del_closed = client
        .delete(format!("{}/api/rooms/{closed_code}", harness.base_url))
        .header("Cookie", &alice_cookie)
        .send()
        .await
        .unwrap();
    assert_eq!(del_closed.status(), StatusCode::OK);

    let still_none = client
        .post(format!("{}/api/rooms/quick-match", harness.base_url))
        .header("X-Forwarded-For", "203.0.113.1")
        .json(&json!({}))
        .send()
        .await
        .unwrap();
    assert_eq!(still_none.status(), StatusCode::NOT_FOUND);
    assert_eq!(
        still_none.json::<Value>().await.unwrap()["code"],
        "no_vacant_room"
    );

    // 3. Offline spectator-only room (old Tier 3: allowPlay = false, host offline)
    //    Per CONTRACT.md §6, quick-match now strictly excludes it (404 no_vacant_room).
    let tier3_room: Value = client
        .post(format!("{}/api/rooms", harness.base_url))
        .header("Cookie", &admin_cookie)
        .json(&json!({
            "name": "离线纯围观房",
            "romId": arcade_rom_id,
            "isPublic": true,
            "allowPlay": false,
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let tier3_code = tier3_room["code"].as_str().unwrap().to_string();

    let list_with_t3: Value = client
        .get(format!("{}/api/rooms", harness.base_url))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let t3_in_list = list_with_t3["rooms"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["code"] == tier3_code)
        .expect("tier3_code in public rooms");
    assert_eq!(t3_in_list["hostOnline"], false);
    assert_eq!(t3_in_list["p2Occupied"], false);
    assert_eq!(t3_in_list["hasVacantP2"], false);

    let qm_tier3 = client
        .post(format!("{}/api/rooms/quick-match", harness.base_url))
        .header("X-Forwarded-For", "203.0.113.1")
        .json(&json!({}))
        .send()
        .await
        .unwrap();
    assert_eq!(qm_tier3.status(), StatusCode::NOT_FOUND);
    assert_eq!(
        qm_tier3.json::<Value>().await.unwrap()["code"],
        "no_vacant_room"
    );

    // 4. Full 2P room (old Tier 2: hostOnline = true, p2Occupied = true, hasVacantP2 = false)
    //    Verify live p2Occupied / hasVacantP2 transitions on GET /api/rooms, /mine, /join, PATCH!
    let full_room: Value = client
        .post(format!("{}/api/rooms", harness.base_url))
        .header("Cookie", &admin_cookie)
        .json(&json!({
            "name": "双人同乐已满房",
            "romId": arcade_rom_id,
            "isPublic": true,
            "allowPlay": true,
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let full_code = full_room["code"].as_str().unwrap().to_string();

    // Before WS connects: p2Occupied = false, hasVacantP2 = true
    let (join_before_ws, _) = harness
        .join_ticket(&client, &full_code, None, json!({}))
        .await;
    assert_eq!(join_before_ws["hostOnline"], false);
    assert_eq!(join_before_ws["onlineCount"], 0);
    assert_eq!(join_before_ws["p2Occupied"], false);
    assert_eq!(join_before_ws["hasVacantP2"], true);

    // Host connects -> hostOnline = true, p2Occupied = false, hasVacantP2 = true
    let mut full_host_ws = connect_ws(
        &format!(
            "{}/api/rooms/{full_code}/ws?clientId=admin-h",
            harness.ws_base_url
        ),
        Some(&admin_cookie),
    )
    .await;
    let _ = recv_ws_json(&mut full_host_ws).await;

    let list_host_only: Value = client
        .get(format!("{}/api/rooms", harness.base_url))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let full_in_list = list_host_only["rooms"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["code"] == full_code)
        .expect("full_code in public rooms");
    assert_eq!(full_in_list["hostOnline"], true);
    assert_eq!(full_in_list["onlineCount"], 1);
    assert_eq!(full_in_list["p2Occupied"], false);
    assert_eq!(full_in_list["hasVacantP2"], true);

    // Carol joins as 2P (with ticket) -> p2Occupied = true, hasVacantP2 = false
    let (_carol_jr, carol_ticket) = harness
        .join_ticket(&client, &full_code, Some(&carol_cookie), json!({}))
        .await;
    let mut full_p2_ws = connect_ws(
        &format!(
            "{}/api/rooms/{full_code}/ws?clientId=carol-p2&ticket={carol_ticket}",
            harness.ws_base_url
        ),
        Some(&carol_cookie),
    )
    .await;
    let _ = recv_ws_json(&mut full_p2_ws).await;
    let _ = recv_ws_json(&mut full_host_ws).await; // peer-joined

    let list_with_p2: Value = client
        .get(format!("{}/api/rooms", harness.base_url))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let full_occupied = list_with_p2["rooms"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["code"] == full_code)
        .unwrap();
    assert_eq!(full_occupied["hostOnline"], true);
    assert_eq!(full_occupied["onlineCount"], 2);
    assert_eq!(full_occupied["p2Occupied"], true);
    assert_eq!(full_occupied["hasVacantP2"], false);

    // Verify GET /api/rooms/mine and PATCH /api/rooms/{code} also expose p2Occupied & hasVacantP2
    let admin_mine: Value = client
        .get(format!("{}/api/rooms/mine", harness.base_url))
        .header("Cookie", &admin_cookie)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let full_in_mine = admin_mine["rooms"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["code"] == full_code)
        .unwrap();
    assert_eq!(full_in_mine["p2Occupied"], true);
    assert_eq!(full_in_mine["hasVacantP2"], false);

    let patched_full: Value = client
        .patch(format!("{}/api/rooms/{full_code}", harness.base_url))
        .header("Cookie", &admin_cookie)
        .json(&json!({ "name": "双人同乐满员房" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(patched_full["p2Occupied"], true);
    assert_eq!(patched_full["hasVacantP2"], false);

    // Per CONTRACT.md §6, full 2P room is excluded from quick-match -> 404 no_vacant_room
    let qm_full = client
        .post(format!("{}/api/rooms/quick-match", harness.base_url))
        .header("X-Forwarded-For", "203.0.113.1")
        .json(&json!({}))
        .send()
        .await
        .unwrap();
    assert_eq!(qm_full.status(), StatusCode::NOT_FOUND);
    assert_eq!(
        qm_full.json::<Value>().await.unwrap()["code"],
        "no_vacant_room"
    );

    // 5. Offline allowPlay = true room (old Tier 1) is ALSO excluded per CONTRACT.md §6
    let tier1_room: Value = client
        .post(format!("{}/api/rooms", harness.base_url))
        .header("Cookie", &alice_cookie)
        .json(&json!({
            "name": "Alice 缺 2P 等人房",
            "romId": nes_rom_id,
            "isPublic": true,
            "allowPlay": true,
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let tier1_code = tier1_room["code"].as_str().unwrap().to_string();

    let qm_offline_t1 = client
        .post(format!("{}/api/rooms/quick-match", harness.base_url))
        .header("Cookie", &bob_cookie)
        .header("X-Forwarded-For", "203.0.113.2")
        .json(&json!({}))
        .send()
        .await
        .unwrap();
    assert_eq!(qm_offline_t1.status(), StatusCode::NOT_FOUND);
    assert_eq!(
        qm_offline_t1.json::<Value>().await.unwrap()["code"],
        "no_vacant_room"
    );

    // 6. Online vacant-P2 room (Tier 0): matches, reserves P2 for 15s, and prefers newest created_at DESC
    let tier0_older: Value = client
        .post(format!("{}/api/rooms", harness.base_url))
        .header("Cookie", &admin_cookie)
        .json(&json!({
            "name": "在线缺 2P 一起玩 A",
            "romId": arcade_rom_id,
            "isPublic": true,
            "allowPlay": true,
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let tier0_older_code = tier0_older["code"].as_str().unwrap().to_string();
    let mut tier0_older_ws = connect_ws(
        &format!(
            "{}/api/rooms/{tier0_older_code}/ws?clientId=t0-old",
            harness.ws_base_url
        ),
        Some(&admin_cookie),
    )
    .await;
    let _ = recv_ws_json(&mut tier0_older_ws).await;

    let qm_tier0_first: Value = client
        .post(format!("{}/api/rooms/quick-match", harness.base_url))
        .header("Cookie", &bob_cookie)
        .header("X-Forwarded-For", "203.0.113.2")
        .json(&json!({}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(qm_tier0_first["room"]["code"], tier0_older_code);
    assert_eq!(qm_tier0_first["room"]["hostOnline"], true);
    assert_eq!(qm_tier0_first["room"]["p2Occupied"], false);
    assert_eq!(qm_tier0_first["room"]["hasVacantP2"], true);
    assert!(
        qm_tier0_first["ticket"]
            .as_str()
            .is_some_and(|s| !s.is_empty())
    );
    let reserve_tok = qm_tier0_first["reserveToken"]
        .as_str()
        .expect("reserveToken")
        .to_string();

    // While reserved for Bob, Carol cannot also quick-match tier0_older_code!
    let qm_while_reserved = client
        .post(format!("{}/api/rooms/quick-match", harness.base_url))
        .header("Cookie", &carol_cookie)
        .header("X-Forwarded-For", "203.0.113.3")
        .json(&json!({}))
        .send()
        .await
        .unwrap();
    assert_eq!(qm_while_reserved.status(), StatusCode::NOT_FOUND);
    assert_eq!(
        qm_while_reserved.json::<Value>().await.unwrap()["code"],
        "no_vacant_room"
    );

    // Release the reservation so both Tier 0 rooms below compete purely on created_at DESC
    harness
        .state
        .room_hub()
        .release_p2_reservation(&tier0_older_code, &reserve_tok);

    // Newer Tier 0 room wins tie-break by newest created_at DESC
    let tier0_newer: Value = client
        .post(format!("{}/api/rooms", harness.base_url))
        .header("Cookie", &carol_cookie)
        .json(&json!({
            "name": "在线缺 2P 一起玩 B",
            "romId": arcade_rom_id,
            "isPublic": true,
            "allowPlay": true,
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let tier0_newer_code = tier0_newer["code"].as_str().unwrap().to_string();
    let mut tier0_newer_ws = connect_ws(
        &format!(
            "{}/api/rooms/{tier0_newer_code}/ws?clientId=t0-new",
            harness.ws_base_url
        ),
        Some(&carol_cookie),
    )
    .await;
    let _ = recv_ws_json(&mut tier0_newer_ws).await;

    let qm_tier0_newer: Value = client
        .post(format!("{}/api/rooms/quick-match", harness.base_url))
        .header("Cookie", &bob_cookie)
        .header("X-Forwarded-For", "203.0.113.2")
        .json(&json!({}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(qm_tier0_newer["room"]["code"], tier0_newer_code);

    // Bring Alice online in tier1_code (NES): Alice skips her own NES room, Bob filters to it!
    let mut alice_nes_ws = connect_ws(
        &format!(
            "{}/api/rooms/{tier1_code}/ws?clientId=alice-nes",
            harness.ws_base_url
        ),
        Some(&alice_cookie),
    )
    .await;
    let _ = recv_ws_json(&mut alice_nes_ws).await;

    let qm_alice_nes = client
        .post(format!("{}/api/rooms/quick-match", harness.base_url))
        .header("Cookie", &alice_cookie)
        .header("X-Forwarded-For", "203.0.113.4")
        .json(&json!({ "platform": "nes" }))
        .send()
        .await
        .unwrap();
    assert_eq!(qm_alice_nes.status(), StatusCode::NOT_FOUND);
    assert_eq!(
        qm_alice_nes.json::<Value>().await.unwrap()["code"],
        "no_vacant_room"
    );

    let qm_nes_filter: Value = client
        .post(format!("{}/api/rooms/quick-match", harness.base_url))
        .header("Cookie", &bob_cookie)
        .header("X-Forwarded-For", "203.0.113.2")
        .json(&json!({ "platform": "nes", "romId": nes_rom_id }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(qm_nes_filter["room"]["code"], tier1_code);

    // When Carol leaves full_code's 2P seat, full_code transitions back to p2Occupied = false, hasVacantP2 = true
    let _ = full_p2_ws.close(None).await;
    let left_evt = recv_ws_json(&mut full_host_ws).await;
    assert_eq!(left_evt["type"], "peer-left");

    let (after_leave_room, _) = harness
        .join_ticket(&client, &full_code, None, json!({}))
        .await;
    assert_eq!(after_leave_room["onlineCount"], 1);
    assert_eq!(after_leave_room["p2Occupied"], false);
    assert_eq!(after_leave_room["hasVacantP2"], true);

    // 7. Netplay kill-switch blocks non-admin quick-match with 403 while admin bypasses
    harness.set_setting("netplayEnabled", "0").await;

    let disabled_qm = client
        .post(format!("{}/api/rooms/quick-match", harness.base_url))
        .header("X-Forwarded-For", "203.0.113.1")
        .json(&json!({}))
        .send()
        .await
        .unwrap();
    assert_eq!(disabled_qm.status(), StatusCode::FORBIDDEN);
    assert_eq!(
        disabled_qm.json::<Value>().await.unwrap(),
        json!({ "error": "管理员已关闭对战功能", "code": "netplay_disabled" })
    );

    // Note: tier0_older_code and full_code are owned by admin; Bob's later NES quick-match
    // automatically released his earlier reservation on tier0_newer_code (Carol's newer room),
    // so admin bypass now matches tier0_newer_code (newest created_at DESC).
    let admin_nes_res = qm_nes_filter["reserveToken"].as_str().unwrap();
    harness
        .state
        .room_hub()
        .release_p2_reservation(&tier1_code, admin_nes_res);
    let admin_qm = client
        .post(format!("{}/api/rooms/quick-match", harness.base_url))
        .header("Cookie", &admin_cookie)
        .header("X-Forwarded-For", "203.0.113.5")
        .json(&json!({}))
        .send()
        .await
        .unwrap();
    assert_eq!(admin_qm.status(), StatusCode::OK);
    assert_eq!(
        admin_qm.json::<Value>().await.unwrap()["room"]["code"],
        tier0_newer_code
    );

    let _ = full_host_ws.close(None).await;
    let _ = tier0_older_ws.close(None).await;
    let _ = tier0_newer_ws.close(None).await;
    let _ = alice_nes_ws.close(None).await;
    harness.cleanup().await;
}
