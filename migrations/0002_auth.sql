-- 0002_auth: Session token hashing, case-insensitive unique usernames, and auth/stats indexes

-- Existing sessions stored plaintext tokens; clear them so only SHA-256 hashed tokens are accepted.
DELETE FROM sessions;

-- Resolve any pre-existing case-insensitive username conflicts safely before creating the unique index.
-- Keeps the oldest active row (preferring admins) unchanged and appends a unique suffix to duplicates.
DO $$
DECLARE
    rec RECORD;
    candidate TEXT;
    suffix TEXT;
    attempt INTEGER;
BEGIN
    FOR rec IN
        WITH ranked AS (
            SELECT
                id,
                username,
                ROW_NUMBER() OVER (
                    PARTITION BY LOWER(username)
                    ORDER BY
                        CASE WHEN role = 'admin' THEN 0 ELSE 1 END,
                        status DESC,
                        id ASC
                ) AS rn
            FROM users
        )
        SELECT id, username
        FROM ranked
        WHERE rn > 1
        ORDER BY id ASC
    LOOP
        attempt := 0;
        LOOP
            IF attempt = 0 THEN
                suffix := '_dup_' || rec.id::TEXT;
            ELSE
                suffix := '_dup_' || rec.id::TEXT || '_' || attempt::TEXT;
            END IF;
            -- Usernames are limited to 32 characters; a longer one could no longer log in.
            candidate := LEFT(rec.username, 32 - LENGTH(suffix)) || suffix;
            EXIT WHEN NOT EXISTS (
                SELECT 1 FROM users WHERE LOWER(username) = LOWER(candidate) AND id <> rec.id
            );
            attempt := attempt + 1;
        END LOOP;

        UPDATE users
        SET username = candidate,
            updated_at = NOW()
        WHERE id = rec.id;
    END LOOP;
END $$;

CREATE UNIQUE INDEX IF NOT EXISTS idx_users_username_lower
    ON users (LOWER(username));

CREATE INDEX IF NOT EXISTS idx_users_status_created
    ON users (status, created_at DESC, id DESC);

CREATE INDEX IF NOT EXISTS idx_save_states_active_slots
    ON save_states (id)
    WHERE status = 1 AND slot >= 0;
