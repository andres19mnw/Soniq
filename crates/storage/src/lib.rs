//! `soniq-storage` — persistencia SQLite (WAL) de Soniq.
//!
//! Implementa el esquema congelado en `REQUIREMENTS_RUST.md` §6 y las
//! operaciones de manifiesto (`tracks`), playlists, snapshots aprobados,
//! caché de metadatos, recientes y corridas de sincronización.
//!
//! Reglas heredadas:
//! - ninguna operación borra pistas ni entradas por desaparición; el estado se
//!   marca (`missing`/`failed`);
//! - `journal_mode = WAL` y `foreign_keys = ON`;
//! - el importador normaliza rutas (acepta `\` y `/`) y nunca hardcodea rutas
//!   de usuario.

mod cache;
mod downloads;
mod importer;
mod models;
mod paths;
mod playlists;
mod review;
mod runs;
mod settings;
mod tracks;

use std::fs;
use std::path::{Path, PathBuf};

use rusqlite::Connection;

pub use downloads::MAX_DOWNLOAD_HISTORY;
pub use importer::{import_legacy_state, ImportReport};
pub use models::{
    AppHistoryEntry, AppSettingsDto, DownloadHistoryEntry, DownloadHistoryStatus,
    MetadataCacheEntry, PlaylistRecord, PlaylistTrackRecord, RecentPlaylist, Snapshot,
    SnapshotEntry, SnapshotRecord, SyncRunRecord, TrackRecord,
};
pub use soniq_core::ReviewState;
pub use paths::{normalize_path_display, normalize_path_key, title_from_path};
pub use settings::{
    get_setting, load_app_settings, load_download_settings, load_metadata_settings,
    load_playlist_settings, save_app_settings, save_download_settings, save_metadata_settings,
    save_playlist_settings, set_setting, DownloadSettings, MetadataSettings, PlaylistSettings,
    DEFAULT_MATCH_THRESHOLD, KEY_COOKIES_CONFIGURED_AT, KEY_COOKIES_TXT, KEY_DOWNLOAD_SETTINGS,
    KEY_FFMPEG, KEY_MATCH_THRESHOLD, KEY_METADATA_SETTINGS, KEY_PLAYLIST_SETTINGS,
    KEY_SPOTIFY_VENV, KEY_YT_DLP,
};

/// Versión del esquema aplicada por las migraciones.
pub const SCHEMA_VERSION: i64 = 4;

/// SQL de las migraciones base (001–003), embebido en el binario.
pub const INIT_SQL: &str = concat!(
    include_str!("../migrations/001_init.sql"),
    "\n",
    include_str!("../migrations/002_app_settings.sql"),
    "\n",
    include_str!("../migrations/003_downloads.sql"),
);

/// SQL de índices de la migración 004 (Etapa 9 rediseñada).
pub const STAGE9_SQL: &str = include_str!("../migrations/004_stage9_redesign.sql");

/// Columnas añadidas por la migración 004: (tabla, columna, definición).
const STAGE9_COLUMNS: &[(&str, &str, &str)] = &[
    ("playlists", "youtube_url", "TEXT"),
    ("playlist_tracks", "in_m3u", "INTEGER NOT NULL DEFAULT 0"),
    ("playlist_tracks", "m3u_position", "INTEGER"),
    (
        "playlist_tracks",
        "review_state",
        "TEXT NOT NULL DEFAULT 'auto'",
    ),
    ("playlist_tracks", "approved_at", "INTEGER"),
    ("tracks", "cover_width", "INTEGER"),
    ("tracks", "cover_height", "INTEGER"),
    ("tracks", "lyrics_provider", "TEXT"),
    ("tracks", "metadata_provider", "TEXT"),
];

/// Error del crate `soniq-storage`.
#[derive(Debug, thiserror::Error)]
pub enum StorageError {
    #[error("error SQLite: {0}")]
    Sqlite(#[from] rusqlite::Error),

    #[error("error de E/S en {path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },

    #[error("JSON inválido en {path}: {source}")]
    Json {
        path: PathBuf,
        #[source]
        source: serde_json::Error,
    },

    #[error(transparent)]
    Core(#[from] soniq_core::CoreError),

    #[error("no existe la playlist {0}")]
    PlaylistNotFound(i64),

    #[error("ya existe la playlist '{title}' asociada a ese archivo .m3u")]
    PlaylistM3uConflict { title: String },
}

impl StorageError {
    fn io(path: impl Into<PathBuf>, source: std::io::Error) -> Self {
        Self::Io {
            path: path.into(),
            source,
        }
    }
}

/// Alias de resultado del crate.
pub type Result<T> = std::result::Result<T, StorageError>;

/// Conexión SQLite configurada con el esquema de Soniq.
pub struct Database {
    conn: Connection,
}

impl Database {
    /// Abre (o crea) la base de datos en `path`, configura WAL y migra.
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref();
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent).map_err(|source| StorageError::io(parent, source))?;
            }
        }
        let conn = Connection::open(path)?;
        Self::from_connection(conn)
    }

    /// Base de datos efímera en memoria (útil para tests).
    pub fn open_in_memory() -> Result<Self> {
        let conn = Connection::open_in_memory()?;
        Self::from_connection(conn)
    }

    fn from_connection(conn: Connection) -> Result<Self> {
        conn.busy_timeout(std::time::Duration::from_secs(5))?;
        // WAL no aplica a bases en memoria: SQLite devuelve "memory" sin fallar.
        let _ = conn.pragma_update(None, "journal_mode", "WAL");
        conn.pragma_update(None, "foreign_keys", "ON")?;
        let database = Self { conn };
        database.migrate()?;
        Ok(database)
    }

    /// Aplica las migraciones pendientes de forma idempotente.
    pub fn migrate(&self) -> Result<()> {
        let version: i64 = self
            .conn
            .query_row("PRAGMA user_version", [], |row| row.get(0))?;
        if version < SCHEMA_VERSION {
            if version < 3 {
                // El script no abre transacción explícita porque incluye PRAGMAs.
                self.conn.execute_batch(INIT_SQL)?;
            }
            if version < 4 {
                self.apply_stage9_migration()?;
            }
            self.conn
                .pragma_update(None, "user_version", SCHEMA_VERSION)?;
        }
        Ok(())
    }

    fn apply_stage9_migration(&self) -> Result<()> {
        for &(table, column, definition) in STAGE9_COLUMNS {
            if !self.has_column(table, column)? {
                // `table`, `column` y `definition` son constantes del binario.
                let sql = format!("ALTER TABLE {table} ADD COLUMN {column} {definition}");
                self.conn.execute_batch(&sql)?;
            }
        }
        self.conn.execute_batch(STAGE9_SQL)?;
        Ok(())
    }

    /// `true` si la tabla indicada tiene la columna pedida.
    pub fn has_column(&self, table: &str, column: &str) -> Result<bool> {
        let mut statement = self
            .conn
            .prepare(&format!("PRAGMA table_info({table})"))?;
        let mut rows = statement.query([])?;
        while let Some(row) = rows.next()? {
            let name: String = row.get("name")?;
            if name == column {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Acceso de solo lectura a la conexión subyacente.
    pub fn connection(&self) -> &Connection {
        &self.conn
    }

    /// Acceso mutable (transacciones y escrituras puntuales).
    pub fn connection_mut(&mut self) -> &mut Connection {
        &mut self.conn
    }

    /// Versión de esquema registrada por SQLite.
    pub fn schema_version(&self) -> Result<i64> {
        Ok(self
            .conn
            .query_row("PRAGMA user_version", [], |row| row.get(0))?)
    }

    /// `true` si la tabla indicada existe.
    pub fn has_table(&self, table: &str) -> Result<bool> {
        let count: i64 = self.conn.query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = ?1",
            [table],
            |row| row.get(0),
        )?;
        Ok(count > 0)
    }
}

/// Convierte un error de conversión de estado en un error SQLite legible.
pub(crate) fn invalid_value(column: &str, value: &str) -> rusqlite::Error {
    rusqlite::Error::InvalidColumnType(0, format!("{column}={value}"), rusqlite::types::Type::Text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn migration_creates_every_table() {
        let database = Database::open_in_memory().unwrap();
        assert_eq!(database.schema_version().unwrap(), SCHEMA_VERSION);
        for table in [
            "tracks",
            "playlists",
            "playlist_snapshots",
            "playlist_snapshot_entries",
            "playlist_tracks",
            "metadata_cache",
            "recent_playlists",
            "sync_runs",
            "app_settings",
            "download_history",
            "app_history",
        ] {
            assert!(database.has_table(table).unwrap(), "falta la tabla {table}");
        }
    }

    #[test]
    fn migration_is_idempotent() {
        let database = Database::open_in_memory().unwrap();
        database.migrate().unwrap();
        database.migrate().unwrap();
        assert_eq!(database.schema_version().unwrap(), SCHEMA_VERSION);
    }

    #[test]
    fn foreign_keys_are_enabled() {
        let database = Database::open_in_memory().unwrap();
        let enabled: i64 = database
            .connection()
            .query_row("PRAGMA foreign_keys", [], |row| row.get(0))
            .unwrap();
        assert_eq!(enabled, 1);
    }
}
