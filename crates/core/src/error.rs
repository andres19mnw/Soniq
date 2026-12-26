//! Errores del núcleo de Soniq.

use std::path::PathBuf;

/// Error común del crate `soniq-core`.
#[derive(Debug, thiserror::Error)]
pub enum CoreError {
    #[error("error de E/S en {path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },

    #[error("entrada inválida: {0}")]
    InvalidInput(String),

    #[error("valor inválido para {kind}: {value:?}")]
    InvalidEnum { kind: &'static str, value: String },

    #[error("operación no soportada: {0}")]
    Unsupported(String),

    #[error("{0}")]
    Other(String),
}

impl CoreError {
    /// Construye un error de E/S asociado a una ruta.
    pub fn io(path: impl Into<PathBuf>, source: std::io::Error) -> Self {
        CoreError::Io {
            path: path.into(),
            source,
        }
    }
}

/// Alias de resultado del núcleo.
pub type Result<T> = std::result::Result<T, CoreError>;
