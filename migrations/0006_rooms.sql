-- 0006_rooms: ticket password versioning and host-offline auto-close tracking
ALTER TABLE rooms
    ADD COLUMN IF NOT EXISTS password_version INTEGER NOT NULL DEFAULT 0;

ALTER TABLE rooms
    ADD COLUMN IF NOT EXISTS host_offline_since TIMESTAMPTZ DEFAULT NOW();

-- Backfill existing open rooms that might have NULL host_offline_since
UPDATE rooms
SET host_offline_since = COALESCE(updated_at, created_at, NOW())
WHERE status = 1 AND closed_at IS NULL AND host_offline_since IS NULL;

CREATE INDEX IF NOT EXISTS idx_rooms_open_host_offline
    ON rooms (host_offline_since)
    WHERE status = 1 AND closed_at IS NULL;

