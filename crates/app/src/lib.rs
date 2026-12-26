//! `soniq-app` — interfaz nativa de escritorio de Soniq.
//!
//! Etapa 4 de `STAGES_RUST.md`: cinco zonas (barra superior minimalista,
//! sidebar izquierda con `Fijados`, área central en cuadrícula, panel derecho
//! `Letra`/Inspector y barra inferior fija), modo oscuro minimalista, sin
//! React, WebView ni servidores HTTP locales.
//!
//! Este crate es un stub compilable de la Etapa 1.

/// Nombre de la etapa en la que este crate se implementa.
pub const STAGE: &str = "etapa-4";

/// Zonas del layout principal definidas en `REQUIREMENTS_RUST.md`.
pub fn layout_zones() -> [&'static str; 5] {
    ["top_bar", "sidebar", "content", "lyrics_inspector", "now_playing_bar"]
}
