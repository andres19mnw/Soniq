//! Importador del estado local heredado de `playlist-manager`.
//!
//! Lee `config.json`, `recientes.json` y `metadata_cache.json` (UTF-8) y los
//! vuelca en SQLite. No hardcodea rutas de usuario: todo es relativo al
//! directorio recibido. Los archivos ausentes se ignoran; los JSON inválidos
//! se registran como warning y no abortan la importación.

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use serde::de::DeserializeOwned;
use serde::Deserialize;

use crate::models::{MetadataCacheEntry, RecentPlaylist};
use crate::paths::{normalize_path_display, normalize_path_key, title_from_path};
use crate::{Database, Result, StorageError};

/// Límite heredado de la lista de recientes.
pub const RECENT_LIMIT: usize = 10;

/// Resultado de una importación.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ImportReport {
    pub playlists_imported: usize,
    pub linked_folders: usize,
    pub recent_imported: usize,
    pub metadata_imported: usize,
    pub cookies_present: bool,
    pub warnings: Vec<String>,
}

#[derive(Debug, Default, Deserialize)]
struct LegacyConfig {
    #[serde(default)]
    carpetas_vinculadas: BTreeMap<String, String>,
    #[serde(default)]
    playlists_registradas: Vec<String>,
    #[serde(default)]
    #[allow(dead_code)]
    seleccionadas: Vec<String>,
}

#[derive(Debug, Default, Deserialize)]
struct LegacyMetadataEntry {
    #[serde(default)]
    mtime: f64,
    #[serde(default)]
    size: i64,
    #[serde(default)]
    datos: LegacyMetadataData,
}

#[derive(Debug, Default, Deserialize)]
struct LegacyMetadataData {
    #[serde(default)]
    titulo: String,
    #[serde(default)]
    artista: String,
    #[serde(default)]
    album: String,
    #[serde(default)]
    duracion_seg: f64,
}

/// Convierte segundos Unix (con fracción) a nanosegundos sin perder precisión
/// de la parte entera.
pub fn seconds_to_ns(seconds: f64) -> i64 {
    if !seconds.is_finite() {
        return 0;
    }
    let whole = seconds.trunc();
    let fraction_ns = ((seconds - whole) * 1_000_000_000.0).round() as i64;
    (whole as i64)
        .saturating_mul(1_000_000_000)
        .saturating_add(fraction_ns)
}

/// Convierte segundos a milisegundos truncando hacia cero.
pub fn seconds_to_ms(seconds: f64) -> i64 {
    if !seconds.is_finite() {
        return 0;
    }
    (seconds * 1000.0).trunc() as i64
}

fn read_optional_json<T: DeserializeOwned>(path: &Path) -> Result<Option<T>> {
    let raw = match fs::read_to_string(path) {
        Ok(raw) => raw,
        Err(source) if source.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(source) => {
            return Err(StorageError::Io {
                path: path.to_path_buf(),
                source,
            })
        }
    };
    serde_json::from_str(&raw)
        .map(Some)
        .map_err(|source| StorageError::Json {
            path: path.to_path_buf(),
            source,
        })
}

/// Importa el estado heredado desde `directory`.
///
/// Idempotente: las playlists y la caché usan `UPSERT`, y los recientes se
/// reemplazan solo si `recientes.json` se pudo leer.
pub fn import_legacy_state(
    directory: impl AsRef<Path>,
    database: &mut Database,
    imported_at: i64,
) -> Result<ImportReport> {
    let directory = directory.as_ref();
    let mut report = ImportReport::default();

    // --- config.json -----------------------------------------------------
    match read_optional_json::<LegacyConfig>(&directory.join("config.json")) {
        Ok(Some(config)) => {
            let mut linked_by_key: BTreeMap<String, String> = BTreeMap::new();
            for (playlist, folder) in &config.carpetas_vinculadas {
                let folder = folder.trim();
                if !folder.is_empty() {
                    linked_by_key.insert(normalize_path_key(playlist), folder.to_string());
                }
            }

            let mut ordered: Vec<String> = Vec::new();
            let mut seen: Vec<String> = Vec::new();
            for playlist in config
                .playlists_registradas
                .iter()
                .chain(config.carpetas_vinculadas.keys())
            {
                let key = normalize_path_key(playlist);
                if key.is_empty() || seen.contains(&key) {
                    continue;
                }
                seen.push(key);
                ordered.push(playlist.clone());
            }

            for playlist in ordered {
                let key = normalize_path_key(&playlist);
                let title = title_from_path(&playlist);
                let linked = linked_by_key.get(&key).map(String::as_str);
                database.upsert_playlist(
                    &key,
                    &title,
                    &normalize_path_display(&playlist),
                    linked,
                    imported_at,
                )?;
                report.playlists_imported += 1;
                if linked.is_some() {
                    report.linked_folders += 1;
                }
            }
        }
        Ok(None) => report
            .warnings
            .push("config.json ausente; no se importaron playlists".to_string()),
        Err(error) => report
            .warnings
            .push(format!("config.json ignorado: {error}")),
    }

    // --- recientes.json --------------------------------------------------
    match read_optional_json::<Vec<String>>(&directory.join("recientes.json")) {
        Ok(Some(paths)) => {
            let recents: Vec<RecentPlaylist> = paths
                .into_iter()
                .map(|path| normalize_path_display(&path))
                .filter(|path| !path.is_empty())
                .take(RECENT_LIMIT)
                .enumerate()
                .map(|(index, path)| RecentPlaylist {
                    m3u_path: path,
                    last_opened_at: imported_at.saturating_sub(index as i64),
                })
                .collect();
            report.recent_imported = recents.len();
            database.replace_recent_playlists(&recents)?;
        }
        Ok(None) => report
            .warnings
            .push("recientes.json ausente; no se importaron recientes".to_string()),
        Err(error) => report
            .warnings
            .push(format!("recientes.json ignorado: {error}")),
    }

    // --- metadata_cache.json --------------------------------------------
    match read_optional_json::<BTreeMap<String, LegacyMetadataEntry>>(
        &directory.join("metadata_cache.json"),
    ) {
        Ok(Some(entries)) => {
            for (path, entry) in entries {
                if entry.size < 0 || entry.mtime < 0.0 || !entry.mtime.is_finite() {
                    report.warnings.push(format!(
                        "entrada de caché ignorada por mtime/size inválidos: {path}"
                    ));
                    continue;
                }
                database.put_metadata_cache(&MetadataCacheEntry {
                    abs_path: normalize_path_display(&path),
                    size_bytes: entry.size,
                    mtime_ns: seconds_to_ns(entry.mtime),
                    title: entry.datos.titulo,
                    artist: entry.datos.artista,
                    album: entry.datos.album,
                    duration_ms: seconds_to_ms(entry.datos.duracion_seg),
                    updated_at: imported_at,
                })?;
                report.metadata_imported += 1;
            }
        }
        Ok(None) => report
            .warnings
            .push("metadata_cache.json ausente; caché vacía".to_string()),
        Err(error) => report
            .warnings
            .push(format!("metadata_cache.json ignorado: {error}")),
    }

    report.cookies_present = directory.join("cookies.txt").is_file();
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn seconds_conversions() {
        assert_eq!(seconds_to_ms(244.0), 244_000);
        assert_eq!(seconds_to_ms(3661.7), 3_661_700);
        assert_eq!(seconds_to_ms(0.0009), 0);
        assert_eq!(seconds_to_ns(1.5), 1_500_000_000);
        assert_eq!(seconds_to_ns(0.0), 0);
        assert_eq!(seconds_to_ns(-1.5), -1_500_000_000);
    }
}
