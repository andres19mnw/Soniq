//! APIs de revisión/aprobación, membresía real del `.m3u` y configuración de
//! playlist introducidas por la Etapa 9 rediseñada.

use rusqlite::{params, OptionalExtension, Row};

use soniq_core::ReviewState;

use crate::models::PlaylistTrackRecord;
use crate::{invalid_value, Database, Result};

const MEMBER_COLUMNS: &str = "playlist_id, video_id, yt_position, in_yt_current, in_m3u, \
                              m3u_position, review_state, approved_at";

fn member_from_row(row: &Row<'_>) -> rusqlite::Result<PlaylistTrackRecord> {
    let review_state: String = row.get("review_state")?;
    Ok(PlaylistTrackRecord {
        playlist_id: row.get("playlist_id")?,
        video_id: row.get("video_id")?,
        yt_position: row.get("yt_position")?,
        in_yt_current: row.get::<_, i64>("in_yt_current")? != 0,
        in_m3u: row.get::<_, i64>("in_m3u")? != 0,
        m3u_position: row.get("m3u_position")?,
        review_state: review_state
            .parse::<ReviewState>()
            .map_err(|_| invalid_value("review_state", &review_state))?,
        approved_at: row.get("approved_at")?,
    })
}

impl Database {
    /// Actualiza la configuración editable de una playlist (título, URL de
    /// YouTube, carpeta vinculada y ruta del `.m3u`).
    ///
    /// `youtube_url` y `linked_folder` con `None` limpian el valor.
    pub fn update_playlist_configuration(
        &self,
        playlist_id: i64,
        title: &str,
        youtube_url: Option<&str>,
        linked_folder: Option<&str>,
        m3u_path: &str,
        updated_at: i64,
    ) -> Result<bool> {
        let changed = self.connection().execute(
            "UPDATE playlists SET title = ?2, youtube_url = ?3, linked_folder = ?4, \
                                  m3u_path = ?5, updated_at = ?6 \
             WHERE id = ?1",
            params![
                playlist_id,
                title,
                youtube_url,
                linked_folder,
                m3u_path,
                updated_at
            ],
        )?;
        Ok(changed > 0)
    }

    /// Guarda de forma transaccional la configuración editable de una
    /// playlist: actualiza `source_key` (derivado del `.m3u`), la fila de
    /// `playlists` y la URL espejo en `app_settings`.
    ///
    /// Falla si otro registro ya usa el mismo `.m3u` (`source_key`), sin
    /// modificar nada.
    pub fn save_playlist_configuration(
        &mut self,
        playlist_id: i64,
        title: &str,
        youtube_url: Option<&str>,
        linked_folder: Option<&str>,
        m3u_path: &str,
        updated_at: i64,
    ) -> Result<bool> {
        let source_key = crate::normalize_path_key(m3u_path);
        let tx = self.connection_mut().transaction()?;
        let conflict: Option<(i64, String)> = tx
            .query_row(
                "SELECT id, title FROM playlists WHERE source_key = ?1 AND id <> ?2",
                params![source_key, playlist_id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        if let Some((_, existing_title)) = conflict {
            return Err(crate::StorageError::PlaylistM3uConflict {
                title: existing_title,
            });
        }
        let changed = tx.execute(
            "UPDATE playlists SET source_key = ?2, title = ?3, youtube_url = ?4, \
                                  linked_folder = ?5, m3u_path = ?6, updated_at = ?7 \
             WHERE id = ?1",
            params![
                playlist_id,
                source_key,
                title,
                youtube_url,
                linked_folder,
                m3u_path,
                updated_at
            ],
        )?;
        if changed > 0 {
            let setting_key = format!("app.playlist.{playlist_id}.youtube_url");
            match youtube_url.map(str::trim).filter(|url| !url.is_empty()) {
                Some(url) => {
                    tx.execute(
                        "INSERT INTO app_settings (key, value) VALUES (?1, ?2) \
                         ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                        params![setting_key, url],
                    )?;
                }
                None => {
                    tx.execute(
                        "DELETE FROM app_settings WHERE key = ?1",
                        params![setting_key],
                    )?;
                }
            }
        }
        tx.commit()?;
        Ok(changed > 0)
    }

    /// Fija (o limpia con `None`) la URL de YouTube de una playlist.
    pub fn set_playlist_youtube_url(
        &self,
        playlist_id: i64,
        youtube_url: Option<&str>,
        updated_at: i64,
    ) -> Result<bool> {
        let changed = self.connection().execute(
            "UPDATE playlists SET youtube_url = ?2, updated_at = ?3 WHERE id = ?1",
            params![playlist_id, youtube_url, updated_at],
        )?;
        Ok(changed > 0)
    }

    /// Lista las membresías de una playlist con su estado de revisión.
    pub fn list_playlist_members(&self, playlist_id: i64) -> Result<Vec<PlaylistTrackRecord>> {
        let sql = format!(
            "SELECT {MEMBER_COLUMNS} FROM playlist_tracks WHERE playlist_id = ?1 \
             ORDER BY m3u_position IS NULL, m3u_position ASC, yt_position IS NULL, yt_position ASC, video_id ASC"
        );
        let mut statement = self.connection().prepare(&sql)?;
        let rows = statement.query_map([playlist_id], member_from_row)?;
        let mut members = Vec::new();
        for row in rows {
            members.push(row?);
        }
        Ok(members)
    }

    /// Obtiene una membresía concreta.
    pub fn get_playlist_member(
        &self,
        playlist_id: i64,
        video_id: &str,
    ) -> Result<Option<PlaylistTrackRecord>> {
        let sql = format!(
            "SELECT {MEMBER_COLUMNS} FROM playlist_tracks WHERE playlist_id = ?1 AND video_id = ?2"
        );
        Ok(self
            .connection()
            .query_row(&sql, params![playlist_id, video_id], member_from_row)
            .optional()?)
    }

    /// Actualiza si la pista está en el `.m3u` y su posición real en el archivo.
    pub fn set_playlist_member_m3u(
        &self,
        playlist_id: i64,
        video_id: &str,
        in_m3u: bool,
        m3u_position: Option<i64>,
    ) -> Result<bool> {
        let changed = self.connection().execute(
            "UPDATE playlist_tracks SET in_m3u = ?3, m3u_position = ?4 \
             WHERE playlist_id = ?1 AND video_id = ?2",
            params![playlist_id, video_id, in_m3u as i64, m3u_position],
        )?;
        Ok(changed > 0)
    }

    /// Persiste el estado de revisión de una membresía.
    ///
    /// Pasar `ReviewState::Approved` debe acompañarse de `approved_at = Some(..)`;
    /// cualquier otro estado limpia `approved_at` si se pasa `None`.
    pub fn set_playlist_member_review_state(
        &self,
        playlist_id: i64,
        video_id: &str,
        review_state: ReviewState,
        approved_at: Option<i64>,
    ) -> Result<bool> {
        let changed = self.connection().execute(
            "UPDATE playlist_tracks SET review_state = ?3, approved_at = ?4 \
             WHERE playlist_id = ?1 AND video_id = ?2",
            params![
                playlist_id,
                video_id,
                review_state.as_str(),
                approved_at
            ],
        )?;
        Ok(changed > 0)
    }

    /// Aprueba manualmente una pista de la playlist (sale de pendientes).
    ///
    /// No crea ni modifica el snapshot de orden; esa acción es independiente.
    pub fn approve_playlist_member(
        &self,
        playlist_id: i64,
        video_id: &str,
        approved_at: i64,
    ) -> Result<bool> {
        self.set_playlist_member_review_state(
            playlist_id,
            video_id,
            ReviewState::Approved,
            Some(approved_at),
        )
    }

    /// Umbral de revisión en porcentaje leído de la configuración de Ajustes.
    ///
    /// Usa `MetadataSettings.auto_write_threshold` (respaldado por
    /// `app.match_threshold`); nunca un valor hardcodeado.
    pub fn review_threshold_pct(&self) -> Result<f64> {
        Ok(crate::load_metadata_settings(self)?.auto_write_threshold as f64)
    }

    /// Guarda resolución de portada y proveedores de letra/metadatos de una pista.
    ///
    /// Los valores `None` conservan el dato previo (no se borran con vacíos).
    pub fn save_track_artifacts(
        &self,
        video_id: &str,
        cover_width: Option<i64>,
        cover_height: Option<i64>,
        lyrics_provider: Option<&str>,
        metadata_provider: Option<&str>,
    ) -> Result<bool> {
        let changed = self.connection().execute(
            "UPDATE tracks SET \
                 cover_width = COALESCE(?2, cover_width), \
                 cover_height = COALESCE(?3, cover_height), \
                 lyrics_provider = COALESCE(?4, lyrics_provider), \
                 metadata_provider = COALESCE(?5, metadata_provider) \
             WHERE video_id = ?1",
            params![
                video_id,
                cover_width,
                cover_height,
                lyrics_provider,
                metadata_provider
            ],
        )?;
        Ok(changed > 0)
    }
}
