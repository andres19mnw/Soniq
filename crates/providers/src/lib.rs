//! `soniq-providers` — clientes de metadatos de Soniq.
//!
//! Etapa 2 de `STAGES_RUST.md`:
//! - Apple iTunes Search API (cliente HTTP nativo con `reqwest` + `tokio`).
//! - Deezer API pública (cliente HTTP nativo con `reqwest` + `tokio`).
//! - BetterLyrics (HTTP + parseo TTML a LRC).
//! - Puente aislado `uv`/`venv` para Spotify (`CREATE_NO_WINDOW`, timeout 10 s,
//!   contrato [`soniq_core::MatchCandidate`], `[]` + warning ante fallo).
//! - Rate limiting por proveedor con backoff + jitter.
//!
//! Un fallo de cualquier proveedor **nunca** tumba el pipeline: se registra y
//! se devuelve `[]` de candidatos (o estado `missing`/`none` para letras).

pub mod apple;
pub mod deezer;
pub mod error;
pub mod http_client;
pub mod lyrics;
pub mod rate_limiter;
pub mod registry;
pub mod spotify;

pub use error::{ProviderError, ProviderResult};
pub use registry::{ProviderRegistry, ProviderFailureMap};
pub use spotify::SpotifyBridge;
pub use apple::AppleClient;
pub use deezer::DeezerClient;
pub use lyrics::{BetterLyricsClient, LyricsResult, SyncType};

/// Nombre de la etapa en la que este crate se implementa.
pub const STAGE: &str = "etapa-2";

/// Devuelve la lista de proveedores previstos.
pub fn planned_providers() -> [&'static str; 4] {
    ["apple", "deezer", "betterlyrics", "spotify"]
}
