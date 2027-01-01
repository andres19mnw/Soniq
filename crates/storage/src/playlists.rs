//! Playlists, snapshots aprobados, membresía de pistas y recientes.

use std::collections::HashMap;

use rusqlite::{params, OptionalExtension, Row};

use crate::models::{PlaylistRecord, RecentPlaylist, Snapshot, SnapshotEntry, SnapshotRecord};
use crate::{Database, Result};

const PLAYLIST_COLUMNS: &str =
    "id, source_key, title, m3u_path, linked_folder, youtube_url, approved_snapshot, updated_at";

fn playlist_from_row(row: &Row<'_>) -> rusqlite::Result<PlaylistRecord> {
    Ok(PlaylistRecord {
        id: row.get("id")?,
        source_key: row.get("source_key")?,
        title: row.get("title")?,
        m3u_path: row.get("m3u_path")?,
        linked_folder: row.get("linked_folder")?,
        youtube_url: row.get("youtube_url")?,
        approved_snapshot: row.get("approved_snapshot")?,
        updated_at: row.get("updated_at")?,
    })
}

fn snapshot_from_row(row: &Row<'_>) -> rusqlite::Result<SnapshotRecord> {
    Ok(SnapshotRecord {
        id: row.get("id")?,
        playlist_id: row.get("playlist_id")?,
        version: row.get("version")?,
        approved_at: row.get("approved_at")?,
        notes: row.get("notes")?,
    })
}

fn snapshot_entry_from_row(row: &Row<'_>) -> rusqlite::Result<SnapshotEntry> {
    Ok(SnapshotEntry {
        position: row.get("position")?,
        video_id: row.get("video_id")?,
        entry_path: row.get("entry_path")?,
        extinf_ms: row.get("extinf_ms")?,
        extinf_title: row.get("extinf_title")?,
        is_locked: row.get::<_, i64>("is_locked")? != 0,
    })
}

impl Database {
    /// Inserta o actualiza una playlist por `source_key`.
    ///
    /// `linked_folder = None` conserva el valor previo (no borra vínculos).
    pub fn upsert_playlist(
        &self,
        source_key: &str,
        title: &str,
        m3u_path: &str,
        linked_folder: Option<&str>,
        updated_at: i64,
    ) -> Result<i64> {
        self.connection().execute(
            "INSERT INTO playlists (source_key, title, m3u_path, linked_folder, approved_snapshot, updated_at) \
             VALUES (?1, ?2, ?3, ?4, NULL, ?5) \
             ON CONFLICT(source_key) DO UPDATE SET \
                 title = excluded.title, \
                 m3u_path = excluded.m3u_path, \
                 linked_folder = COALESCE(excluded.linked_folder, playlists.linked_folder), \
                 updated_at = excluded.updated_at",
            params![source_key, title, m3u_path, linked_folder, updated_at],
        )?;
        let id: i64 = self.connection().query_row(
            "SELECT id FROM playlists WHERE source_key = ?1",
            [source_key],
            |row| row.get(0),
        )?;
        Ok(id)
    }

    /// Obtiene una playlist por id.
    pub fn get_playlist(&self, playlist_id: i64) -> Result<Option<PlaylistRecord>> {
        let sql = format!("SELECT {PLAYLIST_COLUMNS} FROM playlists WHERE id = ?1");
        Ok(self
            .connection()
            .query_row(&sql, [playlist_id], playlist_from_row)
            .optional()?)
    }

    /// Busca una playlist por su clave estable.
    pub fn find_playlist_by_source_key(&self, source_key: &str) -> Result<Option<PlaylistRecord>> {
        let sql = format!("SELECT {PLAYLIST_COLUMNS} FROM playlists WHERE source_key = ?1");
        Ok(self
            .connection()
            .query_row(&sql, [source_key], playlist_from_row)
            .optional()?)
    }

    /// Lista todas las playlists ordenadas por título.
    pub fn list_playlists(&self) -> Result<Vec<PlaylistRecord>> {
        let sql =
            format!("SELECT {PLAYLIST_COLUMNS} FROM playlists ORDER BY title COLLATE NOCASE ASC");
        let mut statement = self.connection().prepare(&sql)?;
        let rows = statement.query_map([], playlist_from_row)?;
        let mut playlists = Vec::new();
        for row in rows {
            playlists.push(row?);
        }
        Ok(playlists)
    }

    /// Elimina el registro de una playlist y todos sus datos dependientes de
    /// Soniq (snapshots, entradas de snapshot, membresías y la URL heredada en
    /// `app_settings`) en una sola transacción.
    ///
    /// No elimina filas de `tracks` ni archivos de audio del disco.
    pub fn delete_playlist(&mut self, playlist_id: i64) -> Result<bool> {
        let tx = self.connection_mut().transaction()?;
        let changed = tx.execute("DELETE FROM playlists WHERE id = ?1", [playlist_id])?;
        if changed > 0 {
            let setting_key = format!("app.playlist.{playlist_id}.youtube_url");
            tx.execute(
                "DELETE FROM app_settings WHERE key = ?1",
                params![setting_key],
            )?;
        }
        tx.commit()?;
        Ok(changed > 0)
    }

    /// Actualiza (o limpia con `None`) la carpeta vinculada de una playlist.
    pub fn set_linked_folder(
        &self,
        playlist_id: i64,
        linked_folder: Option<&str>,
        updated_at: i64,
    ) -> Result<bool> {
        let changed = self.connection().execute(
            "UPDATE playlists SET linked_folder = ?2, updated_at = ?3 WHERE id = ?1",
            params![playlist_id, linked_folder, updated_at],
        )?;
        Ok(changed > 0)
    }

    /// Registra la membresía de una pista en una playlist (no borra).
    pub fn upsert_playlist_track(
        &self,
        playlist_id: i64,
        video_id: &str,
        yt_position: Option<i64>,
        in_yt_current: bool,
    ) -> Result<()> {
        self.connection().execute(
            "INSERT INTO playlist_tracks (playlist_id, video_id, yt_position, in_yt_current) \
             VALUES (?1, ?2, ?3, ?4) \
             ON CONFLICT(playlist_id, video_id) DO UPDATE SET \
                 yt_position = COALESCE(excluded.yt_position, playlist_tracks.yt_position), \
                 in_yt_current = excluded.in_yt_current",
            params![playlist_id, video_id, yt_position, in_yt_current as i64],
        )?;
        Ok(())
    }

    /// Posiciones conocidas (`yt_position`) de las pistas de una playlist.
    ///
    /// Las pistas sin posición persistida se omiten. Sirve como respaldo cuando
    /// no hay un estado remoto fresco (por ejemplo al reintentar fallidas).
    pub fn playlist_track_positions(&self, playlist_id: i64) -> Result<HashMap<String, i64>> {
        let mut statement = self.connection().prepare(
            "SELECT video_id, yt_position FROM playlist_tracks \
             WHERE playlist_id = ?1 AND yt_position IS NOT NULL",
        )?;
        let rows = statement.query_map([playlist_id], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
        })?;
        let mut positions = HashMap::new();
        for row in rows {
            let (video_id, position) = row?;
            positions.insert(video_id, position);
        }
        Ok(positions)
    }

    /// Marca si una pista sigue presente en YouTube (nunca elimina la fila).
    pub fn set_playlist_track_presence(
        &self,
        playlist_id: i64,
        video_id: &str,
        in_yt_current: bool,
    ) -> Result<bool> {
        let changed = self.connection().execute(
            "UPDATE playlist_tracks SET in_yt_current = ?3 WHERE playlist_id = ?1 AND video_id = ?2",
            params![playlist_id, video_id, in_yt_current as i64],
        )?;
        Ok(changed > 0)
    }

    /// Crea un snapshot aprobado, lo marca como actual y bloquea sus entradas.
    ///
    /// El orden recibido se persiste tal cual: la aprobación es el lock.
    pub fn create_snapshot(
        &mut self,
        playlist_id: i64,
        approved_at: i64,
        notes: Option<&str>,
        entries: &[SnapshotEntry],
    ) -> Result<i64> {
        if self.get_playlist(playlist_id)?.is_none() {
            return Err(crate::StorageError::PlaylistNotFound(playlist_id));
        }

        let tx = self.connection_mut().transaction()?;
        let next_version: i64 = tx.query_row(
            "SELECT COALESCE(MAX(version), 0) + 1 FROM playlist_snapshots WHERE playlist_id = ?1",
            [playlist_id],
            |row| row.get(0),
        )?;
        tx.execute(
            "INSERT INTO playlist_snapshots (playlist_id, version, approved_at, notes) \
             VALUES (?1, ?2, ?3, ?4)",
            params![playlist_id, next_version, approved_at, notes],
        )?;
        let snapshot_id = tx.last_insert_rowid();

        for entry in entries {
            tx.execute(
                "INSERT INTO playlist_snapshot_entries \
                     (snapshot_id, position, video_id, entry_path, extinf_ms, extinf_title, is_locked) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                params![
                    snapshot_id,
                    entry.position,
                    entry.video_id,
                    entry.entry_path,
                    entry.extinf_ms,
                    entry.extinf_title,
                    entry.is_locked as i64,
                ],
            )?;
        }

        tx.execute(
            "UPDATE playlists SET approved_snapshot = ?2, updated_at = ?3 WHERE id = ?1",
            params![playlist_id, snapshot_id, approved_at],
        )?;
        tx.commit()?;
        Ok(snapshot_id)
    }

    /// Snapshot aprobado más reciente de una playlist.
    pub fn latest_snapshot(&self, playlist_id: i64) -> Result<Option<Snapshot>> {
        let record = self
            .connection()
            .query_row(
                "SELECT id, playlist_id, version, approved_at, notes \
                 FROM playlist_snapshots WHERE playlist_id = ?1 ORDER BY version DESC LIMIT 1",
                [playlist_id],
                snapshot_from_row,
            )
            .optional()?;
        match record {
            Some(record) => Ok(Some(self.load_snapshot(record)?)),
            None => Ok(None),
        }
    }

    /// Snapshot concreto por id.
    pub fn snapshot_by_id(&self, snapshot_id: i64) -> Result<Option<Snapshot>> {
        let record = self
            .connection()
            .query_row(
                "SELECT id, playlist_id, version, approved_at, notes \
                 FROM playlist_snapshots WHERE id = ?1",
                [snapshot_id],
                snapshot_from_row,
            )
            .optional()?;
        match record {
            Some(record) => Ok(Some(self.load_snapshot(record)?)),
            None => Ok(None),
        }
    }

    fn load_snapshot(&self, record: SnapshotRecord) -> Result<Snapshot> {
        let mut statement = self.connection().prepare(
            "SELECT position, video_id, entry_path, extinf_ms, extinf_title, is_locked \
             FROM playlist_snapshot_entries WHERE snapshot_id = ?1 ORDER BY position ASC",
        )?;
        let rows = statement.query_map([record.id], snapshot_entry_from_row)?;
        let mut entries = Vec::new();
        for row in rows {
            entries.push(row?);
        }
        Ok(Snapshot { record, entries })
    }

    /// Reemplaza por completo la lista de recientes conservando el orden dado.
    pub fn replace_recent_playlists(&mut self, recents: &[RecentPlaylist]) -> Result<()> {
        let tx = self.connection_mut().transaction()?;
        tx.execute("DELETE FROM recent_playlists", [])?;
        for recent in recents {
            tx.execute(
                "INSERT INTO recent_playlists (m3u_path, last_opened_at) VALUES (?1, ?2) \
                 ON CONFLICT(m3u_path) DO UPDATE SET last_opened_at = excluded.last_opened_at",
                params![recent.m3u_path, recent.last_opened_at],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    /// Registra una playlist recién abierta y recorta la lista a `limit`.
    pub fn record_recent(
        &mut self,
        m3u_path: &str,
        last_opened_at: i64,
        limit: usize,
    ) -> Result<()> {
        let tx = self.connection_mut().transaction()?;
        tx.execute(
            "INSERT INTO recent_playlists (m3u_path, last_opened_at) VALUES (?1, ?2) \
             ON CONFLICT(m3u_path) DO UPDATE SET last_opened_at = excluded.last_opened_at",
            params![m3u_path, last_opened_at],
        )?;
        tx.execute(
            "DELETE FROM recent_playlists WHERE m3u_path NOT IN (\
                 SELECT m3u_path FROM recent_playlists \
                 ORDER BY last_opened_at DESC, rowid DESC LIMIT ?1)",
            [limit as i64],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// Lista los recientes de más nuevo a más antiguo.
    pub fn list_recent_playlists(&self, limit: usize) -> Result<Vec<RecentPlaylist>> {
        let mut statement = self.connection().prepare(
            "SELECT m3u_path, last_opened_at FROM recent_playlists \
             ORDER BY last_opened_at DESC, rowid DESC LIMIT ?1",
        )?;
        let rows = statement.query_map([limit as i64], |row| {
            Ok(RecentPlaylist {
                m3u_path: row.get("m3u_path")?,
                last_opened_at: row.get("last_opened_at")?,
            })
        })?;
        let mut recents = Vec::new();
        for row in rows {
            recents.push(row?);
        }
        Ok(recents)
    }
}
