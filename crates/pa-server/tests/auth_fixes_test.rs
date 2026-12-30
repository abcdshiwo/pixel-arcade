use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use http::{StatusCode, header};
use pa_core::canonical::sha256_hex;
use pa_server::build_app;
use pa_server::config::{CookieSecureMode, DEFAULT_USER_QUOTA_BYTES, ServerConfig};
use pa_server::state::AppState;
use pa_storage::{BlobStore, LocalFsBlobStore, connect_pool, ensure_initial_admin, run_migrations};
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
        let admin_url = std::env::var("PA_TEST_PG_ADMIN_URL")
            .or_else(|_| std::env::var("TEST_DATABASE_URL"))
            .unwrap_or_else(|_| "postgres://postgres@127.0.0.1:25432/postgres".to_string());

        let mut rnd = [0u8; 8];
        rand::thread_rng().fill_bytes(&mut rnd);
        let db_name = format!("pa_srv_fxauth_{}", hex::encode(rnd));

        let admin_pool = connect_pool(&admin_url, 2)
            .await
            .expect("connect to PostgreSQL 17 admin DB");
        sqlx::query(&format!("CREATE DATABASE {db_name}"))
            .execute(&admin_pool)
            .await
            .expect("create isolated fx-auth test database");
        admin_pool.close().await;

        let mut db_url = Url::parse(&admin_url).expect("valid admin postgres URL");
        db_url.set_path(&format!("/{db_name}"));

        let pool = connect_pool(db_url.as_str(), 12)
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
        std::fs::create_dir_all(&web_dist_dir).unwrap();

        let mut config = ServerConfig {
            host: "127.0.0.1".to_string(),
            port: 0,
            database_url: db_url.to_string(),
            db_max_connections: 12,
            cores_dir,
            bios_dir,
            saves_dir: saves_dir.clone(),
            asset_root: asset_root.clone(),
            web_dist_dir,
            admin_username: "admin".to_string(),
            admin_password: "StrongAdminPassword123!".to_string(),
            cookie_secure: CookieSecureMode::Auto,
            trust_proxy_headers: false,
            rate_limit_auth_per_min: 120,
            rate_limit_upload_per_min: 120,
            max_upload_bytes: 64 * 1024 * 1024,
            max_state_bytes: 8 * 1024 * 1024,
            default_user_quota_bytes: DEFAULT_USER_QUOTA_BYTES,
            registration_enabled_default: true,
            experimental_unverified_enabled: false,
            turn: None,
            ..ServerConfig::default()
        };
        ensure_initial_admin(&pool, "admin", &config.admin_password)
            .await
            .expect("bootstrap initial admin");
        configure(&mut config);

        let blob_store: Arc<dyn BlobStore> =
            Arc::new(LocalFsBlobStore::with_saves_dir(&asset_root, &saves_dir));
        let state = AppState::new(config, pool.clone(), blob_store);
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
            state,
            base_url,
            _temp_dir: temp_dir,
            server_task: Some(server_task),
            cleaned: false,
        }
    }

    async fn cleanup(mut self) {
        if let Some(task) = self.server_task.take() {
            task.abort();
            let _ = task.await;
        }
        self.pool.close().await;
        drop_database(&self.admin_url, &self.db_name).await;
        self.cleaned = true;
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
                let rt = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build();
                if let Ok(rt) = rt {
                    rt.block_on(drop_database(&admin_url, &db_name));
                }
            })
            .join();
        }
    }
}

async fn drop_database(admin_url: &str, db_name: &str) {
    let Ok(admin_pool) = connect_pool(admin_url, 2).await else {
        return;
    };
    let _ = sqlx::query(
        "SELECT pg_terminate_backend(pid) FROM pg_stat_activity WHERE datname = $1 AND pid <> pg_backend_pid()",
    )
    .bind(db_name)
    .execute(&admin_pool)
    .await;
    let _ = sqlx::query(&format!("DROP DATABASE IF EXISTS {db_name}"))
        .execute(&admin_pool)
        .await;
    admin_pool.close().await;
}

fn cookie_client() -> reqwest::Client {
    reqwest::Client::builder()
        .cookie_store(true)
        .build()
        .unwrap()
}

fn raw_client() -> reqwest::Client {
    reqwest::Client::builder().build().unwrap()
}

fn extract_session_token_from_set_cookie(resp: &reqwest::Response) -> Option<String> {
    resp.headers()
        .get_all(header::SET_COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .find_map(|hdr| {
            let first = hdr.split(';').next()?.trim();
            first.strip_prefix("session=").map(ToString::to_string)
        })
}

async fn seed_dummy_rom_and_build(pool: &PgPool, owner_user_id: i64, title: &str) -> (i64, i64) {
    let mut rnd = [0u8; 8];
    rand::thread_rng().fill_bytes(&mut rnd);
    let suffix = hex::encode(rnd);
    let sha_js = sha256_hex(format!("js-{suffix}").as_bytes());
    let sha_wasm = sha256_hex(format!("wasm-{suffix}").as_bytes());
    let sha_arch = sha256_hex(format!("arch-{suffix}").as_bytes());
    let sha_manifest = sha256_hex(format!("manifest-{suffix}").as_bytes());
    let core_fp = sha256_hex(format!("corefp-{suffix}").as_bytes());
    let build_fp = sha256_hex(format!("buildfp-{suffix}").as_bytes());

    let (js_id,): (i64,) = sqlx::query_as(
        "INSERT INTO assets (kind, storage_backend, file_path, file_size, sha256) VALUES ('core_js', 'local', $1, 10, $2) RETURNING id",
    )
    .bind(format!("cas/{sha_js}.js"))
    .bind(&sha_js)
    .fetch_one(pool)
    .await
    .unwrap();

    let (wasm_id,): (i64,) = sqlx::query_as(
        "INSERT INTO assets (kind, storage_backend, file_path, file_size, sha256) VALUES ('core_wasm', 'local', $1, 10, $2) RETURNING id",
    )
    .bind(format!("cas/{sha_wasm}.wasm"))
    .bind(&sha_wasm)
    .fetch_one(pool)
    .await
    .unwrap();

    let (arch_id,): (i64,) = sqlx::query_as(
        "INSERT INTO assets (kind, storage_backend, file_path, file_size, sha256) VALUES ('rom_archive', 'local', $1, 1024, $2) RETURNING id",
    )
    .bind(format!("cas/{sha_arch}.zip"))
    .bind(&sha_arch)
    .fetch_one(pool)
    .await
    .unwrap();

    let (core_id,): (i64,) = sqlx::query_as(
        "INSERT INTO core_artifacts (core_name, display_version, js_asset_id, js_sha256, wasm_asset_id, wasm_sha256, artifact_fingerprint, is_enabled) \
         VALUES ('fceumm', '1.0', $1, $2, $3, $4, $5, TRUE) RETURNING id",
    )
    .bind(js_id)
    .bind(&sha_js)
    .bind(wasm_id)
    .bind(&sha_wasm)
    .bind(&core_fp)
    .fetch_one(pool)
    .await
    .unwrap();

    let (rom_id,): (i64,) = sqlx::query_as(
        "INSERT INTO roms (user_id, title, platform, file_name, file_path, file_size, is_public, set_name_normalized, status) \
         VALUES ($1, $2, 'nes', $3, $4, 1024, TRUE, $5, 1) RETURNING id",
    )
    .bind(owner_user_id)
    .bind(title)
    .bind(format!("game_{suffix}.nes"))
    .bind(format!("cas/{sha_arch}.zip"))
    .bind(format!("game_{suffix}"))
    .fetch_one(pool)
    .await
    .unwrap();

    let (build_id,): (i64,) = sqlx::query_as(
        "INSERT INTO rom_builds (rom_id, core_artifact_id, archive_asset_id, archive_sha256, content_manifest_sha256, build_fingerprint, static_status, archive_layout) \
         VALUES ($1, $2, $3, $4, $5, $6, 'complete', 'standalone') RETURNING id",
    )
    .bind(rom_id)
    .bind(core_id)
    .bind(arch_id)
    .bind(&sha_arch)
    .bind(&sha_manifest)
    .bind(&build_fp)
    .fetch_one(pool)
    .await
    .unwrap();

    (rom_id, build_id)
}

#[tokio::test]
async fn register_never_grants_admin_and_enforces_password_and_username_rules() {
    let h = TestHarness::spawn_with_config(|cfg| {
        // Simulate ADMIN_USERNAME changed after initial admin was already created in DB.
        cfg.admin_username = "newroot".to_string();
    })
    .await;

    let client = cookie_client();

    // Registering a username equal to configured ADMIN_USERNAME must still be a regular user.
    let reg_newroot = client
        .post(format!("{}/api/auth/register", h.base_url))
        .json(&json!({ "username": "newroot", "password": "SafePassword123" }))
        .send()
        .await
        .unwrap();
    assert_eq!(reg_newroot.status(), StatusCode::OK);
    let newroot_body: Value = reg_newroot.json().await.unwrap();
    assert_eq!(newroot_body["role"], "user");
    assert_eq!(newroot_body["quotaBytes"], DEFAULT_USER_QUOTA_BYTES);

    let admin_check = client
        .get(format!("{}/api/admin/stats", h.base_url))
        .send()
        .await
        .unwrap();
    assert_eq!(admin_check.status(), StatusCode::FORBIDDEN);

    // Reject reserved impersonation names.
    for reserved in ["System", "MODERATOR", "Official"] {
        let r = raw_client()
            .post(format!("{}/api/auth/register", h.base_url))
            .json(&json!({ "username": reserved, "password": "SafePassword123" }))
            .send()
            .await
            .unwrap();
        assert_eq!(
            r.status(),
            StatusCode::BAD_REQUEST,
            "expected reserved username {reserved} to be rejected"
        );
    }

    // Reject short (< 8 chars) and all-whitespace passwords.
    for bad_pw in ["1234567", "        ", "   \t\n   "] {
        let r = raw_client()
            .post(format!("{}/api/auth/register", h.base_url))
            .json(&json!({ "username": "pw_tester", "password": bad_pw }))
            .send()
            .await
            .unwrap();
        assert_eq!(
            r.status(),
            StatusCode::BAD_REQUEST,
            "expected password {bad_pw:?} to be rejected"
        );
    }

    // Case-insensitive uniqueness while preserving display case on login.
    let c2 = cookie_client();
    let reg_case = c2
        .post(format!("{}/api/auth/register", h.base_url))
        .json(&json!({ "username": "CaseHero", "password": "SafePassword123" }))
        .send()
        .await
        .unwrap();
    assert_eq!(reg_case.status(), StatusCode::OK);
    let case_json: Value = reg_case.json().await.unwrap();
    assert_eq!(case_json["username"], "CaseHero");

    let dup_case = raw_client()
        .post(format!("{}/api/auth/register", h.base_url))
        .json(&json!({ "username": "casehero", "password": "SafePassword123" }))
        .send()
        .await
        .unwrap();
    assert_eq!(dup_case.status(), StatusCode::CONFLICT);

    let login_mixed = cookie_client()
        .post(format!("{}/api/auth/login", h.base_url))
        .json(&json!({ "username": "cAsEhErO", "password": "SafePassword123" }))
        .send()
        .await
        .unwrap();
    assert_eq!(login_mixed.status(), StatusCode::OK);
    assert_eq!(
        login_mixed.json::<Value>().await.unwrap()["username"],
        "CaseHero"
    );

    h.cleanup().await;
}

#[tokio::test]
async fn session_tokens_are_hashed_and_password_change_rotates_and_revokes_others() {
    let h = TestHarness::spawn_with_config(|_| {}).await;

    let dev_a = cookie_client();
    let dev_b = cookie_client();

    let reg = dev_a
        .post(format!("{}/api/auth/register", h.base_url))
        .json(&json!({ "username": "token_user", "password": "OriginalPassword1" }))
        .send()
        .await
        .unwrap();
    assert_eq!(reg.status(), StatusCode::OK);
    let raw_token_a =
        extract_session_token_from_set_cookie(&reg).expect("session cookie on register");
    let user_id = reg.json::<Value>().await.unwrap()["id"].as_i64().unwrap();

    // Verify PostgreSQL stores SHA-256 hash, never the raw cookie value.
    let stored_tokens: Vec<(String,)> =
        sqlx::query_as("SELECT token FROM sessions WHERE user_id = $1")
            .bind(user_id)
            .fetch_all(&h.pool)
            .await
            .unwrap();
    assert_eq!(stored_tokens.len(), 1);
    assert_ne!(stored_tokens[0].0, raw_token_a);
    assert_eq!(stored_tokens[0].0, sha256_hex(raw_token_a.as_bytes()));

    // Second session on device B.
    let login_b = dev_b
        .post(format!("{}/api/auth/login", h.base_url))
        .json(&json!({ "username": "token_user", "password": "OriginalPassword1" }))
        .send()
        .await
        .unwrap();
    assert_eq!(login_b.status(), StatusCode::OK);

    // Same password change is rejected.
    let same_pw = dev_a
        .post(format!("{}/api/auth/password", h.base_url))
        .json(&json!({
            "currentPassword": "OriginalPassword1",
            "newPassword": "OriginalPassword1"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(same_pw.status(), StatusCode::BAD_REQUEST);

    // Valid password change rotates dev_a cookie and revokes dev_b + old dev_a token.
    let change_res = dev_a
        .post(format!("{}/api/auth/password", h.base_url))
        .json(&json!({
            "currentPassword": "OriginalPassword1",
            "newPassword": "UpdatedPassword2"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(change_res.status(), StatusCode::OK);
    let new_token_a =
        extract_session_token_from_set_cookie(&change_res).expect("fresh session cookie");
    assert_ne!(new_token_a, raw_token_a);

    // Old token A rejected.
    let old_a_me: Value = raw_client()
        .get(format!("{}/api/auth/me", h.base_url))
        .header(header::COOKIE, format!("session={raw_token_a}"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(old_a_me, json!({ "user": null }));

    // Device B rejected.
    let b_me: Value = dev_b
        .get(format!("{}/api/auth/me", h.base_url))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(b_me, json!({ "user": null }));

    // Device A (with rotated cookie) stays logged in.
    let a_me: Value = dev_a
        .get(format!("{}/api/auth/me", h.base_url))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(a_me["user"]["id"], user_id);

    h.cleanup().await;
}

#[tokio::test]
async fn migration_0002_resolves_duplicate_case_insensitive_usernames_safely() {
    let admin_url = std::env::var("PA_TEST_PG_ADMIN_URL")
        .or_else(|_| std::env::var("TEST_DATABASE_URL"))
        .unwrap_or_else(|_| "postgres://postgres@127.0.0.1:25432/postgres".to_string());

    let mut rnd = [0u8; 8];
    rand::thread_rng().fill_bytes(&mut rnd);
    let db_name = format!("pa_mig0002_{}", hex::encode(rnd));

    let admin_pool = connect_pool(&admin_url, 2).await.unwrap();
    sqlx::query(&format!("CREATE DATABASE {db_name}"))
        .execute(&admin_pool)
        .await
        .unwrap();
    admin_pool.close().await;

    let mut db_url = Url::parse(&admin_url).unwrap();
    db_url.set_path(&format!("/{db_name}"));
    let pool = connect_pool(db_url.as_str(), 4).await.unwrap();

    // Apply only 0001_init.sql first, seed conflicting usernames and a plaintext session.
    sqlx::raw_sql(include_str!("../../../migrations/0001_init.sql"))
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO users (username, password_hash, role, status) VALUES \
         ('player', 'hash1', 'user', 1), \
         ('Player', 'hash2', 'user', 1), \
         ('PLAYER', 'hash3', 'admin', 1)",
    )
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO sessions (user_id, token, expires_at) \
         VALUES (1, 'plaintext-legacy-token', NOW() + INTERVAL '1 day')",
    )
    .execute(&pool)
    .await
    .unwrap();

    // Now run 0002_auth.sql.
    sqlx::raw_sql(include_str!("../../../migrations/0002_auth.sql"))
        .execute(&pool)
        .await
        .unwrap();

    // Plaintext sessions must be cleared.
    let session_count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM sessions")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(session_count, 0);

    // Admin row keeps exact original username; duplicates renamed uniquely.
    let usernames: Vec<(String, String)> =
        sqlx::query_as("SELECT username, role FROM users ORDER BY id ASC")
            .fetch_all(&pool)
            .await
            .unwrap();
    assert_eq!(usernames.len(), 3);
    assert_eq!(usernames[2], ("PLAYER".to_string(), "admin".to_string()));
    let lowered: std::collections::HashSet<String> = usernames
        .iter()
        .map(|(u, _)| u.to_ascii_lowercase())
        .collect();
    assert_eq!(lowered.len(), 3);

    // Case-insensitive unique index now rejects duplicates.
    let err = sqlx::query(
        "INSERT INTO users (username, password_hash, role, status) VALUES ('player', 'h', 'user', 1)",
    )
    .execute(&pool)
    .await
    .expect_err("unique lower(username) index must reject conflict");
    assert_eq!(
        err.as_database_error().and_then(|e| e.code()).as_deref(),
        Some("23505")
    );

    pool.close().await;
    drop_database(&admin_url, &db_name).await;
}

#[tokio::test]
async fn admin_settings_validation_and_default_quota_note() {
    let h = TestHarness::spawn_with_config(|_| {}).await;
    let admin = cookie_client();

    let login = admin
        .post(format!("{}/api/auth/login", h.base_url))
        .json(&json!({ "username": "admin", "password": "StrongAdminPassword123!" }))
        .send()
        .await
        .unwrap();
    assert_eq!(login.status(), StatusCode::OK);

    // Public settings expose default 2 GiB quota and explanation note.
    let pub_settings: Value = raw_client()
        .get(format!("{}/api/settings", h.base_url))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        pub_settings["defaultUserQuotaBytes"],
        2_i64 * 1024 * 1024 * 1024
    );
    assert!(
        pub_settings["defaultUserQuotaNote"]
            .as_str()
            .is_some_and(|s| s.contains("0")),
        "missing quota explanation note: {pub_settings}"
    );

    // Invalid field checks.
    let cases = vec![
        (json!({ "unknownField": "x" }), "unknownField"),
        (json!({ "siteTitle": "   " }), "siteTitle"),
        (
            json!({ "defaultUserQuotaBytes": -1 }),
            "defaultUserQuotaBytes",
        ),
        (
            json!({ "defaultUserQuotaBytes": 1.5 }),
            "defaultUserQuotaBytes",
        ),
        (
            json!({ "registrationEnabled": "maybe" }),
            "registrationEnabled",
        ),
        (
            json!({ "siteTitle": "Valid", "guestPlayEnabled": 42 }),
            "guestPlayEnabled",
        ),
    ];
    for (payload, expected_field) in cases {
        let res = admin
            .patch(format!("{}/api/admin/settings", h.base_url))
            .json(&payload)
            .send()
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::BAD_REQUEST, "payload: {payload}");
        let body: Value = res.json().await.unwrap();
        assert_eq!(body["code"], "invalid_setting", "payload: {payload}");
        assert_eq!(body["field"], expected_field, "payload: {payload}");
    }

    // Confirm transactional atomicity: "Valid" from the last failing request was NOT saved.
    let after: Value = admin
        .get(format!("{}/api/admin/settings", h.base_url))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(after["siteTitle"], "像素游戏厅");

    h.cleanup().await;
}

#[tokio::test]
async fn admin_users_pagination_disable_closes_rooms_reset_pw_and_last_admin_guard() {
    let h = TestHarness::spawn_with_config(|_| {}).await;
    let admin = cookie_client();
    let alice = cookie_client();
    let bob = cookie_client();

    let admin_login: Value = admin
        .post(format!("{}/api/auth/login", h.base_url))
        .json(&json!({ "username": "admin", "password": "StrongAdminPassword123!" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let admin_id = admin_login["id"].as_i64().unwrap();

    // Register literal-underscore and distractor usernames.
    let alice_id = alice
        .post(format!("{}/api/auth/register", h.base_url))
        .json(&json!({ "username": "user_a", "password": "AlicePassword1" }))
        .send()
        .await
        .unwrap()
        .json::<Value>()
        .await
        .unwrap()["id"]
        .as_i64()
        .unwrap();
    let bob_id = bob
        .post(format!("{}/api/auth/register", h.base_url))
        .json(&json!({ "username": "userxa", "password": "BobPassword123" }))
        .send()
        .await
        .unwrap()
        .json::<Value>()
        .await
        .unwrap()["id"]
        .as_i64()
        .unwrap();

    // Search literal '_' must NOT match 'userxa'.
    let search_underscore: Value = admin
        .get(format!(
            "{}/api/admin/users?q=user_a&status=all",
            h.base_url
        ))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(search_underscore["total"], 1);
    assert_eq!(search_underscore["users"][0]["username"], "user_a");

    // Pagination fields.
    let page1: Value = admin
        .get(format!(
            "{}/api/admin/users?page=1&limit=2&status=all",
            h.base_url
        ))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(page1["total"], 3);
    assert_eq!(page1["page"], 1);
    assert_eq!(page1["limit"], 2);
    assert_eq!(page1["hasMore"], true);
    assert_eq!(page1["users"].as_array().unwrap().len(), 2);

    // Seed an open room hosted by Alice and subscribe to its close channel.
    let (rom_id, build_id) = seed_dummy_rom_and_build(&h.pool, alice_id, "Alice Game").await;
    sqlx::query(
        "INSERT INTO rooms (code, host_user_id, rom_id, rom_build_id, name, is_public, allow_play, status) \
         VALUES ('ALICE1', $1, $2, $3, 'Alice Room', TRUE, TRUE, 1)",
    )
    .bind(alice_id)
    .bind(rom_id)
    .bind(build_id)
    .execute(&h.pool)
    .await
    .unwrap();
    let mut close_rx = h.state.subscribe_room_close("ALICE1");

    // Prime both Alice and Bob in session_cache to verify single-user invalidation leaves Bob cached.
    assert_eq!(
        alice
            .get(format!("{}/api/auth/me", h.base_url))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::OK
    );
    assert_eq!(
        bob.get(format!("{}/api/auth/me", h.base_url))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::OK
    );
    let bob_hash: String =
        sqlx::query_scalar("SELECT token FROM sessions WHERE user_id = $1 LIMIT 1")
            .bind(bob_id)
            .fetch_one(&h.pool)
            .await
            .unwrap();
    assert!(h.state.inner.session_cache.contains_key(&bob_hash));

    // Quota update on Alice must NOT evict Bob from session_cache.
    let quota_patch = admin
        .patch(format!("{}/api/admin/users/{alice_id}", h.base_url))
        .json(&json!({ "quotaBytes": 123_456 }))
        .send()
        .await
        .unwrap();
    assert_eq!(quota_patch.status(), StatusCode::OK);
    assert!(
        h.state.inner.session_cache.contains_key(&bob_hash),
        "single-user quota change must not clear unrelated user's session cache"
    );

    // Disable Alice via `{ disabled: true }` -> revokes session & closes hosted room immediately.
    let disable_res = admin
        .patch(format!("{}/api/admin/users/{alice_id}", h.base_url))
        .json(&json!({ "disabled": true }))
        .send()
        .await
        .unwrap();
    assert_eq!(disable_res.status(), StatusCode::OK);
    let disable_body: Value = disable_res.json().await.unwrap();
    assert_eq!(disable_body["status"], 0);
    assert_eq!(disable_body["disabled"], true);

    assert!(
        tokio::time::timeout(Duration::from_secs(1), close_rx.recv())
            .await
            .is_ok(),
        "disabling host must broadcast room closure"
    );
    let room_closed: Option<chrono::DateTime<chrono::Utc>> =
        sqlx::query_scalar("SELECT closed_at FROM rooms WHERE code = 'ALICE1'")
            .fetch_one(&h.pool)
            .await
            .unwrap();
    assert!(room_closed.is_some());

    // Disabled filter shows Alice only.
    let disabled_list: Value = admin
        .get(format!("{}/api/admin/users?status=disabled", h.base_url))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(disabled_list["total"], 1);
    assert_eq!(disabled_list["users"][0]["id"], alice_id);

    // Re-enable Alice via `{ disabled: false }` and verify she can log back in.
    let unban = admin
        .patch(format!("{}/api/admin/users/{alice_id}", h.base_url))
        .json(&json!({ "disabled": false }))
        .send()
        .await
        .unwrap();
    assert_eq!(unban.status(), StatusCode::OK);
    let alice_relogin = alice
        .post(format!("{}/api/auth/login", h.base_url))
        .json(&json!({ "username": "user_a", "password": "AlicePassword1" }))
        .send()
        .await
        .unwrap();
    assert_eq!(alice_relogin.status(), StatusCode::OK);

    // One-time password reset invalidates Bob's session and returns no-store password.
    let reset_res = admin
        .post(format!(
            "{}/api/admin/users/{bob_id}/reset-password",
            h.base_url
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(reset_res.status(), StatusCode::OK);
    assert_eq!(
        reset_res.headers().get(header::CACHE_CONTROL).unwrap(),
        "no-store"
    );
    let reset_json: Value = reset_res.json().await.unwrap();
    let one_time_pw = reset_json["password"].as_str().unwrap().to_string();
    assert!(one_time_pw.len() >= 8);

    let bob_me: Value = bob
        .get(format!("{}/api/auth/me", h.base_url))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(bob_me, json!({ "user": null }));

    let bob_new_login = bob
        .post(format!("{}/api/auth/login", h.base_url))
        .json(&json!({ "username": "userxa", "password": one_time_pw }))
        .send()
        .await
        .unwrap();
    assert_eq!(bob_new_login.status(), StatusCode::OK);

    // Last admin protection: promote Bob to admin, then Bob can demote admin;
    // once Bob is the sole admin, even another direct attempt cannot demote/disable the last admin.
    let promote_bob = admin
        .patch(format!("{}/api/admin/users/{bob_id}", h.base_url))
        .json(&json!({ "role": "admin" }))
        .send()
        .await
        .unwrap();
    assert_eq!(promote_bob.status(), StatusCode::OK);

    let bob_admin_login = bob
        .post(format!("{}/api/auth/login", h.base_url))
        .json(&json!({ "username": "userxa", "password": one_time_pw }))
        .send()
        .await
        .unwrap();
    assert_eq!(bob_admin_login.status(), StatusCode::OK);

    let demote_first = bob
        .patch(format!("{}/api/admin/users/{admin_id}", h.base_url))
        .json(&json!({ "role": "user" }))
        .send()
        .await
        .unwrap();
    assert_eq!(demote_first.status(), StatusCode::OK);

    // Bob is now the only admin; trying to disable or demote self fails.
    let self_disable = bob
        .patch(format!("{}/api/admin/users/{bob_id}", h.base_url))
        .json(&json!({ "disabled": true }))
        .send()
        .await
        .unwrap();
    assert_eq!(self_disable.status(), StatusCode::BAD_REQUEST);

    // Admin rooms list & force close.
    let (rom2, build2) = seed_dummy_rom_and_build(&h.pool, bob_id, "Bob Room Game").await;
    sqlx::query(
        "INSERT INTO rooms (code, host_user_id, rom_id, rom_build_id, name, is_public, allow_play, status) \
         VALUES ('BOBRM2', $1, $2, $3, 'Bob Live Room', TRUE, TRUE, 1)",
    )
    .bind(bob_id)
    .bind(rom2)
    .bind(build2)
    .execute(&h.pool)
    .await
    .unwrap();
    let mut bob_close_rx = h.state.subscribe_room_close("BOBRM2");

    // Non-admin forbidden.
    assert_eq!(
        alice
            .get(format!("{}/api/admin/rooms", h.base_url))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::FORBIDDEN
    );

    let open_rooms: Value = bob
        .get(format!(
            "{}/api/admin/rooms?status=open&page=1&limit=10",
            h.base_url
        ))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(open_rooms["total"], 1);
    assert_eq!(open_rooms["rooms"][0]["code"], "BOBRM2");

    let force_close = bob
        .delete(format!("{}/api/admin/rooms/bobrm2", h.base_url))
        .send()
        .await
        .unwrap();
    assert_eq!(force_close.status(), StatusCode::OK);
    assert!(
        tokio::time::timeout(Duration::from_secs(1), bob_close_rx.recv())
            .await
            .is_ok(),
        "force close must notify room close channel"
    );

    let open_after: Value = bob
        .get(format!("{}/api/admin/rooms?status=open", h.base_url))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(open_after["total"], 0);

    let all_rooms: Value = bob
        .get(format!("{}/api/admin/rooms?status=all", h.base_url))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(all_rooms["total"], 2);

    h.cleanup().await;
}

#[tokio::test]
async fn unauthenticated_password_change_does_not_burn_auth_rate_limit() {
    let h = TestHarness::spawn_with_config(|cfg| {
        cfg.rate_limit_auth_per_min = 2;
    })
    .await;

    // 5 unauthenticated password changes must return 401 (never 429) and leave IP bucket intact.
    for _ in 0..5 {
        let r = raw_client()
            .post(format!("{}/api/auth/password", h.base_url))
            .json(&json!({ "currentPassword": "a", "newPassword": "NewPassword123" }))
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), StatusCode::UNAUTHORIZED);
    }

    // Login still works immediately.
    let login = cookie_client()
        .post(format!("{}/api/auth/login", h.base_url))
        .json(&json!({ "username": "admin", "password": "StrongAdminPassword123!" }))
        .send()
        .await
        .unwrap();
    assert_eq!(login.status(), StatusCode::OK);

    h.cleanup().await;
}

#[tokio::test]
async fn concurrent_admin_mutual_demote_always_keeps_one_active_admin() {
    let h = TestHarness::spawn_with_config(|_| {}).await;
    let admin1 = cookie_client();
    let admin2 = cookie_client();

    let admin1_id = admin1
        .post(format!("{}/api/auth/login", h.base_url))
        .json(&json!({ "username": "admin", "password": "StrongAdminPassword123!" }))
        .send()
        .await
        .unwrap()
        .json::<Value>()
        .await
        .unwrap()["id"]
        .as_i64()
        .unwrap();

    let admin2_id = admin2
        .post(format!("{}/api/auth/register", h.base_url))
        .json(&json!({ "username": "second_mod", "password": "SecondAdminPassword1" }))
        .send()
        .await
        .unwrap()
        .json::<Value>()
        .await
        .unwrap()["id"]
        .as_i64()
        .unwrap();

    // Promote second_mod to admin and log back in.
    assert_eq!(
        admin1
            .patch(format!("{}/api/admin/users/{admin2_id}", h.base_url))
            .json(&json!({ "role": "admin" }))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::OK
    );
    assert_eq!(
        admin2
            .post(format!("{}/api/auth/login", h.base_url))
            .json(&json!({ "username": "second_mod", "password": "SecondAdminPassword1" }))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::OK
    );

    // Concurrently attempt mutual demotion; FOR UPDATE locking ensures exactly one succeeds.
    let url1 = format!("{}/api/admin/users/{admin2_id}", h.base_url);
    let url2 = format!("{}/api/admin/users/{admin1_id}", h.base_url);
    let (r1, r2) = tokio::join!(
        admin1.patch(url1).json(&json!({ "role": "user" })).send(),
        admin2.patch(url2).json(&json!({ "role": "user" })).send(),
    );
    let s1 = r1.unwrap().status();
    let s2 = r2.unwrap().status();
    assert!(
        (s1 == StatusCode::OK && s2 == StatusCode::BAD_REQUEST)
            || (s1 == StatusCode::BAD_REQUEST && s2 == StatusCode::OK)
            || (s1 == StatusCode::OK && s2 == StatusCode::UNAUTHORIZED)
            || (s1 == StatusCode::UNAUTHORIZED && s2 == StatusCode::OK),
        "expected exactly one demotion to win while keeping last admin, got ({s1}, {s2})"
    );

    let remaining_admins: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM users WHERE role = 'admin' AND status = 1")
            .fetch_one(&h.pool)
            .await
            .unwrap();
    assert_eq!(remaining_admins, 1);

    h.cleanup().await;
}

#[tokio::test]
async fn settings_and_session_cache_singleflight_and_admin_stats_cache() {
    let h = TestHarness::spawn_with_config(|_| {}).await;
    let admin = cookie_client();

    let login = admin
        .post(format!("{}/api/auth/login", h.base_url))
        .json(&json!({ "username": "admin", "password": "StrongAdminPassword123!" }))
        .send()
        .await
        .unwrap();
    assert_eq!(login.status(), StatusCode::OK);
    let raw_token = extract_session_token_from_set_cookie(&login).expect("session cookie");

    // Cold-start settings stampede: 20 concurrent hits must succeed cleanly via try_get_with.
    let mut handles = Vec::new();
    for _ in 0..20 {
        let url = format!("{}/api/settings", h.base_url);
        handles.push(tokio::spawn(async move {
            raw_client().get(url).send().await.unwrap().status()
        }));
    }
    for jh in handles {
        assert_eq!(jh.await.unwrap(), StatusCode::OK);
    }

    // Evict session cache and fire 20 concurrent /api/auth/me calls with the same token.
    h.state.inner.session_cache.invalidate_all();
    h.state.inner.session_cache.run_pending_tasks().await;

    let mut me_handles = Vec::new();
    for _ in 0..20 {
        let url = format!("{}/api/auth/me", h.base_url);
        let tok = raw_token.clone();
        me_handles.push(tokio::spawn(async move {
            raw_client()
                .get(url)
                .header(header::COOKIE, format!("session={tok}"))
                .send()
                .await
                .unwrap()
                .status()
        }));
    }
    for jh in me_handles {
        assert_eq!(jh.await.unwrap(), StatusCode::OK);
    }

    // Admin stats populates cache and returns live onlineRoomCount.
    let stats1: Value = admin
        .get(format!("{}/api/admin/stats", h.base_url))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(stats1["userCount"], 1);
    assert_eq!(stats1["adminCount"], 1);
    assert_eq!(stats1["disabledUserCount"], 0);
    assert_eq!(stats1["onlineRoomCount"], 0);

    h.state
        .room_hub()
        .add_peer(
            "LIVE99",
            pa_netplay::AddPeerOptions {
                host_user_id: 1,
                allow_play: true,
                config_updated_at: None,
                user: Some(pa_netplay::PeerUser {
                    id: 1,
                    username: "admin".to_string(),
                }),
                is_admin: true,
                guest_id: None,
                client_id: Some("tab-live".into()),
                reserve_token: None,
                ice_servers: Vec::new(),
            },
        )
        .expect("add live host peer");
    let stats2: Value = admin
        .get(format!("{}/api/admin/stats", h.base_url))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(stats2["onlineRoomCount"], 1);

    h.cleanup().await;
}

#[tokio::test]
async fn kick_user_everywhere_disconnects_guest_peer_with_4010() {
    let h = TestHarness::spawn_with_config(|_| {}).await;
    let (_host_id, mut _host_ch) = h
        .state
        .room_hub()
        .add_peer(
            "ROOM42",
            pa_netplay::AddPeerOptions {
                host_user_id: 100,
                allow_play: true,
                config_updated_at: None,
                user: Some(pa_netplay::PeerUser {
                    id: 100,
                    username: "host_u".to_string(),
                }),
                is_admin: false,
                guest_id: None,
                client_id: Some("h1".into()),
                reserve_token: None,
                ice_servers: Vec::new(),
            },
        )
        .expect("add host peer");
    let (_guest_id, mut guest_ch) = h
        .state
        .room_hub()
        .add_peer(
            "ROOM42",
            pa_netplay::AddPeerOptions {
                host_user_id: 100,
                allow_play: true,
                config_updated_at: None,
                user: Some(pa_netplay::PeerUser {
                    id: 200,
                    username: "banned_guest".to_string(),
                }),
                is_admin: false,
                guest_id: None,
                client_id: Some("g1".into()),
                reserve_token: None,
                ice_servers: Vec::new(),
            },
        )
        .expect("add guest peer");

    h.state.kick_user_everywhere(200, true, &[]);

    let close = guest_ch
        .close_rx
        .try_recv()
        .expect("guest peer must receive CloseNotice");
    assert_eq!(close.code, pa_netplay::close_code::ACCOUNT_DISABLED);
    assert_eq!(h.state.room_hub().get_online_peer_count("ROOM42"), 1);

    h.cleanup().await;
}
