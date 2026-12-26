//! Errores de proveedores de metadatos.
//!
//! Un fallo de proveedor **nunca** debe tumbar el pipeline: se registra y se
//! devuelve `[]` de candidatos (o estado `missing`/`none` para letras).

use thiserror::Error;

/// Error de un proveedor de metadatos.
#[derive(Debug, Error)]
pub enum ProviderError {
    #[error("error HTTP de {provider}: {source}")]
    Http {
        provider: String,
        #[source]
        source: reqwest::Error,
    },

    #[error("error de serialización JSON: {source}")]
    Json {
        #[from]
        source: serde_json::Error,
    },

    #[error("proveedor {provider} no disponible: {message}")]
    Unavailable { provider: String, message: String },

    #[error("timeout de proveedor {provider} después de {timeout_ms} ms")]
    Timeout { provider: String, timeout_ms: u64 },

    #[error("error de proceso externo {tool}: {message}")]
    ExternalProcess { tool: String, message: String },

    #[error("error de E/S: {source}")]
    Io {
        #[from]
        source: std::io::Error,
    },
}

/// Alias de resultado de proveedores.
pub type ProviderResult<T> = std::result::Result<T, ProviderError>;

impl ProviderError {
    /// Construye un error HTTP asociado a un proveedor.
    pub fn http(provider: impl Into<String>, source: reqwest::Error) -> Self {
        ProviderError::Http {
            provider: provider.into(),
            source,
        }
    }

    /// Construye un error de proveedor no disponible.
    pub fn unavailable(provider: impl Into<String>, message: impl Into<String>) -> Self {
        ProviderError::Unavailable {
            provider: provider.into(),
            message: message.into(),
        }
    }

    /// Construye un error de timeout.
    pub fn timeout(provider: impl Into<String>, timeout_ms: u64) -> Self {
        ProviderError::Timeout {
            provider: provider.into(),
            timeout_ms,
        }
    }

    /// Construye un error de proceso externo.
    pub fn external_process(tool: impl Into<String>, message: impl Into<String>) -> Self {
        ProviderError::ExternalProcess {
            tool: tool.into(),
            message: message.into(),
        }
    }
}
