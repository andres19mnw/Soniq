//! `soniq-downloader` — runners silenciosos de Soniq.
//!
//! Etapa 2 de `STAGES_RUST.md`:
//! - `yt-dlp` (+ Node runtime configurable) con progreso y clasificación de errores.
//! - `ffmpeg` para extracción/transcodificación.
//! - Todos los procesos con `CREATE_NO_WINDOW` en Windows, sin terminales visibles.
//!
//! Este crate es un stub compilable de la Etapa 1.

/// Nombre de la etapa en la que este crate se implementa.
pub const STAGE: &str = "etapa-2";

/// Ejecutables externos que Soniq invocará de forma silenciosa.
pub fn external_tools() -> [&'static str; 2] {
    ["yt-dlp", "ffmpeg"]
}
