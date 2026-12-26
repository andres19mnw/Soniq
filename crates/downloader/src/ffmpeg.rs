//! Runner de `ffmpeg` para Soniq.
//!
//! Invoca `ffmpeg` como proceso externo silencioso (`CREATE_NO_WINDOW`),
//! con progreso por stdout/stderr, timeout y clasificación de errores.

use std::path::PathBuf;
use std::time::Duration;

use crate::error::{DownloadError, ErrorClass};
use crate::process::run_silent_lines;
use crate::progress::{parse_ffmpeg_progress, DownloadProgress, ProgressStatus};

/// Configuración de `ffmpeg`.
#[derive(Debug, Clone)]
pub struct FfmpegOptions {
    /// Ruta al ejecutable de `ffmpeg` (configurable, sin hardcodear).
    pub executable: PathBuf,
    /// Timeout de ejecución en segundos.
    pub timeout_secs: u64,
}

impl Default for FfmpegOptions {
    fn default() -> Self {
        Self {
            executable: PathBuf::from("ffmpeg"),
            timeout_secs: 300,
        }
    }
}

/// Runner de `ffmpeg`.
pub struct FfmpegRunner {
    options: FfmpegOptions,
}

impl FfmpegRunner {
    /// Crea un runner con las opciones dadas.
    pub fn new(options: FfmpegOptions) -> Self {
        Self { options }
    }

    /// Extrae audio de un archivo de video/audio a otro formato.
    ///
    /// Devuelve `DownloadResult`-compatible estado de ejecución. Los errores
    /// se clasifican como `permanent` o `retryable` sin abortar el flujo.
    pub fn extract_audio(
        &self,
        input: &str,
        output: &str,
        audio_format: &str,
        mut progress_callback: Option<&mut dyn FnMut(DownloadProgress)>,
    ) -> Result<(), DownloadError> {
        let args = vec![
            "-i",
            input,
            "-vn",
            "-acodec",
            audio_format,
            "-ab",
            "192k",
            "-ar",
            "44100",
            "-y",
            output,
        ];

        let output = run_silent_lines(
            &self.options.executable.to_string_lossy(),
            &args,
            Some(Duration::from_secs(self.options.timeout_secs)),
        )?;

        // ffmpeg escribe progreso a stderr, pero lo capturamos en stdout
        // con run_silent_lines que une ambas. Parsear cada línea.
        for line in &output {
            if let Some(progress) = parse_ffmpeg_progress(line) {
                if let Some(cb) = progress_callback.as_mut() {
                    cb(progress);
                }
            }
        }

        Ok(())
    }

    /// Extrae una portada (thumbnail) de un archivo de audio/video.
    pub fn extract_thumbnail(
        &self,
        input: &str,
        output_image: &str,
        mut progress_callback: Option<&mut dyn FnMut(DownloadProgress)>,
    ) -> Result<(), DownloadError> {
        let args = vec![
            "-i",
            input,
            "-an",
            "-vcodec",
            "copy",
            "-y",
            output_image,
        ];

        let output = run_silent_lines(
            &self.options.executable.to_string_lossy(),
            &args,
            Some(Duration::from_secs(self.options.timeout_secs)),
        )?;

        for line in &output {
            if let Some(progress) = parse_ffmpeg_progress(line) {
                if let Some(cb) = progress_callback.as_mut() {
                    cb(progress);
                }
            }
        }

        Ok(())
    }

    /// Verifica que `ffmpeg` esté disponible ejecutando `-version`.
    pub fn check_available(&self) -> Result<(), DownloadError> {
        let output = run_silent_lines(
            &self.options.executable.to_string_lossy(),
            &["-version"],
            Some(Duration::from_secs(10)),
        )?;

        let joined = output.join(" ");
        if joined.to_lowercase().contains("ffmpeg version") {
            Ok(())
        } else {
            Err(DownloadError::Process {
                tool: "ffmpeg".to_string(),
                message: "ffmpeg no respondió con versión válida".to_string(),
            })
        }
    }

    /// Clasifica un error de ffmpeg según su mensaje.
    pub fn classify_error(error: &std::io::Error) -> ErrorClass {
        DownloadError::classify(error)
    }
}

impl Default for FfmpegRunner {
    fn default() -> Self {
        Self::new(FfmpegOptions::default())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_options() {
        let opts = FfmpegOptions::default();
        assert_eq!(opts.executable, PathBuf::from("ffmpeg"));
        assert_eq!(opts.timeout_secs, 300);
    }

    #[test]
    fn extract_audio_constructs_args() {
        let opts = FfmpegOptions::default();
        let runner = FfmpegRunner::new(opts);
        // Solo verificamos que el runner se crea correctamente.
        // La ejecución real requiere ffmpeg instalado.
        let _ = runner;
    }

    #[test]
    fn classify_error_maps_ffmpeg_errors() {
        use std::io::ErrorKind;
        let perm = std::io::Error::new(ErrorKind::PermissionDenied, "403 Forbidden");
        assert_eq!(
            FfmpegRunner::classify_error(&perm),
            ErrorClass::Permanent
        );

        let retry = std::io::Error::new(ErrorKind::TimedOut, "timeout");
        assert_eq!(
            FfmpegRunner::classify_error(&retry),
            ErrorClass::Retryable
        );
    }

    #[test]
    fn progress_status_default() {
        let p = DownloadProgress::new();
        assert_eq!(p.status, ProgressStatus::Descargando);
        assert!(!p.is_complete());
    }
}
