//! `soniq-metadata` — motor de metadatos local, escritura de tags, letras
//! sincronizadas y orden `mtime` (Etapa Y5).
//!
//! Reutiliza `soniq-core`, `soniq-providers`, `soniq-tags` y `soniq-m3u`, sin
//! UI ni servidor HTTP local.

pub mod local;
pub mod order;
pub mod pipeline;
pub mod scan;
pub mod writer;

use std::path::PathBuf;

/// Error del motor de metadatos.
#[derive(Debug, thiserror::Error)]
pub enum MetadataError {
    #[error("error de E/S en {path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },

    #[error("la carpeta no existe o no es un directorio: {0}")]
    NotADirectory(PathBuf),

    #[error(transparent)]
    Tag(#[from] soniq_tags::TagError),

    #[error(transparent)]
    M3u(#[from] soniq_m3u::M3uError),

    #[error(transparent)]
    Provider(#[from] soniq_providers::ProviderError),

    #[error("acción de metadatos falló: {0}")]
    Action(String),
}

/// Alias de resultado del crate.
pub type Result<T> = std::result::Result<T, MetadataError>;

impl MetadataError {
    pub(crate) fn io(path: impl Into<PathBuf>, source: std::io::Error) -> Self {
        Self::Io {
            path: path.into(),
            source,
        }
    }
}

pub use local::{
    read_file_info, read_local_metadata, read_tags, EmbeddedCover, LocalMetadata, LocalTags,
};
pub use order::{
    apply_order, apply_order_from_m3u, order_paths_by_m3u, ApplyOrderResult, MtimeStamper,
    StampedMtime, DEFAULT_ORDER_INTERVAL_MS,
};
pub use pipeline::{
    analyze_file, enrich_deezer_details, is_auto_write_eligible, lookup_spotify_track,
    pick_auto_write, prepare_for_write, search_lyrics_only, spotify_track_id, AnalysisResult,
    AnalyzeOverrides, PrepareResult, DEFAULT_AUTO_WRITE_THRESHOLD_PCT,
};
pub use scan::{is_audio_path, scan_folder, AudioFileEntry, AUDIO_EXTENSIONS};
pub use writer::{
    write_metadata, write_metadata_with_cover, write_metadata_with_http, FinalMetadata,
    WriteOptions, WriteOutcome,
};
