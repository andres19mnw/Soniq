//! Utilidades de tiempos de archivo (`atime_ns`/`mtime_ns`) compartidas por
//! `soniq-m3u` y `soniq-tags` para implementar `preserve_mtime`.

use std::fs::{File, FileTimes, OpenOptions};
use std::io;
use std::path::Path;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// Marca temporal completa de un archivo, en nanosegundos desde `UNIX_EPOCH`.
///
/// Se admiten valores negativos para fechas anteriores a 1970.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FileTimestamp {
    pub atime_ns: i128,
    pub mtime_ns: i128,
}

/// Convierte un `SystemTime` en nanosegundos desde `UNIX_EPOCH`.
pub fn system_time_to_ns(time: SystemTime) -> i128 {
    match time.duration_since(UNIX_EPOCH) {
        Ok(duration) => duration.as_nanos() as i128,
        Err(err) => -(err.duration().as_nanos() as i128),
    }
}

/// Convierte nanosegundos desde `UNIX_EPOCH` en un `SystemTime`.
pub fn ns_to_system_time(ns: i128) -> SystemTime {
    let duration = Duration::from_nanos(ns.unsigned_abs() as u64);
    if ns >= 0 {
        UNIX_EPOCH + duration
    } else {
        UNIX_EPOCH - duration
    }
}

/// Captura `atime_ns`/`mtime_ns` de un archivo existente.
pub fn capture_file_times(path: impl AsRef<Path>) -> io::Result<FileTimestamp> {
    let metadata = std::fs::metadata(path.as_ref())?;
    let mtime = metadata.modified()?;
    let atime = metadata.accessed().unwrap_or(mtime);
    Ok(FileTimestamp {
        atime_ns: system_time_to_ns(atime),
        mtime_ns: system_time_to_ns(mtime),
    })
}

/// Restaura `atime_ns`/`mtime_ns` capturados previamente.
pub fn restore_file_times(path: impl AsRef<Path>, timestamp: FileTimestamp) -> io::Result<()> {
    let file = OpenOptions::new().write(true).open(path.as_ref())?;
    apply_file_times(&file, timestamp)
}

/// Aplica los tiempos a un `File` ya abierto (útil tras escribir contenido).
pub fn apply_file_times(file: &File, timestamp: FileTimestamp) -> io::Result<()> {
    let times = FileTimes::new()
        .set_accessed(ns_to_system_time(timestamp.atime_ns))
        .set_modified(ns_to_system_time(timestamp.mtime_ns));
    file.set_times(times)
}

/// Instante actual en milisegundos desde `UNIX_EPOCH`.
pub fn now_unix_ms() -> i64 {
    match SystemTime::now().duration_since(UNIX_EPOCH) {
        Ok(duration) => duration.as_millis() as i64,
        Err(_) => 0,
    }
}

/// Instante actual en segundos desde `UNIX_EPOCH`.
pub fn now_unix_secs() -> i64 {
    match SystemTime::now().duration_since(UNIX_EPOCH) {
        Ok(duration) => duration.as_secs() as i64,
        Err(_) => 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn temp_file(name: &str) -> std::path::PathBuf {
        let mut path = std::env::temp_dir();
        path.push(format!(
            "soniq-core-fs-time-{}-{}-{}",
            std::process::id(),
            now_unix_ms(),
            name
        ));
        let mut file = File::create(&path).unwrap();
        file.write_all(b"soniq").unwrap();
        path
    }

    #[test]
    fn capture_and_restore_times() {
        let path = temp_file("restore");
        let known = FileTimestamp {
            atime_ns: 1_700_000_000_123_456_700,
            mtime_ns: 1_700_000_000_765_432_100,
        };
        restore_file_times(&path, known).unwrap();

        let captured = capture_file_times(&path).unwrap();
        // Windows conserva 100 ns de resolución: comparar con tolerancia de 100 ns.
        assert!((captured.mtime_ns - known.mtime_ns).abs() <= 100);
        assert!((captured.atime_ns - known.atime_ns).abs() <= 100);

        restore_file_times(&path, captured).unwrap();
        assert_eq!(capture_file_times(&path).unwrap(), captured);

        std::fs::remove_file(&path).unwrap();
    }

    #[test]
    fn ns_conversion_roundtrip() {
        for ns in [0_i128, 1_700_000_000_000_000_000, 100] {
            assert_eq!(system_time_to_ns(ns_to_system_time(ns)), ns);
        }
    }
}
