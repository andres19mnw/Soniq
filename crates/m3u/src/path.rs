//! Utilidades de rutas para playlists M3U.
//!
//! Reproducen `os.path` en lo relevante para Soniq:
//! - [`is_absolute_line`] imita `ntpath.isabs`/`posixpath.isabs`.
//! - [`normalize_path`] imita `os.path.normpath` (colapsa `.` y `..`,
//!   conserva `..` iniciales y no sube por encima de la raíz).
//! - [`relative_to`] imita `os.path.relpath`; si no hay raíz común devuelve la
//!   ruta destino tal cual (divergencia documentada: Python lanza `ValueError`
//!   al cruzar unidades en Windows).

use std::ffi::{OsStr, OsString};
use std::path::{Component, Path, PathBuf};

/// `true` si la línea del M3U representa una ruta absoluta.
///
/// En Windows replica `ntpath.isabs`: una ruta con letra de unidad seguida de
/// separador (`C:/...`) o que empieza por `/` o `\`. En el resto de sistemas
/// replica `posixpath.isabs` (empieza por `/`).
pub fn is_absolute_line(line: &str) -> bool {
    if line.is_empty() {
        return false;
    }
    #[cfg(windows)]
    {
        let bytes = line.as_bytes();
        if bytes.len() >= 2 && bytes[1] == b':' && bytes[0].is_ascii_alphabetic() {
            return bytes
                .get(2)
                .map(|byte| *byte == b'/' || *byte == b'\\')
                .unwrap_or(false);
        }
        matches!(bytes[0], b'/' | b'\\')
    }
    #[cfg(not(windows))]
    {
        line.starts_with('/')
    }
}

/// Normaliza una ruta de forma equivalente a `os.path.normpath`.
pub fn normalize_path(path: &Path) -> PathBuf {
    let mut prefix: Option<OsString> = None;
    let mut rooted = false;
    let mut parts: Vec<OsString> = Vec::new();

    for component in path.components() {
        match component {
            Component::Prefix(value) => prefix = Some(value.as_os_str().to_os_string()),
            Component::RootDir => rooted = true,
            Component::CurDir => {}
            Component::ParentDir => {
                let can_pop = parts
                    .last()
                    .map(|part| part.as_os_str() != OsStr::new(".."))
                    .unwrap_or(false);
                if can_pop {
                    parts.pop();
                } else if !rooted {
                    parts.push(OsString::from(".."));
                }
            }
            Component::Normal(value) => parts.push(value.to_os_string()),
        }
    }

    let mut normalized = PathBuf::new();
    if let Some(prefix) = prefix {
        normalized.push(prefix);
    }
    if rooted {
        normalized.push(std::path::MAIN_SEPARATOR.to_string());
    }
    for part in parts {
        normalized.push(part);
    }
    if normalized.as_os_str().is_empty() {
        normalized.push(".");
    }
    normalized
}

/// Convierte una ruta en texto con separador `/` (formato del M3U).
pub fn to_forward_slashes(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "/")
}

/// `true` si dos componentes de ruta son iguales según la plataforma.
fn components_equal(a: &str, b: &str) -> bool {
    if cfg!(windows) {
        a.eq_ignore_ascii_case(b)
    } else {
        a == b
    }
}

fn split_components(path: &Path) -> (Option<String>, bool, Vec<String>) {
    let mut prefix = None;
    let mut rooted = false;
    let mut parts = Vec::new();
    for component in path.components() {
        match component {
            Component::Prefix(value) => {
                prefix = Some(value.as_os_str().to_string_lossy().into_owned());
            }
            Component::RootDir => rooted = true,
            Component::CurDir => {}
            Component::ParentDir => parts.push("..".to_string()),
            Component::Normal(value) => parts.push(value.to_string_lossy().into_owned()),
        }
    }
    (prefix, rooted, parts)
}

/// Calcula la ruta de `target` relativa a `base_dir` (ambas normalizadas).
///
/// Si no comparten raíz/unidad, se devuelve `target` normalizada. El resultado
/// nunca es absoluto salvo en ese caso de divergencia.
pub fn relative_to(base_dir: &Path, target: &Path) -> PathBuf {
    let base = normalize_path(base_dir);
    let target_normalized = normalize_path(target);

    let (base_prefix, base_rooted, base_parts) = split_components(&base);
    let (target_prefix, target_rooted, target_parts) = split_components(&target_normalized);

    let same_prefix = match (&base_prefix, &target_prefix) {
        (None, None) => true,
        (Some(a), Some(b)) => components_equal(a, b),
        _ => false,
    };

    if !same_prefix || base_rooted != target_rooted {
        return target_normalized;
    }

    let mut common = 0usize;
    while common < base_parts.len()
        && common < target_parts.len()
        && components_equal(&base_parts[common], &target_parts[common])
    {
        common += 1;
    }

    let mut relative = PathBuf::new();
    for _ in common..base_parts.len() {
        relative.push("..");
    }
    for part in &target_parts[common..] {
        relative.push(part);
    }
    if relative.as_os_str().is_empty() {
        relative.push(".");
    }
    relative
}

/// Clave estable para deduplicar rutas de playlist.
///
/// Normaliza la ruta y usa separador `/`; conserva mayúsculas como el oráculo
/// Python (`normpath(abspath(...))`).
pub fn path_key(path: &Path) -> String {
    to_forward_slashes(&normalize_path(path))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_like_python() {
        assert_eq!(normalize_path(Path::new("a/./b")), PathBuf::from("a/b"));
        assert_eq!(normalize_path(Path::new("a/../b")), PathBuf::from("b"));
        assert_eq!(normalize_path(Path::new("../a")), PathBuf::from("../a"));
        assert_eq!(normalize_path(Path::new("../../a")), PathBuf::from("../../a"));
        assert_eq!(normalize_path(Path::new("")), PathBuf::from("."));
        #[cfg(windows)]
        {
            assert_eq!(
                normalize_path(Path::new(r"C:\a\..\b")),
                PathBuf::from(r"C:\b")
            );
            assert_eq!(normalize_path(Path::new(r"C:\..\b")), PathBuf::from(r"C:\b"));
        }
    }

    #[test]
    fn absolute_detection_matches_ntpath() {
        #[cfg(windows)]
        {
            assert!(is_absolute_line("C:/Users/Example/a.mp3"));
            assert!(is_absolute_line("/home/example/a.flac"));
            assert!(is_absolute_line(r"\\server\share\a.mp3"));
            assert!(!is_absolute_line("C:relative.mp3"));
            assert!(!is_absolute_line("folder/a.mp3"));
        }
        #[cfg(not(windows))]
        {
            assert!(is_absolute_line("/home/example/a.flac"));
            assert!(!is_absolute_line("C:/Users/Example/a.mp3"));
        }
    }

    #[test]
    fn relative_paths() {
        #[cfg(windows)]
        {
            let base = Path::new(r"C:\Music\Playlists");
            assert_eq!(
                relative_to(base, Path::new(r"C:\Music\Library\a.mp3")),
                PathBuf::from("../Library/a.mp3")
            );
            assert_eq!(
                relative_to(base, Path::new(r"C:\Music\Playlists\a.mp3")),
                PathBuf::from("a.mp3")
            );
            assert_eq!(
                relative_to(base, Path::new(r"D:\Other\a.mp3")),
                PathBuf::from(r"D:\Other\a.mp3")
            );
        }
        #[cfg(not(windows))]
        {
            let base = Path::new("/Music/Playlists");
            assert_eq!(
                relative_to(base, Path::new("/Music/Library/a.mp3")),
                PathBuf::from("../Library/a.mp3")
            );
        }
    }
}
