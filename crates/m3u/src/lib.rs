//! `soniq-m3u` — parser y escritor atómico de playlists `.m3u`/`.m3u8`.
//!
//! Contrato heredado (ver `tests/fixtures/m3u/README.md`):
//! - lectura UTF-8 **sin** quitar BOM, `strip()` por línea, líneas vacías
//!   ignoradas, `#EXTINF:<ms>,<titulo>` con la primera coma como separador y
//!   `#EXTM3U`/comentarios ignorados sin consumir el `#EXTINF` pendiente;
//! - resolución de rutas relativas contra el directorio del `.m3u`;
//! - escritura atómica (temporal + rename) con `#EXTM3U`, duración en ms,
//!   rutas relativas con `/` y `preserve_mtime` por defecto;
//! - la lectura nunca borra ni reordena; los duplicados y rutas rotas solo se
//!   reportan.

mod path;

use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};

pub use path::{is_absolute_line, normalize_path, path_key, relative_to, to_forward_slashes};

/// Error del crate `soniq-m3u`.
#[derive(Debug, thiserror::Error)]
pub enum M3uError {
    #[error("error de E/S en {path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },

    #[error("la playlist {path} no es UTF-8 válido: {source}")]
    InvalidUtf8 {
        path: PathBuf,
        #[source]
        source: std::string::FromUtf8Error,
    },

    #[error("la playlist {0} no tiene directorio padre")]
    NoParent(PathBuf),
}

/// Alias de resultado del crate.
pub type Result<T> = std::result::Result<T, M3uError>;

/// Una entrada leída de una playlist.
#[derive(Debug, Clone, PartialEq)]
pub struct M3uEntry {
    /// Línea literal de ruta tal como aparece en el archivo (sin `strip`).
    pub path_line: String,
    /// Ruta resuelta: literal si era absoluta; unida al directorio del `.m3u`
    /// y normalizada si era relativa.
    pub path: PathBuf,
    /// Título del `#EXTINF` pendiente (`None` si no había `#EXTINF`).
    pub title: Option<String>,
    /// Duración en segundos del `#EXTINF` (`None` si falta o no es numérica).
    pub duration_seconds: Option<f64>,
}

impl M3uEntry {
    /// Duración en milisegundos truncando hacia cero, como
    /// `int(duracion_seg * 1000)` en el oráculo.
    pub fn duration_ms(&self) -> Option<i64> {
        self.duration_seconds.map(duration_to_ms)
    }

    /// `true` si la línea original era una ruta absoluta.
    pub fn is_absolute(&self) -> bool {
        is_absolute_line(&self.path_line)
    }
}

/// Entrada preparada para escribir una playlist.
#[derive(Debug, Clone, PartialEq)]
pub struct WriteEntry {
    pub path: PathBuf,
    pub title: String,
    pub duration_ms: i64,
}

impl WriteEntry {
    /// Construye una entrada de escritura a partir de una entrada leída.
    pub fn from_entry(entry: &M3uEntry) -> Self {
        Self {
            path: entry.path.clone(),
            title: entry.title.clone().unwrap_or_default(),
            duration_ms: entry.duration_ms().unwrap_or(0),
        }
    }
}

/// Convierte segundos a milisegundos truncando hacia cero.
pub fn duration_to_ms(seconds: f64) -> i64 {
    if !seconds.is_finite() {
        return 0;
    }
    (seconds * 1000.0).trunc() as i64
}

/// Opciones de escritura.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WriteOptions {
    /// Captura y restaura `atime_ns`/`mtime_ns` del `.m3u` si ya existía.
    pub preserve_mtime: bool,
}

impl Default for WriteOptions {
    fn default() -> Self {
        Self {
            // Requisito: `preserve_mtime` por defecto en escrituras.
            preserve_mtime: true,
        }
    }
}

/// Divide una línea `#EXTINF:` en duración y título.
fn parse_extinf(body: &str) -> (Option<f64>, Option<String>) {
    match body.find(',') {
        Some(index) => {
            // El campo `#EXTINF` guarda milisegundos; el oráculo lo convierte
            // a segundos al leer (`float(dur_str) / 1000`).
            let duration = body[..index]
                .trim()
                .parse::<f64>()
                .ok()
                .map(|milliseconds| milliseconds / 1000.0);
            (duration, Some(body[index + 1..].to_string()))
        }
        None => (None, Some(body.to_string())),
    }
}

/// Parsea el contenido de una playlist.
///
/// `base_dir` es el directorio contra el que se resuelven las rutas relativas
/// (normalmente el directorio del `.m3u`).
pub fn parse_str(content: &str, base_dir: &Path) -> Vec<M3uEntry> {
    let mut entries = Vec::new();
    let mut pending_title: Option<String> = None;
    let mut pending_duration: Option<f64> = None;

    for raw_line in content.lines() {
        let line = raw_line.trim();
        if line.is_empty() {
            continue;
        }

        if let Some(body) = line.strip_prefix("#EXTINF:") {
            let (duration, title) = parse_extinf(body);
            pending_duration = duration;
            pending_title = title;
            continue;
        }

        if line.starts_with('#') {
            // Comentarios/directivas: no consumen el #EXTINF pendiente.
            continue;
        }

        let path = if is_absolute_line(line) {
            PathBuf::from(line)
        } else {
            normalize_path(&base_dir.join(line))
        };

        entries.push(M3uEntry {
            path_line: line.to_string(),
            path,
            title: pending_title.take(),
            duration_seconds: pending_duration.take(),
        });
    }

    entries
}

/// Parsea una playlist desde disco (UTF-8 sin quitar BOM).
pub fn parse_file(playlist: impl AsRef<Path>) -> Result<Vec<M3uEntry>> {
    let playlist = playlist.as_ref();
    let absolute = std::path::absolute(playlist).map_err(|source| M3uError::Io {
        path: playlist.to_path_buf(),
        source,
    })?;
    let base_dir = absolute
        .parent()
        .ok_or_else(|| M3uError::NoParent(absolute.clone()))?;
    let bytes = fs::read(&absolute).map_err(|source| M3uError::Io {
        path: absolute.clone(),
        source,
    })?;
    let content = String::from_utf8(bytes).map_err(|source| M3uError::InvalidUtf8 {
        path: absolute.clone(),
        source,
    })?;
    Ok(parse_str(&content, base_dir))
}

/// Renderiza el contenido de una playlist (sin tocar disco).
pub fn render(base_dir: &Path, entries: &[WriteEntry]) -> String {
    let mut output = String::from("#EXTM3U\n");
    for entry in entries {
        let relative = relative_to(base_dir, &entry.path);
        output.push_str("#EXTINF:");
        output.push_str(&entry.duration_ms.to_string());
        output.push(',');
        output.push_str(&entry.title);
        output.push('\n');
        output.push_str(&to_forward_slashes(&relative));
        output.push('\n');
    }
    output
}

/// Escribe una playlist de forma atómica (temporal + rename).
pub fn write_atomic(
    playlist: impl AsRef<Path>,
    entries: &[WriteEntry],
    options: WriteOptions,
) -> Result<()> {
    let playlist = playlist.as_ref();
    let absolute = std::path::absolute(playlist).map_err(|source| M3uError::Io {
        path: playlist.to_path_buf(),
        source,
    })?;
    let base_dir = absolute
        .parent()
        .ok_or_else(|| M3uError::NoParent(absolute.clone()))?
        .to_path_buf();

    let content = render(&base_dir, entries);

    let previous_times = if options.preserve_mtime && absolute.exists() {
        soniq_core::capture_file_times(&absolute).ok()
    } else {
        None
    };

    if let Some(parent) = absolute.parent() {
        fs::create_dir_all(parent).map_err(|source| M3uError::Io {
            path: parent.to_path_buf(),
            source,
        })?;
    }

    let file_name = absolute
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "playlist.m3u".to_string());
    let temp_path = base_dir.join(format!(
        ".{file_name}.soniq-{}-{}.tmp",
        std::process::id(),
        soniq_core::now_unix_ms()
    ));

    let write_result = (|| -> Result<()> {
        let mut file = File::create(&temp_path).map_err(|source| M3uError::Io {
            path: temp_path.clone(),
            source,
        })?;
        file.write_all(content.as_bytes())
            .map_err(|source| M3uError::Io {
                path: temp_path.clone(),
                source,
            })?;
        file.sync_all().map_err(|source| M3uError::Io {
            path: temp_path.clone(),
            source,
        })?;
        drop(file);

        fs::rename(&temp_path, &absolute).map_err(|source| M3uError::Io {
            path: absolute.clone(),
            source,
        })?;
        Ok(())
    })();

    if write_result.is_err() {
        let _ = fs::remove_file(&temp_path);
        return write_result;
    }

    if let Some(times) = previous_times {
        soniq_core::restore_file_times(&absolute, times).map_err(|source| M3uError::Io {
            path: absolute.clone(),
            source,
        })?;
    }

    Ok(())
}

/// Grupo de entradas que comparten nombre de archivo (comparación exacta,
/// como `os.path.basename` en el oráculo).
#[derive(Debug, Clone, PartialEq)]
pub struct DuplicateBasename {
    pub basename: String,
    pub indices: Vec<usize>,
}

/// Agrupa por nombre base las entradas repetidas, conservando el orden de la
/// primera aparición.
pub fn duplicate_basenames(entries: &[M3uEntry]) -> Vec<DuplicateBasename> {
    let mut groups: Vec<DuplicateBasename> = Vec::new();
    for (index, entry) in entries.iter().enumerate() {
        let basename = entry
            .path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        match groups.iter_mut().find(|group| group.basename == basename) {
            Some(group) => group.indices.push(index),
            None => groups.push(DuplicateBasename {
                basename,
                indices: vec![index],
            }),
        }
    }
    groups.retain(|group| group.indices.len() > 1);
    groups
}

/// Deduplica por ruta normalizada, conservando la primera aparición.
pub fn dedup_by_path(entries: &[M3uEntry]) -> Vec<M3uEntry> {
    let mut seen: Vec<String> = Vec::new();
    let mut deduped = Vec::new();
    for entry in entries {
        let key = path_key(&entry.path);
        if !seen.contains(&key) {
            seen.push(key);
            deduped.push(entry.clone());
        }
    }
    deduped
}

/// Deduplica por nombre base (operación destructiva del oráculo
/// `detectar_repetidas`): conserva la primera aparición de cada nombre.
pub fn dedup_by_basename(entries: &[M3uEntry]) -> Vec<M3uEntry> {
    let mut seen: Vec<String> = Vec::new();
    let mut deduped = Vec::new();
    for entry in entries {
        let key = entry
            .path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        if !seen.contains(&key) {
            seen.push(key);
            deduped.push(entry.clone());
        }
    }
    deduped
}

/// Índices de entradas cuya ruta no existe en disco.
///
/// Solo se reportan: la política de Soniq es no borrar nunca entradas ni
/// archivos por desaparición.
pub fn broken_entries(entries: &[M3uEntry]) -> Vec<usize> {
    entries
        .iter()
        .enumerate()
        .filter(|(_, entry)| !entry.path.exists())
        .map(|(index, _)| index)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_extinf_variants() {
        let content = "#EXTM3U\n#EXTINF:0,Zero\nA.mp3\n#EXTINF:,Empty\nB.mp3\n#EXTINF:not-a-number,Bad\nC.mp3\n#EXTINF:123456,Title With, A Comma\nD.mp3\n#EXTINF:60000\nE.mp3\n#EXTINF:60000,\nF.mp3\n";
        let entries = parse_str(content, Path::new("C:/base"));
        assert_eq!(entries.len(), 6);
        assert_eq!(entries[0].duration_seconds, Some(0.0));
        assert_eq!(entries[1].duration_seconds, None);
        assert_eq!(entries[1].title.as_deref(), Some("Empty"));
        assert_eq!(entries[2].duration_seconds, None);
        assert_eq!(entries[3].title.as_deref(), Some("Title With, A Comma"));
        assert_eq!(entries[3].duration_ms(), Some(123_456));
        assert_eq!(entries[4].title.as_deref(), Some("60000"));
        assert_eq!(entries[4].duration_seconds, None);
        assert_eq!(entries[5].title.as_deref(), Some(""));
    }

    #[test]
    fn renders_relative_paths_in_ms() {
        let base = Path::new("C:/Music/Playlists");
        let entries = vec![WriteEntry {
            path: PathBuf::from("C:/Music/Library/M83/01 - Midnight City.mp3"),
            title: "Midnight City".to_string(),
            duration_ms: 244_000,
        }];
        #[cfg(windows)]
        assert_eq!(
            render(base, &entries),
            "#EXTM3U\n#EXTINF:244000,Midnight City\n../Library/M83/01 - Midnight City.mp3\n"
        );
    }

    #[test]
    fn duration_to_ms_truncates_towards_zero() {
        assert_eq!(duration_to_ms(123.456), 123_456);
        assert_eq!(duration_to_ms(0.0009), 0);
        assert_eq!(duration_to_ms(3661.7), 3_661_700);
    }
}
