//! Diff incremental por `videoId` y clasificación de pistas.
//!
//! Compara el estado remoto de YouTube contra el manifiesto local en SQLite
//! y el snapshot aprobado, clasificando cada pista en una de cuatro categorías.

use std::collections::{HashMap, HashSet};

use serde::{Deserialize, Serialize};
use soniq_core::TrackStatus;
use soniq_storage::TrackRecord;

/// Información de una pista remota obtenida de YouTube.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteTrack {
    pub video_id: String,
    pub title: String,
    pub artist: Option<String>,
    pub duration_ms: Option<i64>,
    pub yt_position: Option<i64>,
}

/// Clasificación de una pista tras el diff incremental.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TrackClassification {
    /// Ya está en el snapshot aprobado y sigue en YouTube: sin cambios.
    AlreadyApproved,
    /// Nueva en YouTube, no está aprobada: pendiente de descarga/etiquetado.
    NewPending,
    /// Estaba en el manifiesto/snapshot pero ya no está en YouTube.
    MissingRemote,
    /// Error al procesar la pista.
    Failed,
}

/// Resultado de clasificar una pista individual.
#[derive(Debug, Clone)]
pub struct ClassifiedTrack {
    pub video_id: String,
    pub classification: TrackClassification,
    pub remote: Option<RemoteTrack>,
    pub local: Option<TrackRecord>,
}

/// Ejecuta el diff incremental entre el estado remoto y el local.
///
/// - `remote`: pistas actuales en YouTube (video_id como clave).
/// - `approved_video_ids`: video_ids presentes en el snapshot aprobado (orden bloqueado).
/// - `local_tracks`: manifiesto local indexado por video_id.
/// - `playlist_track_video_ids`: video_ids que ya son miembros de la playlist en `playlist_tracks`.
///
/// Devuelve las clasificaciones para:
/// - cada pista remota (`AlreadyApproved` o `NewPending`);
/// - cada pista local que ya no está en YouTube (`MissingRemote`).
pub fn classify(
    remote: &[RemoteTrack],
    approved_video_ids: &HashSet<String>,
    local_tracks: &HashMap<String, TrackRecord>,
    playlist_track_video_ids: &HashSet<String>,
) -> Vec<ClassifiedTrack> {
    let mut classified: Vec<ClassifiedTrack> = Vec::new();
    let mut seen_remote = HashSet::new();

    // Clasificar pistas remotas
    for rt in remote {
        seen_remote.insert(rt.video_id.clone());
        let local_track = local_tracks.get(&rt.video_id);
        let classification = if approved_video_ids.contains(&rt.video_id) {
            TrackClassification::AlreadyApproved
        } else if local_track.is_some_and(|local| local.status == TrackStatus::Failed) {
            // Una pista que falló al descargarse/procesarse sigue en remoto y no
            // está aprobada: se reporta como `Failed` (no se re-encola como nueva).
            TrackClassification::Failed
        } else {
            TrackClassification::NewPending
        };
        classified.push(ClassifiedTrack {
            video_id: rt.video_id.clone(),
            classification,
            remote: Some(rt.clone()),
            local: local_tracks.get(&rt.video_id).cloned(),
        });
    }

    // Clasificar pistas locales que ya no están en YouTube (missing_remote)
    // Solo las que son miembros de la playlist (estaban en playlist_tracks).
    for video_id in playlist_track_video_ids {
        if !seen_remote.contains(video_id) {
            if let Some(local) = local_tracks.get(video_id) {
                classified.push(ClassifiedTrack {
                    video_id: video_id.clone(),
                    classification: TrackClassification::MissingRemote,
                    remote: None,
                    local: Some(local.clone()),
                });
            }
        }
    }

    classified
}

#[cfg(test)]
mod tests {
    use super::*;
    use soniq_core::TrackStatus;

    fn make_track(video_id: &str, title: &str) -> TrackRecord {
        TrackRecord {
            video_id: video_id.to_string(),
            yt_url: None,
            title: title.to_string(),
            artist: String::new(),
            album: String::new(),
            duration_ms: 0,
            local_path: None,
            file_size: None,
            file_mtime_ns: None,
            status: TrackStatus::Pending,
            metadata_score: None,
            lyrics_status: soniq_core::LyricsStatus::None,
            lyrics_provider: None,
            metadata_provider: None,
            cover_width: None,
            cover_height: None,
            last_seen_yt_at: None,
            last_error: None,
            updated_at: 0,
        }
    }

    #[test]
    fn classify_new_pending_when_not_in_snapshot() {
        let remote = vec![RemoteTrack {
            video_id: "vid1".to_string(),
            title: "Song 1".to_string(),
            artist: Some("Artist 1".to_string()),
            duration_ms: Some(244_000),
            yt_position: Some(0),
        }];
        let approved = HashSet::new();
        let local = HashMap::new();
        let playlist_members = HashSet::new();

        let result = classify(&remote, &approved, &local, &playlist_members);

        assert_eq!(result.len(), 1);
        assert_eq!(result[0].classification, TrackClassification::NewPending);
        assert_eq!(result[0].video_id, "vid1");
        assert!(result[0].remote.is_some());
        assert!(result[0].local.is_none());
    }

    #[test]
    fn classify_already_approved_when_in_snapshot() {
        let remote = vec![RemoteTrack {
            video_id: "vid1".to_string(),
            title: "Song 1".to_string(),
            artist: None,
            duration_ms: None,
            yt_position: None,
        }];
        let mut approved = HashSet::new();
        approved.insert("vid1".to_string());
        let local = HashMap::new();
        let playlist_members = HashSet::new();

        let result = classify(&remote, &approved, &local, &playlist_members);

        assert_eq!(result.len(), 1);
        assert_eq!(result[0].classification, TrackClassification::AlreadyApproved);
    }

    #[test]
    fn classify_missing_remote_when_local_not_in_remote() {
        let remote = vec![];
        let approved = HashSet::new();
        let mut local = HashMap::new();
        local.insert(
            "vid_old".to_string(),
            make_track("vid_old", "Old Song"),
        );
        let mut playlist_members = HashSet::new();
        playlist_members.insert("vid_old".to_string());

        let result = classify(&remote, &approved, &local, &playlist_members);

        assert_eq!(result.len(), 1);
        assert_eq!(result[0].classification, TrackClassification::MissingRemote);
        assert_eq!(result[0].video_id, "vid_old");
        assert!(result[0].remote.is_none());
        assert!(result[0].local.is_some());
    }

    #[test]
    fn classify_mixed_scenario() {
        let remote = vec![
            RemoteTrack {
                video_id: "vid_keep".to_string(),
                title: "Keep".to_string(),
                artist: None,
                duration_ms: None,
                yt_position: None,
            },
            RemoteTrack {
                video_id: "vid_new".to_string(),
                title: "New".to_string(),
                artist: None,
                duration_ms: None,
                yt_position: None,
            },
        ];
        let mut approved = HashSet::new();
        approved.insert("vid_keep".to_string());
        let mut local = HashMap::new();
        local.insert(
            "vid_keep".to_string(),
            make_track("vid_keep", "Keep"),
        );
        local.insert(
            "vid_gone".to_string(),
            make_track("vid_gone", "Gone"),
        );
        let mut playlist_members = HashSet::new();
        playlist_members.insert("vid_keep".to_string());
        playlist_members.insert("vid_new".to_string());
        playlist_members.insert("vid_gone".to_string());

        let result = classify(&remote, &approved, &local, &playlist_members);

        assert_eq!(result.len(), 3);

        let keep = result.iter().find(|c| c.video_id == "vid_keep").unwrap();
        assert_eq!(keep.classification, TrackClassification::AlreadyApproved);

        let new = result.iter().find(|c| c.video_id == "vid_new").unwrap();
        assert_eq!(new.classification, TrackClassification::NewPending);

        let gone = result.iter().find(|c| c.video_id == "vid_gone").unwrap();
        assert_eq!(gone.classification, TrackClassification::MissingRemote);
    }

    #[test]
    fn classify_failed_when_local_failed_and_still_in_remote() {
        let remote = vec![RemoteTrack {
            video_id: "vid_fail".to_string(),
            title: "Fail".to_string(),
            artist: None,
            duration_ms: None,
            yt_position: None,
        }];
        let approved = HashSet::new();
        let mut local = HashMap::new();
        let mut track = make_track("vid_fail", "Fail");
        track.status = TrackStatus::Failed;
        local.insert("vid_fail".to_string(), track);

        let result = classify(&remote, &approved, &local, &HashSet::new());

        assert_eq!(result.len(), 1);
        assert_eq!(result[0].classification, TrackClassification::Failed);
    }

    #[test]
    fn classify_local_track_not_in_playlist_is_not_missing() {
        // Una pista local que no es miembro de la playlist no se reporta como missing.
        let remote = vec![];
        let approved = HashSet::new();
        let mut local = HashMap::new();
        local.insert(
            "vid_orphan".to_string(),
            make_track("vid_orphan", "Orphan"),
        );
        let playlist_members = HashSet::new(); // vid_orphan no es miembro

        let result = classify(&remote, &approved, &local, &playlist_members);

        assert!(result.is_empty());
    }
}
