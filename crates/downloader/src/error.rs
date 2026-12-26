//! Errores del downloader: clasificación y reintentos.

use thiserror::Error;

/// Clasificación de un error de descarga.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ErrorClass {
    /// Error permanente: no servirá de nada reintentar (video privado,
    /// eliminado, cookies requeridas, captcha, geo-bloqueo, 401/403).
    Permanent,
    /// Error transitorio: puede resolverse reintentando (timeout, reset de
    /// conexión, 5xx, problemas de red).
    Retryable,
    /// Error desconocido: se trata como retryable hasta agotar intentos.
    Unknown,
}

/// Error de descarga con clasificación.
#[derive(Debug, Error)]
pub enum DownloadError {
    #[error("error de proceso {tool}: {message}")]
    Process { tool: String, message: String },

    #[error("timeout de {tool} después de {timeout_secs} s")]
    Timeout { tool: String, timeout_secs: u64 },

    #[error("error de E/S: {source}")]
    Io {
        #[from]
        source: std::io::Error,
    },

    #[error("error de serialización JSON: {source}")]
    Json {
        #[from]
        source: serde_json::Error,
    },

    #[error("video {video_id} no disponible: {reason}")]
    NotAvailable { video_id: String, reason: String },

    #[error("clasificación de error: {class:?}")]
    Classified { class: ErrorClass },
}

impl DownloadError {
    /// Clasifica un error según su mensaje o tipo.
    pub fn classify(error: &std::io::Error) -> ErrorClass {
        let msg = error.to_string().to_lowercase();
        let permanent_patterns = [
            "401", "403", "unauthorized", "forbidden", "private", "removed",
            "unavailable", "copyright", "geo", "captcha", "cookies",
            "sign in to confirm", "video unavailable",
        ];
        if permanent_patterns.iter().any(|p| msg.contains(p)) {
            return ErrorClass::Permanent;
        }

        let retryable_patterns = [
            "timeout", "connection reset", "connection refused", "network",
            "502", "503", "504", "econnreset", "econnrefused", "etimedout",
        ];
        if retryable_patterns.iter().any(|p| msg.contains(p)) {
            return ErrorClass::Retryable;
        }

        ErrorClass::Unknown
    }

    /// Devuelve `true` si el error es permanente (no reintentar).
    pub fn is_permanent(&self) -> bool {
        matches!(
            self,
            DownloadError::Classified { class: ErrorClass::Permanent }
                | DownloadError::NotAvailable { .. }
        )
    }

    /// Devuelve `true` si el error es transitorio (reintentar).
    pub fn is_retryable(&self) -> bool {
        matches!(
            self,
            DownloadError::Classified { class: ErrorClass::Retryable }
                | DownloadError::Timeout { .. }
        )
    }
}

/// Resultado de descarga de una pista individual.
#[derive(Debug, Clone, PartialEq)]
pub struct DownloadResult {
    pub video_id: String,
    pub title: String,
    pub local_path: Option<String>,
    pub file_size: Option<i64>,
    pub status: super::TrackDownloadStatus,
    pub last_error: Option<String>,
}

/// Estado de descarga de una pista.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrackDownloadStatus {
    Pending,
    Downloaded,
    Failed,
    Skipped,
}

impl Default for TrackDownloadStatus {
    fn default() -> Self {
        TrackDownloadStatus::Pending
    }
}
