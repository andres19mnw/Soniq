//! Caché de metadatos (`metadata_cache`) con validación por `size`/`mtime_ns`.

use rusqlite::{params, OptionalExtension, Row};

use crate::models::MetadataCacheEntry;
use crate::paths::normalize_path_display;
use crate::{Database, Result};

fn from_row(row: &Row<'_>) -> rusqlite::Result<MetadataCacheEntry> {
    Ok(MetadataCacheEntry {
        abs_path: row.get("abs_path")?,
        size_bytes: row.get("size_bytes")?,
        mtime_ns: row.get("mtime_ns")?,
        title: row.get("title")?,
        artist: row.get("artist")?,
        album: row.get("album")?,
        duration_ms: row.get("duration_ms")?,
        updated_at: row.get("updated_at")?,
    })
}

impl Database {
    /// Inserta o reemplaza una entrada de caché.
    pub fn put_metadata_cache(&self, entry: &MetadataCacheEntry) -> Result<()> {
        self.connection().execute(
            "INSERT INTO metadata_cache \
                 (abs_path, size_bytes, mtime_ns, title, artist, album, duration_ms, updated_at) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8) \
             ON CONFLICT(abs_path) DO UPDATE SET \
                 size_bytes = excluded.size_bytes, \
                 mtime_ns = excluded.mtime_ns, \
                 title = excluded.title, \
                 artist = excluded.artist, \
                 album = excluded.album, \
                 duration_ms = excluded.duration_ms, \
                 updated_at = excluded.updated_at",
            params![
                normalize_path_display(&entry.abs_path),
                entry.size_bytes,
                entry.mtime_ns,
                entry.title,
                entry.artist,
                entry.album,
                entry.duration_ms,
                entry.updated_at,
            ],
        )?;
        Ok(())
    }

    /// Devuelve la entrada solo si `size` y `mtime_ns` coinciden exactamente.
    ///
    /// Acepta `\` o `/` en la ruta consultada; en Windows prueba además una
    /// comparación sin distinguir mayúsculas ASCII.
    pub fn get_valid_metadata_cache(
        &self,
        abs_path: &str,
        size_bytes: i64,
        mtime_ns: i64,
    ) -> Result<Option<MetadataCacheEntry>> {
        let normalized = normalize_path_display(abs_path);
        let direct = self
            .connection()
            .query_row(
                "SELECT abs_path, size_bytes, mtime_ns, title, artist, album, duration_ms, updated_at \
                 FROM metadata_cache WHERE abs_path = ?1 AND size_bytes = ?2 AND mtime_ns = ?3",
                params![normalized, size_bytes, mtime_ns],
                from_row,
            )
            .optional()?;
        if direct.is_some() {
            return Ok(direct);
        }
        if cfg!(windows) {
            return Ok(self
                .connection()
                .query_row(
                    "SELECT abs_path, size_bytes, mtime_ns, title, artist, album, duration_ms, updated_at \
                     FROM metadata_cache \
                     WHERE abs_path = ?1 COLLATE NOCASE AND size_bytes = ?2 AND mtime_ns = ?3",
                    params![normalized, size_bytes, mtime_ns],
                    from_row,
                )
                .optional()?);
        }
        Ok(None)
    }

    /// Obtiene una entrada por ruta, sin validar tamaño ni fecha.
    pub fn get_metadata_cache(&self, abs_path: &str) -> Result<Option<MetadataCacheEntry>> {
        let normalized = normalize_path_display(abs_path);
        Ok(self
            .connection()
            .query_row(
                "SELECT abs_path, size_bytes, mtime_ns, title, artist, album, duration_ms, updated_at \
                 FROM metadata_cache WHERE abs_path = ?1",
                [normalized],
                from_row,
            )
            .optional()?)
    }

    /// Elimina una entrada concreta de la caché.
    pub fn delete_metadata_cache(&self, abs_path: &str) -> Result<bool> {
        let normalized = normalize_path_display(abs_path);
        let changed = self.connection().execute(
            "DELETE FROM metadata_cache WHERE abs_path = ?1",
            [normalized],
        )?;
        Ok(changed > 0)
    }

    /// Número de entradas de caché.
    pub fn count_metadata_cache(&self) -> Result<i64> {
        Ok(self
            .connection()
            .query_row("SELECT COUNT(*) FROM metadata_cache", [], |row| row.get(0))?)
    }
}
