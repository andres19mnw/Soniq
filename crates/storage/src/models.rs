//! Modelos persistidos en SQLite.

use soniq_core::{LyricsStatus, ReviewState, SyncRunStatus, TrackStatus};
use std::env;
use std::path::PathBuf;

/// Fila de la tabla `tracks` (manifiesto local).
#[derive(Debug, Clone, PartialEq)]
pub struct TrackRecord {
    pub video_id: String,
    pub yt_url: Option<String>,
    pub title: String,
    pub artist: String,
    pub album: String,
    pub duration_ms: i64,
    pub local_path: Option<String>,
    pub file_size: Option<i64>,
    pub file_mtime_ns: Option<i64>,
    pub status: TrackStatus,
    pub metadata_score: Option<f64>,
    pub lyrics_status: LyricsStatus,
    pub lyrics_provider: Option<String>,
    pub metadata_provider: Option<String>,
    pub cover_width: Option<i64>,
    pub cover_height: Option<i64>,
    pub last_seen_yt_at: Option<i64>,
    pub last_error: Option<String>,
    pub updated_at: i64,
}

impl TrackRecord {
    /// Construye una pista pendiente con los datos mínimos.
    pub fn pending(video_id: impl Into<String>, title: impl Into<String>) -> Self {
        Self {
            video_id: video_id.into(),
            yt_url: None,
            title: title.into(),
            artist: String::new(),
            album: String::new(),
            duration_ms: 0,
            local_path: None,
            file_size: None,
            file_mtime_ns: None,
            status: TrackStatus::Pending,
            metadata_score: None,
            lyrics_status: LyricsStatus::None,
            lyrics_provider: None,
            metadata_provider: None,
            cover_width: None,
            cover_height: None,
            last_seen_yt_at: None,
            last_error: None,
            updated_at: 0,
        }
    }
}

/// Fila de la tabla `playlists`.
#[derive(Debug, Clone, PartialEq)]
pub struct PlaylistRecord {
    pub id: i64,
    pub source_key: String,
    pub title: String,
    pub m3u_path: String,
    pub linked_folder: Option<String>,
    pub youtube_url: Option<String>,
    pub approved_snapshot: Option<i64>,
    pub updated_at: i64,
}

/// Fila de membresía `playlist_tracks` con estado de revisión y `.m3u`.
#[derive(Debug, Clone, PartialEq)]
pub struct PlaylistTrackRecord {
    pub playlist_id: i64,
    pub video_id: String,
    pub yt_position: Option<i64>,
    pub in_yt_current: bool,
    pub in_m3u: bool,
    pub m3u_position: Option<i64>,
    pub review_state: ReviewState,
    pub approved_at: Option<i64>,
}

/// Fila de la tabla `playlist_snapshots`.
#[derive(Debug, Clone, PartialEq)]
pub struct SnapshotRecord {
    pub id: i64,
    pub playlist_id: i64,
    pub version: i64,
    pub approved_at: i64,
    pub notes: Option<String>,
}

/// Fila de la tabla `playlist_snapshot_entries`.
#[derive(Debug, Clone, PartialEq)]
pub struct SnapshotEntry {
    pub position: i64,
    pub video_id: Option<String>,
    pub entry_path: String,
    pub extinf_ms: i64,
    pub extinf_title: String,
    pub is_locked: bool,
}

/// Snapshot aprobado con sus entradas ordenadas.
#[derive(Debug, Clone, PartialEq)]
pub struct Snapshot {
    pub record: SnapshotRecord,
    pub entries: Vec<SnapshotEntry>,
}

impl Snapshot {
    /// `true` si la entrada indicada está bloqueada por el snapshot.
    pub fn is_locked(&self, position: i64) -> bool {
        self.entries
            .iter()
            .find(|entry| entry.position == position)
            .map(|entry| entry.is_locked)
            .unwrap_or(false)
    }
}

/// Fila de la tabla `metadata_cache`.
#[derive(Debug, Clone, PartialEq)]
pub struct MetadataCacheEntry {
    pub abs_path: String,
    pub size_bytes: i64,
    pub mtime_ns: i64,
    pub title: String,
    pub artist: String,
    pub album: String,
    pub duration_ms: i64,
    pub updated_at: i64,
}

/// Fila de la tabla `recent_playlists`.
#[derive(Debug, Clone, PartialEq)]
pub struct RecentPlaylist {
    pub m3u_path: String,
    pub last_opened_at: i64,
}

/// Fila de la tabla `sync_runs`.
#[derive(Debug, Clone, PartialEq)]
pub struct SyncRunRecord {
    pub id: i64,
    pub started_at: i64,
    pub finished_at: Option<i64>,
    pub dry_run: bool,
    pub status: SyncRunStatus,
    pub summary_json: Option<String>,
}

/// Estado de una entrada del historial de descargas.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DownloadHistoryStatus {
    Completed,
    Failed,
    Cancelled,
}

impl DownloadHistoryStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
        }
    }
}

impl std::str::FromStr for DownloadHistoryStatus {
    type Err = String;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value.trim().to_ascii_lowercase().as_str() {
            "completed" => Ok(Self::Completed),
            "failed" => Ok(Self::Failed),
            "cancelled" => Ok(Self::Cancelled),
            other => Err(format!("estado de descarga desconocido: {other}")),
        }
    }
}

/// Fila del historial persistente de descargas (`download_history`).
#[derive(Debug, Clone, PartialEq)]
pub struct DownloadHistoryEntry {
    pub id: i64,
    pub url: String,
    pub video_id: Option<String>,
    pub title: String,
    pub artist: Option<String>,
    pub thumbnail_url: Option<String>,
    pub duration_ms: Option<i64>,
    pub output_dir: String,
    pub filepath: Option<String>,
    pub status: DownloadHistoryStatus,
    pub error: Option<String>,
    pub options_json: String,
    pub created_at: i64,
    pub updated_at: i64,
}

impl DownloadHistoryEntry {
    /// Crea una entrada vacía (id 0) lista para insertar.
    pub fn new(title: impl Into<String>) -> Self {
        Self {
            id: 0,
            url: String::new(),
            video_id: None,
            title: title.into(),
            artist: None,
            thumbnail_url: None,
            duration_ms: None,
            output_dir: String::new(),
            filepath: None,
            status: DownloadHistoryStatus::Completed,
            error: None,
            options_json: "{}".to_string(),
            created_at: 0,
            updated_at: 0,
        }
    }
}

/// Entrada genérica del historial de navegación (`app_history`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppHistoryEntry {
    pub namespace: String,
    pub value: String,
    pub used_at: i64,
}

/// Configuración de la app de escritorio (rutas de herramientas, etc.).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct AppSettingsDto {
    pub yt_dlp: String,
    pub ffmpeg: String,
    pub cookies_txt: String,
    pub spotify_venv: String,
}

impl AppSettingsDto {
    /// Ruta a la base de datos SQLite (`SONIQ_DB` o `./soniq.db`).
    pub fn db_path(&self) -> PathBuf {
        match env::var("SONIQ_DB") {
            Ok(v) if !v.is_empty() => PathBuf::from(v),
            _ => PathBuf::from("soniq.db"),
        }
    }
}
