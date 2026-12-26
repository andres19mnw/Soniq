//! Normalización de rutas para claves estables de SQLite.
//!
//! Los snapshots heredados escriben separadores nativos (`\`) mientras que los
//! `.m3u` usan `/`; el importador acepta ambos y normaliza antes de comparar.

use std::path::Path;

/// Normaliza una ruta a separadores `/`, colapsando `.` y `..` sin tocar
/// mayúsculas. Es la forma que se persiste en columnas de ruta.
pub fn normalize_path_display(path: &str) -> String {
    let unified = path.trim().replace('\\', "/");
    if unified.is_empty() {
        return String::new();
    }

    let bytes = unified.as_bytes();
    let has_drive = bytes.len() >= 2 && bytes[1] == b':' && bytes[0].is_ascii_alphabetic();
    let absolute = has_drive || unified.starts_with('/');

    let mut drive: Option<&str> = None;
    let mut rest = unified.as_str();
    if has_drive {
        drive = Some(&unified[..2]);
        rest = &unified[2..];
    }

    let mut parts: Vec<&str> = Vec::new();
    for part in rest.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                let can_pop = parts
                    .last()
                    .map(|last| *last != "..")
                    .unwrap_or(false);
                if can_pop {
                    parts.pop();
                } else if !absolute {
                    parts.push("..");
                }
            }
            other => parts.push(other),
        }
    }

    let mut output = String::new();
    if let Some(drive) = drive {
        output.push_str(drive);
    }
    if absolute {
        output.push('/');
    }
    output.push_str(&parts.join("/"));
    if output.is_empty() {
        output.push('.');
    }
    output
}

/// Clave única para deduplicar rutas en SQLite.
///
/// En Windows se pliega a minúsculas para que `C:\Music` y `c:\music` sean la
/// misma entrada, igual que el sistema de archivos.
pub fn normalize_path_key(path: &str) -> String {
    let display = normalize_path_display(path);
    if cfg!(windows) {
        display.to_lowercase()
    } else {
        display
    }
}

/// Título derivado del nombre de archivo (stem), usado al importar playlists.
pub fn title_from_path(path: &str) -> String {
    let trimmed = path.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    Path::new(trimmed)
        .file_stem()
        .map(|stem| stem.to_string_lossy().into_owned())
        .filter(|stem| !stem.is_empty())
        .unwrap_or_else(|| trimmed.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_separators_and_dots() {
        assert_eq!(
            normalize_path_display(r"C:\Music\Playlists\..\Library\.\a.mp3"),
            "C:/Music/Library/a.mp3"
        );
        assert_eq!(normalize_path_display("./a//b/../c"), "a/c");
        assert_eq!(normalize_path_display("../a"), "../a");
        assert_eq!(normalize_path_display("/home/example/a.flac"), "/home/example/a.flac");
        assert_eq!(normalize_path_display(""), "");
    }

    #[test]
    fn keys_fold_case_on_windows() {
        let a = normalize_path_key(r"C:\Music\A.mp3");
        let b = normalize_path_key("C:/music/a.mp3");
        if cfg!(windows) {
            assert_eq!(a, b);
        } else {
            assert_ne!(a, b);
        }
    }

    #[test]
    fn title_uses_file_stem() {
        assert_eq!(
            title_from_path(r"C:\Users\Example\Music\Playlists\roadtrip.m3u"),
            "roadtrip"
        );
        assert_eq!(title_from_path("ñandú.m3u8"), "ñandú");
    }
}
