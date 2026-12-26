//! `soniq-cli` — interfaz de línea de comandos de Soniq.
//!
//! Etapa 4 de `STAGES_RUST.md`: comandos `sync`, `dry-run`, `approve`,
//! `import` y `update-deps`.
//!
//! Este crate es un stub compilable de la Etapa 1.

/// Nombre de la etapa en la que este crate se implementa.
pub const STAGE: &str = "etapa-4";

/// Comandos previstos para la CLI.
pub fn planned_commands() -> [&'static str; 5] {
    ["sync", "dry-run", "approve", "import", "update-deps"]
}
