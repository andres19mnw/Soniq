//! Lógica pura de revisión/aprobación de pistas y reconciliación de playlists.
//!
//! Este módulo no hace I/O: recibe hechos ya calculados (presencia en `.m3u`,
//! archivo local, YouTube, score, banderas) y deriva:
//! - el estado visible de cada pista ([`TrackState`]);
//! - los contadores agregados de una playlist ([`PlaylistCounters`]);
//! - la reconciliación `.m3u` ↔ manifiesto ↔ YouTube ([`reconcile_playlist`]).
//!
//! Regla de umbral: se aprueba automáticamente solo si
//! `metadata_score * 100 > threshold_pct` (estrictamente mayor). El umbral
//! **siempre lo aporta el llamador desde la configuración de Ajustes**
//! (`MetadataSettings.auto_write_threshold` / `app.match_threshold`); aquí no
//! hay ningún umbral fijo.

use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

use crate::error::CoreError;
use crate::matcher::DURATION_TOLERANCE_MS;
use crate::text::normalize_track_title;

/// Estado persistido de revisión de una pista dentro de una playlist.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReviewState {
    /// Sin aprobación manual: aplica la regla automática por umbral.
    #[default]
    Auto,
    /// Archivo local con metadatos por debajo del umbral; requiere revisión.
    PendingReview,
    /// Pista local / sin correspondencia en YouTube; espera aprobación manual.
    PendingApproval,
    /// Aprobada explícitamente por el usuario.
    Approved,
}

impl ReviewState {
    /// Representación persistida en SQLite.
    pub fn as_str(self) -> &'static str {
        match self {
            ReviewState::Auto => "auto",
            ReviewState::PendingReview => "pending_review",
            ReviewState::PendingApproval => "pending_approval",
            ReviewState::Approved => "approved",
        }
    }
}

impl fmt::Display for ReviewState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for ReviewState {
    type Err = CoreError;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value {
            "auto" => Ok(ReviewState::Auto),
            "pending_review" => Ok(ReviewState::PendingReview),
            "pending_approval" => Ok(ReviewState::PendingApproval),
            "approved" => Ok(ReviewState::Approved),
            other => Err(CoreError::InvalidEnum {
                kind: "review_state",
                value: other.to_string(),
            }),
        }
    }
}

/// Estado visible de una pista en la tabla/contadores de la playlist.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TrackState {
    /// Falló la descarga o el etiquetado tras agotar reintentos.
    Failed,
    /// Está en YouTube pero aún no hay archivo local.
    PendingDownload,
    /// Archivo local con metadatos bajo el umbral, sin aprobar manualmente.
    PendingReview,
    /// En disco/`.m3u` pero no en YouTube (o sin `videoId`), sin aprobar.
    PendingApproval,
    /// Dentro del umbral (auto) o aprobada manualmente.
    Approved,
}

impl TrackState {
    /// Representación estable para logs/tests.
    pub fn as_str(self) -> &'static str {
        match self {
            TrackState::Failed => "failed",
            TrackState::PendingDownload => "pending_download",
            TrackState::PendingReview => "pending_review",
            TrackState::PendingApproval => "pending_approval",
            TrackState::Approved => "approved",
        }
    }
}

impl fmt::Display for TrackState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// `true` si el score (0.0..=1.0) supera estrictamente el umbral en porcentaje.
pub fn exceeds_threshold(score: Option<f64>, threshold_pct: f64) -> bool {
    score
        .map(|value| value.is_finite() && value * 100.0 > threshold_pct)
        .unwrap_or(false)
}

/// Hechos ya calculados sobre una pista para clasificarla sin I/O.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct TrackReviewInput {
    /// Existe un `videoId` resuelto para la pista.
    pub has_video_id: bool,
    /// La pista está presente en el `.m3u` actual (fuente de verdad).
    pub in_m3u: bool,
    /// El archivo local existe en disco.
    pub has_local_file: bool,
    /// La pista aparece hoy en la playlist remota de YouTube.
    pub on_youtube: bool,
    /// La pista estuvo alguna vez en YouTube (tenía `videoId`/`last_seen`).
    pub previously_on_youtube: bool,
    /// Score de metadatos normalizado (0.0..=1.0), si existe.
    pub metadata_score: Option<f64>,
    /// El último intento de descarga/etiquetado terminó en error.
    pub download_failed: bool,
    /// Estado de revisión persistido en SQLite.
    pub review_state: ReviewState,
    /// La entrada está bloqueada por el snapshot vigente.
    pub locked: bool,
    /// La pista tiene letra (sincronizada o plana).
    pub has_lyrics: bool,
    /// La pista tiene portada embebida.
    pub has_cover: bool,
}

/// Resultado de clasificar una pista.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TrackClassification {
    /// Estado principal según la prioridad de la Etapa 9.
    pub state: TrackState,
    /// Era conocida en YouTube y ya no aparece (badge de aviso).
    pub not_available_on_youtube: bool,
    /// Conocida (remota/descargada) pero aún fuera del `.m3u`.
    pub out_of_m3u: bool,
}

/// Clasifica una pista aplicando la prioridad documentada:
/// `Fallida` > `Por descargar` > `Pendiente de revisión` >
/// `Pendiente de aprobación` > `Aprobada`.
///
/// Una pista aprobada (manual o bloqueada por snapshot) que desaparece de
/// YouTube sigue siendo `Approved` y además lleva `not_available_on_youtube`.
pub fn classify_track(input: &TrackReviewInput, threshold_pct: f64) -> TrackClassification {
    let approved_effective = input.review_state == ReviewState::Approved || input.locked;
    let on_youtube = input.on_youtube && input.has_video_id;
    let not_available_on_youtube = input.previously_on_youtube && !input.on_youtube;

    let state = if input.download_failed {
        TrackState::Failed
    } else if on_youtube && !input.has_local_file {
        TrackState::PendingDownload
    } else if approved_effective {
        TrackState::Approved
    } else if on_youtube && input.has_local_file {
        if exceeds_threshold(input.metadata_score, threshold_pct) {
            TrackState::Approved
        } else {
            TrackState::PendingReview
        }
    } else if on_youtube {
        // Sigue en YouTube pero aún no hay archivo local (aunque ya esté en `.m3u`).
        TrackState::PendingDownload
    } else if input.has_local_file || input.in_m3u {
        // Archivo/.m3u sin correspondencia vigente en YouTube: espera aprobación.
        TrackState::PendingApproval
    } else {
        TrackState::PendingApproval
    };

    TrackClassification {
        state,
        not_available_on_youtube,
        out_of_m3u: !input.in_m3u,
    }
}

/// Contadores agregados de una playlist (todos clicables en la UI).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PlaylistCounters {
    pub total_in_m3u: usize,
    pub approved: usize,
    pub locked: usize,
    pub new_unapproved: usize,
    pub downloaded_added: usize,
    pub downloaded_pending_review: usize,
    pub pending_approval_local: usize,
    pub pending_download: usize,
    pub failed: usize,
    pub not_available_on_youtube: usize,
    pub without_lyrics: usize,
    pub without_cover: usize,
    pub low_precision: usize,
}

/// Calcula los contadores de una playlist a partir de sus pistas.
///
/// `without_lyrics`, `without_cover` y `low_precision` se cuentan sobre las
/// entradas presentes en el `.m3u`; `new_unapproved` son entradas del `.m3u`
/// aún no bloqueadas por snapshot.
pub fn summarize_tracks(inputs: &[TrackReviewInput], threshold_pct: f64) -> PlaylistCounters {
    let mut counters = PlaylistCounters::default();
    for input in inputs {
        let classification = classify_track(input, threshold_pct);

        if input.in_m3u {
            counters.total_in_m3u += 1;
            if !input.locked {
                counters.new_unapproved += 1;
            }
            if !input.has_lyrics {
                counters.without_lyrics += 1;
            }
            if !input.has_cover {
                counters.without_cover += 1;
            }
            if !exceeds_threshold(input.metadata_score, threshold_pct) {
                counters.low_precision += 1;
            }
        }
        if input.locked {
            counters.locked += 1;
        }
        if classification.not_available_on_youtube {
            counters.not_available_on_youtube += 1;
        }

        match classification.state {
            TrackState::Failed => counters.failed += 1,
            TrackState::PendingDownload => counters.pending_download += 1,
            TrackState::PendingReview => counters.downloaded_pending_review += 1,
            TrackState::PendingApproval => counters.pending_approval_local += 1,
            TrackState::Approved => {
                counters.approved += 1;
                if input.has_local_file && input.in_m3u {
                    counters.downloaded_added += 1;
                }
            }
        }
    }
    counters
}

/// Entrada ligera de un `.m3u` ya parseado.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct M3uEntryInput {
    pub path: String,
    pub title: String,
    pub duration_ms: i64,
}

/// Pista conocida en el manifiesto local (`tracks`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ManifestTrackInput {
    pub video_id: String,
    pub title: String,
    pub duration_ms: i64,
    pub local_path: Option<String>,
}

/// Pista devuelta por la playlist remota de YouTube.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteTrackInput {
    pub video_id: String,
    pub title: String,
    pub duration_ms: i64,
}

/// Fila reconciliada `.m3u` ↔ manifiesto ↔ YouTube.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReconciledEntry {
    /// Posición 0-based dentro del `.m3u` (`None` si solo existe en YouTube).
    pub position: Option<i64>,
    pub in_m3u: bool,
    pub entry_path: String,
    pub title: String,
    pub duration_ms: i64,
    pub video_id: Option<String>,
    pub on_youtube: bool,
    pub previously_on_youtube: bool,
}

fn normalized_path(value: &str) -> String {
    let mut normalized = value.replace('\\', "/");
    while let Some(stripped) = normalized.strip_prefix("./") {
        normalized = stripped.to_string();
    }
    normalized.trim().trim_end_matches('/').to_lowercase()
}

fn basename(value: &str) -> &str {
    value.rsplit('/').next().unwrap_or(value)
}

fn same_path(left: &str, right: &str) -> bool {
    let left = normalized_path(left);
    let right = normalized_path(right);
    if left.is_empty() || right.is_empty() {
        return false;
    }
    left == right || basename(&left) == basename(&right)
}

fn title_matches(left: &str, right: &str) -> bool {
    let left = normalize_track_title(left);
    let right = normalize_track_title(right);
    !left.is_empty() && left == right
}

fn duration_compatible(left_ms: i64, right_ms: i64) -> bool {
    if left_ms <= 0 || right_ms <= 0 {
        return true;
    }
    ((left_ms - right_ms).abs() as f64) <= DURATION_TOLERANCE_MS
}

fn remote_track<'a>(
    remote: &'a [RemoteTrackInput],
    video_id: &str,
) -> Option<&'a RemoteTrackInput> {
    remote.iter().find(|track| track.video_id == video_id)
}

fn resolve_from_manifest<'a>(
    entry: &M3uEntryInput,
    manifest: &'a [ManifestTrackInput],
) -> Option<&'a ManifestTrackInput> {
    if let Some(found) = manifest.iter().find(|track| {
        track
            .local_path
            .as_deref()
            .map(|path| same_path(path, &entry.path))
            .unwrap_or(false)
    }) {
        return Some(found);
    }
    manifest.iter().find(|track| {
        title_matches(&track.title, &entry.title)
            && duration_compatible(track.duration_ms, entry.duration_ms)
    })
}

fn resolve_from_remote<'a>(
    entry: &M3uEntryInput,
    remote: &'a [RemoteTrackInput],
) -> Option<&'a RemoteTrackInput> {
    remote.iter().find(|track| {
        title_matches(&track.title, &entry.title)
            && duration_compatible(track.duration_ms, entry.duration_ms)
    })
}

/// Reconcilia las entradas reales del `.m3u` con el manifiesto y la playlist
/// remota, devolviendo primero las filas del `.m3u` en su orden exacto y luego
/// las pistas remotas aún fuera del `.m3u`.
pub fn reconcile_playlist(
    m3u_entries: &[M3uEntryInput],
    manifest: &[ManifestTrackInput],
    remote: &[RemoteTrackInput],
) -> Vec<ReconciledEntry> {
    let mut reconciled = Vec::with_capacity(m3u_entries.len() + remote.len());
    let mut matched_remote: Vec<String> = Vec::new();

    for (index, entry) in m3u_entries.iter().enumerate() {
        let manifest_match = resolve_from_manifest(entry, manifest);
        let video_id = manifest_match
            .map(|track| track.video_id.trim().to_string())
            .filter(|id| !id.is_empty());

        let (video_id, title, duration_ms, on_youtube, previously_on_youtube) =
            if let Some(video_id) = video_id {
                let on_youtube = remote_track(remote, &video_id).is_some();
                if on_youtube {
                    matched_remote.push(video_id.clone());
                }
                let title = manifest_match
                    .map(|track| track.title.clone())
                    .filter(|title| !title.is_empty())
                    .unwrap_or_else(|| entry.title.clone());
                let duration_ms = if entry.duration_ms > 0 {
                    entry.duration_ms
                } else {
                    manifest_match.map(|track| track.duration_ms).unwrap_or(0)
                };
                (Some(video_id), title, duration_ms, on_youtube, true)
            } else if let Some(remote_match) = resolve_from_remote(entry, remote) {
                matched_remote.push(remote_match.video_id.clone());
                (
                    Some(remote_match.video_id.clone()),
                    if entry.title.is_empty() {
                        remote_match.title.clone()
                    } else {
                        entry.title.clone()
                    },
                    if entry.duration_ms > 0 {
                        entry.duration_ms
                    } else {
                        remote_match.duration_ms
                    },
                    true,
                    true,
                )
            } else {
                (
                    None,
                    entry.title.clone(),
                    entry.duration_ms,
                    false,
                    false,
                )
            };

        reconciled.push(ReconciledEntry {
            position: Some(index as i64),
            in_m3u: true,
            entry_path: entry.path.clone(),
            title,
            duration_ms,
            video_id,
            on_youtube,
            previously_on_youtube,
        });
    }

    for remote_entry in remote {
        if matched_remote
            .iter()
            .any(|video_id| video_id == &remote_entry.video_id)
        {
            continue;
        }
        reconciled.push(ReconciledEntry {
            position: None,
            in_m3u: false,
            entry_path: String::new(),
            title: remote_entry.title.clone(),
            duration_ms: remote_entry.duration_ms,
            video_id: Some(remote_entry.video_id.clone()),
            on_youtube: true,
            previously_on_youtube: true,
        });
    }

    reconciled
}

#[cfg(test)]
mod tests {
    use super::*;

    fn base_input() -> TrackReviewInput {
        TrackReviewInput::default()
    }

    #[test]
    fn review_state_roundtrips_and_rejects_unknown() {
        for state in [
            ReviewState::Auto,
            ReviewState::PendingReview,
            ReviewState::PendingApproval,
            ReviewState::Approved,
        ] {
            assert_eq!(state.as_str().parse::<ReviewState>().unwrap(), state);
        }
        assert!("otro".parse::<ReviewState>().is_err());
    }

    #[test]
    fn classification_matrix_priorities_and_strict_threshold() {
        let threshold = 80.0;

        // Fallida gana a cualquier otra señal.
        let mut failed = base_input();
        failed.has_video_id = true;
        failed.on_youtube = true;
        failed.has_local_file = true;
        failed.download_failed = true;
        failed.metadata_score = Some(0.99);
        let result = classify_track(&failed, threshold);
        assert_eq!(result.state, TrackState::Failed);
        assert!(!result.not_available_on_youtube);

        // En YouTube sin archivo local: por descargar.
        let mut pending_download = base_input();
        pending_download.has_video_id = true;
        pending_download.on_youtube = true;
        pending_download.previously_on_youtube = true;
        let result = classify_track(&pending_download, threshold);
        assert_eq!(result.state, TrackState::PendingDownload);
        assert!(result.out_of_m3u);

        // Archivo local en YouTube: 80 exacto NO aprueba; 80.01 sí.
        let mut boundary = base_input();
        boundary.has_video_id = true;
        boundary.on_youtube = true;
        boundary.previously_on_youtube = true;
        boundary.has_local_file = true;
        boundary.in_m3u = true;
        boundary.metadata_score = Some(0.80);
        let result = classify_track(&boundary, threshold);
        assert_eq!(result.state, TrackState::PendingReview);
        assert!(!result.not_available_on_youtube);

        boundary.metadata_score = Some(0.8001);
        let result = classify_track(&boundary, threshold);
        assert_eq!(result.state, TrackState::Approved);
        assert!(!result.out_of_m3u);

        // Score ausente con archivo local: pendiente de revisión.
        boundary.metadata_score = None;
        assert_eq!(
            classify_track(&boundary, threshold).state,
            TrackState::PendingReview
        );

        // Local sin correspondencia en YouTube: pendiente de aprobación.
        let mut local_only = base_input();
        local_only.has_local_file = true;
        local_only.in_m3u = true;
        local_only.metadata_score = Some(0.99);
        assert_eq!(
            classify_track(&local_only, threshold).state,
            TrackState::PendingApproval
        );

        // Aprobar manualmente la saca de pendientes aunque no esté en YouTube.
        let mut approved_local = local_only.clone();
        approved_local.review_state = ReviewState::Approved;
        let result = classify_track(&approved_local, threshold);
        assert_eq!(result.state, TrackState::Approved);
        assert!(!result.not_available_on_youtube);

        // Aprobada que desaparece de YouTube sigue Approved + aviso.
        let mut gone = boundary.clone();
        gone.metadata_score = Some(0.95);
        gone.on_youtube = false;
        gone.previously_on_youtube = true;
        gone.review_state = ReviewState::Approved;
        let result = classify_track(&gone, threshold);
        assert_eq!(result.state, TrackState::Approved);
        assert!(result.not_available_on_youtube);

        // Bloqueada por snapshot también cuenta como aprobada.
        let mut locked = local_only;
        locked.locked = true;
        assert_eq!(
            classify_track(&locked, threshold).state,
            TrackState::Approved
        );
    }

    #[test]
    fn classification_uses_caller_threshold_not_a_fixed_value() {
        let mut input = base_input();
        input.has_video_id = true;
        input.on_youtube = true;
        input.previously_on_youtube = true;
        input.has_local_file = true;
        input.in_m3u = true;
        input.metadata_score = Some(0.72);

        // Con umbral configurado al 70 %: 72 > 70 => aprobada automáticamente.
        assert_eq!(
            classify_track(&input, 70.0).state,
            TrackState::Approved
        );
        // Con umbral configurado al 72 %: 72 no es estrictamente mayor => revisión.
        assert_eq!(
            classify_track(&input, 72.0).state,
            TrackState::PendingReview
        );
    }

    #[test]
    fn counters_summarize_mixed_playlist() {
        let threshold = 80.0;
        let mut inputs = Vec::new();

        // 1) aprobada auto (> umbral), con archivo, en .m3u, bloqueada, letra y portada.
        let mut approved = base_input();
        approved.has_video_id = true;
        approved.on_youtube = true;
        approved.previously_on_youtube = true;
        approved.has_local_file = true;
        approved.in_m3u = true;
        approved.locked = true;
        approved.metadata_score = Some(0.95);
        approved.has_lyrics = true;
        approved.has_cover = true;
        inputs.push(approved);

        // 2) pendiente de revisión (<= umbral), con archivo, en .m3u, sin lock.
        let mut review = base_input();
        review.has_video_id = true;
        review.on_youtube = true;
        review.previously_on_youtube = true;
        review.has_local_file = true;
        review.in_m3u = true;
        review.metadata_score = Some(0.80);
        inputs.push(review);

        // 3) local sin YouTube, en .m3u, sin archivo? con archivo: pendiente aprobación.
        let mut local = base_input();
        local.has_local_file = true;
        local.in_m3u = true;
        local.metadata_score = Some(0.10);
        local.has_lyrics = true;
        inputs.push(local);

        // 4) aprobada que desapareció de YouTube: suma aprobada + no disponible.
        let mut missing = base_input();
        missing.has_video_id = true;
        missing.previously_on_youtube = true;
        missing.has_local_file = true;
        missing.in_m3u = true;
        missing.metadata_score = Some(0.90);
        missing.has_cover = true;
        missing.has_lyrics = true;
        missing.review_state = ReviewState::Approved;
        inputs.push(missing);

        // 5) por descargar (remota, fuera del .m3u).
        let mut pending = base_input();
        pending.has_video_id = true;
        pending.on_youtube = true;
        pending.previously_on_youtube = true;
        inputs.push(pending);

        // 6) fallida.
        let mut failed = base_input();
        failed.download_failed = true;
        failed.in_m3u = false;
        inputs.push(failed);

        let counters = summarize_tracks(&inputs, threshold);
        assert_eq!(counters.total_in_m3u, 4);
        assert_eq!(counters.locked, 1);
        assert_eq!(counters.new_unapproved, 3);
        assert_eq!(counters.approved, 2);
        assert_eq!(counters.downloaded_added, 2);
        assert_eq!(counters.downloaded_pending_review, 1);
        assert_eq!(counters.pending_approval_local, 1);
        assert_eq!(counters.pending_download, 1);
        assert_eq!(counters.failed, 1);
        assert_eq!(counters.not_available_on_youtube, 1);
        // Del .m3u: pistas 1,2,3,4. Sin letra: solo 2 => 1. Sin portada: 2 y 3 => 2.
        assert_eq!(counters.without_lyrics, 1);
        assert_eq!(counters.without_cover, 2);
        // En el .m3u, no superan estrictamente 80: pista 2 (0.80 exacto) y
        // pista 3 (0.10); 1 (0.95) y 4 (0.90) sí superan.
        assert_eq!(counters.low_precision, 2);
    }

    #[test]
    fn reconcile_matches_path_title_duration_and_appends_remote() {
        let m3u = vec![
            M3uEntryInput {
                path: "Artista - Uno.m4a".to_string(),
                title: "Uno".to_string(),
                duration_ms: 200_000,
            },
            M3uEntryInput {
                path: "sub\\Dos Ñandú.m4a".to_string(),
                title: "Dos".to_string(),
                duration_ms: 180_000,
            },
            M3uEntryInput {
                path: "LocalOnly.mp3".to_string(),
                title: "Solo Local".to_string(),
                duration_ms: 90_000,
            },
            M3uEntryInput {
                path: "FueraDeYt.m4a".to_string(),
                title: "Ya No Está".to_string(),
                duration_ms: 120_000,
            },
        ];
        let manifest = vec![
            ManifestTrackInput {
                video_id: "vid_uno".to_string(),
                title: "Uno".to_string(),
                duration_ms: 200_000,
                local_path: Some("C:/Music/Artista - Uno.m4a".to_string()),
            },
            ManifestTrackInput {
                video_id: "vid_dos".to_string(),
                title: "Dos (Remaster)".to_string(),
                duration_ms: 180_000,
                local_path: None,
            },
            ManifestTrackInput {
                video_id: "vid_gone".to_string(),
                title: "Ya No Está".to_string(),
                duration_ms: 120_000,
                local_path: Some("C:/Music/FueraDeYt.m4a".to_string()),
            },
        ];
        let remote = vec![
            RemoteTrackInput {
                video_id: "vid_uno".to_string(),
                title: "Uno".to_string(),
                duration_ms: 200_000,
            },
            RemoteTrackInput {
                video_id: "vid_dos".to_string(),
                title: "Dos".to_string(),
                duration_ms: 180_000,
            },
            RemoteTrackInput {
                video_id: "vid_new".to_string(),
                title: "Nueva 🎵".to_string(),
                duration_ms: 150_000,
            },
        ];

        let rows = reconcile_playlist(&m3u, &manifest, &remote);
        assert_eq!(rows.len(), 5);

        // 1) match por basename/ruta case-insensitive pese a separadores.
        assert_eq!(rows[0].video_id.as_deref(), Some("vid_uno"));
        assert_eq!(rows[0].position, Some(0));
        assert!(rows[0].in_m3u && rows[0].on_youtube && rows[0].previously_on_youtube);

        // 2) match por título normalizado + duración compatible (el título del
        // manifiesto difiere del de la entrada, pero la normalización exacta no;
        // aquí el fallback es remoto por título "Dos").
        assert_eq!(rows[1].video_id.as_deref(), Some("vid_dos"));
        assert!(rows[1].on_youtube);

        // 3) local sin manifiesto ni remoto: sin videoId y pendiente.
        assert_eq!(rows[2].video_id, None);
        assert_eq!(rows[2].entry_path, "LocalOnly.mp3");
        assert!(!rows[2].on_youtube);

        // 4) manifiesto con videoId que ya no está en YouTube.
        assert_eq!(rows[3].video_id.as_deref(), Some("vid_gone"));
        assert!(!rows[3].on_youtube);
        assert!(rows[3].previously_on_youtube);

        // 5) remota nueva fuera del .m3u.
        assert_eq!(rows[4].video_id.as_deref(), Some("vid_new"));
        assert_eq!(rows[4].position, None);
        assert!(!rows[4].in_m3u);
        assert!(rows[4].on_youtube);
        assert_eq!(rows[4].entry_path, "");
    }

    #[test]
    fn reconcile_title_duration_tolerance_limits_false_positives() {
        let m3u = vec![M3uEntryInput {
            path: "x.m4a".to_string(),
            title: "Canción X".to_string(),
            duration_ms: 100_000,
        }];
        let remote = vec![RemoteTrackInput {
            video_id: "vid_x".to_string(),
            title: "Cancion X".to_string(),
            duration_ms: 115_000,
        }];
        let rows = reconcile_playlist(&m3u, &[], &remote);
        // Diferencia 15 s > tolerancia 10 s: no debe emparejar.
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].video_id, None);
        assert!(!rows[0].on_youtube);
        assert_eq!(rows[1].video_id.as_deref(), Some("vid_x"));
        assert!(!rows[1].in_m3u);
    }
}
