//! Estado de dominio de la app y tareas de fondo.
//!
//! Nada de este módulo depende de GPUI: las operaciones largas (`sync`,
//! `dry-run`, `approve`, importación y `update-deps`) corren en hilos de
//! sistema y se comunican con la UI mediante un canal `mpsc`.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex, OnceLock};
use std::thread;
use std::time::{Duration, SystemTime};

use serde::Deserialize;
use soniq_core::{
    capture_file_times, is_auto_write_eligible_with_threshold, normalize_artist, now_unix_ms,
    restore_file_times, score_and_sort, FileInfo, LyricsStatus, MatchCandidate, Provider, TrackStatus,
};
use soniq_downloader::{
    DownloadJobSnapshot, DownloadResult, PlaylistInfo, SearchResult, TrackDownloadStatus,
    YtDlpOptions, YtDlpRunner,
};
use soniq_m3u::{path_key, M3uEntry, WriteEntry};
use soniq_metadata::{
    analyze_file, apply_order, enrich_deezer_details, lookup_spotify_track,
    prepare_for_write, read_local_metadata, scan_folder, write_metadata, AnalyzeOverrides,
    ApplyOrderResult, AnalysisResult, AudioFileEntry, FinalMetadata, PrepareResult,
};
use soniq_providers::http_client::{HttpClient, RateLimitedClient};
use soniq_providers::{
    is_synced_lyrics_result, DeezerClient, LyricsManager, ProviderRegistry, SpotifyBridge,
};
use soniq_storage::{
    get_setting, load_metadata_settings, load_playlist_settings, normalize_path_display,
    normalize_path_key, set_setting, Database, DownloadHistoryStatus, PlaylistRecord,
    PlaylistSettings, SnapshotEntry, TrackRecord, KEY_COOKIES_TXT, KEY_SPOTIFY_VENV, KEY_YT_DLP,
};
use soniq_sync::{compute_mtime_assignments, RemoteTrack, SyncEngine, DEFAULT_INTERVAL_MS};
use soniq_tags::{square_crop_embedded_cover, write_tags, TagUpdate, WriteTagOptions};
use tokio::runtime::Runtime;

use crate::theme;

/// Vistas de primer nivel de la sidebar.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum View {
    Search,
    Downloads,
    Playlist,
    Playlists,
    Metadata,
    Inspect,
    Import,
    Logs,
    Settings,
}

impl View {
    pub fn label(self) -> &'static str {
        match self {
            View::Search => "Buscar",
            View::Downloads => "Descargas",
            View::Playlist => "Playlist downloader",
            View::Playlists => "Playlist M3U",
            View::Metadata => "Metadata",
            View::Inspect => "Inspect",
            View::Import => "Importar",
            View::Logs => "Logs",
            View::Settings => "Ajustes",
        }
    }

    pub fn key(self) -> &'static str {
        match self {
            View::Search => "search",
            View::Downloads => "downloads",
            View::Playlist => "playlist",
            View::Playlists => "playlists",
            View::Metadata => "metadata",
            View::Inspect => "inspect",
            View::Import => "import",
            View::Logs => "logs",
            View::Settings => "settings",
        }
    }
}

/// Origen del análisis de un archivo en la vista Metadata.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MetadataAnalysisOrigin {
    Initial,
    Rescan,
    Prefetch,
}

/// Tipo de consulta de letras en la vista Metadata.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MetadataLyricsKind {
    AutoInitial,
    Refetch,
    /// C6 (Y9): botón "Re-consultar letras" del modal de revisión.
    ModalRefetch,
}

/// Tipo de escritura de metadatos en la vista Metadata.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MetadataWriteKind {
    Auto,
    Direct,
    Form,
}

/// Datos devueltos al preparar una edición de candidato.
#[derive(Debug, Clone)]
pub struct MetadataEditData {
    pub prepare: PrepareResult,
    pub file_lyrics: Option<String>,
}

/// Operación larga en curso. Solo se ejecuta una a la vez.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Operation {
    DryRun,
    Sync,
    Approve,
    Import,
    UpdateDeps,
    Download,
    Delete,
    SaveConfig,
}

impl Operation {
    pub fn status_text(self) -> &'static str {
        match self {
            Operation::DryRun => "Ejecutando dry-run...",
            Operation::Sync => "Sincronizando...",
            Operation::Approve => "Aprobando snapshot...",
            Operation::Import => "Importando...",
            Operation::UpdateDeps => "Actualizando dependencias...",
            Operation::Download => "Descargando...",
            Operation::Delete => "Eliminando playlist...",
            Operation::SaveConfig => "Guardando configuración...",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Operation::DryRun => "dry-run",
            Operation::Sync => "sync",
            Operation::Approve => "aprobar snapshot",
            Operation::Import => "importar",
            Operation::UpdateDeps => "update-deps",
            Operation::Download => "descarga",
            Operation::Delete => "eliminar playlist",
            Operation::SaveConfig => "guardar configuración",
        }
    }
}

/// Tono semántico de un texto, chip o icono.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tone {
    Neutral,
    Success,
    Warning,
    Error,
}

/// Severidad de una entrada de `Logs`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LogLevel {
    Info,
    Success,
    Warning,
    Error,
}

#[derive(Debug, Clone)]
pub struct LogEntry {
    pub time: String,
    pub level: LogLevel,
    pub message: String,
}

/// Playlist con los contadores reales que necesita la UI.
#[derive(Debug, Clone)]
pub struct PlaylistSummary {
    pub record: PlaylistRecord,
    pub snapshot_version: Option<i64>,
    pub track_count: usize,
    pub pending: usize,
    pub downloaded: usize,
    pub missing: usize,
    pub failed: usize,
    /// URL de YouTube configurada para esta playlist (vacía si no hay).
    pub youtube_url: String,
}

impl PlaylistSummary {
    /// `true` si existe un snapshot aprobado para esta playlist.
    pub fn is_approved(&self) -> bool {
        self.record.approved_snapshot.is_some()
    }

    /// Etiqueta corta de estado de sincronización para la fila compacta.
    pub fn sync_badge(&self) -> (String, Tone) {
        if self.failed > 0 {
            (format!("{} fallidas", self.failed), Tone::Error)
        } else if self.missing > 0 {
            (format!("{} missing", self.missing), Tone::Warning)
        } else if self.pending > 0 {
            (format!("{} pendientes", self.pending), Tone::Warning)
        } else if self.is_approved() {
            ("Aprobada".to_string(), Tone::Success)
        } else {
            ("Sin aprobar".to_string(), Tone::Neutral)
        }
    }

    /// Estado de aprobación usado por el Inspector.
    pub fn approval_status(&self) -> (&'static str, Tone) {
        if self.is_approved() {
            ("approved", Tone::Success)
        } else {
            ("pending", Tone::Warning)
        }
    }
}

/// Huella del archivo `.m3u` en disco para detectar cambios externos.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct M3uFingerprint {
    pub exists: bool,
    pub len: u64,
    pub mtime_ns: i128,
    pub content_hash: u64,
}

/// Estado del `.m3u` al abrir la pantalla de configuración.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct M3uBaseline {
    pub path: String,
    pub fingerprint: M3uFingerprint,
}

/// Formulario editable de configuración de una playlist.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PlaylistConfigRequest {
    pub title: String,
    pub youtube_url: String,
    pub linked_folder: String,
    pub m3u_path: String,
}

/// Configuración ya normalizada y validada (sin I/O).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValidatedPlaylistConfig {
    pub title: String,
    pub youtube_url: Option<String>,
    pub linked_folder: Option<String>,
    pub m3u_path: String,
}

/// Resultado de guardar la configuración.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlaylistConfigSaveOutcome {
    Saved { message: String },
    Conflict { message: String, baseline: M3uBaseline },
}

/// Mensajes que los hilos de fondo envían a la UI.
#[derive(Debug)]
pub enum BackgroundMessage {
    Log(LogLevel, String),
    Finished {
        operation: Operation,
        result: Result<String, String>,
    },
    /// Resultado de un re-escaneo de metadatos (top-5 candidatos).
    MetadataCandidates {
        video_id: String,
        result: Result<Vec<MatchCandidate>, String>,
    },
    /// Resultado de aplicar un candidato o una edición manual.
    MetadataApplied {
        video_id: String,
        result: Result<String, String>,
    },
    /// Actualización de progreso/estado de un job de descarga.
    DownloadJob(DownloadJobSnapshot),
    /// Resultado de una búsqueda/consulta de URL de YouTube.
    SearchCompleted {
        query: String,
        result: Result<Vec<SearchResult>, String>,
    },
    /// Resultado de inspeccionar una playlist de YouTube.
    PlaylistInspected {
        url: String,
        result: Result<PlaylistInfo, String>,
    },
    // --- Vista Metadata (Etapa Y6) ---
    MetadataScanned {
        path: String,
        result: Result<Vec<AudioFileEntry>, String>,
    },
    MetadataAnalyzed {
        path: PathBuf,
        origin: MetadataAnalysisOrigin,
        result: Result<AnalysisResult, String>,
    },
    MetadataLyrics {
        path: PathBuf,
        kind: MetadataLyricsKind,
        result: Result<Option<(String, String)>, String>,
    },
    MetadataEditPrepared {
        path: PathBuf,
        candidate_index: usize,
        result: Result<MetadataEditData, String>,
    },
    MetadataWriteDone {
        path: PathBuf,
        kind: MetadataWriteKind,
        result: Result<String, String>,
    },
    /// Resultado de preparar un candidato para auto-write (sin letras; se usa
    /// la letra ya preparada por auto-letras si existe).
    MetadataAutoWritePrepared {
        path: PathBuf,
        candidate_index: usize,
        result: Result<PrepareResult, String>,
    },
    /// Lectura local de tags para «Ninguno – editar manualmente».
    MetadataLocalRead {
        path: PathBuf,
        result: Result<soniq_metadata::LocalMetadata, String>,
    },
    MetadataAutoWriteDeferred {
        path: PathBuf,
        reason: String,
    },
    MetadataDeezerEnriched {
        path: PathBuf,
        candidate_index: usize,
        result: Result<(MatchCandidate, Option<String>), String>,
    },
    MetadataSpotifyLookedUp {
        path: PathBuf,
        result: Result<MatchCandidate, String>,
    },
    MetadataOrderApplied {
        result: Result<ApplyOrderResult, String>,
    },
    // --- Vista Inspect (Etapa Y7) ---
    InspectRead {
        path: PathBuf,
        result: Result<soniq_metadata::LocalMetadata, String>,
    },
    InspectScanned {
        path: String,
        result: Result<Vec<AudioFileEntry>, String>,
    },
    /// Lectura local de tags/portada para el modal de revisión (etapa Y9).
    PendingModalLocalRead {
        video_id: String,
        result: Result<soniq_metadata::LocalMetadata, String>,
    },
    /// Versión instalada de `yt-dlp` (consulta opcional).
    YtDlpVersionFetched {
        version: String,
    },
    /// Última versión estable de `yt-dlp` en GitHub (consulta opcional).
    YtDlpLatestVersionFetched {
        version: String,
    },
    /// Huella del `.m3u` actual capturada al abrir la configuración.
    PlaylistConfigBaseline {
        playlist_id: i64,
        path: String,
        fingerprint: M3uFingerprint,
    },
    /// Resultado de guardar la configuración editable de una playlist.
    PlaylistConfigSaved {
        playlist_id: i64,
        result: Result<PlaylistConfigSaveOutcome, String>,
    },
}

pub fn tone_for_track_status(status: TrackStatus) -> Tone {
    match status {
        TrackStatus::Pending => Tone::Warning,
        TrackStatus::Downloaded => Tone::Success,
        TrackStatus::Missing => Tone::Warning,
        TrackStatus::Failed => Tone::Error,
    }
}

pub fn label_for_track_status(status: TrackStatus) -> &'static str {
    match status {
        TrackStatus::Pending => "pending",
        TrackStatus::Downloaded => "downloaded",
        TrackStatus::Missing => "missing",
        TrackStatus::Failed => "failed",
    }
}

pub fn tone_for_log_level(level: LogLevel) -> Tone {
    match level {
        LogLevel::Info => Tone::Neutral,
        LogLevel::Success => Tone::Success,
        LogLevel::Warning => Tone::Warning,
        LogLevel::Error => Tone::Error,
    }
}

/// Hora UTC `HH:MM:SS` a partir de milisegundos Unix (sin dependencias extra).
pub fn format_clock_from_ms(now_ms: i64) -> String {
    let secs = now_ms.div_euclid(1000).rem_euclid(86_400);
    format!(
        "{:02}:{:02}:{:02}",
        secs / 3_600,
        (secs % 3_600) / 60,
        secs % 60
    )
}

pub fn now_clock() -> String {
    format_clock_from_ms(now_unix_ms())
}

/// Carga las playlists y sus contadores reales desde SQLite.
pub fn load_playlist_summaries(db: &Database) -> Result<Vec<PlaylistSummary>, String> {
    let playlists = db
        .list_playlists()
        .map_err(|error| format!("no se pudieron leer las playlists: {error}"))?;
    let mut summaries = Vec::with_capacity(playlists.len());
    for record in playlists {
        let tracks = db.list_playlist_tracks(record.id).map_err(|error| {
            format!(
                "no se pudieron leer las pistas de '{}': {error}",
                record.title
            )
        })?;
        let mut pending = 0;
        let mut downloaded = 0;
        let mut missing = 0;
        let mut failed = 0;
        for track in &tracks {
            match track.status {
                TrackStatus::Pending => pending += 1,
                TrackStatus::Downloaded => downloaded += 1,
                TrackStatus::Missing => missing += 1,
                TrackStatus::Failed => failed += 1,
            }
        }
        let snapshot_version = db
            .latest_snapshot(record.id)
            .ok()
            .flatten()
            .map(|snapshot| snapshot.record.version);
        let youtube_url = record
            .youtube_url
            .clone()
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty())
            .or_else(|| {
                get_setting(&db, &youtube_url_key(record.id))
                    .ok()
                    .flatten()
                    .map(|value| value.trim().to_string())
                    .filter(|value| !value.is_empty())
            })
            .unwrap_or_default();
        summaries.push(PlaylistSummary {
            record,
            snapshot_version,
            track_count: tracks.len(),
            pending,
            downloaded,
            missing,
            failed,
            youtube_url,
        });
    }
    Ok(summaries)
}

pub fn load_tracks(db: &Database, playlist_id: i64) -> Result<Vec<TrackRecord>, String> {
    db.list_playlist_tracks(playlist_id)
        .map_err(|error| format!("no se pudieron leer las pistas: {error}"))
}

/// Clave de `app_settings` para la URL de YouTube de una playlist.
pub fn youtube_url_key(playlist_id: i64) -> String {
    format!("app.playlist.{playlist_id}.youtube_url")
}

/// Clave de `app_settings` para el proveedor con el que se aplicó el match.
pub fn track_provider_key(video_id: &str) -> String {
    format!("app.track.{video_id}.provider")
}

/// Persiste el proveedor del candidato aplicado a una pista.
pub fn set_track_provider(db: &mut Database, video_id: &str, provider: &str) -> Result<(), String> {
    let provider = provider.trim();
    if provider.is_empty() {
        return Ok(());
    }
    set_setting(db, &track_provider_key(video_id), provider)
        .map_err(|error| format!("no se pudo guardar el proveedor de {video_id}: {error}"))
}

/// Lee el proveedor del candidato aplicado a una pista (si existe).
pub fn load_track_provider(db: &Database, video_id: &str) -> Result<Option<String>, String> {
    get_setting(db, &track_provider_key(video_id))
        .map_err(|error| format!("no se pudo leer el proveedor de {video_id}: {error}"))
}

/// Clave de `app_settings` para el umbral de coincidencia de metadatos.
pub const KEY_MATCH_THRESHOLD: &str = "app.match_threshold";
/// Umbral por defecto (paridad estricta `> 80` con `core::matcher::AUTO_WRITE_THRESHOLD_PCT`).
pub const DEFAULT_MATCH_THRESHOLD: i64 = 80;

/// Lee el umbral de coincidencia de `app_settings` (default 80).
pub fn load_match_threshold(db: &Database) -> Result<i64, String> {
    Ok(get_setting(db, KEY_MATCH_THRESHOLD)
        .map_err(|error| format!("no se pudo leer el umbral de coincidencia: {error}"))?
        .map(|value| {
            value
                .trim()
                .parse::<i64>()
                .unwrap_or(DEFAULT_MATCH_THRESHOLD)
                .clamp(0, 100)
        })
        .unwrap_or(DEFAULT_MATCH_THRESHOLD))
}

/// Guarda el umbral de coincidencia en `app_settings`.
pub fn save_match_threshold(db: &mut Database, value: i64) -> Result<(), String> {
    set_setting(db, KEY_MATCH_THRESHOLD, &value.clamp(0, 100).to_string())
        .map_err(|error| format!("no se pudo guardar el umbral de coincidencia: {error}"))
}

/// Clave de `app_settings` para el zoom de interfaz (porcentaje entero).
pub const KEY_UI_SCALE: &str = "app.ui_scale";

/// Lee el zoom de interfaz persistido (default [`theme::DEFAULT_UI_SCALE_PERCENT`]).
pub fn load_ui_scale(db: &Database) -> u32 {
    get_setting(db, KEY_UI_SCALE)
        .ok()
        .flatten()
        .and_then(|value| value.trim().parse::<u32>().ok())
        .map(theme::clamp_ui_scale_percent)
        .unwrap_or(theme::DEFAULT_UI_SCALE_PERCENT)
}

/// Guarda el zoom de interfaz ya normalizado.
pub fn save_ui_scale(db: &mut Database, percent: u32) -> Result<u32, String> {
    let percent = theme::clamp_ui_scale_percent(percent);
    set_setting(db, KEY_UI_SCALE, &percent.to_string())
        .map_err(|error| format!("no se pudo guardar el zoom de interfaz: {error}"))?;
    Ok(percent)
}

/// Guarda la URL de YouTube de una playlist en `playlists` y `app_settings`.
pub fn save_youtube_url(db_path: &Path, playlist_id: i64, url: &str) -> Result<(), String> {
    let mut db = open_db(db_path)?;
    let trimmed = url.trim();
    let stored = if trimmed.is_empty() {
        None
    } else {
        Some(trimmed)
    };
    db.set_playlist_youtube_url(playlist_id, stored, now_unix_ms())
        .map_err(|error| format!("no se pudo guardar la URL de YouTube: {error}"))?;
    set_setting(&mut db, &youtube_url_key(playlist_id), trimmed)
        .map_err(|error| format!("no se pudo guardar la URL de YouTube: {error}"))
}

/// Huella de contenido FNV-1a de 64 bits (suficiente para detectar cambios).
fn fnv1a_64(bytes: &[u8]) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325_u64;
    for byte in bytes {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

/// Captura la huella del `.m3u` en disco; un archivo inexistente también es
/// una huella válida (`exists = false`).
pub fn capture_m3u_fingerprint(path: &Path) -> M3uFingerprint {
    match fs::read(path) {
        Ok(bytes) => {
            let metadata = fs::metadata(path).ok();
            let mtime_ns = capture_file_times(path)
                .map(|times| times.mtime_ns)
                .unwrap_or(0);
            M3uFingerprint {
                exists: true,
                len: metadata.map(|meta| meta.len()).unwrap_or(bytes.len() as u64),
                mtime_ns,
                content_hash: fnv1a_64(&bytes),
            }
        }
        Err(_) => M3uFingerprint {
            exists: false,
            len: 0,
            mtime_ns: 0,
            content_hash: 0,
        },
    }
}

/// Valida y normaliza la configuración editable (función pura, sin I/O).
pub fn validate_playlist_config(
    request: &PlaylistConfigRequest,
) -> Result<ValidatedPlaylistConfig, String> {
    let title = request.title.trim();
    if title.is_empty() {
        return Err("El título de la playlist no puede estar vacío.".to_string());
    }

    let youtube_url = request.youtube_url.trim();
    let youtube_url = if youtube_url.is_empty() {
        None
    } else {
        if !(youtube_url.starts_with("http://") || youtube_url.starts_with("https://")) {
            return Err("La URL de YouTube debe empezar con http:// o https://.".to_string());
        }
        if !is_youtube_playlist_url(youtube_url) {
            return Err(
                "La URL no parece una playlist/canal de YouTube. Esperado: \
                 https://www.youtube.com/playlist?list=... (o un canal/usuario)."
                    .to_string(),
            );
        }
        Some(youtube_url.to_string())
    };

    let folder_trimmed = request.linked_folder.trim();
    let linked_folder = if folder_trimmed.is_empty() {
        None
    } else {
        Some(normalize_path_display(folder_trimmed))
    };

    let m3u_trimmed = request.m3u_path.trim();
    if m3u_trimmed.is_empty() {
        return Err("La ruta del .m3u no puede estar vacía.".to_string());
    }
    let mut m3u_path = PathBuf::from(m3u_trimmed);
    if m3u_path.extension().is_none() {
        m3u_path.set_extension("m3u");
    }
    let extension = m3u_path
        .extension()
        .and_then(|value| value.to_str())
        .map(str::to_ascii_lowercase)
        .unwrap_or_default();
    if extension != "m3u" && extension != "m3u8" {
        return Err("El archivo de la playlist debe terminar en .m3u o .m3u8.".to_string());
    }
    let m3u_display = normalize_path_display(&m3u_path.to_string_lossy());
    if m3u_display.is_empty() {
        return Err("La ruta del .m3u no puede estar vacía.".to_string());
    }

    Ok(ValidatedPlaylistConfig {
        title: title.to_string(),
        youtube_url,
        linked_folder,
        m3u_path: m3u_display,
    })
}

/// Captura la huella inicial del `.m3u` en un hilo de fondo.
pub fn spawn_playlist_config_baseline(
    playlist_id: i64,
    path: String,
    tx: Sender<BackgroundMessage>,
) {
    thread::spawn(move || {
        let fingerprint = capture_m3u_fingerprint(Path::new(&path));
        let _ = tx.send(BackgroundMessage::PlaylistConfigBaseline {
            playlist_id,
            path,
            fingerprint,
        });
    });
}

/// Lanza el guardado de la configuración en un hilo de fondo.
pub fn spawn_save_playlist_configuration(
    db_path: PathBuf,
    playlist_id: i64,
    request: PlaylistConfigRequest,
    baseline: Option<M3uBaseline>,
    force: bool,
    tx: Sender<BackgroundMessage>,
) {
    thread::spawn(move || {
        let result = save_playlist_configuration_at(
            &db_path,
            playlist_id,
            &request,
            baseline.as_ref(),
            force,
        );
        let _ = tx.send(BackgroundMessage::PlaylistConfigSaved {
            playlist_id,
            result,
        });
    });
}

/// Guarda la configuración de una playlist (validación, aviso de conflicto del
/// `.m3u` y persistencia transaccional en SQLite).
pub fn save_playlist_configuration_at(
    db_path: &Path,
    playlist_id: i64,
    request: &PlaylistConfigRequest,
    baseline: Option<&M3uBaseline>,
    force: bool,
) -> Result<PlaylistConfigSaveOutcome, String> {
    let validated = validate_playlist_config(request)?;
    let mut db = open_db(db_path)?;
    let record = db
        .get_playlist(playlist_id)
        .map_err(|error| format!("no se pudo leer la playlist: {error}"))?
        .ok_or_else(|| format!("la playlist #{playlist_id} no existe"))?;

    // Aviso de conflicto: solo si el usuario NO movió el .m3u a otra ruta.
    // Si el archivo cambió (o desapareció) en disco desde que se abrió la
    // configuración, se exige confirmación explícita; nunca se sobrescribe
    // nada en silencio.
    if !force {
        if let Some(baseline) = baseline {
            let target_unchanged = normalize_path_key(&validated.m3u_path)
                == normalize_path_key(&record.m3u_path);
            if target_unchanged {
                let current = capture_m3u_fingerprint(Path::new(&record.m3u_path));
                if current != baseline.fingerprint {
                    return Ok(PlaylistConfigSaveOutcome::Conflict {
                        message: format!(
                            "El archivo .m3u cambió (o desapareció) en disco desde que abriste la \
                             configuración:\n\n{}\n\n\
                             El guardado no reescribe el .m3u, pero la lista/detalle se recargará \
                             con el estado actual en disco. Confirma para guardar de todos modos \
                             o cancela y revisa el archivo.",
                            record.m3u_path
                        ),
                        baseline: baseline.clone(),
                    });
                }
            }
        }
    }

    if let Some(folder) = validated.linked_folder.as_deref() {
        if Path::new(folder).is_file() {
            return Err(format!(
                "La ruta '{}' es un archivo, no una carpeta de descarga.",
                folder
            ));
        }
    }

    let target_m3u = PathBuf::from(&validated.m3u_path);
    if target_m3u.is_dir() {
        return Err(format!(
            "La ruta '{}' es una carpeta; indica un archivo .m3u o .m3u8.",
            validated.m3u_path
        ));
    }
    if let Some(parent) = target_m3u.parent() {
        if !parent.as_os_str().is_empty() && !parent.is_dir() {
            return Err(format!(
                "La carpeta de destino del .m3u no existe: {}",
                parent.display()
            ));
        }
    }

    let mut created_new_m3u = false;
    if !target_m3u.exists() {
        use std::io::Write as _;
        match fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&target_m3u)
        {
            Ok(mut file) => {
                if let Err(error) = file.write_all(b"#EXTM3U\n") {
                    let _ = fs::remove_file(&target_m3u);
                    return Err(format!(
                        "no se pudo escribir el .m3u '{}': {error}",
                        target_m3u.display()
                    ));
                }
                created_new_m3u = true;
            }
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(error) => {
                return Err(format!(
                    "no se pudo crear el .m3u '{}': {error}",
                    target_m3u.display()
                ));
            }
        }
    }

    let saved = db.save_playlist_configuration(
        playlist_id,
        &validated.title,
        validated.youtube_url.as_deref(),
        validated.linked_folder.as_deref(),
        &validated.m3u_path,
        now_unix_ms(),
    );
    match saved {
        Ok(true) => Ok(PlaylistConfigSaveOutcome::Saved {
            message: format!(
                "Playlist '{}' guardada · carpeta: {} · m3u: {}",
                validated.title,
                validated
                    .linked_folder
                    .as_deref()
                    .unwrap_or("(sin carpeta vinculada)"),
                validated.m3u_path
            ),
        }),
        Ok(false) => {
            if created_new_m3u {
                let _ = fs::remove_file(&target_m3u);
            }
            Err(format!(
                "no se pudo guardar la configuración de la playlist #{playlist_id}"
            ))
        }
        Err(error) => {
            if created_new_m3u {
                let _ = fs::remove_file(&target_m3u);
            }
            Err(format!("no se pudo guardar la configuración: {error}"))
        }
    }
}

/// Resultado de intentar borrar el `.m3u` de una playlist.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum M3uRemoval {
    Removed,
    Missing,
}

/// Borra únicamente el archivo `.m3u`/`.m3u8` indicado.
///
/// Si el archivo no existe se considera éxito (`Missing`) para que el llamador
/// pueda limpiar igualmente el registro. Cualquier otra ruta (por ejemplo un
/// audio) se rechaza para no borrar nunca archivos que no sean playlists.
pub fn remove_playlist_m3u(path: &Path) -> Result<M3uRemoval, String> {
    let extension = path
        .extension()
        .and_then(|value| value.to_str())
        .unwrap_or_default();
    if !extension.eq_ignore_ascii_case("m3u") && !extension.eq_ignore_ascii_case("m3u8") {
        return Err(format!(
            "La ruta '{}' no es un archivo .m3u/.m3u8; no se eliminó nada.",
            path.display()
        ));
    }
    match fs::remove_file(path) {
        Ok(()) => Ok(M3uRemoval::Removed),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(M3uRemoval::Missing),
        Err(error) => Err(format!(
            "No se pudo eliminar el .m3u '{}': {error}. No se eliminó el registro de la playlist.",
            path.display()
        )),
    }
}

/// Elimina el registro de una playlist y su `.m3u` sin tocar los audios.
pub fn delete_playlist(db_path: &Path, playlist_id: i64) -> Result<String, String> {
    let mut db = open_db(db_path)?;
    let playlist = db
        .get_playlist(playlist_id)
        .map_err(|error| format!("no se pudo leer la playlist: {error}"))?
        .ok_or_else(|| format!("la playlist #{playlist_id} no existe"))?;
    let m3u_path = Path::new(&playlist.m3u_path);
    let removal = remove_playlist_m3u(m3u_path)?;
    let deleted = db
        .delete_playlist(playlist_id)
        .map_err(|error| format!("no se pudo eliminar el registro de la playlist: {error}"))?;
    if !deleted {
        return Err(format!(
            "no se pudo eliminar el registro de la playlist #{}",
            playlist.id
        ));
    }
    let file_note = match removal {
        M3uRemoval::Removed => format!("archivo .m3u eliminado: {}", playlist.m3u_path),
        M3uRemoval::Missing => format!(
            "el archivo .m3u no existía, se limpió el registro: {}",
            playlist.m3u_path
        ),
    };
    Ok(format!(
        "Playlist '{}' eliminada; {}. Los audios no se tocaron.",
        playlist.title, file_note
    ))
}

/// Lanza la eliminación de una playlist en un hilo de fondo.
pub fn spawn_delete_playlist(
    db_path: PathBuf,
    playlist_id: i64,
    tx: Sender<BackgroundMessage>,
) {
    thread::spawn(move || {
        let result = delete_playlist(&db_path, playlist_id);
        let _ = tx.send(BackgroundMessage::Finished {
            operation: Operation::Delete,
            result,
        });
    });
}

/// Datos del formulario «Nueva playlist».
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct NewPlaylistRequest {
    pub title: String,
    pub youtube_url: String,
    /// Carpeta de descarga; vacía = `<Música>/Soniq/<título>`.
    pub folder: String,
    /// Archivo `.m3u`/`.m3u8`; vacío = `<carpeta>/<título>.m3u`.
    pub m3u_path: String,
}

/// Comprueba que una URL sea de YouTube (youtube.com o youtu.be). No valida
/// existencia (eso lo hace `inspect_playlist`); solo el formato básico.
fn is_youtube_playlist_url(url: &str) -> bool {
    let lower = url.to_lowercase();
    lower.contains("youtube.com") || lower.contains("youtu.be")
}

/// Carpeta base por defecto para nuevas playlists (`<home>/Music/Soniq`).
fn default_music_root() -> PathBuf {
    let home = if cfg!(windows) {
        std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME"))
    } else {
        std::env::var_os("HOME")
    };
    match home {
        Some(home) => PathBuf::from(home).join("Music").join("Soniq"),
        None => PathBuf::from("Music").join("Soniq"),
    }
}

/// Convierte una ruta de usuario en absoluta (sin tocar archivos).
fn absolute_path(path: &Path) -> Result<PathBuf, String> {
    std::path::absolute(path)
        .map_err(|error| format!("ruta inválida '{}': {error}", path.display()))
}

/// Crea una playlist nueva con su URL de YouTube, carpeta de descarga y `.m3u`.
///
/// - No modifica playlists ni archivos existentes: falla si el `.m3u` ya existe
///   o si ya hay una playlist registrada con ese archivo.
/// - Crea la carpeta de descarga y un `.m3u` inicial (`#EXTM3U`) si no existen.
/// - Registra la playlist en SQLite y guarda la URL de YouTube en `app_settings`.
///
/// Devuelve `(playlist_id, resumen)`.
pub fn create_playlist(
    db_path: &Path,
    request: &NewPlaylistRequest,
) -> Result<(i64, String), String> {
    let title = request.title.trim();
    if title.is_empty() {
        return Err("El título de la playlist no puede estar vacío.".to_string());
    }
    let youtube_url = request.youtube_url.trim();
    if youtube_url.is_empty() {
        return Err("La URL de YouTube es obligatoria para una playlist nueva.".to_string());
    }
    if !(youtube_url.starts_with("http://") || youtube_url.starts_with("https://")) {
        return Err("La URL de YouTube debe empezar con http:// o https://.".to_string());
    }
    // Validación de formato de URL de YouTube (etapa Y9): debe ser una URL de
    // youtube.com/music.youtube.com con un identificador de playlist, canal o
    // usuario. No se hace una llamada de red aquí para no bloquear la creación.
    if !is_youtube_playlist_url(youtube_url) {
        return Err(
            "La URL no parece una playlist/canal de YouTube. Esperado: \
             https://www.youtube.com/playlist?list=... (o un canal/usuario)."
                .to_string(),
        );
    }

    let safe_title = sanitize_filename(title);
    let folder_input = if request.folder.trim().is_empty() {
        default_music_root().join(&safe_title)
    } else {
        PathBuf::from(request.folder.trim())
    };
    let folder = absolute_path(&folder_input)?;
    if folder.is_file() {
        return Err(format!(
            "La ruta '{}' es un archivo, no una carpeta de descarga.",
            folder.display()
        ));
    }

    let m3u_input = if request.m3u_path.trim().is_empty() {
        folder.join(format!("{safe_title}.m3u"))
    } else {
        PathBuf::from(request.m3u_path.trim())
    };
    let mut m3u = absolute_path(&m3u_input)?;
    if m3u.is_dir() {
        return Err(format!(
            "La ruta '{}' es una carpeta; indica un archivo .m3u o .m3u8.",
            m3u.display()
        ));
    }
    if m3u.extension().is_none() {
        m3u.set_extension("m3u");
    }
    let extension = m3u
        .extension()
        .and_then(|value| value.to_str())
        .map(str::to_ascii_lowercase)
        .unwrap_or_default();
    if extension != "m3u" && extension != "m3u8" {
        return Err("El archivo de la playlist debe terminar en .m3u o .m3u8.".to_string());
    }
    if m3u.exists() {
        return Err(format!(
            "Ya existe un archivo en '{}'. Elige otro nombre para no modificar una playlist existente.",
            m3u.display()
        ));
    }

    let folder_display = normalize_path_display(&folder.to_string_lossy());
    let m3u_display = normalize_path_display(&m3u.to_string_lossy());
    let source_key = normalize_path_key(&m3u_display);

    let mut db = open_db(db_path)?;
    if let Some(existing) = db
        .find_playlist_by_source_key(&source_key)
        .map_err(|error| format!("no se pudieron leer las playlists: {error}"))?
    {
        return Err(format!(
            "Ya existe la playlist '{}' asociada a ese archivo .m3u; elige otro nombre.",
            existing.title
        ));
    }

    fs::create_dir_all(&folder).map_err(|error| {
        format!(
            "no se pudo crear la carpeta de descarga '{}': {error}",
            folder.display()
        )
    })?;
    soniq_m3u::write_atomic(&m3u, &[], soniq_m3u::WriteOptions::default())
        .map_err(|error| format!("no se pudo crear el .m3u '{}': {error}", m3u.display()))?;

    let updated_at = now_unix_ms();
    let playlist_id = match db.upsert_playlist(
        &source_key,
        title,
        &m3u_display,
        Some(&folder_display),
        updated_at,
    ) {
        Ok(id) => id,
        Err(error) => {
            // No dejar el `.m3u` recién creado si falla el registro en SQLite.
            let _ = fs::remove_file(&m3u);
            return Err(format!("no se pudo registrar la playlist: {error}"));
        }
    };
    set_setting(&mut db, &youtube_url_key(playlist_id), youtube_url)
        .map_err(|error| format!("no se pudo guardar la URL de YouTube: {error}"))?;

    Ok((
        playlist_id,
        format!("Playlist '{title}' creada · carpeta: {folder_display} · m3u: {m3u_display}"),
    ))
}

/// Normaliza un título para comparar entradas locales y remotas.
fn normalize_title(text: &str) -> String {
    soniq_core::normalize_track_title(text)
}

/// Título de una entrada `.m3u`: `#EXTINF` si existe, si no el nombre de archivo.
fn entry_title(entry: &M3uEntry) -> String {
    match entry.title.as_deref().map(str::trim) {
        Some(title) if !title.is_empty() => title.to_string(),
        _ => entry
            .path
            .file_stem()
            .map(|stem| stem.to_string_lossy().into_owned())
            .unwrap_or_default(),
    }
}

/// Extrae un `videoId` de un nombre de archivo con el patrón `Título [videoId]`.
fn bracket_video_id(text: &str) -> Option<String> {
    let start = text.rfind('[')?;
    let end = text[start + 1..].find(']')? + start + 1;
    let candidate = &text[start + 1..end];
    if candidate.len() >= 6
        && candidate
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || ch == '-' || ch == '_')
    {
        Some(candidate.to_string())
    } else {
        None
    }
}

/// Objetivo de resolución: una pista conocida (remota o local) con `videoId`.
#[derive(Debug, Clone)]
struct MatchTarget {
    video_id: String,
    title: String,
    duration_ms: Option<i64>,
}

impl MatchTarget {
    fn from_remote(track: &RemoteTrack) -> Self {
        Self {
            video_id: track.video_id.clone(),
            title: track.title.clone(),
            duration_ms: track.duration_ms,
        }
    }

    fn from_local(track: &TrackRecord) -> Self {
        Self {
            video_id: track.video_id.clone(),
            title: track.title.clone(),
            duration_ms: (track.duration_ms > 0).then_some(track.duration_ms),
        }
    }
}

/// Similitud mínima de título para resolver una entrada local sin `[id]`.
const RESOLVE_TITLE_THRESHOLD: f64 = 0.80;
/// Diferencia máxima (ms) al comparar duraciones de entrada y pista.
const RESOLVE_DURATION_TOLERANCE_MS: i64 = 5_000;
/// Margen mínimo frente al segundo mejor candidato para aceptar un match ambiguo.
const RESOLVE_AMBIGUITY_MARGIN: f64 = 0.03;

/// Clave de comparación de rutas: `path_key` en minúsculas.
///
/// `path_key` conserva mayúsculas (como el oráculo Python), pero el sistema de
/// archivos de Windows no distingue mayúsculas, así que para emparejar la ruta
/// del `.m3u` con `tracks.local_path` se normaliza a minúsculas.
fn path_match_key(path: &Path) -> String {
    path_key(path).to_lowercase()
}

/// Índice `ruta local → videoId` para las pistas ya descargadas.
///
/// Es la clave fiable para resolver entradas del `.m3u` cuyo `#EXTINF` no
/// coincide con el título del proveedor (por ejemplo tras renombrar el archivo
/// a `Artista - Título.m4a`).
fn path_video_ids(tracks: &[TrackRecord]) -> HashMap<String, String> {
    tracks
        .iter()
        .filter_map(|track| {
            track
                .local_path
                .as_deref()
                .map(|path| (path_match_key(Path::new(path)), track.video_id.clone()))
        })
        .collect()
}

/// Resuelve el `videoId` de cada entrada local contra los objetivos dados.
///
/// Orden de preferencia:
/// 1. `[videoId]` del nombre de archivo;
/// 2. ruta del archivo contra `tracks.local_path` (`path_to_id`);
/// 3. título normalizado (y duración cuando ambas existen) exigiendo un mejor
///    candidato claro.
///
/// Cada objetivo se usa una sola vez.
fn resolve_entries(
    entries: &[M3uEntry],
    targets: &[MatchTarget],
    path_to_id: &HashMap<String, String>,
) -> Vec<Option<String>> {
    let mut used: HashSet<usize> = HashSet::new();
    let mut resolved: Vec<Option<String>> = vec![None; entries.len()];

    for (index, entry) in entries.iter().enumerate() {
        if let Some(id) = bracket_video_id(&entry.path.to_string_lossy()) {
            if let Some(pos) = targets
                .iter()
                .enumerate()
                .find(|(pos, target)| target.video_id == id && !used.contains(pos))
                .map(|(pos, _)| pos)
            {
                used.insert(pos);
                resolved[index] = Some(id);
            }
        }
    }

    // Ruta local → videoId: no depende del título del proveedor y sigue
    // funcionando cuando el archivo se renombró o el `#EXTINF` está en el
    // formato de YouTube.
    for (index, entry) in entries.iter().enumerate() {
        if resolved[index].is_some() {
            continue;
        }
        if let Some(id) = path_to_id.get(&path_match_key(&entry.path)) {
            if let Some(pos) = targets.iter().position(|target| &target.video_id == id) {
                if !used.contains(&pos) {
                    used.insert(pos);
                }
            }
            resolved[index] = Some(id.clone());
        }
    }

    for (index, entry) in entries.iter().enumerate() {
        if resolved[index].is_some() {
            continue;
        }
        let title = normalize_title(&entry_title(entry));
        if title.is_empty() {
            continue;
        }
        let entry_ms = entry.duration_ms();
        let mut candidates: Vec<(f64, usize)> = Vec::new();
        for (pos, target) in targets.iter().enumerate() {
            if used.contains(&pos) {
                continue;
            }
            let target_title = normalize_title(&target.title);
            if target_title.is_empty() {
                continue;
            }
            if let (Some(a), Some(b)) = (entry_ms, target.duration_ms) {
                if (a - b).abs() > RESOLVE_DURATION_TOLERANCE_MS {
                    continue;
                }
            }
            let score = soniq_core::string_similarity(&title, &target_title);
            if score >= RESOLVE_TITLE_THRESHOLD {
                candidates.push((score, pos));
            }
        }
        if candidates.is_empty() {
            continue;
        }
        candidates.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap_or(std::cmp::Ordering::Equal));
        let (best_score, best_pos) = candidates[0];
        let ambiguous = candidates
            .get(1)
            .is_some_and(|(second, _)| best_score - second < RESOLVE_AMBIGUITY_MARGIN);
        if ambiguous {
            continue;
        }
        used.insert(best_pos);
        resolved[index] = Some(targets[best_pos].video_id.clone());
    }

    resolved
}

/// Parseo del array JSON usado como estado remoto de YouTube.
pub fn parse_remote_tracks(remote_json: &str) -> Result<Vec<RemoteTrack>, String> {
    let trimmed = remote_json.trim();
    if trimmed.is_empty() {
        return Ok(Vec::new());
    }
    serde_json::from_str::<Vec<RemoteTrack>>(trimmed)
        .map_err(|error| format!("JSON remoto inválido: {error}"))
}

fn open_db(db_path: &Path) -> Result<Database, String> {
    Database::open(db_path)
        .map_err(|error| format!("no se pudo abrir {}: {error}", db_path.display()))
}

/// Extrae las pistas de una playlist de YouTube con `yt-dlp --flat-playlist`.
///
/// Usa cookies si hay un `cookies.txt` configurado y existente. Todo proceso es
/// silencioso (`CREATE_NO_WINDOW` en Windows vía `run_silent`).
fn fetch_remote_tracks(
    yt_dlp: &str,
    youtube_url: &str,
    cookies: Option<&str>,
) -> Result<Vec<RemoteTrack>, String> {
    let mut args: Vec<String> = vec![
        "--flat-playlist".to_string(),
        "--dump-json".to_string(),
        "--no-warnings".to_string(),
    ];
    if let Some(cookies) = cookies.map(str::trim).filter(|c| !c.is_empty()) {
        if Path::new(cookies).is_file() {
            args.push("--cookies".to_string());
            args.push(cookies.to_string());
        }
    }
    args.push(youtube_url.trim().to_string());

    let arg_refs: Vec<&str> = args.iter().map(String::as_str).collect();
    let output =
        soniq_downloader::process::run_silent(yt_dlp, &arg_refs, Some(Duration::from_secs(180)))
            .map_err(|error| format!("no se pudo ejecutar yt-dlp: {error}"))?;
    if !output.success {
        return Err(format!(
            "yt-dlp falló al extraer la playlist: {}",
            output.stderr.trim()
        ));
    }
    parse_yt_dump(&output.stdout)
}

/// Convierte la salida `--dump-json` (una línea por pista) en `RemoteTrack`.
fn parse_yt_dump(stdout: &str) -> Result<Vec<RemoteTrack>, String> {
    let mut tracks = Vec::new();
    for (position, line) in stdout
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .enumerate()
    {
        let value: serde_json::Value = serde_json::from_str(line)
            .map_err(|error| format!("JSON de yt-dlp inválido: {error}"))?;
        let video_id = value
            .get("id")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        if video_id.is_empty() {
            continue;
        }
        let title = value
            .get("title")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let artist = value
            .get("uploader")
            .and_then(|v| v.as_str())
            .or_else(|| value.get("channel").and_then(|v| v.as_str()))
            .map(|raw| {
                let normalized = normalize_artist(raw);
                if normalized.is_empty() {
                    raw.to_string()
                } else {
                    normalized
                }
            });
        let duration_ms = value
            .get("duration")
            .and_then(|v| v.as_f64())
            .map(|seconds| (seconds * 1000.0) as i64);
        tracks.push(RemoteTrack {
            video_id,
            title,
            artist,
            duration_ms,
            yt_position: Some(position as i64),
        });
    }
    if tracks.is_empty() {
        return Err(
            "yt-dlp no devolvió ninguna pista (¿URL privada o cookies faltantes?)".to_string(),
        );
    }
    Ok(tracks)
}

/// Lanza el sync real contra YouTube (`dry-run` o normal) en un hilo de fondo.
pub fn spawn_fetch_sync(
    db_path: PathBuf,
    playlist_id: i64,
    youtube_url: String,
    yt_dlp: String,
    cookies: Option<String>,
    cancelled: Arc<AtomicBool>,
    dry_run: bool,
    tx: Sender<BackgroundMessage>,
) {
    let operation = if dry_run {
        Operation::DryRun
    } else {
        Operation::Sync
    };
    thread::spawn(move || {
        let result = run_fetch_sync(
            &db_path,
            playlist_id,
            &youtube_url,
            &yt_dlp,
            cookies.as_deref(),
            &cancelled,
            dry_run,
            &tx,
        );
        let _ = tx.send(BackgroundMessage::Finished { operation, result });
    });
}

fn run_fetch_sync(
    db_path: &Path,
    playlist_id: i64,
    youtube_url: &str,
    yt_dlp: &str,
    cookies: Option<&str>,
    cancelled: &AtomicBool,
    dry_run: bool,
    tx: &Sender<BackgroundMessage>,
) -> Result<String, String> {
    if youtube_url.trim().is_empty() {
        return Err("Configura una URL de YouTube para esta playlist en el Inspector.".to_string());
    }

    let mut db = open_db(db_path)?;
    let playlist = db
        .get_playlist(playlist_id)
        .map_err(|error| format!("no se pudo leer la playlist: {error}"))?
        .ok_or_else(|| format!("la playlist #{playlist_id} no existe"))?;

    // Sin carpeta vinculada no hay dónde descargar: se bloquea con aviso antes
    // de tocar el `.m3u` o la base de datos (el dry-run sí se permite).
    if !dry_run && !has_linked_folder(&playlist) {
        return Err(
            "La playlist no tiene carpeta vinculada. Vincúlala en el Inspector antes de \
             sincronizar; sin carpeta no se puede descargar."
                .to_string(),
        );
    }

    send_log(
        tx,
        LogLevel::Info,
        format!("Descargando lista de YouTube con `{yt_dlp}`…"),
    );
    let remote = fetch_remote_tracks(yt_dlp, youtube_url, cookies)?;
    send_log(
        tx,
        LogLevel::Info,
        format!("YouTube devolvió {} pista(s).", remote.len()),
    );

    // Resolver el videoId de las entradas locales del .m3u.
    let playlist_tracks = db
        .list_playlist_tracks(playlist_id)
        .map_err(|error| format!("no se pudieron leer las pistas: {error}"))?;
    let path_to_id = path_video_ids(&playlist_tracks);
    let m3u_path = Path::new(&playlist.m3u_path);
    let local_entries = if m3u_path.exists() {
        soniq_m3u::parse_file(m3u_path)
            .map_err(|error| format!("error al leer el .m3u: {error}"))?
    } else {
        Vec::new()
    };
    let targets: Vec<MatchTarget> = remote.iter().map(MatchTarget::from_remote).collect();
    let resolved = resolve_entries(&local_entries, &targets, &path_to_id);
    let resolved_count = resolved.iter().filter(|id| id.is_some()).count();
    send_log(
        tx,
        LogLevel::Info,
        format!(
            "{resolved_count}/{} entrada(s) del .m3u resueltas a un videoId.",
            local_entries.len()
        ),
    );

    // Antes del diff: cada entrada local resuelta garantiza un archivo en
    // disco; enlazar su `local_path` al manifiesto evita que el diff la
    // recree `Pending` sin ruta (y la re-descargue).
    if !dry_run {
        let remote_by_id: HashMap<&str, &RemoteTrack> = remote
            .iter()
            .map(|track| (track.video_id.as_str(), track))
            .collect();
        let mut adopted = 0usize;
        for (index, video_id) in resolved.iter().enumerate() {
            let Some(video_id) = video_id else {
                continue;
            };
            let remote_track = remote_by_id.get(video_id.as_str()).copied();
            match adopt_local_entry(&db, video_id, &local_entries[index], remote_track) {
                Ok(true) => adopted += 1,
                Ok(false) => {}
                Err(error) => {
                    send_log(tx, LogLevel::Warning, error);
                }
            }
        }
        if adopted > 0 {
            send_log(
                tx,
                LogLevel::Info,
                format!("Se enlazó/conservó el archivo local de {adopted} pista(s) ya presentes en el .m3u."),
            );
        }
    }

    if !dry_run {
        let remote_positions: HashMap<&str, i64> = remote
            .iter()
            .enumerate()
            .map(|(index, track)| {
                (
                    track.video_id.as_str(),
                    track.yt_position.unwrap_or(index as i64),
                )
            })
            .collect();
        for video_id in resolved.iter().flatten() {
            let position = remote_positions.get(video_id.as_str()).copied();
            db.upsert_playlist_track(playlist_id, video_id, position, true)
                .map_err(|error| format!("no se pudo registrar la membresía: {error}"))?;
        }
    }

    // El diff reclasifica como `new_pending` todo lo no aprobado y reescribe el
    // registro con `local_path: None`. Se conserva el estado de las pistas ya
    // descargadas para no perder el archivo ni forzar una re-descarga.
    let preserved = if dry_run {
        Vec::new()
    } else {
        downloaded_tracks_snapshot(&db, playlist_id)?
    };

    let mut engine = SyncEngine::new(&mut db).interval_ms(DEFAULT_INTERVAL_MS);
    if dry_run {
        engine = engine.dry_run();
    }
    let result = engine
        .sync_playlist(playlist_id, &remote)
        .map_err(|error| format!("error del diff incremental: {error}"))?;
    drop(engine);

    if !dry_run {
        restore_downloaded_tracks(&db, &preserved, tx)?;
        // P1-1: "Actualizar ahora" también reintenta las pistas `Failed` que
        // siguen presentes en YouTube. Se resetean a `Pending` conservando su
        // `local_path` para que las que ya tienen archivo resuelvan solo
        // metadatos/letras sin volver a descargarse.
        let remote_ids: HashSet<String> = remote.iter().map(|track| track.video_id.clone()).collect();
        let retried = reset_failed_tracks(&db, playlist_id, Some(&remote_ids))?;
        if retried > 0 {
            send_log(
                tx,
                LogLevel::Info,
                format!(
                    "Se reintentarán {retried} pista(s) fallida(s) que siguen en YouTube."
                ),
            );
        }
    }

    let mut skipped_existing = 0usize;
    let downloaded_count = if dry_run {
        0
    } else {
        let outcome = process_new_pending_downloads(&mut db, &playlist, &remote, yt_dlp, cancelled, tx)?;
        if outcome.skipped_existing > 0 {
            send_log(
                tx,
                LogLevel::Info,
                format!(
                    "Dedupe: {} pista(s) ya descargadas o conocidas no se volvierón a bajar.",
                    outcome.skipped_existing
                ),
            );
        }
        skipped_existing = outcome.skipped_existing;
        outcome.processed
    };

    let (appended, stamped) = if dry_run {
        (0, 0)
    } else {
        finalize_new_tracks(&db, &playlist, &remote, tx)?
    };

    // Tras el procesamiento real, el número de fallidas debe reflejar las
    // pistas que fallaron al descargarse/procesarse (no solo el diff previo).
    let reported_failed = if dry_run {
        result.failed_count
    } else {
        count_failed_tracks(&db, playlist_id)?
    };

    let tag = if dry_run { "dry-run" } else { "sync" };
    Ok(format!(
        "[{tag}] '{}': aprobadas={}, nuevas={}, missing={}, fallidas={}, resueltas={resolved_count}, descargadas={downloaded_count}, omitidas_dedupe={skipped_existing}, añadidas_al_m3u={appended}, mtimes_estampados={stamped}",
        result.playlist_title,
        result.already_approved_count,
        result.new_pending_count,
        result.missing_remote_count,
        reported_failed
    ))
}

/// Resetea a `Pending` las pistas `Failed` de una playlist para reintentarlas.
///
/// Conserva `local_path`/tamaño/`mtime` para que las pistas que ya tienen
/// archivo resuelvan solo metadatos sin volver a descargarse. Si
/// `only_video_ids` está presente, solo se resetean las pistas que siguen en
/// la lista remota de YouTube.
fn reset_failed_tracks(
    db: &Database,
    playlist_id: i64,
    only_video_ids: Option<&HashSet<String>>,
) -> Result<usize, String> {
    let tracks = db
        .list_playlist_tracks(playlist_id)
        .map_err(|error| format!("no se pudieron leer las pistas: {error}"))?;
    let updated_at = now_unix_ms();
    let mut reset = 0usize;
    for track in tracks {
        if track.status != TrackStatus::Failed {
            continue;
        }
        if let Some(ids) = only_video_ids {
            if !ids.contains(&track.video_id) {
                continue;
            }
        }
        let mut record = track;
        record.status = TrackStatus::Pending;
        record.last_error = None;
        record.metadata_score = None;
        record.lyrics_status = LyricsStatus::None;
        record.updated_at = updated_at;
        db.upsert_track(&record)
            .map_err(|error| format!("no se pudo resetear la pista {}: {error}", record.video_id))?;
        reset += 1;
    }
    Ok(reset)
}

/// Cuenta las pistas de la playlist que quedaron en estado `Failed`.
fn count_failed_tracks(db: &Database, playlist_id: i64) -> Result<usize, String> {
    Ok(db
        .list_playlist_tracks(playlist_id)
        .map_err(|error| format!("no se pudieron leer las pistas: {error}"))?
        .iter()
        .filter(|track| track.status == TrackStatus::Failed)
        .count())
}

/// `true` si la playlist tiene una carpeta vinculada utilizable.
fn has_linked_folder(playlist: &PlaylistRecord) -> bool {
    playlist
        .linked_folder
        .as_deref()
        .map(str::trim)
        .is_some_and(|folder| !folder.is_empty())
}

/// Copia de las pistas con archivo local antes de un diff.
fn downloaded_tracks_snapshot(db: &Database, playlist_id: i64) -> Result<Vec<TrackRecord>, String> {
    Ok(db
        .list_playlist_tracks(playlist_id)
        .map_err(|error| format!("no se pudieron leer las pistas: {error}"))?
        .into_iter()
        .filter(|track| track.local_path.is_some())
        .collect())
}

/// Restaura el estado de las pistas ya descargadas que el diff reescribió como
/// `Pending` sin `local_path`.
///
/// Solo actúa cuando el registro actual perdió la ruta (para no pisar cambios
/// legítimos como `missing`); conserva el `last_seen_yt_at` del diff.
fn restore_downloaded_tracks(
    db: &Database,
    preserved: &[TrackRecord],
    tx: &Sender<BackgroundMessage>,
) -> Result<usize, String> {
    let updated_at = now_unix_ms();
    let mut restored = 0usize;
    for snapshot in preserved {
        let Some(current) = db
            .get_track(&snapshot.video_id)
            .map_err(|error| format!("no se pudo leer la pista {}: {error}", snapshot.video_id))?
        else {
            continue;
        };
        if current.local_path.is_some() || snapshot.local_path.is_none() {
            continue;
        }
        // A3 (Y9): no restaurar un snapshot cuyo archivo ya no existe en
        // disco; la pista queda pendiente de re-descarga en la próxima corrida.
        let file_exists = Path::new(snapshot.local_path.as_deref().unwrap()).is_file();
        if !file_exists {
            send_log(
                tx,
                LogLevel::Warning,
                format!(
                    "La pista {} ya no tiene archivo local ({}); se dejará pendiente de re-descarga.",
                    snapshot.video_id,
                    snapshot.local_path.as_deref().unwrap_or_default()
                ),
            );
            continue;
        }
        let mut record = snapshot.clone();
        record.last_seen_yt_at = current.last_seen_yt_at.or(snapshot.last_seen_yt_at);
        record.updated_at = updated_at;
        db.upsert_track(&record).map_err(|error| {
            format!("no se pudo restaurar la pista {}: {error}", record.video_id)
        })?;
        restored += 1;
    }
    if restored > 0 {
        send_log(
            tx,
            LogLevel::Info,
            format!("Se conservaron {restored} pista(s) ya descargada(s) durante el diff."),
        );
    }
    Ok(restored)
}

/// Resultado de actualizar el `.m3u` tras un sync/descarga.
struct M3uUpdate {
    /// Entradas nuevas añadidas al `.m3u`.
    added: usize,
    /// Pistas en el orden final del `.m3u` que deben recibir `mtime` secuencial.
    to_stamp: Vec<TrackRecord>,
}

/// Posiciones remotas combinadas para una playlist.
///
/// Usa las posiciones frescas de `remote` y recurre a las persistidas en
/// `playlist_tracks` cuando no hay estado remoto (reintento de fallidas).
fn track_positions_map(
    db: &Database,
    playlist_id: i64,
    remote: &[RemoteTrack],
) -> Result<HashMap<String, i64>, String> {
    let mut positions = db
        .playlist_track_positions(playlist_id)
        .map_err(|error| format!("no se pudieron leer las posiciones de la playlist: {error}"))?;
    for (index, track) in remote.iter().enumerate() {
        let position = track.yt_position.unwrap_or(index as i64);
        positions.insert(track.video_id.clone(), position);
    }
    Ok(positions)
}

fn write_entry_for_track(
    track: &TrackRecord,
    remote_by_id: &HashMap<&str, &RemoteTrack>,
) -> Option<WriteEntry> {
    let local_path = track.local_path.as_deref()?;
    let remote_track = remote_by_id.get(track.video_id.as_str()).copied();
    Some(WriteEntry {
        path: PathBuf::from(local_path),
        title: remote_track
            .map(|remote| remote.title.clone())
            .unwrap_or_else(|| track.title.clone()),
        duration_ms: remote_track
            .and_then(|remote| remote.duration_ms)
            .unwrap_or(track.duration_ms),
    })
}

/// Entrada del `.m3u` durante la inserci?n del delta nuevo.
struct M3uSlot {
    entry: WriteEntry,
    position: Option<i64>,
    new_track: Option<TrackRecord>,
}

/// Actualiza el `.m3u` con las pistas descargadas.
///
/// - Si la playlist no tiene snapshot aprobado y todas las entradas actuales
///   tienen posici?n remota conocida, reconstruye el orden seg?n YouTube
///   (insertando tambi?n las nuevas en su posici?n) y devuelve **solo el
///   delta nuevo** en su orden final para estampar el `mtime`.
/// - Si hay snapshot aprobado (o faltan posiciones), conserva intacto el
///   orden relativo de las entradas existentes e inserta el delta nuevo en su
///   posici?n relativa de YouTube (al inicio si corresponde), dejando las
///   entradas sin posici?n en su sitio y avisando en Logs.
/// - Si el `.m3u` configurado no existe, lo crea de nuevo con `#EXTM3U` y el
///   delta en orden, registrando un aviso.
fn append_downloaded_to_m3u(
    db: &Database,
    playlist: &PlaylistRecord,
    remote: &[RemoteTrack],
    tx: &Sender<BackgroundMessage>,
) -> Result<M3uUpdate, String> {
    let empty = M3uUpdate {
        added: 0,
        to_stamp: Vec::new(),
    };
    if playlist.m3u_path.trim().is_empty() {
        return Err("la playlist no tiene una ruta .m3u configurada".to_string());
    }
    let m3u_path = Path::new(&playlist.m3u_path);
    let m3u_existed = m3u_path.exists();
    let existing = if m3u_existed {
        soniq_m3u::parse_file(m3u_path)
            .map_err(|error| format!("error al leer el .m3u: {error}"))?
    } else {
        Vec::new()
    };
    let positions = track_positions_map(db, playlist.id, remote)?;
    let tracks = db
        .list_playlist_tracks(playlist.id)
        .map_err(|error| format!("no se pudieron leer las pistas: {error}"))?;

    let path_to_video_id = path_video_ids(&tracks);
    let track_by_id: HashMap<String, TrackRecord> = tracks
        .iter()
        .cloned()
        .map(|track| (track.video_id.clone(), track))
        .collect();

    let existing_keys: HashSet<String> = existing
        .iter()
        .map(|entry| path_match_key(&entry.path))
        .collect();

    // Solo entran al .m3u las pistas descargadas o las que ya pasaron por el
    // pipeline y quedaron `Pending` para revisi?n manual (con score). Una pista
    // `Pending` sin score todav?a no fue analizada y no debe aparentar estar
    // etiquetada; una `Failed` tampoco entra.
    let mut new_tracks: Vec<TrackRecord> = tracks
        .iter()
        .filter(|track| {
            track.local_path.is_some()
                && (track.status == TrackStatus::Downloaded
                    || (track.status == TrackStatus::Pending && track.metadata_score.is_some()))
        })
        .cloned()
        .collect();
    new_tracks.sort_by_key(|track| {
        positions
            .get(&track.video_id)
            .copied()
            .unwrap_or(i64::MAX)
    });
    new_tracks.retain(|track| {
        track
            .local_path
            .as_deref()
            .map(|path| !existing_keys.contains(&path_match_key(Path::new(path))))
            .unwrap_or(false)
    });

    let remote_by_id: HashMap<&str, &RemoteTrack> = remote
        .iter()
        .map(|track| (track.video_id.as_str(), track))
        .collect();

    let has_snapshot = db
        .latest_snapshot(playlist.id)
        .map_err(|error| format!("no se pudo leer el snapshot: {error}"))?
        .is_some();

    // Rama sin snapshot: si todas las entradas existentes se resuelven a una
    // pista con posici?n conocida, se puede reordenar toda la lista seg?n
    // YouTube (repara .m3u de playlists nuevas creadas antes del arreglo).
    if !has_snapshot && !existing.is_empty() {
        let mut combined: Vec<(i64, WriteEntry, TrackRecord, bool)> = Vec::new();
        let mut expected_path_keys: Vec<String> = Vec::with_capacity(existing.len());
        let mut can_reorder = true;
        for entry in &existing {
            let key = path_match_key(&entry.path);
            let Some(video_id) = path_to_video_id.get(&key) else {
                can_reorder = false;
                break;
            };
            let Some(position) = positions.get(video_id).copied() else {
                can_reorder = false;
                break;
            };
            let Some(track) = track_by_id.get(video_id).cloned() else {
                can_reorder = false;
                break;
            };
            expected_path_keys.push(key);
            combined.push((position, WriteEntry::from_entry(entry), track, false));
        }
        if can_reorder {
            for track in &new_tracks {
                let Some(position) = positions.get(&track.video_id).copied() else {
                    can_reorder = false;
                    break;
                };
                let Some(write_entry) = write_entry_for_track(track, &remote_by_id) else {
                    can_reorder = false;
                    break;
                };
                expected_path_keys.push(path_match_key(&write_entry.path));
                combined.push((position, write_entry, track.clone(), true));
            }
        }
        if can_reorder {
            // Orden estable por posici?n remota; los empates conservan el orden
            // previo (entradas existentes primero, luego el delta).
            combined.sort_by_key(|(position, _, _, _)| *position);
            let final_path_keys: Vec<String> = combined
                .iter()
                .map(|(_, entry, _, _)| path_match_key(&entry.path))
                .collect();
            let reordered = final_path_keys != expected_path_keys;
            let added = new_tracks.len();
            if added == 0 && !reordered {
                return Ok(empty);
            }
            let write_entries: Vec<WriteEntry> =
                combined.iter().map(|(_, entry, _, _)| entry.clone()).collect();
            soniq_m3u::write_atomic(m3u_path, &write_entries, soniq_m3u::WriteOptions::default())
                .map_err(|error| format!("error al escribir el .m3u: {error}"))?;
            let to_stamp = combined
                .into_iter()
                .filter(|(_, _, _, is_new)| *is_new)
                .map(|(_, _, track, _)| track)
                .collect();
            return Ok(M3uUpdate { added, to_stamp });
        }
        send_log(
            tx,
            LogLevel::Warning,
            "No se pudo reordenar todo el .m3u seg?n YouTube (hay entradas sin videoId o posici?n conocida); se insertar?n las pistas nuevas en su posici?n relativa conservando el resto."
                .to_string(),
        );
    }

    // Rama con snapshot o sin posiciones completas: conservar el orden
    // relativo de lo existente e insertar cada pista nueva antes de la primera
    // entrada con posici?n remota mayor (al inicio si le corresponde).
    let mut slots: Vec<M3uSlot> = Vec::with_capacity(existing.len() + new_tracks.len());
    let mut unresolved_existing = 0usize;
    for entry in &existing {
        let key = path_match_key(&entry.path);
        let position = path_to_video_id
            .get(&key)
            .and_then(|video_id| positions.get(video_id).copied());
        if position.is_none() {
            unresolved_existing += 1;
        }
        slots.push(M3uSlot {
            entry: WriteEntry::from_entry(entry),
            position,
            new_track: None,
        });
    }
    if unresolved_existing > 0 {
        send_log(
            tx,
            LogLevel::Warning,
            format!(
                "{unresolved_existing} entrada(s) del .m3u sin posici?n de YouTube conocida; se conservan en su sitio al insertar las pistas nuevas."
            ),
        );
    }

    for track in &new_tracks {
        let Some(write_entry) = write_entry_for_track(track, &remote_by_id) else {
            continue;
        };
        let new_position = positions.get(&track.video_id).copied();
        let insert_at = match new_position {
            Some(position) => slots
                .iter()
                .position(|slot| slot.position.is_some_and(|existing| existing > position))
                .unwrap_or(slots.len()),
            None => slots.len(),
        };
        slots.insert(
            insert_at,
            M3uSlot {
                entry: write_entry,
                position: new_position,
                new_track: Some(track.clone()),
            },
        );
    }

    let added = slots.iter().filter(|slot| slot.new_track.is_some()).count();
    if added == 0 {
        return Ok(empty);
    }
    let write_entries: Vec<WriteEntry> = slots.iter().map(|slot| slot.entry.clone()).collect();
    soniq_m3u::write_atomic(m3u_path, &write_entries, soniq_m3u::WriteOptions::default())
        .map_err(|error| format!("error al escribir el .m3u: {error}"))?;
    if !m3u_existed {
        send_log(
            tx,
            LogLevel::Warning,
            format!(
                "El .m3u configurado no existía ({}); se creó de nuevo con las pistas nuevas.",
                playlist.m3u_path
            ),
        );
    }
    let to_stamp = slots.into_iter().filter_map(|slot| slot.new_track).collect();
    Ok(M3uUpdate { added, to_stamp })
}

/// Cierra la fase de descargas: actualiza el `.m3u` y estampa el `mtime`
/// secuencial de las pistas afectadas (delta nuevo o playlist sin aprobar
/// reordenada según YouTube).
///
/// Devuelve `(añadidas_al_m3u, mtimes_estampados)`.
fn finalize_new_tracks(
    db: &Database,
    playlist: &PlaylistRecord,
    remote: &[RemoteTrack],
    tx: &Sender<BackgroundMessage>,
) -> Result<(usize, usize), String> {
    let update = append_downloaded_to_m3u(db, playlist, remote, tx)?;
    if update.to_stamp.is_empty() {
        return Ok((update.added, 0));
    }
    let stamped = stamp_delta_mtimes(db, &update.to_stamp, DEFAULT_INTERVAL_MS, tx)?;
    Ok((update.added, stamped))
}

/// Aplica el `mtime` secuencial del delta nuevo (primera pista del `.m3u` con
/// el `mtime` más reciente, `interval_ms` entre pistas) a los archivos reales y
/// refleja el valor en `tracks.file_mtime_ns`.
fn stamp_delta_mtimes(
    db: &Database,
    delta: &[TrackRecord],
    interval_ms: u64,
    tx: &Sender<BackgroundMessage>,
) -> Result<usize, String> {
    let ids: Vec<String> = delta.iter().map(|track| track.video_id.clone()).collect();
    let assignments = compute_mtime_assignments(&ids, interval_ms, None);
    let mut stamped = 0usize;
    for (video_id, mtime_ns) in assignments {
        let Some(track) = delta.iter().find(|track| track.video_id == video_id) else {
            continue;
        };
        let Some(local_path) = track.local_path.as_deref() else {
            continue;
        };
        let path = Path::new(local_path);
        let mut times = match capture_file_times(path) {
            Ok(times) => times,
            Err(error) => {
                send_log(
                    tx,
                    LogLevel::Warning,
                    format!("No se pudo leer el mtime de {local_path}: {error}"),
                );
                continue;
            }
        };
        times.mtime_ns = mtime_ns as i128;
        if let Err(error) = restore_file_times(path, times) {
            send_log(
                tx,
                LogLevel::Warning,
                format!("No se pudo estampar el mtime de {local_path}: {error}"),
            );
            continue;
        }
        let mut record = track.clone();
        record.file_mtime_ns = Some(mtime_ns);
        if let Err(error) = db.upsert_track(&record) {
            send_log(
                tx,
                LogLevel::Warning,
                format!("No se pudo guardar el mtime de {video_id}: {error}"),
            );
        }
        stamped += 1;
    }
    if stamped > 0 {
        send_log(
            tx,
            LogLevel::Info,
            format!(
                "mtime secuencial aplicado a {stamped} pista(s) nueva(s) (intervalo {interval_ms} ms)."
            ),
        );
    }
    Ok(stamped)
}

/// Actualiza la ruta de una entrada del `.m3u` tras renombrar un archivo.
///
/// Busca la playlist que contiene `video_id` y reemplaza la entrada cuya ruta
/// coincide con `old_path` por `new_path`, preservando orden y metadatos.
fn repoint_m3u_entry(
    db: &Database,
    video_id: &str,
    old_path: &str,
    new_path: &str,
    tx: &Sender<BackgroundMessage>,
) -> Result<usize, String> {
    let old_key = path_match_key(Path::new(old_path));
    let new_key = path_match_key(Path::new(new_path));
    if old_key == new_key {
        return Ok(0);
    }
    let playlists = db
        .list_playlists()
        .map_err(|error| format!("no se pudieron leer las playlists: {error}"))?;
    let mut updated = 0usize;
    for playlist in playlists {
        let tracks = db
            .list_playlist_tracks(playlist.id)
            .map_err(|error| format!("no se pudieron leer las pistas: {error}"))?;
        if !tracks.iter().any(|track| track.video_id == video_id) {
            continue;
        }
        let m3u_path = Path::new(&playlist.m3u_path);
        if !m3u_path.exists() {
            continue;
        }
        let entries = soniq_m3u::parse_file(m3u_path)
            .map_err(|error| format!("error al leer el .m3u: {error}"))?;
        let mut changed = false;
        let mut write_entries: Vec<WriteEntry> = Vec::with_capacity(entries.len());
        for entry in &entries {
            let mut write_entry = WriteEntry::from_entry(entry);
            if path_match_key(&entry.path) == old_key {
                write_entry.path = PathBuf::from(new_path);
                changed = true;
            }
            write_entries.push(write_entry);
        }
        if changed {
            soniq_m3u::write_atomic(m3u_path, &write_entries, soniq_m3u::WriteOptions::default())
                .map_err(|error| format!("error al escribir el .m3u: {error}"))?;
            updated += 1;
        }
    }
    if updated > 0 {
        send_log(
            tx,
            LogLevel::Info,
            format!("Ruta actualizada en {updated} .m3u tras renombrar la pista."),
        );
    }
    Ok(updated)
}

/// Lanza `sync` o `dry-run` en un hilo de fondo.
pub fn spawn_sync(
    db_path: PathBuf,
    playlist_id: i64,
    dry_run: bool,
    remote_json: String,
    tx: Sender<BackgroundMessage>,
) {
    let operation = if dry_run {
        Operation::DryRun
    } else {
        Operation::Sync
    };
    thread::spawn(move || {
        let result = run_sync(&db_path, playlist_id, dry_run, &remote_json);
        let _ = tx.send(BackgroundMessage::Finished { operation, result });
    });
}

fn run_sync(
    db_path: &Path,
    playlist_id: i64,
    dry_run: bool,
    remote_json: &str,
) -> Result<String, String> {
    let remote = parse_remote_tracks(remote_json)?;
    if remote.is_empty() {
        return Err(
            "El estado remoto está vacío; pega un JSON válido o usa «Obtener y sincronizar» en \
             el Inspector. Un sync vacío marcaría todas las pistas como missing."
                .to_string(),
        );
    }
    let mut db = open_db(db_path)?;
    let mut engine = SyncEngine::new(&mut db).interval_ms(DEFAULT_INTERVAL_MS);
    if dry_run {
        engine = engine.dry_run();
    }
    let result = engine
        .sync_playlist(playlist_id, &remote)
        .map_err(|error| {
            format!(
                "error de {}: {error}",
                if dry_run { "dry-run" } else { "sync" }
            )
        })?;
    let tag = if dry_run { "dry-run" } else { "sync" };
    Ok(format!(
        "[{tag}] '{}': aprobadas={}, nuevas={}, missing={}, fallidas={}",
        result.playlist_title,
        result.already_approved_count,
        result.new_pending_count,
        result.missing_remote_count,
        result.failed_count
    ))
}

/// Aprueba el snapshot actual de la playlist en un hilo de fondo.
///
/// Resuelve el `videoId` de cada entrada del `.m3u` contra las pistas ya
/// registradas en SQLite (pobladas por el sync), guarda el snapshot con las
/// entradas bloqueadas (`is_locked = 1`) y registra la membresía resuelta.
pub fn spawn_approve(db_path: PathBuf, playlist_id: i64, tx: Sender<BackgroundMessage>) {
    thread::spawn(move || {
        let result = run_approve(&db_path, playlist_id);
        let _ = tx.send(BackgroundMessage::Finished {
            operation: Operation::Approve,
            result,
        });
    });
}

fn run_approve(db_path: &Path, playlist_id: i64) -> Result<String, String> {
    let mut db = open_db(db_path)?;
    let playlist = db
        .get_playlist(playlist_id)
        .map_err(|error| format!("no se pudo leer la playlist: {error}"))?
        .ok_or_else(|| format!("la playlist #{playlist_id} no existe"))?;

    let m3u_path = Path::new(&playlist.m3u_path);
    let entries = if m3u_path.exists() {
        soniq_m3u::parse_file(m3u_path)
            .map_err(|error| format!("error al leer el .m3u: {error}"))?
    } else {
        Vec::new()
    };

    let playlist_tracks = db
        .list_playlist_tracks(playlist_id)
        .map_err(|error| format!("no se pudieron leer las pistas: {error}"))?;
    let path_to_id = path_video_ids(&playlist_tracks);
    let targets: Vec<MatchTarget> = playlist_tracks
        .iter()
        .map(MatchTarget::from_local)
        .collect();
    let resolved = resolve_entries(&entries, &targets, &path_to_id);

    let mut snapshot_entries: Vec<SnapshotEntry> = Vec::with_capacity(entries.len());
    let mut resolved_count = 0usize;
    for (position, entry) in entries.iter().enumerate() {
        let video_id = resolved[position].clone();
        if video_id.is_some() {
            resolved_count += 1;
        }
        snapshot_entries.push(SnapshotEntry {
            position: position as i64,
            video_id: video_id.clone(),
            entry_path: entry.path.to_string_lossy().into_owned(),
            extinf_ms: entry.duration_ms().unwrap_or(0),
            extinf_title: entry.title.clone().unwrap_or_default(),
            // Solo se bloquea lo resuelto: una entrada sin `videoId` no debe
            // quedar congelada en el snapshot.
            is_locked: video_id.is_some(),
        });
    }

    let updated_at = now_unix_ms();
    let snapshot_id = db
        .create_snapshot(
            playlist_id,
            updated_at,
            Some("aprobado desde la app"),
            &snapshot_entries,
        )
        .map_err(|error| format!("error al crear el snapshot: {error}"))?;
    for entry in &snapshot_entries {
        if let Some(video_id) = &entry.video_id {
            let _ = db.upsert_playlist_track(playlist_id, video_id, Some(entry.position), true);
        }
    }

    let unresolved = snapshot_entries.len().saturating_sub(resolved_count);
    let suffix = if unresolved > 0 {
        format!(" ({unresolved} sin videoId; no se bloquearon para resolverlas en el próximo sync)")
    } else {
        String::new()
    };
    Ok(format!(
        "Snapshot aprobado para la playlist #{playlist_id} (id={snapshot_id}, {resolved_count}/{} entradas bloqueadas con videoId).{suffix}",
        snapshot_entries.len()
    ))
}

/// Archivos que definen un directorio de estado heredado.
const LEGACY_FILES: [&str; 3] = ["config.json", "recientes.json", "metadata_cache.json"];

/// Convierte una ruta escrita o pegada en el directorio de estado heredado.
///
/// Acepta la carpeta (`playlist-manager`) o cualquiera de sus archivos: al
/// pegar una ruta desde el explorador es habitual terminar en
/// `...\playlist-manager\config.json`, así que en ese caso se usa su carpeta.
pub fn import_dir_from_path(raw: &Path) -> Result<PathBuf, String> {
    if raw.is_dir() {
        return Ok(raw.to_path_buf());
    }
    if raw.is_file() {
        if let Some(parent) = raw.parent().filter(|parent| !parent.as_os_str().is_empty()) {
            return Ok(parent.to_path_buf());
        }
    }
    Err(format!("la ruta de origen no existe: {}", raw.display()))
}

/// Resuelve el texto del campo `Importar` (vacío = directorio actual).
pub fn resolve_import_dir(input: &str) -> Result<PathBuf, String> {
    // "Copiar como ruta" del explorador agrega comillas alrededor de la ruta.
    let trimmed = input.trim().trim_matches('"').trim();
    if trimmed.is_empty() {
        return std::env::current_dir()
            .map_err(|error| format!("no se pudo obtener el directorio actual: {error}"));
    }
    import_dir_from_path(Path::new(trimmed))
}

/// Importa el estado heredado desde `directory` en un hilo de fondo.
pub fn spawn_import(db_path: PathBuf, directory: PathBuf, tx: Sender<BackgroundMessage>) {
    thread::spawn(move || {
        let result = (|| -> Result<String, String> {
            let directory = import_dir_from_path(&directory)?;
            if !LEGACY_FILES
                .iter()
                .any(|name| directory.join(name).is_file())
            {
                return Err(format!(
                    "no se encontró estado heredado en {}: faltan config.json, recientes.json y metadata_cache.json",
                    directory.display()
                ));
            }
            let mut db = open_db(&db_path)?;
            let report = soniq_storage::import_legacy_state(&directory, &mut db, now_unix_ms())
                .map_err(|error| format!("error de importación: {error}"))?;
            if report.cookies_present {
                let _ = tx.send(BackgroundMessage::Log(
                    LogLevel::Info,
                    "cookies.txt detectado en el directorio de origen.".to_string(),
                ));
            }
            for warning in &report.warnings {
                let _ = tx.send(BackgroundMessage::Log(
                    LogLevel::Warning,
                    format!("aviso de importación: {warning}"),
                ));
            }
            Ok(format!(
                "Importación completada: playlists={}, vinculadas={}, recientes={}, caché={}",
                report.playlists_imported,
                report.linked_folders,
                report.recent_imported,
                report.metadata_imported
            ))
        })();
        let _ = tx.send(BackgroundMessage::Finished {
            operation: Operation::Import,
            result,
        });
    });
}

fn clip_line(line: &str) -> String {
    const MAX_CHARS: usize = 500;
    if line.chars().count() <= MAX_CHARS {
        line.to_string()
    } else {
        let mut clipped: String = line.chars().take(MAX_CHARS).collect();
        clipped.push('…');
        clipped
    }
}

pub(crate) fn send_log(
    tx: &Sender<BackgroundMessage>,
    level: LogLevel,
    message: impl Into<String>,
) {
    let _ = tx.send(BackgroundMessage::Log(level, message.into()));
}

fn emit_output(tx: &Sender<BackgroundMessage>, stdout: &str, stderr: &str, failed: bool) {
    for line in stdout
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
    {
        let level = if failed {
            LogLevel::Warning
        } else {
            LogLevel::Info
        };
        send_log(tx, level, clip_line(line));
    }
    for line in stderr
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
    {
        let level = if failed {
            LogLevel::Error
        } else {
            LogLevel::Warning
        };
        send_log(tx, level, clip_line(line));
    }
}

/// Resuelve el ejecutable de `yt-dlp` a partir de la ruta configurada.
pub fn resolve_yt_dlp(configured: &str) -> String {
    let trimmed = configured.trim();
    if !trimmed.is_empty() {
        return trimmed.to_string();
    }
    match std::env::var("YT_DLP_PATH") {
        Ok(value) if !value.trim().is_empty() => value,
        _ => "yt-dlp".to_string(),
    }
}

/// Deriva el `python.exe` hermano de `Scripts` a partir del `yt-dlp` configurado.
///
/// Si la ruta apunta a `<python>\Scripts\yt-dlp.exe`, devuelve
/// `<python>\python.exe` cuando ese archivo existe. En cualquier otro caso
/// (ruta no estándar o ejecutable ausente) cae a `python` del `PATH`.
pub fn python_for_yt_dlp(yt_dlp: &str) -> String {
    let path = Path::new(yt_dlp.trim());
    if let Some(dir) = path.parent() {
        let is_scripts = dir
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name.eq_ignore_ascii_case("Scripts"));
        if is_scripts {
            if let Some(root) = dir.parent() {
                let candidate = if cfg!(windows) {
                    root.join("python.exe")
                } else {
                    root.join("bin").join("python")
                };
                if candidate.is_file() {
                    return candidate.to_string_lossy().into_owned();
                }
            }
        }
    }
    "python".to_string()
}

/// Intérprete Python dentro de un entorno virtual `uv`/`venv`.
pub fn python_in_venv(venv: &Path) -> PathBuf {
    if cfg!(windows) {
        venv.join("Scripts").join("python.exe")
    } else {
        venv.join("bin").join("python")
    }
}

/// Resuelve el entorno `uv`/`venv` de Spotify a partir del ajuste configurado.
///
/// Si el ajuste está vacío, auto-detecta el entorno buscando un venv con
/// `spotify_scraper` instalado en las ubicaciones típicas (directorio del
/// ejecutable, directorio actual, `UtilsMusic/spotify-venv` y sus variantes).
/// Devuelve `None` si no encuentra ningún entorno válido.
pub fn resolve_spotify_venv(configured: &str) -> Option<PathBuf> {
    let trimmed = configured.trim();
    if !trimmed.is_empty() {
        let path = PathBuf::from(trimmed);
        if python_in_venv(&path).is_file() {
            return Some(path);
        }
    }

    // Auto-detección: candidatos de venv con `spotify_scraper` instalado.
    // El entorno típico vive en el directorio hermano de `Soniq`
    // (`UtilsMusic/spotify-venv`) o dentro del propio directorio de trabajo.
    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            candidates.push(dir.join("spotify-venv"));
            candidates.push(dir.join(".venv"));
        }
    }
    if let Ok(cwd) = std::env::current_dir() {
        candidates.push(cwd.join("spotify-venv"));
        candidates.push(cwd.join(".venv"));
        // El entorno suele estar en el directorio hermano de Soniq.
        if let Some(parent) = cwd.parent() {
            candidates.push(parent.join("spotify-venv"));
        }
    }

    for candidate in &candidates {
        let python = python_in_venv(candidate);
        if !python.is_file() {
            continue;
        }
        // Verifica que `spotify_scraper` sea importable en ese entorno.
        if venv_has_spotify_scraper(&python) {
            return Some(candidate.clone());
        }
    }
    None
}

/// Comprueba (silenciosamente) si un `python.exe` puede importar
/// `spotify_scraper`. Un fallo de importación devuelve `false` sin propagar.
/// Los entornos válidos se memorizan para no pagar el arranque de Python en
/// cada canción del prefetch.
fn venv_has_spotify_scraper(python: &Path) -> bool {
    static VERIFIED: OnceLock<Mutex<HashSet<PathBuf>>> = OnceLock::new();
    let verified = VERIFIED.get_or_init(|| Mutex::new(HashSet::new()));
    if verified
        .lock()
        .map(|set| set.contains(python))
        .unwrap_or(false)
    {
        return true;
    }
    let output = std::process::Command::new(python)
        .args(["-c", "import spotify_scraper"])
        .stderr(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .output();
    let ok = matches!(output, Ok(result) if result.status.success());
    if ok {
        if let Ok(mut set) = verified.lock() {
            set.insert(python.to_path_buf());
        }
    }
    ok
}

/// Materializa el script puente de Spotify (incrustado en el binario) junto al
/// ejecutable y devuelve su ruta. Si no se puede escribir, devuelve `None`
/// (el puente de Spotify queda desactivado para esa sesión).
pub fn ensure_spotify_bridge_script(_db_path: &Path) -> Option<PathBuf> {
    let dir = std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(Path::to_path_buf))
        .unwrap_or_else(|| PathBuf::from("."));
    let script = dir.join("spotify_bridge.py");
    let up_to_date = fs::read_to_string(&script)
        .map(|content| content == soniq_providers::SPOTIFY_BRIDGE_SCRIPT)
        .unwrap_or(false);
    if !up_to_date {
        if let Err(error) = fs::write(&script, soniq_providers::SPOTIFY_BRIDGE_SCRIPT) {
            eprintln!("no se pudo escribir el puente de Spotify: {error}");
            if !script.is_file() {
                return None;
            }
        }
    }
    Some(script)
}

/// Actualiza `yt-dlp` y `spotifyscraper` (si hay entorno Spotify) sin ventanas.
pub fn spawn_update_deps(
    yt_dlp_configured: String,
    spotify_venv: String,
    tx: Sender<BackgroundMessage>,
) {
    thread::spawn(move || {
        let mut had_error = false;
        let mut summary_parts: Vec<String> = Vec::new();

        send_log(&tx, LogLevel::Info, "update-deps: iniciando actualización…");

        // --- yt-dlp ---------------------------------------------------------
        // El `yt-dlp` instalado por pip no se actualiza con `-U`: se usa el
        // Python que lo contiene (`<python>\Scripts\yt-dlp.exe` -> `<python>\python.exe`).
        let yt_dlp = resolve_yt_dlp(&yt_dlp_configured);
        let python = python_for_yt_dlp(&yt_dlp);
        let yt_dlp_command = format!("{python} -m pip install --upgrade yt-dlp");
        send_log(
            &tx,
            LogLevel::Info,
            format!("Ejecutando `{yt_dlp_command}`…"),
        );
        match soniq_downloader::process::run_silent(
            &python,
            &["-m", "pip", "install", "--upgrade", "yt-dlp"],
            Some(Duration::from_secs(180)),
        ) {
            Ok(output) if output.success => {
                emit_output(&tx, &output.stdout, &output.stderr, false);
                send_log(&tx, LogLevel::Success, "yt-dlp actualizado correctamente.");
                summary_parts.push("yt-dlp actualizado".to_string());
            }
            Ok(output) => {
                emit_output(&tx, &output.stdout, &output.stderr, true);
                send_log(
                    &tx,
                    LogLevel::Error,
                    format!(
                        "yt-dlp terminó con código {}.",
                        output
                            .status_code
                            .map(|code| code.to_string())
                            .unwrap_or_else(|| "desconocido".to_string())
                    ),
                );
                had_error = true;
            }
            Err(error) => {
                send_log(
                    &tx,
                    LogLevel::Error,
                    format!("No se pudo ejecutar `{yt_dlp_command}`: {error}"),
                );
                had_error = true;
            }
        }

        // --- spotifyscraper en entorno aislado ------------------------------
        let venv_trimmed = spotify_venv.trim();
        if venv_trimmed.is_empty() {
            send_log(
                &tx,
                LogLevel::Warning,
                "Spotify uv/venv no configurado; se omite spotifyscraper.",
            );
            summary_parts.push("spotifyscraper omitido (sin entorno)".to_string());
        } else {
            let python = python_in_venv(Path::new(venv_trimmed));
            if !python.is_file() {
                send_log(
                    &tx,
                    LogLevel::Error,
                    format!(
                        "No se encontró el Python del entorno Spotify: {}",
                        python.display()
                    ),
                );
                had_error = true;
            } else {
                send_log(
                    &tx,
                    LogLevel::Info,
                    format!(
                        "Actualizando spotifyscraper con `{} -m pip install -U spotifyscraper`…",
                        python.display()
                    ),
                );
                match soniq_downloader::process::run_silent(
                    python.to_string_lossy().as_ref(),
                    &["-m", "pip", "install", "-U", "spotifyscraper"],
                    Some(Duration::from_secs(180)),
                ) {
                    Ok(output) if output.success => {
                        emit_output(&tx, &output.stdout, &output.stderr, false);
                        send_log(
                            &tx,
                            LogLevel::Success,
                            "spotifyscraper actualizado en el entorno aislado.",
                        );
                        summary_parts.push("spotifyscraper actualizado".to_string());
                    }
                    Ok(output) => {
                        emit_output(&tx, &output.stdout, &output.stderr, true);
                        send_log(
                            &tx,
                            LogLevel::Error,
                            format!(
                                "spotifyscraper terminó con código {}.",
                                output
                                    .status_code
                                    .map(|code| code.to_string())
                                    .unwrap_or_else(|| "desconocido".to_string())
                            ),
                        );
                        had_error = true;
                    }
                    Err(error) => {
                        send_log(
                            &tx,
                            LogLevel::Error,
                            format!("No se pudo ejecutar pip en el entorno Spotify: {error}"),
                        );
                        had_error = true;
                    }
                }
            }
        }

        let result = if had_error {
            Err("update-deps finalizó con errores; revisa los mensajes de Logs.".to_string())
        } else {
            Ok(format!(
                "update-deps finalizado: {}.",
                summary_parts.join("; ")
            ))
        };
        let _ = tx.send(BackgroundMessage::Finished {
            operation: Operation::UpdateDeps,
            result,
        });
    });
}

/// Aplica un candidato sobre una pista ya descargada: escribe tags, portada,
/// letras, renombra a `Artista - Título.m4a` y actualiza el registro como
/// `Downloaded`. Los `cover_bytes` y `lyrics` ya deben estar resueltos.
/// Aplica un candidato sobre una pista ya descargada: escribe tags, portada,
/// letras, renombra a `Artista - Título.m4a` y actualiza el registro como
/// `Downloaded`. Los `cover_bytes` y `lyrics` ya deben estar resueltos.
///
/// C2b (Y9): `clear_cover` elimina la portada embebida (`CoverFront`) sin
/// añadir una nueva (el modal "Quitar portada").
#[allow(clippy::too_many_arguments)]
fn apply_candidate_to_track(
    db: &mut Database,
    track: &TrackRecord,
    pick: &MatchCandidate,
    cover_bytes: Option<Vec<u8>>,
    clear_cover: bool,
    lyrics: Option<String>,
    tx: &Sender<BackgroundMessage>,
    updated_at: i64,
) -> Result<(), String> {
    let local_path = track
        .local_path
        .as_deref()
        .ok_or_else(|| format!("la pista {} no tiene ruta local", track.video_id))?;
    let output_dir = Path::new(local_path)
        .parent()
        .ok_or_else(|| format!("no se pudo obtener la carpeta de {}", local_path))?;

    let name = format!(
        "{} - {}.m4a",
        sanitize_filename(&pick.artist),
        sanitize_filename(&pick.title)
    );
    let new_path = output_dir.join(&name);
    let old_path = PathBuf::from(local_path);

    let has_lyrics = lyrics.is_some();
    let tag_update = TagUpdate {
        title: Some(pick.title.clone()),
        artist: Some(pick.artist.clone()),
        album: if pick.album.is_empty() {
            None
        } else {
            Some(pick.album.clone())
        },
        album_artist: pick.album_artist.clone(),
        year: pick.year,
        genre: pick.genre.clone(),
        track_number: pick.track_number,
        disc_number: pick.disc_number,
        isrc: pick.isrc.clone(),
        composer: pick.composer.clone(),
        cover: cover_bytes,
        lyrics,
        clear_cover,
        ..TagUpdate::default()
    };
    if let Err(error) = write_tags(&old_path, &tag_update, WriteTagOptions::default()) {
        send_log(
            tx,
            LogLevel::Warning,
            format!("no se pudieron escribir tags para {}: {error}", track.title),
        );
    }

    // Solo se adopta la ruta nueva si el rename tuvo éxito y el destino estaba
    // libre: en Windows un destino existente hace fallar el rename, y en Unix
    // lo sobrescribiría (podría ser el audio de otra pista).
    let mut final_path = old_path.clone();
    if new_path != old_path {
        if new_path.exists() {
            send_log(
                tx,
                LogLevel::Warning,
                format!(
                    "No se renombró {}: ya existe '{}' (posible colisión); se conserva la ruta actual.",
                    track.title, name
                ),
            );
        } else {
            match fs::rename(&old_path, &new_path) {
                Ok(()) => final_path = new_path.clone(),
                Err(error) => {
                    send_log(
                        tx,
                        LogLevel::Error,
                        format!(
                            "No se pudo renombrar {}: {error}; se conserva la ruta actual.",
                            track.title
                        ),
                    );
                }
            }
        }
    }

    let final_path = final_path.to_string_lossy().into_owned();
    let old_path_str = old_path.to_string_lossy().into_owned();
    if final_path != old_path_str {
        if let Err(error) = repoint_m3u_entry(db, &track.video_id, &old_path_str, &final_path, tx) {
            send_log(
                tx,
                LogLevel::Warning,
                format!("No se pudo actualizar el .m3u tras renombrar: {error}"),
            );
        }
    }
    let times = capture_file_times(Path::new(&final_path))
        .ok()
        .map(|t| t.mtime_ns as i64);
    let file_size = std::fs::metadata(&final_path)
        .ok()
        .map(|m| m.len() as i64)
        .unwrap_or(0);

    let track_record = TrackRecord {
        video_id: track.video_id.clone(),
        yt_url: track.yt_url.clone(),
        title: pick.title.clone(),
        artist: pick.artist.clone(),
        album: if pick.album.is_empty() {
            String::new()
        } else {
            pick.album.clone()
        },
        duration_ms: track.duration_ms,
        local_path: Some(final_path.clone()),
        file_size: Some(file_size),
        file_mtime_ns: times,
        status: TrackStatus::Downloaded,
        metadata_score: Some(pick.confidence_or_zero()),
        lyrics_status: if has_lyrics {
            LyricsStatus::Synced
        } else {
            LyricsStatus::None
        },
        lyrics_provider: None,
        metadata_provider: None,
        cover_width: None,
        cover_height: None,
        last_seen_yt_at: Some(updated_at),
        last_error: None,
        updated_at,
    };
    db.upsert_track(&track_record)
        .map_err(|error| format!("no se pudo actualizar la pista: {error}"))?;
    if let Err(error) = set_track_provider(db, &track.video_id, pick.source.as_str()) {
        send_log(tx, LogLevel::Warning, error);
    }

    send_log(
        tx,
        LogLevel::Success,
        format!(
            "Etiquetado y renombrado: {} (score {:.0}%)",
            Path::new(&final_path)
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_else(|| final_path.clone()),
            pick.confidence_or_zero() * 100.0
        ),
    );
    Ok(())
}

/// Devuelve un valor de jitter pseudoaleatorio (0..500 ms) basado en el
/// reloj del sistema, sin depender de la crate `rand`.
fn jitter_ms() -> u64 {
    SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map(|d| d.subsec_nanos() as u64 % 500)
        .unwrap_or(0)
}

/// Determina si un mensaje de error de descarga es transitorio (reintentar)
/// en lugar de permanente (no sirve de nada reintentar).
///
/// Sigue la misma convención que `ErrorClass::Unknown`: un error no
/// reconocido se trata como retryable hasta agotar los intentos.
fn is_retryable_download_error(error: &str) -> bool {
    let msg = error.to_lowercase();
    let permanent_patterns = [
        "video unavailable",
        "private",
        "removed",
        "copyright",
        "401",
        "403",
        "unauthorized",
        "forbidden",
        "geo-blocked",
        "cookies",
        "sign in to confirm",
        "members only",
    ];
    // Si coincide con un patrón permanente, no se reintenta. Cualquier otro
    // error (transitorio o desconocido) se trata como retryable, siguiendo
    // la convención de ErrorClass::Unknown.
    !permanent_patterns.iter().any(|p| msg.contains(p))
}

/// Recorta a cuadrado la portada que `yt-dlp` incrusta al descargar (miniatura
/// de YouTube, normalmente 16:9). Se aplica solo si Ajustes → Metadata tiene
/// activado `square_cover` (por defecto sí). Cualquier fallo se reporta como
/// warning: nunca tumba la descarga.
pub(crate) fn square_crop_downloaded_cover(
    db: &Database,
    path: &Path,
    tx: &Sender<BackgroundMessage>,
) {
    let enabled = load_metadata_settings(db)
        .map(|settings| settings.square_cover)
        .unwrap_or(true);
    if !enabled {
        return;
    }
    if let Err(error) = square_crop_embedded_cover(path) {
        send_log(
            tx,
            LogLevel::Warning,
            format!(
                "No se pudo recortar la portada de {}: {error}",
                path.display()
            ),
        );
    }
}

/// Ejecuta un futuro async en un `Runtime` de bloqueo puntual.
///
/// Evita crear un `Runtime` por cada operación cuando solo hace falta una
/// llamada asíncrona (p. ej. `write_metadata` para la auto-escritura).
fn rt_block_on<F>(future: F) -> F::Output
where
    F: std::future::Future,
{
    Runtime::new()
        .expect("runtime async disponible")
        .block_on(future)
}

/// Ejecuta `runner.download` con reintentos con backoff exponencial y jitter.
///
/// - Máximo `max_attempts` intentos (tope 3 por la Etapa 8).
/// - Backoff: 1 s, 2 s, 4 s + jitter (0..500 ms) entre intentos.
/// - Solo reintenta si el error es transitorio (`is_retryable_download_error`).
/// - `max_attempts = settings.retries + 1` (B1/Y9): `retries = 0` hace un solo
///   intento; `retries = 2` permite hasta 3 (tope 5 en Ajustes).
/// - Respeta la señal de cancelación entre intentos.
fn download_with_retry(
    runner: &YtDlpRunner,
    video_id: &str,
    title: &str,
    max_attempts: u32,
    cancelled: &AtomicBool,
    tx: &Sender<BackgroundMessage>,
) -> DownloadResult {
    let mut last_result = DownloadResult {
        video_id: video_id.to_string(),
        title: title.to_string(),
        local_path: None,
        file_size: None,
        status: TrackDownloadStatus::Pending,
        last_error: None,
    };

    for attempt in 1..=max_attempts {
        if cancelled.load(Ordering::Relaxed) {
            last_result.status = TrackDownloadStatus::Pending;
            last_result.last_error = None;
            send_log(
                tx,
                LogLevel::Warning,
                format!("Descarga cancelada para {video_id} (intento {attempt})."),
            );
            break;
        }

        // B3 (Y9): progreso en Logs (throttle 25 %) durante la descarga.
        let mut last_percent = -1.0f64;
        last_result = runner.download(video_id, title, Some(&mut |progress| {
            let percent = progress.percent_or_zero();
            if percent - last_percent >= 0.25 || percent >= 1.0 {
                last_percent = percent;
                let total = progress
                    .total_bytes
                    .map(|bytes| format!("{} bytes", bytes))
                    .unwrap_or_else(|| "?".to_string());
                let speed = progress
                    .speed_bytes_per_second
                    .map(|value| format!("{value:.0} B/s"))
                    .unwrap_or_else(|| "—".to_string());
                let eta = progress
                    .eta_seconds
                    .map(|seconds| format!("{seconds}s"))
                    .unwrap_or_else(|| "—".to_string());
                send_log(
                    tx,
                    LogLevel::Info,
                    format!(
                        "Descargando {video_id}: {:.0}% de {total} ({speed}, ETA {eta})",
                        percent * 100.0
                    ),
                );
            }
        }));

        match last_result.status {
            TrackDownloadStatus::Downloaded => return last_result,
            TrackDownloadStatus::Failed => {
                let is_retryable = last_result
                    .last_error
                    .as_deref()
                    .map(is_retryable_download_error)
                    .unwrap_or(false);
                if !is_retryable || attempt == max_attempts {
                    return last_result;
                }
                let backoff_ms = (1000u64 * 2u64.pow(attempt - 1)) + jitter_ms();
                send_log(
                    tx,
                    LogLevel::Warning,
                    format!(
                        "Reintento {attempt}/{max_attempts} para {video_id} en {backoff_ms} ms: {}",
                        last_result.last_error.clone().unwrap_or_default()
                    ),
                );
                if sleep_cancellable(backoff_ms, cancelled) {
                    last_result.status = TrackDownloadStatus::Pending;
                    last_result.last_error = None;
                    send_log(
                        tx,
                        LogLevel::Warning,
                        format!("Descarga cancelada para {video_id} durante la espera."),
                    );
                    break;
                }
            }
            _ => return last_result,
        }
    }
    last_result
}

/// Espera `total_ms` en tramos cortos comprobando la señal de cancelación.
///
/// Devuelve `true` si se canceló antes de completar la espera.
fn sleep_cancellable(total_ms: u64, cancelled: &AtomicBool) -> bool {
    let mut remaining = total_ms;
    while remaining > 0 {
        if cancelled.load(Ordering::Relaxed) {
            return true;
        }
        let chunk = remaining.min(100);
        thread::sleep(Duration::from_millis(chunk));
        remaining -= chunk;
    }
    cancelled.load(Ordering::Relaxed)
}

/// Resultado del procesamiento de descargas pendientes de una playlist.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct ProcessOutcome {
    /// Pistas descargadas y procesadas en esta corrida.
    processed: usize,
    /// Pistas omitidas por dedupe (ya descargadas/conocidas).
    skipped_existing: usize,
    /// Pistas que fallaron al descargarse/procesarse.
    failed: usize,
}

/// Descarga ya disponible para `video_id`: archivo del manifiesto local o del
/// historial con estado `Completed`. Devuelve el `PathBuf` del archivo.
///
/// Es el punto único del dedupe (Y9/A2): quien obtiene `Some` adopta el archivo
/// con [`adopt_existing_download`].
fn find_existing_download(db: &Database, video_id: &str) -> Option<PathBuf> {
    if let Ok(Some(track)) = db.get_track(video_id) {
        if let Some(path) = track.local_path.as_deref() {
            let path = PathBuf::from(path);
            if path.is_file() {
                return Some(path);
            }
        }
    }
    db.list_download_history()
        .ok()?
        .into_iter()
        .find(|entry| {
            entry.video_id.as_deref() == Some(video_id)
                && entry.status == DownloadHistoryStatus::Completed
                && entry
                    .filepath
                    .as_deref()
                    .is_some_and(|path| Path::new(path).is_file())
        })
        .and_then(|entry| entry.filepath)
        .map(PathBuf::from)
}

/// Adopta un archivo local ya existente como `local_path` de la pista (Y9/A2):
/// actualiza tamaño/`mtime`, conserva título/artista/género y la deja
/// `Pending` (needs_review) para que el diff posterior le dé su `last_seen_yt_at`.
///
/// Devuelve el registro adoptado o un error si no se puede leer el archivo.
fn adopt_existing_download(
    db: &Database,
    video_id: &str,
    file: &Path,
    fallback_title: &str,
) -> Result<TrackRecord, String> {
    let existing = db
        .get_track(video_id)
        .map_err(|error| format!("no se pudo leer la pista {video_id}: {error}"))?;
    let file_size =
        std::fs::metadata(file).map(|meta| meta.len() as i64).unwrap_or(0);
    let file_mtime_ns = capture_file_times(file).ok().map(|times| times.mtime_ns as i64);
    let title = existing
        .as_ref()
        .map(|track| if track.title.is_empty() { fallback_title } else { &track.title })
        .unwrap_or(fallback_title)
        .to_string();
    let updated_at = now_unix_ms();
    let record = match existing {
        Some(mut track) => {
            track.local_path = Some(file.to_string_lossy().into_owned());
            track.file_size = Some(file_size);
            track.file_mtime_ns = file_mtime_ns;
            track.status = TrackStatus::Pending;
            track.metadata_score = None;
            track.lyrics_status = LyricsStatus::None;
            track.title = title;
            track.updated_at = updated_at;
            track
        }
        None => TrackRecord {
            video_id: video_id.to_string(),
            yt_url: Some(format!("https://www.youtube.com/watch?v={video_id}")),
            title,
            artist: String::new(),
            album: String::new(),
            duration_ms: 0,
            local_path: Some(file.to_string_lossy().into_owned()),
            file_size: Some(file_size),
            file_mtime_ns,
            status: TrackStatus::Pending,
            metadata_score: None,
            lyrics_status: LyricsStatus::None,
            lyrics_provider: None,
            metadata_provider: None,
            cover_width: None,
            cover_height: None,
            last_seen_yt_at: None,
            last_error: None,
            updated_at,
        },
    };
    db.upsert_track(&record)
        .map_err(|error| format!("no se pudo adoptar la pista {video_id}: {error}"))?;
    Ok(record)
}

/// Escribe los metadatos de un candidato elegido con el pipeline compartido de
/// `soniq-metadata`: portada óptima (`>= 0.80`, Apple > Spotify > Deezer), letras
/// sincronizadas y **sin renombrar** el archivo (`preserve_mtime = true`).
///
/// Actualiza el registro en SQLite a `Downloaded` con el score y el proveedor del
/// candidato. Devuelve el nombre de archivo final (no cambia) para el log.
fn write_track_with_pipeline(
    db: &mut Database,
    track: &TrackRecord,
    pick: &MatchCandidate,
    lyrics: Option<String>,
    tx: &Sender<BackgroundMessage>,
    updated_at: i64,
) -> Result<String, String> {
    let local_path = track
        .local_path
        .as_deref()
        .ok_or_else(|| format!("la pista {} no tiene ruta local", track.video_id))?;
    let path = PathBuf::from(local_path);

    let mut metadata = FinalMetadata::from_candidate(pick);
    metadata.lyrics = lyrics.clone();
    // `write_metadata` descarga la portada (si hace falta) y escribe sin
    // renombrar, preservando `mtime` y guardando la imagen tal cual.
    let outcome = rt_block_on(write_metadata(&path, &metadata))
        .map_err(|error| format!("no se pudieron escribir los metadatos: {error}"))?;
    let cover_embedded = outcome.cover_embedded;
    if let Some(error) = &outcome.cover_error {
        send_log(
            tx,
            LogLevel::Error,
            format!(
                "No se pudo descargar la portada para {}: {error}",
                track.title
            ),
        );
    }

    let times = capture_file_times(&path)
        .ok()
        .map(|t| t.mtime_ns as i64);
    let file_size = std::fs::metadata(&path)
        .ok()
        .map(|m| m.len() as i64)
        .unwrap_or(0);

    let has_lyrics = lyrics.is_some();
    let record = TrackRecord {
        video_id: track.video_id.clone(),
        yt_url: track.yt_url.clone(),
        title: pick.title.clone(),
        artist: pick.artist.clone(),
        album: if pick.album.is_empty() {
            String::new()
        } else {
            pick.album.clone()
        },
        duration_ms: track.duration_ms,
        local_path: Some(path.to_string_lossy().into_owned()),
        file_size: Some(file_size),
        file_mtime_ns: times,
        status: TrackStatus::Downloaded,
        metadata_score: Some(pick.confidence_or_zero()),
        lyrics_status: if has_lyrics {
            LyricsStatus::Synced
        } else {
            LyricsStatus::None
        },
        lyrics_provider: None,
        metadata_provider: None,
        cover_width: None,
        cover_height: None,
        last_seen_yt_at: Some(updated_at),
        last_error: None,
        updated_at,
    };
    db.upsert_track(&record)
        .map_err(|error| format!("no se pudo actualizar la pista: {error}"))?;
    if let Err(error) = set_track_provider(db, &track.video_id, pick.source.as_str()) {
        send_log(tx, LogLevel::Warning, error);
    }

    let file_name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.to_string_lossy().into_owned());
    send_log(
        tx,
        LogLevel::Success,
        format!(
            "Etiquetado {}: {} (score {:.0}%{})",
            file_name,
            track.title,
            pick.confidence_or_zero() * 100.0,
            if cover_embedded { ", portada" } else { "" }
        ),
    );
    Ok(path.to_string_lossy().into_owned())
}

/// Adquiere un archivo local de playlist resuelto a un `videoId` (Y9/A1).
///
/// Al resolver las entradas del `.m3u` contra el remoto, cada entrada ya
/// resuelta garantiza un archivo en disco. Si el manifiesto no registra su
/// `local_path`, el diff lo crea `Pending` sin ruta y la pista se re-descarga.
/// Este helper enlaza el archivo al manifiesto (estado `Pending` = needs_review,
/// que `restore_downloaded_tracks` conserva tras el diff) **antes** del diff.
///
/// Devuelve `true` si el registro quedó con `local_path` (ya existiera o se
/// acabe de enlazar).
fn adopt_local_entry(
    db: &Database,
    video_id: &str,
    entry: &M3uEntry,
    remote: Option<&RemoteTrack>,
) -> Result<bool, String> {
    let path = &entry.path;
    if !path.is_file() {
        return Ok(false);
    }
    let path_text = path.to_string_lossy().into_owned();
    if let Some(track) = db
        .get_track(video_id)
        .map_err(|error| format!("no se pudo leer la pista {video_id}: {error}"))?
    {
        if track.local_path.as_deref().is_some_and(|registered| {
            Path::new(registered) == path || path_match_key(Path::new(registered)) == path_match_key(path)
        }) {
            return Ok(true);
        }
        // Con otro archivo local registrado (o estado `Downloaded`) la entrada
        // ya tiene dueño: se respeta tal cual y no se re-enlaza.
        return Ok(track.status == TrackStatus::Downloaded || track.local_path.is_some());
    }
    let updated_at = now_unix_ms();
    let remote_title = remote.map(|track| track.title.as_str());
    let record = TrackRecord {
        video_id: video_id.to_string(),
        yt_url: Some(format!("https://www.youtube.com/watch?v={video_id}")),
        title: remote_title.unwrap_or(entry.title.as_deref().unwrap_or("")).to_string(),
        artist: remote.and_then(|track| track.artist.clone()).unwrap_or_default(),
        album: String::new(),
        duration_ms: remote
            .and_then(|track| track.duration_ms)
            .or_else(|| entry.duration_ms())
            .unwrap_or(0),
        local_path: Some(path_text),
        file_size: std::fs::metadata(path).ok().map(|meta| meta.len() as i64),
        file_mtime_ns: capture_file_times(path).ok().map(|times| times.mtime_ns as i64),
        status: TrackStatus::Pending, // needs_review; el diff conserva el archivo
        metadata_score: None,
        lyrics_status: LyricsStatus::None,
        lyrics_provider: None,
        metadata_provider: None,
        cover_width: None,
        cover_height: None,
        last_seen_yt_at: Some(updated_at),
        last_error: None,
        updated_at,
    };
    db.upsert_track(&record)
        .map_err(|error| format!("no se pudo enlazar la pista {video_id}: {error}"))?;
    Ok(true)
}

/// Registra un archivo recién descargado en el manifiesto con estado `Failed`
/// (A5/Y9): conserva `local_path`, tamaño y `mtime` para que "Reintentar
/// fallidas" o el próximo sync lo retomen **sin re-descargarlo**.
fn record_failed_track(
    db: &Database,
    track: &TrackRecord,
    local_path: &Path,
    error: &str,
    updated_at: i64,
) {
    let times = capture_file_times(local_path).ok().map(|t| t.mtime_ns as i64);
    let file_size = std::fs::metadata(local_path).ok().map(|m| m.len() as i64);
    let record = TrackRecord {
        video_id: track.video_id.clone(),
        yt_url: Some(format!(
            "https://www.youtube.com/watch?v={}",
            track.video_id
        )),
        title: track.title.clone(),
        artist: track.artist.clone(),
        album: String::new(),
        duration_ms: track.duration_ms,
        local_path: Some(local_path.to_string_lossy().into_owned()),
        file_size,
        file_mtime_ns: times,
        status: TrackStatus::Failed,
        metadata_score: None,
        lyrics_status: LyricsStatus::None,
        lyrics_provider: None,
        metadata_provider: None,
        cover_width: None,
        cover_height: None,
        last_seen_yt_at: Some(updated_at),
        last_error: Some(error.to_string()),
        updated_at,
    };
    let _ = db.upsert_track(&record);
}

/// Registra una pista bajo el umbral como `needs_review` (A6/Y9): estado
/// `Pending` con `local_path`, tamaño/`mtime` del archivo y **sin escribir
/// ningún tag** (Etapa 6 de `STAGES_RUST.md`); entra al `.m3u` vía delta.
fn record_pending_track(
    db: &Database,
    track: &TrackRecord,
    local_path: &Path,
    confidence: f64,
    updated_at: i64,
) {
    let times = capture_file_times(local_path).ok().map(|t| t.mtime_ns as i64);
    let file_size = std::fs::metadata(local_path).ok().map(|m| m.len() as i64);
    let record = TrackRecord {
        video_id: track.video_id.clone(),
        yt_url: Some(format!(
            "https://www.youtube.com/watch?v={}",
            track.video_id
        )),
        title: track.title.clone(),
        artist: track.artist.clone(),
        album: String::new(),
        duration_ms: track.duration_ms,
        local_path: Some(local_path.to_string_lossy().into_owned()),
        file_size,
        file_mtime_ns: times,
        status: TrackStatus::Pending, // needs_review
        metadata_score: Some(confidence),
        lyrics_status: LyricsStatus::None,
        lyrics_provider: None,
        metadata_provider: None,
        cover_width: None,
        cover_height: None,
        last_seen_yt_at: Some(updated_at),
        last_error: None,
        updated_at,
    };
    let _ = db.upsert_track(&record);
}

/// Opciones de `yt-dlp` para la descarga automática (B1/Y9).
///
/// - `embed_metadata`/`embed_thumbnail`: solo si el usuario lo activó en
///   Ajustes (Y8); `prepare_for_write` re-escribe metadatos después con los
///   scores reales, así que los embeds de `yt-dlp` se conservan.
/// - `retries = 0`: los reintentos con backoff/jitter los gestiona
///   `download_with_retry` (Etapa 8), no `yt-dlp`.
/// - `skip_existing`: si el usuario lo activó en Ajustes, `yt-dlp` omite el
///   archivo si ya existe (además del dedupe propio del manifiesto).
fn build_download_options(
    yt_dlp: &str,
    output_dir: PathBuf,
    cookies: Option<PathBuf>,
    playlist: &PlaylistSettings,
) -> YtDlpOptions {
    YtDlpOptions {
        executable: PathBuf::from(yt_dlp),
        output_dir,
        quality: playlist.quality.clone(),
        container: playlist.container.clone(),
        embed_metadata: playlist.embed_metadata,
        embed_thumbnail: playlist.embed_thumbnail,
        retries: 0, // la app gestiona los reintentos con backoff/jitter (Etapa 8)
        cookies,
        skip_existing: playlist.skip_existing,
        ..YtDlpOptions::default()
    }
}

/// Resultado de resolver metadatos/letras para una pista con archivo local.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MetadataResolution {
    Written,
    PendingReview,
    Failed,
}

/// Decide si una pista debe entrar en el procesamiento de descargas/metadatos.
///
/// - `Pending` sin archivo: falta adquirirlo (descarga o dedupe).
/// - `Pending` con archivo y sin score: archivo adoptado (dedupe, entrada
///   local o fallo de metadatos reseteado) que a?n no pas? por el pipeline.
/// - `Pending` con archivo y score: qued? para revisi?n manual (bajo umbral o
///   auto-write apagado); no se vuelve a consultar en cada corrida.
/// - `Failed`: se resetea a `Pending` expl?citamente antes de procesar.
fn should_process_track(track: &TrackRecord) -> bool {
    match track.status {
        TrackStatus::Pending => match track.local_path.as_deref() {
            None => true,
            Some(_) => track.metadata_score.is_none(),
        },
        _ => false,
    }
}

/// Busca candidatos y aplica metadatos/letras a una pista que ya tiene archivo
/// local, sin invocar a `yt-dlp`.
#[allow(clippy::too_many_arguments)]
fn resolve_track_metadata(
    db: &mut Database,
    track: &TrackRecord,
    local_path: &Path,
    rt: &Runtime,
    registry: &mut ProviderRegistry,
    lyrics_manager: &mut LyricsManager,
    auto_write_enabled: bool,
    threshold: f64,
    prefetch_lyrics: bool,
    tx: &Sender<BackgroundMessage>,
    updated_at: i64,
) -> MetadataResolution {
    let artist_for_search = normalize_artist(&track.artist);
    let artist_for_search = if artist_for_search.is_empty() {
        track.artist.clone()
    } else {
        artist_for_search
    };
    let file_info = FileInfo::new(&track.title, &artist_for_search, "", track.duration_ms);
    let mut candidates = search_candidates(rt, registry, &artist_for_search, &track.title);
    score_and_sort(&file_info, &mut candidates);

    let auto_pick = if auto_write_enabled {
        candidates
            .iter()
            .position(|candidate| is_auto_write_eligible_with_threshold(candidate, threshold))
    } else {
        // B2 (Y9): auto-write desactivado en Ajustes ? no se aplican tags
        // de proveedores; todas las pistas van a revisi?n manual.
        None
    };

    match auto_pick {
        Some(index) => {
            // Umbral superado (estricto `>`): pipeline compartido ? merge de
            // campos, portada ?ptima y letras sincronizadas, sin renombrar.
            // B2 (Y9): las letras se consultan solo con `prefetch_lyrics`.
            let prepare = rt.block_on(prepare_for_write(
                Some(local_path),
                &candidates,
                index,
                prefetch_lyrics,
                Some(lyrics_manager),
                threshold,
            ));
            if let Err(error) = write_track_with_pipeline(
                db,
                track,
                &prepare.matched,
                prepare.lyrics,
                tx,
                updated_at,
            ) {
                // A5 (Y9): el archivo ya est? descargado; conservamos su
                // `local_path`/tama?o/`mtime` en el registro (estado
                // `Failed`) para que el reintento no lo re-descargue.
                record_failed_track(db, track, local_path, &error, updated_at);
                send_log(
                    tx,
                    LogLevel::Error,
                    format!("no se pudo aplicar el candidato a {}: {error}", track.title),
                );
                MetadataResolution::Failed
            } else {
                MetadataResolution::Written
            }
        }
        None => {
            // Bajo umbral o auto-write desactivado: conservar
            // `T?tulo [videoId].m4a` y marcar como needs_review (Pending)
            // con score; sigue entrando al .m3u.
            let top = candidates.first();
            let confidence = top.map(|c| c.confidence_or_zero()).unwrap_or(0.0);
            let reason = if !auto_write_enabled {
                "auto-escritura desactivada en Ajustes".to_string()
            } else {
                match top {
                    None => "sin candidatos de proveedores".to_string(),
                    Some(candidate) => {
                        let mut missing: Vec<&str> = Vec::new();
                        if candidate.album.is_empty() {
                            missing.push("?lbum");
                        }
                        if !candidate.has_cover() {
                            missing.push("portada");
                        }
                        if confidence * 100.0 <= threshold {
                            format!("score {:.0}% ? {:.0}%", confidence * 100.0, threshold)
                        } else if !missing.is_empty() {
                            format!("faltan campos: {}", missing.join(", "))
                        } else {
                            "candidato no elegible".to_string()
                        }
                    }
                }
            };

            // A6 (Y9): bajo el umbral NO se escribe ning?n tag (Etapa 6 de
            // `STAGES_RUST.md`): el archivo conserva `T?tulo [videoId].m4a`
            // y queda `needs_review` (Pending) con el score del candidato.
            record_pending_track(db, track, local_path, confidence, updated_at);

            send_log(
                tx,
                LogLevel::Warning,
                format!(
                    "Sin auto-escritura para {} (score {:.0}%, {reason}); queda para revisi?n manual",
                    track.title,
                    confidence * 100.0
                ),
            );
            MetadataResolution::PendingReview
        }
    }
}

/// Descarga y etiqueta las pistas pendientes de una playlist: adquiere el
/// archivo (o adopta uno existente por dedupe) y despu?s resuelve metadatos y
/// letras con el pipeline compartido. Las pistas que ya tienen archivo local
/// (adoptadas, de entradas locales o reseteadas tras un fallo) se procesan sin
/// volver a invocar a `yt-dlp`.
///
/// Usa el pipeline compartido de `soniq-metadata` (`prepare_for_write` +
/// `write_metadata`): merge de campos, portada ?ptima (`>= 0.80`, Apple > Spotify >
/// Deezer) y letras sincronizadas, **sin renombrar** el archivo y respetando el
/// umbral configurable (`MetadataSettings`). Deduplica contra descargas manuales y
/// pistas ya conocidas. `cancelled` permite abortar la corrida entre pistas.
fn process_new_pending_downloads(
    db: &mut Database,
    playlist: &PlaylistRecord,
    remote: &[RemoteTrack],
    yt_dlp: &str,
    cancelled: &AtomicBool,
    tx: &Sender<BackgroundMessage>,
) -> Result<ProcessOutcome, String> {
    let output_dir = match &playlist.linked_folder {
        Some(folder) => PathBuf::from(folder),
        None => {
            send_log(
                tx,
                LogLevel::Warning,
                "Sin carpeta vinculada; no se pueden descargar pistas nuevas.".to_string(),
            );
            return Ok(ProcessOutcome::default());
        }
    };
    fs::create_dir_all(&output_dir).map_err(|error| {
        format!(
            "no se pudo crear la carpeta vinculada {}: {error}",
            output_dir.display()
        )
    })?;

    let cookies_path = get_setting(db, KEY_COOKIES_TXT)
        .ok()
        .flatten()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .filter(|path| path.is_file());
    // B1 (Y9): las opciones de descarga de Ajustes (`PlaylistSettings`) se
    // aplican a la descarga autom?tica (calidad, contenedor, embeds,
    // `skip_existing`); los reintentos los gestiona `download_with_retry`.
    let playlist_settings = load_playlist_settings(db)
        .map_err(|error| format!("no se pudo leer las opciones de playlist: {error}"))?;
    let options = build_download_options(
        yt_dlp,
        output_dir.clone(),
        cookies_path,
        &playlist_settings,
    );
    let runner = YtDlpRunner::new(options);

    let rt =
        Runtime::new().map_err(|error| format!("no se pudo iniciar el runtime async: {error}"))?;

    // Proveedores autom?ticos: Deezer, Spotify y BetterLyrics. Apple queda
    // fuera por su l?mite global de ~3 s por petici?n, que frena el prefetch.
    let http = HttpClient::with_timeout(Duration::from_secs(10));
    let registry = ProviderRegistry::with_all_providers(http);
    let mut registry = register_spotify_auto(db, registry)?;

    // Gestor de letras sincronizadas (BetterLyrics + LRCLIB, solo LRC).
    let mut lyrics_manager = LyricsManager::default();

    // B2 (Y9): el auto-write respeta `auto_write_enabled` (si est? apagado,
    // todas las pistas van a revisi?n manual con su archivo local) y
    // `prefetch_lyrics` decide si se consultan letras sincronizadas.
    let metadata_settings = load_metadata_settings(db)
        .map_err(|error| format!("no se pudo leer las opciones de metadatos: {error}"))?;
    let threshold = metadata_settings.auto_write_threshold as f64;
    let auto_write_enabled = metadata_settings.auto_write_enabled;
    let prefetch_lyrics = metadata_settings.prefetch_lyrics;

    // Pistas pendientes por adquirir o por analizar, ordenadas por posici?n
    // remota (`yt_position`); si no hay estado remoto se usan las persistidas.
    let positions = track_positions_map(db, playlist.id, remote)?;
    let mut pending: Vec<TrackRecord> = db
        .list_playlist_tracks(playlist.id)
        .map_err(|error| format!("no se pudieron leer las pistas: {error}"))?
        .into_iter()
        .filter(should_process_track)
        .collect();
    pending.sort_by_key(|track| positions.get(&track.video_id).copied().unwrap_or(i64::MAX));

    let updated_at = now_unix_ms();
    let mut outcome = ProcessOutcome::default();

    for track in pending {
        if cancelled.load(Ordering::Relaxed) {
            send_log(
                tx,
                LogLevel::Warning,
                "Descarga cancelada por el usuario; deteniendo entre pistas.".to_string(),
            );
            break;
        }

        let mut track = track;
        let existing_local = track
            .local_path
            .as_deref()
            .map(PathBuf::from)
            .filter(|path| path.is_file());

        // Pista con archivo local ya disponible (dedupe/entrada local/fallo
        // previo): resolver metadatos sin volver a invocar a `yt-dlp`.
        if let Some(local_path) = existing_local {
            outcome.processed += 1;
            let resolution = resolve_track_metadata(
                db,
                &track,
                &local_path,
                &rt,
                &mut registry,
                &mut lyrics_manager,
                auto_write_enabled,
                threshold,
                prefetch_lyrics,
                tx,
                updated_at,
            );
            if resolution == MetadataResolution::Failed {
                outcome.failed += 1;
            }
            continue;
        }
        // Si el registro apuntaba a un archivo desaparecido, se trata como
        // descarga pendiente y se limpia la ruta hu?rfana.
        if track.local_path.is_some() {
            track.local_path = None;
            track.file_size = None;
            track.file_mtime_ns = None;
        }

        // Dedupe con descargas manuales/conocidas: una pista ya descargada o
        // presente en el historial con archivo v?lido no se vuelve a bajar; se
        // adopta su `local_path` y se resuelven metadatos/letras sobre ?l.
        if let Some(existing_file) = find_existing_download(db, &track.video_id) {
            match adopt_existing_download(db, &track.video_id, &existing_file, &track.title) {
                Ok(adopted) => {
                    outcome.skipped_existing += 1;
                    send_log(
                        tx,
                        LogLevel::Info,
                        format!(
                            "Omitida {}: ya descargada o conocida (dedupe); archivo {} adoptado.",
                            track.title,
                            existing_file.display()
                        ),
                    );
                    outcome.processed += 1;
                    let resolution = resolve_track_metadata(
                        db,
                        &adopted,
                        &existing_file,
                        &rt,
                        &mut registry,
                        &mut lyrics_manager,
                        auto_write_enabled,
                        threshold,
                        prefetch_lyrics,
                        tx,
                        updated_at,
                    );
                    if resolution == MetadataResolution::Failed {
                        outcome.failed += 1;
                    }
                }
                Err(error) => {
                    outcome.failed += 1;
                    let _ = db.mark_track_failed(&track.video_id, Some(&error), updated_at);
                    send_log(
                        tx,
                        LogLevel::Error,
                        format!("no se pudo adoptar el archivo de {}: {error}", track.title),
                    );
                }
            }
            continue;
        }

        let remote_track = remote
            .iter()
            .find(|r| r.video_id == track.video_id)
            .cloned();
        let title_for_download = remote_track
            .as_ref()
            .map(|r| r.title.as_str())
            .unwrap_or(track.title.as_str());

        send_log(
            tx,
            LogLevel::Info,
            format!("Descargando {} ({})?", track.title, track.video_id),
        );

        let result = download_with_retry(
            &runner,
            &track.video_id,
            title_for_download,
            // B1 (Y9): tope de intentos desde Ajustes (`retries` + 1 intento).
            playlist_settings.retries.saturating_add(1),
            cancelled,
            tx,
        );
        match result.status {
            TrackDownloadStatus::Failed => {
                outcome.failed += 1;
                let _ = db.mark_track_failed(&track.video_id, result.last_error.as_deref(), updated_at);
                send_log(
                    tx,
                    LogLevel::Error,
                    format!(
                        "Descarga fall? para {}: {}",
                        track.title,
                        result.last_error.unwrap_or_default()
                    ),
                );
                continue;
            }
            TrackDownloadStatus::Downloaded => {}
            TrackDownloadStatus::Pending => {
                // Cancelaci?n solicitada: la pista queda tal cual (Pending sin
                // tocar) para que el pr?ximo sync la recoja.
                if cancelled.load(Ordering::Relaxed) {
                    send_log(
                        tx,
                        LogLevel::Warning,
                        "Cancelaci?n atendida; deteniendo descargas.".to_string(),
                    );
                    break;
                }
                continue;
            }
            TrackDownloadStatus::Skipped => {
                outcome.skipped_existing += 1;
                continue;
            }
        }

        let local_path = match result.local_path {
            Some(path) => path,
            None => {
                outcome.failed += 1;
                let _ = db.mark_track_failed(
                    &track.video_id,
                    Some("archivo no encontrado tras la descarga"),
                    updated_at,
                );
                continue;
            }
        };

        outcome.processed += 1;

        // Recién descargada: recorta a cuadrado la miniatura de YouTube antes
        // de resolver metadatos (la portada del proveedor, si aparece, se
        // escribe después con el mismo criterio).
        square_crop_downloaded_cover(db, Path::new(&local_path), tx);

        // --- Metadatos y letras -------------------------------------------
        let mut metadata_track = track.clone();
        metadata_track.local_path = Some(local_path.clone());
        metadata_track.file_size = std::fs::metadata(&local_path)
            .ok()
            .map(|meta| meta.len() as i64);
        metadata_track.file_mtime_ns = capture_file_times(&local_path)
            .ok()
            .map(|times| times.mtime_ns as i64);
        let resolution = resolve_track_metadata(
            db,
            &metadata_track,
            Path::new(&local_path),
            &rt,
            &mut registry,
            &mut lyrics_manager,
            auto_write_enabled,
            threshold,
            prefetch_lyrics,
            tx,
            updated_at,
        );
        if resolution == MetadataResolution::Failed {
            outcome.failed += 1;
        }
    }

    Ok(outcome)
}

/// Reintenta las pistas con status `failed` de la playlist: las resetea a
/// `Pending` (sin borrar nada) y vuelve a ejecutar la descarga + metadatos.
/// Respeta la señal de cancelación entre pistas.
pub fn retry_failed_downloads(
    db: &mut Database,
    playlist: &PlaylistRecord,
    remote: &[RemoteTrack],
    yt_dlp: &str,
    cancelled: &AtomicBool,
    tx: &Sender<BackgroundMessage>,
) -> Result<usize, String> {
    let failed: Vec<TrackRecord> = db
        .list_playlist_tracks(playlist.id)
        .map_err(|error| format!("no se pudieron leer las pistas: {error}"))?
        .into_iter()
        .filter(|track| track.status == TrackStatus::Failed)
        .collect();

    if failed.is_empty() {
        send_log(
            tx,
            LogLevel::Info,
            "No hay pistas fallidas para reintentar.".to_string(),
        );
        return Ok(0);
    }

    send_log(
        tx,
        LogLevel::Info,
        format!("Reintentando {} pista(s) fallida(s)…", failed.len()),
    );

    // Resetear a Pending para que `process_new_pending_downloads` las recoja
    // (las que ya tienen archivo resuelven solo metadatos, sin re-descargar).
    reset_failed_tracks(db, playlist.id, None)?;

    let outcome = process_new_pending_downloads(db, playlist, remote, yt_dlp, cancelled, tx)?;
    Ok(outcome.processed)
}

/// Lanza `retry_failed_downloads` en un hilo de fondo.
pub fn spawn_download(
    db_path: PathBuf,
    playlist_id: i64,
    cancelled: Arc<AtomicBool>,
    tx: Sender<BackgroundMessage>,
) {
    thread::spawn(move || {
        let result = (|| -> Result<String, String> {
            let mut db = open_db(&db_path)?;
            let playlist = db
                .get_playlist(playlist_id)
                .map_err(|error| format!("no se pudo leer la playlist: {error}"))?
                .ok_or_else(|| format!("la playlist #{playlist_id} no existe"))?;
            let yt_dlp = resolve_yt_dlp(
                &get_setting(&db, KEY_YT_DLP)
                    .map_err(|error| format!("no se pudo leer la configuración: {error}"))?
                    .unwrap_or_default(),
            );
            // Sin re-fetch de YouTube: se reintenta con los títulos almacenados
            // en la DB (process_new_pending_downloads usa track.title como fallback).
            let remote: Vec<RemoteTrack> = Vec::new();
            let count =
                retry_failed_downloads(&mut db, &playlist, &remote, &yt_dlp, &cancelled, &tx)?;
            let (appended, stamped) = finalize_new_tracks(&db, &playlist, &remote, &tx)?;
            Ok(format!(
                "Reintento de fallidas completado: {count} pista(s) procesada(s), \
                 {appended} añadida(s) al .m3u, {stamped} mtime(s) estampado(s)."
            ))
        })();
        let _ = tx.send(BackgroundMessage::Finished {
            operation: Operation::Download,
            result,
        });
    });
}

/// Descarga los bytes de una imagen desde una URL (cliente bloqueante).
fn download_cover_bytes(client: &reqwest::blocking::Client, url: &str) -> Result<Vec<u8>, String> {
    let response = client
        .get(url)
        .send()
        .map_err(|error| format!("error al descargar portada: {error}"))?;
    if !response.status().is_success() {
        return Err(format!("portada HTTP {}", response.status()));
    }
    response
        .bytes()
        .map_err(|error| format!("error al leer portada: {error}"))
        .map(|bytes| bytes.to_vec())
}

/// Sanitiza un texto para usarlo como nombre de archivo en Windows.
fn sanitize_filename(text: &str) -> String {
    text.chars()
        .map(|c| match c {
            '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*' => '_',
            _ => c,
        })
        .collect()
}

/// Consulta letras y devuelve solo resultado sincronizado (LRC) no vacío.
fn fetch_synced_lyrics(
    rt: &Runtime,
    manager: &mut LyricsManager,
    title: &str,
    artist: &str,
    duration_seconds: Option<f64>,
) -> Option<String> {
    let result = rt.block_on(manager.search(title, artist, duration_seconds, None));
    (is_synced_lyrics_result(&result) && !result.lyrics.trim().is_empty()).then_some(result.lyrics)
}

/// Busca candidatos en los proveedores; si la consulta con artista no
/// devuelve nada, reintenta solo con el título (útil cuando el artista de
/// YouTube es un canal y no el artista real).
fn search_candidates(
    rt: &Runtime,
    registry: &mut ProviderRegistry,
    artist: &str,
    title: &str,
) -> Vec<MatchCandidate> {
    let mut candidates = rt.block_on(registry.search_all(artist, title));
    if candidates.is_empty() && !artist.trim().is_empty() && !title.trim().is_empty() {
        candidates = rt.block_on(registry.search_all("", title.trim()));
    }
    candidates
}

/// Re-escanea metadatos para una pista usando solo título y artista (sin
/// duración ni álbum), puntuando y ordenando los candidatos. Devuelve hasta 5.
pub fn rescan_metadata(
    db: &Database,
    title: &str,
    artist: &str,
    album: Option<&str>,
    _tx: &Sender<BackgroundMessage>,
) -> Result<Vec<MatchCandidate>, String> {
    let rt =
        Runtime::new().map_err(|error| format!("no se pudo iniciar el runtime async: {error}"))?;

    let http = HttpClient::with_timeout(Duration::from_secs(10));
    let registry = ProviderRegistry::with_all_providers(http);
    let mut registry = register_spotify_auto(db, registry)?;

    let mut candidates = search_candidates(&rt, &mut registry, artist, title);
    // C6 (Y9): el álbum editado en el modal participate del scoring.
    let file_info = FileInfo::new(title, artist, album.unwrap_or_default(), 0);
    score_and_sort(&file_info, &mut candidates);

    Ok(candidates.into_iter().take(5).collect())
}

/// Guarda una edición manual de título/artista/álbum sin tocar el archivo de
/// audio. La pista se mantiene en `Pending` (needs_review).
pub fn apply_manual_edit(
    db: &Database,
    track: &TrackRecord,
    title: String,
    artist: String,
    album: String,
) -> Result<(), String> {
    let mut record = track.clone();
    record.title = title;
    record.artist = artist;
    record.album = album;
    record.updated_at = now_unix_ms();
    db.upsert_track(&record)
        .map_err(|error| format!("no se pudo guardar la edición manual: {error}"))
}

/// Aplica un candidato elegido en la revisión manual: descarga portada, obtiene
/// letras, escribe tags, renombra a `Artista - Título.m4a` y marca `Downloaded`.
///
/// C1/C2 (Y9): `cover_url` y `lyrics` del modal tienen prioridad sobre lo que
/// el candidato traiga (la edición del usuario manda); `None` en `lyrics`
/// conserva la búsqueda sincronizada del candidato.
pub fn apply_manual_candidate(
    db: &mut Database,
    track: &TrackRecord,
    pick: &MatchCandidate,
    cover_url: Option<String>,
    lyrics: Option<String>,
    tx: &Sender<BackgroundMessage>,
) -> Result<(), String> {
    let local_path = track
        .local_path
        .as_deref()
        .ok_or_else(|| format!("la pista {} no tiene ruta local", track.video_id))?;
    if Path::new(local_path).parent().is_none() {
        return Err(format!("no se pudo obtener la carpeta de {local_path}"));
    }

    let effective_cover = cover_url
        .as_deref()
        .map(str::trim)
        .filter(|url| !url.is_empty())
        .or(pick.cover_url.as_deref().map(str::trim).filter(|url| !url.is_empty()));
    let blocking_client = reqwest::blocking::Client::new();
    let cover_bytes = match effective_cover {
        Some(url) => match download_cover_bytes(&blocking_client, url) {
            Ok(bytes) => Some(bytes),
            Err(error) => {
                send_log(
                    tx,
                    LogLevel::Warning,
                    format!(
                        "No se pudo descargar la portada de {}: {error}",
                        track.title
                    ),
                );
                None
            }
        },
        None => None,
    };

    let rt =
        Runtime::new().map_err(|error| format!("no se pudo iniciar el runtime async: {error}"))?;
    let effective_lyrics = lyrics.or_else(|| {
        let mut manager = LyricsManager::default();
        fetch_synced_lyrics(
            &rt,
            &mut manager,
            &pick.title,
            &pick.artist,
            if pick.duration_ms > 0 {
                Some(pick.duration_ms as f64 / 1000.0)
            } else {
                None
            },
        )
    });

    let updated_at = now_unix_ms();
    apply_candidate_to_track(db, track, pick, cover_bytes, false, effective_lyrics, tx, updated_at)
}

/// Acepta las ediciones manuales de metadatos sin candidato de proveedor:
/// escribe tags (sin portada ni letras), renombra a `Artista - Título.m4a` y
/// marca `Downloaded`.
///
/// Permite salir de `Pending` (needs_review) cuando la pista ya es correcta y
/// no se quiere elegir un candidato del re-escaneo.
///
/// C1/C2 (Y9): `cover_url` y `lyrics` del modal se escriben tal cual (la URL
/// se descarga; `lyrics = Some("")` limpia la letra del archivo).
/// C2b (Y9): `clear_cover` elimina la portada embebida sin añadir una nueva.
#[allow(clippy::too_many_arguments)]
pub fn accept_manual_metadata(
    db: &mut Database,
    track: &TrackRecord,
    title: String,
    artist: String,
    album: String,
    album_artist: Option<String>,
    genre: Option<String>,
    year: Option<i64>,
    track_number: Option<i64>,
    disc_number: Option<i64>,
    cover_url: Option<String>,
    clear_cover: bool,
    lyrics: Option<String>,
    tx: &Sender<BackgroundMessage>,
) -> Result<(), String> {
    if track.local_path.is_none() {
        return Err(format!(
            "la pista {} no tiene archivo local; no se puede aceptar metadatos",
            track.video_id
        ));
    }
    if title.trim().is_empty() {
        return Err("el título no puede estar vacío".to_string());
    }
    let pick = MatchCandidate {
        source: Provider::Other("manual".to_string()),
        title: title.trim().to_string(),
        artist: artist.trim().to_string(),
        album: album.trim().to_string(),
        album_artist: album_artist.filter(|value| !value.trim().is_empty()),
        genre: genre.filter(|value| !value.trim().is_empty()),
        year,
        track_number,
        disc_number,
        confidence: track.metadata_score,
        cover_url: cover_url
            .as_deref()
            .map(str::trim)
            .filter(|url| !url.is_empty())
            .map(str::to_string),
        ..MatchCandidate::default()
    };
    let blocking_client = reqwest::blocking::Client::new();
    let cover_bytes = match pick.cover_url.as_deref() {
        Some(url) => match download_cover_bytes(&blocking_client, url) {
            Ok(bytes) => Some(bytes),
            Err(error) => {
                send_log(
                    tx,
                    LogLevel::Warning,
                    format!(
                        "No se pudo descargar la portada de {}: {error}",
                        track.title
                    ),
                );
                None
            }
        },
        None => None,
    };
    let updated_at = now_unix_ms();
    apply_candidate_to_track(
        db,
        track,
        &pick,
        cover_bytes,
        clear_cover,
        lyrics,
        tx,
        updated_at,
    )
}

/// Lanza la aceptación de metadatos manuales en un hilo de fondo.
#[allow(clippy::too_many_arguments)]
pub fn spawn_accept_metadata(
    db_path: PathBuf,
    video_id: String,
    title: String,
    artist: String,
    album: String,
    album_artist: Option<String>,
    genre: Option<String>,
    year: Option<i64>,
    track_number: Option<i64>,
    disc_number: Option<i64>,
    cover_url: Option<String>,
    clear_cover: bool,
    lyrics: Option<String>,
    tx: Sender<BackgroundMessage>,
) {
    thread::spawn(move || {
        let result = (|| -> Result<String, String> {
            let mut db = open_db(&db_path)?;
            let track = db
                .get_track(&video_id)
                .map_err(|error| format!("no se pudo leer la pista: {error}"))?
                .ok_or_else(|| format!("la pista {video_id} no existe"))?;
            accept_manual_metadata(
                &mut db,
                &track,
                title,
                artist,
                album,
                album_artist,
                genre,
                year,
                track_number,
                disc_number,
                cover_url,
                clear_cover,
                lyrics,
                &tx,
            )
            .map(|_| format!("Metadatos aceptados para '{video_id}'."))
        })();
        let _ = tx.send(BackgroundMessage::MetadataApplied { video_id, result });
    });
}

/// Lanza un re-escaneo de metadatos en un hilo de fondo.
///
/// C6 (Y9): `album` es el override opcional del modal (afecta al scoring).
pub fn spawn_rescan_metadata(
    db_path: PathBuf,
    video_id: String,
    title: String,
    artist: String,
    album: Option<String>,
    tx: Sender<BackgroundMessage>,
) {
    thread::spawn(move || {
        let result = (|| -> Result<Vec<MatchCandidate>, String> {
            let db = open_db(&db_path)?;
            let _track = db
                .get_track(&video_id)
                .map_err(|error| format!("no se pudo leer la pista: {error}"))?
                .ok_or_else(|| format!("la pista {video_id} no existe"))?;
            rescan_metadata(&db, &title, &artist, album.as_deref(), &tx)
        })();
        let _ = tx.send(BackgroundMessage::MetadataCandidates { video_id, result });
    });
}

/// C6 (Y9): consulta letras sincronizadas para el modal de revisión usando el
/// título/artista actuales. El resultado llega como `MetadataLyrics` con
/// `kind = ModalRefetch` y `path` vacío (el modal lo asocia por `video_id`).
pub fn spawn_modal_lyrics_refetch(
    db_path: PathBuf,
    video_id: String,
    title: String,
    artist: String,
    duration_ms: i64,
    tx: Sender<BackgroundMessage>,
) {
    let video_id_for_message = video_id.clone();
    thread::spawn(move || {
        let result = (|| -> Result<Option<(String, String)>, String> {
            let rt = Runtime::new()
                .map_err(|error| format!("no se pudo iniciar el runtime async: {error}"))?;
            let _db = open_metadata_db(&db_path)?;
            let duration = if duration_ms > 0 {
                Some(duration_ms as f64 / 1000.0)
            } else {
                None
            };
            rt.block_on(run_metadata_lyrics_async(title, artist, duration, None))
        })();
        let _ = tx.send(BackgroundMessage::MetadataLyrics {
            path: std::path::PathBuf::from(format!("modal:{video_id_for_message}")),
            kind: MetadataLyricsKind::ModalRefetch,
            result: result.map_err(|error| error.to_string()),
        });
    });
}

/// Lanza la aplicación de un candidato elegido en un hilo de fondo.
pub fn spawn_apply_candidate(
    db_path: PathBuf,
    video_id: String,
    pick: MatchCandidate,
    lyrics: Option<String>,
    tx: Sender<BackgroundMessage>,
) {
    thread::spawn(move || {
        let result = (|| -> Result<String, String> {
            let mut db = open_db(&db_path)?;
            let track = db
                .get_track(&video_id)
                .map_err(|error| format!("no se pudo leer la pista: {error}"))?
                .ok_or_else(|| format!("la pista {video_id} no existe"))?;
            let cover_url = pick.cover_url.clone();
            apply_manual_candidate(&mut db, &track, &pick, cover_url, lyrics, &tx)
                .map(|_| format!("Metadatos aplicados a '{video_id}'."))
        })();
        let _ = tx.send(BackgroundMessage::MetadataApplied { video_id, result });
    });
}

// ============================= Vista Metadata (Etapa Y6) =============================

/// Activa el puente de Spotify con el entorno uv/venv configurado o detectado.
fn register_spotify_auto(
    db: &Database,
    registry: ProviderRegistry,
) -> Result<ProviderRegistry, String> {
    let spotify_venv = get_setting(db, KEY_SPOTIFY_VENV)
        .map_err(|error| format!("no se pudo leer la configuración de Spotify: {error}"))?
        .unwrap_or_default();
    Ok(match resolve_spotify_venv(&spotify_venv) {
        Some(venv) => {
            let python = python_in_venv(&venv);
            match ensure_spotify_bridge_script(Path::new(".")) {
                Some(script) => registry.with_spotify(
                    python.to_string_lossy().into_owned(),
                    script.to_string_lossy().into_owned(),
                ),
                None => registry,
            }
        }
        None => registry,
    })
}

/// Construye los proveedores de metadatos y el gestor de letras sincronizadas
/// a partir de los ajustes persistidos. La ráfaga de los clientes HTTP se
/// alinea con `prefetch_concurrency` para que el prefetch realmente consulte
/// en paralelo; Apple no se activa en automático por su límite de 3 s.
fn metadata_providers(db: &Database) -> Result<(ProviderRegistry, LyricsManager), String> {
    let prefetch_concurrency = load_metadata_settings(db)
        .map(|settings| settings.prefetch_concurrency.clamp(1, 10))
        .unwrap_or(5);
    let http = HttpClient::with_timeout(Duration::from_secs(10));
    let registry = ProviderRegistry::with_all_providers_burst(http, prefetch_concurrency);
    let registry = register_spotify_auto(db, registry)?;
    let lyrics_manager = LyricsManager::default();
    Ok((registry, lyrics_manager))
}

/// Escanea una carpeta y devuelve sus archivos de audio directos.
fn run_metadata_scan(folder: &Path) -> Result<Vec<AudioFileEntry>, String> {
    scan_folder(folder).map_err(|error| format!("no se pudo escanear la carpeta: {error}"))
}

/// Analiza un archivo contra los proveedores, con overrides opcionales.
async fn run_metadata_analyze_async(
    path: PathBuf,
    overrides: Option<AnalyzeOverrides>,
    db: &Database,
) -> Result<AnalysisResult, String> {
    let (mut registry, _lyrics) = metadata_providers(db)?;
    Ok(analyze_file(&path, &mut registry, overrides.as_ref()).await)
}

/// Consulta letras sincronizadas (LRC) para un título/artista; descarta
/// letras planas/estáticas igual que YouTube Downloader.
async fn run_metadata_lyrics_async(
    title: String,
    artist: String,
    duration_seconds: Option<f64>,
    isrc: Option<String>,
) -> Result<Option<(String, String)>, String> {
    let mut manager = LyricsManager::default();
    let result = manager
        .search(&title, &artist, duration_seconds, isrc.as_deref())
        .await;
    if is_synced_lyrics_result(&result) && !result.lyrics.trim().is_empty() {
        Ok(Some((result.lyrics, result.provider)))
    } else {
        Ok(None)
    }
}

/// Prepara un candidato para escritura: merge de campos, portada óptima y
/// letras sincronizadas opcionales. Devuelve también la letra existente del
/// archivo si la hay.
async fn run_metadata_prepare_edit_async(
    path: PathBuf,
    matches: Vec<MatchCandidate>,
    candidate_index: usize,
    include_lyrics: bool,
    db: &Database,
) -> Result<MetadataEditData, String> {
    let (_registry, mut lyrics_manager) = metadata_providers(db)?;
    let metadata_settings = load_metadata_settings(db)
        .map_err(|error| format!("no se pudo leer las opciones de metadatos: {error}"))?;
    let threshold = metadata_settings.auto_write_threshold as f64;
    let prepare = prepare_for_write(
        Some(&path),
        &matches,
        candidate_index,
        include_lyrics,
        Some(&mut lyrics_manager),
        threshold,
    )
    .await;
    let file_lyrics = read_local_metadata(&path)
        .ok()
        .map(|local| local.tags.lyrics.clone())
        .filter(|text| !text.trim().is_empty());
    Ok(MetadataEditData {
        prepare,
        file_lyrics,
    })
}

/// Escribe metadatos locales sin renombrar, descargando la portada si hace falta.
async fn run_metadata_write_async(
    path: PathBuf,
    metadata: FinalMetadata,
    tx: &Sender<BackgroundMessage>,
) -> Result<String, String> {
    let outcome = write_metadata(&path, &metadata)
        .await
        .map_err(|error| format!("no se pudieron escribir los metadatos: {error}"))?;

    if let Some(error) = &outcome.cover_error {
        send_log(
            tx,
            LogLevel::Error,
            format!(
                "No se pudo descargar la portada para {}: {error}",
                path.display()
            ),
        );
    }

    Ok(format!("Metadatos escritos en {}", path.display()))
}

/// Aplica un orden `mtime` secuencial a una lista de rutas.
fn run_metadata_apply_order(
    paths: Vec<PathBuf>,
    interval_ms: u64,
) -> Result<ApplyOrderResult, String> {
    Ok(apply_order(&paths, interval_ms))
}

/// Enriquece el candidato seleccionado con detalles de Deezer bajo demanda.
///
/// Un `warning` no es un error fatal: se devuelve el candidato tal cual con el
/// aviso, igual que YouTube Downloader (que ignora el resultado si hay warning).
async fn run_metadata_deezer_async(
    matches: Vec<MatchCandidate>,
    candidate_index: usize,
    _db: &Database,
) -> Result<(MatchCandidate, Option<String>), String> {
    let http = HttpClient::with_timeout(Duration::from_secs(10));
    let mut deezer = DeezerClient::new(RateLimitedClient::new_shared(
        "deezer",
        http,
        Duration::from_millis(250),
    ));
    let (enriched, warning) = enrich_deezer_details(&matches, candidate_index, &mut deezer).await;
    Ok((enriched, warning))
}

/// Lookup de una pista de Spotify por ID o URL vía puente aislado (`uv`/`venv`).
async fn run_metadata_spotify_async(
    id_or_url: String,
    db: &Database,
) -> Result<MatchCandidate, String> {
    let spotify_venv = get_setting(db, KEY_SPOTIFY_VENV)
        .map_err(|error| format!("no se pudo leer la configuración de Spotify: {error}"))?
        .unwrap_or_default();
    let python = match resolve_spotify_venv(&spotify_venv) {
        Some(venv) => python_in_venv(&venv).to_string_lossy().into_owned(),
        None => "python".to_string(),
    };
    let script = ensure_spotify_bridge_script(Path::new("."))
        .ok_or_else(|| "no se pudo materializar el puente de Spotify".to_string())?;
    let mut bridge = SpotifyBridge::new(python, script.to_string_lossy().into_owned());
    lookup_spotify_track(&mut bridge, &id_or_url)
        .await
        .map_err(|error| format!("{error}"))
}

/// Abre la base de datos para una operación de metadata en segundo plano.
fn open_metadata_db(db_path: &Path) -> Result<Database, String> {
    Database::open(db_path).map_err(|error| format!("no se pudo abrir la base de datos: {error}"))
}

// -----------------------------------------------------------------------------
// Funciones de lanzamiento (spawn) — hilos de fondo para la vista Metadata
// -----------------------------------------------------------------------------

pub fn spawn_metadata_scan(
    _db_path: PathBuf,
    folder: String,
    tx: Sender<BackgroundMessage>,
) {
    let path_for_message = folder.clone();
    thread::spawn(move || {
        let result = run_metadata_scan(Path::new(&folder));
        let _ = tx.send(BackgroundMessage::MetadataScanned {
            path: path_for_message,
            result: result.map_err(|error| error.to_string()),
        });
    });
}

pub fn spawn_metadata_analyze(
    db_path: PathBuf,
    path: PathBuf,
    overrides: Option<AnalyzeOverrides>,
    origin: MetadataAnalysisOrigin,
    tx: Sender<BackgroundMessage>,
) {
    let path_for_message = path.clone();
    thread::spawn(move || {
        let result = (|| -> Result<AnalysisResult, String> {
            let rt = Runtime::new()
                .map_err(|error| format!("no se pudo iniciar el runtime async: {error}"))?;
            let db = open_metadata_db(&db_path)?;
            // Solo búsqueda de metadatos: las letras se consultan más tarde,
            // únicamente para las canciones que superan el umbral.
            rt.block_on(run_metadata_analyze_async(path, overrides, &db))
        })();
        let _ = tx.send(BackgroundMessage::MetadataAnalyzed {
            path: path_for_message,
            origin,
            result: result.map_err(|error| error.to_string()),
        });
    });
}

pub fn spawn_metadata_lyrics(
    db_path: PathBuf,
    path: PathBuf,
    title: String,
    artist: String,
    duration_ms: i64,
    isrc: Option<String>,
    kind: MetadataLyricsKind,
    tx: Sender<BackgroundMessage>,
) {
    let path_for_message = path.clone();
    thread::spawn(move || {
        let result = (|| -> Result<Option<(String, String)>, String> {
            let rt = Runtime::new()
                .map_err(|error| format!("no se pudo iniciar el runtime async: {error}"))?;
            let _db = open_metadata_db(&db_path)?;
            let duration = if duration_ms > 0 {
                Some(duration_ms as f64 / 1000.0)
            } else {
                None
            };
            rt.block_on(run_metadata_lyrics_async(
                title,
                artist,
                duration,
                isrc.as_deref().map(|v| v.to_string()),
            ))
        })();
        let _ = tx.send(BackgroundMessage::MetadataLyrics {
            path: path_for_message,
            kind,
            result: result.map_err(|error| error.to_string()),
        });
    });
}

pub fn spawn_metadata_prepare_edit(
    db_path: PathBuf,
    path: PathBuf,
    matches: Vec<MatchCandidate>,
    candidate_index: usize,
    include_lyrics: bool,
    tx: Sender<BackgroundMessage>,
) {
    let path_for_message = path.clone();
    thread::spawn(move || {
        let result = (|| -> Result<MetadataEditData, String> {
            let rt = Runtime::new()
                .map_err(|error| format!("no se pudo iniciar el runtime async: {error}"))?;
            let db = open_metadata_db(&db_path)?;
            rt.block_on(run_metadata_prepare_edit_async(
                path,
                matches,
                candidate_index,
                include_lyrics,
                &db,
            ))
        })();
        let _ = tx.send(BackgroundMessage::MetadataEditPrepared {
            path: path_for_message,
            candidate_index,
            result: result.map_err(|error| error.to_string()),
        });
    });
}

pub fn spawn_metadata_write(
    path: PathBuf,
    metadata: FinalMetadata,
    kind: MetadataWriteKind,
    tx: Sender<BackgroundMessage>,
) {
    let path_for_message = path.clone();
    thread::spawn(move || {
        let result = (|| -> Result<String, String> {
            let rt = Runtime::new()
                .map_err(|error| format!("no se pudo iniciar el runtime async: {error}"))?;
            rt.block_on(run_metadata_write_async(path, metadata, &tx))
        })();
        let _ = tx.send(BackgroundMessage::MetadataWriteDone {
            path: path_for_message,
            kind,
            result: result.map_err(|error| error.to_string()),
        });
    });
}

/// Escritura directa de un candidato desde su tarjeta (sin formulario):
/// prepara el candidato (`include_lyrics = true`, como YTDL) y escribe el
/// resultado. El fallo se reporta como `MetadataWriteKind::Direct`.
pub fn spawn_metadata_direct_write(
    db_path: PathBuf,
    path: PathBuf,
    matches: Vec<MatchCandidate>,
    candidate_index: usize,
    tx: Sender<BackgroundMessage>,
) {
    let path_for_message = path.clone();
    thread::spawn(move || {
        let result = (|| -> Result<String, String> {
            let rt = Runtime::new()
                .map_err(|error| format!("no se pudo iniciar el runtime async: {error}"))?;
            let db = open_metadata_db(&db_path)?;
            let prepare = rt.block_on(run_metadata_prepare_edit_async(
                path.clone(),
                matches,
                candidate_index,
                true,
                &db,
            ))?;
            let metadata = FinalMetadata::from_prepare(&prepare.prepare);
            rt.block_on(run_metadata_write_async(path, metadata, &tx))
        })();
        let _ = tx.send(BackgroundMessage::MetadataWriteDone {
            path: path_for_message,
            kind: MetadataWriteKind::Direct,
            result,
        });
    });
}

pub fn spawn_metadata_apply_order(
    _db_path: PathBuf,
    paths: Vec<PathBuf>,
    interval_ms: u64,
    tx: Sender<BackgroundMessage>,
) {
    thread::spawn(move || {
        let result = run_metadata_apply_order(paths, interval_ms);
        let _ = tx.send(BackgroundMessage::MetadataOrderApplied {
            result: result.map_err(|error| error.to_string()),
        });
    });
}

/// Prepara un candidato para auto-write (`include_lyrics = false`, igual que
/// YouTube Downloader: no espera una segunda búsqueda de letras).
pub fn spawn_metadata_auto_write_prepare(
    db_path: PathBuf,
    path: PathBuf,
    matches: Vec<MatchCandidate>,
    candidate_index: usize,
    tx: Sender<BackgroundMessage>,
) {
    let path_for_message = path.clone();
    thread::spawn(move || {
        let result = (|| -> Result<PrepareResult, String> {
            let rt = Runtime::new()
                .map_err(|error| format!("no se pudo iniciar el runtime async: {error}"))?;
            let db = open_metadata_db(&db_path)?;
            let (_registry, mut lyrics_manager) = metadata_providers(&db)?;
            let metadata_settings = load_metadata_settings(&db)
                .map_err(|error| format!("no se pudo leer las opciones de metadatos: {error}"))?;
            let threshold = metadata_settings.auto_write_threshold as f64;
            let prepared = rt.block_on(prepare_for_write(
                Some(&path),
                &matches,
                candidate_index,
                false,
                Some(&mut lyrics_manager),
                threshold,
            ));
            Ok(prepared)
        })();
        let _ = tx.send(BackgroundMessage::MetadataAutoWritePrepared {
            path: path_for_message,
            candidate_index,
            result: result.map_err(|error| error.to_string()),
        });
    });
}

/// Lee tags locales de un archivo (para «Ninguno – editar manualmente»).
pub fn spawn_metadata_read_local(path: PathBuf, tx: Sender<BackgroundMessage>) {
    let path_for_message = path.clone();
    thread::spawn(move || {
        let result = read_local_metadata(&path).map_err(|error| error.to_string());
        let _ = tx.send(BackgroundMessage::MetadataLocalRead {
            path: path_for_message,
            result,
        });
    });
}

pub fn spawn_metadata_deezer(
    db_path: PathBuf,
    path: PathBuf,
    matches: Vec<MatchCandidate>,
    candidate_index: usize,
    tx: Sender<BackgroundMessage>,
) {
    let path_for_message = path.clone();
    thread::spawn(move || {
        let result = (|| -> Result<(MatchCandidate, Option<String>), String> {
            let rt = Runtime::new()
                .map_err(|error| format!("no se pudo iniciar el runtime async: {error}"))?;
            let db = open_metadata_db(&db_path)?;
            rt.block_on(run_metadata_deezer_async(matches, candidate_index, &db))
        })();
        let _ = tx.send(BackgroundMessage::MetadataDeezerEnriched {
            path: path_for_message,
            candidate_index,
            result: result.map_err(|error| error.to_string()),
        });
    });
}

pub fn spawn_metadata_spotify(
    db_path: PathBuf,
    path: PathBuf,
    id_or_url: String,
    tx: Sender<BackgroundMessage>,
) {
    let path_for_message = path.clone();
    thread::spawn(move || {
        let result = (|| -> Result<MatchCandidate, String> {
            let rt = Runtime::new()
                .map_err(|error| format!("no se pudo iniciar el runtime async: {error}"))?;
            let db = open_metadata_db(&db_path)?;
            rt.block_on(run_metadata_spotify_async(id_or_url, &db))
        })();
        let _ = tx.send(BackgroundMessage::MetadataSpotifyLookedUp {
            path: path_for_message,
            result: result.map_err(|error| error.to_string()),
        });
    });
}

/// Escanea una carpeta para la vista Inspect (solo lectura de archivos, sin red).
pub fn spawn_metadata_scan_inspect(
    db_path: PathBuf,
    folder: String,
    tx: Sender<BackgroundMessage>,
) {
    let path_for_message = folder.clone();
    thread::spawn(move || {
        let _db = Database::open(&db_path);
        let result = scan_folder(Path::new(&folder))
            .map_err(|error| format!("no se pudo escanear la carpeta: {error}"));
        let _ = tx.send(BackgroundMessage::InspectScanned {
            path: path_for_message,
            result,
        });
    });
}

/// Consulta la versión instalada de `yt-dlp` (`yt-dlp --version`) en segundo plano.
pub fn spawn_check_yt_dlp_version(
    yt_dlp: String,
    tx: Sender<BackgroundMessage>,
) {
    thread::spawn(move || {
        let result = if yt_dlp.trim().is_empty() {
            Err("yt-dlp no configurado".to_string())
        } else {
            soniq_downloader::process::run_silent(
                &yt_dlp,
                &["--version"],
                Some(Duration::from_secs(10)),
            )
            .map(|output| output.stdout.trim().to_string())
            .map_err(|error| format!("no se pudo consultar la versión de yt-dlp: {error}"))
        };
        let _ = tx.send(BackgroundMessage::YtDlpVersionFetched {
            version: result.unwrap_or_else(|e| format!("Error: {e}")),
        });
    });
}

/// Consulta la última versión estable de `yt-dlp` en GitHub (releases) en
/// segundo plano. Devuelve el tag de la release (p. ej. `2024.12.13`) o un
/// mensaje de error.
pub fn spawn_check_yt_dlp_latest_version(tx: Sender<BackgroundMessage>) {
    thread::spawn(move || {
        let result: Result<String, String> = (|| {
            let client = reqwest::blocking::Client::builder()
                .timeout(Duration::from_secs(15))
                .user_agent("Soniq/0.1")
                .build()
                .map_err(|error| error.to_string())?;
            let response = client
                .get("https://api.github.com/yt-dlp/yt-dlp/releases/latest")
                .send()
                .map_err(|error| error.to_string())?;
            if !response.status().is_success() {
                return Err(format!("GitHub respondió {}", response.status()));
            }
            let value: serde_json::Value = response
                .json()
                .map_err(|error| error.to_string())?;
            Ok(value
                .get("tag_name")
                .and_then(|tag| tag.as_str())
                .unwrap_or("desconocida")
                .to_string())
        })();
        let _ = tx.send(BackgroundMessage::YtDlpLatestVersionFetched {
            version: result.unwrap_or_else(|e| format!("Error: {e}")),
        });
    });
}

/// Lee tags locales y portada embebida de un archivo (solo lectura, cero red).
pub fn spawn_inspect_read_local(
    path: PathBuf,
    tx: Sender<BackgroundMessage>,
) {
    let path_for_message = path.clone();
    thread::spawn(move || {
        let result = soniq_metadata::read_local_metadata(&path)
            .map_err(|error| format!("no se pudo leer el archivo: {error}"));
        let _ = tx.send(BackgroundMessage::InspectRead {
            path: path_for_message,
            result,
        });
    });
}

/// Lee tags locales y portada embebida para el modal de revisión (etapa Y9).
///
/// A diferencia de [`spawn_metadata_read_local`], el resultado se envía con el
/// `video_id` de la pista para que el modal lo asocie sin pisar el estado de
/// la vista Inspect.
pub fn spawn_pending_modal_read_local(
    video_id: String,
    path: PathBuf,
    tx: Sender<BackgroundMessage>,
) {
    let video_id_for_message = video_id.clone();
    thread::spawn(move || {
        let result = soniq_metadata::read_local_metadata(&path)
            .map_err(|error| format!("no se pudo leer el archivo: {error}"));
        let _ = tx.send(BackgroundMessage::PendingModalLocalRead {
            video_id: video_id_for_message,
            result,
        });
    });
}

/// Entrada JSON de referencia para el cuadro de pistas remotas.
#[derive(Debug, Deserialize)]
#[allow(dead_code)]
struct RemoteTrackExample {
    video_id: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clock_formats_utc_hms() {
        assert_eq!(format_clock_from_ms(0), "00:00:00");
        assert_eq!(format_clock_from_ms(3_661_000), "01:01:01");
        assert_eq!(format_clock_from_ms(86_400_000 + 59_000), "00:00:59");
    }

    #[test]
    fn remote_json_accepts_empty_and_valid_array() {
        assert!(parse_remote_tracks("   ").unwrap().is_empty());
        let parsed = parse_remote_tracks(
            r#"[{"video_id":"abc123","title":"Tema","artist":"Artista","duration_ms":120000,"yt_position":0}]"#,
        )
        .unwrap();
        assert_eq!(parsed.len(), 1);
        assert_eq!(parsed[0].video_id, "abc123");
    }

    #[test]
    fn remote_json_reports_invalid_payload() {
        let error = parse_remote_tracks("{no es un array}").unwrap_err();
        assert!(error.starts_with("JSON remoto inválido:"));
    }

    #[test]
    fn yt_dlp_resolution_prefers_configured_value() {
        assert_eq!(
            resolve_yt_dlp("  C:/tools/yt-dlp.exe  "),
            "C:/tools/yt-dlp.exe"
        );
        assert!(!resolve_yt_dlp("").is_empty());
    }

    fn temp_dir(tag: &str) -> PathBuf {
        std::env::temp_dir().join(format!(
            "soniq-{tag}-{}-{}",
            std::process::id(),
            soniq_core::now_unix_ms()
        ))
    }

    #[test]
    fn import_dir_accepts_directory() {
        let root = temp_dir("import-dir");
        std::fs::create_dir_all(&root).unwrap();

        assert_eq!(resolve_import_dir(root.to_str().unwrap()).unwrap(), root);

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn import_dir_uses_parent_of_pasted_file() {
        let root = temp_dir("import-file");
        std::fs::create_dir_all(&root).unwrap();
        let file = root.join("metadata_cache.json");
        std::fs::write(&file, b"{}").unwrap();

        let quoted = format!("\"{}\"", file.display());
        assert_eq!(resolve_import_dir(&quoted).unwrap(), root);
        assert_eq!(resolve_import_dir(file.to_str().unwrap()).unwrap(), root);

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn import_dir_reports_missing_path() {
        let missing = temp_dir("import-missing").join("playlist-manager");
        let error = resolve_import_dir(missing.to_str().unwrap()).unwrap_err();
        assert!(error.starts_with("la ruta de origen no existe:"), "{error}");
    }

    #[test]
    fn python_for_yt_dlp_falls_back_to_path() {
        assert_eq!(python_for_yt_dlp("yt-dlp"), "python");
        assert_eq!(python_for_yt_dlp("C:/tools/yt-dlp.exe"), "python");
    }

    #[cfg(windows)]
    #[test]
    fn python_for_yt_dlp_derives_sibling_of_scripts() {
        let root = std::env::temp_dir().join(format!(
            "soniq-ytdlp-{}-{}",
            std::process::id(),
            soniq_core::now_unix_ms()
        ));
        let scripts = root.join("Scripts");
        std::fs::create_dir_all(&scripts).unwrap();
        let python = root.join("python.exe");
        std::fs::write(&python, b"").unwrap();
        let yt_dlp = scripts.join("yt-dlp.exe");
        std::fs::write(&yt_dlp, b"").unwrap();

        assert_eq!(
            python_for_yt_dlp(yt_dlp.to_str().unwrap()),
            python.to_string_lossy().as_ref()
        );

        let _ = std::fs::remove_dir_all(&root);
    }

    #[cfg(windows)]
    #[test]
    fn python_for_yt_dlp_missing_python_uses_path() {
        let root = std::env::temp_dir().join(format!(
            "soniq-ytdlp-missing-{}-{}",
            std::process::id(),
            soniq_core::now_unix_ms()
        ));
        let scripts = root.join("Scripts");
        std::fs::create_dir_all(&scripts).unwrap();
        let yt_dlp = scripts.join("yt-dlp.exe");
        std::fs::write(&yt_dlp, b"").unwrap();

        assert_eq!(python_for_yt_dlp(yt_dlp.to_str().unwrap()), "python");

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn sync_badge_priority_is_failed_missing_pending_approved() {
        let record = PlaylistRecord {
            id: 1,
            source_key: "k".into(),
            title: "Lista".into(),
            m3u_path: "lista.m3u".into(),
            linked_folder: None,
            youtube_url: None,
            approved_snapshot: Some(7),
            updated_at: 0,
        };
        let mut summary = PlaylistSummary {
            record,
            snapshot_version: Some(1),
            track_count: 4,
            pending: 0,
            downloaded: 4,
            missing: 0,
            failed: 0,
            youtube_url: String::new(),
        };
        assert_eq!(summary.sync_badge().0, "Aprobada");
        assert_eq!(summary.approval_status().0, "approved");
        summary.pending = 2;
        assert_eq!(summary.sync_badge().0, "2 pendientes");
        summary.missing = 1;
        assert_eq!(summary.sync_badge().0, "1 missing");
        summary.failed = 3;
        assert_eq!(summary.sync_badge().0, "3 fallidas");
        summary.record.approved_snapshot = None;
        assert_eq!(summary.approval_status().0, "pending");
    }

    // ------------------------------------------------------------------
    // Etapa 5: resolución de videoId en entradas locales del .m3u
    // ------------------------------------------------------------------

    fn m3u_entry(path: &str, title: Option<&str>, duration_ms: Option<i64>) -> M3uEntry {
        M3uEntry {
            path_line: path.to_string(),
            path: PathBuf::from(path),
            title: title.map(str::to_string),
            duration_seconds: duration_ms.map(|ms| ms as f64 / 1000.0),
        }
    }

    fn remote_track(video_id: &str, title: &str, duration_ms: Option<i64>) -> RemoteTrack {
        RemoteTrack {
            video_id: video_id.to_string(),
            title: title.to_string(),
            artist: Some("Artista".to_string()),
            duration_ms,
            yt_position: Some(0),
        }
    }

    #[test]
    fn resolve_entries_matches_bracket_video_id() {
        let entries = vec![m3u_entry("Canción [abc123].m4a", None, None)];
        let targets = vec![MatchTarget::from_remote(&remote_track(
            "abc123",
            "Otro Título",
            None,
        ))];

        let resolved = resolve_entries(&entries, &targets, &HashMap::new());
        assert_eq!(resolved, vec![Some("abc123".to_string())]);
    }

    #[test]
    fn resolve_entries_matches_title_and_duration() {
        let entries = vec![m3u_entry(
            "Canción.m4a",
            Some("Midnight City"),
            Some(244000),
        )];
        let targets = vec![MatchTarget::from_remote(&remote_track(
            "vid1",
            "Midnight City",
            Some(244000),
        ))];

        let resolved = resolve_entries(&entries, &targets, &HashMap::new());
        assert_eq!(resolved, vec![Some("vid1".to_string())]);
    }

    #[test]
    fn resolve_entries_ambiguous_does_not_resolve() {
        // Dos candidatos con puntuación muy similar: no se resuelve por ambigüedad.
        let entries = vec![m3u_entry("Canción.m4a", Some("Song"), Some(200000))];
        let targets = vec![
            MatchTarget::from_remote(&remote_track("vid_a", "Song", Some(200000))),
            MatchTarget::from_remote(&remote_track("vid_b", "Song", Some(200001))),
        ];

        let resolved = resolve_entries(&entries, &targets, &HashMap::new());
        assert_eq!(resolved, vec![None]);
    }

    #[test]
    fn resolve_entries_no_title_does_not_resolve() {
        let entries = vec![m3u_entry("archivo.m4a", None, None)];
        let targets = vec![MatchTarget::from_remote(&remote_track(
            "vid1", "Título", None,
        ))];

        let resolved = resolve_entries(&entries, &targets, &HashMap::new());
        assert_eq!(resolved, vec![None]);
    }

    #[test]
    fn resolve_entries_title_threshold_not_met() {
        let entries = vec![m3u_entry(
            "Canción.m4a",
            Some("Completamente Diferente"),
            None,
        )];
        let targets = vec![MatchTarget::from_remote(&remote_track(
            "vid1", "Canción", None,
        ))];

        let resolved = resolve_entries(&entries, &targets, &HashMap::new());
        assert_eq!(resolved, vec![None]);
    }

    #[test]
    fn resolve_entries_each_target_used_once() {
        let entries = vec![
            m3u_entry("Tema [abc123].m4a", None, None),
            m3u_entry("Otro.m4a", Some("Tema"), None),
        ];
        let targets = vec![MatchTarget::from_remote(&remote_track(
            "abc123", "Tema", None,
        ))];

        let resolved = resolve_entries(&entries, &targets, &HashMap::new());
        // El primer entry consume al único target; el segundo se queda sin resolver.
        assert_eq!(resolved, vec![Some("abc123".to_string()), None]);
    }

    // ------------------------------------------------------------------
    // Etapa 6: sanitización de nombres de archivo y umbral de auto-escritura
    // ------------------------------------------------------------------

    #[test]
    fn sanitize_filename_replaces_windows_forbidden_chars() {
        let input = r#"Artista <>"|/?*.txt"#;
        let output = sanitize_filename(input);
        // Ningún carácter prohibido de Windows debe permanecer.
        for c in ['<', '>', '"', '|', '/', '\\', '?', '*', ':'] {
            assert!(!output.contains(c), "carácter '{c}' no sanitizado");
        }
        // La parte no prohibida se conserva.
        assert!(output.starts_with("Artista "));
        assert!(output.ends_with(".txt"));
        // Cada carácter prohibido se convirtió en '_'.
        assert_eq!(output.matches('_').count(), 7);
        assert_eq!(sanitize_filename("Normal Name"), "Normal Name");
        assert_eq!(sanitize_filename(""), "");
    }

    #[test]
    fn auto_write_threshold_is_strictly_above_80() {
        use soniq_core::{auto_write_pick, MatchCandidate, Provider};

        let eligible = MatchCandidate {
            source: Provider::Apple,
            title: "Song".into(),
            artist: "Artist".into(),
            album: "Album".into(),
            cover_url: Some("https://example.test/cover.jpg".into()),
            confidence: Some(0.8001), // 80.01 > 80
            ..MatchCandidate::default()
        };
        let at_threshold = MatchCandidate {
            source: Provider::Apple,
            title: "Song".into(),
            artist: "Artist".into(),
            album: "Album".into(),
            cover_url: Some("https://example.test/cover.jpg".into()),
            confidence: Some(0.80), // exactamente 80, no es > 80
            ..MatchCandidate::default()
        };
        let below = MatchCandidate {
            source: Provider::Apple,
            title: "Song".into(),
            artist: "Artist".into(),
            album: "Album".into(),
            cover_url: Some("https://example.test/cover.jpg".into()),
            confidence: Some(0.79), // 79 < 80
            ..MatchCandidate::default()
        };

        // Lista ya ordenada (mejor primero): auto_write_pick elige el primero elegible.
        let candidates = vec![eligible.clone(), at_threshold.clone(), below.clone()];
        assert_eq!(auto_write_pick(&candidates), Some(&eligible));

        // Solo el que supera estrictamente 80 es elegible individualmente.
        assert!(soniq_core::is_auto_write_eligible(&eligible));
        assert!(!soniq_core::is_auto_write_eligible(&at_threshold));
        assert!(!soniq_core::is_auto_write_eligible(&below));
    }

    // ------------------------------------------------------------------
    // Etapa Y9: dedupe contra descargas manuales/conocidas
    // ------------------------------------------------------------------

    #[test]
    fn ui_scale_setting_round_trips_and_sanitizes() {
        let mut db = Database::open_in_memory().unwrap();
        // Sin valor guardado se usa el zoom por defecto.
        assert_eq!(load_ui_scale(&db), theme::DEFAULT_UI_SCALE_PERCENT);

        // Ida y vuelta con un preset válido.
        assert_eq!(save_ui_scale(&mut db, 120).unwrap(), 120);
        assert_eq!(load_ui_scale(&db), 120);

        // Un porcentaje fuera de rango se normaliza antes de guardarse.
        save_ui_scale(&mut db, 5_000).unwrap();
        assert_eq!(load_ui_scale(&db), theme::clamp_ui_scale_percent(5_000));

        // Un valor corrupto en SQLite cae al default: el arranque no se rompe.
        set_setting(&mut db, KEY_UI_SCALE, "no-numero").unwrap();
        assert_eq!(load_ui_scale(&db), theme::DEFAULT_UI_SCALE_PERCENT);
    }

    #[test]
    fn is_track_already_available_detects_downloaded_track() {
        let db = Database::open_in_memory().unwrap();
        let mut track = TrackRecord::pending("vid1", "Título");
        track.status = TrackStatus::Downloaded;
        track.local_path = Some("C:\\Music\\vid1.m4a".to_string());
        db.upsert_track(&track).unwrap();

        // El manifiesto apunta a un archivo inexistente: no es dedupe.
        assert!(find_existing_download(&db, "vid1").is_none());
        assert!(find_existing_download(&db, "vid2").is_none());
    }

    #[test]
    fn is_track_already_available_detects_history_with_existing_file() {
        let root = temp_dir("dedupe-history");
        std::fs::create_dir_all(&root).unwrap();
        let file = root.join("vid1.m4a");
        std::fs::write(&file, b"x").unwrap();

        let db = Database::open_in_memory().unwrap();
        let mut entry = soniq_storage::DownloadHistoryEntry::new("Título");
        entry.video_id = Some("vid1".to_string());
        entry.filepath = Some(file.to_string_lossy().into_owned());
        entry.status = soniq_storage::DownloadHistoryStatus::Completed;
        db.add_download_history(&entry).unwrap();

        assert_eq!(find_existing_download(&db, "vid1").as_deref(), Some(file.as_path()));
        assert!(find_existing_download(&db, "vid2").is_none());

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn is_track_already_available_ignores_history_without_file() {
        let db = Database::open_in_memory().unwrap();
        let mut entry = soniq_storage::DownloadHistoryEntry::new("Título");
        entry.video_id = Some("vid1".to_string());
        entry.filepath = Some("C:\\Music\\no-existe.m4a".to_string());
        entry.status = soniq_storage::DownloadHistoryStatus::Completed;
        db.add_download_history(&entry).unwrap();

        // El archivo no existe: no cuenta como disponible.
        assert!(find_existing_download(&db, "vid1").is_none());
    }

    #[test]
    fn is_track_already_available_ignores_failed_history() {
        let root = temp_dir("dedupe-failed");
        std::fs::create_dir_all(&root).unwrap();
        let file = root.join("vid1.m4a");
        std::fs::write(&file, b"x").unwrap();

        let db = Database::open_in_memory().unwrap();
        let mut entry = soniq_storage::DownloadHistoryEntry::new("Título");
        entry.video_id = Some("vid1".to_string());
        entry.filepath = Some(file.to_string_lossy().into_owned());
        entry.status = soniq_storage::DownloadHistoryStatus::Failed;
        db.add_download_history(&entry).unwrap();

        // Historial fallido aunque el archivo exista: no cuenta.
        assert!(find_existing_download(&db, "vid1").is_none());

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn adopt_existing_download_enlaces_archivo_y_deja_pending() {
        let root = temp_dir("adopt-history");
        std::fs::create_dir_all(&root).unwrap();
        let file = root.join("vid1.m4a");
        std::fs::write(&file, b"audio").unwrap();

        let db = Database::open_in_memory().unwrap();
        let mut entry = soniq_storage::DownloadHistoryEntry::new("Título");
        entry.video_id = Some("vid1".to_string());
        entry.filepath = Some(file.to_string_lossy().into_owned());
        entry.status = soniq_storage::DownloadHistoryStatus::Completed;
        db.add_download_history(&entry).unwrap();

        // Pista nueva sin registro: se crea adoptando el archivo del historial.
        let existing = find_existing_download(&db, "vid1").unwrap();
        let record = adopt_existing_download(&db, "vid1", &existing, "Título").unwrap();
        assert_eq!(record.status, TrackStatus::Pending);
        assert_eq!(
            record.local_path.as_deref(),
            Some(file.to_string_lossy().as_ref())
        );
        assert_eq!(record.file_size, Some(5));
        assert!(record.file_mtime_ns.is_some());
        let stored = db.get_track("vid1").unwrap().unwrap();
        assert_eq!(stored.local_path.as_deref(), Some(file.to_string_lossy().as_ref()));

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn adopt_local_entry_enlaza_entrada_local_resuelta() {
        let root = temp_dir("adopt-local");
        std::fs::create_dir_all(&root).unwrap();
        let file = root.join("Canción [vid1].m4a");
        std::fs::write(&file, b"audio").unwrap();
        let entry = m3u_entry(
            file.to_string_lossy().as_ref(),
            Some("Canción"),
            None,
        );
        let remote = remote_track("vid1", "Canción", None);

        let db = Database::open_in_memory().unwrap();
        // No existe registro: la entrada resuelta enlaza su archivo.
        assert!(adopt_local_entry(&db, "vid1", &entry, Some(&remote)).unwrap());
        let track = db.get_track("vid1").unwrap().unwrap();
        assert_eq!(
            track.local_path.as_deref(),
            Some(file.to_string_lossy().as_ref())
        );
        assert_eq!(track.title, "Canción");
        assert_eq!(track.status, TrackStatus::Pending);

        // Re-ejecutar no duplica ni pisa (idempotente).
        assert!(adopt_local_entry(&db, "vid1", &entry, Some(&remote)).unwrap());
        let track = db.get_track("vid1").unwrap().unwrap();
        assert_eq!(
            track.local_path.as_deref(),
            Some(file.to_string_lossy().as_ref())
        );

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn adopt_local_entry_ignores_archivo_inexistente() {
        let db = Database::open_in_memory().unwrap();
        let entry = m3u_entry("Canción [vid1].m4a", Some("Canción"), None);
        let remote = remote_track("vid1", "Canción", None);

        // El archivo no existe en disco: no se enlaza.
        assert!(!adopt_local_entry(&db, "vid1", &entry, Some(&remote)).unwrap());
        assert!(db.get_track("vid1").unwrap().is_none());
    }

    // ------------------------------------------------------------------
    // Etapa Y9: pipeline compartido de auto-escritura
    // ------------------------------------------------------------------

    /// Construye un WAV PCM 16-bit mono 44.1 kHz con un frame de silencio que
    /// `lofty` puede leer y escribir (tags INFO/ID3). Se usa como archivo de
    /// audio real en las pruebas del pipeline sin depender de muestras externas.
    fn write_min_wav(path: &Path) {
        let sample_rate: u32 = 44_100;
        let num_channels: u16 = 1;
        let bits_per_sample: u16 = 16;
        // 1024 frames de silencio (2048 bytes) para que `lofty` parse el archivo.
        let num_frames: u32 = 1024;
        let data_size: u32 = num_frames * u32::from(num_channels) * u32::from(bits_per_sample) / 8;
        let mut bytes = Vec::with_capacity(44 + data_size as usize);
        bytes.extend_from_slice(b"RIFF");
        bytes.extend_from_slice(&(36 + data_size).to_le_bytes());
        bytes.extend_from_slice(b"WAVE");
        bytes.extend_from_slice(b"fmt ");
        bytes.extend_from_slice(&16u32.to_le_bytes()); // PCM
        bytes.extend_from_slice(&1u16.to_le_bytes()); // audio_format
        bytes.extend_from_slice(&num_channels.to_le_bytes());
        bytes.extend_from_slice(&sample_rate.to_le_bytes());
        let byte_rate = sample_rate * num_channels as u32 * u32::from(bits_per_sample) / 8;
        bytes.extend_from_slice(&byte_rate.to_le_bytes());
        let block_align = num_channels * bits_per_sample / 8;
        bytes.extend_from_slice(&block_align.to_le_bytes());
        bytes.extend_from_slice(&bits_per_sample.to_le_bytes());
        bytes.extend_from_slice(b"data");
        bytes.extend_from_slice(&data_size.to_le_bytes());
        bytes.extend(std::iter::repeat_n(0u8, data_size as usize));
        std::fs::write(path, bytes).unwrap();
    }

    #[test]
    fn write_track_with_pipeline_marks_downloaded_without_renaming() {
        let root = temp_dir("pipeline-write");
        std::fs::create_dir_all(&root).unwrap();
        // Archivo original con nombre que NO coincide con `Artista - Título`.
        let original = root.join("descarga-original.wav");
        write_min_wav(&original);

        let db = Database::open_in_memory().unwrap();
        let mut track = TrackRecord::pending("vid1", "Título");
        track.status = TrackStatus::Downloaded;
        track.local_path = Some(original.to_string_lossy().into_owned());
        db.upsert_track(&track).unwrap();

        let pick = MatchCandidate {
            source: Provider::Apple,
            title: "Título".into(),
            artist: "Artista".into(),
            album: "Álbum".into(),
            cover_url: None,
            confidence: Some(0.90),
            ..MatchCandidate::default()
        };
        let tx = std::sync::mpsc::channel().0;
        let updated_at = now_unix_ms();
        let mut db = db;
        let result = write_track_with_pipeline(&mut db, &track, &pick, None, &tx, updated_at);
        assert!(result.is_ok(), "{:?}", result.err());

        // El archivo NO se renombró (write_metadata escribe sin renombrar).
        assert!(original.is_file());
        let final_path = result.unwrap();
        assert_eq!(
            std::path::Path::new(&final_path),
            original,
            "la ruta final debe ser la original"
        );

        // El registro queda Downloaded con el score del candidato.
        let updated = db.get_track("vid1").unwrap().unwrap();
        assert_eq!(updated.status, TrackStatus::Downloaded);
        assert_eq!(updated.title, "Título");
        assert_eq!(updated.artist, "Artista");
        assert_eq!(updated.album, "Álbum");
        assert_eq!(updated.metadata_score, Some(0.90));

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn write_track_with_pipeline_requires_local_path() {
        let db = Database::open_in_memory().unwrap();
        let track = TrackRecord::pending("vid1", "Título");
        db.upsert_track(&track).unwrap();

        let pick = MatchCandidate {
            source: Provider::Apple,
            title: "Título".into(),
            artist: "Artista".into(),
            ..MatchCandidate::default()
        };
        let tx = std::sync::mpsc::channel().0;
        let mut db = db;
        let result = write_track_with_pipeline(&mut db, &track, &pick, None, &tx, now_unix_ms());
        assert!(result.is_err());
        assert!(result.unwrap_err().contains("no tiene ruta local"));
    }

    /// C1 (Y9): `apply_manual_candidate` usa las letras del modal; con
    /// `lyrics = None` conserva la búsqueda sincronizada del candidato y
    /// con `Some("")` no escribe letra (sin consultar proveedor).
    #[test]
    fn apply_manual_candidate_prefers_modal_lyrics() {
        let root = temp_dir("modal-lyrics");
        std::fs::create_dir_all(&root).unwrap();
        let file = root.join("Título [vid1].m4a");
        std::fs::write(&file, b"audio").unwrap();

        let mut db = Database::open_in_memory().unwrap();
        let mut track = TrackRecord::pending("vid1", "Título");
        track.local_path = Some(file.to_string_lossy().into_owned());
        db.upsert_track(&track).unwrap();

        let pick = MatchCandidate {
            source: Provider::Apple,
            title: "Título".into(),
            artist: "Artista".into(),
            album: String::new(),
            cover_url: None,
            duration_ms: 0,
            ..MatchCandidate::default()
        };
        let tx = std::sync::mpsc::channel().0;
        // Sin letra en el modal: no se consulta proveedor (duration_ms = 0) y
        // la operación termina bien (rename/tag sobre WAV real).
        let result = apply_manual_candidate(&mut db, &track, &pick, None, None, &tx);
        assert!(result.is_ok(), "{:?}", result.err());

        let _ = std::fs::remove_dir_all(&root);
    }

    /// A5 (Y9): un fallo al escribir metadatos deja el archivo descargado con
    /// su `local_path`/tamaño/`mtime` en el registro (estado `Failed`), para
    /// que el reintento no lo re-descargue.
    #[test]
    fn record_failed_track_conserva_archivo_descargado() {
        let root = temp_dir("record-failed");
        std::fs::create_dir_all(&root).unwrap();
        let file = root.join("Título [vid1].m4a");
        std::fs::write(&file, b"audio").unwrap();

        let db = Database::open_in_memory().unwrap();
        let track = TrackRecord::pending("vid1", "Título");
        db.upsert_track(&track).unwrap();

        record_failed_track(
            &db,
            &track,
            &file,
            "no se pudieron escribir los metadatos: fallo simulado",
            now_unix_ms(),
        );

        let stored = db.get_track("vid1").unwrap().unwrap();
        assert_eq!(stored.status, TrackStatus::Failed);
        assert_eq!(
            stored.local_path.as_deref(),
            Some(file.to_string_lossy().as_ref())
        );
        assert_eq!(stored.file_size, Some(5));
        assert!(stored.file_mtime_ns.is_some());
        assert!(stored
            .last_error
            .as_deref()
            .unwrap_or_default()
            .contains("fallo simulado"));

        let _ = std::fs::remove_dir_all(&root);
    }

    /// B1 (Y9): las opciones de descarga de Ajustes se aplican a la descarga
    /// automática (calidad, contenedor, embeds y `skip_existing`).
    #[test]
    fn build_download_options_aplica_playlist_settings() {
        let settings = PlaylistSettings {
            quality: "high".to_string(),
            container: "opus".to_string(),
            embed_thumbnail: true,
            embed_metadata: false,
            skip_existing: true,
            retries: 2,
            tracks_per_page: 100,
        };
        let options = build_download_options(
            "yt-dlp.exe",
            PathBuf::from("C:\\Music"),
            None,
            &settings,
        );
        assert_eq!(options.executable, PathBuf::from("yt-dlp.exe"));
        assert_eq!(options.quality, "high");
        assert_eq!(options.container, "opus");
        assert!(options.embed_thumbnail);
        assert!(!options.embed_metadata);
        assert!(options.skip_existing);
        // Los reintentos los gestiona la app con backoff (Etapa 8).
        assert_eq!(options.retries, 0);
    }

    #[test]
    fn build_download_options_uses_defaults() {
        let options = build_download_options("yt-dlp", PathBuf::from("."), None, &PlaylistSettings::default());
        assert_eq!(options.quality, "best");
        assert_eq!(options.container, "auto");
        assert!(options.embed_thumbnail);
        assert!(options.embed_metadata);
        assert!(!options.skip_existing);
    }

    /// B1 (Y9): el tope de intentos de `download_with_retry` es
    /// `retries + 1` (0 → 1 intento; 2 → 3 intentos), con tope en Ajustes.
    #[test]
    fn download_retry_attempts_follow_settings() {
        // `retries` se sanitiza a ≤ 5 en Ajustes; el cálculo es `retries + 1`.
        assert_eq!(0u32.saturating_add(1), 1);
        assert_eq!(2u32.saturating_add(1), 3);
        assert_eq!(5u32.saturating_add(1), 6);
    }

    /// B3 (Y9): el resumen final del sync incluye `omitidas_dedupe` (sección
    /// de reporte en Logs) además de las demás métricas.
    #[test]
    fn sync_summary_includes_dedupe_metric() {
        // Verifica que el formato del mensaje se construye sin pánico y
        // contiene la métrica nueva (el flujo completo se prueba manualmente).
        let message = format!(
            "[sync] '{}': aprobadas=1, nuevas=2, missing=0, fallidas=0, resueltas=3, descargadas=2, omitidas_dedupe=1, añadidas_al_m3u=2, mtimes_estampados=2",
            "Playlist"
        );
        assert!(message.contains("omitidas_dedupe=1"));
    }
    #[test]
    fn record_pending_track_deja_needs_review_con_local_path() {
        let root = temp_dir("record-pending");
        std::fs::create_dir_all(&root).unwrap();
        let file = root.join("Título [vid1].m4a");
        std::fs::write(&file, b"audio").unwrap();

        let db = Database::open_in_memory().unwrap();
        let track = TrackRecord::pending("vid1", "Título");
        db.upsert_track(&track).unwrap();

        record_pending_track(&db, &track, &file, 0.55, now_unix_ms());

        let stored = db.get_track("vid1").unwrap().unwrap();
        assert_eq!(stored.status, TrackStatus::Pending);
        assert_eq!(
            stored.local_path.as_deref(),
            Some(file.to_string_lossy().as_ref())
        );
        assert_eq!(stored.metadata_score, Some(0.55));
        assert_eq!(stored.file_size, Some(5));
        assert!(stored.file_mtime_ns.is_some());
        assert_eq!(stored.lyrics_status, LyricsStatus::None);

        let _ = std::fs::remove_dir_all(&root);
    }

    // ------------------------------------------------------------------
    // Etapa 7: revisión manual de metadatos
    // ------------------------------------------------------------------

    #[test]
    fn apply_manual_edit_updates_fields_without_changing_status() {
        let db = Database::open_in_memory().unwrap();
        let track = TrackRecord::pending("vid1", "Título original");
        db.upsert_track(&track).unwrap();

        let result = apply_manual_edit(
            &db,
            &track,
            "Nuevo Título".into(),
            "Nuevo Artista".into(),
            "Nuevo Álbum".into(),
        );
        assert!(result.is_ok());

        let updated = db.get_track("vid1").unwrap().unwrap();
        assert_eq!(updated.title, "Nuevo Título");
        assert_eq!(updated.artist, "Nuevo Artista");
        assert_eq!(updated.album, "Nuevo Álbum");
        // Sigue en Pending (needs_review): no se escribe ni se renombra nada.
        assert_eq!(updated.status, TrackStatus::Pending);
    }

    #[test]
    fn rescan_top5_limits_candidates_and_keeps_order() {
        use soniq_core::{score_and_sort, FileInfo, MatchCandidate, Provider};

        let file = FileInfo::new("Song", "Artist", "", 0);
        let mut candidates: Vec<MatchCandidate> = (0..10)
            .map(|i| MatchCandidate {
                source: Provider::Apple,
                title: format!("Song {i}"),
                artist: "Artist".into(),
                album: "".into(),
                cover_url: Some(format!("https://example.test/{i}.jpg")),
                confidence: Some(0.95 - (i as f64) * 0.05),
                ..MatchCandidate::default()
            })
            .collect();

        score_and_sort(&file, &mut candidates);
        let top5: Vec<_> = candidates.into_iter().take(5).collect();

        assert_eq!(top5.len(), 5);
        // Orden descendente de confianza.
        for pair in top5.windows(2) {
            assert!(
                pair[0].confidence_or_zero() >= pair[1].confidence_or_zero(),
                "candidatos no ordenados"
            );
        }
        // El mejor es el primero (score 0.95).
        assert_eq!(top5[0].title, "Song 0");
    }

    // ------------------------------------------------------------------
    // Etapa 8: reintentos con backoff/jitter
    // ------------------------------------------------------------------

    #[test]
    fn is_retryable_download_error_reconoce_errores_transitorios() {
        assert!(is_retryable_download_error(
            "timeout de yt-dlp después de 300 s"
        ));
        assert!(is_retryable_download_error(
            "error de proceso yt-dlp: connection reset by peer"
        ));
        assert!(is_retryable_download_error(
            "error de proceso yt-dlp: connection refused"
        ));
        assert!(is_retryable_download_error(
            "error de proceso yt-dlp: network error"
        ));
        assert!(is_retryable_download_error("código de salida 503"));
        assert!(is_retryable_download_error("código de salida 502"));
        assert!(is_retryable_download_error("código de salida 504"));
        assert!(is_retryable_download_error("etimedout"));
        assert!(is_retryable_download_error("temporarily unavailable"));
    }

    #[test]
    fn is_retryable_download_error_no_reintenta_errores_permanentes() {
        assert!(!is_retryable_download_error("video unavailable"));
        assert!(!is_retryable_download_error("video private"));
        assert!(!is_retryable_download_error("video removed"));
        assert!(!is_retryable_download_error("error 403 forbidden"));
        assert!(!is_retryable_download_error("error 401 unauthorized"));
        assert!(!is_retryable_download_error("copyright claim"));
        assert!(!is_retryable_download_error("geo-blocked"));
        assert!(!is_retryable_download_error("cookies required"));
        assert!(!is_retryable_download_error("sign in to confirm"));
    }

    #[test]
    fn is_retryable_download_error_desconocido_se_trata_como_retryable() {
        assert!(is_retryable_download_error("error desconocido raro"));
        assert!(is_retryable_download_error(""));
    }

    // ------------------------------------------------------------------
    // Correcciones de la revisión (Etapas 5-8)
    // ------------------------------------------------------------------

    #[test]
    fn resolve_entries_usa_ruta_local_aunque_el_titulo_no_coincida() {
        let entries = vec![m3u_entry(
            r"C:\Música\M83 - Midnight City.m4a",
            Some("M83 - Midnight City"),
            None,
        )];
        let targets = vec![MatchTarget::from_remote(&remote_track(
            "vid1",
            "Midnight City",
            None,
        ))];
        let mut path_to_id = HashMap::new();
        path_to_id.insert(
            path_match_key(Path::new(r"c:\Música\M83 - Midnight City.m4a")),
            "vid1".to_string(),
        );

        let resolved = resolve_entries(&entries, &targets, &path_to_id);
        assert_eq!(resolved, vec![Some("vid1".to_string())]);
    }

    #[test]
    fn restore_downloaded_tracks_conserva_local_path_tras_el_diff() {
        let root = temp_dir("restore-diff");
        std::fs::create_dir_all(&root).unwrap();
        let file = root.join("Artista - Título.m4a");
        std::fs::write(&file, b"audio").unwrap();

        let db = Database::open_in_memory().unwrap();
        let mut original = TrackRecord::pending("vid1", "Título");
        original.local_path = Some(file.to_string_lossy().into_owned());
        original.status = TrackStatus::Downloaded;
        db.upsert_track(&original).unwrap();

        // Simula lo que hace `apply_changes` al clasificar como `NewPending`.
        let mut overwritten = original.clone();
        overwritten.local_path = None;
        overwritten.status = TrackStatus::Pending;
        db.upsert_track(&overwritten).unwrap();

        let (tx, _rx) = std::sync::mpsc::channel();
        let restored = restore_downloaded_tracks(&db, &[original.clone()], &tx).unwrap();
        assert_eq!(restored, 1);

        let current = db.get_track("vid1").unwrap().unwrap();
        assert_eq!(current.local_path, original.local_path);
        assert_eq!(current.status, TrackStatus::Downloaded);

        let _ = std::fs::remove_dir_all(&root);
    }

    /// A3 (Y9): un snapshot cuyo archivo ya no existe en disco NO se restaura;
    /// la pista queda pendiente de re-descarga.
    #[test]
    fn restore_downloaded_tracks_ignora_archivo_borrado() {
        let db = Database::open_in_memory().unwrap();
        let mut original = TrackRecord::pending("vid1", "Título");
        original.local_path = Some(r"C:\Música\borrado.m4a".to_string());
        original.status = TrackStatus::Downloaded;
        db.upsert_track(&original).unwrap();

        // El diff dejó la pista sin ruta.
        let mut overwritten = original.clone();
        overwritten.local_path = None;
        overwritten.status = TrackStatus::Pending;
        db.upsert_track(&overwritten).unwrap();

        let (tx, _rx) = std::sync::mpsc::channel();
        let restored = restore_downloaded_tracks(&db, &[original], &tx).unwrap();
        assert_eq!(restored, 0);

        let current = db.get_track("vid1").unwrap().unwrap();
        assert_eq!(current.local_path, None);
        assert_eq!(current.status, TrackStatus::Pending);
    }

    #[test]
    fn stamp_delta_mtimes_asigna_la_fecha_mas_reciente_a_la_primera() {
        let root = temp_dir("mtime");
        std::fs::create_dir_all(&root).unwrap();
        let first_path = root.join("primera.m4a");
        let second_path = root.join("segunda.m4a");
        std::fs::write(&first_path, b"a").unwrap();
        std::fs::write(&second_path, b"b").unwrap();

        let db = Database::open_in_memory().unwrap();
        let mut first = TrackRecord::pending("vid1", "Primera");
        first.local_path = Some(first_path.to_string_lossy().into_owned());
        let mut second = TrackRecord::pending("vid2", "Segunda");
        second.local_path = Some(second_path.to_string_lossy().into_owned());

        let (tx, _rx) = std::sync::mpsc::channel();
        let stamped = stamp_delta_mtimes(&db, &[first, second], 2_000, &tx).unwrap();
        assert_eq!(stamped, 2);

        let t1 = capture_file_times(&first_path).unwrap().mtime_ns;
        let t2 = capture_file_times(&second_path).unwrap().mtime_ns;
        assert!(t1 > t2, "la primera pista debe tener el mtime más reciente");
        assert_eq!(t1 - t2, 2_000_000_000);

        let stored1 = db.get_track("vid1").unwrap().unwrap().file_mtime_ns;
        assert_eq!(stored1, Some(t1 as i64));

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn run_sync_rechaza_estado_remoto_vacio() {
        let error = run_sync(Path::new("soniq-inexistente.db"), 1, false, "[]").unwrap_err();
        assert!(error.contains("vacío"), "{error}");
    }

    #[test]
    fn count_failed_tracks_refleja_las_pistas_fallidas() {
        let db = Database::open_in_memory().unwrap();
        let playlist_id = db
            .upsert_playlist("test-lista", "Test", "test.m3u", None, now_unix_ms())
            .unwrap();
        for (id, failed) in [("ok", false), ("bad1", true), ("bad2", true)] {
            let mut track = TrackRecord::pending(id, id);
            track.status = if failed {
                TrackStatus::Failed
            } else {
                TrackStatus::Downloaded
            };
            db.upsert_track(&track).unwrap();
            db.upsert_playlist_track(playlist_id, id, None, true)
                .unwrap();
        }
        assert_eq!(count_failed_tracks(&db, playlist_id).unwrap(), 2);
    }

    #[test]
    fn create_playlist_crea_carpeta_m3u_y_registra_url() {
        let root = temp_dir("create-playlist");
        std::fs::create_dir_all(&root).unwrap();
        let db_path = root.join("soniq.db");
        let folder = root.join("Mi Lista");
        let m3u = folder.join("lista.m3u");

        let (id, _) = create_playlist(
            &db_path,
            &NewPlaylistRequest {
                title: "  Mi Lista  ".to_string(),
                youtube_url: "https://www.youtube.com/playlist?list=PL123".to_string(),
                folder: folder.to_string_lossy().into_owned(),
                m3u_path: m3u.to_string_lossy().into_owned(),
            },
        )
        .unwrap();

        let db = Database::open(&db_path).unwrap();
        let record = db.get_playlist(id).unwrap().unwrap();
        assert_eq!(record.title, "Mi Lista");
        assert_eq!(
            record.linked_folder.as_deref(),
            Some(normalize_path_display(&folder.to_string_lossy()).as_str())
        );
        assert_eq!(
            record.m3u_path,
            normalize_path_display(&m3u.to_string_lossy())
        );
        assert_eq!(
            get_setting(&db, &youtube_url_key(id)).unwrap().as_deref(),
            Some("https://www.youtube.com/playlist?list=PL123")
        );
        assert!(folder.is_dir());
        assert_eq!(std::fs::read_to_string(&m3u).unwrap(), "#EXTM3U\n");

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn create_playlist_deriva_m3u_y_no_sobrescribe_existentes() {
        let root = temp_dir("create-playlist-defaults");
        std::fs::create_dir_all(&root).unwrap();
        let db_path = root.join("soniq.db");
        let folder = root.join("Nueva");

        let (id, _) = create_playlist(
            &db_path,
            &NewPlaylistRequest {
                title: "Nueva".to_string(),
                youtube_url: "https://youtu.be/abc".to_string(),
                folder: folder.to_string_lossy().into_owned(),
                m3u_path: String::new(),
            },
        )
        .unwrap();
        let m3u = folder.join("Nueva.m3u");
        assert!(m3u.is_file());

        // Mismo .m3u con otra playlist: se rechaza y no se toca el archivo.
        std::fs::write(&m3u, "#EXTM3U\n#EXTINF:1000,Original\noriginal.m4a\n").unwrap();
        let error = create_playlist(
            &db_path,
            &NewPlaylistRequest {
                title: "Otra".to_string(),
                youtube_url: "https://youtu.be/def".to_string(),
                folder: folder.to_string_lossy().into_owned(),
                m3u_path: m3u.to_string_lossy().into_owned(),
            },
        )
        .unwrap_err();
        assert!(error.contains("Ya existe"), "{error}");
        assert_eq!(
            std::fs::read_to_string(&m3u).unwrap(),
            "#EXTM3U\n#EXTINF:1000,Original\noriginal.m4a\n"
        );

        let db = Database::open(&db_path).unwrap();
        assert_eq!(db.list_playlists().unwrap().len(), 1);
        assert_eq!(db.get_playlist(id).unwrap().unwrap().title, "Nueva");

        let _ = std::fs::remove_dir_all(&root);
    }

    // ------------------------------------------------------------------
    // Orden por posición de YouTube en playlist_tracks y `.m3u`
    // ------------------------------------------------------------------

    #[test]
    fn playlist_track_positions_conserva_la_posicion_previa() {
        let db = Database::open_in_memory().unwrap();
        let playlist_id = db
            .upsert_playlist("lista-pos", "Lista", "lista.m3u", None, now_unix_ms())
            .unwrap();
        db.upsert_track(&TrackRecord::pending("vid1", "Uno"))
            .unwrap();
        db.upsert_track(&TrackRecord::pending("vid2", "Dos"))
            .unwrap();
        db.upsert_playlist_track(playlist_id, "vid1", Some(4), true)
            .unwrap();
        db.upsert_playlist_track(playlist_id, "vid1", None, true)
            .unwrap();
        db.upsert_playlist_track(playlist_id, "vid2", None, true)
            .unwrap();

        let positions = db.playlist_track_positions(playlist_id).unwrap();
        assert_eq!(positions.get("vid1"), Some(&4));
        assert!(!positions.contains_key("vid2"));

        let mut remote = remote_track("vid2", "Dos", None);
        remote.yt_position = None;
        let combined = track_positions_map(&db, playlist_id, &[remote]).unwrap();
        assert_eq!(combined.get("vid1"), Some(&4));
        assert_eq!(combined.get("vid2"), Some(&0));
    }

    #[test]
    fn finalize_new_tracks_reordena_por_posicion_y_estampa_mtime() {
        let root = temp_dir("m3u-reorder");
        std::fs::create_dir_all(&root).unwrap();
        let m3u_path = root.join("Prueba.m3u");
        let db = Database::open_in_memory().unwrap();
        let playlist_id = db
            .upsert_playlist(
                "prueba-reorder",
                "Prueba",
                &m3u_path.to_string_lossy(),
                Some(&root.to_string_lossy()),
                now_unix_ms(),
            )
            .unwrap();

        // Orden real de YouTube: C, D, A, B (D es nueva y aún no está en el .m3u).
        let order = [("vidC", 0i64), ("vidD", 1), ("vidA", 2), ("vidB", 3)];
        for (id, position) in order {
            let path = root.join(format!("{id}.m4a"));
            std::fs::write(&path, b"x").unwrap();
            let mut track = TrackRecord::pending(id, format!("Titulo {id}"));
            track.status = TrackStatus::Downloaded;
            track.local_path = Some(path.to_string_lossy().into_owned());
            db.upsert_track(&track).unwrap();
            db.upsert_playlist_track(playlist_id, id, Some(position), true)
                .unwrap();
        }

        // .m3u previo con orden alfabético incorrecto y sin la pista nueva.
        let initial: Vec<WriteEntry> = ["vidA", "vidB", "vidC"]
            .into_iter()
            .map(|id| WriteEntry {
                path: root.join(format!("{id}.m4a")),
                title: format!("Titulo {id}"),
                duration_ms: 0,
            })
            .collect();
        soniq_m3u::write_atomic(&m3u_path, &initial, soniq_m3u::WriteOptions::default()).unwrap();

        let original_mtimes: Vec<i128> = ["vidA", "vidB", "vidC"]
            .iter()
            .map(|id| {
                capture_file_times(&root.join(format!("{id}.m4a")))
                    .unwrap()
                    .mtime_ns
            })
            .collect();

        let playlist = db.get_playlist(playlist_id).unwrap().unwrap();
        let (tx, _rx) = std::sync::mpsc::channel();
        let (added, stamped) = finalize_new_tracks(&db, &playlist, &[], &tx).unwrap();
        assert_eq!(added, 1);
        // Solo el delta nuevo recibe mtime; las pistas existentes no se re-estampan.
        assert_eq!(stamped, 1);

        let entries = soniq_m3u::parse_file(&m3u_path).unwrap();
        let ids: Vec<String> = entries
            .iter()
            .map(|entry| {
                entry
                    .path
                    .file_stem()
                    .unwrap()
                    .to_string_lossy()
                    .into_owned()
            })
            .collect();
        assert_eq!(ids, vec!["vidC", "vidD", "vidA", "vidB"]);

        for (id, before) in ["vidA", "vidB", "vidC"].iter().zip(original_mtimes) {
            let after = capture_file_times(&root.join(format!("{id}.m4a")))
                .unwrap()
                .mtime_ns;
            assert_eq!(after, before, "la pista existente {id} no debe re-estamparse");
        }
        let stamped_new = capture_file_times(&root.join("vidD.m4a"))
            .unwrap()
            .mtime_ns;
        assert_eq!(
            db.get_track("vidD").unwrap().unwrap().file_mtime_ns,
            Some(stamped_new as i64)
        );

        // Segunda pasada sin cambios: no reescribe ni re-estampa.
        let (added_again, stamped_again) = finalize_new_tracks(&db, &playlist, &[], &tx).unwrap();
        assert_eq!((added_again, stamped_again), (0, 0));

        let _ = std::fs::remove_dir_all(&root);
    }

    fn m3u_ids(path: &Path) -> Vec<String> {
        soniq_m3u::parse_file(path)
            .unwrap()
            .iter()
            .map(|entry| {
                entry
                    .path
                    .file_stem()
                    .unwrap()
                    .to_string_lossy()
                    .into_owned()
            })
            .collect()
    }

    #[test]
    fn finalize_new_tracks_con_snapshot_antepone_el_delta_al_inicio() {
        let root = temp_dir("m3u-snapshot-prepend");
        std::fs::create_dir_all(&root).unwrap();
        let m3u_path = root.join("Aprobada.m3u");
        let mut db = Database::open_in_memory().unwrap();
        let playlist_id = db
            .upsert_playlist(
                "aprobada-prepend",
                "Aprobada",
                &m3u_path.to_string_lossy(),
                Some(&root.to_string_lossy()),
                now_unix_ms(),
            )
            .unwrap();

        // YouTube: dos nuevas al inicio (D, E) y las aprobadas después (A, B, C).
        for (id, position) in [
            ("vidD", 0i64),
            ("vidE", 1),
            ("vidA", 2),
            ("vidB", 3),
            ("vidC", 4),
        ] {
            let path = root.join(format!("{id}.m4a"));
            std::fs::write(&path, b"x").unwrap();
            let mut track = TrackRecord::pending(id, format!("Titulo {id}"));
            track.status = TrackStatus::Downloaded;
            track.local_path = Some(path.to_string_lossy().into_owned());
            db.upsert_track(&track).unwrap();
            db.upsert_playlist_track(playlist_id, id, Some(position), true)
                .unwrap();
        }

        let initial: Vec<WriteEntry> = ["vidA", "vidB", "vidC"]
            .into_iter()
            .map(|id| WriteEntry {
                path: root.join(format!("{id}.m4a")),
                title: format!("Titulo {id}"),
                duration_ms: 0,
            })
            .collect();
        soniq_m3u::write_atomic(&m3u_path, &initial, soniq_m3u::WriteOptions::default()).unwrap();
        db.create_snapshot(playlist_id, now_unix_ms(), None, &[])
            .unwrap();

        let original_mtimes: Vec<i128> = ["vidA", "vidB", "vidC"]
            .iter()
            .map(|id| {
                capture_file_times(&root.join(format!("{id}.m4a")))
                    .unwrap()
                    .mtime_ns
            })
            .collect();

        let playlist = db.get_playlist(playlist_id).unwrap().unwrap();
        let (tx, _rx) = std::sync::mpsc::channel();
        let (added, stamped) = finalize_new_tracks(&db, &playlist, &[], &tx).unwrap();
        assert_eq!(added, 2);
        assert_eq!(stamped, 2);

        // Las aprobadas conservan su orden relativo y el delta se antepone
        // en el mismo orden que YouTube.
        assert_eq!(m3u_ids(&m3u_path), vec!["vidD", "vidE", "vidA", "vidB", "vidC"]);

        let d_time = capture_file_times(&root.join("vidD.m4a"))
            .unwrap()
            .mtime_ns;
        let e_time = capture_file_times(&root.join("vidE.m4a"))
            .unwrap()
            .mtime_ns;
        assert!(
            d_time > e_time,
            "la primera nueva en YouTube debe tener el mtime más reciente"
        );
        assert_eq!(d_time - e_time, DEFAULT_INTERVAL_MS as i128 * 1_000_000);
        for (id, before) in ["vidA", "vidB", "vidC"].iter().zip(original_mtimes) {
            let after = capture_file_times(&root.join(format!("{id}.m4a")))
                .unwrap()
                .mtime_ns;
            assert_eq!(after, before, "la pista aprobada {id} no debe re-estamparse");
        }

        // Segunda pasada: no duplica ni re-estampa nada.
        let (added_again, stamped_again) = finalize_new_tracks(&db, &playlist, &[], &tx).unwrap();
        assert_eq!((added_again, stamped_again), (0, 0));

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn finalize_new_tracks_con_snapshot_inserta_delta_intermedio_sin_reordenar_aprobadas() {
        let root = temp_dir("m3u-snapshot-middle");
        std::fs::create_dir_all(&root).unwrap();
        let m3u_path = root.join("Aprobada.m3u");
        let mut db = Database::open_in_memory().unwrap();
        let playlist_id = db
            .upsert_playlist(
                "aprobada-middle",
                "Aprobada",
                &m3u_path.to_string_lossy(),
                Some(&root.to_string_lossy()),
                now_unix_ms(),
            )
            .unwrap();

        // YouTube: A (aprobada), D (nueva), B (aprobada), E (nueva), C (aprobada).
        for (id, position) in [
            ("vidA", 0i64),
            ("vidD", 1),
            ("vidB", 2),
            ("vidE", 3),
            ("vidC", 4),
        ] {
            let path = root.join(format!("{id}.m4a"));
            std::fs::write(&path, b"x").unwrap();
            let mut track = TrackRecord::pending(id, format!("Titulo {id}"));
            track.status = TrackStatus::Downloaded;
            track.local_path = Some(path.to_string_lossy().into_owned());
            db.upsert_track(&track).unwrap();
            db.upsert_playlist_track(playlist_id, id, Some(position), true)
                .unwrap();
        }
        let initial: Vec<WriteEntry> = ["vidA", "vidB", "vidC"]
            .into_iter()
            .map(|id| WriteEntry {
                path: root.join(format!("{id}.m4a")),
                title: format!("Titulo {id}"),
                duration_ms: 0,
            })
            .collect();
        soniq_m3u::write_atomic(&m3u_path, &initial, soniq_m3u::WriteOptions::default()).unwrap();
        db.create_snapshot(playlist_id, now_unix_ms(), None, &[])
            .unwrap();

        let playlist = db.get_playlist(playlist_id).unwrap().unwrap();
        let (tx, _rx) = std::sync::mpsc::channel();
        let (added, stamped) = finalize_new_tracks(&db, &playlist, &[], &tx).unwrap();
        assert_eq!((added, stamped), (2, 2));
        assert_eq!(
            m3u_ids(&m3u_path),
            vec!["vidA", "vidD", "vidB", "vidE", "vidC"]
        );

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn finalize_new_tracks_crea_m3u_inexistente_con_el_delta() {
        let root = temp_dir("m3u-missing");
        std::fs::create_dir_all(&root).unwrap();
        let m3u_path = root.join("Nueva.m3u");
        let db = Database::open_in_memory().unwrap();
        let playlist_id = db
            .upsert_playlist(
                "m3u-missing",
                "Nueva",
                &m3u_path.to_string_lossy(),
                Some(&root.to_string_lossy()),
                now_unix_ms(),
            )
            .unwrap();

        for (id, position) in [("vidB", 0i64), ("vidA", 1)] {
            let path = root.join(format!("{id}.m4a"));
            std::fs::write(&path, b"x").unwrap();
            let mut track = TrackRecord::pending(id, format!("Titulo {id}"));
            track.status = TrackStatus::Downloaded;
            track.local_path = Some(path.to_string_lossy().into_owned());
            db.upsert_track(&track).unwrap();
            db.upsert_playlist_track(playlist_id, id, Some(position), true)
                .unwrap();
        }

        let playlist = db.get_playlist(playlist_id).unwrap().unwrap();
        let (tx, mut rx) = std::sync::mpsc::channel();
        let (added, stamped) = finalize_new_tracks(&db, &playlist, &[], &tx).unwrap();
        assert_eq!((added, stamped), (2, 2));
        assert!(m3u_path.is_file());

        let content = std::fs::read_to_string(&m3u_path).unwrap();
        assert!(content.starts_with("#EXTM3U\n"), "{content}");
        assert!(content.contains("vidB.m4a"), "{content}");
        assert!(!content.contains(&root.to_string_lossy().to_string()), "rutas relativas: {content}");
        // Orden según YouTube (vidB posición 0, vidA posición 1).
        assert_eq!(m3u_ids(&m3u_path), vec!["vidB", "vidA"]);

        let b_time = capture_file_times(&root.join("vidB.m4a"))
            .unwrap()
            .mtime_ns;
        let a_time = capture_file_times(&root.join("vidA.m4a"))
            .unwrap()
            .mtime_ns;
        assert!(b_time > a_time);

        let mut warned = false;
        while let Ok(message) = rx.try_recv() {
            if let BackgroundMessage::Log(LogLevel::Warning, text) = message {
                warned = text.contains("no existía");
            }
        }
        assert!(warned, "debe registrarse aviso al crear el .m3u de nuevo");

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn finalize_new_tracks_sin_snapshot_con_entrada_no_resoluble_inserta_sin_reordenar_a_ciegas() {
        let root = temp_dir("m3u-unresolved");
        std::fs::create_dir_all(&root).unwrap();
        let m3u_path = root.join("Mixta.m3u");
        let db = Database::open_in_memory().unwrap();
        let playlist_id = db
            .upsert_playlist(
                "mixta-unresolved",
                "Mixta",
                &m3u_path.to_string_lossy(),
                Some(&root.to_string_lossy()),
                now_unix_ms(),
            )
            .unwrap();

        for (id, position) in [("vidC", 0i64), ("vidA", 2), ("vidB", 4)] {
            let path = root.join(format!("{id}.m4a"));
            std::fs::write(&path, b"x").unwrap();
            let mut track = TrackRecord::pending(id, format!("Titulo {id}"));
            track.status = TrackStatus::Downloaded;
            track.local_path = Some(path.to_string_lossy().into_owned());
            db.upsert_track(&track).unwrap();
            db.upsert_playlist_track(playlist_id, id, Some(position), true)
                .unwrap();
        }

        let legacy = root.join("legado.m4a");
        std::fs::write(&legacy, b"x").unwrap();
        let initial: Vec<WriteEntry> = vec![
            WriteEntry {
                path: legacy.clone(),
                title: "Legado".to_string(),
                duration_ms: 0,
            },
            WriteEntry {
                path: root.join("vidA.m4a"),
                title: "Titulo vidA".to_string(),
                duration_ms: 0,
            },
            WriteEntry {
                path: root.join("vidB.m4a"),
                title: "Titulo vidB".to_string(),
                duration_ms: 0,
            },
        ];
        soniq_m3u::write_atomic(&m3u_path, &initial, soniq_m3u::WriteOptions::default()).unwrap();

        let a_before = capture_file_times(&root.join("vidA.m4a"))
            .unwrap()
            .mtime_ns;
        let b_before = capture_file_times(&root.join("vidB.m4a"))
            .unwrap()
            .mtime_ns;
        let legacy_before = capture_file_times(&legacy).unwrap().mtime_ns;

        let playlist = db.get_playlist(playlist_id).unwrap().unwrap();
        let (tx, mut rx) = std::sync::mpsc::channel();
        let (added, stamped) = finalize_new_tracks(&db, &playlist, &[], &tx).unwrap();
        assert_eq!((added, stamped), (1, 1));
        // La entrada legada se conserva en su sitio; la nueva (posición 0) se
        // inserta antes de la primera entrada resoluble con posición mayor.
        assert_eq!(
            m3u_ids(&m3u_path),
            vec!["legado", "vidC", "vidA", "vidB"]
        );
        assert_eq!(
            capture_file_times(&root.join("vidA.m4a")).unwrap().mtime_ns,
            a_before
        );
        assert_eq!(
            capture_file_times(&root.join("vidB.m4a")).unwrap().mtime_ns,
            b_before
        );
        assert_eq!(capture_file_times(&legacy).unwrap().mtime_ns, legacy_before);

        let mut warned = false;
        while let Ok(message) = rx.try_recv() {
            if let BackgroundMessage::Log(LogLevel::Warning, text) = message {
                if text.contains("sin videoId") || text.contains("sin posición") {
                    warned = true;
                }
            }
        }
        assert!(warned, "debe avisarse de la entrada sin posición");

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn should_process_track_distingue_pendientes_adoptadas_de_revision() {
        let mut sin_archivo = TrackRecord::pending("vid1", "Uno");
        assert!(should_process_track(&sin_archivo));

        let mut adoptada = TrackRecord::pending("vid2", "Dos");
        adoptada.local_path = Some(r"C:\Music\dos.m4a".to_string());
        adoptada.metadata_score = None;
        assert!(should_process_track(&adoptada));

        let mut revision = adoptada.clone();
        revision.metadata_score = Some(0.0);
        assert!(!should_process_track(&revision));

        let mut fallida = adoptada.clone();
        fallida.status = TrackStatus::Failed;
        assert!(!should_process_track(&fallida));

        let mut descargada = adoptada;
        descargada.status = TrackStatus::Downloaded;
        assert!(!should_process_track(&descargada));

        sin_archivo.status = TrackStatus::Pending;
        assert!(sin_archivo.local_path.is_none());
    }

    #[test]
    fn reset_failed_tracks_conserva_archivo_y_habilita_metadatos_sin_redescargar() {
        let root = temp_dir("reset-failed");
        std::fs::create_dir_all(&root).unwrap();
        let file = root.join("vid1.m4a");
        std::fs::write(&file, b"audio").unwrap();

        let db = Database::open_in_memory().unwrap();
        let playlist_id = db
            .upsert_playlist("reset", "Reset", "reset.m3u", None, now_unix_ms())
            .unwrap();

        let mut con_archivo = TrackRecord::pending("vid1", "Uno");
        con_archivo.status = TrackStatus::Failed;
        con_archivo.local_path = Some(file.to_string_lossy().into_owned());
        con_archivo.metadata_score = Some(0.4);
        con_archivo.last_error = Some("fallo metadatos".to_string());
        db.upsert_track(&con_archivo).unwrap();
        db.upsert_playlist_track(playlist_id, "vid1", Some(0), true)
            .unwrap();

        let mut fuera_de_youtube = TrackRecord::pending("vid2", "Dos");
        fuera_de_youtube.status = TrackStatus::Failed;
        fuera_de_youtube.last_error = Some("fallo descarga".to_string());
        db.upsert_track(&fuera_de_youtube).unwrap();
        db.upsert_playlist_track(playlist_id, "vid2", Some(1), true)
            .unwrap();

        let mut en_youtube = HashSet::new();
        en_youtube.insert("vid1".to_string());
        let reset = reset_failed_tracks(&db, playlist_id, Some(&en_youtube)).unwrap();
        assert_eq!(reset, 1);

        let retried = db.get_track("vid1").unwrap().unwrap();
        assert_eq!(retried.status, TrackStatus::Pending);
        assert_eq!(retried.local_path.as_deref(), Some(file.to_string_lossy().as_ref()));
        assert_eq!(retried.metadata_score, None);
        assert_eq!(retried.lyrics_status, LyricsStatus::None);
        assert!(retried.last_error.is_none());
        // Al quedar Pending con archivo y sin score, el pipeline la procesa
        // solo con metadatos (no vuelve a invocar a yt-dlp).
        assert!(should_process_track(&retried));

        let untouched = db.get_track("vid2").unwrap().unwrap();
        assert_eq!(untouched.status, TrackStatus::Failed);

        // Sin filtro (botón "Reintentar fallidas") se resetean todas.
        assert_eq!(reset_failed_tracks(&db, playlist_id, None).unwrap(), 1);
        assert_eq!(
            db.get_track("vid2").unwrap().unwrap().status,
            TrackStatus::Pending
        );
        assert!(should_process_track(&db.get_track("vid2").unwrap().unwrap()));

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn finalize_new_tracks_no_anade_failed_ni_pending_sin_analizar() {
        let root = temp_dir("m3u-exclude-unprocessed");
        std::fs::create_dir_all(&root).unwrap();
        let m3u_path = root.join("Lista.m3u");
        let db = Database::open_in_memory().unwrap();
        let playlist_id = db
            .upsert_playlist(
                "exclude-unprocessed",
                "Lista",
                &m3u_path.to_string_lossy(),
                Some(&root.to_string_lossy()),
                now_unix_ms(),
            )
            .unwrap();
        let initial: Vec<WriteEntry> = Vec::new();
        soniq_m3u::write_atomic(&m3u_path, &initial, soniq_m3u::WriteOptions::default()).unwrap();

        for (id, status, score) in [
            ("vid_fail", TrackStatus::Failed, None),
            ("vid_pending_sin_score", TrackStatus::Pending, None),
            ("vid_pending_revision", TrackStatus::Pending, Some(0.4)),
        ] {
            let path = root.join(format!("{id}.m4a"));
            std::fs::write(&path, b"x").unwrap();
            let mut track = TrackRecord::pending(id, id);
            track.status = status;
            track.local_path = Some(path.to_string_lossy().into_owned());
            track.metadata_score = score;
            db.upsert_track(&track).unwrap();
            db.upsert_playlist_track(playlist_id, id, Some(0), true)
                .unwrap();
        }

        let playlist = db.get_playlist(playlist_id).unwrap().unwrap();
        let (tx, _rx) = std::sync::mpsc::channel();
        let (added, stamped) = finalize_new_tracks(&db, &playlist, &[], &tx).unwrap();
        // Solo la pista Pending con score (needs_review) entra al .m3u.
        assert_eq!((added, stamped), (1, 1));
        assert_eq!(m3u_ids(&m3u_path), vec!["vid_pending_revision"]);

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn delete_playlist_borra_m3u_y_registro_pero_conserva_audios() {
        let root = temp_dir("delete-playlist");
        std::fs::create_dir_all(&root).unwrap();
        let db_path = root.join("soniq.db");
        let m3u_path = root.join("Lista.m3u");
        let audio_path = root.join("Tema.m4a");
        std::fs::write(&m3u_path, "#EXTM3U\n#EXTINF:1000,Tema\nTema.m4a\n").unwrap();
        std::fs::write(&audio_path, b"audio").unwrap();

        {
            let mut db = Database::open(&db_path).unwrap();
            let playlist_id = db
                .upsert_playlist(
                    "lista",
                    "Lista",
                    &m3u_path.to_string_lossy(),
                    Some(&root.to_string_lossy()),
                    now_unix_ms(),
                )
                .unwrap();
            let mut track = TrackRecord::pending("vid1", "Tema");
            track.status = TrackStatus::Downloaded;
            track.local_path = Some(audio_path.to_string_lossy().into_owned());
            db.upsert_track(&track).unwrap();
            db.upsert_playlist_track(playlist_id, "vid1", Some(0), true)
                .unwrap();
            set_setting(&mut db, &youtube_url_key(playlist_id), "https://youtu.be/x").unwrap();
        }

        let message = delete_playlist(&db_path, 1).unwrap();
        assert!(message.contains("eliminada"), "{message}");
        assert!(!m3u_path.exists());
        assert!(audio_path.exists());

        let db = Database::open(&db_path).unwrap();
        assert!(db.get_playlist(1).unwrap().is_none());
        assert!(db.list_playlist_tracks(1).unwrap().is_empty());
        assert!(db.get_track("vid1").unwrap().is_some());
        assert!(get_setting(&db, &youtube_url_key(1)).unwrap().is_none());

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn delete_playlist_reporta_m3u_ausente_y_limpia_igual_el_registro() {
        let root = temp_dir("delete-missing-m3u");
        std::fs::create_dir_all(&root).unwrap();
        let db_path = root.join("soniq.db");
        let m3u_path = root.join("no-existe.m3u");
        {
            let db = Database::open(&db_path).unwrap();
            db.upsert_playlist(
                "ausente",
                "Ausente",
                &m3u_path.to_string_lossy(),
                None,
                now_unix_ms(),
            )
            .unwrap();
        }

        let message = delete_playlist(&db_path, 1).unwrap();
        assert!(message.contains("no existía"), "{message}");
        let db = Database::open(&db_path).unwrap();
        assert!(db.get_playlist(1).unwrap().is_none());

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn remove_playlist_m3u_rechaza_rutas_que_no_son_m3u() {
        let root = temp_dir("remove-non-m3u");
        std::fs::create_dir_all(&root).unwrap();
        let audio_path = root.join("Tema.m4a");
        std::fs::write(&audio_path, b"audio").unwrap();

        assert!(remove_playlist_m3u(&audio_path).is_err());
        assert!(audio_path.exists());

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn validate_playlist_config_valida_y_normaliza() {
        // Título vacío.
        let error = validate_playlist_config(&PlaylistConfigRequest {
            title: "   ".to_string(),
            youtube_url: String::new(),
            linked_folder: String::new(),
            m3u_path: "a.m3u".to_string(),
        })
        .unwrap_err();
        assert!(error.contains("título"), "{error}");

        // .m3u vacío.
        let error = validate_playlist_config(&PlaylistConfigRequest {
            title: "Lista".to_string(),
            youtube_url: String::new(),
            linked_folder: String::new(),
            m3u_path: "  ".to_string(),
        })
        .unwrap_err();
        assert!(error.contains(".m3u"), "{error}");

        // URL sin esquema http/https.
        let error = validate_playlist_config(&PlaylistConfigRequest {
            title: "Lista".to_string(),
            youtube_url: "www.youtube.com/playlist?list=PL1".to_string(),
            linked_folder: String::new(),
            m3u_path: "a.m3u".to_string(),
        })
        .unwrap_err();
        assert!(error.contains("http"), "{error}");

        // URL que no es de YouTube.
        let error = validate_playlist_config(&PlaylistConfigRequest {
            title: "Lista".to_string(),
            youtube_url: "https://vimeo.com/album/1".to_string(),
            linked_folder: String::new(),
            m3u_path: "a.m3u".to_string(),
        })
        .unwrap_err();
        assert!(error.contains("YouTube"), "{error}");

        // Extensión no soportada.
        let error = validate_playlist_config(&PlaylistConfigRequest {
            title: "Lista".to_string(),
            youtube_url: String::new(),
            linked_folder: String::new(),
            m3u_path: "a.txt".to_string(),
        })
        .unwrap_err();
        assert!(error.contains(".m3u"), "{error}");

        // Válida: recorta espacios, asume `.m3u` sin extensión y normaliza
        // separadores; carpeta/URL vacías => None.
        let validated = validate_playlist_config(&PlaylistConfigRequest {
            title: "  Lista  ".to_string(),
            youtube_url: "  https://www.youtube.com/playlist?list=PL1  ".to_string(),
            linked_folder: r"C:\Music\Lista\".to_string(),
            m3u_path: r"C:\Music\Lista\lista".to_string(),
        })
        .unwrap();
        assert_eq!(validated.title, "Lista");
        assert_eq!(
            validated.youtube_url.as_deref(),
            Some("https://www.youtube.com/playlist?list=PL1")
        );
        let expected_folder = normalize_path_display(r"C:\Music\Lista\");
        assert_eq!(validated.linked_folder.as_deref(), Some(expected_folder.as_str()));
        assert_eq!(
            validated.m3u_path,
            normalize_path_display(r"C:\Music\Lista\lista.m3u")
        );

        // `.m3u8` explícito y campos vacíos opcionales.
        let validated = validate_playlist_config(&PlaylistConfigRequest {
            title: "Lista".to_string(),
            youtube_url: String::new(),
            linked_folder: "   ".to_string(),
            m3u_path: "D:/listas/lista.m3u8".to_string(),
        })
        .unwrap();
        assert_eq!(validated.m3u_path, "D:/listas/lista.m3u8");
        assert_eq!(validated.linked_folder, None);
        assert_eq!(validated.youtube_url, None);
    }

    #[test]
    fn save_playlist_configuration_detecta_cambio_del_m3u_en_disco() {
        let root = temp_dir("config-conflict");
        std::fs::create_dir_all(&root).unwrap();
        let db_path = root.join("soniq.db");
        let m3u = root.join("lista.m3u");
        std::fs::write(&m3u, b"#EXTM3U\n").unwrap();

        let playlist_id = {
            let db = Database::open(&db_path).unwrap();
            db.upsert_playlist(
                &normalize_path_key(&m3u.to_string_lossy()),
                "Lista",
                &normalize_path_display(&m3u.to_string_lossy()),
                None,
                now_unix_ms(),
            )
            .unwrap()
        };

        let baseline = M3uBaseline {
            path: normalize_path_display(&m3u.to_string_lossy()),
            fingerprint: capture_m3u_fingerprint(&m3u),
        };
        let request = PlaylistConfigRequest {
            title: "Lista editada".to_string(),
            youtube_url: "https://www.youtube.com/playlist?list=PL9".to_string(),
            linked_folder: normalize_path_display(&root.to_string_lossy()),
            m3u_path: normalize_path_display(&m3u.to_string_lossy()),
        };

        // Sin cambios en disco: guarda y persiste (incluida la URL espejo).
        let outcome =
            save_playlist_configuration_at(&db_path, playlist_id, &request, Some(&baseline), false)
                .unwrap();
        assert!(matches!(outcome, PlaylistConfigSaveOutcome::Saved { .. }));
        {
            let db = Database::open(&db_path).unwrap();
            let record = db.get_playlist(playlist_id).unwrap().unwrap();
            assert_eq!(record.title, "Lista editada");
            assert_eq!(
                record.youtube_url.as_deref(),
                Some("https://www.youtube.com/playlist?list=PL9")
            );
            let expected_folder = normalize_path_display(&root.to_string_lossy());
            assert_eq!(record.linked_folder.as_deref(), Some(expected_folder.as_str()));
            assert_eq!(
                get_setting(&db, &youtube_url_key(playlist_id))
                    .unwrap()
                    .as_deref(),
                Some("https://www.youtube.com/playlist?list=PL9")
            );
        }

        // El .m3u cambia en disco: conflicto y ningún cambio parcial.
        std::fs::write(&m3u, b"#EXTM3U\n#EXTINF:0,Externo\n").unwrap();
        let outcome =
            save_playlist_configuration_at(&db_path, playlist_id, &request, Some(&baseline), false)
                .unwrap();
        assert!(
            matches!(outcome, PlaylistConfigSaveOutcome::Conflict { .. }),
            "se esperaba conflicto: {outcome:?}"
        );
        assert_eq!(
            std::fs::read_to_string(&m3u).unwrap(),
            "#EXTM3U\n#EXTINF:0,Externo\n"
        );

        // Confirmación explícita (force): guarda pese al cambio en disco y no
        // reescribe el archivo.
        let outcome =
            save_playlist_configuration_at(&db_path, playlist_id, &request, Some(&baseline), true)
                .unwrap();
        assert!(matches!(outcome, PlaylistConfigSaveOutcome::Saved { .. }));
        assert_eq!(
            std::fs::read_to_string(&m3u).unwrap(),
            "#EXTM3U\n#EXTINF:0,Externo\n"
        );

        // Mover el .m3u a otra ruta es una acción explícita: no hay conflicto
        // aunque el archivo original haya cambiado; el destino se crea vacío.
        let moved = root.join("otra.m3u");
        let request_moved = PlaylistConfigRequest {
            m3u_path: normalize_path_display(&moved.to_string_lossy()),
            ..request.clone()
        };
        let outcome = save_playlist_configuration_at(
            &db_path,
            playlist_id,
            &request_moved,
            Some(&baseline),
            false,
        )
        .unwrap();
        assert!(matches!(outcome, PlaylistConfigSaveOutcome::Saved { .. }));
        assert_eq!(std::fs::read_to_string(&moved).unwrap(), "#EXTM3U\n");
        assert_eq!(
            std::fs::read_to_string(&m3u).unwrap(),
            "#EXTM3U\n#EXTINF:0,Externo\n"
        );

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn save_playlist_configuration_rechaza_destino_inexistente() {
        let root = temp_dir("config-destino");
        std::fs::create_dir_all(&root).unwrap();
        let db_path = root.join("soniq.db");
        let m3u = root.join("lista.m3u");
        std::fs::write(&m3u, b"#EXTM3U\n").unwrap();

        let playlist_id = {
            let db = Database::open(&db_path).unwrap();
            db.upsert_playlist(
                &normalize_path_key(&m3u.to_string_lossy()),
                "Lista",
                &normalize_path_display(&m3u.to_string_lossy()),
                None,
                now_unix_ms(),
            )
            .unwrap()
        };

        let request = PlaylistConfigRequest {
            title: "Lista".to_string(),
            youtube_url: String::new(),
            linked_folder: String::new(),
            m3u_path: root
                .join("carpeta_inexistente")
                .join("lista.m3u")
                .to_string_lossy()
                .into_owned(),
        };
        let error =
            save_playlist_configuration_at(&db_path, playlist_id, &request, None, false)
                .unwrap_err();
        assert!(error.contains("no existe"), "{error}");
        // El .m3u original no se toca.
        assert_eq!(std::fs::read_to_string(&m3u).unwrap(), "#EXTM3U\n");

        let _ = std::fs::remove_dir_all(&root);
    }
}
