use std::sync::Arc;

use http::StatusCode;
use pa_core::titles::SEARCH_TEXT_VERSION;
use pa_server::auth::create_session;
use pa_server::build_app;
use pa_server::config::ServerConfig;
use pa_server::routes::roms_list::{backfill_search_text, backfill_search_text_batch};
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

struct PinyinTestHarness {
    admin_pg_url: String,
    db_name: String,
    _temp_dir: TempDir,
    state: AppState,
    base_url: String,
    client: reqwest::Client,
    server_handle: tokio::task::JoinHandle<()>,
}

impl PinyinTestHarness {
    async fn start() -> Self {
        let admin_pg_url = std::env::var("PA_TEST_PG_ADMIN_URL")
            .or_else(|_| std::env::var("TEST_DATABASE_URL"))
            .unwrap_or_else(|_| "postgres://postgres@127.0.0.1:25432/postgres".to_string());

        let mut rnd = [0u8; 8];
        rand::thread_rng().fill_bytes(&mut rnd);
        let db_name = format!("pa_py_{}", hex::encode(rnd));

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
            rate_limit_auth_per_min: 0,
            rate_limit_save_per_min: 0,
            ..ServerConfig::default()
        };

        let blob_store: Arc<dyn BlobStore> = Arc::new(local_store);
        let state = AppState::new(cfg, pool, blob_store);
        let app = build_app(state.clone());

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server_handle = tokio::spawn(async move {
            axum::serve(
                listener,
                app.into_make_service_with_connect_info::<std::net::SocketAddr>(),
            )
            .await
            .unwrap();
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

    async fn create_user(&self, username: &str, role: &str) -> (AuthenticatedUser, String) {
        let pw_hash = hash_password("TestPass1234!".to_string()).await.unwrap();
        let (id, uname, urole, used_bytes, quota_bytes): (i64, String, String, i64, Option<i64>) =
            sqlx::query_as(
                "INSERT INTO users (username, password_hash, role, quota_bytes)
                 VALUES ($1, $2, $3, 104857600)
                 RETURNING id, username, role, used_bytes, quota_bytes",
            )
            .bind(username)
            .bind(pw_hash)
            .bind(role)
            .fetch_one(self.pool())
            .await
            .unwrap();
        let user = AuthenticatedUser {
            id,
            username: uname,
            role: urole,
            used_bytes,
            quota_bytes,
        };
        let (token, _) = create_session(&self.state, &user, Some("127.0.0.1"), Some("test-agent"))
            .await
            .unwrap();
        (user, format!("session={token}"))
    }

    async fn upload(
        &self,
        cookie: &str,
        file_name: &str,
        bytes: &[u8],
        platform: &str,
        title: &str,
        is_public: bool,
    ) -> Value {
        let form = Form::new()
            .text("onConflict", "rename")
            .text("platform", platform.to_string())
            .text("title", title.to_string())
            .text("isPublic", if is_public { "1" } else { "0" })
            .part(
                "file",
                Part::bytes(bytes.to_vec()).file_name(file_name.to_string()),
            );
        let resp = self
            .client
            .post(format!("{}/api/roms/upload", self.base_url))
            .header("Cookie", cookie)
            .multipart(form)
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK, "upload failed for {title}");
        resp.json().await.unwrap()
    }
}

impl Drop for PinyinTestHarness {
    fn drop(&mut self) {
        self.server_handle.abort();
        let admin_url = self.admin_pg_url.clone();
        let db_name = self.db_name.clone();
        std::thread::spawn(move || {
            let rt = tokio::runtime::Runtime::new().unwrap();
            rt.block_on(async move {
                if let Ok(pool) = connect_pool(&admin_url, 1).await {
                    let _ = sqlx::query(&format!("DROP DATABASE IF EXISTS {db_name} WITH (FORCE)"))
                        .execute(&pool)
                        .await;
                    pool.close().await;
                }
            });
        })
        .join()
        .ok();
    }
}

#[tokio::test]
async fn pinyin_search_full_initials_spaced_polyphone_and_ranking() {
    let h = PinyinTestHarness::start().await;
    let (_admin, admin_cookie) = h.create_user("py_admin", "admin").await;

    let contra = h
        .upload(
            &admin_cookie,
            "contra_fc.nes",
            b"NES\x1aCONTRA",
            "nes",
            "魂斗罗",
            true,
        )
        .await;
    let contra_id = contra["id"].as_i64().unwrap();

    let hdl_direct = h
        .upload(
            &admin_cookie,
            "hdl_direct.nes",
            b"NES\x1aHDLDIRECT",
            "nes",
            "HDL Fighter",
            true,
        )
        .await;
    let hdl_direct_id = hdl_direct["id"].as_i64().unwrap();

    let kof97 = h
        .upload(
            &admin_cookie,
            "kof_demo.nes",
            b"NES\x1aKOF97",
            "nes",
            "拳皇97",
            true,
        )
        .await;
    let kof97_id = kof97["id"].as_i64().unwrap();

    let emocheng = h
        .upload(
            &admin_cookie,
            "castlevania.nes",
            b"NES\x1aCV",
            "nes",
            "恶魔城",
            true,
        )
        .await;
    let emocheng_id = emocheng["id"].as_i64().unwrap();

    let metal_max = h
        .upload(
            &admin_cookie,
            "metalmax.nes",
            b"NES\x1aMM",
            "nes",
            "重装机兵",
            true,
        )
        .await;
    let metal_max_id = metal_max["id"].as_i64().unwrap();

    let ninja = h
        .upload(
            &admin_cookie,
            "ninja.nes",
            b"NES\x1aNG",
            "nes",
            "忍者龙剑传",
            true,
        )
        .await;
    let ninja_id = ninja["id"].as_i64().unwrap();

    let bawang = h
        .upload(
            &admin_cookie,
            "bw_demo.nes",
            b"NES\x1aBW",
            "nes",
            "霸王大陆",
            true,
        )
        .await;
    let bawang_id = bawang["id"].as_i64().unwrap();

    // Verify full pinyin, initials, spaced pinyin (including 1-char syllable `e`), digits, polyphones
    let cases = [
        ("hundouluo", contra_id),
        ("hun dou luo", contra_id),
        ("hdl", hdl_direct_id), // direct title hit MUST rank before 魂斗罗!
        ("quanhuang97", kof97_id),
        ("quan huang 97", kof97_id),
        ("qh97", kof97_id),
        ("emocheng", emocheng_id),
        ("e mo cheng", emocheng_id),
        ("zhongzhuangjibing", metal_max_id),
        ("chongzhuangjibing", metal_max_id),
        ("zzjb", metal_max_id),
        ("czjb", metal_max_id),
        ("renzhelongjianzhuan", ninja_id),
        ("renzhelongjianchuan", ninja_id),
        ("rzljz", ninja_id),
        ("rzljc", ninja_id),
    ];

    for (q, expected_first) in cases {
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
        let roms = res["roms"].as_array().unwrap();
        assert!(!roms.is_empty(), "expected hits for q={q}");
        assert_eq!(
            roms[0]["id"].as_i64().unwrap(),
            expected_first,
            "expected id={expected_first} first for q={q}, got {roms:?}"
        );
    }

    // For q=hdl, both HDL Fighter (index 0) and 魂斗罗 (index 1) must be returned
    let hdl_res: Value = h
        .client
        .get(format!("{}/api/roms/public", h.base_url))
        .query(&[("q", "hdl")])
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let hdl_ids: Vec<i64> = hdl_res["roms"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["id"].as_i64().unwrap())
        .collect();
    assert_eq!(hdl_ids, vec![hdl_direct_id, contra_id]);

    // Single ASCII letter must NOT match pinyin or initials (`q` must not match 拳皇97, `h` must not match 魂斗罗)
    let q_res: Value = h
        .client
        .get(format!("{}/api/roms/public", h.base_url))
        .query(&[("q", "q")])
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let q_ids: Vec<i64> = q_res["roms"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["id"].as_i64().unwrap())
        .collect();
    assert!(
        !q_ids.contains(&kof97_id),
        "single letter `q` must not match 拳皇97 via pinyin/initials"
    );

    let z_res: Value = h
        .client
        .get(format!("{}/api/roms/public", h.base_url))
        .query(&[("q", "z")])
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let z_ids: Vec<i64> = z_res["roms"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["id"].as_i64().unwrap())
        .collect();
    assert!(
        !z_ids.contains(&metal_max_id),
        "single letter `z` must not match 重装机兵 via pinyin/initials"
    );
    assert!(!z_ids.contains(&bawang_id));

    // Rename updates search corpus (old pinyin stops matching, new pinyin matches)
    let patch_resp = h
        .client
        .patch(format!("{}/api/roms/{}", h.base_url, bawang_id))
        .header("Cookie", &admin_cookie)
        .json(&json!({ "title": "双截龙2" }))
        .send()
        .await
        .unwrap();
    assert_eq!(patch_resp.status(), StatusCode::OK);

    let old_py: Value = h
        .client
        .get(format!("{}/api/roms/public", h.base_url))
        .query(&[("q", "bawangdalu")])
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(old_py["total"], json!(0));

    let new_py: Value = h
        .client
        .get(format!("{}/api/roms/public", h.base_url))
        .query(&[("q", "sjl2")])
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(new_py["total"], json!(1));
    assert_eq!(new_py["roms"][0]["id"], json!(bawang_id));
}

#[tokio::test]
async fn pinyin_search_works_in_mine_favorites_trash_admin_saves_and_rooms() {
    let h = PinyinTestHarness::start().await;
    let (_admin, admin_cookie) = h.create_user("py_mgr", "admin").await;

    let g = h
        .upload(
            &admin_cookie,
            "super_c.nes",
            b"NES\x1aSUPERC",
            "nes",
            "超级魂斗罗",
            true,
        )
        .await;
    let gid = g["id"].as_i64().unwrap();
    let bid = g["buildId"].as_i64().unwrap();

    // Favorite it
    let fav_resp = h
        .client
        .post(format!("{}/api/roms/{}/favorite", h.base_url, gid))
        .header("Cookie", &admin_cookie)
        .send()
        .await
        .unwrap();
    assert_eq!(fav_resp.status(), StatusCode::OK);

    // Upload a save
    let save_resp = h
        .client
        .post(format!(
            "{}/api/saves/{}?buildId={}&slot=0&baseRevision=0",
            h.base_url, gid, bid
        ))
        .header("Cookie", &admin_cookie)
        .body(b"save-bytes-123".to_vec())
        .send()
        .await
        .unwrap();
    assert_eq!(save_resp.status(), StatusCode::OK);

    // Create a room
    let room_resp = h
        .client
        .post(format!("{}/api/rooms", h.base_url))
        .header("Cookie", &admin_cookie)
        .json(&json!({ "name": "一起玩", "romId": gid, "isPublic": true }))
        .send()
        .await
        .unwrap();
    assert_eq!(room_resp.status(), StatusCode::OK);

    // Mine / Favorites / Admin ROMs / Saves / Admin Rooms all hit by pinyin!
    for (path, array_key) in [
        ("/api/roms/mine?q=chaojihundouluo", "roms"),
        ("/api/roms/mine?q=cjhdl", "roms"),
        ("/api/roms/favorites?q=cjhdl", "roms"),
        ("/api/admin/roms?q=cjhdl", "roms"),
        ("/api/saves/mine?q=cjhdl", "saves"),
        ("/api/admin/rooms?q=cjhdl", "rooms"),
    ] {
        let res: Value = h
            .client
            .get(format!("{}{path}", h.base_url))
            .header("Cookie", &admin_cookie)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(
            res["total"],
            json!(1),
            "expected 1 result on {path}, got {res}"
        );
        assert_eq!(res[array_key].as_array().unwrap().len(), 1);
    }

    // Soft delete -> Trash search by pinyin
    let del_resp = h
        .client
        .delete(format!("{}/api/roms/{}", h.base_url, gid))
        .header("Cookie", &admin_cookie)
        .send()
        .await
        .unwrap();
    assert_eq!(del_resp.status(), StatusCode::OK);

    let trash_res: Value = h
        .client
        .get(format!("{}/api/roms/trash?q=chaojihundouluo", h.base_url))
        .header("Cookie", &admin_cookie)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(trash_res["total"], json!(1));
}

#[tokio::test]
async fn versioned_backfill_updates_old_rows_once_and_only_once() {
    let h = PinyinTestHarness::start().await;
    let (_admin, admin_cookie) = h.create_user("py_mig", "admin").await;

    let g1 = h
        .upload(
            &admin_cookie,
            "m1.nes",
            b"NES\x1aM1",
            "nes",
            "赤色要塞",
            true,
        )
        .await;
    let g2 = h
        .upload(
            &admin_cookie,
            "m2.nes",
            b"NES\x1aM2",
            "nes",
            "绿色兵团",
            true,
        )
        .await;
    let id1 = g1["id"].as_i64().unwrap();
    let id2 = g2["id"].as_i64().unwrap();

    // Simulate pre-0007 legacy rows with old search_text and version=0
    sqlx::query(
        "UPDATE roms
         SET search_text = 'legacy_only', search_base_text = NULL, search_initials = NULL, search_text_version = 0
         WHERE id = ANY($1)",
    )
    .bind(vec![id1, id2])
    .execute(h.pool())
    .await
    .unwrap();

    // Before backfill, pinyin search misses
    let before: Value = h
        .client
        .get(format!("{}/api/roms/public?q=chiseyaosai", h.base_url))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(before["total"], json!(0));

    // Bounded batch size = 1 updates exactly 1 row
    let batch1 = backfill_search_text_batch(h.pool(), 1).await.unwrap();
    assert_eq!(batch1, 1);

    // Full backfill finishes the remaining 1 row
    let rest = backfill_search_text(h.pool()).await.unwrap();
    assert_eq!(rest, 1);

    // Running backfill again updates 0 rows (recomputed once and only once!)
    let again = backfill_search_text(h.pool()).await.unwrap();
    assert_eq!(again, 0);

    // Verify DB version column
    let versions: Vec<i16> =
        sqlx::query_scalar("SELECT search_text_version FROM roms WHERE id = ANY($1)")
            .bind(vec![id1, id2])
            .fetch_all(h.pool())
            .await
            .unwrap();
    assert_eq!(versions, vec![SEARCH_TEXT_VERSION, SEARCH_TEXT_VERSION]);

    // After backfill, both hit by pinyin & initials
    for q in ["chiseyaosai", "csys", "lvsebingtuan", "lsbt"] {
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
    }
}
