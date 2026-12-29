//! Runner de `yt-dlp` para Soniq.
//!
//! Invoca `yt-dlp` como proceso externo silencioso (`CREATE_NO_WINDOW`),
//! con búsqueda, extracción de info/playlist, descarga con opciones,
//! progreso en streaming, timeout, cancelación limpia y clasificación de
//! errores.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, SystemTime};

use serde::de::DeserializeOwned;
use serde::Deserialize;

use crate::error::{DownloadError, DownloadResult, ErrorClass, TrackDownloadStatus};
use crate::process::{run_silent, run_streaming_silent_controlled, ProcessOutput};
use crate::progress::{parse_yt_dlp_progress, DownloadProgress};

/// Configuración de descarga de `yt-dlp`.
#[derive(Debug, Clone)]
pub struct YtDlpOptions {
    /// Ruta al ejecutable de `yt-dlp` (configurable, sin hardcodear).
    pub executable: PathBuf,
    /// Directorio de salida.
    pub output_dir: PathBuf,
    /// Calidad: `best`, `high`, `medium`, `low`.
    pub quality: String,
    /// Contenedor: `auto`, `m4a`, `opus`, `original`.
    pub container: String,
    /// Insertar metadatos.
    pub embed_metadata: bool,
    /// Insertar portada.
    pub embed_thumbnail: bool,
    /// Plantilla de nombre de archivo.
    pub filename_template: String,
    /// Timeout de descarga en segundos.
    pub timeout_secs: u64,
    /// Número de reintentos.
    pub retries: u32,
    /// Archivo `cookies.txt` opcional para videos que requieren sesión.
    pub cookies: Option<PathBuf>,
    /// Sobrescribir archivos existentes (`--force-overwrites`).
    pub overwrite: bool,
    /// Omitir la descarga si ya existe un archivo de esa pista.
    pub skip_existing: bool,
}

impl Default for YtDlpOptions {
    fn default() -> Self {
        Self {
            executable: PathBuf::from("yt-dlp"),
            output_dir: PathBuf::from("."),
            quality: "best".to_string(),
            container: "auto".to_string(),
            embed_metadata: true,
            embed_thumbnail: true,
            filename_template: "{title} [{video_id}]".to_string(),
            timeout_secs: 300,
            retries: 2,
            cookies: None,
            overwrite: false,
            skip_existing: false,
        }
    }
}

/// Filtro de búsqueda compatible con YouTube Downloader.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SearchFilter {
    Songs,
    Videos,
    All,
}

impl SearchFilter {
    /// Acepta los mismos valores que la API heredada (`songs` por defecto).
    pub fn parse(value: &str) -> Self {
        match value.trim().to_ascii_lowercase().as_str() {
            "videos" => Self::Videos,
            "all" => Self::All,
            _ => Self::Songs,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Songs => "songs",
            Self::Videos => "videos",
            Self::All => "all",
        }
    }
}

impl Default for SearchFilter {
    fn default() -> Self {
        Self::Songs
    }
}

/// Miniatura reportada por yt-dlp.
#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
pub struct YtDlpThumbnail {
    #[serde(default)]
    pub url: Option<String>,
    #[serde(default)]
    pub width: Option<i64>,
    #[serde(default)]
    pub height: Option<i64>,
}

/// Resultado normalizado de búsqueda de YouTube.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchResult {
    pub video_id: String,
    pub title: String,
    pub artist: Option<String>,
    pub album: Option<String>,
    pub url: String,
    pub thumbnail_url: Option<String>,
    pub duration_seconds: Option<i64>,
    pub uploader: Option<String>,
    pub channel: Option<String>,
    pub search_position: Option<usize>,
    pub source: String,
}

/// Entrada normalizada de una playlist.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlaylistEntry {
    pub title: String,
    pub artist: Option<String>,
    pub duration_seconds: Option<i64>,
    pub video_id: String,
    pub url: String,
    pub thumbnail_url: Option<String>,
    pub uploader: Option<String>,
    pub position: usize,
    pub provider: String,
}

/// Playlist inspeccionada sin descargar.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlaylistInfo {
    pub title: String,
    pub description: Option<String>,
    pub uploader: Option<String>,
    pub thumbnail_url: Option<String>,
    pub playlist_id: Option<String>,
    pub total_tracks: usize,
    pub total_duration_seconds: i64,
    pub entries: Vec<PlaylistEntry>,
}

/// Deserializa un string tolerando `null` como cadena vacía.
fn deserialize_null_string<'de, D>(deserializer: D) -> Result<String, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Ok(Option::<String>::deserialize(deserializer)?.unwrap_or_default())
}

/// Deserializa una lista tolerando `null` como lista vacía.
fn deserialize_null_vec<'de, D, T>(deserializer: D) -> Result<Vec<T>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    Ok(Option::<Vec<T>>::deserialize(deserializer)?.unwrap_or_default())
}

/// Resultado de búsqueda/extracción de información de `yt-dlp`.
#[derive(Debug, Clone, Deserialize)]
pub struct YtDlpVideoInfo {
    #[serde(default, deserialize_with = "deserialize_null_string")]
    pub id: String,
    #[serde(default, deserialize_with = "deserialize_null_string")]
    pub title: String,
    #[serde(default)]
    pub duration: Option<f64>,
    #[serde(default)]
    pub uploader: Option<String>,
    #[serde(default)]
    pub channel: Option<String>,
    #[serde(default)]
    pub artist: Option<String>,
    #[serde(default)]
    pub album: Option<String>,
    #[serde(default)]
    pub thumbnail: Option<String>,
    #[serde(default, deserialize_with = "deserialize_null_vec")]
    pub thumbnails: Vec<YtDlpThumbnail>,
    #[serde(default)]
    pub webpage_url: Option<String>,
    #[serde(default)]
    pub url: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub playlist_id: Option<String>,
    #[serde(default)]
    pub playlist_title: Option<String>,
    #[serde(default)]
    pub playlist_index: Option<i64>,
}

impl YtDlpVideoInfo {
    /// Artista efectivo: `artist`, si falta `uploader` o `channel`.
    pub fn artist_name(&self) -> Option<String> {
        for candidate in [&self.artist, &self.uploader, &self.channel] {
            if let Some(value) = candidate {
                let trimmed = value.trim();
                if !trimmed.is_empty() {
                    return Some(trimmed.to_string());
                }
            }
        }
        None
    }

    /// Mejor miniatura disponible (mayor resolución, con fallback a `thumbnail`).
    pub fn best_thumbnail(&self) -> Option<String> {
        let best = self
            .thumbnails
            .iter()
            .filter_map(|thumb| {
                let url = thumb.url.as_deref()?.trim();
                if url.is_empty() {
                    return None;
                }
                let area = thumb.width.unwrap_or(0).max(0) * thumb.height.unwrap_or(0).max(0);
                Some((area, url.to_string()))
            })
            .max_by_key(|(area, _)| *area)
            .map(|(_, url)| url);
        best.or_else(|| {
            self.thumbnail
                .as_deref()
                .map(str::trim)
                .filter(|url| !url.is_empty())
                .map(str::to_string)
        })
    }

    /// URL reproducible del video.
    pub fn resolved_url(&self) -> String {
        for candidate in [&self.webpage_url, &self.url] {
            if let Some(value) = candidate {
                let trimmed = value.trim();
                if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
                    return trimmed.to_string();
                }
            }
        }
        let id = self.id.trim();
        if id.starts_with("http://") || id.starts_with("https://") {
            id.to_string()
        } else if id.is_empty() {
            String::new()
        } else {
            format!("https://www.youtube.com/watch?v={id}")
        }
    }

    /// Duración en segundos (truncada, como `int()` en el oráculo Python).
    pub fn duration_seconds(&self) -> Option<i64> {
        self.duration
            .filter(|value| value.is_finite() && *value >= 0.0)
            .map(|value| value as i64)
    }

    fn album_name(&self) -> Option<String> {
        for candidate in [&self.album, &self.playlist_title] {
            if let Some(value) = candidate {
                let trimmed = value.trim();
                if !trimmed.is_empty() {
                    return Some(trimmed.to_string());
                }
            }
        }
        None
    }

    fn to_search_result(&self, position: usize) -> Option<SearchResult> {
        let video_id = self.id.trim();
        if video_id.is_empty() {
            return None;
        }
        Some(SearchResult {
            video_id: video_id.to_string(),
            title: self.title.trim().to_string(),
            artist: self.artist_name(),
            album: self.album_name(),
            url: self.resolved_url(),
            thumbnail_url: self.best_thumbnail(),
            duration_seconds: self.duration_seconds(),
            uploader: self
                .uploader
                .as_deref()
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .map(str::to_string),
            channel: self
                .channel
                .as_deref()
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .map(str::to_string),
            search_position: Some(position),
            source: "youtube".to_string(),
        })
    }

    fn to_playlist_entry(&self, position: usize, fallback_id: &str) -> Option<PlaylistEntry> {
        let video_id = if self.id.trim().is_empty() {
            fallback_id.trim()
        } else {
            self.id.trim()
        };
        if video_id.is_empty() {
            return None;
        }
        Some(PlaylistEntry {
            title: if self.title.trim().is_empty() {
                video_id.to_string()
            } else {
                self.title.trim().to_string()
            },
            artist: self.artist_name(),
            duration_seconds: self.duration_seconds(),
            video_id: video_id.to_string(),
            url: self.resolved_url(),
            thumbnail_url: self.best_thumbnail(),
            uploader: self
                .uploader
                .as_deref()
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .map(str::to_string),
            position,
            provider: "youtube".to_string(),
        })
    }
}

/// Documento JSON plano (`--dump-single-json --flat-playlist`).
#[derive(Debug, Deserialize)]
struct RawPlaylist {
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    uploader: Option<String>,
    #[serde(default)]
    channel: Option<String>,
    #[serde(default)]
    thumbnail: Option<String>,
    #[serde(default)]
    thumbnails: Vec<YtDlpThumbnail>,
    #[serde(rename = "_type", default)]
    kind: Option<String>,
    #[serde(default, deserialize_with = "deserialize_null_vec")]
    entries: Vec<YtDlpVideoInfo>,
}

/// Runner de `yt-dlp`.
pub struct YtDlpRunner {
    options: YtDlpOptions,
}

impl YtDlpRunner {
    /// Crea un runner con las opciones dadas.
    pub fn new(options: YtDlpOptions) -> Self {
        Self { options }
    }

    /// Opciones configuradas (útil para tests y para el llamador).
    pub fn options(&self) -> &YtDlpOptions {
        &self.options
    }

    /// Busca en YouTube sin descargar nada.
    pub fn search(
        &self,
        query: &str,
        limit: usize,
        filter: SearchFilter,
    ) -> Result<Vec<SearchResult>, DownloadError> {
        let query = query.trim();
        if query.is_empty() {
            return Ok(Vec::new());
        }
        let limit = limit.max(1);
        let target = format!("ytsearch{limit}:{query}");
        let mut args = vec![
            "--flat-playlist".to_string(),
            "--dump-single-json".to_string(),
            "--no-warnings".to_string(),
        ];
        self.push_cookies(&mut args);
        args.push(target);
        let output = self.run_capture(&args, Duration::from_secs(60))?;
        if !output.success {
            return Err(DownloadError::Process {
                tool: "yt-dlp".to_string(),
                message: format!("falló la búsqueda: {}", summarize_stderr(&output.stderr)),
            });
        }
        let mut results = parse_search_results_json(&output.stdout)?;
        // `songs`/`videos`/`all` se aceptan por contrato; yt-dlp `ytsearch`
        // entrega resultados de YouTube y el UI/consumidor puede filtrar.
        let _ = filter;
        results.truncate(limit);
        Ok(results)
    }

    /// Obtiene información de un video sin descargarlo.
    pub fn get_video_info(&self, url: &str) -> Result<YtDlpVideoInfo, DownloadError> {
        let mut args = vec![
            "--dump-json".to_string(),
            "--no-playlist".to_string(),
            "--no-warnings".to_string(),
        ];
        self.push_cookies(&mut args);
        args.push(url.to_string());
        let output = self.run_capture(&args, Duration::from_secs(30))?;
        if !output.success {
            return Err(DownloadError::Process {
                tool: "yt-dlp".to_string(),
                message: format!(
                    "falló al obtener info: {}",
                    summarize_stderr(&output.stderr)
                ),
            });
        }
        let info: YtDlpVideoInfo = parse_last_json_document(&output.stdout)?;
        Ok(info)
    }

    /// Inspecciona una playlist (o URL de video) sin descargarla.
    pub fn inspect_playlist(&self, url: &str) -> Result<PlaylistInfo, DownloadError> {
        let url = url.trim();
        if url.is_empty() {
            return Err(DownloadError::Process {
                tool: "yt-dlp".to_string(),
                message: "URL de playlist vacía".to_string(),
            });
        }
        let mut args = vec![
            "--flat-playlist".to_string(),
            "--dump-single-json".to_string(),
            "--no-warnings".to_string(),
        ];
        self.push_cookies(&mut args);
        args.push(url.to_string());
        let output = self.run_capture(&args, Duration::from_secs(120))?;
        if !output.success {
            return Err(DownloadError::Process {
                tool: "yt-dlp".to_string(),
                message: format!(
                    "falló al inspeccionar la playlist: {}",
                    summarize_stderr(&output.stderr)
                ),
            });
        }
        parse_playlist_json(&output.stdout)
    }

    /// Descarga un video por `video_id` usando la URL de YouTube.
    ///
    /// Mantiene la firma heredada usada por la app y el CLI.
    pub fn download(
        &self,
        video_id: &str,
        title: &str,
        progress_callback: Option<&mut dyn FnMut(DownloadProgress)>,
    ) -> DownloadResult {
        let url = format!("https://www.youtube.com/watch?v={video_id}");
        self.download_target(&url, video_id, title, progress_callback, None, None)
    }

    /// Descarga una URL o `video_id` con control opcional de cancelación.
    pub fn download_url(
        &self,
        url: &str,
        video_id: Option<&str>,
        title: &str,
        progress_callback: Option<&mut dyn FnMut(DownloadProgress)>,
        cancelled: Option<&AtomicBool>,
    ) -> DownloadResult {
        self.download_url_controlled(url, video_id, title, progress_callback, cancelled, None)
    }

    /// Descarga una URL permitiendo pausar/reanudar el proceso hijo.
    pub fn download_url_controlled(
        &self,
        url: &str,
        video_id: Option<&str>,
        title: &str,
        progress_callback: Option<&mut dyn FnMut(DownloadProgress)>,
        cancelled: Option<&AtomicBool>,
        paused: Option<&AtomicBool>,
    ) -> DownloadResult {
        let resolved_id = video_id
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_string)
            .or_else(|| extract_video_id(url))
            .unwrap_or_else(|| "unknown".to_string());
        self.download_target(
            url,
            &resolved_id,
            title,
            progress_callback,
            cancelled,
            paused,
        )
    }

    fn download_target(
        &self,
        target: &str,
        video_id: &str,
        title: &str,
        progress_callback: Option<&mut dyn FnMut(DownloadProgress)>,
        cancelled: Option<&AtomicBool>,
        paused: Option<&AtomicBool>,
    ) -> DownloadResult {
        let mut result = DownloadResult {
            video_id: video_id.to_string(),
            title: title.to_string(),
            local_path: None,
            file_size: None,
            status: TrackDownloadStatus::Pending,
            last_error: None,
        };

        if let Err(error) = std::fs::create_dir_all(&self.options.output_dir) {
            result.status = TrackDownloadStatus::Failed;
            result.last_error = Some(format!(
                "no se pudo crear la carpeta de salida {}: {error}",
                self.options.output_dir.display()
            ));
            return result;
        }

        if self.options.skip_existing && !self.options.overwrite {
            if let Some(path) = self.find_downloaded_file(video_id) {
                result.file_size = std::fs::metadata(&path).ok().map(|meta| meta.len() as i64);
                result.local_path = Some(path);
                result.status = TrackDownloadStatus::Skipped;
                return result;
            }
        }

        let args = self.build_download_args(target);
        let args_refs: Vec<&str> = args.iter().map(String::as_str).collect();
        let executable = self.options.executable.to_string_lossy().to_string();
        let timeout = Some(Duration::from_secs(self.options.timeout_secs.max(1)));
        let mut progress_callback = progress_callback;
        let retries = self.options.retries;

        for attempt in 0..=retries {
            if cancelled
                .map(|flag| flag.load(Ordering::Relaxed))
                .unwrap_or(false)
            {
                result.status = TrackDownloadStatus::Failed;
                result.last_error = Some("descarga cancelada".to_string());
                return result;
            }

            let before = self.snapshot_files();
            let output = run_streaming_silent_controlled(
                &executable,
                &args_refs,
                timeout,
                cancelled,
                paused,
                |line| {
                    if let Some(progress) = parse_yt_dlp_progress(line) {
                        if let Some(callback) = progress_callback.as_mut() {
                            (**callback)(progress);
                        }
                    }
                },
            );

            match output {
                Ok(output) => {
                    if output.cancelled {
                        result.status = TrackDownloadStatus::Failed;
                        result.last_error = Some("descarga cancelada".to_string());
                        return result;
                    }
                    if output.success {
                        let local_path = self
                            .find_downloaded_file(video_id)
                            .or_else(|| self.find_new_file(&before));
                        result.file_size = local_path
                            .as_ref()
                            .and_then(|path| std::fs::metadata(path).ok())
                            .map(|meta| meta.len() as i64);
                        result.local_path = local_path;
                        result.status = TrackDownloadStatus::Downloaded;
                        result.last_error = None;
                        return result;
                    }

                    let summary = summarize_stderr(&output.stderr);
                    let message = if summary.is_empty() {
                        format!("código de salida {:?}", output.status_code)
                    } else {
                        format!("código de salida {:?}: {summary}", output.status_code)
                    };
                    result.last_error = Some(message);
                    let class = classify_error_text(&output.stderr);
                    if class == ErrorClass::Permanent || attempt == retries {
                        result.status = TrackDownloadStatus::Failed;
                        return result;
                    }
                }
                Err(error) => {
                    result.last_error = Some(error.to_string());
                    if error.is_permanent() || attempt == retries {
                        result.status = TrackDownloadStatus::Failed;
                        return result;
                    }
                }
            }
        }

        result.status = TrackDownloadStatus::Failed;
        result
    }

    fn push_cookies(&self, args: &mut Vec<String>) {
        if let Some(cookies) = self
            .options
            .cookies
            .as_deref()
            .filter(|path| path.is_file())
        {
            args.push("--cookies".to_string());
            args.push(cookies.to_string_lossy().into_owned());
        }
    }

    fn run_capture(
        &self,
        args: &[String],
        timeout: Duration,
    ) -> Result<ProcessOutput, DownloadError> {
        let executable = self.options.executable.to_string_lossy().to_string();
        let args_refs: Vec<&str> = args.iter().map(String::as_str).collect();
        run_silent(&executable, &args_refs, Some(timeout))
    }

    fn build_download_args(&self, target: &str) -> Vec<String> {
        let output_template = self
            .options
            .output_dir
            .join(self.output_template())
            .to_string_lossy()
            .into_owned();
        let mut args = vec![
            "--no-playlist".to_string(),
            "--no-warnings".to_string(),
            "--newline".to_string(),
            "--progress-template".to_string(),
            json_progress_template().to_string(),
            "-o".to_string(),
            output_template,
        ];
        self.push_cookies(&mut args);

        if self.options.overwrite {
            args.push("--force-overwrites".to_string());
        }

        let format_selector = self.format_selector();
        if !format_selector.is_empty() {
            args.push("-f".to_string());
            args.push(format_selector);
        }

        if self.options.container != "original" {
            let audio_format = match self.options.container.as_str() {
                "opus" => "opus",
                "m4a" => "m4a",
                // `auto` usa m4a como contenedor preferido, igual que YTDL.
                _ => "m4a",
            };
            args.push("--extract-audio".to_string());
            args.push("--audio-format".to_string());
            args.push(audio_format.to_string());
            args.push("--audio-quality".to_string());
            args.push("192".to_string());
        }
        if self.options.embed_metadata {
            args.push("--embed-metadata".to_string());
        }
        if self.options.embed_thumbnail {
            args.push("--embed-thumbnail".to_string());
        }
        args.push(target.to_string());
        args
    }

    fn output_template(&self) -> String {
        let base = if self.options.filename_template.trim().is_empty() {
            "{title} [{video_id}]"
        } else {
            self.options.filename_template.trim()
        };
        let mut template = base
            .replace("{title}", "%(title)s")
            .replace("{video_id}", "%(id)s");
        if !template.contains("%(ext)s") {
            template.push_str(".%(ext)s");
        }
        template
    }

    /// Selector de formato de audio según calidad y contenedor.
    ///
    /// Cada filtro de `yt-dlp` acepta un único `ext=<valor>` dentro de sus
    /// corchetes; las alternativas se separan con `/`. Construir
    /// `bestaudio[ext=m4a/mp4/aac]` es inválido (`Invalid filter specification`).
    fn format_selector(&self) -> String {
        let quality_bitrate = match self.options.quality.as_str() {
            "high" => "160k",
            "medium" => "128k",
            "low" => "64k",
            _ => "", // best: sin objetivo de bitrate
        };

        let container_exts: &[&str] = match self.options.container.as_str() {
            "m4a" => &["m4a", "mp4", "aac"],
            "opus" => &["opus", "webm"],
            "original" => &[],
            _ => &["m4a", "mp4", "aac"], // auto
        };

        if container_exts.is_empty() {
            return "bestaudio/best".to_string();
        }

        let mut alternatives: Vec<String> = Vec::new();
        if !quality_bitrate.is_empty() {
            for ext in container_exts {
                alternatives.push(format!("bestaudio[ext={ext}][abr>={quality_bitrate}]"));
            }
        }
        for ext in container_exts {
            alternatives.push(format!("bestaudio[ext={ext}]"));
        }
        alternatives.push("bestaudio".to_string());
        alternatives.push("best".to_string());
        alternatives.join("/")
    }

    /// Busca el archivo descargado para un video_id en el directorio de salida.
    pub fn find_downloaded_file(&self, video_id: &str) -> Option<String> {
        let dir = &self.options.output_dir;
        if !dir.is_dir() {
            return None;
        }

        let marker = format!("[{video_id}]");
        let mut candidates: Vec<(SystemTime, String)> = Vec::new();
        for entry in std::fs::read_dir(dir).ok()?.flatten() {
            let path = entry.path();
            if !path.is_file() || !is_media_file(&path) {
                continue;
            }
            let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
                continue;
            };
            if !name.contains(&marker) {
                continue;
            }
            let modified = entry
                .metadata()
                .ok()
                .and_then(|meta| meta.modified().ok())
                .unwrap_or(SystemTime::UNIX_EPOCH);
            candidates.push((modified, path.to_string_lossy().to_string()));
        }
        candidates.sort_by(|a, b| b.0.cmp(&a.0));
        candidates.into_iter().map(|(_, path)| path).next()
    }

    fn snapshot_files(&self) -> HashSet<PathBuf> {
        let mut files = HashSet::new();
        let Ok(entries) = std::fs::read_dir(&self.options.output_dir) else {
            return files;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_file() {
                files.insert(path);
            }
        }
        files
    }

    fn find_new_file(&self, before: &HashSet<PathBuf>) -> Option<String> {
        let entries = std::fs::read_dir(&self.options.output_dir).ok()?;
        let mut candidates: Vec<(SystemTime, String)> = Vec::new();
        for entry in entries.flatten() {
            let path = entry.path();
            if !path.is_file() || before.contains(&path) || !is_media_file(&path) {
                continue;
            }
            let modified = entry
                .metadata()
                .ok()
                .and_then(|meta| meta.modified().ok())
                .unwrap_or(SystemTime::UNIX_EPOCH);
            candidates.push((modified, path.to_string_lossy().to_string()));
        }
        candidates.sort_by(|a, b| b.0.cmp(&a.0));
        candidates.into_iter().map(|(_, path)| path).next()
    }
}

/// Parsea la salida de búsqueda (`--flat-playlist --dump-single-json`).
pub fn parse_search_results_json(stdout: &str) -> Result<Vec<SearchResult>, DownloadError> {
    let raw: RawPlaylist = parse_last_json_document(stdout)?;
    let results = raw
        .entries
        .iter()
        .enumerate()
        .filter_map(|(index, info)| info.to_search_result(index + 1))
        .collect();
    Ok(results)
}

/// Parsea la salida de inspección de playlist.
pub fn parse_playlist_json(stdout: &str) -> Result<PlaylistInfo, DownloadError> {
    let raw: RawPlaylist = parse_last_json_document(stdout)?;
    let title = raw
        .title
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or("Playlist")
        .to_string();
    let uploader = raw
        .uploader
        .or(raw.channel)
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string);

    let mut entries = Vec::new();
    for info in &raw.entries {
        let fallback_id = if raw.kind.as_deref() == Some("playlist") && raw.entries.len() == 1 {
            raw.id.as_deref().unwrap_or("")
        } else {
            ""
        };
        // Las entradas descartadas (por ejemplo sin `id`) no deben dejar huecos
        // en las posiciones: la UI selecciona y pagina usando posiciones 1..=N.
        let position = entries.len() + 1;
        if let Some(entry) = info.to_playlist_entry(position, fallback_id) {
            entries.push(entry);
        }
    }
    let total_duration_seconds = entries
        .iter()
        .filter_map(|entry| entry.duration_seconds)
        .sum();
    let thumbnail_url = best_thumbnail_from_parts(&raw.thumbnails, raw.thumbnail.as_deref());

    Ok(PlaylistInfo {
        title,
        description: raw
            .description
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_string),
        uploader,
        thumbnail_url,
        playlist_id: raw
            .id
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_string),
        total_tracks: entries.len(),
        total_duration_seconds,
        entries,
    })
}

fn best_thumbnail_from_parts(
    thumbnails: &[YtDlpThumbnail],
    fallback: Option<&str>,
) -> Option<String> {
    let best = thumbnails
        .iter()
        .filter_map(|thumb| {
            let url = thumb.url.as_deref()?.trim();
            if url.is_empty() {
                return None;
            }
            let area = thumb.width.unwrap_or(0).max(0) * thumb.height.unwrap_or(0).max(0);
            Some((area, url.to_string()))
        })
        .max_by_key(|(area, _)| *area)
        .map(|(_, url)| url);
    best.or_else(|| {
        fallback
            .map(str::trim)
            .filter(|url| !url.is_empty())
            .map(str::to_string)
    })
}

fn parse_last_json_document<T: DeserializeOwned>(stdout: &str) -> Result<T, DownloadError> {
    let trimmed = stdout.trim();
    if let Ok(value) = serde_json::from_str::<T>(trimmed) {
        return Ok(value);
    }
    for line in trimmed.lines().rev() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        if let Ok(value) = serde_json::from_str::<T>(line) {
            return Ok(value);
        }
    }
    match serde_json::from_str::<T>(trimmed) {
        Ok(value) => Ok(value),
        Err(source) => Err(DownloadError::Json { source }),
    }
}

fn extract_video_id(url: &str) -> Option<String> {
    let trimmed = url.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Some(rest) = trimmed.split("v=").nth(1) {
        let id = rest.split('&').next().unwrap_or("").trim();
        if !id.is_empty() {
            return Some(id.to_string());
        }
    }
    if let Some(rest) = trimmed.split("youtu.be/").nth(1) {
        let id = rest.split(['?', '&']).next().unwrap_or("").trim();
        if !id.is_empty() {
            return Some(id.to_string());
        }
    }
    if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
        return None;
    }
    let id = trimmed.split_whitespace().next()?;
    if id
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        Some(id.to_string())
    } else {
        None
    }
}

fn is_media_file(path: &Path) -> bool {
    let Some(extension) = path.extension().and_then(|ext| ext.to_str()) else {
        return false;
    };
    matches!(
        extension.to_ascii_lowercase().as_str(),
        "m4a" | "mp4" | "aac" | "opus" | "webm" | "mp3" | "flac" | "ogg" | "wav" | "mkv" | "mov"
    )
}

fn classify_error_text(stderr: &str) -> ErrorClass {
    let msg = stderr.to_lowercase();
    let permanent_patterns = [
        "sign in to confirm",
        "video unavailable",
        "private video",
        "members-only",
        "copyright",
        "geo-restrict",
        "not available in your country",
        "401 unauthorized",
        "403 forbidden",
        "http error 404",
        "unsupported url",
        "this video is unavailable",
    ];
    if permanent_patterns
        .iter()
        .any(|pattern| msg.contains(pattern))
    {
        return ErrorClass::Permanent;
    }
    let retryable_patterns = [
        "timed out",
        "timeout",
        "connection reset",
        "connection refused",
        "temporary failure",
        "network is unreachable",
        "http error 500",
        "http error 502",
        "http error 503",
        "http error 504",
        "unable to download webpage",
    ];
    if retryable_patterns
        .iter()
        .any(|pattern| msg.contains(pattern))
    {
        return ErrorClass::Retryable;
    }
    ErrorClass::Unknown
}

/// Template JSON de progreso para yt-dlp.
fn json_progress_template() -> &'static str {
    concat!(
        "download:{\"status\":\"%(progress.status)s\",",
        "\"downloaded_bytes\":\"%(progress.downloaded_bytes)s\",",
        "\"total_bytes\":\"%(progress.total_bytes)s\",",
        "\"total_bytes_estimate\":\"%(progress.total_bytes_estimate)s\",",
        "\"speed\":\"%(progress.speed)s\",",
        "\"eta\":\"%(progress.eta)s\"}"
    )
}

/// Resume el `stderr` de `yt-dlp` para `DownloadResult.last_error`.
///
/// Conserva las últimas líneas (donde `yt-dlp` imprime el `ERROR:`) y limita
/// la longitud para no ensuciar la base de datos.
fn summarize_stderr(stderr: &str) -> String {
    let lines: Vec<&str> = stderr
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect();
    if lines.is_empty() {
        return String::new();
    }
    let start = lines.len().saturating_sub(3);
    let tail = lines[start..].join(" | ");
    if tail.chars().count() <= 600 {
        tail
    } else {
        let skip = tail.chars().count() - 600;
        tail.chars().skip(skip).collect()
    }
}

impl Default for YtDlpRunner {
    fn default() -> Self {
        Self::new(YtDlpOptions::default())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_dir(tag: &str) -> PathBuf {
        let root = std::env::temp_dir().join(format!(
            "soniq-ytdlp-{tag}-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|duration| duration.as_nanos())
                .unwrap_or(0)
        ));
        std::fs::create_dir_all(&root).unwrap();
        root
    }

    #[test]
    fn default_options() {
        let opts = YtDlpOptions::default();
        assert_eq!(opts.quality, "best");
        assert_eq!(opts.container, "auto");
        assert!(opts.embed_metadata);
        assert!(opts.embed_thumbnail);
        assert_eq!(opts.timeout_secs, 300);
        assert_eq!(opts.retries, 2);
        assert!(opts.cookies.is_none());
        assert!(!opts.overwrite);
        assert!(!opts.skip_existing);
    }

    #[test]
    fn search_filter_parse() {
        assert_eq!(SearchFilter::parse("songs"), SearchFilter::Songs);
        assert_eq!(SearchFilter::parse("videos"), SearchFilter::Videos);
        assert_eq!(SearchFilter::parse("all"), SearchFilter::All);
        assert_eq!(SearchFilter::parse("desconocido"), SearchFilter::Songs);
        assert_eq!(SearchFilter::default().as_str(), "songs");
    }

    #[test]
    fn parse_search_results_fixture() {
        let stdout = r#"{"id":"lofi","title":"lofi","_type":"playlist","entries":[{"_type":"url","id":"vid1","url":"https://www.youtube.com/watch?v=vid1","title":"First","duration":123,"channel":"Channel A","uploader":"Uploader A","thumbnails":[{"url":"https://img/360.jpg","width":360,"height":202},{"url":"https://img/720.jpg","width":720,"height":404}]},{"id":"vid2","url":"https://www.youtube.com/watch?v=vid2","title":"Second","duration":null,"uploader":"Uploader B"}]}"#;
        let results = parse_search_results_json(stdout).unwrap();
        assert_eq!(results.len(), 2);
        assert_eq!(results[0].video_id, "vid1");
        assert_eq!(results[0].title, "First");
        assert_eq!(results[0].artist.as_deref(), Some("Uploader A"));
        assert_eq!(results[0].duration_seconds, Some(123));
        assert_eq!(results[0].search_position, Some(1));
        assert_eq!(
            results[0].thumbnail_url.as_deref(),
            Some("https://img/720.jpg")
        );
        assert_eq!(results[0].url, "https://www.youtube.com/watch?v=vid1");
        assert_eq!(results[1].search_position, Some(2));
        assert_eq!(results[1].artist.as_deref(), Some("Uploader B"));
    }

    #[test]
    fn parse_playlist_fixture_and_large_playlist() {
        let stdout = r#"{"id":"PL123","title":"My Playlist","description":"Desc","uploader":"Owner","thumbnail":"https://img/thumb.jpg","_type":"playlist","entries":[{"id":"v1","title":"One","duration":60,"uploader":"A","url":"https://www.youtube.com/watch?v=v1"},{"id":"v2","title":"Two","duration":90,"uploader":"B","url":"https://www.youtube.com/watch?v=v2"}]}"#;
        let playlist = parse_playlist_json(stdout).unwrap();
        assert_eq!(playlist.title, "My Playlist");
        assert_eq!(playlist.uploader.as_deref(), Some("Owner"));
        assert_eq!(playlist.playlist_id.as_deref(), Some("PL123"));
        assert_eq!(
            playlist.thumbnail_url.as_deref(),
            Some("https://img/thumb.jpg")
        );
        assert_eq!(playlist.total_tracks, 2);
        assert_eq!(playlist.total_duration_seconds, 150);
        assert_eq!(playlist.entries[0].position, 1);
        assert_eq!(playlist.entries[1].position, 2);
        assert_eq!(playlist.entries[0].artist.as_deref(), Some("A"));

        let entries: Vec<String> = (0..1200)
            .map(|i| format!(r#"{{"id":"id{i}","title":"Song {i}","duration":30}}"#))
            .collect();
        let large = format!(
            r#"{{"id":"PLL","title":"Large","_type":"playlist","entries":[{}]}}"#,
            entries.join(",")
        );
        let parsed = parse_playlist_json(&large).unwrap();
        assert_eq!(parsed.total_tracks, 1200);
        assert_eq!(parsed.entries[1199].position, 1200);
        assert_eq!(parsed.total_duration_seconds, 36_000);
    }

    #[test]
    fn parse_playlist_tolerates_null_fields() {
        let stdout = r#"{"id":"PL1","title":"Nulls","_type":"playlist","entries":[{"id":"v1","title":null,"duration":null,"uploader":null,"thumbnails":null},{"id":null,"title":"Deleted","duration":45},{"id":"v3","title":"Three","duration":60,"thumbnail":null}]}"#;
        let playlist = parse_playlist_json(stdout).unwrap();
        assert_eq!(playlist.total_tracks, 2);
        assert_eq!(playlist.entries[0].title, "v1");
        assert_eq!(playlist.entries[0].position, 1);
        assert_eq!(playlist.entries[0].artist, None);
        assert_eq!(playlist.entries[0].duration_seconds, None);
        assert_eq!(playlist.entries[1].video_id, "v3");
        assert_eq!(playlist.entries[1].position, 2);
        assert_eq!(playlist.entries[1].title, "Three");

        let search = r#"{"id":"s","title":"Search","entries":[{"id":"v4","title":null,"thumbnails":null}]}"#;
        let results = parse_search_results_json(search).unwrap();
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].video_id, "v4");
        assert_eq!(results[0].title, "");
        assert_eq!(results[0].thumbnail_url, None);
    }

    #[test]
    fn output_template_uses_default_and_custom_names() {
        let runner = YtDlpRunner::new(YtDlpOptions::default());
        assert_eq!(runner.output_template(), "%(title)s [%(id)s].%(ext)s");

        let custom = YtDlpRunner::new(YtDlpOptions {
            filename_template: "music/{artist}/{title} [{video_id}].%(ext)s".to_string(),
            ..Default::default()
        });
        assert_eq!(
            custom.output_template(),
            "music/{artist}/%(title)s [%(id)s].%(ext)s"
        );
    }

    #[test]
    fn download_args_include_options() {
        let runner = YtDlpRunner::new(YtDlpOptions {
            quality: "high".to_string(),
            container: "opus".to_string(),
            embed_metadata: true,
            embed_thumbnail: false,
            overwrite: true,
            ..Default::default()
        });
        let args = runner.build_download_args("https://www.youtube.com/watch?v=abc");
        assert!(args.contains(&"--extract-audio".to_string()));
        assert!(args.contains(&"opus".to_string()));
        assert!(args.contains(&"--embed-metadata".to_string()));
        assert!(!args.contains(&"--embed-thumbnail".to_string()));
        assert!(args.contains(&"--force-overwrites".to_string()));
        assert!(args.contains(&"-f".to_string()));
        let format_index = args.iter().position(|arg| arg == "-f").unwrap();
        assert!(args[format_index + 1].contains("bestaudio[ext=opus][abr>=160k]"));
        assert_eq!(
            args.last().map(String::as_str),
            Some("https://www.youtube.com/watch?v=abc")
        );
    }

    #[test]
    fn summarize_stderr_keeps_last_lines() {
        let raw = "WARNING: algo\nERROR: [youtube] abc: Video unavailable\n";
        assert_eq!(
            summarize_stderr(raw),
            "WARNING: algo | ERROR: [youtube] abc: Video unavailable"
        );
        assert_eq!(summarize_stderr("   \n\n"), "");
        let long = "x".repeat(1000);
        assert_eq!(summarize_stderr(&long).chars().count(), 600);
    }

    #[test]
    fn format_selector_best_auto() {
        let opts = YtDlpOptions {
            quality: "best".to_string(),
            container: "auto".to_string(),
            ..Default::default()
        };
        let runner = YtDlpRunner::new(opts);
        let selector = runner.format_selector();
        assert!(selector.contains("bestaudio"));
        assert_eq!(
            selector,
            "bestaudio[ext=m4a]/bestaudio[ext=mp4]/bestaudio[ext=aac]/bestaudio/best"
        );
    }

    #[test]
    fn format_selector_high_m4a() {
        let opts = YtDlpOptions {
            quality: "high".to_string(),
            container: "m4a".to_string(),
            ..Default::default()
        };
        let runner = YtDlpRunner::new(opts);
        let selector = runner.format_selector();
        assert_eq!(
            selector,
            concat!(
                "bestaudio[ext=m4a][abr>=160k]/bestaudio[ext=mp4][abr>=160k]/",
                "bestaudio[ext=aac][abr>=160k]/bestaudio[ext=m4a]/bestaudio[ext=mp4]/",
                "bestaudio[ext=aac]/bestaudio/best"
            )
        );
    }

    #[test]
    fn format_selector_filters_are_valid_yt_dlp_syntax() {
        for container in ["auto", "m4a", "opus"] {
            for quality in ["best", "high", "medium", "low"] {
                let opts = YtDlpOptions {
                    quality: quality.to_string(),
                    container: container.to_string(),
                    ..Default::default()
                };
                let selector = YtDlpRunner::new(opts).format_selector();
                for alternative in selector.split('/') {
                    // Un filtro nunca debe contener otro `ext=` ni una lista
                    // dentro de los corchetes (p. ej. `ext=m4a/mp4/aac`).
                    let Some(start) = alternative.find('[') else {
                        continue;
                    };
                    let Some(end) = alternative[start..].find(']') else {
                        panic!("filtro sin cerrar en '{alternative}'");
                    };
                    let filter = &alternative[start + 1..start + end];
                    assert_eq!(
                        filter.matches("ext=").count(),
                        1,
                        "filtro inválido en '{alternative}'"
                    );
                    assert!(!filter.contains('/'), "filtro inválido en '{alternative}'");
                }
            }
        }
    }

    #[test]
    fn download_result_default_status() {
        let result = DownloadResult {
            video_id: "test".to_string(),
            title: "Test".to_string(),
            local_path: None,
            file_size: None,
            status: TrackDownloadStatus::Pending,
            last_error: None,
        };
        assert_eq!(result.status, TrackDownloadStatus::Pending);
    }

    #[test]
    fn find_downloaded_file_nonexistent_dir() {
        let opts = YtDlpOptions {
            output_dir: PathBuf::from("/nonexistent/dir/12345"),
            ..Default::default()
        };
        let runner = YtDlpRunner::new(opts);
        assert!(runner.find_downloaded_file("abc123").is_none());
    }

    #[test]
    fn find_downloaded_file_prefers_media_and_ignores_sidecars() {
        let root = temp_dir("find-file");
        std::fs::write(root.join("Song [abc123].jpg"), b"cover").unwrap();
        std::fs::write(root.join("Song [abc123].m4a"), b"audio").unwrap();
        let runner = YtDlpRunner::new(YtDlpOptions {
            output_dir: root.clone(),
            ..Default::default()
        });
        let found = runner.find_downloaded_file("abc123").unwrap();
        assert!(found.ends_with("Song [abc123].m4a"));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn skip_existing_returns_skipped_without_running_yt_dlp() {
        let root = temp_dir("skip-existing");
        let existing = root.join("Song [abc123].m4a");
        std::fs::write(&existing, b"existing-audio").unwrap();
        let runner = YtDlpRunner::new(YtDlpOptions {
            executable: PathBuf::from("yt-dlp-que-no-existe-xyz"),
            output_dir: root.clone(),
            skip_existing: true,
            ..Default::default()
        });
        let result = runner.download_url(
            "https://www.youtube.com/watch?v=abc123",
            Some("abc123"),
            "Song",
            None,
            None,
        );
        assert_eq!(result.status, TrackDownloadStatus::Skipped);
        assert_eq!(
            result.local_path.as_deref(),
            Some(existing.to_string_lossy().as_ref())
        );
        assert_eq!(result.last_error, None);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn download_error_is_permanent() {
        let err = DownloadError::NotAvailable {
            video_id: "abc".to_string(),
            reason: "video privado".to_string(),
        };
        assert!(err.is_permanent());
        assert!(!err.is_retryable());
    }

    #[test]
    fn download_error_is_retryable() {
        use crate::error::ErrorClass;
        let err = DownloadError::Classified {
            class: ErrorClass::Retryable,
        };
        assert!(err.is_retryable());
        assert!(!err.is_permanent());
    }

    #[test]
    fn classify_error_text_matches_permanent_and_retryable() {
        assert_eq!(
            classify_error_text("ERROR: Private video. Sign in to confirm"),
            ErrorClass::Permanent
        );
        assert_eq!(
            classify_error_text("ERROR: HTTP Error 503: Service Unavailable"),
            ErrorClass::Retryable
        );
        assert_eq!(classify_error_text("algo raro"), ErrorClass::Unknown);
    }

    #[test]
    fn video_info_normalizes_fields() {
        let raw = r#"{"id":"abc","title":"Song","duration":125.9,"channel":"Canal","uploader":"Subidor","thumbnails":[{"url":"https://img/small.jpg","width":100,"height":100},{"url":"https://img/big.jpg","width":800,"height":800}],"webpage_url":"https://www.youtube.com/watch?v=abc"}"#;
        let info: YtDlpVideoInfo = serde_json::from_str(raw).unwrap();
        assert_eq!(info.artist_name().as_deref(), Some("Subidor"));
        assert_eq!(
            info.best_thumbnail().as_deref(),
            Some("https://img/big.jpg")
        );
        assert_eq!(info.resolved_url(), "https://www.youtube.com/watch?v=abc");
        assert_eq!(info.duration_seconds(), Some(125));
    }
}
