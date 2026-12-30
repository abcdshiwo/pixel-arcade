-- 0003_upload.sql: Upload conflict handling, admin takedown, asset GC indexes, and indexed import_operations build refs

-- 1. Partial unique index: only active (status = 1) ROMs enforce uniqueness per owner+platform+set_name
ALTER TABLE roms
    DROP CONSTRAINT IF EXISTS roms_owner_platform_set_unique;

CREATE UNIQUE INDEX IF NOT EXISTS roms_owner_platform_set_active_unique
    ON roms (user_id, platform, set_name_normalized)
    WHERE status = 1;

-- 2. Track admin takedowns so original owners cannot self-restore taken-down games
ALTER TABLE roms
    ADD COLUMN IF NOT EXISTS removed_by_admin_at TIMESTAMPTZ;

-- 3. Indexes for quota recomputation, hard_delete_blocker, and count_asset_references
CREATE INDEX IF NOT EXISTS idx_roms_user
    ON roms (user_id);

CREATE INDEX IF NOT EXISTS idx_rooms_rom_build
    ON rooms (rom_build_id);

CREATE INDEX IF NOT EXISTS idx_rom_builds_archive_asset
    ON rom_builds (archive_asset_id)
    WHERE archive_asset_id IS NOT NULL;

CREATE INDEX IF NOT EXISTS idx_build_validation_runs_log_asset
    ON build_validation_runs (log_asset_id)
    WHERE log_asset_id IS NOT NULL;

CREATE INDEX IF NOT EXISTS idx_build_validation_runs_frame_asset
    ON build_validation_runs (frame_asset_id)
    WHERE frame_asset_id IS NOT NULL;

-- 4. Indexed lookup table for import_operations build references (replaces full-table JSONB scan)
CREATE TABLE IF NOT EXISTS import_operation_build_refs (
    import_operation_id BIGINT NOT NULL REFERENCES import_operations(id) ON DELETE CASCADE,
    ref_kind            TEXT NOT NULL CHECK (ref_kind IN ('id', 'fingerprint')),
    ref_value           TEXT NOT NULL,
    PRIMARY KEY (import_operation_id, ref_kind, ref_value)
);

CREATE INDEX IF NOT EXISTS idx_import_op_build_refs_lookup
    ON import_operation_build_refs (ref_kind, ref_value);

CREATE OR REPLACE FUNCTION pa_extract_import_op_build_refs(
    p_payload         JSONB,
    p_entity_is_build BOOLEAN
)
RETURNS TABLE (ref_kind TEXT, ref_value TEXT)
LANGUAGE plpgsql
IMMUTABLE
AS $$
DECLARE
    v_item  JSONB;
    v_key   TEXT;
    v_val   JSONB;
    v_text  TEXT;
BEGIN
    IF p_payload IS NULL THEN
        RETURN;
    END IF;

    CASE jsonb_typeof(p_payload)
        WHEN 'array' THEN
            FOR v_item IN SELECT jsonb_array_elements(p_payload) LOOP
                RETURN QUERY
                SELECT r.ref_kind, r.ref_value
                FROM pa_extract_import_op_build_refs(v_item, p_entity_is_build) AS r;
            END LOOP;
        WHEN 'object' THEN
            FOR v_key, v_val IN SELECT * FROM jsonb_each(p_payload) LOOP
                IF v_key IN (
                    'activeBuildId', 'active_build_id',
                    'buildId', 'build_id',
                    'romBuildId', 'rom_build_id',
                    'runtimeParentBuildId', 'runtime_parent_build_id'
                ) OR (p_entity_is_build AND v_key = 'id') THEN
                    IF jsonb_typeof(v_val) IN ('number', 'string') THEN
                        v_text := btrim(v_val #>> '{}');
                        IF v_text ~ '^[0-9]+$' THEN
                            ref_kind := 'id';
                            ref_value := v_text;
                            RETURN NEXT;
                        END IF;
                    END IF;
                END IF;

                IF v_key IN (
                    'buildFingerprint', 'build_fingerprint',
                    'runtimeParentBuildFingerprint', 'runtime_parent_build_fingerprint'
                ) OR (p_entity_is_build AND v_key = 'fingerprint') THEN
                    IF jsonb_typeof(v_val) = 'string' THEN
                        v_text := btrim(v_val #>> '{}');
                        IF v_text <> '' THEN
                            ref_kind := 'fingerprint';
                            ref_value := v_text;
                            RETURN NEXT;
                        END IF;
                    END IF;
                END IF;

                IF jsonb_typeof(v_val) IN ('array', 'object') THEN
                    RETURN QUERY
                    SELECT r.ref_kind, r.ref_value
                    FROM pa_extract_import_op_build_refs(v_val, p_entity_is_build) AS r;
                END IF;
            END LOOP;
        ELSE
            NULL;
    END CASE;
END;
$$;

CREATE OR REPLACE FUNCTION pa_refresh_import_op_build_refs(
    p_op_id       BIGINT,
    p_entity_type TEXT,
    p_entity_key  TEXT,
    p_before_json JSONB,
    p_after_json  JSONB
)
RETURNS VOID
LANGUAGE plpgsql
AS $$
DECLARE
    v_is_build BOOLEAN;
    v_key      TEXT;
BEGIN
    DELETE FROM import_operation_build_refs WHERE import_operation_id = p_op_id;

    v_is_build := lower(COALESCE(p_entity_type, '')) LIKE '%rombuild%'
        OR lower(COALESCE(p_entity_type, '')) ~ '(^|[_-])build($|[_-])';

    v_key := btrim(COALESCE(p_entity_key, ''));
    IF v_is_build AND v_key <> '' THEN
        INSERT INTO import_operation_build_refs (import_operation_id, ref_kind, ref_value)
        VALUES (p_op_id, 'fingerprint', v_key)
        ON CONFLICT DO NOTHING;

        IF v_key ~ '^[0-9]+$' THEN
            INSERT INTO import_operation_build_refs (import_operation_id, ref_kind, ref_value)
            VALUES (p_op_id, 'id', v_key)
            ON CONFLICT DO NOTHING;
        ELSIF v_key ~ ':[0-9]+$' THEN
            INSERT INTO import_operation_build_refs (import_operation_id, ref_kind, ref_value)
            VALUES (p_op_id, 'id', regexp_replace(v_key, '^.*:([0-9]+)$', '\1'))
            ON CONFLICT DO NOTHING;
        END IF;
    END IF;

    INSERT INTO import_operation_build_refs (import_operation_id, ref_kind, ref_value)
    SELECT p_op_id, r.ref_kind, r.ref_value
    FROM pa_extract_import_op_build_refs(p_before_json, v_is_build) AS r
    ON CONFLICT DO NOTHING;

    INSERT INTO import_operation_build_refs (import_operation_id, ref_kind, ref_value)
    SELECT p_op_id, r.ref_kind, r.ref_value
    FROM pa_extract_import_op_build_refs(p_after_json, v_is_build) AS r
    ON CONFLICT DO NOTHING;
END;
$$;

CREATE OR REPLACE FUNCTION pa_trg_sync_import_op_build_refs()
RETURNS TRIGGER
LANGUAGE plpgsql
AS $$
BEGIN
    PERFORM pa_refresh_import_op_build_refs(
        NEW.id,
        NEW.entity_type,
        NEW.entity_key,
        NEW.before_json,
        NEW.after_json
    );
    RETURN NEW;
END;
$$;

DROP TRIGGER IF EXISTS trg_sync_import_op_build_refs ON import_operations;
CREATE TRIGGER trg_sync_import_op_build_refs
    AFTER INSERT OR UPDATE OF entity_type, entity_key, before_json, after_json
    ON import_operations
    FOR EACH ROW
    EXECUTE FUNCTION pa_trg_sync_import_op_build_refs();

-- Backfill existing import_operations rows (safe & idempotent on upgrades)
SELECT pa_refresh_import_op_build_refs(id, entity_type, entity_key, before_json, after_json)
FROM import_operations;
