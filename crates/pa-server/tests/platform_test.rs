use std::collections::HashMap;
use std::io::Read;
use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use axum::Router;
use axum::routing::get;
use flate2::read::GzDecoder;
use http::{StatusCode, header};
use pa_core::canonical::sha256_hex;
use pa_server::auth::{create_session, flush_dirty_sessions};
use pa_server::config::ServerConfig;
use pa_server::state::{AppState, AuthenticatedUser};
use pa_server::{MaintenanceScheduler, build_app};
use pa_storage::{
    BlobStore, LocalFsBlobStore, connect_pool, ensure_asset_record, ensure_initial_admin,
    run_migrations,
};
use rand::RngCore;
use serde_json::{Value, json};
use sqlx::PgPool;
use tempfile::TempDir;
use tokio::task::JoinHandle;
use url::Url;

struct PlatformHarness {
    admin_url: String,
    db_name: String,
    pool: PgPool,
    blob_store: Arc<dyn BlobStore>,
    state: AppState,
    base_url: String,
    web_dist_dir: std::path::PathBuf,
    _temp_dir: TempDir,
    server_task: JoinHandle<()>,
}

impl PlatformHarness {
    async fn start<F>(configure: F) -> Self
    where
        F: FnOnce(&mut ServerConfig),
    {
        let admin_url = std::env::var("PA_TEST_PG_ADMIN_URL")
            .or_else(|_| std::env::var("TEST_DATABASE_URL"))
            .unwrap_or_else(|_| "postgres://postgres@127.0.0.1:25432/postgres".to_string());

        let mut rnd = [0u8; 6];
        rand::thread_rng().fill_bytes(&mut rnd);
        let db_name = format!("pa_srv_plat_{}", hex::encode(rnd));

        let admin_pool = connect_pool(&admin_url, 2)
            .await
            .expect("connect to PostgreSQL admin DB");
        sqlx::query(&format!("CREATE DATABASE {db_name}"))
            .execute(&admin_pool)
            .await
            .expect("create isolated test DB");
        admin_pool.close().await;

        let mut db_url = Url::parse(&admin_url).expect("parse admin DB URL");
        db_url.set_path(&format!("/{db_name}"));

        let pool = connect_pool(db_url.as_str(), 8)
            .await
            .expect("connect to test DB");
        run_migrations(&pool).await.expect("run migrations");
        ensure_initial_admin(&pool, "admin", "StrongPass!123")
            .await
            .expect("bootstrap initial admin");

        let temp_dir = TempDir::new().expect("create temp dir");
        let asset_root = temp_dir.path().join("library-assets");
        let saves_dir = temp_dir.path().join("saves");
        let web_dist_dir = temp_dir.path().join("dist");
        let assets_dir = web_dist_dir.join("assets");
        std::fs::create_dir_all(&asset_root).unwrap();
        std::fs::create_dir_all(&saves_dir).unwrap();
        std::fs::create_dir_all(&assets_dir).unwrap();
        std::fs::write(
            web_dist_dir.join("index.html"),
            "<!DOCTYPE html><html lang=\"zh-CN\"><head><title>像素游戏厅</title><link rel=\"icon\" type=\"image/svg+xml\" href=\"/favicon.svg\"></head><body><div id=\"app\"></div></body></html>",
        )
        .unwrap();
        std::fs::write(
            web_dist_dir.join("favicon.svg"),
            "<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 32 32\"><rect width=\"32\" height=\"32\" fill=\"#0d1117\"/></svg>",
        )
        .unwrap();
        // Big repetitive JS asset so compression triggers cleanly.
        let big_js = "console.log('pixel-arcade-bundle');\n".repeat(400);
        std::fs::write(assets_dir.join("app-deadbeef.js"), &big_js).unwrap();
        // Minimal PNG (not compressible).
        let png_bytes: &[u8] = &[
            0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a, 0, 0, 0, 13, b'I', b'H', b'D', b'R', 0,
            0, 0, 1, 0, 0, 0, 1, 8, 6, 0, 0, 0, 0x1f, 0x15, 0xc4, 0x89, 0, 0, 0, 10, b'I', b'D',
            b'A', b'T', 0x78, 0x9c, 0x63, 0, 1, 0, 0, 5, 0, 1, 0x0d, 0x0a, 0x2d, 0xb4, 0, 0, 0, 0,
            b'I', b'E', b'N', b'D', 0xae, 0x42, 0x60, 0x82,
        ];
        std::fs::write(assets_dir.join("pixel.png"), png_bytes).unwrap();

        let mut cfg = ServerConfig::from_map(&HashMap::new()).unwrap();
        cfg.host = "127.0.0.1".to_string();
        cfg.port = 0;
        cfg.database_url = db_url.to_string();
        cfg.db_max_connections = 8;
        cfg.asset_root = asset_root.clone();
        cfg.saves_dir = saves_dir.clone();
        cfg.web_dist_dir = web_dist_dir.clone();
        cfg.admin_username = "admin".to_string();
        cfg.admin_password = "StrongPass!123".to_string();
        configure(&mut cfg);

        let blob_store: Arc<dyn BlobStore> =
            Arc::new(LocalFsBlobStore::with_saves_dir(&asset_root, &saves_dir));
        let state = AppState::new(cfg, pool.clone(), blob_store.clone());
        let app = build_app(state.clone());

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind listener");
        let addr = listener.local_addr().unwrap();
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
            web_dist_dir,
            _temp_dir: temp_dir,
            server_task,
        }
    }

    async fn cleanup(self) {
        self.server_task.abort();
        let _ = self.server_task.await;
        self.pool.close().await;
        let admin_pool = connect_pool(&self.admin_url, 2).await.unwrap();
        let _ = sqlx::query(&format!(
            "DROP DATABASE IF EXISTS {} WITH (FORCE)",
            self.db_name
        ))
        .execute(&admin_pool)
        .await;
        admin_pool.close().await;
    }
}

#[tokio::test]
async fn health_ready_security_headers_and_request_id() {
    let h = PlatformHarness::start(|_| {}).await;
    let client = reqwest::Client::new();

    // /api/health returns 200 and includes security headers + x-request-id
    let health = client
        .get(format!("{}/api/health", h.base_url))
        .send()
        .await
        .unwrap();
    assert_eq!(health.status(), StatusCode::OK);
    let headers = health.headers();
    assert_eq!(headers.get("x-content-type-options").unwrap(), "nosniff");
    assert_eq!(headers.get("x-frame-options").unwrap(), "DENY");
    assert_eq!(
        headers.get("referrer-policy").unwrap(),
        "strict-origin-when-cross-origin"
    );
    let csp = headers
        .get("content-security-policy")
        .unwrap()
        .to_str()
        .unwrap();
    assert!(csp.contains("'wasm-unsafe-eval'"), "CSP must allow WASM");
    assert!(
        csp.contains("worker-src 'self' blob:"),
        "CSP must allow blob workers"
    );
    assert!(
        csp.contains("ws:") && csp.contains("wss:"),
        "CSP must allow WS"
    );
    assert!(
        csp.contains("'unsafe-inline'"),
        "CSP must allow inline styles"
    );
    assert!(csp.contains("frame-ancestors 'none'"));
    let req_id = headers.get("x-request-id").unwrap().to_str().unwrap();
    assert_eq!(req_id.len(), 32);
    assert_eq!(health.json::<Value>().await.unwrap(), json!({ "ok": true }));

    // Propagates valid incoming x-request-id
    let echoed = client
        .get(format!("{}/api/health", h.base_url))
        .header("x-request-id", "trace_abc-123")
        .send()
        .await
        .unwrap();
    assert_eq!(
        echoed.headers().get("x-request-id").unwrap(),
        "trace_abc-123"
    );

    // Rejects/replaces invalid incoming x-request-id
    let replaced = client
        .get(format!("{}/api/health", h.base_url))
        .header("x-request-id", "bad id with spaces!")
        .send()
        .await
        .unwrap();
    assert_ne!(
        replaced.headers().get("x-request-id").unwrap(),
        "bad id with spaces!"
    );

    // /api/ready checks DB -> 200 when healthy
    let ready = client
        .get(format!("{}/api/ready", h.base_url))
        .send()
        .await
        .unwrap();
    assert_eq!(ready.status(), StatusCode::OK);
    assert_eq!(
        ready.json::<Value>().await.unwrap(),
        json!({ "ok": true, "database": "ok" })
    );

    // Close DB pool -> /api/health still 200 (liveness only), /api/ready returns 503
    h.pool.close().await;
    let health_after = client
        .get(format!("{}/api/health", h.base_url))
        .send()
        .await
        .unwrap();
    assert_eq!(health_after.status(), StatusCode::OK);

    let ready_down = client
        .get(format!("{}/api/ready", h.base_url))
        .send()
        .await
        .unwrap();
    assert_eq!(ready_down.status(), StatusCode::SERVICE_UNAVAILABLE);
    let body = ready_down.json::<Value>().await.unwrap();
    assert_eq!(body["ok"], false);
    assert_eq!(body["code"], "unavailable");

    h.cleanup().await;
}

#[tokio::test]
async fn origin_validation_blocks_foreign_origin_on_writes_and_ws() {
    let h = PlatformHarness::start(|cfg| {
        cfg.public_origin = Some("https://arcade.example.com".to_string());
        cfg.allowed_origins = vec!["https://mirror.example.com".to_string()];
    })
    .await;
    let client = reqwest::Client::new();

    // Foreign Origin on POST -> 403 bad_origin
    let evil = client
        .post(format!("{}/api/auth/login", h.base_url))
        .header(header::ORIGIN, "https://evil.example")
        .json(&json!({ "username": "admin", "password": "wrong-password" }))
        .send()
        .await
        .unwrap();
    assert_eq!(evil.status(), StatusCode::FORBIDDEN);
    assert_eq!(evil.json::<Value>().await.unwrap()["code"], "bad_origin");

    // Origin: null -> 403 bad_origin
    let null_origin = client
        .post(format!("{}/api/auth/login", h.base_url))
        .header(header::ORIGIN, "null")
        .json(&json!({ "username": "admin", "password": "wrong-password" }))
        .send()
        .await
        .unwrap();
    assert_eq!(null_origin.status(), StatusCode::FORBIDDEN);
    assert_eq!(
        null_origin.json::<Value>().await.unwrap()["code"],
        "bad_origin"
    );

    // PUBLIC_ORIGIN -> allowed (reaches auth handler -> 401 unauthorized)
    let pub_origin = client
        .post(format!("{}/api/auth/login", h.base_url))
        .header(header::ORIGIN, "https://arcade.example.com")
        .json(&json!({ "username": "admin", "password": "wrong-password" }))
        .send()
        .await
        .unwrap();
    assert_eq!(pub_origin.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(
        pub_origin.json::<Value>().await.unwrap()["code"],
        "unauthorized"
    );

    // ALLOWED_ORIGINS -> allowed
    let allowed = client
        .post(format!("{}/api/auth/login", h.base_url))
        .header(header::ORIGIN, "https://mirror.example.com")
        .json(&json!({ "username": "admin", "password": "wrong-password" }))
        .send()
        .await
        .unwrap();
    assert_eq!(allowed.status(), StatusCode::UNAUTHORIZED);

    // Matching Host Origin -> allowed
    let same_host = client
        .post(format!("{}/api/auth/login", h.base_url))
        .header(header::ORIGIN, &h.base_url)
        .json(&json!({ "username": "admin", "password": "wrong-password" }))
        .send()
        .await
        .unwrap();
    assert_eq!(same_host.status(), StatusCode::UNAUTHORIZED);

    // WebSocket upgrade with foreign Origin -> 403 bad_origin
    let ws_evil = client
        .get(format!("{}/api/rooms/ABCD12/ws", h.base_url))
        .header(header::UPGRADE, "websocket")
        .header(header::CONNECTION, "Upgrade")
        .header("sec-websocket-version", "13")
        .header("sec-websocket-key", "dGhlIHNhbXBsZSBub25jZQ==")
        .header(header::ORIGIN, "https://evil.example")
        .send()
        .await
        .unwrap();
    assert_eq!(ws_evil.status(), StatusCode::FORBIDDEN);
    assert_eq!(ws_evil.json::<Value>().await.unwrap()["code"], "bad_origin");

    h.cleanup().await;
}

#[tokio::test]
async fn proxy_headers_and_hops_enforce_right_to_left_rate_limiting() {
    // Default trust_proxy_headers = false: spoofed X-Forwarded-For cannot bypass limit
    let h = PlatformHarness::start(|cfg| {
        cfg.rate_limit_auth_per_min = 2;
    })
    .await;
    let client = reqwest::Client::new();

    for i in 1..=2 {
        let r = client
            .post(format!("{}/api/auth/login", h.base_url))
            .header("x-forwarded-for", format!("203.0.113.{i}"))
            .json(&json!({ "username": "admin", "password": "wrong-password" }))
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), StatusCode::UNAUTHORIZED);
    }
    let blocked = client
        .post(format!("{}/api/auth/login", h.base_url))
        .header("x-forwarded-for", "203.0.113.99")
        .json(&json!({ "username": "admin", "password": "wrong-password" }))
        .send()
        .await
        .unwrap();
    assert_eq!(blocked.status(), StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(
        blocked.json::<Value>().await.unwrap()["code"],
        "rate_limited"
    );
    h.cleanup().await;

    // With trust_proxy_headers = true and hops = 1: varying leftmost spoofed XFF cannot bypass limit
    let h2 = PlatformHarness::start(|cfg| {
        cfg.trust_proxy_headers = true;
        cfg.trusted_proxy_hops = 1;
        cfg.rate_limit_auth_per_min = 2;
    })
    .await;
    for i in 1..=2 {
        let r = client
            .post(format!("{}/api/auth/login", h2.base_url))
            .header("x-forwarded-for", format!("198.51.100.{i}, 203.0.113.50"))
            .json(&json!({ "username": "admin", "password": "wrong-password" }))
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), StatusCode::UNAUTHORIZED);
    }
    let blocked2 = client
        .post(format!("{}/api/auth/login", h2.base_url))
        .header("x-forwarded-for", "198.51.100.250, 203.0.113.50")
        .json(&json!({ "username": "admin", "password": "wrong-password" }))
        .send()
        .await
        .unwrap();
    assert_eq!(blocked2.status(), StatusCode::TOO_MANY_REQUESTS);
    h2.cleanup().await;
}

#[tokio::test]
async fn static_caching_404_missing_assets_index_etag_and_favicon() {
    let h = PlatformHarness::start(|_| {}).await;
    let client = reqwest::Client::new();

    // Hashed asset -> 200 with immutable cache control
    let asset = client
        .get(format!("{}/assets/app-deadbeef.js", h.base_url))
        .send()
        .await
        .unwrap();
    assert_eq!(asset.status(), StatusCode::OK);
    assert_eq!(
        asset.headers().get(header::CACHE_CONTROL).unwrap(),
        "public, max-age=31536000, immutable"
    );

    // Missing /assets/* MUST return 404 (not index.html)
    for missing in [
        "/assets/old-chunk-deadbeef.js",
        "/assets/old-style-deadbeef.css",
        "/favicon.ico",
    ] {
        let r = client
            .get(format!("{}{missing}", h.base_url))
            .send()
            .await
            .unwrap();
        assert_eq!(
            r.status(),
            StatusCode::NOT_FOUND,
            "expected 404 for {missing}"
        );
    }

    // favicon.svg -> 200 image/svg+xml
    let fav = client
        .get(format!("{}/favicon.svg", h.base_url))
        .send()
        .await
        .unwrap();
    assert_eq!(fav.status(), StatusCode::OK);
    assert!(
        fav.headers()
            .get(header::CONTENT_TYPE)
            .unwrap()
            .to_str()
            .unwrap()
            .contains("svg")
    );

    // index.html -> 200, Cache-Control: no-cache, must-revalidate, ETag, and 304 on If-None-Match
    let index = client.get(format!("{}/", h.base_url)).send().await.unwrap();
    assert_eq!(index.status(), StatusCode::OK);
    assert_eq!(
        index.headers().get(header::CACHE_CONTROL).unwrap(),
        "no-cache, must-revalidate"
    );
    let etag = index
        .headers()
        .get(header::ETAG)
        .unwrap()
        .to_str()
        .unwrap()
        .to_string();
    assert!(etag.starts_with('"') && etag.ends_with('"'));

    let reval = client
        .get(format!("{}/", h.base_url))
        .header(header::IF_NONE_MATCH, &etag)
        .send()
        .await
        .unwrap();
    assert_eq!(reval.status(), StatusCode::NOT_MODIFIED);
    assert_eq!(reval.headers().get(header::ETAG).unwrap(), etag.as_str());
    assert_eq!(
        reval.headers().get(header::CACHE_CONTROL).unwrap(),
        "no-cache, must-revalidate"
    );

    // SPA route falls back to index.html with no-cache, must-revalidate and ETag
    let spa = client
        .get(format!("{}/rooms", h.base_url))
        .send()
        .await
        .unwrap();
    assert_eq!(spa.status(), StatusCode::OK);
    assert_eq!(
        spa.headers().get(header::CACHE_CONTROL).unwrap(),
        "no-cache, must-revalidate"
    );
    assert!(spa.headers().contains_key(header::ETAG));
    assert!(h.web_dist_dir.join("index.html").exists());

    h.cleanup().await;
}

#[tokio::test]
async fn compression_supports_gzip_br_wasm_and_preserves_range_and_png() {
    let h = PlatformHarness::start(|cfg| {
        cfg.rate_limit_download_per_min = 3;
    })
    .await;
    let client = reqwest::Client::builder()
        .no_gzip()
        .no_brotli()
        .build()
        .unwrap();

    let expected_js = std::fs::read(h.web_dist_dir.join("assets/app-deadbeef.js")).unwrap();

    // 1. Gzip on JS
    let gz_resp = client
        .get(format!("{}/assets/app-deadbeef.js", h.base_url))
        .header(header::ACCEPT_ENCODING, "gzip")
        .send()
        .await
        .unwrap();
    assert_eq!(gz_resp.status(), StatusCode::OK);
    assert_eq!(
        gz_resp.headers().get(header::CONTENT_ENCODING).unwrap(),
        "gzip"
    );
    assert!(
        gz_resp
            .headers()
            .get(header::VARY)
            .unwrap()
            .to_str()
            .unwrap()
            .to_ascii_lowercase()
            .contains("accept-encoding")
    );
    let gz_bytes = gz_resp.bytes().await.unwrap();
    assert!(gz_bytes.len() < expected_js.len());
    let mut decoded_gz = Vec::new();
    GzDecoder::new(&gz_bytes[..])
        .read_to_end(&mut decoded_gz)
        .unwrap();
    assert_eq!(decoded_gz, expected_js);

    // 2. Brotli on JS
    let br_resp = client
        .get(format!("{}/assets/app-deadbeef.js", h.base_url))
        .header(header::ACCEPT_ENCODING, "br, gzip;q=0.5")
        .send()
        .await
        .unwrap();
    assert_eq!(br_resp.status(), StatusCode::OK);
    assert_eq!(
        br_resp.headers().get(header::CONTENT_ENCODING).unwrap(),
        "br"
    );
    let br_bytes = br_resp.bytes().await.unwrap();
    assert!(br_bytes.len() < expected_js.len());
    let mut decoded_br = Vec::new();
    brotli::Decompressor::new(&br_bytes[..], 4096)
        .read_to_end(&mut decoded_br)
        .unwrap();
    assert_eq!(decoded_br, expected_js);

    // 3. Already-compressed PNG must NOT be compressed
    let png_resp = client
        .get(format!("{}/assets/pixel.png", h.base_url))
        .header(header::ACCEPT_ENCODING, "br, gzip")
        .send()
        .await
        .unwrap();
    assert_eq!(png_resp.status(), StatusCode::OK);
    assert!(png_resp.headers().get(header::CONTENT_ENCODING).is_none());

    // 4. Seed a fake core WASM and verify compression, Range 206 uncompressed, and IP download rate limit
    let wasm_payload = b"\x00asm\x01\x00\x00\x00pixel-arcade-wasm-section-data-".repeat(4000);
    let wasm_sha = sha256_hex(&wasm_payload);
    let fp = "a".repeat(64);
    let stored_wasm = h
        .blob_store
        .put_cas_bytes(
            wasm_payload.clone().into(),
            Some(&wasm_sha),
            Some("application/wasm"),
        )
        .await
        .unwrap();
    let wasm_asset = ensure_asset_record(
        &h.pool,
        "core_wasm",
        "local",
        &stored_wasm.key,
        Some("application/wasm"),
        stored_wasm.size as i64,
        &wasm_sha,
    )
    .await
    .unwrap();
    let js_bytes = b"export default 1;\n".to_vec();
    let js_sha = sha256_hex(&js_bytes);
    let stored_js = h
        .blob_store
        .put_cas_bytes(
            js_bytes.into(),
            Some(&js_sha),
            Some("application/javascript"),
        )
        .await
        .unwrap();
    let js_asset = ensure_asset_record(
        &h.pool,
        "core_js",
        "local",
        &stored_js.key,
        Some("application/javascript"),
        stored_js.size as i64,
        &js_sha,
    )
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO core_artifacts (core_name, display_version, artifact_fingerprint, source_commit, js_asset_id, js_sha256, wasm_asset_id, wasm_sha256)
         VALUES ('testcore', '1.0.0', $1, 'test', $2, $3, $4, $5)",
    )
    .bind(&fp)
    .bind(js_asset.id)
    .bind(&js_sha)
    .bind(wasm_asset.id)
    .bind(&wasm_sha)
    .execute(&h.pool)
    .await
    .unwrap();

    let core_url = format!("{}/api/cores/{fp}/{wasm_sha}/testcore.wasm", h.base_url);

    // Request 1: gzip compressed WASM (streaming path)
    let wasm_gz = client
        .get(&core_url)
        .header(header::ACCEPT_ENCODING, "gzip")
        .send()
        .await
        .unwrap();
    assert_eq!(wasm_gz.status(), StatusCode::OK);
    assert_eq!(
        wasm_gz.headers().get(header::CONTENT_ENCODING).unwrap(),
        "gzip"
    );
    let wasm_gz_bytes = wasm_gz.bytes().await.unwrap();
    assert!(wasm_gz_bytes.len() < wasm_payload.len());
    let mut wasm_decoded = Vec::new();
    GzDecoder::new(&wasm_gz_bytes[..])
        .read_to_end(&mut wasm_decoded)
        .unwrap();
    assert_eq!(wasm_decoded, wasm_payload);

    // Request 2: Range request must NOT compress and must return exact 206 bytes
    let wasm_range = client
        .get(&core_url)
        .header(header::ACCEPT_ENCODING, "gzip, br")
        .header(header::RANGE, "bytes=0-99")
        .send()
        .await
        .unwrap();
    assert_eq!(wasm_range.status(), StatusCode::PARTIAL_CONTENT);
    assert!(wasm_range.headers().get(header::CONTENT_ENCODING).is_none());
    let range_bytes = wasm_range.bytes().await.unwrap();
    assert_eq!(&range_bytes[..], &wasm_payload[0..100]);

    // Request 3: still within download limit (3/min)
    let r3 = client.get(&core_url).send().await.unwrap();
    assert_eq!(r3.status(), StatusCode::OK);

    // Request 4: exceeds anonymous IP download limit -> 429 rate_limited + Retry-After
    let r4 = client.get(&core_url).send().await.unwrap();
    assert_eq!(r4.status(), StatusCode::TOO_MANY_REQUESTS);
    assert!(r4.headers().contains_key(header::RETRY_AFTER));
    assert_eq!(r4.json::<Value>().await.unwrap()["code"], "rate_limited");

    h.cleanup().await;
}

#[tokio::test]
async fn scheduler_graceful_shutdown_and_flush_dirty_sessions_preserve_on_error() {
    let h = PlatformHarness::start(|_| {}).await;

    // Create a session and mark it dirty with an older timestamp
    let admin = AuthenticatedUser {
        id: 1,
        username: "admin".to_string(),
        role: "admin".to_string(),
        quota_bytes: None,
        used_bytes: 0,
    };
    let (_tok, _) = create_session(&h.state, &admin, Some("127.0.0.1"), None)
        .await
        .unwrap();
    let (sid,): (i64,) = sqlx::query_as("SELECT id FROM sessions LIMIT 1")
        .fetch_one(&h.pool)
        .await
        .unwrap();
    sqlx::query("UPDATE sessions SET last_activity_at = NOW() - INTERVAL '1 hour' WHERE id = $1")
        .bind(sid)
        .execute(&h.pool)
        .await
        .unwrap();
    let (before_ts,): (chrono::DateTime<chrono::Utc>,) =
        sqlx::query_as("SELECT last_activity_at FROM sessions WHERE id = $1")
            .bind(sid)
            .fetch_one(&h.pool)
            .await
            .unwrap();

    h.state.inner.dirty_sessions.insert(sid, chrono::Utc::now());

    // Mount a custom periodic job on MaintenanceScheduler and confirm clean shutdown + final flush
    let ticks = Arc::new(AtomicUsize::new(0));
    let ticks_ref = ticks.clone();
    let mut scheduler = MaintenanceScheduler::new(h.state.clone());
    scheduler.spawn_periodic(
        "test_ticker",
        Duration::from_millis(20),
        Duration::ZERO,
        move |_| {
            let t = ticks_ref.clone();
            async move {
                t.fetch_add(1, Ordering::SeqCst);
                Ok(())
            }
        },
    );
    tokio::time::sleep(Duration::from_millis(80)).await;
    scheduler.shutdown().await;
    assert!(ticks.load(Ordering::SeqCst) >= 1);
    assert!(h.state.inner.dirty_sessions.is_empty());

    let (after_ts,): (chrono::DateTime<chrono::Utc>,) =
        sqlx::query_as("SELECT last_activity_at FROM sessions WHERE id = $1")
            .bind(sid)
            .fetch_one(&h.pool)
            .await
            .unwrap();
    assert!(
        after_ts > before_ts,
        "shutdown flush must update last_activity_at"
    );

    // Verify flush_dirty_sessions retains entries when DB is closed (does not lose updates!)
    h.state.inner.dirty_sessions.insert(sid, chrono::Utc::now());
    h.pool.close().await;
    assert!(flush_dirty_sessions(&h.state).await.is_err());
    assert!(
        h.state.inner.dirty_sessions.contains_key(&sid),
        "failed flush must keep dirty session id for retry"
    );

    h.cleanup().await;
}

#[tokio::test]
async fn request_timeout_returns_504_and_exempts_uploads() {
    let h = PlatformHarness::start(|cfg| {
        cfg.request_timeout_secs = 1;
    })
    .await;

    let app = Router::new()
        .route(
            "/api/slow",
            get(|| async {
                tokio::time::sleep(Duration::from_millis(1400)).await;
                "ok"
            }),
        )
        .route(
            "/api/roms/upload",
            axum::routing::post(|| async {
                tokio::time::sleep(Duration::from_millis(1200)).await;
                "upload-finished"
            }),
        )
        .layer(axum::middleware::from_fn_with_state(
            h.state.clone(),
            pa_server::request_timeout_middleware,
        ))
        .with_state(h.state.clone());

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let task = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let client = reqwest::Client::new();
    let timed_out = client
        .get(format!("http://{addr}/api/slow"))
        .send()
        .await
        .unwrap();
    assert_eq!(timed_out.status(), StatusCode::GATEWAY_TIMEOUT);
    assert_eq!(
        timed_out.json::<Value>().await.unwrap()["code"],
        "unavailable"
    );

    let upload_ok = client
        .post(format!("http://{addr}/api/roms/upload"))
        .send()
        .await
        .unwrap();
    assert_eq!(upload_ok.status(), StatusCode::OK);
    assert_eq!(upload_ok.text().await.unwrap(), "upload-finished");

    task.abort();
    let _ = task.await;
    h.cleanup().await;
}
