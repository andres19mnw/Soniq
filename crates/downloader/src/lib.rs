//! `soniq-downloader` — runners silenciosos de Soniq.
//!
//! Etapa 2 de `STAGES_RUST.md`:
//! - `yt-dlp` (+ Node runtime configurable) con progreso y clasificación de errores.
//! - `ffmpeg` para extracción/transcodificación y postprocesado de audio/portadas.
//! - Cola de descarga con deduplicación por `videoId` y errores parciales sin abortar.
//! - Todos los procesos con `CREATE_NO_WINDOW` en Windows, sin terminales visibles.
//! - Sin servidores HTTP locales.

pub mod error;
pub mod ffmpeg;
pub mod jobs;
pub mod process;
pub mod progress;
pub mod queue;
pub mod yt_dlp;

pub use error::{DownloadError, DownloadResult, ErrorClass, TrackDownloadStatus};
pub use ffmpeg::FfmpegRunner;
pub use jobs::{
    DownloadJobKind, DownloadJobManager, DownloadJobOptions, DownloadJobOutcome,
    DownloadJobSnapshot, JobContext, JobSpec, JobState, JobTrackInfo,
};
pub use process::{
    run_silent, run_silent_lines, run_streaming_silent, run_streaming_silent_controlled,
    ProcessOutput,
};
pub use progress::{DownloadProgress, ProgressStatus};
pub use queue::{DownloadQueue, QueueEntry};
pub use yt_dlp::{
    parse_playlist_json, parse_search_results_json, PlaylistEntry, PlaylistInfo, SearchFilter,
    SearchResult, YtDlpOptions, YtDlpRunner, YtDlpThumbnail, YtDlpVideoInfo,
};

/// Nombre de la etapa en la que este crate se implementa.
pub const STAGE: &str = "etapa-2";

/// Ejecutables externos que Soniq invocará de forma silenciosa.
pub fn external_tools() -> [&'static str; 2] {
    ["yt-dlp", "ffmpeg"]
}
