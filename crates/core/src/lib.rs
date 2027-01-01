//! `soniq-core` — núcleo de dominio de Soniq.
//!
//! Contiene los modelos compartidos ([`MatchCandidate`], [`FileInfo`]), el
//! matcher nativo con los pesos y umbrales heredados, la normalización de
//! artistas, la fusión de campos, utilidades de tiempo de archivo y formato.
//!
//! Todo el comportamiento está congelado contra
//! `tests/fixtures/matcher/golden_cases.json` (oráculo Python + RapidFuzz).

pub mod artist;
pub mod error;
pub mod fs_time;
pub mod matcher;
pub mod models;
pub mod playlist_review;
pub mod text;
pub mod util;

pub use artist::{artist_parts, normalize_artist};
pub use error::{CoreError, Result};
pub use fs_time::{
    apply_file_times, capture_file_times, now_unix_ms, now_unix_secs, restore_file_times,
    FileTimestamp,
};
pub use matcher::{
    auto_write_pick, auto_write_pick_with_threshold, best_match_is_recommended, confidence,
    duration_similarity, is_auto_write_eligible, is_auto_write_eligible_with_threshold,
    merge_missing_fields, provider_limits, score_and_sort, score_candidate, score_components,
    scored, ScoreComponents, AUTO_WRITE_THRESHOLD_PCT, DURATION_TOLERANCE_MS, FILLABLE_FIELDS,
    MERGE_MIN_CONFIDENCE, RECOMMENDED_THRESHOLD, WEIGHT_ALBUM, WEIGHT_ARTIST, WEIGHT_DURATION,
    WEIGHT_TITLE,
};
pub use models::{FileInfo, LyricsStatus, MatchCandidate, Provider, SyncRunStatus, TrackStatus};
pub use playlist_review::{
    classify_track, exceeds_threshold, reconcile_playlist, summarize_tracks, M3uEntryInput,
    ManifestTrackInput, PlaylistCounters, ReconciledEntry, RemoteTrackInput, ReviewState,
    TrackClassification, TrackReviewInput, TrackState,
};
pub use text::{
    normalize_track_title, round_confidence, round_decimal, string_similarity, token_sort,
    token_sort_ratio,
};
pub use util::{format_duration_ms, format_duration_seconds};
