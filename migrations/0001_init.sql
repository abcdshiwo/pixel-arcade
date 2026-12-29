-- Pixel Arcade — Native PostgreSQL 17 High-Concurrency Schema
CREATE EXTENSION IF NOT EXISTS pg_trgm;

CREATE TABLE settings (
    key        TEXT PRIMARY KEY,
    value      TEXT NOT NULL,
    updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

CREATE TABLE users (
    id            BIGSERIAL PRIMARY KEY,
    username      TEXT NOT NULL UNIQUE,
    password_hash TEXT NOT NULL,
    role          TEXT NOT NULL DEFAULT 'user' CHECK (role IN ('user', 'admin')),
    status        SMALLINT NOT NULL DEFAULT 1 CHECK (status IN (0, 1)),
    quota_bytes   BIGINT CHECK (quota_bytes IS NULL OR quota_bytes >= 0),
    used_bytes    BIGINT NOT NULL DEFAULT 0 CHECK (used_bytes >= 0),
    created_at    TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    updated_at    TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

CREATE TABLE sessions (
    id               BIGSERIAL PRIMARY KEY,
    user_id          BIGINT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    token            TEXT NOT NULL UNIQUE,
    ip               TEXT,
    user_agent       TEXT,
    expires_at       TIMESTAMPTZ NOT NULL,
    last_activity_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    created_at       TIMESTAMPTZ NOT NULL DEFAULT NOW()
);
CREATE INDEX idx_sessions_user ON sessions(user_id);
CREATE INDEX idx_sessions_expires ON sessions(expires_at);

CREATE TABLE assets (
    id              BIGSERIAL PRIMARY KEY,
    kind            TEXT NOT NULL,
    storage_backend TEXT NOT NULL DEFAULT 'local' CHECK (storage_backend IN ('local', 's3')),
    file_path       TEXT NOT NULL UNIQUE,
    mime_type       TEXT,
    file_size       BIGINT NOT NULL CHECK (file_size >= 0),
    sha256          CHAR(64) NOT NULL UNIQUE CHECK (sha256 ~ '^[0-9a-f]{64}$'),
    created_at      TIMESTAMPTZ NOT NULL DEFAULT NOW()
);
CREATE INDEX idx_assets_kind ON assets(kind);

CREATE TABLE core_artifacts (
    id                   BIGSERIAL PRIMARY KEY,
    core_name            TEXT NOT NULL,
    display_version      TEXT NOT NULL,
    source_commit        TEXT,
    js_asset_id          BIGINT NOT NULL REFERENCES assets(id) ON DELETE RESTRICT,
    js_sha256            CHAR(64) NOT NULL,
    wasm_asset_id        BIGINT NOT NULL REFERENCES assets(id) ON DELETE RESTRICT,
    wasm_sha256          CHAR(64) NOT NULL,
    dat_asset_id         BIGINT REFERENCES assets(id) ON DELETE RESTRICT,
    dat_sha256           CHAR(64),
    bios_asset_id        BIGINT REFERENCES assets(id) ON DELETE RESTRICT,
    bios_manifest_sha256 CHAR(64),
    artifact_fingerprint CHAR(64) NOT NULL UNIQUE,
    provenance_json      JSONB,
    is_enabled           BOOLEAN NOT NULL DEFAULT FALSE,
    created_at           TIMESTAMPTZ NOT NULL DEFAULT NOW()
);
CREATE INDEX idx_core_artifacts_name ON core_artifacts(core_name);
CREATE INDEX idx_core_artifacts_enabled ON core_artifacts(core_name) WHERE is_enabled = TRUE;

CREATE TABLE import_batches (
    id                 TEXT PRIMARY KEY,
    owner_user_id      BIGINT NOT NULL REFERENCES users(id) ON DELETE RESTRICT,
    cold_source_sha256 CHAR(64) NOT NULL,
    manifest_sha256    CHAR(64) NOT NULL,
    planned_count      INTEGER NOT NULL DEFAULT 0 CHECK (planned_count >= 0),
    actual_count       INTEGER NOT NULL DEFAULT 0 CHECK (actual_count >= 0),
    total_bytes        BIGINT NOT NULL DEFAULT 0 CHECK (total_bytes >= 0),
    status             TEXT NOT NULL DEFAULT 'staged' CHECK (
        status IN (
            'staged', 'validating', 'committed_private', 'publishing',
            'published', 'rolling_back', 'rolled_back', 'rollback_failed', 'failed'
        )
    ),
    created_at         TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    updated_at         TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    published_at       TIMESTAMPTZ,
    rolled_back_at     TIMESTAMPTZ
);
CREATE INDEX idx_import_batches_owner ON import_batches(owner_user_id);
CREATE INDEX idx_import_batches_status ON import_batches(status);

CREATE TABLE roms (
    id                      BIGSERIAL PRIMARY KEY,
    user_id                 BIGINT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    title                   TEXT NOT NULL,
    platform                TEXT NOT NULL,
    file_name               TEXT NOT NULL,
    file_path               TEXT NOT NULL,
    file_size               BIGINT NOT NULL CHECK (file_size >= 0),
    is_public               BOOLEAN NOT NULL DEFAULT FALSE,
    parent_rom_id           BIGINT REFERENCES roms(id) ON DELETE RESTRICT,
    set_name_normalized     TEXT NOT NULL CHECK (
        length(set_name_normalized) > 0 AND set_name_normalized = lower(set_name_normalized)
    ),
    variant_kind            TEXT CHECK (variant_kind IS NULL OR variant_kind IN ('official', 'hack', 'bootleg')),
    dat_parent_set_name     TEXT,
    family_root_set_name    TEXT,
    version_label           TEXT,
    active_build_id         BIGINT,
    active_thumbnail_ref_id BIGINT,
    status                  SMALLINT NOT NULL DEFAULT 1 CHECK (status IN (0, 1)),
    created_at              TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    updated_at              TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    CONSTRAINT roms_owner_platform_set_unique UNIQUE (user_id, platform, set_name_normalized)
);
CREATE INDEX idx_roms_parent ON roms(parent_rom_id);
CREATE INDEX idx_roms_active_build ON roms(active_build_id);
CREATE INDEX idx_roms_active_thumbnail ON roms(active_thumbnail_ref_id);
CREATE INDEX idx_roms_gallery_filter ON roms(status, is_public, platform, created_at DESC);
CREATE INDEX idx_roms_title_trgm ON roms USING GIN (title gin_trgm_ops);
CREATE INDEX idx_roms_set_trgm ON roms USING GIN (set_name_normalized gin_trgm_ops);

CREATE TABLE rom_builds (
    id                          BIGSERIAL PRIMARY KEY,
    rom_id                      BIGINT NOT NULL REFERENCES roms(id) ON DELETE RESTRICT,
    core_artifact_id            BIGINT NOT NULL REFERENCES core_artifacts(id) ON DELETE RESTRICT,
    archive_asset_id            BIGINT REFERENCES assets(id) ON DELETE RESTRICT,
    archive_sha256              CHAR(64),
    content_manifest_sha256     CHAR(64) NOT NULL,
    build_fingerprint           CHAR(64) NOT NULL UNIQUE,
    static_status               TEXT NOT NULL CHECK (static_status IN ('complete', 'blocked', 'unsupported')),
    static_failure_code         TEXT,
    static_failure_details_json JSONB,
    archive_layout              TEXT NOT NULL CHECK (archive_layout IN ('standalone', 'split')),
    runtime_parent_build_id     BIGINT REFERENCES rom_builds(id) ON DELETE RESTRICT,
    created_at                  TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    CONSTRAINT rom_builds_id_rom_unique UNIQUE (id, rom_id),
    CONSTRAINT rom_builds_parent_layout_check CHECK (
        (archive_layout = 'standalone' AND runtime_parent_build_id IS NULL) OR
        (archive_layout = 'split' AND runtime_parent_build_id IS NOT NULL)
    ),
    CONSTRAINT rom_builds_complete_archive_check CHECK (
        static_status <> 'complete' OR (archive_asset_id IS NOT NULL AND archive_sha256 IS NOT NULL)
    )
);
CREATE INDEX idx_rom_builds_rom ON rom_builds(rom_id);
CREATE INDEX idx_rom_builds_core ON rom_builds(core_artifact_id);
CREATE INDEX idx_rom_builds_parent ON rom_builds(runtime_parent_build_id);

CREATE TABLE rom_asset_refs (
    id                 BIGSERIAL PRIMARY KEY,
    rom_id             BIGINT NOT NULL REFERENCES roms(id) ON DELETE RESTRICT,
    asset_id           BIGINT NOT NULL REFERENCES assets(id) ON DELETE RESTRICT,
    match_kind         TEXT NOT NULL CHECK (
        match_kind IN ('exact', 'alias', 'parent', 'source_reference', 'placeholder')
    ),
    source_set_name    TEXT,
    source_file_sha256 CHAR(64),
    import_batch_id    TEXT REFERENCES import_batches(id) ON DELETE RESTRICT,
    created_at         TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    CONSTRAINT rom_asset_refs_id_rom_unique UNIQUE (id, rom_id)
);
CREATE INDEX idx_rom_asset_refs_rom ON rom_asset_refs(rom_id);
CREATE INDEX idx_rom_asset_refs_asset ON rom_asset_refs(asset_id);

ALTER TABLE roms
    ADD CONSTRAINT roms_active_build_ownership_fk
    FOREIGN KEY (active_build_id, id)
    REFERENCES rom_builds(id, rom_id)
    ON DELETE RESTRICT
    DEFERRABLE INITIALLY IMMEDIATE;

ALTER TABLE roms
    ADD CONSTRAINT roms_active_thumbnail_ownership_fk
    FOREIGN KEY (active_thumbnail_ref_id, id)
    REFERENCES rom_asset_refs(id, rom_id)
    ON DELETE RESTRICT
    DEFERRABLE INITIALLY IMMEDIATE;

CREATE TABLE favorites (
    user_id    BIGINT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    rom_id     BIGINT NOT NULL REFERENCES roms(id) ON DELETE CASCADE,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    PRIMARY KEY (user_id, rom_id)
);
CREATE INDEX idx_favorites_user ON favorites(user_id);
CREATE INDEX idx_favorites_rom ON favorites(rom_id);

CREATE TABLE save_states (
    id                        BIGSERIAL PRIMARY KEY,
    user_id                   BIGINT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    rom_id                    BIGINT NOT NULL REFERENCES roms(id) ON DELETE CASCADE,
    rom_build_id              BIGINT NOT NULL,
    build_fingerprint         CHAR(64) NOT NULL,
    core_artifact_fingerprint CHAR(64) NOT NULL,
    content_manifest_sha256   CHAR(64) NOT NULL,
    slot                      SMALLINT NOT NULL DEFAULT 0 CHECK (slot BETWEEN -1 AND 5),
    storage_backend           TEXT NOT NULL DEFAULT 'local' CHECK (storage_backend IN ('local', 's3')),
    file_path                 TEXT NOT NULL,
    file_size                 BIGINT NOT NULL CHECK (file_size >= 0),
    thumbnail_path            TEXT,
    status                    SMALLINT NOT NULL DEFAULT 1 CHECK (status IN (0, 1)),
    updated_at                TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    CONSTRAINT save_states_user_build_slot_unique UNIQUE (user_id, rom_build_id, slot),
    CONSTRAINT save_states_build_ownership_fk
        FOREIGN KEY (rom_build_id, rom_id)
        REFERENCES rom_builds(id, rom_id)
        ON DELETE RESTRICT
);
CREATE INDEX idx_save_states_user_build ON save_states(user_id, rom_build_id);

CREATE TABLE rooms (
    id            BIGSERIAL PRIMARY KEY,
    code          TEXT NOT NULL UNIQUE,
    host_user_id  BIGINT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    rom_id        BIGINT NOT NULL REFERENCES roms(id) ON DELETE CASCADE,
    rom_build_id  BIGINT NOT NULL,
    name          TEXT NOT NULL,
    is_public     BOOLEAN NOT NULL DEFAULT TRUE,
    allow_play    BOOLEAN NOT NULL DEFAULT TRUE,
    password_hash TEXT,
    status        SMALLINT NOT NULL DEFAULT 1 CHECK (status IN (0, 1)),
    created_at    TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    updated_at    TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    closed_at     TIMESTAMPTZ,
    CONSTRAINT rooms_build_ownership_fk
        FOREIGN KEY (rom_build_id, rom_id)
        REFERENCES rom_builds(id, rom_id)
        ON DELETE RESTRICT
);
CREATE INDEX idx_rooms_live ON rooms(status, is_public, created_at DESC) WHERE closed_at IS NULL;

CREATE TABLE build_validation_runs (
    id                        BIGSERIAL PRIMARY KEY,
    rom_build_id              BIGINT NOT NULL REFERENCES rom_builds(id) ON DELETE RESTRICT,
    browser_sha256            CHAR(64) NOT NULL,
    harness_version           TEXT NOT NULL,
    core_artifact_fingerprint CHAR(64) NOT NULL,
    bios_manifest_sha256      CHAR(64),
    result                    TEXT NOT NULL CHECK (result IN ('passed', 'failed', 'inconclusive')),
    failure_code              TEXT,
    log_asset_id              BIGINT REFERENCES assets(id) ON DELETE RESTRICT,
    frame_asset_id            BIGINT REFERENCES assets(id) ON DELETE RESTRICT,
    acceptance                TEXT NOT NULL DEFAULT 'pending' CHECK (acceptance IN ('pending', 'accepted', 'rejected')),
    accepted_at               TIMESTAMPTZ,
    accepted_by               BIGINT REFERENCES users(id) ON DELETE SET NULL,
    policy_version            TEXT,
    created_at                TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    CONSTRAINT build_validation_runs_inconclusive_not_accepted CHECK (
        NOT (result = 'inconclusive' AND acceptance = 'accepted')
    ),
    CONSTRAINT build_validation_runs_acceptance_metadata CHECK (
        acceptance <> 'accepted' OR (accepted_at IS NOT NULL AND policy_version IS NOT NULL)
    )
);
CREATE INDEX idx_build_validation_runs_build ON build_validation_runs(rom_build_id);
CREATE UNIQUE INDEX build_validation_runs_one_accepted_per_build
    ON build_validation_runs(rom_build_id)
    WHERE acceptance = 'accepted';

CREATE TABLE batch_build_refs (
    import_batch_id TEXT NOT NULL REFERENCES import_batches(id) ON DELETE RESTRICT,
    rom_build_id    BIGINT NOT NULL REFERENCES rom_builds(id) ON DELETE RESTRICT,
    created_at      TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    PRIMARY KEY (import_batch_id, rom_build_id)
);
CREATE INDEX idx_batch_build_refs_build ON batch_build_refs(rom_build_id);

CREATE TABLE build_source_members (
    import_batch_id     TEXT NOT NULL REFERENCES import_batches(id) ON DELETE RESTRICT,
    rom_build_id        BIGINT NOT NULL REFERENCES rom_builds(id) ON DELETE RESTRICT,
    source_archive_path TEXT NOT NULL,
    member_name         TEXT NOT NULL,
    member_role         TEXT NOT NULL,
    member_order        INTEGER NOT NULL CHECK (member_order >= 0),
    member_size         BIGINT NOT NULL CHECK (member_size >= 0),
    crc32               CHAR(8) NOT NULL,
    sha256              CHAR(64) NOT NULL,
    created_at          TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    PRIMARY KEY (import_batch_id, rom_build_id, source_archive_path, member_name)
);
CREATE INDEX idx_build_source_members_build ON build_source_members(rom_build_id);

CREATE TABLE import_operations (
    id              BIGSERIAL PRIMARY KEY,
    import_batch_id TEXT NOT NULL REFERENCES import_batches(id) ON DELETE RESTRICT,
    sequence        INTEGER NOT NULL,
    operation_kind  TEXT NOT NULL,
    entity_type     TEXT NOT NULL,
    entity_key      TEXT NOT NULL,
    before_json     JSONB,
    after_json      JSONB,
    reverted_at     TIMESTAMPTZ,
    created_at      TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    CONSTRAINT import_operations_batch_sequence_unique UNIQUE (import_batch_id, sequence)
);
CREATE INDEX idx_import_operations_batch ON import_operations(import_batch_id);
