//! Historial persistente de descargas y de navegación (carpetas, búsquedas, URLs).

use rusqlite::{params, OptionalExtension, Row};

use crate::models::{AppHistoryEntry, DownloadHistoryEntry, DownloadHistoryStatus};
use crate::{invalid_value, Database, Result};

const HISTORY_COLUMNS: &str = "id, url, video_id, title, artist, thumbnail_url, duration_ms, \
                               output_dir, filepath, status, error, options_json, \
                               created_at, updated_at";

/// Máximo de entradas conservadas en el historial de descargas (como YTDL).
pub const MAX_DOWNLOAD_HISTORY: usize = 200;

fn history_from_row(row: &Row<'_>) -> rusqlite::Result<DownloadHistoryEntry> {
    let status: String = row.get("status")?;
    Ok(DownloadHistoryEntry {
        id: row.get("id")?,
        url: row.get("url")?,
        video_id: row.get("video_id")?,
        title: row.get("title")?,
        artist: row.get("artist")?,
        thumbnail_url: row.get("thumbnail_url")?,
        duration_ms: row.get("duration_ms")?,
        output_dir: row.get("output_dir")?,
        filepath: row.get("filepath")?,
        status: status
            .parse::<DownloadHistoryStatus>()
            .map_err(|_| invalid_value("status", &status))?,
        error: row.get("error")?,
        options_json: row.get("options_json")?,
        created_at: row.get("created_at")?,
        updated_at: row.get("updated_at")?,
    })
}

impl Database {
    /// Inserta una entrada de historial y recorta a `MAX_DOWNLOAD_HISTORY`.
    ///
    /// Devuelve el id asignado.
    pub fn add_download_history(&self, entry: &DownloadHistoryEntry) -> Result<i64> {
        self.connection().execute(
            "INSERT INTO download_history \
                (url, video_id, title, artist, thumbnail_url, duration_ms, output_dir, \
                 filepath, status, error, options_json, created_at, updated_at) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)",
            params![
                entry.url,
                entry.video_id,
                entry.title,
                entry.artist,
                entry.thumbnail_url,
                entry.duration_ms,
                entry.output_dir,
                entry.filepath,
                entry.status.as_str(),
                entry.error,
                entry.options_json,
                entry.created_at,
                entry.updated_at,
            ],
        )?;
        let id = self.connection().last_insert_rowid();
        self.trim_download_history(MAX_DOWNLOAD_HISTORY)?;
        Ok(id)
    }

    /// Actualiza estado/archivo/error de una entrada existente.
    pub fn update_download_history(
        &self,
        id: i64,
        status: DownloadHistoryStatus,
        filepath: Option<&str>,
        error: Option<&str>,
        updated_at: i64,
    ) -> Result<bool> {
        let changed = self.connection().execute(
            "UPDATE download_history \
             SET status = ?2, filepath = COALESCE(?3, filepath), error = ?4, updated_at = ?5 \
             WHERE id = ?1",
            params![id, status.as_str(), filepath, error, updated_at],
        )?;
        Ok(changed > 0)
    }

    /// Lista el historial de descargas, más reciente primero.
    pub fn list_download_history(&self) -> Result<Vec<DownloadHistoryEntry>> {
        let sql = format!(
            "SELECT {HISTORY_COLUMNS} FROM download_history \
             ORDER BY updated_at DESC, id DESC"
        );
        let mut statement = self.connection().prepare(&sql)?;
        let rows = statement.query_map([], history_from_row)?;
        let mut entries = Vec::new();
        for row in rows {
            entries.push(row?);
        }
        Ok(entries)
    }

    /// Obtiene una entrada del historial de descargas por id.
    pub fn get_download_history(&self, id: i64) -> Result<Option<DownloadHistoryEntry>> {
        let sql = format!("SELECT {HISTORY_COLUMNS} FROM download_history WHERE id = ?1");
        Ok(self
            .connection()
            .query_row(&sql, [id], history_from_row)
            .optional()?)
    }

    /// Elimina una entrada del historial de descargas.
    pub fn delete_download_history(&self, id: i64) -> Result<bool> {
        let changed = self
            .connection()
            .execute("DELETE FROM download_history WHERE id = ?1", [id])?;
        Ok(changed > 0)
    }

    /// Limpia todo el historial de descargas.
    pub fn clear_download_history(&self) -> Result<usize> {
        let changed = self
            .connection()
            .execute("DELETE FROM download_history", [])?;
        Ok(changed)
    }

    /// Conserva solo las `max` entradas más recientes del historial de descargas.
    pub fn trim_download_history(&self, max: usize) -> Result<usize> {
        let changed = if max == 0 {
            self.connection()
                .execute("DELETE FROM download_history", [])?
        } else {
            self.connection().execute(
                "DELETE FROM download_history WHERE id NOT IN ( \
                     SELECT id FROM download_history \
                     ORDER BY updated_at DESC, id DESC LIMIT ?1 \
                 )",
                [max as i64],
            )?
        };
        Ok(changed)
    }

    /// Registra o actualiza un valor de historial de navegación (por namespace).
    ///
    /// Conserva como máximo `limit` valores recientes por namespace. Los valores
    /// vacíos se ignoran.
    pub fn record_app_history(
        &self,
        namespace: &str,
        value: &str,
        used_at: i64,
        limit: usize,
    ) -> Result<()> {
        let value = value.trim();
        if value.is_empty() {
            return Ok(());
        }
        self.connection().execute(
            "INSERT INTO app_history (namespace, value, used_at) VALUES (?1, ?2, ?3) \
             ON CONFLICT(namespace, value) DO UPDATE SET used_at = excluded.used_at",
            params![namespace, value, used_at],
        )?;
        if limit > 0 {
            self.connection().execute(
                "DELETE FROM app_history WHERE namespace = ?1 AND value NOT IN ( \
                     SELECT value FROM app_history \
                     WHERE namespace = ?1 \
                     ORDER BY used_at DESC, value ASC LIMIT ?2 \
                 )",
                params![namespace, limit as i64],
            )?;
        }
        Ok(())
    }

    /// Lista los valores de un namespace de historial, más reciente primero.
    pub fn list_app_history(&self, namespace: &str) -> Result<Vec<AppHistoryEntry>> {
        let mut statement = self.connection().prepare(
            "SELECT namespace, value, used_at FROM app_history \
             WHERE namespace = ?1 ORDER BY used_at DESC, value ASC",
        )?;
        let rows = statement.query_map([namespace], |row| {
            Ok(AppHistoryEntry {
                namespace: row.get(0)?,
                value: row.get(1)?,
                used_at: row.get(2)?,
            })
        })?;
        let mut entries = Vec::new();
        for row in rows {
            entries.push(row?);
        }
        Ok(entries)
    }

    /// Elimina un valor concreto de un namespace de historial.
    pub fn remove_app_history(&self, namespace: &str, value: &str) -> Result<bool> {
        let changed = self.connection().execute(
            "DELETE FROM app_history WHERE namespace = ?1 AND value = ?2",
            params![namespace, value],
        )?;
        Ok(changed > 0)
    }

    /// Limpia un namespace completo de historial de navegación.
    pub fn clear_app_history(&self, namespace: &str) -> Result<usize> {
        let changed = self
            .connection()
            .execute("DELETE FROM app_history WHERE namespace = ?1", [namespace])?;
        Ok(changed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::DownloadHistoryStatus;
    use crate::Database;

    fn history_entry(
        title: &str,
        status: DownloadHistoryStatus,
        updated_at: i64,
    ) -> DownloadHistoryEntry {
        DownloadHistoryEntry {
            id: 0,
            url: format!("https://www.youtube.com/watch?v={title}"),
            video_id: Some(title.to_string()),
            title: title.to_string(),
            artist: Some("Artist".to_string()),
            thumbnail_url: None,
            duration_ms: Some(120_000),
            output_dir: "C:\\Music".to_string(),
            filepath: Some(format!("C:\\Music\\{title}.m4a")),
            status,
            error: None,
            options_json: "{}".to_string(),
            created_at: updated_at,
            updated_at,
        }
    }

    #[test]
    fn download_history_crud_and_order() {
        let db = Database::open_in_memory().unwrap();
        let id1 = db
            .add_download_history(&history_entry("a", DownloadHistoryStatus::Completed, 100))
            .unwrap();
        let id2 = db
            .add_download_history(&history_entry("b", DownloadHistoryStatus::Failed, 200))
            .unwrap();
        let list = db.list_download_history().unwrap();
        assert_eq!(list.len(), 2);
        assert_eq!(list[0].id, id2);
        assert_eq!(list[1].id, id1);
        assert_eq!(list[0].status, DownloadHistoryStatus::Failed);

        assert!(db
            .update_download_history(
                id2,
                DownloadHistoryStatus::Completed,
                Some("C:\\x.m4a"),
                None,
                300
            )
            .unwrap());
        let updated = db.get_download_history(id2).unwrap().unwrap();
        assert_eq!(updated.status, DownloadHistoryStatus::Completed);
        assert_eq!(updated.filepath.as_deref(), Some("C:\\x.m4a"));
        assert_eq!(updated.updated_at, 300);

        assert!(db.delete_download_history(id1).unwrap());
        assert_eq!(db.list_download_history().unwrap().len(), 1);
        assert_eq!(db.clear_download_history().unwrap(), 1);
        assert!(db.list_download_history().unwrap().is_empty());
    }

    #[test]
    fn download_history_trims_to_max() {
        let db = Database::open_in_memory().unwrap();
        for index in 0..5 {
            db.add_download_history(&history_entry(
                &format!("song{index}"),
                DownloadHistoryStatus::Completed,
                index as i64,
            ))
            .unwrap();
        }
        db.trim_download_history(3).unwrap();
        let list = db.list_download_history().unwrap();
        assert_eq!(list.len(), 3);
        assert_eq!(list[0].title, "song4");
        assert_eq!(list[2].title, "song2");
    }

    #[test]
    fn app_history_upserts_and_trims_per_namespace() {
        let db = Database::open_in_memory().unwrap();
        db.record_app_history("search", "uno", 100, 2).unwrap();
        db.record_app_history("search", "dos", 200, 2).unwrap();
        db.record_app_history("search", "tres", 300, 2).unwrap();
        db.record_app_history("search", "uno", 400, 2).unwrap();
        let values: Vec<String> = db
            .list_app_history("search")
            .unwrap()
            .into_iter()
            .map(|entry| entry.value)
            .collect();
        assert_eq!(values, vec!["uno", "tres"]);

        db.record_app_history("playlist", "url", 500, 10).unwrap();
        assert_eq!(db.list_app_history("search").unwrap().len(), 2);
        assert_eq!(db.list_app_history("playlist").unwrap().len(), 1);

        assert!(db.remove_app_history("search", "uno").unwrap());
        assert_eq!(db.list_app_history("search").unwrap().len(), 1);
        assert_eq!(db.clear_app_history("search").unwrap(), 1);
        assert!(db.list_app_history("search").unwrap().is_empty());
        assert!(db.record_app_history("search", "   ", 600, 2).is_ok());
        assert!(db.list_app_history("search").unwrap().is_empty());
    }
}
