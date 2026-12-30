use std::{
    collections::HashMap,
    path::Path,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
};

use axum::{
    Router,
    body::Body,
    extract::{Path as AxumPath, RawQuery, State},
    http::{HeaderMap, Method, StatusCode, header},
    response::Response,
    routing::any,
};
use bytes::Bytes;
use futures_util::{StreamExt, TryStreamExt, stream};
use pa_core::canonical::sha256_hex;
use pa_storage::{
    BlobStore, ByteStream, LocalFsBlobStore, S3BlobStore, S3Config, StorageError, UNSIGNED_PAYLOAD,
    VerifyOutcome, aws_uri_encode, connect_pool, count_asset_references, derive_sigv4_signing_key,
    ensure_asset_record, ensure_initial_admin, hash_password, hash_password_bcrypt_cost,
    hmac_sha256, parse_http_range, run_migrations, seed_builtin_cores, verify_password,
};
use rand::RngCore;
use sqlx::PgPool;
use tempfile::TempDir;
use url::Url;

// ============================================================================
// Helper: Isolated PostgreSQL 17 Test Database (`CREATE DATABASE` + `DROP WITH (FORCE)`)
// ============================================================================

struct IsolatedTestDb {
    admin_url: String,
    db_name: String,
    pool: PgPool,
    cleaned_up: bool,
}

impl IsolatedTestDb {
    async fn create() -> Self {
        let admin_url = std::env::var("TEST_DATABASE_URL")
            .unwrap_or_else(|_| "postgres://postgres@127.0.0.1:25432/postgres".to_string());

        let mut rnd = [0u8; 8];
        rand::thread_rng().fill_bytes(&mut rnd);
        let db_name = format!("pa_test_storage_{}", hex::encode(rnd));

        let admin_pool = connect_pool(&admin_url, 2)
            .await
            .expect("connect to PostgreSQL 17 admin DB");
        sqlx::query(&format!("CREATE DATABASE {db_name}"))
            .execute(&admin_pool)
            .await
            .expect("create isolated test database");
        admin_pool.close().await;

        let mut db_url = Url::parse(&admin_url).expect("valid admin postgres URL");
        db_url.set_path(&format!("/{db_name}"));

        let pool = connect_pool(db_url.as_str(), 6)
            .await
            .expect("connect to isolated test database");

        Self {
            admin_url,
            db_name,
            pool,
            cleaned_up: false,
        }
    }

    async fn cleanup(mut self) {
        self.cleaned_up = true;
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

impl Drop for IsolatedTestDb {
    fn drop(&mut self) {
        if self.cleaned_up {
            return;
        }
        let admin_url = self.admin_url.clone();
        let db_name = self.db_name.clone();
        let pool = self.pool.clone();
        let _ = std::thread::spawn(move || {
            if let Ok(rt) = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            {
                rt.block_on(async move {
                    pool.close().await;
                    if let Ok(admin_pool) = connect_pool(&admin_url, 1).await {
                        let _ =
                            sqlx::query(&format!("DROP DATABASE IF EXISTS {db_name} WITH (FORCE)"))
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

async fn collect_stream_bytes(stream: ByteStream) -> Vec<u8> {
    let chunks: Vec<Bytes> = stream.try_collect().await.expect("collect stream chunks");
    let total: usize = chunks.iter().map(Bytes::len).sum();
    let mut out = Vec::with_capacity(total);
    for c in chunks {
        out.extend_from_slice(&c);
    }
    out
}

// ============================================================================
// 1. Password Crypto Tests (Argon2id + Legacy Bcrypt Rehash Detection)
// ============================================================================

#[tokio::test]
async fn argon2id_and_legacy_bcrypt_dual_stack_verification() {
    let argon_hash = hash_password("pixel-arcade-2026!".to_string())
        .await
        .expect("argon2id hash");
    assert!(
        argon_hash.starts_with("$argon2id$"),
        "expected $argon2id$ PHC prefix, got {argon_hash}"
    );

    let ok_argon = verify_password("pixel-arcade-2026!".to_string(), argon_hash.clone())
        .await
        .expect("verify argon2id");
    assert_eq!(
        ok_argon,
        VerifyOutcome {
            valid: true,
            needs_rehash: false,
        }
    );

    let bad_argon = verify_password("wrong-password".to_string(), argon_hash)
        .await
        .expect("verify wrong argon2id");
    assert_eq!(
        bad_argon,
        VerifyOutcome {
            valid: false,
            needs_rehash: false,
        }
    );

    // Legacy $2b$ Bcrypt hash -> valid login must signal needs_rehash = true
    let bcrypt_2b = hash_password_bcrypt_cost("legacy-player-pass".to_string(), 4)
        .await
        .expect("bcrypt cost 4 hash");
    assert!(bcrypt_2b.starts_with("$2b$04$"));

    let ok_bcrypt = verify_password("legacy-player-pass".to_string(), bcrypt_2b.clone())
        .await
        .expect("verify bcrypt $2b$");
    assert_eq!(
        ok_bcrypt,
        VerifyOutcome {
            valid: true,
            needs_rehash: true,
        }
    );

    let bad_bcrypt = verify_password("incorrect".to_string(), bcrypt_2b.clone())
        .await
        .expect("verify wrong bcrypt");
    assert_eq!(
        bad_bcrypt,
        VerifyOutcome {
            valid: false,
            needs_rehash: false,
        }
    );

    // Legacy $2a$ and $2y$ prefixes (common in Node.js bcryptjs / PHP migrations)
    let bcrypt_2a = bcrypt_2b.replacen("$2b$", "$2a$", 1);
    let ok_2a = verify_password("legacy-player-pass".to_string(), bcrypt_2a)
        .await
        .expect("verify bcrypt $2a$");
    assert_eq!(
        ok_2a,
        VerifyOutcome {
            valid: true,
            needs_rehash: true,
        }
    );

    let bcrypt_2y = bcrypt_2b.replacen("$2b$", "$2y$", 1);
    let ok_2y = verify_password("legacy-player-pass".to_string(), bcrypt_2y.clone())
        .await
        .expect("verify bcrypt $2y$");
    assert_eq!(
        ok_2y,
        VerifyOutcome {
            valid: true,
            needs_rehash: true,
        }
    );
    let bad_2y = verify_password("wrong-pass".to_string(), bcrypt_2y)
        .await
        .expect("verify wrong bcrypt $2y$");
    assert_eq!(
        bad_2y,
        VerifyOutcome {
            valid: false,
            needs_rehash: false,
        }
    );

    // Unrecognized hash format returns valid: false without panicking
    let unknown = verify_password("secret".to_string(), "md5$deadbeef".to_string())
        .await
        .expect("verify unknown scheme");
    assert_eq!(
        unknown,
        VerifyOutcome {
            valid: false,
            needs_rehash: false,
        }
    );
}

// ============================================================================
// 2. LocalFsBlobStore Streaming CAS, Immediate Abort, Dedup & HTTP Range Tests
// ============================================================================

#[tokio::test]
async fn local_fs_blob_store_streaming_abort_dedup_and_ranges() {
    let temp = TempDir::new().expect("tempdir");
    let asset_root = temp.path().join("library-assets");
    let saves_root = temp.path().join("saves");
    let store = LocalFsBlobStore::with_saves_dir(&asset_root, &saves_root);

    assert_eq!(store.backend_name(), "local");

    // 1. Multi-chunk streaming CAS upload (> 128 KiB across chunks)
    let payload: Vec<u8> = (0..150_000).map(|i| (i % 251) as u8).collect();
    let expected_sha = sha256_hex(&payload);
    let chunks: Vec<Result<Bytes, std::io::Error>> = payload
        .chunks(25_000)
        .map(|c| Ok(Bytes::copy_from_slice(c)))
        .collect();
    let stream: ByteStream = Box::pin(stream::iter(chunks));

    let stored = store
        .put_cas_stream(stream, 200_000, Some("application/octet-stream"))
        .await
        .expect("put_cas_stream succeeds");

    assert_eq!(stored.sha256, expected_sha);
    assert_eq!(stored.size, 150_000);
    assert_eq!(stored.storage_backend, "local");
    assert_eq!(
        stored.key,
        format!("sha256/{}/{}", &expected_sha[..2], expected_sha)
    );
    assert!(store.key_exists(&stored.key).await.unwrap());
    assert_eq!(
        store
            .redirect_download_url(
                &stored.key,
                Some("rom.zip"),
                true,
                false,
                Some("application/octet-stream")
            )
            .unwrap(),
        None
    );

    // Verify no leftover temp files in .tmp
    let tmp_dir = asset_root.join(".tmp");
    let leftover_count = std::fs::read_dir(&tmp_dir).unwrap().count();
    assert_eq!(leftover_count, 0, "expected 0 leftover temp files");

    // 2. Deduplication via put_cas_stream and put_cas_bytes
    let dup_payload = Bytes::from(payload.clone());
    let dup_stream: ByteStream = Box::pin(stream::once(async move { Ok(dup_payload) }));
    let stored_dup = store
        .put_cas_stream(dup_stream, 200_000, None)
        .await
        .expect("dedup stream upload");
    assert_eq!(stored_dup, stored);
    assert_eq!(std::fs::read_dir(&tmp_dir).unwrap().count(), 0);

    let stored_bytes = store
        .put_cas_bytes(Bytes::from(payload.clone()), Some(&expected_sha), None)
        .await
        .expect("dedup bytes upload");
    assert_eq!(stored_bytes, stored);

    // Hash mismatch rejected
    let bad_sha = "0".repeat(64);
    let mismatch = store
        .put_cas_bytes(Bytes::from_static(b"hello"), Some(&bad_sha), None)
        .await;
    assert!(matches!(mismatch, Err(StorageError::HashMismatch { .. })));

    // 3. Immediate stream abort & temp file cleanup when max_bytes is exceeded
    let polled_chunks = Arc::new(AtomicUsize::new(0));
    let polled_clone = Arc::clone(&polled_chunks);
    let oversized_stream: ByteStream = Box::pin(stream::iter(0..10usize).map(move |_| {
        polled_clone.fetch_add(1, Ordering::SeqCst);
        Ok(Bytes::from(vec![0xAB; 32 * 1024]))
    }));

    let abort_err = store
        .put_cas_stream(oversized_stream, 70 * 1024, None)
        .await
        .expect_err("must reject stream exceeding 70 KiB");
    assert!(matches!(
        abort_err,
        StorageError::PayloadTooLarge { max_bytes: 71_680 }
    ));
    // 3 chunks * 32 KiB = 96 KiB > 70 KiB -> must stop immediately on chunk 3 and never poll chunks 4..10!
    assert_eq!(
        polled_chunks.load(Ordering::SeqCst),
        3,
        "stream must abort immediately as soon as max_bytes is exceeded"
    );
    assert_eq!(
        std::fs::read_dir(&tmp_dir).unwrap().count(),
        0,
        "temp file must be deleted immediately on PayloadTooLarge"
    );

    // Also test abort AFTER >64 KiB has flushed past BufWriter into tokio::fs::File on Windows
    let flushed_polled = Arc::new(AtomicUsize::new(0));
    let flushed_polled_clone = Arc::clone(&flushed_polled);
    let flushed_oversized_stream: ByteStream = Box::pin(stream::iter(0..10usize).map(move |_| {
        flushed_polled_clone.fetch_add(1, Ordering::SeqCst);
        Ok(Bytes::from(vec![0xCD; 32 * 1024]))
    }));
    let flushed_abort_err = store
        .put_cas_stream(flushed_oversized_stream, 100 * 1024, None)
        .await
        .expect_err("must reject stream exceeding 100 KiB after >64 KiB flush");
    assert!(matches!(
        flushed_abort_err,
        StorageError::PayloadTooLarge { max_bytes: 102_400 }
    ));
    assert_eq!(flushed_polled.load(Ordering::SeqCst), 4);
    assert_eq!(
        std::fs::read_dir(&tmp_dir).unwrap().count(),
        0,
        "flushed temp file handle must close and unlink deterministically with 0 leftovers"
    );

    // 4. HTTP Range slices: 200 full, 206 bytes=10-19, 206 suffix bytes=-5, 416 out-of-range
    let full_slice = store.open_range(&stored.key, None).await.expect("200 full");
    assert!(!full_slice.is_partial);
    assert_eq!(full_slice.total_size, 150_000);
    assert_eq!(full_slice.start, 0);
    assert_eq!(full_slice.end_inclusive, 149_999);
    assert_eq!(full_slice.content_length, 150_000);
    assert_eq!(collect_stream_bytes(full_slice.stream).await, payload);

    let mid_slice = store
        .open_range(&stored.key, Some("bytes=10-19"))
        .await
        .expect("206 bytes=10-19");
    assert!(mid_slice.is_partial);
    assert_eq!(mid_slice.total_size, 150_000);
    assert_eq!(mid_slice.start, 10);
    assert_eq!(mid_slice.end_inclusive, 19);
    assert_eq!(mid_slice.content_length, 10);
    assert_eq!(
        collect_stream_bytes(mid_slice.stream).await,
        &payload[10..=19]
    );

    let suffix_slice = store
        .open_range(&stored.key, Some("bytes=-5"))
        .await
        .expect("206 suffix bytes=-5");
    assert!(suffix_slice.is_partial);
    assert_eq!(suffix_slice.start, 149_995);
    assert_eq!(suffix_slice.end_inclusive, 149_999);
    assert_eq!(suffix_slice.content_length, 5);
    assert_eq!(
        collect_stream_bytes(suffix_slice.stream).await,
        &payload[149_995..]
    );

    let err_416 = match store
        .open_range(&stored.key, Some("bytes=150000-150010"))
        .await
    {
        Err(e) => e,
        Ok(_) => panic!("expected 416 out-of-range error"),
    };
    assert!(matches!(
        err_416,
        StorageError::RangeNotSatisfiable {
            total_size: 150_000
        }
    ));

    // 5. Keyed saves routing & path traversal protection
    let save_key = "saves/42/abcdef0123/slot_0.state";
    let save_len = store
        .put_keyed_bytes(
            save_key,
            Bytes::from_static(b"SRAM_STATE_DATA"),
            Some("application/octet-stream"),
        )
        .await
        .expect("put_keyed_bytes");
    assert_eq!(save_len, 15);
    assert!(saves_root.join("42/abcdef0123/slot_0.state").is_file());
    assert_eq!(
        store.get_keyed_bytes(save_key).await.unwrap(),
        Some(Bytes::from_static(b"SRAM_STATE_DATA"))
    );
    store.delete_key(save_key).await.expect("delete save key");
    store
        .delete_key(save_key)
        .await
        .expect("idempotent second delete");
    assert!(!store.key_exists(save_key).await.unwrap());

    for bad_key in [
        "../escape",
        "saves/../../escape",
        "saves\\42\\slot0",
        "/leading/slash",
        "trailing/slash/",
        "C:/windows/win.ini",
    ] {
        assert!(
            matches!(
                store.get_keyed_bytes(bad_key).await,
                Err(StorageError::Validation(_))
            ),
            "expected Validation error for unsafe key: {bad_key}"
        );
    }
}

// ============================================================================
// 3. Embedded Axum Mock S3 Server with Cryptographic AWS SigV4 Verification
// ============================================================================

#[derive(Default)]
struct MockS3State {
    access_key: String,
    secret_key: String,
    region: String,
    objects: Mutex<HashMap<String, Bytes>>,
    head_calls: AtomicUsize,
    put_calls: AtomicUsize,
    get_calls: AtomicUsize,
    delete_calls: AtomicUsize,
    presigned_get_calls: AtomicUsize,
}

fn verify_header_sigv4(
    state: &MockS3State,
    method: &Method,
    canonical_uri: &str,
    headers: &HeaderMap,
    actual_body_sha256: Option<&str>,
) -> Result<(), String> {
    let auth = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .ok_or_else(|| "missing Authorization header".to_string())?;
    let rest = auth
        .strip_prefix("AWS4-HMAC-SHA256 ")
        .ok_or_else(|| "not AWS4-HMAC-SHA256".to_string())?;

    let mut cred = None;
    let mut signed_headers_str = None;
    let mut provided_sig = None;
    for part in rest.split(',') {
        let part = part.trim();
        if let Some(v) = part.strip_prefix("Credential=") {
            cred = Some(v);
        } else if let Some(v) = part.strip_prefix("SignedHeaders=") {
            signed_headers_str = Some(v);
        } else if let Some(v) = part.strip_prefix("Signature=") {
            provided_sig = Some(v);
        }
    }
    let cred = cred.ok_or("missing Credential")?;
    let signed_headers_str = signed_headers_str.ok_or("missing SignedHeaders")?;
    let provided_sig = provided_sig.ok_or("missing Signature")?;

    let amz_date = headers
        .get("x-amz-date")
        .and_then(|v| v.to_str().ok())
        .ok_or("missing x-amz-date")?;
    let date_stamp = &amz_date[..8];
    let expected_scope = format!("{date_stamp}/{}/s3/aws4_request", state.region);
    let expected_cred = format!("{}/{expected_scope}", state.access_key);
    if cred != expected_cred {
        return Err(format!(
            "credential mismatch: got {cred}, expected {expected_cred}"
        ));
    }

    let payload_sha = headers
        .get("x-amz-content-sha256")
        .and_then(|v| v.to_str().ok())
        .ok_or("missing x-amz-content-sha256")?;
    if let Some(actual_sha) = actual_body_sha256
        && payload_sha != actual_sha
    {
        return Err(format!(
            "x-amz-content-sha256 mismatch: header {payload_sha} != body {actual_sha}"
        ));
    }

    let mut canonical_headers = String::new();
    for h_name in signed_headers_str.split(';') {
        let val = headers
            .get(h_name)
            .and_then(|v| v.to_str().ok())
            .ok_or_else(|| format!("missing signed header {h_name}"))?;
        canonical_headers.push_str(h_name);
        canonical_headers.push(':');
        canonical_headers.push_str(val.trim());
        canonical_headers.push('\n');
    }

    let canonical_request = format!(
        "{}\n{}\n\n{}\n{}\n{}",
        method.as_str(),
        canonical_uri,
        canonical_headers,
        signed_headers_str,
        payload_sha
    );
    let string_to_sign = format!(
        "AWS4-HMAC-SHA256\n{}\n{}\n{}",
        amz_date,
        expected_scope,
        sha256_hex(canonical_request.as_bytes())
    );
    let signing_key = derive_sigv4_signing_key(&state.secret_key, date_stamp, &state.region, "s3")
        .map_err(|e| e.to_string())?;
    let expected_sig = hex::encode(
        hmac_sha256(&signing_key, string_to_sign.as_bytes()).map_err(|e| e.to_string())?,
    );

    if provided_sig != expected_sig {
        return Err(format!(
            "signature mismatch: got {provided_sig}, expected {expected_sig}"
        ));
    }
    Ok(())
}

fn verify_presigned_get_sigv4(
    state: &MockS3State,
    canonical_uri: &str,
    raw_query: &str,
    headers: &HeaderMap,
) -> Result<Option<String>, String> {
    let parsed =
        Url::parse(&format!("http://localhost/?{raw_query}")).map_err(|e| e.to_string())?;
    let mut params: Vec<(String, String)> = Vec::new();
    let mut provided_sig = None;
    let mut amz_date = None;
    let mut credential = None;
    let mut disposition = None;

    for (k, v) in parsed.query_pairs() {
        if k == "X-Amz-Signature" {
            provided_sig = Some(v.into_owned());
            continue;
        }
        if k == "X-Amz-Date" {
            amz_date = Some(v.clone().into_owned());
        } else if k == "X-Amz-Credential" {
            credential = Some(v.clone().into_owned());
        } else if k == "response-content-disposition" {
            disposition = Some(v.clone().into_owned());
        }
        params.push((aws_uri_encode(&k, true), aws_uri_encode(&v, true)));
    }

    let provided_sig = provided_sig.ok_or("missing X-Amz-Signature")?;
    let amz_date = amz_date.ok_or("missing X-Amz-Date")?;
    let credential = credential.ok_or("missing X-Amz-Credential")?;
    let date_stamp = &amz_date[..8];
    let scope = format!("{date_stamp}/{}/s3/aws4_request", state.region);
    if credential != format!("{}/{scope}", state.access_key) {
        return Err("presigned credential mismatch".into());
    }

    params.sort();
    let canonical_query = params
        .iter()
        .map(|(k, v)| format!("{k}={v}"))
        .collect::<Vec<_>>()
        .join("&");

    let host = headers
        .get(header::HOST)
        .and_then(|v| v.to_str().ok())
        .ok_or("missing Host header")?;
    let canonical_request = format!(
        "GET\n{}\n{}\nhost:{}\n\nhost\n{}",
        canonical_uri, canonical_query, host, UNSIGNED_PAYLOAD
    );
    let string_to_sign = format!(
        "AWS4-HMAC-SHA256\n{}\n{}\n{}",
        amz_date,
        scope,
        sha256_hex(canonical_request.as_bytes())
    );
    let signing_key = derive_sigv4_signing_key(&state.secret_key, date_stamp, &state.region, "s3")
        .map_err(|e| e.to_string())?;
    let expected_sig = hex::encode(
        hmac_sha256(&signing_key, string_to_sign.as_bytes()).map_err(|e| e.to_string())?,
    );

    if provided_sig != expected_sig {
        return Err(format!(
            "presigned signature mismatch: got {provided_sig}, expected {expected_sig}"
        ));
    }
    Ok(disposition)
}

async fn mock_s3_handler(
    State(state): State<Arc<MockS3State>>,
    method: Method,
    AxumPath((bucket, key)): AxumPath<(String, String)>,
    RawQuery(raw_query): RawQuery,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let encoded_key = key
        .split('/')
        .map(|s| aws_uri_encode(s, true))
        .collect::<Vec<_>>()
        .join("/");
    let canonical_uri = format!("/{}/{}", aws_uri_encode(&bucket, true), encoded_key);
    let store_key = format!("{bucket}/{key}");

    let is_presigned = raw_query
        .as_deref()
        .is_some_and(|q| q.contains("X-Amz-Algorithm=AWS4-HMAC-SHA256"));

    let mut response_disposition: Option<String> = None;
    if is_presigned && method == Method::GET {
        state.presigned_get_calls.fetch_add(1, Ordering::SeqCst);
        match verify_presigned_get_sigv4(
            &state,
            &canonical_uri,
            raw_query.as_deref().unwrap_or_default(),
            &headers,
        ) {
            Ok(disp) => response_disposition = disp,
            Err(err) => {
                return Response::builder()
                    .status(StatusCode::FORBIDDEN)
                    .body(Body::from(err))
                    .unwrap();
            }
        }
    } else {
        let body_sha = sha256_hex(&body);
        if let Err(err) =
            verify_header_sigv4(&state, &method, &canonical_uri, &headers, Some(&body_sha))
        {
            return Response::builder()
                .status(StatusCode::FORBIDDEN)
                .body(Body::from(err))
                .unwrap();
        }
    }

    match method {
        Method::HEAD => {
            state.head_calls.fetch_add(1, Ordering::SeqCst);
            let objects = state.objects.lock().unwrap();
            if let Some(data) = objects.get(&store_key) {
                Response::builder()
                    .status(StatusCode::OK)
                    .header(header::CONTENT_LENGTH, data.len().to_string())
                    .body(Body::empty())
                    .unwrap()
            } else {
                Response::builder()
                    .status(StatusCode::NOT_FOUND)
                    .body(Body::empty())
                    .unwrap()
            }
        }
        Method::PUT => {
            if headers.get("x-amz-copy-source").is_some() {
                // In-place CopyObject metadata refresh (dedup hit touch) preserves stored payload
                let exists = state.objects.lock().unwrap().contains_key(&store_key);
                let status = if exists {
                    StatusCode::OK
                } else {
                    StatusCode::NOT_FOUND
                };
                return Response::builder()
                    .status(status)
                    .body(Body::empty())
                    .unwrap();
            }
            state.put_calls.fetch_add(1, Ordering::SeqCst);
            state.objects.lock().unwrap().insert(store_key, body);
            Response::builder()
                .status(StatusCode::OK)
                .body(Body::empty())
                .unwrap()
        }
        Method::GET => {
            if !is_presigned {
                state.get_calls.fetch_add(1, Ordering::SeqCst);
            }
            let data = {
                let objects = state.objects.lock().unwrap();
                objects.get(&store_key).cloned()
            };
            let Some(data) = data else {
                return Response::builder()
                    .status(StatusCode::NOT_FOUND)
                    .body(Body::empty())
                    .unwrap();
            };

            let total = data.len() as u64;
            if let Some(range_hdr) = headers.get(header::RANGE).and_then(|v| v.to_str().ok()) {
                match parse_http_range(range_hdr, total) {
                    Ok((start, end)) => {
                        let slice = data.slice((start as usize)..=(end as usize));
                        return Response::builder()
                            .status(StatusCode::PARTIAL_CONTENT)
                            .header(
                                header::CONTENT_RANGE,
                                format!("bytes {start}-{end}/{total}"),
                            )
                            .header(header::CONTENT_LENGTH, slice.len().to_string())
                            .body(Body::from(slice))
                            .unwrap();
                    }
                    Err(_) => {
                        return Response::builder()
                            .status(StatusCode::RANGE_NOT_SATISFIABLE)
                            .header(header::CONTENT_RANGE, format!("bytes */{total}"))
                            .body(Body::empty())
                            .unwrap();
                    }
                }
            }

            let mut builder = Response::builder()
                .status(StatusCode::OK)
                .header(header::CONTENT_LENGTH, total.to_string());
            if let Some(disp) = response_disposition {
                builder = builder.header(header::CONTENT_DISPOSITION, disp);
            }
            builder.body(Body::from(data)).unwrap()
        }
        Method::DELETE => {
            state.delete_calls.fetch_add(1, Ordering::SeqCst);
            state.objects.lock().unwrap().remove(&store_key);
            Response::builder()
                .status(StatusCode::NO_CONTENT)
                .body(Body::empty())
                .unwrap()
        }
        _ => Response::builder()
            .status(StatusCode::METHOD_NOT_ALLOWED)
            .body(Body::empty())
            .unwrap(),
    }
}

#[tokio::test]
async fn s3_blob_store_sigv4_streaming_dedup_presign_and_cdn_redirect() {
    let state = Arc::new(MockS3State {
        access_key: "pa-test-access".to_string(),
        secret_key: "pa-test-secret-key-2026".to_string(),
        region: "auto".to_string(),
        ..Default::default()
    });

    let app = Router::new()
        .route("/{bucket}/{*key}", any(mock_s3_handler))
        .with_state(Arc::clone(&state));

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind local mock S3 server");
    let addr = listener.local_addr().unwrap();
    let server_handle = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let staging_dir = TempDir::new().expect("s3 staging tempdir");
    let base_config = S3Config {
        endpoint: format!("http://{addr}"),
        region: "auto".to_string(),
        bucket: "pixel-arcade-bucket".to_string(),
        access_key: "pa-test-access".to_string(),
        secret_key: "pa-test-secret-key-2026".to_string(),
        public_base_url: None,
        presign_ttl_secs: 900,
        force_path_style: true,
    };
    let s3_store = S3BlobStore::with_temp_dir(base_config.clone(), staging_dir.path())
        .expect("create S3BlobStore");

    assert_eq!(s3_store.backend_name(), "s3");

    // 1. Streaming CAS upload -> HEAD (404) + SigV4 PUT (200) + staging temp cleanup
    let payload: Vec<u8> = (0..100_000).map(|i| ((i * 7) % 256) as u8).collect();
    let expected_sha = sha256_hex(&payload);
    let stream1: ByteStream = Box::pin(stream::iter(
        payload
            .chunks(16_384)
            .map(|c| Ok(Bytes::copy_from_slice(c)))
            .collect::<Vec<_>>(),
    ));

    let cas1 = s3_store
        .put_cas_stream(stream1, 150_000, Some("application/zip"))
        .await
        .expect("S3 put_cas_stream");
    assert_eq!(cas1.sha256, expected_sha);
    assert_eq!(cas1.size, 100_000);
    assert_eq!(cas1.storage_backend, "s3");
    assert_eq!(state.head_calls.load(Ordering::SeqCst), 1);
    assert_eq!(state.put_calls.load(Ordering::SeqCst), 1);
    assert_eq!(
        std::fs::read_dir(staging_dir.path()).unwrap().count(),
        0,
        "S3 staging temp file must be cleaned up after upload"
    );

    // 2. HEAD deduplication: second upload of identical stream skips PUT!
    let dup_s3_payload = Bytes::from(payload.clone());
    let stream2: ByteStream = Box::pin(stream::once(async move { Ok(dup_s3_payload) }));
    let cas2 = s3_store
        .put_cas_stream(stream2, 150_000, Some("application/zip"))
        .await
        .expect("S3 dedup put_cas_stream");
    assert_eq!(cas2, cas1);
    assert_eq!(state.head_calls.load(Ordering::SeqCst), 2);
    assert_eq!(
        state.put_calls.load(Ordering::SeqCst),
        1,
        "second CAS upload must deduplicate via HEAD without issuing PUT"
    );

    // 3. Immediate stream abort on S3BlobStore when exceeding max_bytes (0 HEAD/PUT, 0 temp files)
    let head_before = state.head_calls.load(Ordering::SeqCst);
    let put_before = state.put_calls.load(Ordering::SeqCst);
    let s3_polled = Arc::new(AtomicUsize::new(0));
    let s3_polled_clone = Arc::clone(&s3_polled);
    let s3_oversized: ByteStream = Box::pin(stream::iter(0..8usize).map(move |_| {
        s3_polled_clone.fetch_add(1, Ordering::SeqCst);
        Ok(Bytes::from(vec![0xEF; 32 * 1024]))
    }));
    let s3_abort = s3_store
        .put_cas_stream(s3_oversized, 100 * 1024, Some("application/zip"))
        .await
        .expect_err("S3 put_cas_stream must abort immediately over max_bytes");
    assert!(matches!(
        s3_abort,
        StorageError::PayloadTooLarge { max_bytes: 102_400 }
    ));
    assert_eq!(s3_polled.load(Ordering::SeqCst), 4);
    assert_eq!(state.head_calls.load(Ordering::SeqCst), head_before);
    assert_eq!(state.put_calls.load(Ordering::SeqCst), put_before);
    assert_eq!(
        std::fs::read_dir(staging_dir.path()).unwrap().count(),
        0,
        "S3 staging temp file must be deleted immediately on oversized stream abort"
    );

    // 4. Range GET via S3BlobStore (200 full, 206 partial, 206 open-ended, 206 suffix, 416 out-of-range)
    let full_s3 = s3_store
        .open_range(&cas1.key, None)
        .await
        .expect("S3 200 full");
    assert!(!full_s3.is_partial);
    assert_eq!(full_s3.start, 0);
    assert_eq!(full_s3.end_inclusive, 99_999);
    assert_eq!(full_s3.content_length, 100_000);
    assert_eq!(full_s3.total_size, 100_000);
    assert_eq!(collect_stream_bytes(full_s3.stream).await, payload);

    let open_from_s3 = s3_store
        .open_range(&cas1.key, Some("bytes=99990-"))
        .await
        .expect("S3 206 open-ended range");
    assert!(open_from_s3.is_partial);
    assert_eq!(open_from_s3.start, 99_990);
    assert_eq!(open_from_s3.end_inclusive, 99_999);
    assert_eq!(open_from_s3.content_length, 10);
    assert_eq!(
        collect_stream_bytes(open_from_s3.stream).await,
        &payload[99_990..]
    );

    let partial = s3_store
        .open_range(&cas1.key, Some("bytes=10-19"))
        .await
        .expect("S3 206 range");
    assert!(partial.is_partial);
    assert_eq!(partial.start, 10);
    assert_eq!(partial.end_inclusive, 19);
    assert_eq!(partial.total_size, 100_000);
    assert_eq!(
        collect_stream_bytes(partial.stream).await,
        &payload[10..=19]
    );

    let suffix = s3_store
        .open_range(&cas1.key, Some("bytes=-5"))
        .await
        .expect("S3 suffix range");
    assert_eq!(
        collect_stream_bytes(suffix.stream).await,
        &payload[99_995..]
    );

    let s3_416 = match s3_store
        .open_range(&cas1.key, Some("bytes=200000-200010"))
        .await
    {
        Err(e) => e,
        Ok(_) => panic!("expected S3 416"),
    };
    assert!(matches!(
        s3_416,
        StorageError::RangeNotSatisfiable {
            total_size: 100_000
        }
    ));

    // 4. Presigned GET URL generation & live HTTP verification against mock S3 server
    let presigned_url = s3_store
        .redirect_download_url(&cas1.key, Some("mslug.zip"), false, false, None)
        .expect("presign URL")
        .expect("Some(presigned_url)");
    assert!(presigned_url.contains("X-Amz-Algorithm=AWS4-HMAC-SHA256"));
    assert!(presigned_url.contains("X-Amz-Expires=900"));
    assert!(presigned_url.contains("response-content-disposition="));

    let presigned_resp = reqwest::get(&presigned_url)
        .await
        .expect("fetch presigned S3 URL");
    assert_eq!(presigned_resp.status(), reqwest::StatusCode::OK);
    assert_eq!(
        presigned_resp
            .headers()
            .get(reqwest::header::CONTENT_DISPOSITION)
            .unwrap()
            .to_str()
            .unwrap(),
        "inline; filename=\"mslug.zip\"; filename*=UTF-8''mslug.zip"
    );
    assert_eq!(presigned_resp.bytes().await.unwrap().as_ref(), &payload[..]);
    assert_eq!(state.presigned_get_calls.load(Ordering::SeqCst), 1);

    // 5. CDN public_base_url redirect mode (only when allow_public_cdn = true!)
    let mut cdn_cfg = base_config.clone();
    cdn_cfg.public_base_url = Some("https://cdn.pixel-arcade.example/assets/".to_string());
    let cdn_store = S3BlobStore::with_temp_dir(cdn_cfg, staging_dir.path()).unwrap();
    let cdn_url = cdn_store
        .redirect_download_url(&cas1.key, Some("mslug.zip"), false, true, None)
        .unwrap()
        .unwrap();
    assert_eq!(
        cdn_url,
        format!("https://cdn.pixel-arcade.example/assets/{}", cas1.key)
    );
    let private_cdn_url = cdn_store
        .redirect_download_url(
            &cas1.key,
            Some("mslug.zip"),
            true,
            false,
            Some("application/octet-stream"),
        )
        .unwrap()
        .unwrap();
    assert!(
        private_cdn_url.contains("X-Amz-Signature="),
        "private download must use presigned URL even when S3_PUBLIC_BASE_URL is configured"
    );
    assert!(!private_cdn_url.starts_with("https://cdn.pixel-arcade.example/assets/"));

    // 6. Keyed bytes CRUD over S3
    let save_key = "saves/7/fp123/slot_1.state";
    s3_store
        .put_keyed_bytes(save_key, Bytes::from_static(b"SAVE_S3_V1"), None)
        .await
        .expect("S3 put_keyed_bytes");
    assert!(s3_store.key_exists(save_key).await.unwrap());
    assert_eq!(
        s3_store.get_keyed_bytes(save_key).await.unwrap(),
        Some(Bytes::from_static(b"SAVE_S3_V1"))
    );
    s3_store.delete_key(save_key).await.expect("S3 delete_key");
    assert!(!s3_store.key_exists(save_key).await.unwrap());

    server_handle.abort();
}

// ============================================================================
// 4. Live PostgreSQL 17 Migrations, Admin Bootstrap, Asset Refs & Builtin Core Seeder
// ============================================================================

#[tokio::test]
async fn postgres_migrations_admin_bootstrap_and_asset_reference_counting() {
    let db = IsolatedTestDb::create().await;

    // Concurrent + repeated run_migrations calls must be 100% idempotent
    tokio::try_join!(run_migrations(&db.pool), run_migrations(&db.pool))
        .expect("concurrent run_migrations");
    run_migrations(&db.pool)
        .await
        .expect("second run_migrations idempotent");

    let table_count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM information_schema.tables
         WHERE table_schema = 'public' AND table_type = 'BASE TABLE'",
    )
    .fetch_one(&db.pool)
    .await
    .unwrap();
    // 16 original schema tables + import_operation_build_refs (0003_upload.sql) + _pa_migrations = 18
    assert_eq!(table_count, 18);

    // Initial admin bootstrap when users table is empty
    ensure_initial_admin(&db.pool, "admin", "SuperSecret!123")
        .await
        .expect("bootstrap initial admin");
    // Second call with different credentials must be a no-op because users count > 0
    ensure_initial_admin(&db.pool, "intruder", "OtherPass!456")
        .await
        .expect("idempotent ensure_initial_admin");

    let users: Vec<(i64, String, String, String, i16)> =
        sqlx::query_as("SELECT id, username, password_hash, role, status FROM users")
            .fetch_all(&db.pool)
            .await
            .unwrap();
    assert_eq!(users.len(), 1);
    let (admin_id, username, pw_hash, role, status) = &users[0];
    assert_eq!(username, "admin");
    assert_eq!(role, "admin");
    assert_eq!(*status, 1);
    assert!(pw_hash.starts_with("$argon2id$"));
    assert!(
        verify_password("SuperSecret!123".to_string(), pw_hash.clone())
            .await
            .unwrap()
            .valid
    );

    // ensure_asset_record idempotency, conflict detection (without aborting transaction!), and reference counting
    let sha_a = "a".repeat(64);
    let path_a = format!("sha256/aa/{sha_a}");
    let mut tx = db.pool.begin().await.unwrap();
    let asset_a1 = ensure_asset_record(
        &mut *tx,
        "rom_archive",
        "local",
        &path_a,
        Some("application/zip"),
        4096,
        &sha_a,
    )
    .await
    .expect("insert asset_a");
    let asset_a2 = ensure_asset_record(
        &mut *tx,
        "rom_archive",
        "local",
        &path_a,
        Some("application/zip"),
        4096,
        &sha_a,
    )
    .await
    .expect("idempotent ensure_asset_record");
    assert_eq!(asset_a1.id, asset_a2.id);
    assert_eq!(asset_a1.sha256, sha_a);

    // Kind conflict rejected WITHOUT poisoning the open transaction!
    let kind_conflict = ensure_asset_record(
        &mut *tx,
        "bios",
        "local",
        &path_a,
        Some("application/octet-stream"),
        4096,
        &sha_a,
    )
    .await;
    assert!(matches!(kind_conflict, Err(StorageError::Conflict(_))));
    assert_eq!(
        count_asset_references(&mut *tx, asset_a1.id).await.unwrap(),
        0
    );
    tx.commit().await.expect("transaction remains healthy");

    // Create core + rom + rom_build + rom_asset_ref + build_validation_run referencing assets
    let sha_js = "b".repeat(64);
    let sha_wasm = "c".repeat(64);
    let sha_bios_member = "d".repeat(64);
    let sha_thumb = "e".repeat(64);
    let js_asset = ensure_asset_record(
        &db.pool,
        "core_js",
        "local",
        &format!("sha256/bb/{sha_js}"),
        Some("text/javascript"),
        100,
        &sha_js,
    )
    .await
    .unwrap();
    let wasm_asset = ensure_asset_record(
        &db.pool,
        "core_wasm",
        "local",
        &format!("sha256/cc/{sha_wasm}"),
        Some("application/wasm"),
        200,
        &sha_wasm,
    )
    .await
    .unwrap();
    let bios_member_asset = ensure_asset_record(
        &db.pool,
        "bios",
        "local",
        &format!("sha256/dd/{sha_bios_member}"),
        Some("application/octet-stream"),
        512,
        &sha_bios_member,
    )
    .await
    .unwrap();
    let thumb_asset = ensure_asset_record(
        &db.pool,
        "thumbnail",
        "local",
        &format!("sha256/ee/{sha_thumb}"),
        Some("image/png"),
        300,
        &sha_thumb,
    )
    .await
    .unwrap();

    let prov = serde_json::json!({
        "schemaVersion": 1,
        "kind": "builtin-core-seed-v1",
        "bios": {
            "members": [
                { "fileName": "neogeo.zip", "assetId": bios_member_asset.id }
            ]
        }
    });
    let core_fp = "f".repeat(64);
    let core_id: i64 = sqlx::query_scalar(
        "INSERT INTO core_artifacts (
            core_name, display_version, source_commit,
            js_asset_id, js_sha256, wasm_asset_id, wasm_sha256,
            artifact_fingerprint, provenance_json, is_enabled
        ) VALUES ('fbneo', 'v1', 'builtin-seed', $1, $2, $3, $4, $5, $6, TRUE)
        RETURNING id",
    )
    .bind(js_asset.id)
    .bind(&sha_js)
    .bind(wasm_asset.id)
    .bind(&sha_wasm)
    .bind(&core_fp)
    .bind(sqlx::types::Json(&prov))
    .fetch_one(&db.pool)
    .await
    .unwrap();

    let rom_id: i64 = sqlx::query_scalar(
        "INSERT INTO roms (user_id, title, platform, file_name, file_path, file_size, set_name_normalized)
         VALUES ($1, 'Metal Slug', 'arcade', 'mslug.zip', $2, 4096, 'mslug')
         RETURNING id",
    )
    .bind(*admin_id)
    .bind(&path_a)
    .fetch_one(&db.pool)
    .await
    .unwrap();

    let build_fp = "1".repeat(64);
    let manifest_sha = "2".repeat(64);
    let build_id: i64 = sqlx::query_scalar(
        "INSERT INTO rom_builds (
            rom_id, core_artifact_id, archive_asset_id, archive_sha256,
            content_manifest_sha256, build_fingerprint, static_status, archive_layout
        ) VALUES ($1, $2, $3, $4, $5, $6, 'complete', 'standalone')
        RETURNING id",
    )
    .bind(rom_id)
    .bind(core_id)
    .bind(asset_a1.id)
    .bind(&sha_a)
    .bind(&manifest_sha)
    .bind(&build_fp)
    .fetch_one(&db.pool)
    .await
    .unwrap();

    sqlx::query(
        "INSERT INTO rom_asset_refs (rom_id, asset_id, match_kind) VALUES ($1, $2, 'exact')",
    )
    .bind(rom_id)
    .bind(thumb_asset.id)
    .execute(&db.pool)
    .await
    .unwrap();

    sqlx::query(
        "INSERT INTO build_validation_runs (
            rom_build_id, browser_sha256, harness_version, core_artifact_fingerprint,
            result, frame_asset_id
        ) VALUES ($1, $2, 'v1', $3, 'passed', $4)",
    )
    .bind(build_id)
    .bind("3".repeat(64))
    .bind(&core_fp)
    .bind(thumb_asset.id)
    .execute(&db.pool)
    .await
    .unwrap();

    assert_eq!(
        count_asset_references(&db.pool, js_asset.id).await.unwrap(),
        1
    );
    assert_eq!(
        count_asset_references(&db.pool, bios_member_asset.id)
            .await
            .unwrap(),
        1
    );
    assert_eq!(
        count_asset_references(&db.pool, asset_a1.id).await.unwrap(),
        1
    );
    assert_eq!(
        count_asset_references(&db.pool, thumb_asset.id)
            .await
            .unwrap(),
        2
    );

    db.cleanup().await;
}

#[tokio::test]
async fn seed_builtin_cores_fixture_and_real_data_idempotency() {
    let db = IsolatedTestDb::create().await;
    run_migrations(&db.pool).await.unwrap();

    let temp = TempDir::new().unwrap();
    let blob_store = LocalFsBlobStore::new(temp.path().join("cas"));
    let cores_dir = temp.path().join("cores");
    let bios_dir = temp.path().join("bios");
    std::fs::create_dir_all(&cores_dir).unwrap();
    std::fs::create_dir_all(bios_dir.join("arcade")).unwrap();

    // Write CRLF JS + raw WASM for fbneo (has arcade BIOS) and snes9x (no BIOS)
    std::fs::write(
        cores_dir.join("fbneo.js"),
        b"console.log('fbneo');\r\nexport default 1;\r\n",
    )
    .unwrap();
    std::fs::write(cores_dir.join("fbneo.wasm"), b"\0asm\x01\x00\x00\x00FBNEO").unwrap();

    std::fs::write(cores_dir.join("snes9x.js"), b"console.log('snes9x');\r\n").unwrap();
    std::fs::write(cores_dir.join("snes9x.wasm"), b"\0asm\x01\x00\x00\x00SNES").unwrap();

    // BIOS files + ignored dotfiles / Thumbs.db / desktop.ini
    std::fs::write(bios_dir.join("arcade/neogeo.zip"), b"NEOGEO_BIOS_V1").unwrap();
    std::fs::write(bios_dir.join("arcade/.DS_Store"), b"ignored").unwrap();
    std::fs::write(bios_dir.join("arcade/Thumbs.db"), b"ignored").unwrap();
    std::fs::write(bios_dir.join("arcade/desktop.ini"), b"ignored").unwrap();

    // First seed -> seeds fbneo and snes9x
    let seeded_first = seed_builtin_cores(&db.pool, &blob_store, &cores_dir, &bios_dir)
        .await
        .expect("first seed_builtin_cores");
    assert_eq!(
        seeded_first,
        vec!["fbneo".to_string(), "snes9x".to_string()]
    );

    // Verify CRLF -> LF normalization was applied to fbneo.js
    let expected_lf_js = b"console.log('fbneo');\nexport default 1;\n";
    let expected_js_sha = sha256_hex(expected_lf_js);
    let fbneo_row: (String, Option<String>, serde_json::Value) = sqlx::query_as(
        "SELECT js_sha256, bios_manifest_sha256, provenance_json
         FROM core_artifacts
         WHERE core_name = 'fbneo' AND is_enabled = TRUE",
    )
    .fetch_one(&db.pool)
    .await
    .unwrap();
    assert_eq!(fbneo_row.0.trim(), expected_js_sha);
    assert!(fbneo_row.1.is_some());
    assert_eq!(fbneo_row.2["kind"], "builtin-core-seed-v1");
    let members = fbneo_row.2["bios"]["members"].as_array().unwrap();
    assert_eq!(members.len(), 1);
    assert_eq!(members[0]["fileName"], "neogeo.zip");
    let bios_asset_id = members[0]["assetId"].as_i64().unwrap();
    assert_eq!(
        count_asset_references(&db.pool, bios_asset_id)
            .await
            .unwrap(),
        1
    );

    // Second seed -> 100% idempotent (returns empty Vec, no duplicate rows)
    let seeded_second = seed_builtin_cores(&db.pool, &blob_store, &cores_dir, &bios_dir)
        .await
        .expect("second seed_builtin_cores");
    assert!(seeded_second.is_empty());

    // Adding a second BIOS file triggers re-seed ONLY for fbneo, rotating enabled row cleanly
    std::fs::write(bios_dir.join("arcade/pgm.zip"), b"PGM_BIOS_V1").unwrap();
    let seeded_third = seed_builtin_cores(&db.pool, &blob_store, &cores_dir, &bios_dir)
        .await
        .expect("third seed after BIOS addition");
    assert_eq!(seeded_third, vec!["fbneo".to_string()]);

    let enabled_fbneo_count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM core_artifacts WHERE core_name = 'fbneo' AND is_enabled = TRUE",
    )
    .fetch_one(&db.pool)
    .await
    .unwrap();
    assert_eq!(enabled_fbneo_count, 1);

    // Audited non-builtin-seed core is never touched even if BIOS changes again
    sqlx::query("UPDATE core_artifacts SET source_commit = 'audited-lock-v1' WHERE core_name = 'fbneo' AND is_enabled = TRUE")
        .execute(&db.pool)
        .await
        .unwrap();
    std::fs::write(bios_dir.join("arcade/skns.zip"), b"SKNS_BIOS").unwrap();
    let seeded_fourth = seed_builtin_cores(&db.pool, &blob_store, &cores_dir, &bios_dir)
        .await
        .expect("fourth seed respects audited core");
    assert!(seeded_fourth.is_empty());

    db.cleanup().await;

    // Also test seeding real workspace data/cores + data/bios into a fresh DB if present
    let real_cores = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data/cores");
    let real_bios = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data/bios");
    if real_cores.is_dir() && real_bios.is_dir() {
        let db_real = IsolatedTestDb::create().await;
        run_migrations(&db_real.pool).await.unwrap();
        let real_temp = TempDir::new().unwrap();
        let real_store = LocalFsBlobStore::new(real_temp.path().join("real-cas"));

        let seeded_all = seed_builtin_cores(&db_real.pool, &real_store, &real_cores, &real_bios)
            .await
            .expect("seed all 18 real builtin cores");
        assert_eq!(seeded_all.len(), 18);

        let hot_start = std::time::Instant::now();
        let seeded_again = seed_builtin_cores(&db_real.pool, &real_store, &real_cores, &real_bios)
            .await
            .expect("idempotent second run on real cores");
        let hot_elapsed = hot_start.elapsed();
        assert!(seeded_again.is_empty());
        assert!(
            hot_elapsed < std::time::Duration::from_secs(1),
            "expected fast hot re-run on 18 WASM cores, took {hot_elapsed:?}"
        );

        db_real.cleanup().await;
    }
}

#[tokio::test]
async fn postgres_17_schema_trgm_quotas_saves_unique_and_composite_fks() {
    let db = IsolatedTestDb::create().await;
    run_migrations(&db.pool).await.expect("run 0001_init.sql");

    // 1. Confirm live PostgreSQL 17+ engine & pg_trgm GIN indexes
    let version_num_str: String = sqlx::query_scalar("SHOW server_version_num")
        .fetch_one(&db.pool)
        .await
        .unwrap();
    let version_num: i64 = version_num_str.parse().unwrap();
    assert!(
        version_num >= 170_000,
        "expected PostgreSQL 17+, got server_version_num={version_num}"
    );

    let trgm_indexes: Vec<String> = sqlx::query_scalar(
        "SELECT indexname FROM pg_indexes
         WHERE schemaname = 'public' AND indexname IN ('idx_roms_pub_root_search_trgm', 'idx_roms_search_text_trgm', 'idx_roms_title_trgm', 'idx_roms_set_trgm')
         ORDER BY indexname",
    )
    .fetch_all(&db.pool)
    .await
    .unwrap();
    assert_eq!(
        trgm_indexes,
        vec![
            "idx_roms_pub_root_search_trgm".to_string(),
            "idx_roms_search_text_trgm".to_string()
        ]
    );

    // 2. Verify users.quota_bytes & users.used_bytes defaults and non-negative CHECK constraints
    let user_id: i64 = sqlx::query_scalar(
        "INSERT INTO users (username, password_hash, role, quota_bytes)
         VALUES ('player1', '$argon2id$v=19$m=19456,t=2,p=1$dummy$dummy', 'user', 104857600)
         RETURNING id",
    )
    .fetch_one(&db.pool)
    .await
    .unwrap();

    let (quota_bytes, used_bytes): (Option<i64>, i64) =
        sqlx::query_as("SELECT quota_bytes, used_bytes FROM users WHERE id = $1")
            .bind(user_id)
            .fetch_one(&db.pool)
            .await
            .unwrap();
    assert_eq!(quota_bytes, Some(104_857_600));
    assert_eq!(used_bytes, 0);

    // Negative quota_bytes and negative used_bytes must be rejected by CHECK constraints
    let neg_quota = sqlx::query("UPDATE users SET quota_bytes = -1 WHERE id = $1")
        .bind(user_id)
        .execute(&db.pool)
        .await;
    assert!(neg_quota.is_err(), "negative quota_bytes must fail CHECK");

    let neg_used = sqlx::query("UPDATE users SET used_bytes = -1 WHERE id = $1")
        .bind(user_id)
        .execute(&db.pool)
        .await;
    assert!(neg_used.is_err(), "negative used_bytes must fail CHECK");

    // 3. Setup assets, core_artifacts, two ROMs, builds, and asset_refs to verify pg_trgm + composite ownership FKs
    let sha1 = "1".repeat(64);
    let sha2 = "2".repeat(64);
    let sha3 = "3".repeat(64);
    let asset_js = ensure_asset_record(
        &db.pool,
        "core_js",
        "local",
        &format!("sha256/11/{sha1}"),
        Some("text/javascript"),
        100,
        &sha1,
    )
    .await
    .unwrap();
    let asset_wasm = ensure_asset_record(
        &db.pool,
        "core_wasm",
        "local",
        &format!("sha256/22/{sha2}"),
        Some("application/wasm"),
        200,
        &sha2,
    )
    .await
    .unwrap();
    let asset_zip = ensure_asset_record(
        &db.pool,
        "rom_archive",
        "local",
        &format!("sha256/33/{sha3}"),
        Some("application/zip"),
        4096,
        &sha3,
    )
    .await
    .unwrap();

    let core_fp = "4".repeat(64);
    let core_id: i64 = sqlx::query_scalar(
        "INSERT INTO core_artifacts (
            core_name, display_version, source_commit,
            js_asset_id, js_sha256, wasm_asset_id, wasm_sha256,
            artifact_fingerprint, is_enabled
        ) VALUES ('fbneo', 'v1', 'builtin-seed', $1, $2, $3, $4, $5, TRUE)
        RETURNING id",
    )
    .bind(asset_js.id)
    .bind(&sha1)
    .bind(asset_wasm.id)
    .bind(&sha2)
    .bind(&core_fp)
    .fetch_one(&db.pool)
    .await
    .unwrap();

    let rom_a: i64 = sqlx::query_scalar(
        "INSERT INTO roms (user_id, title, platform, file_name, file_path, file_size, is_public, set_name_normalized)
         VALUES ($1, '合金弹头 X · Metal Slug X', 'arcade', 'mslugx.zip', $2, 4096, TRUE, 'mslugx')
         RETURNING id",
    )
    .bind(user_id)
    .bind(&asset_zip.file_path)
    .fetch_one(&db.pool)
    .await
    .unwrap();

    let rom_b: i64 = sqlx::query_scalar(
        "INSERT INTO roms (user_id, title, platform, file_name, file_path, file_size, is_public, set_name_normalized)
         VALUES ($1, '拳皇 97 · King of Fighters 97', 'arcade', 'kof97.zip', $2, 4096, TRUE, 'kof97')
         RETURNING id",
    )
    .bind(user_id)
    .bind(&asset_zip.file_path)
    .fetch_one(&db.pool)
    .await
    .unwrap();

    // Bilingual pg_trgm search query
    let matched_cn: Vec<i64> =
        sqlx::query_scalar("SELECT id FROM roms WHERE title ILIKE '%合金弹头%'")
            .fetch_all(&db.pool)
            .await
            .unwrap();
    assert_eq!(matched_cn, vec![rom_a]);

    let matched_trgm: Vec<i64> =
        sqlx::query_scalar("SELECT id FROM roms WHERE similarity(title, 'Metal Slug') > 0.2")
            .fetch_all(&db.pool)
            .await
            .unwrap();
    assert_eq!(matched_trgm, vec![rom_a]);

    let build_fp_a = "5".repeat(64);
    let build_fp_b = "6".repeat(64);
    let manifest_sha = "7".repeat(64);
    let build_a: i64 = sqlx::query_scalar(
        "INSERT INTO rom_builds (
            rom_id, core_artifact_id, archive_asset_id, archive_sha256,
            content_manifest_sha256, build_fingerprint, static_status, archive_layout
        ) VALUES ($1, $2, $3, $4, $5, $6, 'complete', 'standalone')
        RETURNING id",
    )
    .bind(rom_a)
    .bind(core_id)
    .bind(asset_zip.id)
    .bind(&sha3)
    .bind(&manifest_sha)
    .bind(&build_fp_a)
    .fetch_one(&db.pool)
    .await
    .unwrap();

    let build_b: i64 = sqlx::query_scalar(
        "INSERT INTO rom_builds (
            rom_id, core_artifact_id, archive_asset_id, archive_sha256,
            content_manifest_sha256, build_fingerprint, static_status, archive_layout
        ) VALUES ($1, $2, $3, $4, $5, $6, 'complete', 'standalone')
        RETURNING id",
    )
    .bind(rom_b)
    .bind(core_id)
    .bind(asset_zip.id)
    .bind(&sha3)
    .bind(&manifest_sha)
    .bind(&build_fp_b)
    .fetch_one(&db.pool)
    .await
    .unwrap();

    let ref_b: i64 = sqlx::query_scalar(
        "INSERT INTO rom_asset_refs (rom_id, asset_id, match_kind)
         VALUES ($1, $2, 'exact') RETURNING id",
    )
    .bind(rom_b)
    .bind(asset_zip.id)
    .fetch_one(&db.pool)
    .await
    .unwrap();

    // Same-ROM active_build_id succeeds; cross-ROM active_build_id & active_thumbnail_ref_id fail composite FK
    sqlx::query("UPDATE roms SET active_build_id = $1 WHERE id = $2")
        .bind(build_a)
        .bind(rom_a)
        .execute(&db.pool)
        .await
        .expect("matching active_build_id ownership succeeds");

    let cross_build_fk = sqlx::query("UPDATE roms SET active_build_id = $1 WHERE id = $2")
        .bind(build_b)
        .bind(rom_a)
        .execute(&db.pool)
        .await;
    assert!(
        cross_build_fk.is_err(),
        "roms_active_build_ownership_fk must reject build belonging to another ROM"
    );

    let cross_thumb_fk = sqlx::query("UPDATE roms SET active_thumbnail_ref_id = $1 WHERE id = $2")
        .bind(ref_b)
        .bind(rom_a)
        .execute(&db.pool)
        .await;
    assert!(
        cross_thumb_fk.is_err(),
        "roms_active_thumbnail_ownership_fk must reject asset_ref belonging to another ROM"
    );

    // 4. save_states (user_id, rom_build_id, slot) unique constraint + ON CONFLICT upsert + slot=-1 SRAM + ownership FK
    for (slot, size) in [(-1_i16, 8192_i64), (0_i16, 65536_i64), (0_i16, 70000_i64)] {
        sqlx::query(
            "INSERT INTO save_states (
                user_id, rom_id, rom_build_id, build_fingerprint,
                core_artifact_fingerprint, content_manifest_sha256,
                slot, storage_backend, file_path, file_size
            ) VALUES ($1, $2, $3, $4, $5, $6, $7, 'local', $8, $9)
            ON CONFLICT (user_id, rom_build_id, slot) DO UPDATE
            SET file_size = EXCLUDED.file_size, updated_at = NOW()",
        )
        .bind(user_id)
        .bind(rom_a)
        .bind(build_a)
        .bind(&build_fp_a)
        .bind(&core_fp)
        .bind(&manifest_sha)
        .bind(slot)
        .bind(format!("saves/{user_id}/{build_fp_a}/slot_{slot}.state"))
        .bind(size)
        .execute(&db.pool)
        .await
        .expect("atomic save_states upsert");
    }

    let saves: Vec<(i16, i64)> = sqlx::query_as(
        "SELECT slot, file_size FROM save_states
         WHERE user_id = $1 AND rom_build_id = $2 ORDER BY slot",
    )
    .bind(user_id)
    .bind(build_a)
    .fetch_all(&db.pool)
    .await
    .unwrap();
    assert_eq!(saves, vec![(-1, 8192), (0, 70000)]);

    // Cross-ROM save_state and room must be rejected by composite ownership FKs
    let cross_save_fk = sqlx::query(
        "INSERT INTO save_states (
            user_id, rom_id, rom_build_id, build_fingerprint,
            core_artifact_fingerprint, content_manifest_sha256,
            slot, storage_backend, file_path, file_size
        ) VALUES ($1, $2, $3, $4, $5, $6, 1, 'local', 'saves/bad', 10)",
    )
    .bind(user_id)
    .bind(rom_a)
    .bind(build_b)
    .bind(&build_fp_b)
    .bind(&core_fp)
    .bind(&manifest_sha)
    .execute(&db.pool)
    .await;
    assert!(
        cross_save_fk.is_err(),
        "save_states_build_ownership_fk must reject mismatched (rom_build_id, rom_id)"
    );

    let cross_room_fk = sqlx::query(
        "INSERT INTO rooms (code, host_user_id, rom_id, rom_build_id, name)
         VALUES ('BAD001', $1, $2, $3, 'Invalid Ownership Room')",
    )
    .bind(user_id)
    .bind(rom_a)
    .bind(build_b)
    .execute(&db.pool)
    .await;
    assert!(
        cross_room_fk.is_err(),
        "rooms_build_ownership_fk must reject mismatched (rom_build_id, rom_id)"
    );

    db.cleanup().await;
}

#[tokio::test]
async fn gc_respects_grace_period_dedup_mtime_and_cleans_orphans_and_temp_files() {
    let db = IsolatedTestDb::create().await;
    run_migrations(&db.pool).await.unwrap();

    let root = TempDir::new().unwrap();
    let store = LocalFsBlobStore::new(root.path());

    // 1. Store an orphan CAS file (not registered in DB) and age it by 2 hours
    let orphan_bytes = Bytes::from_static(b"ORPHAN_CAS_DATA_123");
    let orphan_blob = store
        .put_cas_bytes(orphan_bytes.clone(), None, None)
        .await
        .unwrap();
    let orphan_path = root.path().join(&orphan_blob.key);
    let two_hours_ago = std::time::SystemTime::now() - std::time::Duration::from_secs(7200);
    std::fs::File::options()
        .write(true)
        .open(&orphan_path)
        .unwrap()
        .set_modified(two_hours_ago)
        .unwrap();

    // 2. Store a second orphan CAS file, age it, then dedup-hit it -> mtime must refresh so GC skips it!
    let refreshed_bytes = Bytes::from_static(b"REFRESHED_CAS_DATA_456");
    let refreshed_blob = store
        .put_cas_bytes(refreshed_bytes.clone(), None, None)
        .await
        .unwrap();
    let refreshed_path = root.path().join(&refreshed_blob.key);
    std::fs::File::options()
        .write(true)
        .open(&refreshed_path)
        .unwrap()
        .set_modified(two_hours_ago)
        .unwrap();
    let _ = store
        .put_cas_bytes(refreshed_bytes, None, None)
        .await
        .unwrap();

    // 3. Create a stale .tmp file (2h old) and a recent .tmp file
    let tmp_dir = root.path().join(".tmp");
    std::fs::create_dir_all(&tmp_dir).unwrap();
    let stale_tmp = tmp_dir.join(".cas-upload-stale.part");
    std::fs::write(&stale_tmp, b"STALE_TEMP").unwrap();
    std::fs::File::options()
        .write(true)
        .open(&stale_tmp)
        .unwrap()
        .set_modified(two_hours_ago)
        .unwrap();
    let fresh_tmp = tmp_dir.join(".cas-upload-fresh.part");
    std::fs::write(&fresh_tmp, b"FRESH_TEMP").unwrap();

    // 4. Create an unreferenced DB asset row backdated 2 hours
    let stale_db_blob = store
        .put_cas_bytes(Bytes::from_static(b"STALE_DB_ASSET"), None, None)
        .await
        .unwrap();
    let stale_db_path = root.path().join(&stale_db_blob.key);
    std::fs::File::options()
        .write(true)
        .open(&stale_db_path)
        .unwrap()
        .set_modified(two_hours_ago)
        .unwrap();
    let stale_asset = ensure_asset_record(
        &db.pool,
        "rom",
        "local",
        &stale_db_blob.key,
        Some("application/octet-stream"),
        stale_db_blob.size as i64,
        &stale_db_blob.sha256,
    )
    .await
    .unwrap();
    sqlx::query("UPDATE assets SET created_at = NOW() - INTERVAL '2 hours' WHERE id = $1")
        .bind(stale_asset.id)
        .execute(&db.pool)
        .await
        .unwrap();

    // Dry run must report deletions without removing anything
    let dry = pa_storage::run_gc(
        &db.pool,
        &store,
        &pa_storage::GcOptions {
            grace_period: std::time::Duration::from_secs(3600),
            dry_run: true,
        },
    )
    .await
    .unwrap();
    assert_eq!(dry.deleted_temp_files, 1);
    assert_eq!(dry.deleted_db_assets, 1);
    assert_eq!(dry.deleted_orphan_cas_files, 1);
    assert!(orphan_path.exists());
    assert!(stale_tmp.exists());
    assert!(stale_db_path.exists());

    // Real GC run deletes ONLY stale unreferenced items
    let report = pa_storage::run_gc(&db.pool, &store, &pa_storage::GcOptions::default())
        .await
        .unwrap();
    assert_eq!(report.deleted_temp_files, 1);
    assert_eq!(report.deleted_db_assets, 1);
    assert_eq!(report.deleted_orphan_cas_files, 1);
    assert!(report.errors.is_empty());

    assert!(!stale_tmp.exists());
    assert!(fresh_tmp.exists());
    assert!(!orphan_path.exists());
    assert!(
        refreshed_path.exists(),
        "dedup hit must refresh mtime and protect from GC"
    );
    assert!(!stale_db_path.exists());

    let db_still_has: bool =
        sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM assets WHERE id = $1)")
            .bind(stale_asset.id)
            .fetch_one(&db.pool)
            .await
            .unwrap();
    assert!(!db_still_has);

    db.cleanup().await;
}

#[tokio::test]
async fn s3_head_size_mismatch_and_missing_content_length_are_rejected() {
    async fn bad_s3_handler(req: axum::extract::Request) -> axum::response::Response {
        match *req.method() {
            axum::http::Method::HEAD => axum::response::Response::builder()
                .status(axum::http::StatusCode::OK)
                .header(axum::http::header::CONTENT_LENGTH, "999999")
                .body(axum::body::Body::empty())
                .unwrap(),
            axum::http::Method::GET => axum::response::Response::builder()
                .status(axum::http::StatusCode::OK)
                .header(axum::http::header::TRANSFER_ENCODING, "chunked")
                .body(axum::body::Body::from_stream(stream::once(async {
                    Ok::<Bytes, std::io::Error>(Bytes::from_static(b"chunked-body"))
                })))
                .unwrap(),
            _ => axum::response::Response::builder()
                .status(axum::http::StatusCode::NOT_FOUND)
                .body(axum::body::Body::empty())
                .unwrap(),
        }
    }

    let app = Router::new().route("/{bucket}/{*key}", any(bad_s3_handler));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let srv = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let staging = TempDir::new().unwrap();
    let store = S3BlobStore::with_temp_dir(
        S3Config {
            endpoint: format!("http://{addr}"),
            region: "auto".to_string(),
            bucket: "b".to_string(),
            access_key: "ak".to_string(),
            secret_key: "sk".to_string(),
            public_base_url: None,
            presign_ttl_secs: 600,
            force_path_style: true,
        },
        staging.path(),
    )
    .unwrap();

    // HEAD size mismatch must fail with Conflict
    let put_err = store
        .put_cas_bytes(Bytes::from_static(b"tiny"), None, None)
        .await
        .unwrap_err();
    assert!(
        matches!(put_err, StorageError::Conflict(_)),
        "got {put_err:?}"
    );

    // GET 200 without Content-Length must fail with Http error instead of returning content_length=0
    let get_res = store.open_range("sha256/ab/abcd", None).await;
    assert!(matches!(get_res, Err(StorageError::Http(_))));

    srv.abort();
}

#[tokio::test]
async fn count_asset_references_covers_every_fk_to_assets() {
    let db = IsolatedTestDb::create().await;
    run_migrations(&db.pool).await.unwrap();

    // Enumerate every single-column FK in public schema referencing public.assets(id).
    // If a future migration adds a new FK column referencing `assets` without updating
    // `pa_storage::db::count_asset_references` (and this test), this assertion MUST fail.
    let fk_cols: Vec<(String, String)> = sqlx::query_as(
        "SELECT
             src.relname AS table_name,
             att.attname AS column_name
         FROM pg_constraint con
         INNER JOIN pg_class src ON src.oid = con.conrelid
         INNER JOIN pg_namespace src_ns ON src_ns.oid = src.relnamespace
         INNER JOIN pg_class dst ON dst.oid = con.confrelid
         INNER JOIN pg_namespace dst_ns ON dst_ns.oid = dst.relnamespace
         CROSS JOIN LATERAL unnest(con.conkey) AS ck(attnum)
         INNER JOIN pg_attribute att ON att.attrelid = src.oid AND att.attnum = ck.attnum
         WHERE con.contype = 'f'
           AND src_ns.nspname = 'public'
           AND dst_ns.nspname = 'public'
           AND dst.relname = 'assets'
         ORDER BY src.relname ASC, att.attname ASC",
    )
    .fetch_all(&db.pool)
    .await
    .expect("query pg_constraint for FKs referencing assets");

    let expected_covered: Vec<(String, String)> = vec![
        ("build_validation_runs", "frame_asset_id"),
        ("build_validation_runs", "log_asset_id"),
        ("core_artifacts", "bios_asset_id"),
        ("core_artifacts", "dat_asset_id"),
        ("core_artifacts", "js_asset_id"),
        ("core_artifacts", "wasm_asset_id"),
        ("rom_asset_refs", "asset_id"),
        ("rom_builds", "archive_asset_id"),
    ]
    .into_iter()
    .map(|(t, c)| (t.to_string(), c.to_string()))
    .collect();

    assert_eq!(
        fk_cols, expected_covered,
        "FKs referencing public.assets drifted! Update pa_storage::db::count_asset_references and this test"
    );

    // Also verify count_asset_references actually counts each column (including JSONB bios.members)
    let make_asset = |tag: u8, kind: &'static str| {
        let pool = db.pool.clone();
        async move {
            let sha = format!("{:064x}", tag);
            ensure_asset_record(
                &pool,
                kind,
                "local",
                &format!("sha256/{}/{sha}", &sha[..2]),
                None,
                16,
                &sha,
            )
            .await
            .unwrap()
        }
    };

    let a_js = make_asset(1, "core_js").await;
    let a_wasm = make_asset(2, "core_wasm").await;
    let a_dat = make_asset(3, "core_dat").await;
    let a_bios = make_asset(4, "bios").await;
    let a_bios_member = make_asset(5, "bios").await;
    let a_arch = make_asset(6, "rom_archive").await;
    let a_thumb = make_asset(7, "thumbnail").await;
    let a_log = make_asset(8, "validation_log").await;
    let a_frame = make_asset(9, "validation_frame").await;
    let a_unused = make_asset(10, "rom_archive").await;

    let prov = serde_json::json!({
        "bios": {
            "members": [{ "name": "neogeo.zip", "assetId": a_bios_member.id }]
        }
    });
    let core_id: i64 = sqlx::query_scalar(
        "INSERT INTO core_artifacts (
            core_name, display_version, artifact_fingerprint,
            js_asset_id, js_sha256, wasm_asset_id, wasm_sha256,
            dat_asset_id, dat_sha256, bios_asset_id, bios_manifest_sha256, provenance_json
         ) VALUES (
            'testcore', '1.0', $1,
            $2, $3, $4, $5,
            $6, $7, $8, $9, $10
         ) RETURNING id",
    )
    .bind(format!("{:064x}", 101))
    .bind(a_js.id)
    .bind(a_js.sha256.trim())
    .bind(a_wasm.id)
    .bind(a_wasm.sha256.trim())
    .bind(a_dat.id)
    .bind(a_dat.sha256.trim())
    .bind(a_bios.id)
    .bind(a_bios.sha256.trim())
    .bind(sqlx::types::Json(prov))
    .fetch_one(&db.pool)
    .await
    .unwrap();

    let uid: i64 = sqlx::query_scalar(
        "INSERT INTO users (username, password_hash, role, status) VALUES ('fk_u', 'hash', 'user', 1) RETURNING id",
    )
    .fetch_one(&db.pool)
    .await
    .unwrap();

    let rom_id: i64 = sqlx::query_scalar(
        "INSERT INTO roms (user_id, title, platform, file_name, file_path, file_size, is_public, set_name_normalized)
         VALUES ($1, 'FK Test', 'arcade', 'fk.zip', $2, 16, FALSE, 'fktest')
         RETURNING id",
    )
    .bind(uid)
    .bind(&a_arch.file_path)
    .fetch_one(&db.pool)
    .await
    .unwrap();

    let build_id: i64 = sqlx::query_scalar(
        "INSERT INTO rom_builds (
            rom_id, core_artifact_id, archive_asset_id, archive_sha256,
            content_manifest_sha256, build_fingerprint, static_status, archive_layout
         ) VALUES ($1, $2, $3, $4, $5, $6, 'complete', 'standalone')
         RETURNING id",
    )
    .bind(rom_id)
    .bind(core_id)
    .bind(a_arch.id)
    .bind(a_arch.sha256.trim())
    .bind(format!("{:064x}", 102))
    .bind(format!("{:064x}", 103))
    .fetch_one(&db.pool)
    .await
    .unwrap();

    sqlx::query(
        "INSERT INTO rom_asset_refs (rom_id, asset_id, match_kind) VALUES ($1, $2, 'exact')",
    )
    .bind(rom_id)
    .bind(a_thumb.id)
    .execute(&db.pool)
    .await
    .unwrap();

    sqlx::query(
        "INSERT INTO build_validation_runs (
            rom_build_id, browser_sha256, harness_version, core_artifact_fingerprint,
            policy_version, result, acceptance, accepted_at, log_asset_id, frame_asset_id
         ) VALUES ($1, $2, 'h1', $3, 'p1', 'passed', 'accepted', NOW(), $4, $5)",
    )
    .bind(build_id)
    .bind(format!("{:064x}", 104))
    .bind(format!("{:064x}", 101))
    .bind(a_log.id)
    .bind(a_frame.id)
    .execute(&db.pool)
    .await
    .unwrap();

    for (label, asset_id, expected_count) in [
        ("core_artifacts.js_asset_id", a_js.id, 1),
        ("core_artifacts.wasm_asset_id", a_wasm.id, 1),
        ("core_artifacts.dat_asset_id", a_dat.id, 1),
        ("core_artifacts.bios_asset_id", a_bios.id, 1),
        (
            "core_artifacts.provenance_json.bios.members",
            a_bios_member.id,
            1,
        ),
        ("rom_builds.archive_asset_id", a_arch.id, 1),
        ("rom_asset_refs.asset_id", a_thumb.id, 1),
        ("build_validation_runs.log_asset_id", a_log.id, 1),
        ("build_validation_runs.frame_asset_id", a_frame.id, 1),
        ("unused", a_unused.id, 0),
    ] {
        let got = count_asset_references(&db.pool, asset_id).await.unwrap();
        assert_eq!(got, expected_count, "reference count mismatch for {label}");
    }

    db.cleanup().await;
}

#[tokio::test]
async fn s3_gc_lists_paginated_orphans_respects_dedup_touch_and_fails_closed_without_mtime() {
    use axum::{
        Router,
        body::Body,
        extract::{Path as AxumPath, Query as AxumQuery, State as AxumState},
        http::{HeaderMap, HeaderValue, Method, StatusCode, header},
        response::Response,
        routing::any,
    };
    use std::collections::BTreeMap;
    use std::sync::Arc;
    use tokio::sync::Mutex;

    #[derive(Clone)]
    struct MockObj {
        body: Bytes,
        content_type: String,
        last_modified: Option<chrono::DateTime<chrono::Utc>>,
        omit_last_modified_in_list: bool,
        touched_count: u64,
    }

    #[derive(Clone, Default)]
    struct MockS3State {
        objects: Arc<Mutex<BTreeMap<String, MockObj>>>,
        list_pages_served: Arc<Mutex<u64>>,
        fail_copy_object: Arc<Mutex<bool>>,
    }

    fn xml_escape(s: &str) -> String {
        s.replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;")
    }

    async fn mock_s3_bucket(
        AxumState(st): AxumState<MockS3State>,
        AxumQuery(params): AxumQuery<BTreeMap<String, String>>,
    ) -> Response {
        let prefix = params.get("prefix").map(String::as_str).unwrap_or("");
        let token = params
            .get("continuation-token")
            .and_then(|t| t.parse::<usize>().ok())
            .unwrap_or(0);
        let page_size = 2usize;

        let map = st.objects.lock().await;
        let matching: Vec<(String, MockObj)> = map
            .iter()
            .filter(|(k, _)| k.starts_with(prefix))
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        drop(map);

        *st.list_pages_served.lock().await += 1;
        let start = token.min(matching.len());
        let end = (start + page_size).min(matching.len());
        let is_truncated = end < matching.len();

        let mut xml = String::from(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?><ListBucketResult xmlns=\"http://s3.amazonaws.com/doc/2006-03-01/\">",
        );
        xml.push_str(&format!("<IsTruncated>{is_truncated}</IsTruncated>"));
        if is_truncated {
            xml.push_str(&format!(
                "<NextContinuationToken>{end}</NextContinuationToken>"
            ));
        }
        for (k, o) in &matching[start..end] {
            xml.push_str("<Contents>");
            xml.push_str(&format!("<Key>{}</Key>", xml_escape(k)));
            if !o.omit_last_modified_in_list
                && let Some(lm) = o.last_modified
            {
                xml.push_str(&format!(
                    "<LastModified>{}</LastModified>",
                    lm.to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
                ));
            }
            xml.push_str(&format!("<Size>{}</Size>", o.body.len()));
            xml.push_str("</Contents>");
        }
        xml.push_str("</ListBucketResult>");

        Response::builder()
            .status(StatusCode::OK)
            .header(header::CONTENT_TYPE, "application/xml")
            .body(Body::from(xml))
            .unwrap()
    }

    async fn mock_s3_object(
        AxumState(st): AxumState<MockS3State>,
        AxumPath((_bucket, key)): AxumPath<(String, String)>,
        method: Method,
        headers: HeaderMap,
        body: axum::body::Bytes,
    ) -> Response {
        match method {
            Method::HEAD => {
                let map = st.objects.lock().await;
                let Some(obj) = map.get(&key) else {
                    return Response::builder()
                        .status(StatusCode::NOT_FOUND)
                        .body(Body::empty())
                        .unwrap();
                };
                let mut builder = Response::builder()
                    .status(StatusCode::OK)
                    .header(header::CONTENT_LENGTH, obj.body.len().to_string())
                    .header(header::CONTENT_TYPE, obj.content_type.clone());
                if let Some(lm) = obj.last_modified {
                    builder = builder.header(header::LAST_MODIFIED, lm.to_rfc2822());
                }
                builder.body(Body::empty()).unwrap()
            }
            Method::PUT => {
                if headers.get("x-amz-copy-source").is_some() {
                    if *st.fail_copy_object.lock().await {
                        return Response::builder()
                            .status(StatusCode::NOT_IMPLEMENTED)
                            .body(Body::from("CopyObject unsupported"))
                            .unwrap();
                    }
                    let mut map = st.objects.lock().await;
                    let Some(obj) = map.get_mut(&key) else {
                        return Response::builder()
                            .status(StatusCode::NOT_FOUND)
                            .body(Body::empty())
                            .unwrap();
                    };
                    if let Some(ct) = headers
                        .get(header::CONTENT_TYPE)
                        .and_then(|v| v.to_str().ok())
                    {
                        obj.content_type = ct.to_string();
                    }
                    obj.last_modified = Some(chrono::Utc::now());
                    obj.touched_count += 1;
                    return Response::builder()
                        .status(StatusCode::OK)
                        .header(header::CONTENT_TYPE, "application/xml")
                        .body(Body::from("<CopyObjectResult/>"))
                        .unwrap();
                }
                let ct = headers
                    .get(header::CONTENT_TYPE)
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("application/octet-stream")
                    .to_string();
                let mut map = st.objects.lock().await;
                map.insert(
                    key,
                    MockObj {
                        body,
                        content_type: ct,
                        last_modified: Some(chrono::Utc::now()),
                        omit_last_modified_in_list: false,
                        touched_count: 0,
                    },
                );
                Response::builder()
                    .status(StatusCode::OK)
                    .body(Body::empty())
                    .unwrap()
            }
            Method::GET => {
                let map = st.objects.lock().await;
                let Some(obj) = map.get(&key) else {
                    return Response::builder()
                        .status(StatusCode::NOT_FOUND)
                        .body(Body::empty())
                        .unwrap();
                };
                Response::builder()
                    .status(StatusCode::OK)
                    .header(header::CONTENT_LENGTH, obj.body.len().to_string())
                    .header(header::CONTENT_TYPE, obj.content_type.clone())
                    .body(Body::from(obj.body.clone()))
                    .unwrap()
            }
            Method::DELETE => {
                st.objects.lock().await.remove(&key);
                Response::builder()
                    .status(StatusCode::NO_CONTENT)
                    .header("x-mock", HeaderValue::from_static("1"))
                    .body(Body::empty())
                    .unwrap()
            }
            _ => Response::builder()
                .status(StatusCode::METHOD_NOT_ALLOWED)
                .body(Body::empty())
                .unwrap(),
        }
    }

    let s3_state = MockS3State::default();
    let app = Router::new()
        .route("/test-bucket", any(mock_s3_bucket))
        .route("/{bucket}/{*key}", any(mock_s3_object))
        .with_state(s3_state.clone());

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let srv = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let staging = TempDir::new().unwrap();
    let store = S3BlobStore::with_temp_dir(
        S3Config {
            endpoint: format!("http://{addr}"),
            region: "us-east-1".to_string(),
            bucket: "test-bucket".to_string(),
            access_key: "ak".to_string(),
            secret_key: "sk".to_string(),
            public_base_url: None,
            presign_ttl_secs: 600,
            force_path_style: true,
        },
        staging.path(),
    )
    .unwrap();

    let db = IsolatedTestDb::create().await;
    run_migrations(&db.pool).await.unwrap();

    let make_blob = |tag: &[u8]| {
        let b = Bytes::copy_from_slice(tag);
        let sha = pa_core::canonical::sha256_hex(&b);
        let key = pa_storage::cas_key_for_sha256(&sha).unwrap();
        (b, sha, key)
    };
    let (b1, _sha1, k1) = make_blob(b"s3-old-orphan-1");
    let (b2, _sha2, k2) = make_blob(b"s3-old-orphan-2");
    let (b3, _sha3, k3) = make_blob(b"s3-touched-orphan");
    let (b4, _sha4, k4) = make_blob(b"s3-missing-head-mtime");
    let (b5, _sha5, k5) = make_blob(b"s3-missing-list-mtime");
    let (b6, sha6, k6) = make_blob(b"s3-concurrent-active");

    for b in [&b1, &b2, &b3, &b4, &b5] {
        store
            .put_cas_bytes(b.clone(), None, Some("application/octet-stream"))
            .await
            .unwrap();
    }

    let three_hours_ago = chrono::Utc::now() - chrono::Duration::hours(3);
    {
        let mut map = s3_state.objects.lock().await;
        for k in [&k1, &k2, &k3, &k5] {
            map.get_mut(k).unwrap().last_modified = Some(three_hours_ago);
        }
        map.get_mut(&k4).unwrap().last_modified = None;
        map.get_mut(&k5).unwrap().omit_last_modified_in_list = true;
    }

    // Dedup hit on k3 must call CopyObject and refresh Last-Modified (and preserve content-type)
    store
        .put_cas_bytes(b3.clone(), None, Some("application/octet-stream"))
        .await
        .unwrap();
    {
        let map = s3_state.objects.lock().await;
        let obj3 = map.get(&k3).unwrap();
        assert_eq!(
            obj3.touched_count, 1,
            "dedup hit must refresh S3 object mtime via CopyObject"
        );
        assert_eq!(obj3.content_type, "application/octet-stream");
    }

    // Verify paginated listing spans multiple pages (page_size = 2)
    let listed = store.list_cas_files().await.unwrap();
    assert!(
        *s3_state.list_pages_served.lock().await >= 2,
        "ListObjectsV2 must paginate across multiple pages"
    );
    assert_eq!(
        listed.len(),
        3,
        "entries without LastModified must be skipped, got {listed:?}"
    );

    // Run GC concurrently with uploading + registering b6 under asset advisory lock
    let store_upload = store.clone();
    let pool_upload = db.pool.clone();
    let k6_upload = k6.clone();
    let sha6_upload = sha6.clone();
    let b6_upload = b6.clone();
    let upload_task = tokio::spawn(async move {
        let mut tx = pool_upload.begin().await.unwrap();
        pa_storage::gc::lock_asset_xact(&mut *tx, &sha6_upload)
            .await
            .unwrap();
        store_upload
            .put_cas_bytes(b6_upload.clone(), None, Some("application/octet-stream"))
            .await
            .unwrap();
        ensure_asset_record(
            &mut *tx,
            "rom_archive",
            "s3",
            &k6_upload,
            Some("application/octet-stream"),
            b6_upload.len() as i64,
            &sha6_upload,
        )
        .await
        .unwrap();
        tx.commit().await.unwrap();
    });

    let gc_task = tokio::spawn({
        let pool_gc = db.pool.clone();
        let store_gc = store.clone();
        async move {
            pa_storage::gc::run_gc(
                &pool_gc,
                &store_gc,
                &pa_storage::gc::GcOptions {
                    grace_period: std::time::Duration::from_secs(3600),
                    dry_run: false,
                },
            )
            .await
            .unwrap()
        }
    });

    upload_task.await.unwrap();
    let report = gc_task.await.unwrap();
    assert_eq!(
        report.deleted_orphan_cas_files, 2,
        "expected exactly 2 expired orphans deleted, report={report:?}"
    );

    let map = s3_state.objects.lock().await;
    assert!(!map.contains_key(&k1), "expired orphan 1 must be deleted");
    assert!(!map.contains_key(&k2), "expired orphan 2 must be deleted");
    assert!(
        map.contains_key(&k3),
        "dedup-touched orphan must be preserved"
    );
    assert!(
        map.contains_key(&k4),
        "orphan without HEAD Last-Modified must NOT be deleted"
    );
    assert!(
        map.contains_key(&k5),
        "orphan without LIST LastModified must NOT be deleted"
    );
    assert!(
        map.contains_key(&k6),
        "concurrently uploaded active asset must be preserved"
    );
    drop(map);

    // Phase 2 fail-closed check: unreferenced DB asset without S3 Last-Modified must NOT be deleted
    let (b7, sha7, k7) = make_blob(b"s3-db-asset-no-mtime");
    store
        .put_cas_bytes(b7.clone(), None, Some("application/octet-stream"))
        .await
        .unwrap();
    s3_state
        .objects
        .lock()
        .await
        .get_mut(&k7)
        .unwrap()
        .last_modified = None;
    let a7 = ensure_asset_record(
        &db.pool,
        "rom_archive",
        "s3",
        &k7,
        Some("application/octet-stream"),
        b7.len() as i64,
        &sha7,
    )
    .await
    .unwrap();
    sqlx::query("UPDATE assets SET created_at = NOW() - INTERVAL '3 hours' WHERE id = $1")
        .bind(a7.id)
        .execute(&db.pool)
        .await
        .unwrap();
    let report2 = pa_storage::gc::run_gc(
        &db.pool,
        &store,
        &pa_storage::gc::GcOptions {
            grace_period: std::time::Duration::from_secs(3600),
            dry_run: false,
        },
    )
    .await
    .unwrap();
    assert_eq!(
        report2.deleted_db_assets, 0,
        "must NOT delete DB asset when S3 mtime is unavailable"
    );
    assert!(s3_state.objects.lock().await.contains_key(&k7));

    srv.abort();
    db.cleanup().await;
}
