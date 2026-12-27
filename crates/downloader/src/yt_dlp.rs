//! Runner de `yt-dlp` para Soniq.
//!
//! Invoca `yt-dlp` como proceso externo silencioso (`CREATE_NO_WINDOW`),
//! con progreso por stdout, timeout, cancelación limpia y clasificación de
//! errores.

use std::path::PathBuf;
use std::time::Duration;

use serde::Deserialize;

use crate::error::{DownloadError, DownloadResult, TrackDownloadStatus};
use crate::process::run_silent;
use crate::progress::DownloadProgress;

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
    /// Archivo `cookies.txt` opcional para vídeos que requieren sesión.
    pub cookies: Option<PathBuf>,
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
        }
    }
}

/// Resultado de búsqueda/extracción de información de `yt-dlp`.
#[derive(Debug, Deserialize)]
pub struct YtDlpVideoInfo {
    pub id: String,
    pub title: String,
    pub duration: Option<f64>,
    pub uploader: Option<String>,
    pub thumbnail: Option<String>,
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

    /// Obtiene información de un video sin descargarlo.
    pub fn get_video_info(&self, url: &str) -> Result<YtDlpVideoInfo, DownloadError> {
        let output = run_silent(
            &self.options.executable.to_string_lossy(),
            &["--dump-json", "--no-playlist", "--no-warnings", url],
            Some(Duration::from_secs(30)),
        )?;

        if !output.success {
            return Err(DownloadError::Process {
                tool: "yt-dlp".to_string(),
                message: format!("falló al obtener info: {}", output.stderr),
            });
        }

        let info: YtDlpVideoInfo =
            serde_json::from_str(&output.stdout).map_err(|e| DownloadError::Process {
                tool: "yt-dlp".to_string(),
                message: format!("JSON inválido: {e}"),
            })?;

        Ok(info)
    }

    /// Descarga un video por URL o video_id.
    ///
    /// Devuelve `DownloadResult` con el estado de la descarga. En caso de
    /// error parcial, registra `failed` con `last_error` sin abortar.
    pub fn download(
        &self,
        video_id: &str,
        title: &str,
        _progress_callback: Option<&mut dyn FnMut(DownloadProgress)>,
    ) -> DownloadResult {
        let output_path = self
            .options
            .output_dir
            .join(format!("%(title)s [{}].%(ext)s", video_id));
        let output_path_str = output_path.to_string_lossy().to_string();
        let url_str = format!("https://www.youtube.com/watch?v={video_id}");

        let mut args: Vec<String> = vec![
            "--no-playlist".to_string(),
            "--no-warnings".to_string(),
            "--newline".to_string(),
            "--progress-template".to_string(),
            json_progress_template().to_string(),
            "-o".to_string(),
            output_path_str,
        ];
        if let Some(cookies) = self
            .options
            .cookies
            .as_deref()
            .filter(|path| path.is_file())
        {
            args.push("--cookies".to_string());
            args.push(cookies.to_string_lossy().into_owned());
        }
        args.push(url_str);

        let mut args_refs: Vec<&str> = args.iter().map(|s| s.as_str()).collect();

        // Selección de formato según calidad y contenedor.
        let format_selector = self.format_selector();
        if !format_selector.is_empty() {
            args_refs.insert(1, "-f");
            args_refs.insert(2, &format_selector);
        }

        // Postprocesadores.
        if self.options.container != "original" {
            args_refs.push("--extract-audio");
            args_refs.push("--audio-format");
            args_refs.push(&self.options.container);
            args_refs.push("--audio-quality");
            args_refs.push("192");
        }
        if self.options.embed_metadata {
            args_refs.push("--embed-metadata");
        }
        if self.options.embed_thumbnail {
            args_refs.push("--embed-thumbnail");
        }

        let mut last_error: Option<String> = None;
        let mut status = TrackDownloadStatus::Pending;
        let mut file_size: Option<i64> = None;
        let mut local_path: Option<String> = None;

        let executable_str = self.options.executable.to_string_lossy().to_string();

        for attempt in 0..=self.options.retries {
            let output = match run_silent(
                &executable_str,
                &args_refs,
                Some(Duration::from_secs(self.options.timeout_secs)),
            ) {
                Ok(output) => output,
                Err(e) => {
                    last_error = Some(e.to_string());
                    if e.is_permanent() {
                        status = TrackDownloadStatus::Failed;
                        break;
                    }
                    if attempt == self.options.retries {
                        status = TrackDownloadStatus::Failed;
                        break;
                    }
                    continue;
                }
            };

            if output.success {
                status = TrackDownloadStatus::Downloaded;
                // Buscar el archivo descargado en el directorio de salida.
                local_path = self.find_downloaded_file(video_id);
                file_size = local_path
                    .as_ref()
                    .and_then(|p| std::fs::metadata(p).ok())
                    .map(|m| m.len() as i64);
                break;
            } else {
                let stderr_summary = summarize_stderr(&output.stderr);
                last_error = Some(if stderr_summary.is_empty() {
                    format!("código de salida {:?}", output.status_code)
                } else {
                    format!(
                        "código de salida {:?}: {stderr_summary}",
                        output.status_code
                    )
                });
                if attempt == self.options.retries {
                    status = TrackDownloadStatus::Failed;
                }
            }
        }

        DownloadResult {
            video_id: video_id.to_string(),
            title: title.to_string(),
            local_path,
            file_size,
            status,
            last_error,
        }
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
    fn find_downloaded_file(&self, video_id: &str) -> Option<String> {
        let dir = &self.options.output_dir;
        if !dir.is_dir() {
            return None;
        }

        let pattern = format!("[{video_id}]");
        for entry in std::fs::read_dir(dir).ok()? {
            let entry = entry.ok()?;
            let path = entry.path();
            if let Some(name) = path.file_name().and_then(|n| n.to_str()) {
                if name.contains(&pattern) && path.is_file() {
                    return path.to_string_lossy().to_string().into();
                }
            }
        }
        None
    }
}

/// Template JSON de progreso para yt-dlp.
fn json_progress_template() -> &'static str {
    r#"{"status":"%(status)s","downloaded_bytes":%(downloaded_bytes)s,"total_bytes":%(total_bytes)s,"speed":%(speed)s,"eta":%(eta)s}"#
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
}
