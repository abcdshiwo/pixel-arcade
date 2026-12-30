use std::sync::Arc;

use axum::Router;
use axum::extract::DefaultBodyLimit;
use http::{StatusCode, header};
use pa_server::auth::create_session;
use pa_server::config::ServerConfig;
use pa_server::routes::roms_list::backfill_search_text;
use pa_server::state::{AppState, AuthenticatedUser};
use pa_storage::{
    BlobStore, LocalFsBlobStore, connect_pool, hash_password, run_migrations, seed_builtin_cores,
};
use rand::RngCore;
use reqwest::multipart::{Form, Part};
use serde_json::{Value, json};
use sqlx::PgPool;
use tempfile::TempDir;
use url::Url;

struct ListTestHarness {
    admin_pg_url: String,
    db_name: String,
    _temp_dir: TempDir,
    state: AppState,
    base_url: String,
    client: reqwest::Client,
    server_handle: tokio::task::JoinHandle<()>,
}

impl ListTestHarness {
    async fn start() -> Self {
        let admin_pg_url = std::env::var("PA_TEST_PG_ADMIN_URL")
            .or_else(|_| std::env::var("TEST_DATABASE_URL"))
            .unwrap_or_else(|_| "postgres://postgres@127.0.0.1:25432/postgres".to_string());

        let mut rnd = [0u8; 8];
        rand::thread_rng().fill_bytes(&mut rnd);
        let db_name = format!("pa_lst_{}", hex::encode(rnd));

        let admin_pool = connect_pool(&admin_pg_url, 2).await.unwrap();
        sqlx::query(&format!("CREATE DATABASE {db_name}"))
            .execute(&admin_pool)
            .await
            .unwrap();
        admin_pool.close().await;

        let mut parsed = Url::parse(&admin_pg_url).unwrap();
        parsed.set_path(&format!("/{db_name}"));
        let pool = connect_pool(parsed.as_str(), 8).await.unwrap();
        run_migrations(&pool).await.unwrap();

        let temp_dir = TempDir::new().unwrap();
        let asset_root = temp_dir.path().join("assets");
        let saves_dir = temp_dir.path().join("saves");
        let cores_dir = temp_dir.path().join("cores");
        let bios_dir = temp_dir.path().join("bios");
        std::fs::create_dir_all(&cores_dir).unwrap();
        std::fs::create_dir_all(&bios_dir).unwrap();

        std::fs::write(cores_dir.join("fceumm.js"), b"console.log('fceumm');").unwrap();
        std::fs::write(cores_dir.join("fceumm.wasm"), b"\0asm\x01\0\0\0fceumm").unwrap();
        std::fs::write(cores_dir.join("fbneo.js"), b"console.log('fbneo');").unwrap();
        std::fs::write(cores_dir.join("fbneo.wasm"), b"\0asm\x01\0\0\0fbneo").unwrap();
        std::fs::write(cores_dir.join("fbalpha2012.js"), b"console.log('fba');").unwrap();
        std::fs::write(
            cores_dir.join("fbalpha2012.wasm"),
            b"\0asm\x01\0\0\0fba2012",
        )
        .unwrap();

        let local_store = LocalFsBlobStore::with_saves_dir(&asset_root, &saves_dir);
        seed_builtin_cores(&pool, &local_store, &cores_dir, &bios_dir)
            .await
            .unwrap();

        let cfg = ServerConfig {
            database_url: parsed.to_string(),
            asset_root,
            saves_dir,
            cores_dir,
            bios_dir,
            max_upload_bytes: 16 * 1024 * 1024,
            rate_limit_upload_per_min: 0,
            ..ServerConfig::default()
        };

        let blob_store: Arc<dyn BlobStore> = Arc::new(local_store);
        let state = AppState::new(cfg, pool, blob_store);

        let app = Router::new()
            .merge(pa_server::routes::roms_list::router())
            .merge(pa_server::routes::roms_builds::router())
            .layer(DefaultBodyLimit::max(20 * 1024 * 1024))
            .with_state(state.clone());

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server_handle = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        Self {
            admin_pg_url,
            db_name,
            _temp_dir: temp_dir,
            state,
            base_url: format!("http://{addr}"),
            client: reqwest::Client::new(),
            server_handle,
        }
    }

    fn pool(&self) -> &PgPool {
        self.state.pool()
    }

    async fn create_user(&self, username: &str, role: &str) -> (i64, String) {
        let pw_hash = hash_password("secret123".to_string()).await.unwrap();
        let (id,): (i64,) = sqlx::query_as(
            "INSERT INTO users (username, password_hash, role, status)
             VALUES ($1, $2, $3, 1)
             RETURNING id",
        )
        .bind(username)
        .bind(pw_hash)
        .bind(role)
        .fetch_one(self.pool())
        .await
        .unwrap();
        let u = AuthenticatedUser {
            id,
            username: username.to_string(),
            role: role.to_string(),
            quota_bytes: None,
            used_bytes: 0,
        };
        let (tok, _) = create_session(&self.state, &u, Some("127.0.0.1"), Some("test"))
            .await
            .unwrap();
        (id, format!("session={tok}"))
    }

    async fn enable_public_uploads(&self) {
        sqlx::query(
            "INSERT INTO settings (key, value, updated_at)
             VALUES ('allowUserPublicUpload', '1', NOW())
             ON CONFLICT (key) DO UPDATE SET value = '1', updated_at = NOW()",
        )
        .execute(self.pool())
        .await
        .unwrap();
        self.state.invalidate_settings_cache().await;
    }

    #[allow(clippy::too_many_arguments)]
    async fn upload(
        &self,
        cookie: &str,
        file_name: &str,
        payload: &[u8],
        platform: &str,
        title: &str,
        is_public: bool,
        parent_rom_id: Option<i64>,
    ) -> Value {
        let upload_bytes = if file_name.to_ascii_lowercase().ends_with(".zip") {
            let mut cursor = std::io::Cursor::new(Vec::new());
            {
                let mut writer = zip::ZipWriter::new(&mut cursor);
                let opts = zip::write::SimpleFileOptions::default()
                    .compression_method(zip::CompressionMethod::Stored);
                writer.start_file("rom.bin", opts).unwrap();
                std::io::Write::write_all(&mut writer, payload).unwrap();
                writer.finish().unwrap();
            }
            cursor.into_inner()
        } else {
            payload.to_vec()
        };
        let mut form = Form::new()
            .part(
                "file",
                Part::bytes(upload_bytes)
                    .file_name(file_name.to_string())
                    .mime_str("application/octet-stream")
                    .unwrap(),
            )
            .text("platform", platform.to_string())
            .text("title", title.to_string())
            .text("isPublic", if is_public { "true" } else { "false" });
        if let Some(pid) = parent_rom_id {
            form = form.text("parentRomId", pid.to_string());
        }
        let resp = self
            .client
            .post(format!("{}/api/roms/upload", self.base_url))
            .header(header::COOKIE, cookie)
            .multipart(form)
            .send()
            .await
            .unwrap();
        assert_eq!(
            resp.status(),
            StatusCode::OK,
            "upload failed for {file_name}"
        );
        resp.json().await.unwrap()
    }

    async fn cleanup(self) {
        self.server_handle.abort();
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

#[tokio::test]
async fn pagination_facets_sort_ids_and_compact_card_contract() {
    let h = ListTestHarness::start().await;
    h.enable_public_uploads().await;
    let (_uid, alice) = h.create_user("alice", "user").await;
    let (_aid, admin) = h.create_user("admin", "admin").await;

    let r_nes_z = h
        .upload(
            &alice,
            "zeta_nes.nes",
            b"NES\x1aZETA",
            "nes",
            "Zeta NES",
            true,
            None,
        )
        .await;
    let r_nes_a = h
        .upload(
            &alice,
            "alpha_nes.nes",
            b"NES\x1aALPHA",
            "nes",
            "Alpha NES",
            true,
            None,
        )
        .await;
    let r_arc_b = h
        .upload(
            &alice,
            "beta_arc.zip",
            b"PK\x03\x04BETA",
            "arcade",
            "Beta Arcade",
            true,
            None,
        )
        .await;
    let r_arc_priv = h
        .upload(
            &alice,
            "secret_arc.zip",
            b"PK\x03\x04SECRET",
            "arcade",
            "Secret Private",
            false,
            None,
        )
        .await;
    let r_arc_child = h
        .upload(
            &alice,
            "beta_hack.zip",
            b"PK\x03\x04HACK",
            "arcade",
            "Beta Child Hack",
            true,
            Some(r_arc_b["id"].as_i64().unwrap()),
        )
        .await;

    let id_nes_z = r_nes_z["id"].as_i64().unwrap();
    let id_nes_a = r_nes_a["id"].as_i64().unwrap();
    let id_arc_b = r_arc_b["id"].as_i64().unwrap();
    let id_arc_priv = r_arc_priv["id"].as_i64().unwrap();
    let id_arc_child = r_arc_child["id"].as_i64().unwrap();

    // 1. Default page=1 limit=2 -> only 3 root public games (child folded, private hidden)
    let p1: Value = h
        .client
        .get(format!("{}/api/roms/public?page=1&limit=2", h.base_url))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(p1["total"], json!(3));
    assert_eq!(p1["page"], json!(1));
    assert_eq!(p1["limit"], json!(2));
    assert_eq!(p1["hasMore"], json!(true));
    assert_eq!(p1["roms"].as_array().unwrap().len(), 2);
    // Card view omits activeBuild and exposes activeBuildId + canNetplay + localizedTitle
    let first = &p1["roms"][0];
    assert!(first.get("activeBuild").is_none());
    assert_eq!(first["activeBuildId"], first["buildId"]);
    assert_eq!(first["canNetplay"], json!(true));
    assert!(first.get("localizedTitle").is_some());
    assert_eq!(first["localizedTitle"], Value::Null);

    // 2. Page 2
    let p2: Value = h
        .client
        .get(format!("{}/api/roms/public?page=2&limit=2", h.base_url))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(p2["total"], json!(3));
    assert_eq!(p2["page"], json!(2));
    assert_eq!(p2["hasMore"], json!(false));
    assert_eq!(p2["roms"].as_array().unwrap().len(), 1);

    // 3. Limit clamped to 100 and page clamped to 1
    let clamped: Value = h
        .client
        .get(format!("{}/api/roms/public?page=0&limit=999", h.base_url))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(clamped["page"], json!(1));
    assert_eq!(clamped["limit"], json!(100));

    // 4. sort=name
    let by_name: Value = h
        .client
        .get(format!("{}/api/roms/public?sort=name", h.base_url))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let name_ids: Vec<i64> = by_name["roms"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["id"].as_i64().unwrap())
        .collect();
    assert_eq!(name_ids, vec![id_nes_a, id_arc_b, id_nes_z]);

    // 5. core= + facets=1 (facets MUST only be affected by q, not platform or core!)
    let filtered_facets: Value = h
        .client
        .get(format!(
            "{}/api/roms/public?platform=arcade&core=fbneo&facets=1",
            h.base_url
        ))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(filtered_facets["total"], json!(1));
    assert_eq!(filtered_facets["roms"][0]["id"], json!(id_arc_b));
    let plat_facets = filtered_facets["facets"]["platforms"].as_array().unwrap();
    assert_eq!(plat_facets.len(), 2); // nes:2 and arcade:1 even though platform=arcade
    let core_facets = filtered_facets["facets"]["cores"].as_array().unwrap();
    assert_eq!(core_facets.len(), 2); // fceumm:2 and fbneo:1 even though core=fbneo

    // facets with q=nes -> only nes/fceumm remain
    let q_facets: Value = h
        .client
        .get(format!("{}/api/roms/public?q=nes&facets=1", h.base_url))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        q_facets["facets"]["platforms"],
        json!([{ "id": "nes", "count": 2 }])
    );
    assert_eq!(
        q_facets["facets"]["cores"],
        json!([{ "name": "fceumm", "count": 2 }])
    );

    // 6. ?ids= preserves exact order, includes child variant, omits private & missing IDs
    let ids_res: Value = h
        .client
        .get(format!(
            "{}/api/roms/public?ids={id_arc_child},999999,{id_nes_z},{id_arc_priv},{id_nes_a},{id_arc_child}",
            h.base_url
        ))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let got_ids: Vec<i64> = ids_res["roms"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["id"].as_i64().unwrap())
        .collect();
    assert_eq!(got_ids, vec![id_arc_child, id_nes_z, id_nes_a]);
    assert_eq!(ids_res["total"], json!(3));
    assert_eq!(ids_res["hasMore"], json!(false));

    // 7. GET /api/roms/{id} returns full view WITH activeBuild
    let detail: Value = h
        .client
        .get(format!("{}/api/roms/{id_arc_b}", h.base_url))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(detail["activeBuild"].is_object());
    assert_eq!(detail["activeBuildId"], json!(detail["buildId"]));
    assert_eq!(detail["canNetplay"], json!(true));

    // 8. Favorite + trash + mine trashCount + admin pagination
    h.client
        .post(format!("{}/api/roms/{id_nes_a}/favorite", h.base_url))
        .header(header::COOKIE, &alice)
        .send()
        .await
        .unwrap();
    let favs: Value = h
        .client
        .get(format!("{}/api/roms/favorites?limit=1", h.base_url))
        .header(header::COOKIE, &alice)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(favs["total"], json!(1));
    assert_eq!(favs["hasMore"], json!(false));
    assert_eq!(favs["roms"][0]["id"], json!(id_nes_a));

    // Trash private rom -> mine trashCount == 1
    h.client
        .delete(format!("{}/api/roms/{id_arc_priv}", h.base_url))
        .header(header::COOKIE, &alice)
        .send()
        .await
        .unwrap();

    let mine: Value = h
        .client
        .get(format!("{}/api/roms/mine?page=1&limit=2", h.base_url))
        .header(header::COOKIE, &alice)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(mine["total"], json!(4)); // 3 roots + 1 child still active
    assert_eq!(mine["hasMore"], json!(true));
    assert_eq!(mine["trashCount"], json!(1));

    let trash: Value = h
        .client
        .get(format!("{}/api/roms/trash?page=1&limit=10", h.base_url))
        .header(header::COOKIE, &alice)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(trash["total"], json!(1));
    assert_eq!(trash["hasMore"], json!(false));
    assert_eq!(trash["roms"][0]["id"], json!(id_arc_priv));

    let admin_roms: Value = h
        .client
        .get(format!("{}/api/admin/roms?page=1&limit=2", h.base_url))
        .header(header::COOKIE, &admin)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(admin_roms["total"], json!(4));
    assert_eq!(admin_roms["hasMore"], json!(true));
    assert_eq!(admin_roms["roms"].as_array().unwrap().len(), 2);

    // 9. Trashing parent hides orphan child from normal public browse
    h.client
        .delete(format!("{}/api/roms/{id_arc_b}", h.base_url))
        .header(header::COOKIE, &alice)
        .send()
        .await
        .unwrap();
    let after_parent_trash: Value = h
        .client
        .get(format!("{}/api/roms/public", h.base_url))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let after_ids: Vec<i64> = after_parent_trash["roms"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["id"].as_i64().unwrap())
        .collect();
    assert!(!after_ids.contains(&id_arc_b));
    assert!(!after_ids.contains(&id_arc_child));

    // Orphan child's /versions omits private/trashed parentId for anonymous callers
    let orphan_versions: Value = h
        .client
        .get(format!("{}/api/roms/{id_arc_child}/versions", h.base_url))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(orphan_versions.get("parentId").is_none());
    assert_eq!(orphan_versions["versions"].as_array().unwrap().len(), 1);
    assert_eq!(orphan_versions["versions"][0]["id"], json!(id_arc_child));

    h.cleanup().await;
}

#[tokio::test]
async fn catalog_localized_title_search_backfill_literal_escaping_and_versions_privacy() {
    let h = ListTestHarness::start().await;
    h.enable_public_uploads().await;
    let (_uid, alice) = h.create_user("alice", "user").await;
    let (_bid, bob) = h.create_user("bob", "user").await;

    // Upload a game whose set_name hits embedded catalog for fbalpha2012:3wondersr1
    let w = h
        .upload(
            &alice,
            "3wondersr1.zip",
            b"PK\x03\x04THREE_WONDERS",
            "arcade",
            "Three Wonders (rev)",
            true,
            None,
        )
        .await;
    let w_id = w["id"].as_i64().unwrap();
    let w_build_id = w["buildId"].as_i64().unwrap();

    // Point its build at the fbalpha2012 core artifact and clear search_text to simulate pre-existing DB row
    sqlx::query(
        "UPDATE rom_builds
         SET core_artifact_id = (SELECT id FROM core_artifacts WHERE core_name = 'fbalpha2012' LIMIT 1)
         WHERE id = $1",
    )
    .bind(w_build_id)
    .execute(h.pool())
    .await
    .unwrap();
    sqlx::query("UPDATE roms SET search_text = NULL WHERE id = $1")
        .bind(w_id)
        .execute(h.pool())
        .await
        .unwrap();

    // Also upload ROMs with literal %, _, \ characters
    let pct = h
        .upload(
            &alice,
            "pct_game.nes",
            b"NES\x1aPCT",
            "nes",
            "100% Pure",
            true,
            None,
        )
        .await;
    let under = h
        .upload(
            &alice,
            "under_game.nes",
            b"NES\x1aUNDER",
            "nes",
            "A_B Special",
            true,
            None,
        )
        .await;
    let slash = h
        .upload(
            &alice,
            "slash_game.nes",
            b"NES\x1aSLASH",
            "nes",
            r"Path\Game",
            true,
            None,
        )
        .await;
    let priv_rom = h
        .upload(
            &alice,
            "priv_top.nes",
            b"NES\x1aPRIV",
            "nes",
            "Top Secret",
            false,
            None,
        )
        .await;
    let priv_id = priv_rom["id"].as_i64().unwrap();

    // Run startup backfill -> populates catalog Chinese/English/aliases for 3wondersr1
    let updated = backfill_search_text(h.pool()).await.unwrap();
    assert_eq!(updated, 1);

    // Search by Chinese catalog title, English catalog title, multi-token, and core name!
    for q in ["三奇迹", "Three Wonders", "三奇迹 3wonders", "fbalpha2012"] {
        let res: Value = h
            .client
            .get(format!("{}/api/roms/public", h.base_url))
            .query(&[("q", q)])
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(res["total"], json!(1), "expected 1 hit for q={q}");
        let card = &res["roms"][0];
        assert_eq!(card["id"], json!(w_id));
        assert!(
            card["localizedTitle"]["zh"]
                .as_str()
                .unwrap()
                .contains("三奇迹")
        );
        assert!(
            card["localizedTitle"]["en"]
                .as_str()
                .unwrap()
                .contains("Three Wonders")
        );
    }

    // Literal wildcard escaping for %, _, \
    let pct_res: Value = h
        .client
        .get(format!("{}/api/roms/public", h.base_url))
        .query(&[("q", "100%")])
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(pct_res["total"], json!(1));
    assert_eq!(pct_res["roms"][0]["id"], pct["id"]);

    let under_res: Value = h
        .client
        .get(format!("{}/api/roms/public", h.base_url))
        .query(&[("q", "A_B")])
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(under_res["total"], json!(1));
    assert_eq!(under_res["roms"][0]["id"], under["id"]);

    let slash_res: Value = h
        .client
        .get(format!("{}/api/roms/public", h.base_url))
        .query(&[("q", r"Path\Game")])
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(slash_res["total"], json!(1));
    assert_eq!(slash_res["roms"][0]["id"], slash["id"]);

    // /versions privacy: private ROM, nonexistent ROM, and trashed ROM produce identical empty response with no parentId
    let v_missing: Value = h
        .client
        .get(format!("{}/api/roms/999999/versions", h.base_url))
        .header(header::COOKIE, &bob)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let v_priv_anon: Value = h
        .client
        .get(format!("{}/api/roms/{priv_id}/versions", h.base_url))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let v_priv_bob: Value = h
        .client
        .get(format!("{}/api/roms/{priv_id}/versions", h.base_url))
        .header(header::COOKIE, &bob)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(v_missing, json!({ "versions": [] }));
    assert_eq!(v_priv_anon, v_missing);
    assert_eq!(v_priv_bob, v_missing);

    // Owner still sees their own private ROM in /versions
    let v_priv_owner: Value = h
        .client
        .get(format!("{}/api/roms/{priv_id}/versions", h.base_url))
        .header(header::COOKIE, &alice)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(v_priv_owner["parentId"], json!(priv_id));
    assert_eq!(v_priv_owner["versions"].as_array().unwrap().len(), 1);

    // Trigger consistency: inserting a batch_build_refs row on an unverified manual build
    // immediately removes it from /api/roms/public (without touching roms table directly).
    sqlx::query(
        "INSERT INTO import_batches (id, owner_user_id, cold_source_sha256, manifest_sha256, status)
         VALUES ('trg-batch-1', (SELECT user_id FROM roms WHERE id = $1), $2, $3, 'committed_private')",
    )
    .bind(w_id)
    .bind("a".repeat(64))
    .bind("b".repeat(64))
    .execute(h.pool())
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO batch_build_refs (import_batch_id, rom_build_id) VALUES ('trg-batch-1', $1)",
    )
    .bind(w_build_id)
    .execute(h.pool())
    .await
    .unwrap();
    let after_batch_ref: Value = h
        .client
        .get(format!("{}/api/roms/public", h.base_url))
        .query(&[("q", "三奇迹")])
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(after_batch_ref["total"], json!(0));

    // Deleting batch_build_refs restores visibility immediately.
    sqlx::query("DELETE FROM batch_build_refs WHERE rom_build_id = $1")
        .bind(w_build_id)
        .execute(h.pool())
        .await
        .unwrap();
    let after_batch_del: Value = h
        .client
        .get(format!("{}/api/roms/public", h.base_url))
        .query(&[("q", "三奇迹")])
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(after_batch_del["total"], json!(1));

    // Accepted failed validation run immediately removes ROM from public listing.
    sqlx::query(
        "INSERT INTO build_validation_runs (
            rom_build_id, browser_sha256, harness_version, core_artifact_fingerprint,
            result, acceptance, accepted_at, policy_version
         )
         VALUES ($1, $2, 'v1', (SELECT artifact_fingerprint FROM core_artifacts WHERE core_name = 'fbalpha2012' LIMIT 1), 'failed', 'accepted', NOW(), 'policy-v1')",
    )
    .bind(w_build_id)
    .bind("c".repeat(64))
    .execute(h.pool())
    .await
    .unwrap();
    let after_failed_val: Value = h
        .client
        .get(format!("{}/api/roms/public", h.base_url))
        .query(&[("q", "三奇迹")])
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(after_failed_val["total"], json!(0));

    h.cleanup().await;
}

#[tokio::test]
async fn admin_roms_status_filter_covers_active_trash_and_removed() {
    let h = ListTestHarness::start().await;
    let (_admin_id, admin_cookie) = h.create_user("admin_fx3", "admin").await;
    let (_alice_id, alice_cookie) = h.create_user("alice_fx3", "user").await;
    let (_bob_id, bob_cookie) = h.create_user("bob_fx3", "user").await;

    let active_rom = h
        .upload(
            &alice_cookie,
            "active_game.nes",
            b"NES\x1aACTIVE",
            "nes",
            "在架测试游戏",
            false,
            None,
        )
        .await;
    let active_id = active_rom["id"].as_i64().unwrap();

    let trashed_rom = h
        .upload(
            &alice_cookie,
            "trash_game.nes",
            b"NES\x1aTRASH",
            "nes",
            "爱丽丝回收站游戏",
            false,
            None,
        )
        .await;
    let trashed_id = trashed_rom["id"].as_i64().unwrap();

    let removed_rom = h
        .upload(
            &bob_cookie,
            "removed_game.nes",
            b"NES\x1aREMOVED",
            "nes",
            "鲍勃下架游戏",
            true,
            None,
        )
        .await;
    let removed_id = removed_rom["id"].as_i64().unwrap();

    // Alice soft-deletes her own game -> trash (removed_by_admin_at IS NULL)
    let del_own = h
        .client
        .delete(format!("{}/api/roms/{trashed_id}", h.base_url))
        .header(header::COOKIE, &alice_cookie)
        .send()
        .await
        .unwrap();
    assert_eq!(del_own.status(), StatusCode::OK);

    // Admin soft-deletes Bob's game -> removed (removed_by_admin_at IS NOT NULL)
    let del_other = h
        .client
        .delete(format!("{}/api/roms/{removed_id}", h.base_url))
        .header(header::COOKIE, &admin_cookie)
        .send()
        .await
        .unwrap();
    assert_eq!(del_other.status(), StatusCode::OK);

    // Default / active returns only active game
    let active_res: Value = h
        .client
        .get(format!("{}/api/admin/roms", h.base_url))
        .header(header::COOKIE, &admin_cookie)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(active_res["total"], json!(1));
    assert_eq!(active_res["roms"][0]["id"], json!(active_id));

    // status=trash returns Alice's self-trashed game (with owner), NOT Bob's admin-removed game
    let trash_res: Value = h
        .client
        .get(format!("{}/api/admin/roms?status=trash", h.base_url))
        .header(header::COOKIE, &admin_cookie)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(trash_res["total"], json!(1));
    assert_eq!(trash_res["roms"][0]["id"], json!(trashed_id));
    assert_eq!(
        trash_res["roms"][0]["owner"]["username"],
        json!("alice_fx3")
    );
    assert!(trash_res["roms"][0].get("removedByAdminAt").is_none());

    // status=removed returns Bob's admin-removed game (with owner and removedByAdminAt)
    let removed_res: Value = h
        .client
        .get(format!("{}/api/admin/roms?status=removed", h.base_url))
        .header(header::COOKIE, &admin_cookie)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(removed_res["total"], json!(1));
    assert_eq!(removed_res["roms"][0]["id"], json!(removed_id));
    assert_eq!(
        removed_res["roms"][0]["owner"]["username"],
        json!("bob_fx3")
    );
    assert!(
        removed_res["roms"][0]["removedByAdminAt"]
            .as_str()
            .is_some_and(|s| !s.is_empty())
    );

    // Invalid status returns 400 with Chinese message
    let bad_status = h
        .client
        .get(format!("{}/api/admin/roms?status=bogus", h.base_url))
        .header(header::COOKIE, &admin_cookie)
        .send()
        .await
        .unwrap();
    assert_eq!(bad_status.status(), StatusCode::BAD_REQUEST);
    let bad_json: Value = bad_status.json().await.unwrap();
    assert_eq!(bad_json["code"], json!("bad_request"));
    assert!(
        bad_json["error"]
            .as_str()
            .unwrap()
            .chars()
            .any(|c| ('\u{4e00}'..='\u{9fff}').contains(&c))
    );

    // Non-admin gets 403
    let non_admin = h
        .client
        .get(format!("{}/api/admin/roms?status=removed", h.base_url))
        .header(header::COOKIE, &alice_cookie)
        .send()
        .await
        .unwrap();
    assert_eq!(non_admin.status(), StatusCode::FORBIDDEN);

    // Admin can restore Bob's removed game -> disappears from removed, appears in active
    let restore = h
        .client
        .post(format!("{}/api/roms/{removed_id}/restore", h.base_url))
        .header(header::COOKIE, &admin_cookie)
        .send()
        .await
        .unwrap();
    assert_eq!(restore.status(), StatusCode::OK);

    let removed_after: Value = h
        .client
        .get(format!("{}/api/admin/roms?status=removed", h.base_url))
        .header(header::COOKIE, &admin_cookie)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(removed_after["total"], json!(0));

    // Admin can permanently delete Alice's trashed game -> disappears from trash
    let purge = h
        .client
        .delete(format!("{}/api/roms/{trashed_id}?permanent=1", h.base_url))
        .header(header::COOKIE, &admin_cookie)
        .send()
        .await
        .unwrap();
    assert_eq!(purge.status(), StatusCode::OK);

    let trash_after: Value = h
        .client
        .get(format!("{}/api/admin/roms?status=trash", h.base_url))
        .header(header::COOKIE, &admin_cookie)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(trash_after["total"], json!(0));

    h.cleanup().await;
}
