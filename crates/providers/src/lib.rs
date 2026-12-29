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
pub mod lyrics_manager;
pub mod rate_limiter;
pub mod registry;
pub mod spotify;

pub use apple::AppleClient;
pub use deezer::DeezerClient;
pub use error::{ProviderError, ProviderResult};
pub use http_client::HttpClient;
pub use lyrics::BetterLyricsClient;
pub use lyrics::{
    has_lrc_timestamps, is_synced_lyrics_result, missing_lyrics_result, pick_best_lrclib_record,
    LrclibClient, LrclibRecord, LyricsResult, SyncType,
};
pub use lyrics_manager::{
    pick_best_synced, score_lyrics_result, LyricsManager, LYRICS_PROVIDER_TIMEOUT,
};
pub use registry::{ProviderFailureMap, ProviderRegistry};
pub use spotify::SpotifyBridge;

/// Nombre de la etapa en la que este crate se implementa.
pub const STAGE: &str = "etapa-2";

/// Devuelve la lista de proveedores previstos.
pub fn planned_providers() -> [&'static str; 5] {
    ["apple", "deezer", "betterlyrics", "spotify", "lrclib"]
}

/// Contenido del script puente de Spotify (`spotify_bridge.py`), incrustado en
/// el binario para que la app pueda materializarlo en disco sin depender de
/// rutas relativas al ejecutable.
pub const SPOTIFY_BRIDGE_SCRIPT: &str = include_str!("../scripts/spotify_bridge.py");
