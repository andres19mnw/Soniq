PRAGMA journal_mode = WAL;
PRAGMA foreign_keys = ON;

CREATE TABLE IF NOT EXISTS tracks (
    video_id         TEXT PRIMARY KEY,
    yt_url           TEXT,
    title            TEXT NOT NULL DEFAULT '',
    artist           TEXT NOT NULL DEFAULT '',
    album            TEXT NOT NULL DEFAULT '',
    duration_ms      INTEGER NOT NULL DEFAULT 0,
    local_path       TEXT,
    file_size        INTEGER,
    file_mtime_ns    INTEGER,
    status           TEXT NOT NULL DEFAULT 'pending', -- pending | downloaded | missing | failed
    metadata_score   REAL,
    lyrics_status    TEXT NOT NULL DEFAULT 'none',    -- none | synced | plain | missing
    last_seen_yt_at  INTEGER,
    last_error       TEXT,
    updated_at       INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS playlists (
    id                 INTEGER PRIMARY KEY AUTOINCREMENT,
    source_key         TEXT NOT NULL UNIQUE,
    title              TEXT NOT NULL,
    m3u_path           TEXT NOT NULL,
    linked_folder      TEXT,
    approved_snapshot  INTEGER,
    updated_at         INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS playlist_snapshots (
    id            INTEGER PRIMARY KEY AUTOINCREMENT,
    playlist_id   INTEGER NOT NULL REFERENCES playlists(id) ON DELETE CASCADE,
    version       INTEGER NOT NULL,
    approved_at   INTEGER NOT NULL,
    notes         TEXT,
    UNIQUE(playlist_id, version)
);

CREATE TABLE IF NOT EXISTS playlist_snapshot_entries (
    snapshot_id   INTEGER NOT NULL REFERENCES playlist_snapshots(id) ON DELETE CASCADE,
    position      INTEGER NOT NULL,
    video_id      TEXT,
    entry_path    TEXT NOT NULL,
    extinf_ms     INTEGER NOT NULL DEFAULT 0,
    extinf_title  TEXT NOT NULL DEFAULT '',
    is_locked     INTEGER NOT NULL DEFAULT 1,
    PRIMARY KEY (snapshot_id, position)
);

CREATE TABLE IF NOT EXISTS playlist_tracks (
    playlist_id   INTEGER NOT NULL REFERENCES playlists(id) ON DELETE CASCADE,
    video_id      TEXT NOT NULL REFERENCES tracks(video_id) ON DELETE CASCADE,
    yt_position   INTEGER,
    in_yt_current INTEGER NOT NULL DEFAULT 1,
    PRIMARY KEY (playlist_id, video_id)
);

CREATE TABLE IF NOT EXISTS metadata_cache (
    abs_path      TEXT PRIMARY KEY,
    size_bytes    INTEGER NOT NULL,
    mtime_ns      INTEGER NOT NULL,
    title         TEXT NOT NULL DEFAULT '',
    artist        TEXT NOT NULL DEFAULT '',
    album         TEXT NOT NULL DEFAULT '',
    duration_ms   INTEGER NOT NULL DEFAULT 0,
    updated_at    INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS recent_playlists (
    m3u_path       TEXT PRIMARY KEY,
    last_opened_at INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS sync_runs (
    id            INTEGER PRIMARY KEY AUTOINCREMENT,
    started_at    INTEGER NOT NULL,
    finished_at   INTEGER,
    dry_run       INTEGER NOT NULL DEFAULT 0,
    status        TEXT NOT NULL, -- running | completed | partial_error | cancelled
    summary_json  TEXT
);

CREATE INDEX IF NOT EXISTS idx_tracks_status ON tracks(status);
CREATE INDEX IF NOT EXISTS idx_snapshot_entries_video ON playlist_snapshot_entries(video_id);
