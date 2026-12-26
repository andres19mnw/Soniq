//! `soniq-sync` — pipeline incremental de Soniq.
//!
//! Etapa 3 de `STAGES_RUST.md`:
//! - Diff por `videoId`, reporte de pistas `missing` sin borrar nada.
//! - `--dry-run` completo.
//! - Estampado de `mtime` (`interval_ms = 2000`) solo en el delta nuevo.
//! - Comando `approve` y respeto de snapshots aprobados.

mod diff;
mod engine;
mod mtime;

pub use diff::{ClassifiedTrack, RemoteTrack, TrackClassification};
pub use engine::{approve_snapshot, SyncEngine, SyncResult};
pub use mtime::compute_mtime_assignments;

/// Nombre de la etapa en la que este crate se implementa.
pub const STAGE: &str = "etapa-3";

/// Intervalo por defecto al estampar `mtime` del delta nuevo, en milisegundos.
pub const DEFAULT_INTERVAL_MS: u64 = 2_000;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn constants_are_sane() {
        assert_eq!(STAGE, "etapa-3");
        assert_eq!(DEFAULT_INTERVAL_MS, 2_000);
    }
}
