-- 0005_saves: optimistic concurrency revisions, tombstones, thumbnail tracking, and query indexes

ALTER TABLE save_states
    ADD COLUMN IF NOT EXISTS revision BIGINT NOT NULL DEFAULT 1 CHECK (revision >= 1),
    ADD COLUMN IF NOT EXISTS deleted_at TIMESTAMPTZ,
    ADD COLUMN IF NOT EXISTS thumbnail_size BIGINT NOT NULL DEFAULT 0 CHECK (thumbnail_size >= 0),
    ADD COLUMN IF NOT EXISTS thumbnail_updated_at TIMESTAMPTZ;

UPDATE save_states
    SET deleted_at = updated_at
    WHERE status = 0 AND deleted_at IS NULL;

UPDATE save_states
    SET thumbnail_updated_at = updated_at
    WHERE thumbnail_path IS NOT NULL AND thumbnail_updated_at IS NULL;

-- Drop redundant left-prefix index (covered by save_states_user_build_slot_unique)
DROP INDEX IF EXISTS idx_save_states_user_build;

-- Note: idx_save_states_user_recent (0004_listing.sql) and idx_save_states_active_slots
-- (0002_auth.sql) already cover save_states pagination and active slot counts.

-- Covering index for per-user active save quota checks
CREATE INDEX IF NOT EXISTS idx_saves_user_active_quota
    ON save_states (user_id) INCLUDE (file_size, thumbnail_size)
    WHERE status = 1;
