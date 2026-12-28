//! Escaneo de carpetas: archivos de audio directos con tamaño y timestamps.

use std::path::{Path, PathBuf};

use crate::{MetadataError, Result};

/// Extensiones de audio consideradas por el escáner y el orden `mtime`.
pub const AUDIO_EXTENSIONS: [&str; 7] = [".mp3", ".m4a", ".flac", ".ogg", ".wav", ".wma", ".aac"];

/// Entrada de un archivo de audio directo en una carpeta.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AudioFileEntry {
    pub name: String,
    pub path: PathBuf,
    pub size_bytes: u64,
    /// Fecha de modificación en milisegundos desde `UNIX_EPOCH`.
    pub mtime_ms: i64,
    /// Fecha de creación/cambio en milisegundos desde `UNIX_EPOCH` (0 si no está disponible).
    pub ctime_ms: i64,
}

/// `true` si la ruta tiene extensión de audio soportada (sin distinguir mayúsculas).
pub fn is_audio_path(path: &Path) -> bool {
    let Some(extension) = path.extension().and_then(|value| value.to_str()) else {
        return false;
    };
    let normalized = format!(".{}", extension.to_ascii_lowercase());
    AUDIO_EXTENSIONS.contains(&normalized.as_str())
}

fn system_time_ms(time: Option<std::time::SystemTime>) -> i64 {
    time.and_then(|value| value.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|duration| duration.as_millis() as i64)
        .unwrap_or(0)
}

/// Escanea los archivos de audio directos de `folder`, ordenados por nombre.
///
/// No entra en subcarpetas. Ignora archivos con extensiones no soportadas.
pub fn scan_folder(folder: impl AsRef<Path>) -> Result<Vec<AudioFileEntry>> {
    let folder = folder.as_ref();
    if !folder.is_dir() {
        return Err(MetadataError::NotADirectory(folder.to_path_buf()));
    }
    let read_dir = std::fs::read_dir(folder).map_err(|source| MetadataError::io(folder, source))?;
    let mut files = Vec::new();
    for entry in read_dir {
        let entry = entry.map_err(|source| MetadataError::io(folder, source))?;
        let path = entry.path();
        if !path.is_file() || !is_audio_path(&path) {
            continue;
        }
        let metadata = entry
            .metadata()
            .map_err(|source| MetadataError::io(&path, source))?;
        let name = entry.file_name().to_string_lossy().into_owned();
        let mtime_ms = system_time_ms(metadata.modified().ok());
        let ctime_ms = system_time_ms(metadata.created().ok().or_else(|| metadata.modified().ok()));
        files.push(AudioFileEntry {
            name,
            path,
            size_bytes: metadata.len(),
            mtime_ms,
            ctime_ms,
        });
    }
    files.sort_by(|a, b| a.name.cmp(&b.name).then_with(|| a.path.cmp(&b.path)));
    Ok(files)
}
