use std::net::SocketAddr;
use std::sync::Arc;

use chrono::DateTime;
use http::{StatusCode, header};
use pa_core::canonical::sha256_hex;
use pa_server::build_app;
use pa_server::config::{CookieSecureMode, ServerConfig};
use pa_server::state::AppState;
use pa_storage::{
    BlobStore, LocalFsBlobStore, connect_pool, ensure_initial_admin, hash_password_bcrypt_cost,
    run_migrations, seed_builtin_cores,
};
use rand::RngCore;
use serde_json::{Value, json};
use sqlx::PgPool;
use tempfile::TempDir;
use tokio::task::JoinHandle;
use url::Url;

struct TestHarness {
    admin_url: String,
    db_name: String,
    pub pool: PgPool,
    pub blob_store: Arc<dyn BlobStore>,
    pub state: AppState,
    pub base_url: String,
    _temp_dir: TempDir,
    server_task: Option<JoinHandle<()>>,
    cleaned: bool,
}

impl TestHarness {
    async fn spawn_with_config<F>(configure: F) -> Self
    where
        F: FnOnce(&mut ServerConfig),
    {
        let admin_url = std::env::var("TEST_DATABASE_URL")
            .unwrap_or_else(|_| "postgres://postgres@127.0.0.1:25432/postgres".to_string());

        let mut rnd = [0u8; 8];
        rand::thread_rng().fill_bytes(&mut rnd);
        let db_name = format!("pa_srv_a_{}", hex::encode(rnd));

        let admin_pool = connect_pool(&admin_url, 2)
            .await
            .expect("connect to PostgreSQL 17 admin DB");
        sqlx::query(&format!("CREATE DATABASE {db_name}"))
            .execute(&admin_pool)
            .await
            .expect("create isolated pa_srv_a test database");
        admin_pool.close().await;

        let mut db_url = Url::parse(&admin_url).expect("valid admin postgres URL");
        db_url.set_path(&format!("/{db_name}"));

        let pool = connect_pool(db_url.as_str(), 8)
            .await
            .expect("connect to isolated test database");
        run_migrations(&pool).await.expect("run migrations");

        let temp_dir = TempDir::new().expect("create temp dir");
        let asset_root = temp_dir.path().join("library-assets");
        let saves_dir = temp_dir.path().join("saves");
        let cores_dir = temp_dir.path().join("cores");
        let bios_dir = temp_dir.path().join("bios");
        let web_dist_dir = temp_dir.path().join("web-dist");
        std::fs::create_dir_all(&asset_root).unwrap();
        std::fs::create_dir_all(&saves_dir).unwrap();
        std::fs::create_dir_all(&cores_dir).unwrap();
        std::fs::create_dir_all(&bios_dir).unwrap();

        let mut config = ServerConfig {
            host: "127.0.0.1".to_string(),
            port: 0,
            database_url: db_url.to_string(),
            db_max_connections: 8,
            cores_dir,
            bios_dir,
            saves_dir: saves_dir.clone(),
            asset_root: asset_root.clone(),
            web_dist_dir,
            admin_username: "admin".to_string(),
            admin_password: "admin-init-pw".to_string(),
            cookie_secure: CookieSecureMode::Auto,
            trust_proxy_headers: true,
            trusted_proxy_hops: 1,
            public_origin: None,
            allowed_origins: Vec::new(),
            rate_limit_auth_per_min: 60,
            rate_limit_upload_per_min: 60,
            rate_limit_download_per_min: 120,
            rate_limit_save_per_min: 120,
            request_timeout_secs: 30,
            max_upload_bytes: 64 * 1024 * 1024,
            max_state_bytes: 8 * 1024 * 1024,
            max_user_save_quota_bytes: 536_870_912,
            default_user_quota_bytes: 0,
            registration_enabled_default: true,
            experimental_unverified_enabled: false,
            turn: None,
        };
        configure(&mut config);

        ensure_initial_admin(&pool, &config.admin_username, &config.admin_password)
            .await
            .expect("bootstrap initial admin");

        let blob_store: Arc<dyn BlobStore> =
            Arc::new(LocalFsBlobStore::with_saves_dir(&asset_root, &saves_dir));
        let state = AppState::new(config, pool.clone(), blob_store.clone());
        let app = build_app(state.clone());

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind ephemeral listener");
        let addr = listener.local_addr().expect("local_addr");
        let base_url = format!("http://{addr}");

        let server_task = tokio::spawn(async move {
            let _ = axum::serve(
                listener,
                app.into_make_service_with_connect_info::<SocketAddr>(),
            )
            .await;
        });

        Self {
            admin_url,
            db_name,
            pool,
            blob_store,
            state,
            base_url,
            _temp_dir: temp_dir,
            server_task: Some(server_task),
            cleaned: false,
        }
    }

    async fn cleanup(mut self) {
        self.cleaned = true;
        if let Some(task) = self.server_task.take() {
            task.abort();
            let _ = task.await;
        }
        self.pool.close().await;
        drop_database(&self.admin_url, &self.db_name).await;
    }
}

impl Drop for TestHarness {
    fn drop(&mut self) {
        if !self.cleaned {
            if let Some(task) = self.server_task.take() {
                task.abort();
            }
            let admin_url = self.admin_url.clone();
            let db_name = self.db_name.clone();
            let _ = std::thread::spawn(move || {
                if let Ok(rt) = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                {
                    rt.block_on(drop_database(&admin_url, &db_name));
                }
            })
            .join();
        }
    }
}

async fn drop_database(admin_url: &str, db_name: &str) {
    if let Ok(admin_pool) = connect_pool(admin_url, 2).await {
        let _ = sqlx::query(&format!("DROP DATABASE IF EXISTS {db_name} WITH (FORCE)"))
            .execute(&admin_pool)
            .await;
        admin_pool.close().await;
    }
}

fn build_cookie_client() -> reqwest::Client {
    reqwest::Client::builder()
        .cookie_store(true)
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .expect("build reqwest cookie client")
}

fn build_raw_client() -> reqwest::Client {
    reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .expect("build reqwest raw client")
}

// ============================================================================
// 1. Register -> /me -> Password Change -> Logout -> Login + registrationEnabled = "0" (403)
// ============================================================================

#[tokio::test]
async fn auth_lifecycle_and_registration_gate_contract() {
    let h = TestHarness::spawn_with_config(|_| {}).await;
    let client = build_cookie_client();
    let admin_client = build_cookie_client();

    // Unauthenticated /api/auth/me returns {"user": null}
    let me0: Value = client
        .get(format!("{}/api/auth/me", h.base_url))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(me0, json!({ "user": null }));

    // Invalid username / password validation -> 400
    let bad_reg = client
        .post(format!("{}/api/auth/register", h.base_url))
        .json(&json!({ "username": "ab", "password": "123" }))
        .send()
        .await
        .unwrap();
    assert_eq!(bad_reg.status(), StatusCode::BAD_REQUEST);
    assert_eq!(
        bad_reg.json::<Value>().await.unwrap(),
        json!({ "error": "用户名需为 3~32 位字母、数字、下划线或短横线", "code": "bad_request" })
    );

    // Register valid user -> 200 + Set-Cookie + user payload
    let reg_res = client
        .post(format!("{}/api/auth/register", h.base_url))
        .json(&json!({ "username": "player_one", "password": "password123" }))
        .send()
        .await
        .unwrap();
    assert_eq!(reg_res.status(), StatusCode::OK);
    let set_cookie = reg_res
        .headers()
        .get(header::SET_COOKIE)
        .expect("Set-Cookie on register")
        .to_str()
        .unwrap()
        .to_string();
    assert!(set_cookie.starts_with("session="));
    assert!(set_cookie.contains("HttpOnly"));
    let session_cookie_pair = set_cookie.split(';').next().unwrap().to_string();

    let reg_json: Value = reg_res.json().await.unwrap();
    let player_id = reg_json["id"].as_i64().expect("numeric user id");
    assert_eq!(reg_json["username"], "player_one");
    assert_eq!(reg_json["role"], "user");
    assert_eq!(reg_json["usedBytes"], 0);
    assert_eq!(reg_json["quotaBytes"], Value::Null);

    // Duplicate registration -> 409
    let dup_res = build_raw_client()
        .post(format!("{}/api/auth/register", h.base_url))
        .json(&json!({ "username": "player_one", "password": "password123" }))
        .send()
        .await
        .unwrap();
    assert_eq!(dup_res.status(), StatusCode::CONFLICT);
    assert_eq!(
        dup_res.json::<Value>().await.unwrap(),
        json!({ "error": "用户名已被占用", "code": "conflict" })
    );

    // /api/auth/me returns authenticated user
    let me1: Value = client
        .get(format!("{}/api/auth/me", h.base_url))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        me1,
        json!({
            "user": {
                "id": player_id,
                "username": "player_one",
                "role": "user",
                "usedBytes": 0,
                "quotaBytes": null,
            }
        })
    );

    // Password change: wrong current password -> 401; valid change -> 200
    let wrong_pw = client
        .post(format!("{}/api/auth/password", h.base_url))
        .json(&json!({
            "currentPassword": "wrong-password",
            "newPassword": "newpassword456"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(wrong_pw.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(
        wrong_pw.json::<Value>().await.unwrap(),
        json!({ "error": "当前密码不正确", "code": "unauthorized" })
    );

    let ok_pw = client
        .post(format!("{}/api/auth/password", h.base_url))
        .json(&json!({
            "currentPassword": "password123",
            "newPassword": "newpassword456"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(ok_pw.status(), StatusCode::OK);
    assert_eq!(ok_pw.json::<Value>().await.unwrap(), json!({ "ok": true }));

    // Logout -> clears cookie and destroys server-side session
    let logout_res = client
        .post(format!("{}/api/auth/logout", h.base_url))
        .send()
        .await
        .unwrap();
    assert_eq!(logout_res.status(), StatusCode::OK);
    let clear_hdr = logout_res
        .headers()
        .get(header::SET_COOKIE)
        .unwrap()
        .to_str()
        .unwrap();
    assert!(clear_hdr.contains("Max-Age=0"));
    assert_eq!(
        logout_res.json::<Value>().await.unwrap(),
        json!({ "ok": true })
    );

    // Replaying old session cookie after logout must yield {"user": null}
    let replay_me: Value = build_raw_client()
        .get(format!("{}/api/auth/me", h.base_url))
        .header(header::COOKIE, &session_cookie_pair)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(replay_me, json!({ "user": null }));

    // Login with old password fails (401), login with new password succeeds (200)
    let old_login = client
        .post(format!("{}/api/auth/login", h.base_url))
        .json(&json!({ "username": "player_one", "password": "password123" }))
        .send()
        .await
        .unwrap();
    assert_eq!(old_login.status(), StatusCode::UNAUTHORIZED);

    let new_login = client
        .post(format!("{}/api/auth/login", h.base_url))
        .json(&json!({ "username": "player_one", "password": "newpassword456" }))
        .send()
        .await
        .unwrap();
    assert_eq!(new_login.status(), StatusCode::OK);
    let login_json: Value = new_login.json().await.unwrap();
    assert_eq!(login_json["id"], player_id);
    assert_eq!(login_json["username"], "player_one");

    // Admin logs in and disables public registration + sets defaultUserQuotaBytes
    let admin_login = admin_client
        .post(format!("{}/api/auth/login", h.base_url))
        .json(&json!({ "username": "admin", "password": "admin-init-pw" }))
        .send()
        .await
        .unwrap();
    assert_eq!(admin_login.status(), StatusCode::OK);

    // Non-object PATCH /api/admin/settings -> 400 {"error":"格式不正确"}
    let bad_settings = admin_client
        .patch(format!("{}/api/admin/settings", h.base_url))
        .header(header::CONTENT_TYPE, "application/json")
        .body("[1, 2, 3]")
        .send()
        .await
        .unwrap();
    assert_eq!(bad_settings.status(), StatusCode::BAD_REQUEST);
    assert_eq!(
        bad_settings.json::<Value>().await.unwrap(),
        json!({ "error": "格式不正确", "code": "bad_request" })
    );

    // Invalid setting returns 400 {code: "invalid_setting", field} and never silently drops or partially commits
    let invalid_settings = admin_client
        .patch(format!("{}/api/admin/settings", h.base_url))
        .json(&json!({
            "siteTitle": "不应该被写入",
            "siteSubtitle": "   "
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(invalid_settings.status(), StatusCode::BAD_REQUEST);
    let invalid_body: Value = invalid_settings.json().await.unwrap();
    assert_eq!(invalid_body["code"], "invalid_setting");
    assert_eq!(invalid_body["field"], "siteSubtitle");

    let patch_settings = admin_client
        .patch(format!("{}/api/admin/settings", h.base_url))
        .json(&json!({
            "siteTitle": "  像素怀旧馆  ",
            "registrationEnabled": false,
            "defaultUserQuotaBytes": 104_857_600,
            "guestPlayEnabled": true
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(patch_settings.status(), StatusCode::OK);
    let admin_settings_map: Value = patch_settings.json().await.unwrap();
    assert_eq!(admin_settings_map["siteTitle"], "像素怀旧馆");
    assert_eq!(
        admin_settings_map["siteSubtitle"],
        "Pixel Arcade 在线怀旧游戏厅"
    );
    assert_eq!(admin_settings_map["registrationEnabled"], "0");
    assert_eq!(admin_settings_map["guestPlayEnabled"], "1");
    assert_eq!(admin_settings_map["defaultUserQuotaBytes"], "104857600");

    // Public GET /api/settings reflects invalidated cache immediately
    let pub_settings: Value = build_raw_client()
        .get(format!("{}/api/settings", h.base_url))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(pub_settings["siteTitle"], "像素怀旧馆");
    assert_eq!(pub_settings["registrationEnabled"], "0");
    assert_eq!(pub_settings["defaultUserQuotaBytes"], 104_857_600);
    assert_eq!(pub_settings["maxUploadBytes"], 64 * 1024 * 1024);

    // Public registration is now blocked with 403
    let blocked_reg = build_raw_client()
        .post(format!("{}/api/auth/register", h.base_url))
        .json(&json!({ "username": "newcomer", "password": "password123" }))
        .send()
        .await
        .unwrap();
    assert_eq!(blocked_reg.status(), StatusCode::FORBIDDEN);
    assert_eq!(
        blocked_reg.json::<Value>().await.unwrap(),
        json!({ "error": "当前站点已关闭公开注册", "code": "forbidden" })
    );

    h.cleanup().await;
}

// ============================================================================
// 2. Legacy $2b$ Bcrypt Login -> Transparent PostgreSQL Upgrade to $argon2id$
// ============================================================================

#[tokio::test]
async fn legacy_bcrypt_login_transparently_upgrades_hash_to_argon2id() {
    let h = TestHarness::spawn_with_config(|_| {}).await;

    let legacy_bcrypt = hash_password_bcrypt_cost("retro-1990-pw".to_string(), 4)
        .await
        .expect("generate legacy $2b$ bcrypt hash");
    assert!(
        legacy_bcrypt.starts_with("$2b$"),
        "expected $2b$ prefix, got {legacy_bcrypt}"
    );

    let (legacy_user_id,): (i64,) = sqlx::query_as(
        r#"
        INSERT INTO users (username, password_hash, role, status)
        VALUES ('legacy_hero', $1, 'user', 1)
        RETURNING id
        "#,
    )
    .bind(&legacy_bcrypt)
    .fetch_one(&h.pool)
    .await
    .unwrap();

    let client = build_cookie_client();

    // Wrong password fails with 401 and does NOT touch the stored $2b$ hash
    let wrong_res = client
        .post(format!("{}/api/auth/login", h.base_url))
        .json(&json!({ "username": "legacy_hero", "password": "wrong-password" }))
        .send()
        .await
        .unwrap();
    assert_eq!(wrong_res.status(), StatusCode::UNAUTHORIZED);

    let (hash_after_fail,): (String,) =
        sqlx::query_as("SELECT password_hash FROM users WHERE id = $1")
            .bind(legacy_user_id)
            .fetch_one(&h.pool)
            .await
            .unwrap();
    assert_eq!(hash_after_fail, legacy_bcrypt);

    // Correct password logs in and transparently upgrades users.password_hash to $argon2id$
    let ok_res = client
        .post(format!("{}/api/auth/login", h.base_url))
        .json(&json!({ "username": "legacy_hero", "password": "retro-1990-pw" }))
        .send()
        .await
        .unwrap();
    assert_eq!(ok_res.status(), StatusCode::OK);
    let body: Value = ok_res.json().await.unwrap();
    assert_eq!(body["id"], legacy_user_id);
    assert_eq!(body["username"], "legacy_hero");

    let (upgraded_hash,): (String,) =
        sqlx::query_as("SELECT password_hash FROM users WHERE id = $1")
            .bind(legacy_user_id)
            .fetch_one(&h.pool)
            .await
            .unwrap();
    assert!(
        upgraded_hash.starts_with("$argon2id$"),
        "expected PostgreSQL password_hash to upgrade to $argon2id$, got {upgraded_hash}"
    );

    // Subsequent login verifies against the upgraded $argon2id$ hash
    let second_res = build_raw_client()
        .post(format!("{}/api/auth/login", h.base_url))
        .json(&json!({ "username": "legacy_hero", "password": "retro-1990-pw" }))
        .send()
        .await
        .unwrap();
    assert_eq!(second_res.status(), StatusCode::OK);

    h.cleanup().await;
}

// ============================================================================
// 3. Adaptive Secure Cookie (COOKIE_SECURE=auto) & 429 Retry-After Rate Limit
// ============================================================================

#[tokio::test]
async fn adaptive_secure_cookie_and_auth_token_bucket_rate_limiting() {
    let h = TestHarness::spawn_with_config(|cfg| {
        cfg.cookie_secure = CookieSecureMode::Auto;
        cfg.trust_proxy_headers = true;
        cfg.rate_limit_auth_per_min = 3; // Burst = 3, refill = 1 token / 20s
    })
    .await;
    let raw = build_raw_client();

    // 3a. Plain HTTP login -> Set-Cookie does NOT include `; Secure`
    let http_login = raw
        .post(format!("{}/api/auth/login", h.base_url))
        .header("x-forwarded-for", "198.51.100.10")
        .json(&json!({ "username": "admin", "password": "admin-init-pw" }))
        .send()
        .await
        .unwrap();
    assert_eq!(http_login.status(), StatusCode::OK);
    let http_cookie = http_login
        .headers()
        .get(header::SET_COOKIE)
        .unwrap()
        .to_str()
        .unwrap();
    assert!(
        !http_cookie.contains("Secure"),
        "HTTP Set-Cookie must omit Secure under COOKIE_SECURE=auto: {http_cookie}"
    );

    // 3b. Proxied HTTPS login (`X-Forwarded-Proto: https`) -> Set-Cookie includes `; Secure`
    let https_login = raw
        .post(format!("{}/api/auth/login", h.base_url))
        .header("x-forwarded-for", "198.51.100.11")
        .header("x-forwarded-proto", "https")
        .json(&json!({ "username": "admin", "password": "admin-init-pw" }))
        .send()
        .await
        .unwrap();
    assert_eq!(https_login.status(), StatusCode::OK);
    let https_cookie = https_login
        .headers()
        .get(header::SET_COOKIE)
        .unwrap()
        .to_str()
        .unwrap();
    assert!(
        https_cookie.ends_with("; Secure"),
        "X-Forwarded-Proto: https Set-Cookie must end with '; Secure': {https_cookie}"
    );

    // Proxied HTTPS logout also emits `; Secure` on the clearing cookie
    let https_logout = raw
        .post(format!("{}/api/auth/logout", h.base_url))
        .header("x-forwarded-proto", "https")
        .send()
        .await
        .unwrap();
    assert_eq!(https_logout.status(), StatusCode::OK);
    let https_clear = https_logout
        .headers()
        .get(header::SET_COOKIE)
        .unwrap()
        .to_str()
        .unwrap();
    assert!(https_clear.contains("Max-Age=0") && https_clear.ends_with("; Secure"));

    // 3c. Token-bucket rate limiting on repeated login attempts from 203.0.113.77
    for attempt in 1..=3 {
        let res = raw
            .post(format!("{}/api/auth/login", h.base_url))
            .header("x-forwarded-for", "203.0.113.77")
            .json(&json!({ "username": "admin", "password": "wrong-password" }))
            .send()
            .await
            .unwrap();
        assert_eq!(
            res.status(),
            StatusCode::UNAUTHORIZED,
            "attempt {attempt} within burst should reach auth check"
        );
    }

    let throttled = raw
        .post(format!("{}/api/auth/login", h.base_url))
        .header("x-forwarded-for", "203.0.113.77")
        .json(&json!({ "username": "admin", "password": "admin-init-pw" }))
        .send()
        .await
        .unwrap();
    assert_eq!(throttled.status(), StatusCode::TOO_MANY_REQUESTS);
    let retry_after: u64 = throttled
        .headers()
        .get(header::RETRY_AFTER)
        .expect("429 response must include Retry-After header")
        .to_str()
        .unwrap()
        .parse()
        .expect("numeric Retry-After seconds");
    assert!(
        retry_after >= 1,
        "expected Retry-After >= 1, got {retry_after}"
    );
    assert_eq!(
        throttled.json::<Value>().await.unwrap(),
        json!({ "error": "请求过于频繁，请稍后再试", "code": "rate_limited" })
    );

    // Independent IP is unaffected
    let other_ip = raw
        .post(format!("{}/api/auth/login", h.base_url))
        .header("x-forwarded-for", "203.0.113.88")
        .json(&json!({ "username": "admin", "password": "admin-init-pw" }))
        .send()
        .await
        .unwrap();
    assert_eq!(other_ip.status(), StatusCode::OK);

    h.cleanup().await;
}

// ============================================================================
// 4. /api/cores/... & /api/bios/... Streaming (200, Range 206, If-None-Match 304)
// ============================================================================

#[tokio::test]
async fn cores_and_bios_stream_full_range_and_conditional_304_after_seed() {
    let h = TestHarness::spawn_with_config(|_| {}).await;

    let cores_dir = h.state.config().cores_dir.clone();
    let bios_dir = h.state.config().bios_dir.clone();
    std::fs::create_dir_all(bios_dir.join("arcade")).unwrap();
    std::fs::create_dir_all(bios_dir.join("fds")).unwrap();

    let fbneo_js_bytes =
        b"// EmulatorJS fbneo loader\r\nexport function bootFbneo() { return 42; }\r\n";
    let fbneo_js_canonical =
        b"// EmulatorJS fbneo loader\nexport function bootFbneo() { return 42; }\n";
    let fbneo_wasm_bytes: Vec<u8> = (0..128u8).map(|i| i.wrapping_mul(7)).collect();
    let neogeo_zip_bytes: Vec<u8> =
        b"PK\x03\x04fake-neogeo-bios-archive-payload-0123456789".to_vec();

    let fceumm_js_bytes = b"export const fceumm = true;\n";
    let fceumm_wasm_bytes: Vec<u8> = (0..64u8).collect();
    let disksys_rom_bytes: Vec<u8> = b"FDS-BIOS-DISKSYS-ROM-PAYLOAD-BYTES-1986".to_vec();

    std::fs::write(cores_dir.join("fbneo.js"), fbneo_js_bytes).unwrap();
    std::fs::write(cores_dir.join("fbneo.wasm"), &fbneo_wasm_bytes).unwrap();
    std::fs::write(
        bios_dir.join("arcade").join("neogeo.zip"),
        &neogeo_zip_bytes,
    )
    .unwrap();

    std::fs::write(cores_dir.join("fceumm.js"), fceumm_js_bytes).unwrap();
    std::fs::write(cores_dir.join("fceumm.wasm"), &fceumm_wasm_bytes).unwrap();
    std::fs::write(bios_dir.join("fds").join("disksys.rom"), &disksys_rom_bytes).unwrap();

    let seeded = seed_builtin_cores(&h.pool, h.blob_store.as_ref(), &cores_dir, &bios_dir)
        .await
        .expect("seed builtin cores");
    assert!(seeded.contains(&"fbneo".to_string()));
    assert!(seeded.contains(&"fceumm".to_string()));

    let (fbneo_fp, fbneo_js_sha, fbneo_wasm_sha): (String, String, String) = sqlx::query_as(
        "SELECT artifact_fingerprint, js_sha256, wasm_sha256 FROM core_artifacts WHERE core_name = 'fbneo' AND is_enabled = TRUE",
    )
    .fetch_one(&h.pool)
    .await
    .unwrap();
    let fbneo_fp = fbneo_fp.trim();
    let fbneo_js_sha = fbneo_js_sha.trim();
    let fbneo_wasm_sha = fbneo_wasm_sha.trim();
    let neogeo_sha = sha256_hex(&neogeo_zip_bytes);

    let (fceumm_fp,): (String,) = sqlx::query_as(
        "SELECT artifact_fingerprint FROM core_artifacts WHERE core_name = 'fceumm' AND is_enabled = TRUE",
    )
    .fetch_one(&h.pool)
    .await
    .unwrap();
    let fceumm_fp = fceumm_fp.trim();
    let disksys_sha = sha256_hex(&disksys_rom_bytes);

    let client = build_raw_client();

    // --- /api/cores/{fp}/{sha}/fbneo.wasm: 200, Range 206, ETag 304 ---
    let wasm_url = format!(
        "{}/api/cores/{fbneo_fp}/{fbneo_wasm_sha}/fbneo.wasm",
        h.base_url
    );
    let wasm_200 = client.get(&wasm_url).send().await.unwrap();
    assert_eq!(wasm_200.status(), StatusCode::OK);
    assert_eq!(
        wasm_200.headers().get(header::CONTENT_TYPE).unwrap(),
        "application/wasm"
    );
    assert_eq!(
        wasm_200.headers().get(header::CACHE_CONTROL).unwrap(),
        "public, max-age=31536000, immutable"
    );
    let wasm_etag = format!("\"{fbneo_wasm_sha}\"");
    assert_eq!(
        wasm_200
            .headers()
            .get(header::ETAG)
            .unwrap()
            .to_str()
            .unwrap(),
        wasm_etag
    );
    assert_eq!(
        wasm_200.bytes().await.unwrap().as_ref(),
        fbneo_wasm_bytes.as_slice()
    );

    // Canonicalized LF JS core asset
    let js_url = format!(
        "{}/api/cores/{fbneo_fp}/{fbneo_js_sha}/fbneo.js",
        h.base_url
    );
    let js_200 = client.get(&js_url).send().await.unwrap();
    assert_eq!(js_200.status(), StatusCode::OK);
    assert_eq!(js_200.bytes().await.unwrap().as_ref(), fbneo_js_canonical);

    // Range: bytes=0-15 on wasm -> 206 Partial Content
    let wasm_206 = client
        .get(&wasm_url)
        .header(header::RANGE, "bytes=0-15")
        .send()
        .await
        .unwrap();
    assert_eq!(wasm_206.status(), StatusCode::PARTIAL_CONTENT);
    assert_eq!(
        wasm_206
            .headers()
            .get(header::CONTENT_RANGE)
            .unwrap()
            .to_str()
            .unwrap(),
        format!("bytes 0-15/{}", fbneo_wasm_bytes.len())
    );
    assert_eq!(
        wasm_206.bytes().await.unwrap().as_ref(),
        &fbneo_wasm_bytes[0..16]
    );

    // If-None-Match -> 304 Not Modified
    let wasm_304 = client
        .get(&wasm_url)
        .header(header::IF_NONE_MATCH, &wasm_etag)
        .send()
        .await
        .unwrap();
    assert_eq!(wasm_304.status(), StatusCode::NOT_MODIFIED);
    assert!(wasm_304.bytes().await.unwrap().is_empty());

    // Wrong core filename or non-hex fingerprint -> 404 plain text "not found"
    let bad_core = client
        .get(format!(
            "{}/api/cores/{fbneo_fp}/{fbneo_wasm_sha}/wrong.wasm",
            h.base_url
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(bad_core.status(), StatusCode::NOT_FOUND);
    assert_eq!(bad_core.text().await.unwrap(), "not found");

    // --- /api/bios/{fp}/{sha}/{file}: gated by login or guestPlayEnabled=1, private cache ---
    let bios_zip_url = format!("{}/api/bios/{fbneo_fp}/{neogeo_sha}/neogeo.zip", h.base_url);
    // Default guestPlayEnabled=0 => anonymous request MUST return 401
    let bios_anon = client.get(&bios_zip_url).send().await.unwrap();
    assert_eq!(bios_anon.status(), StatusCode::UNAUTHORIZED);

    // Enable guestPlayEnabled=1 and verify anonymous read returns 200 with private Cache-Control
    sqlx::query("INSERT INTO settings (key, value) VALUES ('guestPlayEnabled', '1') ON CONFLICT (key) DO UPDATE SET value = '1'")
        .execute(&h.pool)
        .await
        .unwrap();
    h.state.invalidate_settings_cache().await;

    let bios_200 = client.get(&bios_zip_url).send().await.unwrap();
    assert_eq!(bios_200.status(), StatusCode::OK);
    assert_eq!(
        bios_200.headers().get(header::CONTENT_TYPE).unwrap(),
        "application/zip"
    );
    assert!(
        bios_200
            .headers()
            .get(header::CACHE_CONTROL)
            .unwrap()
            .to_str()
            .unwrap()
            .starts_with("private,"),
        "BIOS must use private Cache-Control"
    );
    let bios_etag = format!("\"{neogeo_sha}\"");
    assert_eq!(
        bios_200
            .headers()
            .get(header::ETAG)
            .unwrap()
            .to_str()
            .unwrap(),
        bios_etag
    );
    assert_eq!(
        bios_200.bytes().await.unwrap().as_ref(),
        neogeo_zip_bytes.as_slice()
    );

    // Range: bytes=0-15 on BIOS -> 206 Partial Content
    let bios_206 = client
        .get(&bios_zip_url)
        .header(header::RANGE, "bytes=0-15")
        .send()
        .await
        .unwrap();
    assert_eq!(bios_206.status(), StatusCode::PARTIAL_CONTENT);
    assert_eq!(
        bios_206
            .headers()
            .get(header::CONTENT_RANGE)
            .unwrap()
            .to_str()
            .unwrap(),
        format!("bytes 0-15/{}", neogeo_zip_bytes.len())
    );
    assert_eq!(
        bios_206.bytes().await.unwrap().as_ref(),
        &neogeo_zip_bytes[0..16]
    );

    // If-None-Match on BIOS -> 304 Not Modified
    let bios_304 = client
        .get(&bios_zip_url)
        .header(header::IF_NONE_MATCH, &bios_etag)
        .send()
        .await
        .unwrap();
    assert_eq!(bios_304.status(), StatusCode::NOT_MODIFIED);
    assert!(bios_304.bytes().await.unwrap().is_empty());

    // Non-.zip BIOS (`disksys.rom`) serves application/octet-stream
    let bios_rom_url = format!(
        "{}/api/bios/{fceumm_fp}/{disksys_sha}/disksys.rom",
        h.base_url
    );
    let bios_rom_200 = client.get(&bios_rom_url).send().await.unwrap();
    assert_eq!(bios_rom_200.status(), StatusCode::OK);
    assert_eq!(
        bios_rom_200.headers().get(header::CONTENT_TYPE).unwrap(),
        "application/octet-stream"
    );
    assert_eq!(
        bios_rom_200.bytes().await.unwrap().as_ref(),
        disksys_rom_bytes.as_slice()
    );

    h.cleanup().await;
}

// ============================================================================
// 5. Admin Updating User Quota & Role, and Banning User Immediately Evicts Session
// ============================================================================

#[tokio::test]
async fn admin_user_quota_role_management_and_immediate_ban_eviction() {
    let h = TestHarness::spawn_with_config(|_| {}).await;
    let admin_client = build_cookie_client();
    let alice_client = build_cookie_client();

    // Admin logs in
    let admin_login: Value = admin_client
        .post(format!("{}/api/auth/login", h.base_url))
        .json(&json!({ "username": "admin", "password": "admin-init-pw" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let admin_id = admin_login["id"].as_i64().unwrap();

    // Alice registers and primes her session in Moka session_cache via /api/auth/me
    let alice_reg: Value = alice_client
        .post(format!("{}/api/auth/register", h.base_url))
        .json(&json!({ "username": "alice", "password": "alice-pw-123" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let alice_id = alice_reg["id"].as_i64().unwrap();

    // Regular user cannot call admin endpoints (403)
    let forbidden_users = alice_client
        .get(format!("{}/api/admin/users", h.base_url))
        .send()
        .await
        .unwrap();
    assert_eq!(forbidden_users.status(), StatusCode::FORBIDDEN);

    // Admin lists users
    let list_json: Value = admin_client
        .get(format!("{}/api/admin/users", h.base_url))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let users = list_json["users"].as_array().expect("users array");
    assert_eq!(users.len(), 2);
    for u in users {
        let ts = u["createdAt"].as_str().expect("ISO8601 createdAt");
        DateTime::parse_from_rfc3339(ts).expect("valid RFC3339 timestamp");
    }

    // Admin cannot modify own role or delete self
    let self_role = admin_client
        .patch(format!("{}/api/admin/users/{admin_id}", h.base_url))
        .json(&json!({ "role": "user" }))
        .send()
        .await
        .unwrap();
    assert_eq!(self_role.status(), StatusCode::BAD_REQUEST);
    assert_eq!(
        self_role.json::<Value>().await.unwrap(),
        json!({ "error": "不能修改自己的角色", "code": "bad_request" })
    );

    let self_del = admin_client
        .delete(format!("{}/api/admin/users/{admin_id}", h.base_url))
        .send()
        .await
        .unwrap();
    assert_eq!(self_del.status(), StatusCode::BAD_REQUEST);
    assert_eq!(
        self_del.json::<Value>().await.unwrap(),
        json!({ "error": "不能删除自己", "code": "bad_request" })
    );

    // Empty PATCH body -> 400 {"error": "没有可修改的字段"}
    let empty_patch = admin_client
        .patch(format!("{}/api/admin/users/{alice_id}", h.base_url))
        .json(&json!({}))
        .send()
        .await
        .unwrap();
    assert_eq!(empty_patch.status(), StatusCode::BAD_REQUEST);
    assert_eq!(
        empty_patch.json::<Value>().await.unwrap(),
        json!({ "error": "没有可修改的字段", "code": "bad_request" })
    );

    // Prime Alice's Moka session cache entry before admin updates her quota
    let alice_me_before: Value = alice_client
        .get(format!("{}/api/auth/me", h.base_url))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(alice_me_before["user"]["quotaBytes"], Value::Null);

    // Admin sets Alice's per-user quotaBytes to 50 MiB
    let quota_50mb: i64 = 50 * 1024 * 1024;
    let patched_quota: Value = admin_client
        .patch(format!("{}/api/admin/users/{alice_id}", h.base_url))
        .json(&json!({ "quotaBytes": quota_50mb }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(patched_quota["id"], alice_id);
    assert_eq!(patched_quota["quotaBytes"], quota_50mb);
    assert_eq!(patched_quota["role"], "user");

    // Alice's /api/auth/me immediately sees the updated quotaBytes (cached session invalidated!)
    let alice_me_quota: Value = alice_client
        .get(format!("{}/api/auth/me", h.base_url))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(alice_me_quota["user"]["quotaBytes"], quota_50mb);

    // Admin promotes Alice to admin without touching her stored quota_bytes column
    let patched_role: Value = admin_client
        .patch(format!("{}/api/admin/users/{alice_id}", h.base_url))
        .json(&json!({ "role": "admin" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(patched_role["role"], "admin");
    assert_eq!(patched_role["quotaBytes"], quota_50mb);

    // Role change immediately invalidates Alice's existing sessions (CONTRACT §5)
    let alice_me_after_promote: Value = alice_client
        .get(format!("{}/api/auth/me", h.base_url))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(alice_me_after_promote, json!({ "user": null }));

    // Re-login reflects role="admin" and effective quotaBytes=null
    let alice_relogin_admin: Value = alice_client
        .post(format!("{}/api/auth/login", h.base_url))
        .json(&json!({ "username": "alice", "password": "alice-pw-123" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(alice_relogin_admin["role"], "admin");
    assert_eq!(alice_relogin_admin["quotaBytes"], Value::Null);

    // Admin demotes Alice back to user and clears per-user quota override via {"quotaBytes": null}
    let patched_reset: Value = admin_client
        .patch(format!("{}/api/admin/users/{alice_id}", h.base_url))
        .json(&json!({ "role": "user", "quotaBytes": null }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(patched_reset["role"], "user");
    assert_eq!(patched_reset["quotaBytes"], Value::Null);

    // Re-login Alice so her session is active again before the ban test below
    let alice_relogin_user = alice_client
        .post(format!("{}/api/auth/login", h.base_url))
        .json(&json!({ "username": "alice", "password": "alice-pw-123" }))
        .send()
        .await
        .unwrap();
    assert_eq!(alice_relogin_user.status(), StatusCode::OK);

    // Seed an active ROM owned by Alice so we can verify transactional soft-delete cascade
    let (alice_rom_id,): (i64,) = sqlx::query_as(
        r#"
        INSERT INTO roms (
            user_id, title, platform, file_name, file_path, file_size,
            is_public, set_name_normalized, status
        )
        VALUES ($1, 'Contra', 'nes', 'contra.nes', 'legacy/contra.nes', 131072, TRUE, 'contra', 1)
        RETURNING id
        "#,
    )
    .bind(alice_id)
    .fetch_one(&h.pool)
    .await
    .unwrap();

    // Prime Alice's session in Moka session_cache right before ban!
    let primed: Value = alice_client
        .get(format!("{}/api/auth/me", h.base_url))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(primed["user"]["id"], alice_id);

    // Admin bans Alice (`DELETE /api/admin/users/{alice_id}`)
    let del_res = admin_client
        .delete(format!("{}/api/admin/users/{alice_id}", h.base_url))
        .send()
        .await
        .unwrap();
    assert_eq!(del_res.status(), StatusCode::OK);
    assert_eq!(
        del_res.json::<Value>().await.unwrap(),
        json!({ "ok": true })
    );

    // Deleting an already-deleted user returns 404 {"error": "用户不存在", "code": "not_found"}
    let del_again = admin_client
        .delete(format!("{}/api/admin/users/{alice_id}", h.base_url))
        .send()
        .await
        .unwrap();
    assert_eq!(del_again.status(), StatusCode::NOT_FOUND);
    assert_eq!(
        del_again.json::<Value>().await.unwrap(),
        json!({ "error": "用户不存在", "code": "not_found" })
    );

    // Alice's cached session is IMMEDIATELY invalidated!
    let alice_after_ban: Value = alice_client
        .get(format!("{}/api/auth/me", h.base_url))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(alice_after_ban, json!({ "user": null }));

    let alice_pw_after_ban = alice_client
        .post(format!("{}/api/auth/password", h.base_url))
        .json(&json!({
            "currentPassword": "alice-pw-123",
            "newPassword": "another-pw-456"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(alice_pw_after_ban.status(), StatusCode::UNAUTHORIZED);

    // Verify PostgreSQL state: user status = 0, ROM status = 0, 0 remaining sessions
    let (user_status,): (i16,) = sqlx::query_as("SELECT status FROM users WHERE id = $1")
        .bind(alice_id)
        .fetch_one(&h.pool)
        .await
        .unwrap();
    assert_eq!(user_status, 0);

    let (rom_status,): (i16,) = sqlx::query_as("SELECT status FROM roms WHERE id = $1")
        .bind(alice_rom_id)
        .fetch_one(&h.pool)
        .await
        .unwrap();
    assert_eq!(rom_status, 0);

    let (remaining_sessions,): (i64,) =
        sqlx::query_as("SELECT COUNT(*) FROM sessions WHERE user_id = $1")
            .bind(alice_id)
            .fetch_one(&h.pool)
            .await
            .unwrap();
    assert_eq!(remaining_sessions, 0);

    // Banned user cannot log back in
    let banned_login = build_raw_client()
        .post(format!("{}/api/auth/login", h.base_url))
        .json(&json!({ "username": "alice", "password": "alice-pw-123" }))
        .send()
        .await
        .unwrap();
    assert_eq!(banned_login.status(), StatusCode::UNAUTHORIZED);

    h.cleanup().await;
}

// ============================================================================
// 6. Static SPA Fallback, JSON 404 on Unknown /api/*, Admin Stats,
//    PATCH /api/admin/users/{id} (quotaBytes: 0, password reset, status ban/unban),
//    and SessionCache Write-Behind Dirty Session Flush
// ============================================================================

#[tokio::test]
async fn spa_static_fallback_json_api_404_admin_stats_patch_status_password_quota_zero_and_session_flush()
 {
    let h = TestHarness::spawn_with_config(|cfg| {
        std::fs::create_dir_all(cfg.web_dist_dir.join("assets")).unwrap();
        std::fs::write(
            cfg.web_dist_dir.join("index.html"),
            "<!doctype html><html><body><div id=\"app\">Pixel Arcade SPA</div></body></html>",
        )
        .unwrap();
        std::fs::write(
            cfg.web_dist_dir.join("assets").join("main.js"),
            "console.log('pixel-arcade-spa');\n",
        )
        .unwrap();
    })
    .await;

    let raw = build_raw_client();
    let admin_client = build_cookie_client();
    let bob_client = build_cookie_client();

    // 1. /api/health returns 200 {"ok": true}
    let health_res = raw
        .get(format!("{}/api/health", h.base_url))
        .send()
        .await
        .unwrap();
    assert_eq!(health_res.status(), StatusCode::OK);
    assert_eq!(
        health_res.json::<Value>().await.unwrap(),
        json!({ "ok": true })
    );

    // 2. Static asset in WEB_DIST_DIR is served directly
    let asset_res = raw
        .get(format!("{}/assets/main.js", h.base_url))
        .send()
        .await
        .unwrap();
    assert_eq!(asset_res.status(), StatusCode::OK);
    assert_eq!(
        asset_res.text().await.unwrap(),
        "console.log('pixel-arcade-spa');\n"
    );

    // 3. Vue Router SPA paths fall back to 200 index.html (nonexistent /play/1 and unknown /my-roms return 404 + SPA HTML + noindex per fx-og)
    for spa_path in ["/", "/rooms", "/my", "/admin", "/auth"] {
        let res = raw
            .get(format!("{}{spa_path}", h.base_url))
            .send()
            .await
            .unwrap();
        assert_eq!(
            res.status(),
            StatusCode::OK,
            "SPA path {spa_path} must return 200"
        );
        let ct = res
            .headers()
            .get(header::CONTENT_TYPE)
            .unwrap()
            .to_str()
            .unwrap()
            .to_string();
        assert!(
            ct.contains("text/html"),
            "SPA path {spa_path} expected text/html, got {ct}"
        );
        let html = res.text().await.unwrap();
        assert!(html.contains("Pixel Arcade SPA"));
    }
    for missing_path in ["/play/1", "/my-roms"] {
        let missing_res = raw
            .get(format!("{}{missing_path}", h.base_url))
            .send()
            .await
            .unwrap();
        assert_eq!(
            missing_res.status(),
            StatusCode::NOT_FOUND,
            "SPA path {missing_path} must return 404"
        );
        assert!(missing_res.text().await.unwrap().contains("noindex"));
    }

    // 4. Unknown /api/* paths MUST return JSON 404 {"error":"not found"}, NOT index.html or text/plain
    for unknown_api in ["/api", "/api/unknown", "/api/v99/does-not-exist"] {
        let res = raw
            .get(format!("{}{unknown_api}", h.base_url))
            .send()
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::NOT_FOUND);
        let ct = res
            .headers()
            .get(header::CONTENT_TYPE)
            .unwrap()
            .to_str()
            .unwrap();
        assert!(
            ct.contains("application/json"),
            "unknown API {unknown_api} must return JSON 404, got Content-Type {ct}"
        );
        assert_eq!(
            res.json::<Value>().await.unwrap(),
            json!({ "error": "接口不存在", "code": "not_found" })
        );
    }

    // 5. Admin logs in and sets site defaultUserQuotaBytes = 100 MiB
    let admin_login: Value = admin_client
        .post(format!("{}/api/auth/login", h.base_url))
        .json(&json!({ "username": "admin", "password": "admin-init-pw" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let admin_id = admin_login["id"].as_i64().unwrap();

    let set_quota = admin_client
        .patch(format!("{}/api/admin/settings", h.base_url))
        .json(&json!({ "defaultUserQuotaBytes": 104_857_600 }))
        .send()
        .await
        .unwrap();
    assert_eq!(set_quota.status(), StatusCode::OK);

    // 6. Bob registers -> inherits site defaultUserQuotaBytes (104857600)
    let bob_reg: Value = bob_client
        .post(format!("{}/api/auth/register", h.base_url))
        .json(&json!({ "username": "bob_player", "password": "bob-init-pw" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let bob_id = bob_reg["id"].as_i64().unwrap();
    assert_eq!(bob_reg["quotaBytes"], 104_857_600);

    // 7. Write-behind SessionCache last_activity_at batch flush verification
    sqlx::query(
        "UPDATE sessions SET last_activity_at = NOW() - INTERVAL '1 hour' WHERE user_id = $1",
    )
    .bind(bob_id)
    .execute(&h.pool)
    .await
    .unwrap();
    let (before_flush_age_secs,): (f64,) = sqlx::query_as(
        "SELECT EXTRACT(EPOCH FROM (NOW() - last_activity_at))::FLOAT8 FROM sessions WHERE user_id = $1",
    )
    .bind(bob_id)
    .fetch_one(&h.pool)
    .await
    .unwrap();
    assert!(before_flush_age_secs > 1800.0);

    // Hit /api/auth/me (served from Moka session_cache, marking dirty_sessions without synchronous DB write)
    let bob_me1: Value = bob_client
        .get(format!("{}/api/auth/me", h.base_url))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(bob_me1["user"]["quotaBytes"], 104_857_600);

    let flushed = pa_server::auth::flush_dirty_sessions(&h.state)
        .await
        .expect("flush dirty sessions");
    assert!(flushed >= 1, "expected at least 1 dirty session flushed");

    let (after_flush_age_secs,): (f64,) = sqlx::query_as(
        "SELECT EXTRACT(EPOCH FROM (NOW() - last_activity_at))::FLOAT8 FROM sessions WHERE user_id = $1",
    )
    .bind(bob_id)
    .fetch_one(&h.pool)
    .await
    .unwrap();
    assert!(
        after_flush_age_secs < 30.0,
        "expected last_activity_at updated by batch flush, got age {after_flush_age_secs}s"
    );

    // 8. Negative quotaBytes rejected with 400; quotaBytes = 0 (unlimited override) preserved distinctly from null!
    let neg_quota = admin_client
        .patch(format!("{}/api/admin/users/{bob_id}", h.base_url))
        .json(&json!({ "quotaBytes": -10 }))
        .send()
        .await
        .unwrap();
    assert_eq!(neg_quota.status(), StatusCode::BAD_REQUEST);

    let zero_quota: Value = admin_client
        .patch(format!("{}/api/admin/users/{bob_id}", h.base_url))
        .json(&json!({ "quotaBytes": 0 }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(zero_quota["quotaBytes"], 0);

    let bob_me_unlimited: Value = bob_client
        .get(format!("{}/api/auth/me", h.base_url))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        bob_me_unlimited["user"]["quotaBytes"],
        json!(0),
        "per-user quotaBytes=0 (unlimited override) must serialize as 0 even when defaultUserQuotaBytes > 0"
    );

    // 9. GET /api/admin/stats: 403 for regular user, 200 with counts for admin
    let bob_stats = bob_client
        .get(format!("{}/api/admin/stats", h.base_url))
        .send()
        .await
        .unwrap();
    assert_eq!(bob_stats.status(), StatusCode::FORBIDDEN);

    let admin_stats: Value = admin_client
        .get(format!("{}/api/admin/stats", h.base_url))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(admin_stats["userCount"], 2);
    assert_eq!(admin_stats["adminCount"], 1);
    assert_eq!(admin_stats["romCount"], 0);
    assert_eq!(admin_stats["activeRoomCount"], 0);
    assert_eq!(admin_stats["onlineRoomCount"], 0);

    // 10. Admin resets Bob's password via PATCH /api/admin/users/{bob_id} -> evicts Bob's active session
    let reset_pw = admin_client
        .patch(format!("{}/api/admin/users/{bob_id}", h.base_url))
        .json(&json!({ "password": "admin-reset-bob-pw" }))
        .send()
        .await
        .unwrap();
    assert_eq!(reset_pw.status(), StatusCode::OK);

    let bob_after_pw_reset: Value = bob_client
        .get(format!("{}/api/auth/me", h.base_url))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(bob_after_pw_reset, json!({ "user": null }));

    let bob_relogin = bob_client
        .post(format!("{}/api/auth/login", h.base_url))
        .json(&json!({ "username": "bob_player", "password": "admin-reset-bob-pw" }))
        .send()
        .await
        .unwrap();
    assert_eq!(bob_relogin.status(), StatusCode::OK);

    // Prime Bob's new session in Moka cache
    let bob_primed: Value = bob_client
        .get(format!("{}/api/auth/me", h.base_url))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(bob_primed["user"]["id"], bob_id);

    // 11. Admin cannot disable self via PATCH status: 0, can disable Bob (immediate session eviction), and can re-enable Bob (status: 1)
    let self_disable = admin_client
        .patch(format!("{}/api/admin/users/{admin_id}", h.base_url))
        .json(&json!({ "status": 0 }))
        .send()
        .await
        .unwrap();
    assert_eq!(self_disable.status(), StatusCode::BAD_REQUEST);
    assert_eq!(
        self_disable.json::<Value>().await.unwrap(),
        json!({ "error": "不能禁用自己", "code": "bad_request" })
    );

    let disable_bob: Value = admin_client
        .patch(format!("{}/api/admin/users/{bob_id}", h.base_url))
        .json(&json!({ "status": 0 }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(disable_bob["status"], 0);

    let bob_after_disable: Value = bob_client
        .get(format!("{}/api/auth/me", h.base_url))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(bob_after_disable, json!({ "user": null }));

    let reenable_bob: Value = admin_client
        .patch(format!("{}/api/admin/users/{bob_id}", h.base_url))
        .json(&json!({ "status": 1 }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(reenable_bob["status"], 1);

    let bob_login_again = bob_client
        .post(format!("{}/api/auth/login", h.base_url))
        .json(&json!({ "username": "bob_player", "password": "admin-reset-bob-pw" }))
        .send()
        .await
        .unwrap();
    assert_eq!(bob_login_again.status(), StatusCode::OK);

    h.cleanup().await;
}

#[tokio::test]
async fn reserved_usernames_block_impersonation_without_breaking_existing_login() {
    let h = TestHarness::spawn_with_config(|cfg| {
        cfg.rate_limit_auth_per_min = 120;
    })
    .await;
    let client = reqwest::Client::new();

    for name in [
        "admin_official",
        "Admin1",
        "official_staff",
        "system_notice",
        "my-admin-2",
        "support99",
        "root-0",
        "moderator_1",
        "ADMIN",
        "test_official2",
    ] {
        let res = client
            .post(format!("{}/api/auth/register", h.base_url))
            .json(&json!({ "username": name, "password": "SafePassword123!" }))
            .send()
            .await
            .unwrap();
        assert_eq!(
            res.status(),
            StatusCode::BAD_REQUEST,
            "expected reserved impersonation username '{name}' to be rejected"
        );
    }

    // Legitimate words that merely contain reserved substrings remain registerable.
    for name in ["badminton", "systematic", "alice_123"] {
        let res = client
            .post(format!("{}/api/auth/register", h.base_url))
            .json(&json!({ "username": name, "password": "SafePassword123!" }))
            .send()
            .await
            .unwrap();
        assert_eq!(
            res.status(),
            StatusCode::OK,
            "expected normal username '{name}' to be allowed"
        );
    }

    // Pre-existing users with reserved-like names MUST still be able to log in.
    let pw_hash = pa_storage::hash_password("LegacyPass123!".to_string())
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO users (username, password_hash, role, status) VALUES ('Admin1', $1, 'user', 1)",
    )
    .bind(&pw_hash)
    .execute(&h.pool)
    .await
    .unwrap();

    let login_res = client
        .post(format!("{}/api/auth/login", h.base_url))
        .json(&json!({ "username": "Admin1", "password": "LegacyPass123!" }))
        .send()
        .await
        .unwrap();
    assert_eq!(login_res.status(), StatusCode::OK);

    // Default unauthenticated & forbidden responses MUST use Chinese text.
    let unauth = client
        .get(format!("{}/api/admin/stats", h.base_url))
        .send()
        .await
        .unwrap();
    assert_eq!(unauth.status(), StatusCode::UNAUTHORIZED);
    let unauth_json: Value = unauth.json().await.unwrap();
    assert_eq!(unauth_json["code"], "unauthorized");
    assert_eq!(unauth_json["error"], "请先登录");

    let alice_client = reqwest::Client::builder()
        .cookie_store(true)
        .build()
        .unwrap();
    let _ = alice_client
        .post(format!("{}/api/auth/login", h.base_url))
        .json(&json!({ "username": "alice_123", "password": "SafePassword123!" }))
        .send()
        .await
        .unwrap();
    let forbid = alice_client
        .get(format!("{}/api/admin/stats", h.base_url))
        .send()
        .await
        .unwrap();
    assert_eq!(forbid.status(), StatusCode::FORBIDDEN);
    let forbid_json: Value = forbid.json().await.unwrap();
    assert_eq!(forbid_json["code"], "forbidden");
    assert_eq!(forbid_json["error"], "无权访问");

    // StorageError::Conflict / NotFound / ASCII Validation must never leak English or object keys.
    let conflict_err = pa_server::error::AppError::from(pa_storage::StorageError::Conflict(
        "existing S3 CAS blob sha256/ab/abcdef has unexpected size 999 (expected 13)".into(),
    ));
    let (st, _, bytes) = {
        use axum::response::IntoResponse;
        use http_body_util::BodyExt;
        let resp = conflict_err.into_response();
        let st = resp.status();
        let hdrs = resp.headers().clone();
        let b = resp.into_body().collect().await.unwrap().to_bytes();
        (st, hdrs, b)
    };
    assert_eq!(st, StatusCode::CONFLICT);
    let conflict_json: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(conflict_json["code"], "conflict");
    let err_msg = conflict_json["error"].as_str().unwrap();
    assert!(!err_msg.contains("S3"));
    assert!(!err_msg.contains("sha256"));

    h.cleanup().await;
}

#[tokio::test]
async fn bios_and_private_blobs_never_use_public_cdn_redirect() {
    use std::sync::atomic::{AtomicBool, Ordering};

    struct CdnSpyBlobStore {
        inner: Arc<dyn BlobStore>,
        bios_used_public_cdn: AtomicBool,
    }

    #[async_trait::async_trait]
    impl BlobStore for CdnSpyBlobStore {
        fn backend_name(&self) -> &'static str {
            self.inner.backend_name()
        }

        async fn put_cas_stream(
            &self,
            stream: pa_storage::ByteStream,
            max_bytes: u64,
            content_type: Option<&str>,
        ) -> Result<pa_storage::StoredCasBlob, pa_storage::StorageError> {
            self.inner
                .put_cas_stream(stream, max_bytes, content_type)
                .await
        }

        async fn put_keyed_bytes(
            &self,
            key: &str,
            bytes: axum::body::Bytes,
            content_type: Option<&str>,
        ) -> Result<u64, pa_storage::StorageError> {
            self.inner.put_keyed_bytes(key, bytes, content_type).await
        }

        async fn get_keyed_bytes(
            &self,
            key: &str,
        ) -> Result<Option<axum::body::Bytes>, pa_storage::StorageError> {
            self.inner.get_keyed_bytes(key).await
        }

        async fn key_exists(&self, key: &str) -> Result<bool, pa_storage::StorageError> {
            self.inner.key_exists(key).await
        }

        async fn put_cas_bytes(
            &self,
            bytes: axum::body::Bytes,
            expected_sha256: Option<&str>,
            content_type: Option<&str>,
        ) -> Result<pa_storage::StoredCasBlob, pa_storage::StorageError> {
            self.inner
                .put_cas_bytes(bytes, expected_sha256, content_type)
                .await
        }

        async fn open_range(
            &self,
            key: &str,
            range_header: Option<&str>,
        ) -> Result<pa_storage::RangeSlice, pa_storage::StorageError> {
            self.inner.open_range(key, range_header).await
        }

        async fn delete_key(&self, key: &str) -> Result<(), pa_storage::StorageError> {
            self.inner.delete_key(key).await
        }

        fn redirect_download_url(
            &self,
            _key: &str,
            _filename: Option<&str>,
            _attachment: bool,
            allow_public_cdn: bool,
            _response_content_type: Option<&str>,
        ) -> Result<Option<String>, pa_storage::StorageError> {
            if allow_public_cdn {
                self.bios_used_public_cdn.store(true, Ordering::SeqCst);
                return Ok(Some("https://cdn.example.com/leaked-bios".into()));
            }
            Ok(None)
        }
    }

    let h = TestHarness::spawn_with_config(|cfg| {
        cfg.rate_limit_auth_per_min = 120;
    })
    .await;
    let spy = Arc::new(CdnSpyBlobStore {
        inner: h.state.blob_store().clone(),
        bios_used_public_cdn: AtomicBool::new(false),
    });
    let spy_dyn: Arc<dyn BlobStore> = spy.clone();
    let spy_state = AppState::new(h.state.config().clone(), h.pool.clone(), spy_dyn);
    let app = pa_server::build_app(spy_state);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let task = tokio::spawn(async move {
        let _ = axum::serve(
            listener,
            app.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .await;
    });

    // Seed BIOS asset and core artifact pointing to it.
    let bios_bytes = axum::body::Bytes::from_static(b"fake-bios-payload");
    let stored = h
        .state
        .blob_store()
        .put_cas_bytes(bios_bytes, None, Some("application/octet-stream"))
        .await
        .unwrap();
    let asset = pa_storage::ensure_asset_record(
        &h.pool,
        "bios",
        "local",
        &stored.key,
        Some("application/octet-stream"),
        stored.size as i64,
        &stored.sha256,
    )
    .await
    .unwrap();
    let asset_id = asset.id;
    let fp = "a".repeat(64);
    let prov = json!({
        "bios": {
            "members": [{
                "fileName": "test.bios",
                "sha256": stored.sha256,
                "assetId": asset_id
            }]
        }
    });
    sqlx::query(
        "INSERT INTO core_artifacts (core_name, display_version, artifact_fingerprint, js_asset_id, js_sha256, wasm_asset_id, wasm_sha256, provenance_json)
         VALUES ('testcore', '1.0', $1, $2, $3, $2, $4, $5)",
    )
    .bind(&fp)
    .bind(asset_id)
    .bind("b".repeat(64))
    .bind("c".repeat(64))
    .bind(&prov)
    .execute(&h.pool)
    .await
    .unwrap();

    // Enable guest play so unauthenticated request reaches serve_blob_asset.
    sqlx::query(
        "INSERT INTO settings (key, value) VALUES ('guestPlayEnabled', '1')
         ON CONFLICT (key) DO UPDATE SET value = '1'",
    )
    .execute(&h.pool)
    .await
    .unwrap();

    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap();
    let res = client
        .get(format!(
            "http://{addr}/api/bios/{fp}/{}/test.bios",
            stored.sha256
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    assert!(
        !spy.bios_used_public_cdn.load(Ordering::SeqCst),
        "BIOS endpoint MUST NEVER pass allow_public_cdn=true"
    );

    // Defense-in-depth in blob_http: private/no-store cache_control always disables public CDN.
    let priv_resp = pa_server::blob_http::serve_blob_asset(
        spy.as_ref(),
        &http::HeaderMap::new(),
        pa_server::blob_http::ServeBlobOptions {
            key: &stored.key,
            content_type: "application/octet-stream",
            etag_sha256: Some(&stored.sha256),
            cache_control: "private, no-store",
            inline_filename: None,
            attachment: false,
            allow_public_cdn: true,
            nosniff: true,
            extra_headers: vec![],
        },
        false,
    )
    .await
    .unwrap();
    assert_eq!(priv_resp.status(), StatusCode::OK);
    assert!(!spy.bios_used_public_cdn.load(Ordering::SeqCst));

    task.abort();
    h.cleanup().await;
}

#[tokio::test]
async fn error_messages_are_user_friendly_chinese_without_internal_terms() {
    let h = TestHarness::spawn_with_config(|cfg| {
        cfg.rate_limit_auth_per_min = 0;
    })
    .await;
    let base = h.base_url.clone();
    let admin_username = h.state.config().admin_username.clone();
    let admin_password = h.state.config().admin_password.clone();

    let admin_client = reqwest::Client::builder()
        .cookie_store(true)
        .build()
        .unwrap();
    assert_eq!(
        admin_client
            .post(format!("{base}/api/auth/login"))
            .json(&json!({ "username": admin_username, "password": admin_password }))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::OK
    );

    let user_client = reqwest::Client::builder()
        .cookie_store(true)
        .build()
        .unwrap();
    let reg = user_client
        .post(format!("{base}/api/auth/register"))
        .json(&json!({ "username": "err_tester", "password": "UserPassword123!" }))
        .send()
        .await
        .unwrap();
    assert_eq!(reg.status(), StatusCode::OK);
    let user_id = reg.json::<Value>().await.unwrap()["id"].as_i64().unwrap();

    // Seed a game owned by admin so stranger thumbnail upload hits 403
    let (admin_rom_id,): (i64,) = sqlx::query_as(
        "INSERT INTO roms (user_id, title, platform, file_name, file_path, file_size, is_public, set_name_normalized, status)
         VALUES ((SELECT id FROM users WHERE username = 'admin'), 'Admin Game', 'nes', 'ag.nes', 'cas/ag', 16, FALSE, 'ag', 1)
         RETURNING id",
    )
    .fetch_one(&h.pool)
    .await
    .unwrap();

    let anon = reqwest::Client::new();
    let forbidden_terms = [
        "buildId",
        "baseRevision",
        "onConflict",
        "forbidden",
        "unauthorized",
        "not found",
        "sqlx",
        "database",
        "postgres",
        "sha256/",
        "disabled",
        "status ",
        "GiB",
        "MiB",
        "KiB",
    ];
    let assert_clean_error = |label: &str, body: &Value| {
        let msg = body["error"].as_str().unwrap_or("");
        assert!(
            msg.chars().any(|c| ('\u{4e00}'..='\u{9fff}').contains(&c)),
            "{label}: error must be Chinese, got {body}"
        );
        let lower = msg.to_ascii_lowercase();
        for term in forbidden_terms {
            assert!(
                !msg.contains(term) && !lower.contains(&term.to_ascii_lowercase()),
                "{label}: error leaked internal term '{term}': {msg}"
            );
        }
    };

    // 401 unauthorized
    let r = anon
        .post(format!("{base}/api/auth/password"))
        .json(&json!({}))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::UNAUTHORIZED);
    assert_clean_error("unauth password", &r.json::<Value>().await.unwrap());

    let r = anon
        .get(format!("{base}/api/admin/roms"))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::UNAUTHORIZED);
    assert_clean_error("unauth admin roms", &r.json::<Value>().await.unwrap());

    // 403 forbidden
    let r = user_client
        .get(format!("{base}/api/admin/roms"))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::FORBIDDEN);
    assert_clean_error("forbidden admin roms", &r.json::<Value>().await.unwrap());

    let r = user_client
        .post(format!("{base}/api/roms/{admin_rom_id}/thumbnail"))
        .header("Content-Type", "image/png")
        .body(vec![137u8, 80, 78, 71])
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::FORBIDDEN);
    assert_clean_error("forbidden thumbnail", &r.json::<Value>().await.unwrap());

    // 404 not found
    let r = admin_client
        .delete(format!("{base}/api/admin/users/999999"))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::NOT_FOUND);
    assert_clean_error("missing user", &r.json::<Value>().await.unwrap());

    let r = admin_client
        .get(format!("{base}/api/roms/999999"))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::NOT_FOUND);
    assert_clean_error("missing rom", &r.json::<Value>().await.unwrap());

    // 400 bad request (saves, admin filters, admin user patch, settings)
    let r = admin_client
        .get(format!(
            "{base}/api/saves/{admin_rom_id}?buildId=abc&slot=1"
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::BAD_REQUEST);
    assert_clean_error("bad buildId", &r.json::<Value>().await.unwrap());

    let r = admin_client
        .delete(format!(
            "{base}/api/saves/{admin_rom_id}?buildId=1&slot=1&baseRevision=abc"
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::BAD_REQUEST);
    assert_clean_error("bad baseRevision", &r.json::<Value>().await.unwrap());

    let r = admin_client
        .delete(format!("{base}/api/saves/{admin_rom_id}?buildId=1&slot=1"))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::BAD_REQUEST);
    assert_clean_error("missing baseRevision", &r.json::<Value>().await.unwrap());

    let r = admin_client
        .get(format!("{base}/api/admin/users?status=bogus"))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::BAD_REQUEST);
    assert_clean_error("bad user status", &r.json::<Value>().await.unwrap());

    let r = admin_client
        .get(format!("{base}/api/admin/rooms?status=bogus"))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::BAD_REQUEST);
    assert_clean_error("bad room status", &r.json::<Value>().await.unwrap());

    let r = admin_client
        .get(format!("{base}/api/admin/roms?status=bogus"))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::BAD_REQUEST);
    assert_clean_error("bad rom status", &r.json::<Value>().await.unwrap());

    let r = admin_client
        .patch(format!("{base}/api/admin/users/{user_id}"))
        .json(&json!({ "disabled": "yes" }))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::BAD_REQUEST);
    assert_clean_error("bad disabled type", &r.json::<Value>().await.unwrap());

    let r = admin_client
        .patch(format!("{base}/api/admin/users/{user_id}"))
        .json(&json!({ "status": 1, "disabled": true }))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::BAD_REQUEST);
    assert_clean_error(
        "conflicting status/disabled",
        &r.json::<Value>().await.unwrap(),
    );

    let r = admin_client
        .patch(format!("{base}/api/admin/settings"))
        .json(&json!({ "unknownInternalKey": "x" }))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::BAD_REQUEST);
    assert_clean_error("unknown setting", &r.json::<Value>().await.unwrap());

    // Public settings quota note must use GB (not GiB)
    let settings: Value = anon
        .get(format!("{base}/api/settings"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let note = settings["defaultUserQuotaNote"].as_str().unwrap_or("");
    assert!(note.contains("GB") && !note.contains("GiB"), "got {note}");

    // StorageError::NotFound containing object key must be masked by AppError
    let nf_err = pa_server::blob_http::serve_blob_asset(
        h.blob_store.as_ref(),
        &http::HeaderMap::new(),
        pa_server::blob_http::ServeBlobOptions {
            key: "objects/aa/secret_key_should_not_leak",
            content_type: "application/octet-stream",
            etag_sha256: None,
            cache_control: "private, no-store",
            inline_filename: None,
            attachment: false,
            allow_public_cdn: false,
            nosniff: true,
            extra_headers: vec![],
        },
        false,
    )
    .await
    .unwrap_err();
    let resp = axum::response::IntoResponse::into_response(nf_err);
    assert_eq!(resp.status(), StatusCode::NOT_FOUND);
    let bytes = http_body_util::BodyExt::collect(resp.into_body())
        .await
        .unwrap()
        .to_bytes();
    let nf_json: Value = serde_json::from_slice(&bytes).unwrap();
    assert_clean_error("storage not found", &nf_json);
    assert!(!nf_json["error"].as_str().unwrap().contains("secret_key"));

    h.cleanup().await;
}
