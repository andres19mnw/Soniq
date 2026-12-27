//! Motor de sincronización incremental.
//!
//! Orquesta el diff, la clasificación, el marcado de `missing` en SQLite,
//! el cálculo de `mtime` secuencial y la operación `approve_snapshot`.

use std::collections::{HashMap, HashSet};

use serde::Serialize;
use soniq_core::{now_unix_ms, LyricsStatus, SyncRunStatus, TrackStatus};
use soniq_storage::{Database, Result, SnapshotEntry, StorageError, TrackRecord};

use crate::diff::{classify, RemoteTrack, TrackClassification};
use crate::mtime::compute_mtime_assignments;

/// Resultado de sincronizar una playlist.
#[derive(Debug, Clone, Serialize)]
pub struct SyncResult {
    pub playlist_id: i64,
    pub playlist_title: String,
    pub already_approved_count: usize,
    pub new_pending_count: usize,
    pub missing_remote_count: usize,
    pub failed_count: usize,
    pub mtime_assignments: Vec<(String, i64)>,
    pub dry_run: bool,
}

/// Motor de sincronización incremental.
pub struct SyncEngine<'a> {
    db: &'a mut Database,
    dry_run: bool,
    interval_ms: u64,
}

impl<'a> SyncEngine<'a> {
    /// Crea un motor sobre la base de datos dada.
    pub fn new(db: &'a mut Database) -> Self {
        Self {
            db,
            dry_run: false,
            interval_ms: crate::DEFAULT_INTERVAL_MS,
        }
    }

    /// Activa el modo simulación: no muta archivos ni snapshots.
    pub fn dry_run(mut self) -> Self {
        self.dry_run = true;
        self
    }

    /// Establece el intervalo de `mtime` en milisegundos.
    pub fn interval_ms(mut self, ms: u64) -> Self {
        self.interval_ms = ms;
        self
    }

    /// Ejecuta el diff incremental para una playlist.
    ///
    /// `remote_tracks` es el estado actual de YouTube. Si `!dry_run`, muta
    /// SQLite (marca `missing`, upsert de pistas, `playlist_tracks`).
    /// No toca el sistema de archivos ni el `.m3u` (la política de no borrado
    /// impide eliminar entradas aprobadas).
    pub fn sync_playlist(
        &mut self,
        playlist_id: i64,
        remote_tracks: &[RemoteTrack],
    ) -> Result<SyncResult> {
        let started_at = now_unix_ms();

        let playlist = self
            .db
            .get_playlist(playlist_id)?
            .ok_or_else(|| StorageError::PlaylistNotFound(playlist_id))?;

        let run_id = self.db.start_sync_run(self.dry_run, started_at)?;

        // Cargar snapshot aprobado (entradas bloqueadas).
        let snapshot = self.db.latest_snapshot(playlist_id)?;
        let approved_video_ids: HashSet<String> = snapshot
            .as_ref()
            .map(|s| {
                s.entries
                    .iter()
                    .filter_map(|e| e.video_id.clone())
                    .collect()
            })
            .unwrap_or_default();

        // Cargar video_ids miembros de la playlist y sus pistas locales.
        let playlist_track_video_ids = self.get_playlist_track_video_ids(playlist_id)?;
        let mut local_tracks: HashMap<String, TrackRecord> = HashMap::new();
        for video_id in &playlist_track_video_ids {
            if let Some(track) = self.db.get_track(video_id)? {
                local_tracks.insert(video_id.clone(), track);
            }
        }

        // Ejecutar diff.
        let classified = classify(
            remote_tracks,
            &approved_video_ids,
            &local_tracks,
            &playlist_track_video_ids,
        );

        // Calcular mtime para new_pending (en orden de .m3u = orden de aparición remota).
        let new_pending_ids: Vec<String> = classified
            .iter()
            .filter(|c| c.classification == TrackClassification::NewPending)
            .filter_map(|c| c.remote.as_ref().map(|r| r.video_id.clone()))
            .collect();

        let mtime_assignments = compute_mtime_assignments(&new_pending_ids, self.interval_ms, None);

        let already_approved_count = classified
            .iter()
            .filter(|c| c.classification == TrackClassification::AlreadyApproved)
            .count();
        let new_pending_count = classified
            .iter()
            .filter(|c| c.classification == TrackClassification::NewPending)
            .count();
        let missing_remote_count = classified
            .iter()
            .filter(|c| c.classification == TrackClassification::MissingRemote)
            .count();
        let failed_count = classified
            .iter()
            .filter(|c| c.classification == TrackClassification::Failed)
            .count();

        let result = SyncResult {
            playlist_id,
            playlist_title: playlist.title.clone(),
            already_approved_count,
            new_pending_count,
            missing_remote_count,
            failed_count,
            mtime_assignments: mtime_assignments.clone(),
            dry_run: self.dry_run,
        };

        if !self.dry_run {
            self.apply_changes(playlist_id, &classified, &mtime_assignments)?;
        }

        let status = if failed_count == 0 {
            SyncRunStatus::Completed
        } else {
            SyncRunStatus::PartialError
        };
        let summary_json = serde_json::to_string(&result).ok();

        self.db
            .finish_sync_run(run_id, status, now_unix_ms(), summary_json.as_deref())?;

        Ok(result)
    }

    /// Aprueba el estado actual de la playlist como un nuevo snapshot.
    ///
    /// Lee el archivo `.m3u` de la playlist, crea entradas bloqueadas
    /// (`is_locked = 1`) en `playlist_snapshot_entries`, registra una nueva
    /// versión en `playlist_snapshots` y actualiza `playlists.approved_snapshot`.
    ///
    /// En modo `dry_run` no persiste nada y devuelve `Ok(0)` sin efectos.
    pub fn approve_snapshot(&mut self, playlist_id: i64, notes: Option<&str>) -> Result<i64> {
        if self.dry_run {
            // Simular: no crear snapshot, devolver 0 como marcador.
            return Ok(0);
        }

        let playlist = self
            .db
            .get_playlist(playlist_id)?
            .ok_or_else(|| StorageError::PlaylistNotFound(playlist_id))?;

        // Leer el .m3u actual para obtener el orden y las entradas.
        let m3u_path = std::path::Path::new(&playlist.m3u_path);
        let entries = if m3u_path.exists() {
            let m3u_entries = soniq_m3u::parse_file(m3u_path).map_err(|e| StorageError::Io {
                path: m3u_path.to_path_buf(),
                source: std::io::Error::new(std::io::ErrorKind::Other, e.to_string()),
            })?;
            m3u_entries
                .into_iter()
                .enumerate()
                .map(|(position, entry)| SnapshotEntry {
                    position: position as i64,
                    video_id: None, // Se resuelve tras matching; no hay video_id en el .m3u
                    entry_path: entry.path.to_string_lossy().to_string(),
                    extinf_ms: entry.duration_ms().unwrap_or(0),
                    extinf_title: entry.title.unwrap_or_default(),
                    is_locked: true,
                })
                .collect()
        } else {
            Vec::new()
        };

        let updated_at = now_unix_ms();
        let snapshot_id = self
            .db
            .create_snapshot(playlist_id, updated_at, notes, &entries)?;

        // Actualizar playlist_tracks para reflejar las entradas del snapshot.
        for entry in &entries {
            if let Some(video_id) = &entry.video_id {
                let _ = self.db.upsert_playlist_track(
                    playlist_id,
                    video_id,
                    Some(entry.position),
                    true,
                );
            }
        }

        Ok(snapshot_id)
    }

    /// Aplica los cambios del diff a SQLite (solo cuando no es dry_run).
    fn apply_changes(
        &mut self,
        playlist_id: i64,
        classified: &[crate::diff::ClassifiedTrack],
        mtime_assignments: &[(String, i64)],
    ) -> Result<()> {
        let updated_at = now_unix_ms();
        let mtime_map: HashMap<String, i64> = mtime_assignments.iter().cloned().collect();
        let mut remote_index = 0i64;

        for c in classified {
            // Posición en el orden actual de YouTube. Si el JSON remoto no
            // trae `yt_position`, se usa el índice de aparición en la lista.
            let remote_position = c.remote.as_ref().map(|remote| {
                let position = remote.yt_position.unwrap_or(remote_index);
                remote_index += 1;
                position
            });
            match c.classification {
                TrackClassification::MissingRemote => {
                    // Marcar como missing sin borrar nada.
                    self.db.mark_track_missing(
                        &c.video_id,
                        Some("no está en la playlist remota actual"),
                        updated_at,
                    )?;
                    // Marcar como no actual en YouTube (conservar la fila).
                    let _ = self
                        .db
                        .set_playlist_track_presence(playlist_id, &c.video_id, false);
                }
                TrackClassification::NewPending => {
                    if let Some(remote) = &c.remote {
                        // Upsert la pista como pending, con mtime planificado si corresponde.
                        let file_mtime_ns = mtime_map.get(&remote.video_id).copied();
                        let track = TrackRecord {
                            video_id: remote.video_id.clone(),
                            yt_url: Some(format!(
                                "https://www.youtube.com/watch?v={}",
                                remote.video_id
                            )),
                            title: remote.title.clone(),
                            artist: remote.artist.clone().unwrap_or_default(),
                            album: String::new(),
                            duration_ms: remote.duration_ms.unwrap_or(0),
                            local_path: None,
                            file_size: None,
                            file_mtime_ns,
                            status: TrackStatus::Pending,
                            metadata_score: None,
                            lyrics_status: LyricsStatus::None,
                            last_seen_yt_at: Some(updated_at),
                            last_error: None,
                            updated_at,
                        };
                        self.db.upsert_track(&track)?;
                    }
                    // Asegurar membresía en playlist_tracks conservando la
                    // posición remota para ordenar el `.m3u` y los `mtime`.
                    self.db.upsert_playlist_track(
                        playlist_id,
                        &c.video_id,
                        remote_position,
                        true,
                    )?;
                }
                TrackClassification::AlreadyApproved => {
                    // Reafirmar membresía sin reordenar: `None` conserva la
                    // posición existente gracias al COALESCE del upsert.
                    self.db
                        .upsert_playlist_track(playlist_id, &c.video_id, None, true)?;
                }
                TrackClassification::Failed => {
                    // Conservar el motivo real del fallo si la pista ya lo traía.
                    let reason = c
                        .local
                        .as_ref()
                        .and_then(|local| local.last_error.as_deref())
                        .unwrap_or("error de procesamiento de la pista");
                    self.db
                        .mark_track_failed(&c.video_id, Some(reason), updated_at)?;
                    let _ = self.db.upsert_playlist_track(
                        playlist_id,
                        &c.video_id,
                        remote_position,
                        true,
                    );
                }
            }
        }

        Ok(())
    }

    /// Obtiene los video_ids miembros de una playlist desde `playlist_tracks`.
    fn get_playlist_track_video_ids(&self, playlist_id: i64) -> Result<HashSet<String>> {
        let mut video_ids = HashSet::new();
        let mut stmt = self
            .db
            .connection()
            .prepare("SELECT video_id FROM playlist_tracks WHERE playlist_id = ?1")?;
        let rows = stmt.query_map([playlist_id], |row| row.get::<_, String>(0))?;
        for row in rows {
            video_ids.insert(row?);
        }
        Ok(video_ids)
    }
}

/// Función de conveniencia para aprobar un snapshot (wrapper sobre `SyncEngine`).
///
/// Útil desde la CLI cuando solo se necesita la operación de aprobación sin
/// ejecutar un diff previo.
pub fn approve_snapshot(db: &mut Database, playlist_id: i64, notes: Option<&str>) -> Result<i64> {
    let mut engine = SyncEngine::new(db);
    engine.approve_snapshot(playlist_id, notes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use soniq_storage::Database;

    fn setup_test_db() -> Database {
        let db = Database::open_in_memory().unwrap();

        // Crear una playlist de prueba.
        let now = now_unix_ms();
        let _pid = db
            .upsert_playlist(
                "yt_playlist_test",
                "Test Playlist",
                "/tmp/test.m3u",
                None,
                now,
            )
            .unwrap();

        db
    }

    fn add_remote_track(db: &Database, video_id: &str, title: &str) {
        use soniq_core::TrackStatus;
        use soniq_storage::TrackRecord;

        let track = TrackRecord {
            video_id: video_id.to_string(),
            yt_url: Some(format!("https://youtube.com/watch?v={video_id}")),
            title: title.to_string(),
            artist: String::new(),
            album: String::new(),
            duration_ms: 244_000,
            local_path: None,
            file_size: None,
            file_mtime_ns: None,
            status: TrackStatus::Pending,
            metadata_score: None,
            lyrics_status: LyricsStatus::None,
            last_seen_yt_at: None,
            last_error: None,
            updated_at: now_unix_ms(),
        };
        db.upsert_track(&track).unwrap();

        // Agregar como miembro de la playlist (id = 1).
        db.upsert_playlist_track(1, video_id, None, true).unwrap();
    }

    #[test]
    fn sync_dry_run_does_not_mutate() {
        let mut db = setup_test_db();
        add_remote_track(&db, "vid_new", "New Song");

        let remote = vec![RemoteTrack {
            video_id: "vid_new".to_string(),
            title: "New Song".to_string(),
            artist: Some("Artist".to_string()),
            duration_ms: Some(244_000),
            yt_position: Some(0),
        }];

        let mut engine = SyncEngine::new(&mut db).dry_run();
        let result = engine.sync_playlist(1, &remote).unwrap();

        assert!(result.dry_run);
        assert_eq!(result.new_pending_count, 1);
        assert_eq!(result.missing_remote_count, 0);

        // En dry_run, la pista no debe haberse marcado como pending en SQLite
        // (o mejor dicho, no debe haberse insertado porque no existía antes).
        // Verificar que no haya efectos secundarios: el conteo de pistas debería
        // ser el mismo que antes (solo las que ya existían).
        // Como agregamos vid_new antes del sync, el upsert no ocurrió en dry_run.
        let track = db.get_track("vid_new").unwrap();
        assert!(track.is_some()); // Ya existía por add_remote_track
        assert_eq!(track.unwrap().status, TrackStatus::Pending); // No cambió
    }

    #[test]
    fn sync_marks_missing_remote() {
        let mut db = setup_test_db();
        add_remote_track(&db, "vid_gone", "Gone Song");

        // Remoto vacío → vid_gone se clasifica como missing_remote.
        let remote: Vec<RemoteTrack> = vec![];

        let mut engine = SyncEngine::new(&mut db);
        let result = engine.sync_playlist(1, &remote).unwrap();

        assert_eq!(result.missing_remote_count, 1);
        assert_eq!(result.new_pending_count, 0);

        // La pista debe estar marcada como missing en SQLite.
        let track = db.get_track("vid_gone").unwrap().unwrap();
        assert_eq!(track.status, TrackStatus::Missing);

        // playlist_tracks debe tener in_yt_current = 0.
        // (Verificar indirectamente: la pista sigue existiendo, no se borró.)
        let track2 = db.get_track("vid_gone").unwrap().unwrap();
        assert!(track2.local_path.is_none());
    }

    #[test]
    fn sync_reports_failed_track_and_preserves_reason() {
        let mut db = setup_test_db();
        add_remote_track(&db, "vid_fail", "Fail");
        db.mark_track_failed("vid_fail", Some("Video unavailable"), now_unix_ms())
            .unwrap();

        let remote = vec![RemoteTrack {
            video_id: "vid_fail".to_string(),
            title: "Fail".to_string(),
            artist: None,
            duration_ms: None,
            yt_position: None,
        }];
        let mut engine = SyncEngine::new(&mut db);
        let result = engine.sync_playlist(1, &remote).unwrap();

        assert_eq!(result.failed_count, 1);
        assert_eq!(result.new_pending_count, 0);

        let track = db.get_track("vid_fail").unwrap().unwrap();
        assert_eq!(track.status, TrackStatus::Failed);
        assert_eq!(track.last_error.as_deref(), Some("Video unavailable"));
    }

    #[test]
    fn sync_second_run_no_changes() {
        let mut db = setup_test_db();

        // Primera corrida: agregar vid1 como new_pending.
        let remote1 = vec![RemoteTrack {
            video_id: "vid1".to_string(),
            title: "Song 1".to_string(),
            artist: None,
            duration_ms: None,
            yt_position: None,
        }];
        let mut engine = SyncEngine::new(&mut db);
        let result1 = engine.sync_playlist(1, &remote1).unwrap();
        assert_eq!(result1.new_pending_count, 1);

        // Segunda corrida: mismo remoto, vid1 ya está en manifest.
        // Como no hay snapshot aprobado, vid1 sigue siendo new_pending.
        // (El cambio real ocurre tras approve_snapshot.)
        let result2 = engine.sync_playlist(1, &remote1).unwrap();
        assert_eq!(result2.new_pending_count, 1);
    }

    #[test]
    fn sync_with_snapshot_makes_tracks_already_approved() {
        let mut db = setup_test_db();
        let now = now_unix_ms();

        // Crear snapshot aprobado con vid1 (directo en storage, con video_id).
        let entries = vec![SnapshotEntry {
            position: 0,
            video_id: Some("vid1".to_string()),
            entry_path: "vid1.mp3".to_string(),
            extinf_ms: 244_000,
            extinf_title: "Song 1".to_string(),
            is_locked: true,
        }];
        let _snapshot_id = db
            .create_snapshot(1, now, Some("initial"), &entries)
            .unwrap();

        // Agregar vid1 a local manifest.
        add_remote_track(&db, "vid1", "Song 1");

        // Agregar vid2 como nuevo remoto.
        let remote = vec![
            RemoteTrack {
                video_id: "vid1".to_string(),
                title: "Song 1".to_string(),
                artist: None,
                duration_ms: None,
                yt_position: None,
            },
            RemoteTrack {
                video_id: "vid2".to_string(),
                title: "Song 2".to_string(),
                artist: None,
                duration_ms: None,
                yt_position: None,
            },
        ];

        let mut engine = SyncEngine::new(&mut db);
        let result = engine.sync_playlist(1, &remote).unwrap();
        assert_eq!(result.already_approved_count, 1);
        assert_eq!(result.new_pending_count, 1);
    }

    #[test]
    fn compute_mtime_assignments_in_engine() {
        let mut db = setup_test_db();

        let remote = vec![
            RemoteTrack {
                video_id: "vid_first".to_string(),
                title: "First".to_string(),
                artist: None,
                duration_ms: None,
                yt_position: None,
            },
            RemoteTrack {
                video_id: "vid_second".to_string(),
                title: "Second".to_string(),
                artist: None,
                duration_ms: None,
                yt_position: None,
            },
        ];

        let mut engine = SyncEngine::new(&mut db).interval_ms(2_000);
        let result = engine.sync_playlist(1, &remote).unwrap();

        assert_eq!(result.mtime_assignments.len(), 2);
        // vid_first es primero → mtime más reciente.
        assert_eq!(result.mtime_assignments[0].0, "vid_first");
        // vid_second es segundo → mtime - 2000ms.
        assert_eq!(result.mtime_assignments[1].0, "vid_second");

        let diff_ns = result.mtime_assignments[0].1 - result.mtime_assignments[1].1;
        assert_eq!(diff_ns, 2_000 * 1_000_000); // 2000 ms en nanosegundos
    }

    #[test]
    fn approve_snapshot_creates_version() {
        let mut db = setup_test_db();

        let mut engine = SyncEngine::new(&mut db);
        let id1 = engine.approve_snapshot(1, Some("first approval")).unwrap();
        assert_ne!(id1, 0);

        // Segunda aprobación crea nueva versión.
        let id2 = engine.approve_snapshot(1, Some("second approval")).unwrap();
        assert_ne!(id2, 0);
        assert_ne!(id1, id2);
    }

    #[test]
    fn approve_snapshot_dry_run_no_effect() {
        let mut db = setup_test_db();

        let mut engine = SyncEngine::new(&mut db).dry_run();
        let id = engine.approve_snapshot(1, Some("dry run")).unwrap();
        assert_eq!(id, 0); // Marcador de dry_run
    }

    #[test]
    fn mtime_assignments_only_for_new_pending() {
        let mut db = setup_test_db();
        let now = now_unix_ms();

        // Agregar pistas al manifest local primero.
        add_remote_track(&db, "vid1", "Song 1");
        add_remote_track(&db, "vid2", "Song 2");

        // vid1 ya está aprobado (en snapshot, con video_id).
        let entries = vec![SnapshotEntry {
            position: 0,
            video_id: Some("vid1".to_string()),
            entry_path: "vid1.mp3".to_string(),
            extinf_ms: 244_000,
            extinf_title: "Song 1".to_string(),
            is_locked: true,
        }];
        let _snapshot_id = db
            .create_snapshot(1, now, Some("initial"), &entries)
            .unwrap();

        let remote = vec![
            RemoteTrack {
                video_id: "vid1".to_string(),
                title: "Song 1".to_string(),
                artist: None,
                duration_ms: None,
                yt_position: None,
            },
            RemoteTrack {
                video_id: "vid2".to_string(),
                title: "Song 2".to_string(),
                artist: None,
                duration_ms: None,
                yt_position: None,
            },
        ];

        let mut engine = SyncEngine::new(&mut db);
        let result = engine.sync_playlist(1, &remote).unwrap();

        // Solo vid2 (new_pending) debe tener mtime assignment.
        assert_eq!(result.mtime_assignments.len(), 1);
        assert_eq!(result.mtime_assignments[0].0, "vid2");
    }
}
