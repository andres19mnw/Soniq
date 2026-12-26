//! `soniq-providers` — clientes de metadatos de Soniq.
//!
//! Etapa 2 de `STAGES_RUST.md`:
//! - Apple iTunes Search API (cliente HTTP nativo).
//! - Deezer API pública (cliente HTTP nativo).
//! - BetterLyrics (HTTP + parseo TTML a LRC).
//! - Puente aislado `uv`/`venv` para Spotify (`CREATE_NO_WINDOW`, timeout 10 s,
//!   contrato [`soniq_core::MatchCandidate`], `[]` + warning ante fallo).
//!
//! Este crate es un stub compilable de la Etapa 1: no contiene HTTP todavía.

/// Nombre de la etapa en la que este crate se implementa.
pub const STAGE: &str = "etapa-2";

/// Devuelve la lista de proveedores previstos (sin implementación aún).
pub fn planned_providers() -> [&'static str; 3] {
    ["apple", "deezer", "betterlyrics"]
}
