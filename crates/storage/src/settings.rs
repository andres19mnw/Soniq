//! Configuración de la app (rutas de herramientas, preferencias, etc.) en SQLite.

use serde::{Deserialize, Serialize};

use crate::Database;
use crate::Result;

/// Claves de configuración usadas por la app de escritorio.
pub const KEY_YT_DLP: &str = "app.yt_dlp";
pub const KEY_FFMPEG: &str = "app.ffmpeg";
pub const KEY_COOKIES_TXT: &str = "app.cookies_txt";
pub const KEY_SPOTIFY_VENV: &str = "app.spotify_venv";

/// Preferencias de descargas (por defecto, como YouTube Downloader).
pub const KEY_DOWNLOAD_SETTINGS: &str = "app.downloads";
/// Preferencias de descarga de playlists.
pub const KEY_PLAYLIST_SETTINGS: &str = "app.playlists";
/// Preferencias del flujo de Metadata (cola, auto-write, paginación).
pub const KEY_METADATA_SETTINGS: &str = "app.metadata";
/// Clave heredada del umbral; se mantiene sincronizada con Metadata.
pub const KEY_MATCH_THRESHOLD: &str = "app.match_threshold";
pub const DEFAULT_MATCH_THRESHOLD: i64 = 80;
/// Fecha (texto libre) en que se configuraron las cookies de YouTube.
pub const KEY_COOKIES_CONFIGURED_AT: &str = "app.cookies_configured_at";

/// Valores por defecto para descargas individuales.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct DownloadSettings {
    pub quality: String,
    pub container: String,
    pub embed_thumbnail: bool,
    pub embed_metadata: bool,
}

impl Default for DownloadSettings {
    fn default() -> Self {
        Self {
            quality: "best".to_string(),
            container: "auto".to_string(),
            embed_thumbnail: true,
            embed_metadata: true,
        }
    }
}

/// Valores por defecto para descargas de playlist.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct PlaylistSettings {
    pub quality: String,
    pub container: String,
    pub embed_thumbnail: bool,
    pub embed_metadata: bool,
    pub skip_existing: bool,
    pub retries: u32,
    pub tracks_per_page: u32,
}

impl Default for PlaylistSettings {
    fn default() -> Self {
        Self {
            quality: "best".to_string(),
            container: "auto".to_string(),
            embed_thumbnail: true,
            embed_metadata: true,
            skip_existing: false,
            retries: 2,
            tracks_per_page: 100,
        }
    }
}

/// Valores por defecto de Metadata/Inspect.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct MetadataSettings {
    pub prefetch_delay_ms: u32,
    pub prefetch_count: u32,
    pub prefetch_lyrics: bool,
    pub auto_write_enabled: bool,
    pub auto_write_threshold: i64,
    pub files_per_page: u32,
}

impl Default for MetadataSettings {
    fn default() -> Self {
        Self {
            prefetch_delay_ms: 3000,
            prefetch_count: 1,
            prefetch_lyrics: true,
            auto_write_enabled: true,
            auto_write_threshold: DEFAULT_MATCH_THRESHOLD,
            files_per_page: 100,
        }
    }
}

fn normalize_quality(value: &str) -> String {
    match value.trim().to_ascii_lowercase().as_str() {
        "best" | "high" | "medium" | "low" => value.trim().to_ascii_lowercase(),
        _ => "best".to_string(),
    }
}

fn normalize_container(value: &str) -> String {
    match value.trim().to_ascii_lowercase().as_str() {
        "auto" | "m4a" | "opus" | "original" => value.trim().to_ascii_lowercase(),
        _ => "auto".to_string(),
    }
}

impl DownloadSettings {
    fn sanitized(mut self) -> Self {
        self.quality = normalize_quality(&self.quality);
        self.container = normalize_container(&self.container);
        self
    }
}

impl PlaylistSettings {
    fn sanitized(mut self) -> Self {
        self.quality = normalize_quality(&self.quality);
        self.container = normalize_container(&self.container);
        self.retries = self.retries.min(5);
        self.tracks_per_page = self.tracks_per_page.clamp(10, 1000);
        self
    }
}

impl MetadataSettings {
    fn sanitized(mut self) -> Self {
        self.prefetch_delay_ms = self.prefetch_delay_ms.min(10_000);
        self.prefetch_count = self.prefetch_count.clamp(1, 10);
        self.auto_write_threshold = self.auto_write_threshold.clamp(0, 100);
        self.files_per_page = self.files_per_page.clamp(25, 1000);
        self
    }
}

/// Lee un valor de configuración por su clave. Devuelve `None` si no existe.
pub fn get_setting(db: &Database, key: &str) -> Result<Option<String>> {
    let mut stmt = db
        .connection()
        .prepare("SELECT value FROM app_settings WHERE key = ?1")?;
    let mut rows = stmt.query([key])?;
    if let Some(row) = rows.next()? {
        let value: String = row.get(0)?;
        Ok(Some(value))
    } else {
        Ok(None)
    }
}

/// Guarda (o actualiza) un valor de configuración por su clave.
pub fn set_setting(db: &mut Database, key: &str, value: &str) -> Result<()> {
    db.connection_mut().execute(
        "INSERT INTO app_settings (key, value) VALUES (?1, ?2) ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        [key, value],
    )?;
    Ok(())
}

/// Lee los cuatro valores de configuración de la app de escritorio.
pub fn load_app_settings(db: &Database) -> Result<crate::AppSettingsDto> {
    Ok(crate::AppSettingsDto {
        yt_dlp: get_setting(db, KEY_YT_DLP)?.unwrap_or_default(),
        ffmpeg: get_setting(db, KEY_FFMPEG)?.unwrap_or_default(),
        cookies_txt: get_setting(db, KEY_COOKIES_TXT)?.unwrap_or_default(),
        spotify_venv: get_setting(db, KEY_SPOTIFY_VENV)?.unwrap_or_default(),
    })
}

/// Persiste los cuatro valores de configuración de la app de escritorio.
pub fn save_app_settings(db: &mut Database, dto: &crate::AppSettingsDto) -> Result<()> {
    set_setting(db, KEY_YT_DLP, &dto.yt_dlp)?;
    set_setting(db, KEY_FFMPEG, &dto.ffmpeg)?;
    set_setting(db, KEY_COOKIES_TXT, &dto.cookies_txt)?;
    set_setting(db, KEY_SPOTIFY_VENV, &dto.spotify_venv)?;
    Ok(())
}

/// Lee las preferencias de descargas individuales (defaults YTDL).
pub fn load_download_settings(db: &Database) -> Result<DownloadSettings> {
    let raw = get_setting(db, KEY_DOWNLOAD_SETTINGS)?;
    let parsed = raw
        .as_deref()
        .and_then(|value| serde_json::from_str::<DownloadSettings>(value).ok())
        .unwrap_or_default();
    Ok(parsed.sanitized())
}

/// Persiste las preferencias de descargas individuales.
pub fn save_download_settings(db: &mut Database, settings: &DownloadSettings) -> Result<()> {
    let normalized = settings.clone().sanitized();
    let json = serde_json::to_string(&normalized).map_err(|source| crate::StorageError::Json {
        path: std::path::PathBuf::from(KEY_DOWNLOAD_SETTINGS),
        source,
    })?;
    set_setting(db, KEY_DOWNLOAD_SETTINGS, &json)
}

/// Lee las preferencias de descargas de playlists (defaults YTDL).
pub fn load_playlist_settings(db: &Database) -> Result<PlaylistSettings> {
    let raw = get_setting(db, KEY_PLAYLIST_SETTINGS)?;
    let parsed = raw
        .as_deref()
        .and_then(|value| serde_json::from_str::<PlaylistSettings>(value).ok())
        .unwrap_or_default();
    Ok(parsed.sanitized())
}

/// Persiste las preferencias de descargas de playlists.
pub fn save_playlist_settings(db: &mut Database, settings: &PlaylistSettings) -> Result<()> {
    let normalized = settings.clone().sanitized();
    let json = serde_json::to_string(&normalized).map_err(|source| crate::StorageError::Json {
        path: std::path::PathBuf::from(KEY_PLAYLIST_SETTINGS),
        source,
    })?;
    set_setting(db, KEY_PLAYLIST_SETTINGS, &json)
}

/// Lee las preferencias de Metadata; si aún no existe el JSON, migra el
/// umbral heredado `app.match_threshold`.
pub fn load_metadata_settings(db: &Database) -> Result<MetadataSettings> {
    if let Some(raw) = get_setting(db, KEY_METADATA_SETTINGS)? {
        if let Ok(parsed) = serde_json::from_str::<MetadataSettings>(&raw) {
            return Ok(parsed.sanitized());
        }
    }
    let mut settings = MetadataSettings::default();
    if let Some(legacy) = get_setting(db, KEY_MATCH_THRESHOLD)? {
        if let Ok(value) = legacy.trim().parse::<i64>() {
            settings.auto_write_threshold = value.clamp(0, 100);
        }
    }
    Ok(settings.sanitized())
}

/// Persiste las preferencias de Metadata y mantiene `app.match_threshold`
/// sincronizado para compatibilidad con versiones anteriores.
pub fn save_metadata_settings(db: &mut Database, settings: &MetadataSettings) -> Result<()> {
    let normalized = settings.clone().sanitized();
    let json = serde_json::to_string(&normalized).map_err(|source| crate::StorageError::Json {
        path: std::path::PathBuf::from(KEY_METADATA_SETTINGS),
        source,
    })?;
    set_setting(db, KEY_METADATA_SETTINGS, &json)?;
    set_setting(
        db,
        KEY_MATCH_THRESHOLD,
        &normalized.auto_write_threshold.to_string(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Database;

    #[test]
    fn defaults_match_youtube_downloader() {
        let downloads = DownloadSettings::default();
        assert_eq!(downloads.quality, "best");
        assert_eq!(downloads.container, "auto");
        assert!(downloads.embed_thumbnail);
        assert!(downloads.embed_metadata);

        let playlist = PlaylistSettings::default();
        assert!(!playlist.skip_existing);
        assert_eq!(playlist.retries, 2);
        assert_eq!(playlist.tracks_per_page, 100);

        let metadata = MetadataSettings::default();
        assert_eq!(metadata.prefetch_delay_ms, 3000);
        assert_eq!(metadata.prefetch_count, 1);
        assert!(metadata.prefetch_lyrics);
        assert!(metadata.auto_write_enabled);
        assert_eq!(metadata.auto_write_threshold, 80);
        assert_eq!(metadata.files_per_page, 100);
    }

    #[test]
    fn download_and_playlist_settings_roundtrip_and_sanitize() {
        let mut db = Database::open_in_memory().unwrap();
        let mut downloads = load_download_settings(&db).unwrap();
        assert_eq!(downloads, DownloadSettings::default());
        downloads.quality = "high".into();
        downloads.container = "opus".into();
        save_download_settings(&mut db, &downloads).unwrap();
        assert_eq!(load_download_settings(&db).unwrap(), downloads);

        let mut playlist = PlaylistSettings {
            quality: "raro".into(),
            container: "mp3".into(),
            retries: 99,
            tracks_per_page: 1,
            ..Default::default()
        };
        save_playlist_settings(&mut db, &playlist).unwrap();
        playlist = load_playlist_settings(&db).unwrap();
        assert_eq!(playlist.quality, "best");
        assert_eq!(playlist.container, "auto");
        assert_eq!(playlist.retries, 5);
        assert_eq!(playlist.tracks_per_page, 10);
    }

    #[test]
    fn metadata_settings_migrates_legacy_threshold_and_syncs_key() {
        let mut db = Database::open_in_memory().unwrap();
        set_setting(&mut db, KEY_MATCH_THRESHOLD, "65").unwrap();
        let loaded = load_metadata_settings(&db).unwrap();
        assert_eq!(loaded.auto_write_threshold, 65);

        let mut updated = loaded;
        updated.auto_write_threshold = 90;
        save_metadata_settings(&mut db, &updated).unwrap();
        assert_eq!(
            get_setting(&db, KEY_MATCH_THRESHOLD).unwrap().as_deref(),
            Some("90")
        );
        assert_eq!(
            load_metadata_settings(&db).unwrap().auto_write_threshold,
            90
        );
    }
}
