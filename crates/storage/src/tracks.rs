//! Manifiesto local (`tracks`): upsert por `video_id` sin borrados.

use rusqlite::{params, OptionalExtension, Row};

use crate::models::TrackRecord;
use crate::{invalid_value, Database, Result};
use soniq_core::{LyricsStatus, TrackStatus};

const COLUMNS: &str = "video_id, yt_url, title, artist, album, duration_ms, local_path, \
                       file_size, file_mtime_ns, status, metadata_score, lyrics_status, \
                       lyrics_provider, metadata_provider, cover_width, cover_height, \
                       last_seen_yt_at, last_error, updated_at";

fn from_row(row: &Row<'_>) -> rusqlite::Result<TrackRecord> {
    let status: String = row.get("status")?;
    let lyrics_status: String = row.get("lyrics_status")?;
    Ok(TrackRecord {
        video_id: row.get("video_id")?,
        yt_url: row.get("yt_url")?,
        title: row.get("title")?,
        artist: row.get("artist")?,
        album: row.get("album")?,
        duration_ms: row.get("duration_ms")?,
        local_path: row.get("local_path")?,
        file_size: row.get("file_size")?,
        file_mtime_ns: row.get("file_mtime_ns")?,
        status: status
            .parse::<TrackStatus>()
            .map_err(|_| invalid_value("status", &status))?,
        metadata_score: row.get("metadata_score")?,
        lyrics_status: lyrics_status
            .parse::<LyricsStatus>()
            .map_err(|_| invalid_value("lyrics_status", &lyrics_status))?,
        lyrics_provider: row.get("lyrics_provider")?,
        metadata_provider: row.get("metadata_provider")?,
        cover_width: row.get("cover_width")?,
        cover_height: row.get("cover_height")?,
        last_seen_yt_at: row.get("last_seen_yt_at")?,
        last_error: row.get("last_error")?,
        updated_at: row.get("updated_at")?,
    })
}

impl Database {
    /// Inserta o actualiza una pista del manifiesto por `video_id`.
    pub fn upsert_track(&self, track: &TrackRecord) -> Result<()> {
        self.connection().execute(
            "INSERT INTO tracks (video_id, yt_url, title, artist, album, duration_ms, \
                                 local_path, file_size, file_mtime_ns, status, metadata_score, \
                                 lyrics_status, lyrics_provider, metadata_provider, \
                                 cover_width, cover_height, last_seen_yt_at, last_error, updated_at) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19) \
             ON CONFLICT(video_id) DO UPDATE SET \
                 yt_url = excluded.yt_url, \
                 title = excluded.title, \
                 artist = excluded.artist, \
                 album = excluded.album, \
                 duration_ms = excluded.duration_ms, \
                 local_path = excluded.local_path, \
                 file_size = excluded.file_size, \
                 file_mtime_ns = excluded.file_mtime_ns, \
                 status = excluded.status, \
                 metadata_score = excluded.metadata_score, \
                 lyrics_status = excluded.lyrics_status, \
                 lyrics_provider = excluded.lyrics_provider, \
                 metadata_provider = excluded.metadata_provider, \
                 cover_width = excluded.cover_width, \
                 cover_height = excluded.cover_height, \
                 last_seen_yt_at = excluded.last_seen_yt_at, \
                 last_error = excluded.last_error, \
                 updated_at = excluded.updated_at",
            params![
                track.video_id,
                track.yt_url,
                track.title,
                track.artist,
                track.album,
                track.duration_ms,
                track.local_path,
                track.file_size,
                track.file_mtime_ns,
                track.status.as_str(),
                track.metadata_score,
                track.lyrics_status.as_str(),
                track.lyrics_provider,
                track.metadata_provider,
                track.cover_width,
                track.cover_height,
                track.last_seen_yt_at,
                track.last_error,
                track.updated_at,
            ],
        )?;
        Ok(())
    }

    /// Obtiene una pista por `video_id`.
    pub fn get_track(&self, video_id: &str) -> Result<Option<TrackRecord>> {
        let sql = format!("SELECT {COLUMNS} FROM tracks WHERE video_id = ?1");
        Ok(self
            .connection()
            .query_row(&sql, [video_id], from_row)
            .optional()?)
    }

    /// Lista todas las pistas ordenadas por `updated_at` descendente.
    pub fn list_tracks(&self) -> Result<Vec<TrackRecord>> {
        let sql = format!("SELECT {COLUMNS} FROM tracks ORDER BY updated_at DESC, video_id ASC");
        let mut statement = self.connection().prepare(&sql)?;
        let rows = statement.query_map([], from_row)?;
        let mut tracks = Vec::new();
        for row in rows {
            tracks.push(row?);
        }
        Ok(tracks)
    }

    /// Lista pistas con un estado concreto.
    pub fn list_tracks_by_status(&self, status: TrackStatus) -> Result<Vec<TrackRecord>> {
        let sql =
            format!("SELECT {COLUMNS} FROM tracks WHERE status = ?1 ORDER BY updated_at DESC");
        let mut statement = self.connection().prepare(&sql)?;
        let rows = statement.query_map([status.as_str()], from_row)?;
        let mut tracks = Vec::new();
        for row in rows {
            tracks.push(row?);
        }
        Ok(tracks)
    }

    /// Marca una pista como `missing` sin borrar nada.
    pub fn mark_track_missing(
        &self,
        video_id: &str,
        last_error: Option<&str>,
        updated_at: i64,
    ) -> Result<bool> {
        let changed = self.connection().execute(
            "UPDATE tracks SET status = ?2, last_error = ?3, updated_at = ?4 WHERE video_id = ?1",
            params![
                video_id,
                TrackStatus::Missing.as_str(),
                last_error,
                updated_at
            ],
        )?;
        Ok(changed > 0)
    }

    /// Marca una pista como `failed` sin borrar nada.
    pub fn mark_track_failed(
        &self,
        video_id: &str,
        last_error: Option<&str>,
        updated_at: i64,
    ) -> Result<bool> {
        let changed = self.connection().execute(
            "UPDATE tracks SET status = ?2, last_error = ?3, updated_at = ?4 WHERE video_id = ?1",
            params![
                video_id,
                TrackStatus::Failed.as_str(),
                last_error,
                updated_at
            ],
        )?;
        Ok(changed > 0)
    }

    /// Registra una descarga completada con sus datos de archivo.
    pub fn mark_track_downloaded(
        &self,
        video_id: &str,
        local_path: &str,
        file_size: i64,
        file_mtime_ns: i64,
        metadata_score: Option<f64>,
        updated_at: i64,
    ) -> Result<bool> {
        let changed = self.connection().execute(
            "UPDATE tracks SET status = ?2, local_path = ?3, file_size = ?4, \
                               file_mtime_ns = ?5, metadata_score = ?6, last_error = NULL, \
                               updated_at = ?7 \
             WHERE video_id = ?1",
            params![
                video_id,
                TrackStatus::Downloaded.as_str(),
                local_path,
                file_size,
                file_mtime_ns,
                metadata_score,
                updated_at
            ],
        )?;
        Ok(changed > 0)
    }

    /// Número total de pistas del manifiesto.
    pub fn count_tracks(&self) -> Result<i64> {
        Ok(self
            .connection()
            .query_row("SELECT COUNT(*) FROM tracks", [], |row| row.get(0))?)
    }

    /// Lista las pistas miembro de una playlist con sus datos de manifiesto,
    /// ordenadas por posición de `playlist_tracks`.
    pub fn list_playlist_tracks(&self, playlist_id: i64) -> Result<Vec<TrackRecord>> {
        let sql = format!(
            "SELECT t.{COLUMNS} FROM playlist_tracks pt \
             JOIN tracks t ON t.video_id = pt.video_id \
             WHERE pt.playlist_id = ?1 \
             ORDER BY pt.yt_position NULLS LAST, t.updated_at DESC"
        );
        let mut statement = self.connection().prepare(&sql)?;
        let rows = statement.query_map([playlist_id], from_row)?;
        let mut tracks = Vec::new();
        for row in rows {
            tracks.push(row?);
        }
        Ok(tracks)
    }
}
