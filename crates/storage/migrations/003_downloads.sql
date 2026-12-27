CREATE TABLE IF NOT EXISTS download_history (
    id            INTEGER PRIMARY KEY AUTOINCREMENT,
    url           TEXT NOT NULL DEFAULT '',
    video_id      TEXT,
    title         TEXT NOT NULL DEFAULT '',
    artist        TEXT,
    thumbnail_url TEXT,
    duration_ms   INTEGER,
    output_dir    TEXT NOT NULL DEFAULT '',
    filepath      TEXT,
    status        TEXT NOT NULL DEFAULT 'completed', -- completed | failed | cancelled
    error         TEXT,
    options_json  TEXT NOT NULL DEFAULT '{}',
    created_at    INTEGER NOT NULL,
    updated_at    INTEGER NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_download_history_updated
    ON download_history(updated_at DESC, id DESC);

CREATE TABLE IF NOT EXISTS app_history (
    namespace TEXT NOT NULL,
    value     TEXT NOT NULL,
    used_at   INTEGER NOT NULL,
    PRIMARY KEY (namespace, value)
);

CREATE INDEX IF NOT EXISTS idx_app_history_namespace
    ON app_history(namespace, used_at DESC);
