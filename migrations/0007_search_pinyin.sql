-- 0007_search_pinyin: versioned search corpus with pinyin/initials support,
-- plus base text (without pinyin) and initials columns for accurate 1-char filtering and ranking.

ALTER TABLE roms
    ADD COLUMN IF NOT EXISTS search_text_version SMALLINT NOT NULL DEFAULT 0,
    ADD COLUMN IF NOT EXISTS search_base_text TEXT,
    ADD COLUMN IF NOT EXISTS search_initials TEXT;

-- Partial index for incremental versioned backfill (empties automatically once all rows reach v1).
CREATE INDEX IF NOT EXISTS idx_roms_search_text_stale
    ON roms (id)
    WHERE search_text IS NULL OR search_text_version < 1;
