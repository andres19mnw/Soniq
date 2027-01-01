//! Servicios de descarga de la app (jobs, historial, carpetas y navegación).
//!
//! Sin GPUI: ejecuta `yt-dlp` en jobs de fondo mediante `DownloadJobManager`,
//! persiste el historial en SQLite y expone operaciones para la UI.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc::Sender;
use std::sync::Arc;

use soniq_core::now_unix_ms;
use soniq_downloader::{
    DownloadJobManager, DownloadJobOptions, DownloadJobOutcome, DownloadProgress, JobSpec,
    PlaylistEntry, SearchResult, TrackDownloadStatus, YtDlpOptions, YtDlpRunner, YtDlpVideoInfo,
};
use soniq_storage::{
    get_setting, normalize_path_display, Database, DownloadHistoryEntry, DownloadHistoryStatus,
    KEY_COOKIES_TXT, KEY_YT_DLP,
};

use crate::state::{resolve_yt_dlp, square_crop_downloaded_cover, BackgroundMessage, LogLevel};

/// Namespaces del historial de navegación (`app_history`).
pub const HISTORY_SEARCH: &str = "search";
pub const HISTORY_PLAYLIST_URL: &str = "playlist_url";
pub const HISTORY_FOLDER_DOWNLOADS: &str = "folder.downloads";
pub const HISTORY_FOLDER_PLAYLIST: &str = "folder.playlist";
pub const HISTORY_FOLDER_METADATA: &str = "folder.metadata";
pub const HISTORY_FOLDER_INSPECT: &str = "folder.inspect";

pub const HISTORY_LIMIT_SEARCH: usize = 10;
pub const HISTORY_LIMIT_PLAYLIST_URL: usize = 10;
pub const HISTORY_LIMIT_FOLDER: usize = 10;

/// Datos mínimos de una pista para descargar (individual o de playlist).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DownloadTrackInput {
    pub video_id: Option<String>,
    pub url: String,
    pub title: String,
    pub artist: Option<String>,
    pub thumbnail_url: Option<String>,
    pub duration_ms: Option<i64>,
}

impl DownloadTrackInput {
    pub fn from_search(result: &SearchResult) -> Self {
        Self {
            video_id: Some(result.video_id.clone()).filter(|id| !id.trim().is_empty()),
            url: result.url.clone(),
            title: result.title.clone(),
            artist: result.artist.clone(),
            thumbnail_url: result.thumbnail_url.clone(),
            duration_ms: result.duration_seconds.map(|seconds| seconds * 1000),
        }
    }

    pub fn from_playlist_entry(entry: &PlaylistEntry) -> Self {
        Self {
            video_id: Some(entry.video_id.clone()).filter(|id| !id.trim().is_empty()),
            url: entry.url.clone(),
            title: entry.title.clone(),
            artist: entry.artist.clone(),
            thumbnail_url: entry.thumbnail_url.clone(),
            duration_ms: entry.duration_seconds.map(|seconds| seconds * 1000),
        }
    }

    pub fn from_video_info(info: &YtDlpVideoInfo) -> Self {
        let url = info.resolved_url();
        let video_id = Some(info.id.clone()).filter(|id| !id.trim().is_empty());
        Self {
            video_id,
            url,
            title: info.title.clone(),
            artist: info.artist_name(),
            thumbnail_url: info.best_thumbnail(),
            duration_ms: info.duration_seconds().map(|seconds| seconds * 1000),
        }
    }
}

/// Solicitud de descarga individual.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SingleDownloadRequest {
    pub track: DownloadTrackInput,
    pub options: DownloadJobOptions,
}

/// Solicitud de descarga de playlist (solo las pistas seleccionadas, en orden).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlaylistDownloadRequest {
    pub playlist_title: String,
    /// Total de pistas de la playlist completa (para mostrar en la UI).
    pub total_tracks: usize,
    /// Entradas seleccionadas en el orden de la playlist.
    pub entries: Vec<DownloadTrackInput>,
    pub options: DownloadJobOptions,
}

/// Configuración resuelta de herramientas leída de `app_settings`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolConfig {
    pub yt_dlp: String,
    pub cookies: Option<PathBuf>,
}

/// Lee y resuelve las rutas de `yt-dlp` y cookies configuradas en SQLite.
pub fn load_tool_config(db_path: &Path) -> ToolConfig {
    let Ok(db) = Database::open(db_path) else {
        return ToolConfig {
            yt_dlp: resolve_yt_dlp(""),
            cookies: None,
        };
    };
    let configured_yt_dlp = get_setting(&db, KEY_YT_DLP)
        .ok()
        .flatten()
        .unwrap_or_default();
    let yt_dlp = resolve_yt_dlp(&configured_yt_dlp);
    let cookies = get_setting(&db, KEY_COOKIES_TXT)
        .ok()
        .flatten()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .filter(|path| path.is_file());
    ToolConfig { yt_dlp, cookies }
}

fn build_runner(
    options: &DownloadJobOptions,
    executable: &str,
    cookies: Option<&Path>,
) -> YtDlpRunner {
    YtDlpRunner::new(YtDlpOptions {
        executable: PathBuf::from(executable),
        output_dir: PathBuf::from(if options.output_dir.trim().is_empty() {
            "."
        } else {
            options.output_dir.trim()
        }),
        quality: options.quality.clone(),
        container: options.container.clone(),
        embed_metadata: options.embed_metadata,
        embed_thumbnail: options.embed_thumbnail,
        retries: options.retries,
        cookies: cookies.filter(|path| path.is_file()).map(Path::to_path_buf),
        overwrite: options.overwrite,
        skip_existing: options.skip_existing,
        ..YtDlpOptions::default()
    })
}

fn options_json(options: &DownloadJobOptions) -> String {
    serde_json::to_string(options).unwrap_or_else(|_| "{}".to_string())
}

fn history_entry(
    track: &DownloadTrackInput,
    options: &DownloadJobOptions,
    status: DownloadHistoryStatus,
    filepath: Option<String>,
    error: Option<String>,
) -> DownloadHistoryEntry {
    let now = now_unix_ms();
    DownloadHistoryEntry {
        id: 0,
        url: track.url.clone(),
        video_id: track.video_id.clone(),
        title: track.title.clone(),
        artist: track.artist.clone(),
        thumbnail_url: track.thumbnail_url.clone(),
        duration_ms: track.duration_ms,
        output_dir: options.output_dir.clone(),
        filepath,
        status,
        error,
        options_json: options_json(options),
        created_at: now,
        updated_at: now,
    }
}

fn record_history(db: Option<&Database>, entry: DownloadHistoryEntry) {
    if let Some(db) = db {
        let _ = db.add_download_history(&entry);
    }
}

/// Inicia una descarga individual como job de fondo.
///
/// Devuelve el id del job o un error de validación antes de arrancarlo.
pub fn start_single_download(
    db_path: PathBuf,
    request: SingleDownloadRequest,
    executable: String,
    cookies: Option<PathBuf>,
    manager: Arc<DownloadJobManager>,
    tx: Sender<BackgroundMessage>,
) -> Result<String, String> {
    if request.track.url.trim().is_empty() {
        return Err("La URL de descarga está vacía.".to_string());
    }
    let title = if request.track.title.trim().is_empty() {
        request
            .track
            .video_id
            .clone()
            .unwrap_or_else(|| "Video de YouTube".to_string())
    } else {
        request.track.title.clone()
    };
    let output_dir = if request.options.output_dir.trim().is_empty() {
        ".".to_string()
    } else {
        request.options.output_dir.trim().to_string()
    };
    let mut options = request.options.clone();
    options.output_dir = output_dir.clone();
    let track = DownloadTrackInput {
        title,
        ..request.track
    };
    let spec = JobSpec::single(track.title.clone(), output_dir);
    let options_for_task = options.clone();
    let title_for_task = track.title.clone();
    let options_json_text = options_json(&options);

    let job_id = manager.start_job(spec, move |ctx| {
        let db = Database::open(&db_path).ok();
        let runner = build_runner(&options_for_task, &executable, cookies.as_deref());
        let current_track = soniq_downloader::JobTrackInfo {
            video_id: track.video_id.clone(),
            title: track.title.clone(),
            artist: track.artist.clone(),
            thumbnail_url: track.thumbnail_url.clone(),
            duration_seconds: track.duration_ms.map(|ms| ms / 1000),
        };
        ctx.update(|snapshot| {
            snapshot.current_track = Some(current_track);
            snapshot.message = format!("Descargando {}…", title_for_task);
        });

        if ctx.wait_if_paused() {
            return Ok(DownloadJobOutcome {
                cancelled: true,
                output_dir: options_for_task.output_dir.clone(),
                ..Default::default()
            });
        }

        let mut progress_cb = |progress: DownloadProgress| {
            let percent = (progress.percent_or_zero() * 100.0).clamp(0.0, 100.0);
            let speed = progress.speed_bytes_per_second;
            let eta = progress.eta_seconds;
            ctx.update(|snapshot| {
                snapshot.progress = percent;
                snapshot.song_percent = Some(percent);
                snapshot.speed_bytes_per_second = speed;
                snapshot.eta_seconds = eta;
                snapshot.message = format!("Descargando {}…", title_for_task);
            });
        };
        let result = runner.download_url_controlled(
            &track.url,
            track.video_id.as_deref(),
            &track.title,
            Some(&mut progress_cb),
            Some(ctx.cancel_flag()),
            Some(ctx.pause_flag()),
        );

        let local_path = result.local_path.clone();
        match result.status {
            TrackDownloadStatus::Downloaded => {
                if let (Some(db), Some(path)) = (db.as_ref(), local_path.as_deref()) {
                    square_crop_downloaded_cover(db, Path::new(path), &tx);
                }
                let mut history = history_entry(
                    &track,
                    &options_for_task,
                    DownloadHistoryStatus::Completed,
                    local_path.clone(),
                    None,
                );
                history.options_json = options_json_text.clone();
                record_history(db.as_ref(), history);
                ctx.update(|snapshot| {
                    snapshot.progress = 100.0;
                    snapshot.song_percent = Some(100.0);
                    snapshot.successful = 1;
                    snapshot.completed_tracks = 1;
                    snapshot.filepath = local_path.clone();
                    snapshot.speed_bytes_per_second = None;
                    snapshot.eta_seconds = None;
                    snapshot.message = "Descarga completada".to_string();
                });
                Ok(DownloadJobOutcome {
                    successful: 1,
                    output_dir: options_for_task.output_dir.clone(),
                    filepath: local_path,
                    ..Default::default()
                })
            }
            TrackDownloadStatus::Skipped => {
                let mut history = history_entry(
                    &track,
                    &options_for_task,
                    DownloadHistoryStatus::Completed,
                    local_path.clone(),
                    None,
                );
                history.options_json = options_json_text.clone();
                record_history(db.as_ref(), history);
                ctx.update(|snapshot| {
                    snapshot.progress = 100.0;
                    snapshot.song_percent = Some(100.0);
                    snapshot.skipped = 1;
                    snapshot.completed_tracks = 1;
                    snapshot.filepath = local_path.clone();
                    snapshot.speed_bytes_per_second = None;
                    snapshot.eta_seconds = None;
                    snapshot.message = "Ya existía; descarga omitida".to_string();
                });
                Ok(DownloadJobOutcome {
                    skipped: 1,
                    output_dir: options_for_task.output_dir.clone(),
                    filepath: local_path,
                    ..Default::default()
                })
            }
            TrackDownloadStatus::Failed | TrackDownloadStatus::Pending => {
                if ctx.is_cancelled() {
                    let mut history = history_entry(
                        &track,
                        &options_for_task,
                        DownloadHistoryStatus::Cancelled,
                        None,
                        Some("descarga cancelada".to_string()),
                    );
                    history.options_json = options_json_text.clone();
                    record_history(db.as_ref(), history);
                    ctx.update(|snapshot| {
                        snapshot.song_percent = Some(0.0);
                        snapshot.speed_bytes_per_second = None;
                        snapshot.eta_seconds = None;
                    });
                    return Ok(DownloadJobOutcome {
                        cancelled: true,
                        output_dir: options_for_task.output_dir.clone(),
                        ..Default::default()
                    });
                }
                let error = result
                    .last_error
                    .clone()
                    .unwrap_or_else(|| "descarga fallida".to_string());
                let mut history = history_entry(
                    &track,
                    &options_for_task,
                    DownloadHistoryStatus::Failed,
                    None,
                    Some(error.clone()),
                );
                history.options_json = options_json_text.clone();
                record_history(db.as_ref(), history);
                ctx.update(|snapshot| {
                    snapshot.failed = 1;
                    snapshot.completed_tracks = 1;
                    snapshot.song_percent = Some(0.0);
                    snapshot.speed_bytes_per_second = None;
                    snapshot.eta_seconds = None;
                    snapshot.error = Some(error.clone());
                    snapshot.message = format!("Error: {error}");
                });
                Err(error)
            }
        }
    });
    Ok(job_id)
}

/// Inicia la descarga de las pistas seleccionadas de una playlist.
pub fn start_playlist_download(
    db_path: PathBuf,
    request: PlaylistDownloadRequest,
    executable: String,
    cookies: Option<PathBuf>,
    manager: Arc<DownloadJobManager>,
    tx: Sender<BackgroundMessage>,
) -> Result<String, String> {
    if request.entries.is_empty() {
        return Err("Selecciona al menos una pista para descargar.".to_string());
    }
    let output_dir = if request.options.output_dir.trim().is_empty() {
        ".".to_string()
    } else {
        request.options.output_dir.trim().to_string()
    };
    let mut options = request.options.clone();
    options.output_dir = output_dir.clone();
    let playlist_title = if request.playlist_title.trim().is_empty() {
        "Playlist".to_string()
    } else {
        request.playlist_title.clone()
    };
    let total_tracks = request.total_tracks.max(request.entries.len()).max(1);
    let selected_tracks = request.entries.len();
    let spec = JobSpec::playlist(
        playlist_title.clone(),
        total_tracks,
        selected_tracks,
        output_dir.clone(),
    );
    let entries = request.entries;
    let options_for_task = options.clone();
    let options_json_text = options_json(&options);

    let job_id = manager.start_job(spec, move |ctx| {
        let db = Database::open(&db_path).ok();
        let runner = build_runner(&options_for_task, &executable, cookies.as_deref());
        let mut successful = 0usize;
        let mut failed = 0usize;
        let mut skipped = 0usize;
        let mut cancelled = false;
        let total_selected = entries.len().max(1);

        for (index, entry) in entries.iter().enumerate() {
            if ctx.wait_if_paused() {
                cancelled = true;
                break;
            }
            let completed = successful + failed + skipped;
            let overall_before =
                (completed as f64 / total_selected as f64 * 100.0).clamp(0.0, 100.0);
            let info = soniq_downloader::JobTrackInfo {
                video_id: entry.video_id.clone(),
                title: entry.title.clone(),
                artist: entry.artist.clone(),
                thumbnail_url: entry.thumbnail_url.clone(),
                duration_seconds: entry.duration_ms.map(|ms| ms / 1000),
            };
            let entry_title = entry.title.clone();
            ctx.update(|snapshot| {
                snapshot.current_track = Some(info);
                snapshot.song_percent = Some(0.0);
                snapshot.speed_bytes_per_second = None;
                snapshot.eta_seconds = None;
                snapshot.progress = overall_before;
                snapshot.message = format!(
                    "Descargando {}/{}: {}",
                    index + 1,
                    total_selected,
                    entry_title
                );
            });

            let mut progress_cb = |progress: DownloadProgress| {
                let percent = (progress.percent_or_zero() * 100.0).clamp(0.0, 100.0);
                let speed = progress.speed_bytes_per_second;
                let eta = progress.eta_seconds;
                let overall = ((completed as f64 + percent / 100.0) / total_selected as f64
                    * 100.0)
                    .clamp(0.0, 100.0);
                ctx.update(|snapshot| {
                    snapshot.progress = overall;
                    snapshot.song_percent = Some(percent);
                    snapshot.speed_bytes_per_second = speed;
                    snapshot.eta_seconds = eta;
                    snapshot.message = format!(
                        "Descargando {}/{}: {}",
                        index + 1,
                        total_selected,
                        entry.title
                    );
                });
            };
            let result = runner.download_url_controlled(
                &entry.url,
                entry.video_id.as_deref(),
                &entry.title,
                Some(&mut progress_cb),
                Some(ctx.cancel_flag()),
                Some(ctx.pause_flag()),
            );

            if ctx.is_cancelled() || result.last_error.as_deref() == Some("descarga cancelada") {
                cancelled = true;
                break;
            }

            match result.status {
                TrackDownloadStatus::Downloaded => {
                    successful += 1;
                    if let (Some(db), Some(path)) = (db.as_ref(), result.local_path.as_deref()) {
                        square_crop_downloaded_cover(db, Path::new(path), &tx);
                    }
                    let mut history = history_entry(
                        entry,
                        &options_for_task,
                        DownloadHistoryStatus::Completed,
                        result.local_path.clone(),
                        None,
                    );
                    history.options_json = options_json_text.clone();
                    record_history(db.as_ref(), history);
                    let filepath = result.local_path.clone();
                    let completed_after = successful + failed + skipped;
                    let overall =
                        (completed_after as f64 / total_selected as f64 * 100.0).clamp(0.0, 100.0);
                    ctx.update(|snapshot| {
                        snapshot.successful = successful;
                        snapshot.completed_tracks = completed_after;
                        snapshot.progress = overall;
                        snapshot.song_percent = Some(100.0);
                        snapshot.speed_bytes_per_second = None;
                        snapshot.eta_seconds = None;
                        snapshot.filepath = filepath.clone();
                        snapshot.message = format!("Completada: {}", entry.title);
                    });
                }
                TrackDownloadStatus::Skipped => {
                    skipped += 1;
                    let completed_after = successful + failed + skipped;
                    let overall =
                        (completed_after as f64 / total_selected as f64 * 100.0).clamp(0.0, 100.0);
                    let filepath = result.local_path.clone();
                    ctx.update(|snapshot| {
                        snapshot.skipped = skipped;
                        snapshot.completed_tracks = completed_after;
                        snapshot.progress = overall;
                        snapshot.song_percent = Some(100.0);
                        snapshot.speed_bytes_per_second = None;
                        snapshot.eta_seconds = None;
                        snapshot.filepath = filepath.clone();
                        snapshot.message = format!("Ya existía: {}", entry.title);
                    });
                }
                TrackDownloadStatus::Failed | TrackDownloadStatus::Pending => {
                    failed += 1;
                    let error = result
                        .last_error
                        .clone()
                        .unwrap_or_else(|| "descarga fallida".to_string());
                    let mut history = history_entry(
                        entry,
                        &options_for_task,
                        DownloadHistoryStatus::Failed,
                        None,
                        Some(error.clone()),
                    );
                    history.options_json = options_json_text.clone();
                    record_history(db.as_ref(), history);
                    let completed_after = successful + failed + skipped;
                    let overall =
                        (completed_after as f64 / total_selected as f64 * 100.0).clamp(0.0, 100.0);
                    ctx.update(|snapshot| {
                        snapshot.failed = failed;
                        snapshot.completed_tracks = completed_after;
                        snapshot.progress = overall;
                        snapshot.song_percent = Some(0.0);
                        snapshot.speed_bytes_per_second = None;
                        snapshot.eta_seconds = None;
                        snapshot.message = format!("Falló {}: {}", entry.title, error);
                    });
                }
            }
        }

        Ok(DownloadJobOutcome {
            successful,
            failed,
            skipped,
            cancelled,
            output_dir: options_for_task.output_dir.clone(),
            filepath: None,
        })
    });
    Ok(job_id)
}

/// Carga el historial persistente de descargas.
pub fn load_history(db_path: &Path) -> Result<Vec<DownloadHistoryEntry>, String> {
    let db = Database::open(db_path)
        .map_err(|error| format!("no se pudo abrir la base de datos: {error}"))?;
    db.list_download_history()
        .map_err(|error| format!("no se pudo leer el historial: {error}"))
}

/// Elimina una entrada del historial de descargas.
pub fn delete_history(db_path: &Path, id: i64) -> Result<(), String> {
    let db = Database::open(db_path)
        .map_err(|error| format!("no se pudo abrir la base de datos: {error}"))?;
    db.delete_download_history(id)
        .map(|_| ())
        .map_err(|error| format!("no se pudo eliminar la entrada del historial: {error}"))
}

/// Limpia todo el historial de descargas.
pub fn clear_history(db_path: &Path) -> Result<usize, String> {
    let db = Database::open(db_path)
        .map_err(|error| format!("no se pudo abrir la base de datos: {error}"))?;
    db.clear_download_history()
        .map_err(|error| format!("no se pudo limpiar el historial: {error}"))
}

/// Reintenta una descarga fallida del historial usando su URL y opciones guardadas.
pub fn retry_failed_history(
    db_path: PathBuf,
    history_id: i64,
    executable: String,
    cookies: Option<PathBuf>,
    manager: Arc<DownloadJobManager>,
    tx: Sender<BackgroundMessage>,
) -> Result<String, String> {
    let db = Database::open(&db_path)
        .map_err(|error| format!("no se pudo abrir la base de datos: {error}"))?;
    let entry = db
        .get_download_history(history_id)
        .map_err(|error| format!("no se pudo leer el historial: {error}"))?
        .ok_or_else(|| format!("la entrada de historial #{history_id} no existe"))?;
    if entry.status != DownloadHistoryStatus::Failed {
        return Err("Solo se pueden reintentar descargas fallidas.".to_string());
    }
    let mut options: DownloadJobOptions =
        serde_json::from_str(&entry.options_json).unwrap_or_default();
    if options.output_dir.trim().is_empty() {
        options.output_dir = if entry.output_dir.trim().is_empty() {
            ".".to_string()
        } else {
            entry.output_dir.clone()
        };
    }
    let url = if entry.url.trim().is_empty() {
        entry
            .video_id
            .as_deref()
            .map(|video_id| format!("https://www.youtube.com/watch?v={video_id}"))
            .unwrap_or_default()
    } else {
        entry.url.clone()
    };
    let request = SingleDownloadRequest {
        track: DownloadTrackInput {
            video_id: entry.video_id.clone(),
            url,
            title: entry.title.clone(),
            artist: entry.artist.clone(),
            thumbnail_url: entry.thumbnail_url.clone(),
            duration_ms: entry.duration_ms,
        },
        options,
    };
    let job_id = start_single_download(db_path.clone(), request, executable, cookies, manager, tx)?;
    let _ = db.delete_download_history(history_id);
    Ok(job_id)
}

/// Registra un valor reciente en un namespace del historial de navegación.
pub fn add_recent(
    db_path: &Path,
    namespace: &str,
    value: &str,
    limit: usize,
) -> Result<(), String> {
    let db = Database::open(db_path)
        .map_err(|error| format!("no se pudo abrir la base de datos: {error}"))?;
    db.record_app_history(namespace, value, now_unix_ms(), limit)
        .map_err(|error| format!("no se pudo guardar el historial: {error}"))
}

/// Lista los valores recientes de un namespace del historial de navegación.
pub fn list_recent(db_path: &Path, namespace: &str) -> Result<Vec<String>, String> {
    let db = Database::open(db_path)
        .map_err(|error| format!("no se pudo abrir la base de datos: {error}"))?;
    db.list_app_history(namespace)
        .map(|entries| entries.into_iter().map(|entry| entry.value).collect())
        .map_err(|error| format!("no se pudo leer el historial: {error}"))
}

/// Elimina un valor concreto de un namespace del historial de navegación.
pub fn remove_recent(db_path: &Path, namespace: &str, value: &str) -> Result<(), String> {
    let db = Database::open(db_path)
        .map_err(|error| format!("no se pudo abrir la base de datos: {error}"))?;
    db.remove_app_history(namespace, value)
        .map(|_| ())
        .map_err(|error| format!("no se pudo actualizar el historial: {error}"))
}

/// Limpia un namespace completo del historial de navegación.
pub fn clear_recent(db_path: &Path, namespace: &str) -> Result<(), String> {
    let db = Database::open(db_path)
        .map_err(|error| format!("no se pudo abrir la base de datos: {error}"))?;
    db.clear_app_history(namespace)
        .map(|_| ())
        .map_err(|error| format!("no se pudo limpiar el historial: {error}"))
}

/// Pausa un job de descarga en ejecución.
pub fn pause_download(manager: &DownloadJobManager, job_id: &str) -> bool {
    manager.pause(job_id)
}

/// Reanuda un job de descarga pausado.
pub fn resume_download(manager: &DownloadJobManager, job_id: &str) -> bool {
    manager.resume(job_id)
}

/// Solicita cancelar un job de descarga.
pub fn cancel_download(manager: &DownloadJobManager, job_id: &str) -> bool {
    manager.cancel(job_id)
}

/// Abre una carpeta (o la carpeta padre de un archivo) en el explorador del sistema.
pub fn open_folder(path: &str) -> Result<(), String> {
    let path = Path::new(path.trim());
    if path.as_os_str().is_empty() || !path.exists() {
        return Err(format!("La ruta no existe: {}", path.display()));
    }
    let folder = if path.is_dir() {
        path
    } else {
        path.parent()
            .ok_or_else(|| format!("No se pudo obtener la carpeta de {}", path.display()))?
    };
    open_folder_path(folder)
}

fn open_folder_path(folder: &Path) -> Result<(), String> {
    #[cfg(windows)]
    {
        Command::new("explorer.exe")
            .arg(folder)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|error| format!("no se pudo abrir el explorador: {error}"))?;
        Ok(())
    }
    #[cfg(target_os = "macos")]
    {
        Command::new("open")
            .arg(folder)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|error| format!("no se pudo abrir Finder: {error}"))?;
        Ok(())
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        Command::new("xdg-open")
            .arg(folder)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|error| format!("no se pudo abrir el explorador: {error}"))?;
        Ok(())
    }
}

/// Entrada de carpeta para el navegador nativo.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FolderItem {
    pub name: String,
    pub path: String,
}

/// Resultado de navegar una carpeta.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FolderBrowse {
    pub path: String,
    pub parent: Option<String>,
    pub folders: Vec<FolderItem>,
}

/// Lista unidades (ruta vacía) o subcarpetas de un directorio, sin HTTP.
pub fn browse_folders(path: &str) -> Result<FolderBrowse, String> {
    let trimmed = path.trim();
    if trimmed.is_empty() {
        #[cfg(windows)]
        {
            let mut folders = Vec::new();
            for letter in b'A'..=b'Z' {
                let drive = format!("{}:\\", letter as char);
                if Path::new(&drive).exists() {
                    folders.push(FolderItem {
                        name: drive.clone(),
                        path: drive,
                    });
                }
            }
            return Ok(FolderBrowse {
                path: String::new(),
                parent: None,
                folders,
            });
        }
        #[cfg(not(windows))]
        {
            return Ok(FolderBrowse {
                path: "/".to_string(),
                parent: None,
                folders: Vec::new(),
            });
        }
    }

    let target = Path::new(trimmed);
    if !target.is_dir() {
        return Err(format!("No es una carpeta válida: {}", target.display()));
    }
    let path_display = display_path(target);
    let parent = target
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty() && *parent != target)
        .map(display_path);

    let entries = fs::read_dir(target)
        .map_err(|error| format!("no se pudo leer la carpeta {}: {error}", target.display()))?;
    let mut folders = Vec::new();
    for entry in entries.flatten() {
        let entry_path = entry.path();
        if !entry_path.is_dir() {
            continue;
        }
        let Some(name) = entry_path.file_name().and_then(|name| name.to_str()) else {
            continue;
        };
        if name.starts_with('.') {
            continue;
        }
        folders.push(FolderItem {
            name: name.to_string(),
            path: display_path(&entry_path),
        });
    }
    folders.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
    Ok(FolderBrowse {
        path: path_display,
        parent,
        folders,
    })
}

/// Normaliza una ruta para mostrarla en la UI.
fn display_path(path: &Path) -> String {
    normalize_path_display(&path.to_string_lossy())
}

/// Nombre de archivo seguro para logs/UI a partir de una ruta.
pub fn display_file_name(path: &str) -> String {
    Path::new(path)
        .file_name()
        .and_then(|name| name.to_str())
        .map(str::to_string)
        .unwrap_or_else(|| path.to_string())
}

/// Log de advertencia opcional usado por servicios al fallar el historial.
#[allow(dead_code)]
pub(crate) fn log_warning(tx: &Sender<BackgroundMessage>, message: impl Into<String>) {
    let _ = tx.send(BackgroundMessage::Log(LogLevel::Warning, message.into()));
}

#[cfg(test)]
mod tests {
    use super::*;
    use soniq_downloader::DownloadJobSnapshot;
    use std::sync::mpsc;
    use std::time::{Duration, Instant};

    fn temp_dir(tag: &str) -> PathBuf {
        let root = std::env::temp_dir().join(format!(
            "soniq-app-dl-{tag}-{}-{}",
            std::process::id(),
            now_unix_ms()
        ));
        fs::create_dir_all(&root).unwrap();
        root
    }

    fn wait_job(manager: &DownloadJobManager, id: &str) -> DownloadJobSnapshot {
        let started = Instant::now();
        loop {
            let snapshot = manager.get_job(id).unwrap();
            if snapshot.state.is_terminal() {
                return snapshot;
            }
            assert!(started.elapsed() < Duration::from_secs(3));
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn skip_existing_single_records_history() {
        let root = temp_dir("single");
        let db_path = root.join("soniq.db");
        let audio = root.join("Song [vid1].m4a");
        fs::write(&audio, b"audio").unwrap();
        let manager = Arc::new(DownloadJobManager::new(|_| {}));
        let (tx, _rx) = mpsc::channel();
        let request = SingleDownloadRequest {
            track: DownloadTrackInput {
                video_id: Some("vid1".into()),
                url: "https://www.youtube.com/watch?v=vid1".into(),
                title: "Song".into(),
                artist: Some("Artist".into()),
                thumbnail_url: None,
                duration_ms: Some(123_000),
            },
            options: DownloadJobOptions {
                output_dir: root.to_string_lossy().into_owned(),
                skip_existing: true,
                retries: 0,
                ..Default::default()
            },
        };
        let job_id = start_single_download(
            db_path.clone(),
            request,
            "yt-dlp-que-no-existe-xyz".into(),
            None,
            manager.clone(),
            tx,
        )
        .unwrap();
        let snapshot = wait_job(&manager, &job_id);
        assert_eq!(snapshot.state, soniq_downloader::JobState::Completed);
        assert_eq!(snapshot.skipped, 1);
        assert_eq!(
            snapshot.filepath.as_deref(),
            Some(audio.to_string_lossy().as_ref())
        );

        let history = load_history(&db_path).unwrap();
        assert_eq!(history.len(), 1);
        assert_eq!(history[0].status, DownloadHistoryStatus::Completed);
        assert_eq!(history[0].title, "Song");
        assert_eq!(history[0].video_id.as_deref(), Some("vid1"));
        assert_eq!(
            history[0].filepath.as_deref(),
            Some(audio.to_string_lossy().as_ref())
        );
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn failed_single_records_failed_history_and_retry_reuses_options() {
        let root = temp_dir("failed");
        let db_path = root.join("soniq.db");
        let manager = Arc::new(DownloadJobManager::new(|_| {}));
        let (tx, _rx) = mpsc::channel();
        let request = SingleDownloadRequest {
            track: DownloadTrackInput {
                video_id: Some("vid2".into()),
                url: "https://www.youtube.com/watch?v=vid2".into(),
                title: "Falla".into(),
                artist: None,
                thumbnail_url: None,
                duration_ms: None,
            },
            options: DownloadJobOptions {
                output_dir: root.to_string_lossy().into_owned(),
                retries: 0,
                ..Default::default()
            },
        };
        let job_id = start_single_download(
            db_path.clone(),
            request,
            "yt-dlp-que-no-existe-xyz".into(),
            None,
            manager.clone(),
            tx.clone(),
        )
        .unwrap();
        let snapshot = wait_job(&manager, &job_id);
        assert_eq!(snapshot.state, soniq_downloader::JobState::Failed);
        let history = load_history(&db_path).unwrap();
        assert_eq!(history.len(), 1);
        assert_eq!(history[0].status, DownloadHistoryStatus::Failed);
        assert!(history[0].error.is_some());
        let failed_id = history[0].id;
        let saved_options: DownloadJobOptions =
            serde_json::from_str(&history[0].options_json).unwrap();
        assert_eq!(saved_options.output_dir, root.to_string_lossy());

        // Reintentar reemplaza la entrada fallida por un nuevo job.
        let retry_id = retry_failed_history(
            db_path.clone(),
            failed_id,
            "yt-dlp-que-no-existe-xyz".into(),
            None,
            manager.clone(),
            tx,
        )
        .unwrap();
        let retry_snapshot = wait_job(&manager, &retry_id);
        assert_eq!(retry_snapshot.state, soniq_downloader::JobState::Failed);
        let history = load_history(&db_path).unwrap();
        assert_eq!(history.len(), 1);
        assert_ne!(history[0].id, failed_id);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn playlist_empty_selection_is_rejected_and_history_crud_works() {
        let root = temp_dir("playlist");
        let db_path = root.join("soniq.db");
        let manager = Arc::new(DownloadJobManager::new(|_| {}));
        let (tx, _rx) = mpsc::channel();
        let err = start_playlist_download(
            db_path.clone(),
            PlaylistDownloadRequest {
                playlist_title: "Lista".into(),
                total_tracks: 0,
                entries: Vec::new(),
                options: DownloadJobOptions::default(),
            },
            "yt-dlp".into(),
            None,
            manager,
            tx,
        )
        .unwrap_err();
        assert!(err.contains("al menos una pista"));

        let db = Database::open(&db_path).unwrap();
        let mut entry = DownloadHistoryEntry::new("A");
        entry.url = "https://example.test/a".into();
        entry.status = DownloadHistoryStatus::Failed;
        let id = db.add_download_history(&entry).unwrap();
        assert_eq!(load_history(&db_path).unwrap().len(), 1);
        delete_history(&db_path, id).unwrap();
        assert!(load_history(&db_path).unwrap().is_empty());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn recent_history_helpers_roundtrip() {
        let root = temp_dir("recent");
        let db_path = root.join("soniq.db");
        add_recent(&db_path, HISTORY_SEARCH, "lofi", 10).unwrap();
        add_recent(&db_path, HISTORY_SEARCH, "rock", 10).unwrap();
        add_recent(&db_path, HISTORY_FOLDER_METADATA, "C:\\Music", 10).unwrap();
        assert_eq!(
            list_recent(&db_path, HISTORY_SEARCH).unwrap(),
            vec!["rock".to_string(), "lofi".to_string()]
        );
        remove_recent(&db_path, HISTORY_SEARCH, "rock").unwrap();
        assert_eq!(list_recent(&db_path, HISTORY_SEARCH).unwrap(), vec!["lofi"]);
        clear_recent(&db_path, HISTORY_SEARCH).unwrap();
        assert!(list_recent(&db_path, HISTORY_SEARCH).unwrap().is_empty());
        assert_eq!(
            list_recent(&db_path, HISTORY_FOLDER_METADATA).unwrap(),
            vec!["C:\\Music"]
        );
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn browse_folders_lists_subdirectories_and_parent() {
        let root = temp_dir("browse");
        let child = root.join("Alpha");
        fs::create_dir_all(&child).unwrap();
        fs::create_dir_all(root.join("beta")).unwrap();
        fs::write(root.join("song.m4a"), b"x").unwrap();
        let browse = browse_folders(root.to_str().unwrap()).unwrap();
        assert_eq!(
            browse
                .folders
                .iter()
                .map(|item| item.name.as_str())
                .collect::<Vec<_>>(),
            vec!["Alpha", "beta"]
        );
        assert!(browse.parent.is_some());
        let child_browse = browse_folders(child.to_str().unwrap()).unwrap();
        assert_eq!(child_browse.parent, Some(display_path(&root)));
        assert!(browse_folders(&root.join("missing").to_string_lossy()).is_err());
        assert!(open_folder(&root.join("missing").to_string_lossy()).is_err());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn track_input_conversions_preserve_metadata() {
        let search = SearchResult {
            video_id: "v1".into(),
            title: "Title".into(),
            artist: Some("Artist".into()),
            album: None,
            url: "https://www.youtube.com/watch?v=v1".into(),
            thumbnail_url: Some("https://img/thumb.jpg".into()),
            duration_seconds: Some(180),
            uploader: None,
            channel: None,
            search_position: Some(1),
            source: "youtube".into(),
        };
        let input = DownloadTrackInput::from_search(&search);
        assert_eq!(input.video_id.as_deref(), Some("v1"));
        assert_eq!(input.duration_ms, Some(180_000));
        assert_eq!(
            input.thumbnail_url.as_deref(),
            Some("https://img/thumb.jpg")
        );

        let entry = PlaylistEntry {
            title: "Entry".into(),
            artist: Some("A".into()),
            duration_seconds: Some(60),
            video_id: "v2".into(),
            url: "https://www.youtube.com/watch?v=v2".into(),
            thumbnail_url: None,
            uploader: None,
            position: 1,
            provider: "youtube".into(),
        };
        let from_entry = DownloadTrackInput::from_playlist_entry(&entry);
        assert_eq!(from_entry.video_id.as_deref(), Some("v2"));
        assert_eq!(from_entry.duration_ms, Some(60_000));
        assert_eq!(display_file_name("C:\\Music\\Song.m4a"), "Song.m4a");
    }
}
