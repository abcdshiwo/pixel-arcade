-- 0004_listing: search_text, trigger-maintained public listing projection, pagination/sorting/FK indexes

-- 1. Precomputed search corpus and trigger-maintained public listing projection on roms
ALTER TABLE roms
    ADD COLUMN IF NOT EXISTS search_text TEXT,
    ADD COLUMN IF NOT EXISTS public_mode TEXT CHECK (
        public_mode IS NULL OR public_mode IN ('verified', 'manual', 'experimental')
    ),
    ADD COLUMN IF NOT EXISTS public_core_name TEXT;

-- Computes (public_mode, public_core_name) matching pa_core::policy::publication_mode.
CREATE OR REPLACE FUNCTION pa_compute_rom_listing_state(
    p_rom_id BIGINT,
    p_status SMALLINT,
    p_is_public BOOLEAN,
    p_active_build_id BIGINT,
    OUT out_public_mode TEXT,
    OUT out_core_name TEXT
)
LANGUAGE plpgsql
STABLE
AS $$
DECLARE
    v_static_status TEXT;
    v_details JSONB;
    v_layout TEXT;
    v_parent_build_id BIGINT;
    v_archive_sha CHAR(64);
    v_asset_sha CHAR(64);
    v_asset_size BIGINT;
    v_core_name TEXT;
    v_accepted_result TEXT;
    v_has_batch_ref BOOLEAN;
    v_parent_ok BOOLEAN;
BEGIN
    out_public_mode := NULL;
    out_core_name := NULL;

    IF p_status <> 1 OR NOT COALESCE(p_is_public, FALSE) OR p_active_build_id IS NULL THEN
        RETURN;
    END IF;

    SELECT
        rb.static_status,
        rb.static_failure_details_json,
        rb.archive_layout,
        rb.runtime_parent_build_id,
        rb.archive_sha256,
        aa.sha256,
        aa.file_size,
        ca.core_name
    INTO
        v_static_status,
        v_details,
        v_layout,
        v_parent_build_id,
        v_archive_sha,
        v_asset_sha,
        v_asset_size,
        v_core_name
    FROM rom_builds rb
    INNER JOIN core_artifacts ca ON ca.id = rb.core_artifact_id
    INNER JOIN assets aa ON aa.id = rb.archive_asset_id
    WHERE rb.id = p_active_build_id
      AND rb.rom_id = p_rom_id;

    IF NOT FOUND THEN
        RETURN;
    END IF;

    IF v_static_status <> 'complete'
       OR v_asset_size < 0
       OR v_archive_sha IS DISTINCT FROM v_asset_sha
    THEN
        RETURN;
    END IF;

    IF v_layout = 'split' THEN
        SELECT EXISTS(
            SELECT 1
            FROM rom_builds prb
            INNER JOIN assets paa ON paa.id = prb.archive_asset_id
            WHERE prb.id = v_parent_build_id
              AND prb.archive_sha256 = paa.sha256
              AND paa.file_size >= 0
        ) INTO v_parent_ok;

        IF NOT COALESCE(v_parent_ok, FALSE) THEN
            RETURN;
        END IF;
    END IF;

    SELECT bvr.result
    INTO v_accepted_result
    FROM build_validation_runs bvr
    WHERE bvr.rom_build_id = p_active_build_id
      AND bvr.acceptance = 'accepted'
    LIMIT 1;

    IF v_accepted_result = 'passed' THEN
        out_public_mode := 'verified';
        out_core_name := v_core_name;
        RETURN;
    END IF;

    IF v_accepted_result IS NOT NULL THEN
        -- 'failed' (blocked) or any other non-passed accepted verdict
        RETURN;
    END IF;

    SELECT EXISTS(
        SELECT 1 FROM batch_build_refs bbr WHERE bbr.rom_build_id = p_active_build_id
    ) INTO v_has_batch_ref;

    IF (v_details ->> 'sourceKind') = 'manual' AND NOT v_has_batch_ref THEN
        out_public_mode := 'manual';
        out_core_name := v_core_name;
    ELSIF v_has_batch_ref THEN
        out_public_mode := 'experimental';
        out_core_name := v_core_name;
    END IF;
END;
$$;

CREATE OR REPLACE FUNCTION pa_refresh_rom_listing(p_rom_id BIGINT)
RETURNS VOID
LANGUAGE plpgsql
AS $$
DECLARE
    v_status SMALLINT;
    v_is_public BOOLEAN;
    v_active_build_id BIGINT;
    v_mode TEXT;
    v_core TEXT;
BEGIN
    SELECT status, is_public, active_build_id
    INTO v_status, v_is_public, v_active_build_id
    FROM roms
    WHERE id = p_rom_id;

    IF NOT FOUND THEN
        RETURN;
    END IF;

    SELECT s.out_public_mode, s.out_core_name
    INTO v_mode, v_core
    FROM pa_compute_rom_listing_state(p_rom_id, v_status, v_is_public, v_active_build_id) s;

    UPDATE roms
    SET public_mode = v_mode,
        public_core_name = v_core
    WHERE id = p_rom_id
      AND (public_mode IS DISTINCT FROM v_mode OR public_core_name IS DISTINCT FROM v_core);
END;
$$;

CREATE OR REPLACE FUNCTION pa_refresh_roms_for_build(p_build_id BIGINT)
RETURNS VOID
LANGUAGE plpgsql
AS $$
DECLARE
    v_rom_id BIGINT;
BEGIN
    IF p_build_id IS NULL THEN
        RETURN;
    END IF;

    FOR v_rom_id IN
        SELECT id FROM roms WHERE active_build_id = p_build_id
        UNION
        SELECT r.id
        FROM roms r
        INNER JOIN rom_builds rb ON rb.id = r.active_build_id
        WHERE rb.runtime_parent_build_id = p_build_id
    LOOP
        PERFORM pa_refresh_rom_listing(v_rom_id);
    END LOOP;
END;
$$;

CREATE OR REPLACE FUNCTION pa_trg_roms_listing()
RETURNS TRIGGER
LANGUAGE plpgsql
AS $$
DECLARE
    v_mode TEXT;
    v_core TEXT;
BEGIN
    SELECT s.out_public_mode, s.out_core_name
    INTO v_mode, v_core
    FROM pa_compute_rom_listing_state(NEW.id, NEW.status, NEW.is_public, NEW.active_build_id) s;

    NEW.public_mode := v_mode;
    NEW.public_core_name := v_core;
    RETURN NEW;
END;
$$;

CREATE OR REPLACE FUNCTION pa_trg_rom_builds_listing()
RETURNS TRIGGER
LANGUAGE plpgsql
AS $$
BEGIN
    IF TG_OP = 'DELETE' THEN
        PERFORM pa_refresh_roms_for_build(OLD.id);
        RETURN OLD;
    END IF;
    PERFORM pa_refresh_roms_for_build(NEW.id);
    IF TG_OP = 'UPDATE' AND OLD.id IS DISTINCT FROM NEW.id THEN
        PERFORM pa_refresh_roms_for_build(OLD.id);
    END IF;
    RETURN NEW;
END;
$$;

CREATE OR REPLACE FUNCTION pa_trg_build_child_listing()
RETURNS TRIGGER
LANGUAGE plpgsql
AS $$
BEGIN
    IF TG_OP = 'DELETE' THEN
        PERFORM pa_refresh_roms_for_build(OLD.rom_build_id);
        RETURN OLD;
    END IF;
    PERFORM pa_refresh_roms_for_build(NEW.rom_build_id);
    IF TG_OP = 'UPDATE' AND OLD.rom_build_id IS DISTINCT FROM NEW.rom_build_id THEN
        PERFORM pa_refresh_roms_for_build(OLD.rom_build_id);
    END IF;
    RETURN NEW;
END;
$$;

CREATE OR REPLACE FUNCTION pa_trg_core_artifacts_listing()
RETURNS TRIGGER
LANGUAGE plpgsql
AS $$
DECLARE
    v_rom_id BIGINT;
BEGIN
    FOR v_rom_id IN
        SELECT r.id
        FROM roms r
        INNER JOIN rom_builds rb ON rb.id = r.active_build_id
        WHERE rb.core_artifact_id = NEW.id
    LOOP
        PERFORM pa_refresh_rom_listing(v_rom_id);
    END LOOP;
    RETURN NEW;
END;
$$;

CREATE OR REPLACE FUNCTION pa_trg_assets_listing()
RETURNS TRIGGER
LANGUAGE plpgsql
AS $$
DECLARE
    v_rom_id BIGINT;
BEGIN
    FOR v_rom_id IN
        SELECT r.id
        FROM roms r
        INNER JOIN rom_builds rb ON rb.id = r.active_build_id
        WHERE rb.archive_asset_id = NEW.id
        UNION
        SELECT r.id
        FROM roms r
        INNER JOIN rom_builds rb ON rb.id = r.active_build_id
        INNER JOIN rom_builds prb ON prb.id = rb.runtime_parent_build_id
        WHERE prb.archive_asset_id = NEW.id
    LOOP
        PERFORM pa_refresh_rom_listing(v_rom_id);
    END LOOP;
    RETURN NEW;
END;
$$;

DROP TRIGGER IF EXISTS trg_roms_listing ON roms;
CREATE TRIGGER trg_roms_listing
    BEFORE INSERT OR UPDATE OF status, is_public, active_build_id
    ON roms
    FOR EACH ROW
    EXECUTE FUNCTION pa_trg_roms_listing();

DROP TRIGGER IF EXISTS trg_rom_builds_listing ON rom_builds;
CREATE TRIGGER trg_rom_builds_listing
    AFTER INSERT OR UPDATE OF core_artifact_id, archive_asset_id, archive_sha256, static_status, static_failure_details_json, archive_layout, runtime_parent_build_id OR DELETE
    ON rom_builds
    FOR EACH ROW
    EXECUTE FUNCTION pa_trg_rom_builds_listing();

DROP TRIGGER IF EXISTS trg_build_validation_runs_listing ON build_validation_runs;
CREATE TRIGGER trg_build_validation_runs_listing
    AFTER INSERT OR UPDATE OF rom_build_id, result, acceptance OR DELETE
    ON build_validation_runs
    FOR EACH ROW
    EXECUTE FUNCTION pa_trg_build_child_listing();

DROP TRIGGER IF EXISTS trg_batch_build_refs_listing ON batch_build_refs;
CREATE TRIGGER trg_batch_build_refs_listing
    AFTER INSERT OR UPDATE OF rom_build_id OR DELETE
    ON batch_build_refs
    FOR EACH ROW
    EXECUTE FUNCTION pa_trg_build_child_listing();

DROP TRIGGER IF EXISTS trg_core_artifacts_listing ON core_artifacts;
CREATE TRIGGER trg_core_artifacts_listing
    AFTER UPDATE OF core_name
    ON core_artifacts
    FOR EACH ROW
    EXECUTE FUNCTION pa_trg_core_artifacts_listing();

DROP TRIGGER IF EXISTS trg_assets_listing ON assets;
CREATE TRIGGER trg_assets_listing
    AFTER UPDATE OF sha256, file_size
    ON assets
    FOR EACH ROW
    EXECUTE FUNCTION pa_trg_assets_listing();

-- Backfill existing rows once on migration
UPDATE roms r
SET public_mode = src.out_public_mode,
    public_core_name = src.out_core_name
FROM (
    SELECT r2.id, s.out_public_mode, s.out_core_name
    FROM roms r2,
         LATERAL pa_compute_rom_listing_state(r2.id, r2.status, r2.is_public, r2.active_build_id) s
) src
WHERE r.id = src.id
  AND (
      r.public_mode IS DISTINCT FROM src.out_public_mode
      OR r.public_core_name IS DISTINCT FROM src.out_core_name
  );

-- 2. Public gallery & owner/trash/admin listing pagination indexes (single-table index-only scans)
CREATE INDEX IF NOT EXISTS idx_roms_pub_root_new
    ON roms (created_at DESC, id DESC)
    WHERE status = 1 AND is_public = TRUE AND parent_rom_id IS NULL AND public_mode IN ('verified', 'manual');

CREATE INDEX IF NOT EXISTS idx_roms_pub_root_name
    ON roms (lower(title), id ASC)
    WHERE status = 1 AND is_public = TRUE AND parent_rom_id IS NULL AND public_mode IN ('verified', 'manual');

CREATE INDEX IF NOT EXISTS idx_roms_pub_root_plat_new
    ON roms (platform, created_at DESC, id DESC)
    WHERE status = 1 AND is_public = TRUE AND parent_rom_id IS NULL AND public_mode IN ('verified', 'manual');

CREATE INDEX IF NOT EXISTS idx_roms_pub_root_core_new
    ON roms (lower(public_core_name), created_at DESC, id DESC)
    WHERE status = 1 AND is_public = TRUE AND parent_rom_id IS NULL AND public_mode IN ('verified', 'manual');

CREATE INDEX IF NOT EXISTS idx_roms_pub_root_facets
    ON roms (platform, public_core_name)
    WHERE status = 1 AND is_public = TRUE AND parent_rom_id IS NULL AND public_mode IN ('verified', 'manual');

CREATE INDEX IF NOT EXISTS idx_roms_pub_root_search_trgm
    ON roms USING GIN (search_text gin_trgm_ops)
    WHERE status = 1 AND is_public = TRUE AND parent_rom_id IS NULL AND public_mode IN ('verified', 'manual');

CREATE INDEX IF NOT EXISTS idx_roms_owner_feed
    ON roms (user_id, created_at DESC, id DESC)
    WHERE status = 1;

CREATE INDEX IF NOT EXISTS idx_roms_owner_trash
    ON roms (user_id, updated_at DESC, id DESC)
    WHERE status = 0;

CREATE INDEX IF NOT EXISTS idx_roms_admin_feed
    ON roms (created_at DESC, id DESC)
    WHERE status = 1;

CREATE INDEX IF NOT EXISTS idx_roms_admin_platform_feed
    ON roms (platform, created_at DESC, id DESC)
    WHERE status = 1;

CREATE INDEX IF NOT EXISTS idx_roms_sitemap
    ON roms (updated_at DESC, id DESC)
    WHERE status = 1 AND is_public = TRUE;

CREATE INDEX IF NOT EXISTS idx_roms_user_size
    ON roms (user_id) INCLUDE (file_size);

CREATE INDEX IF NOT EXISTS idx_roms_parent_public
    ON roms (parent_rom_id, public_mode, user_id)
    WHERE status = 1 AND parent_rom_id IS NOT NULL;

CREATE INDEX IF NOT EXISTS idx_roms_search_text_trgm
    ON roms USING GIN (search_text gin_trgm_ops)
    WHERE status = 1;

CREATE INDEX IF NOT EXISTS idx_roms_search_text_missing
    ON roms (id)
    WHERE search_text IS NULL;

-- 3. Favorites pagination index
CREATE INDEX IF NOT EXISTS idx_favorites_user_created
    ON favorites (user_id, created_at DESC, rom_id DESC);

-- 4. Foreign-key & hot-path indexes identified in be-db-perf
CREATE INDEX IF NOT EXISTS idx_rom_builds_archive_asset
    ON rom_builds (archive_asset_id)
    WHERE archive_asset_id IS NOT NULL;

CREATE INDEX IF NOT EXISTS idx_build_validation_runs_log_asset
    ON build_validation_runs (log_asset_id)
    WHERE log_asset_id IS NOT NULL;

CREATE INDEX IF NOT EXISTS idx_build_validation_runs_frame_asset
    ON build_validation_runs (frame_asset_id)
    WHERE frame_asset_id IS NOT NULL;

CREATE INDEX IF NOT EXISTS idx_rooms_rom_build
    ON rooms (rom_build_id);

CREATE INDEX IF NOT EXISTS idx_rooms_host_live
    ON rooms (host_user_id, created_at DESC, id DESC)
    WHERE status = 1 AND closed_at IS NULL;

CREATE INDEX IF NOT EXISTS idx_save_states_active_slots
    ON save_states (id)
    WHERE status = 1 AND slot >= 0;

CREATE INDEX IF NOT EXISTS idx_save_states_user_recent
    ON save_states (user_id, updated_at DESC, id DESC)
    WHERE status = 1 AND slot >= 0;

-- 5. Drop redundant prefix/superseded indexes
DROP INDEX IF EXISTS idx_favorites_user;
DROP INDEX IF EXISTS idx_save_states_user_build;
DROP INDEX IF EXISTS idx_roms_gallery_filter;
DROP INDEX IF EXISTS idx_roms_title_trgm;
DROP INDEX IF EXISTS idx_roms_set_trgm;
