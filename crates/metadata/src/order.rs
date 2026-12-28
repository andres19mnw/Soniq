//! Orden `mtime`: estampado monotónico con intervalo y piso por carpeta.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use soniq_core::fs_time::{now_unix_ms, restore_file_times, FileTimestamp};

use crate::scan::is_audio_path;
use crate::Result;

/// Intervalo por defecto entre pistas (2 s, igual que YTDL).
pub const DEFAULT_ORDER_INTERVAL_MS: u64 = 2000;

/// `mtime` estampado para una ruta.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StampedMtime {
    pub path: PathBuf,
    pub mtime_ms: i64,
}

/// Resultado de aplicar un orden `mtime`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ApplyOrderResult {
    pub applied: usize,
    pub requested: usize,
    pub interval_ms: u64,
    pub stamped: Vec<StampedMtime>,
    pub errors: Vec<String>,
}

/// Reloj monotónico compartido entre llamadas de orden `mtime`.
#[derive(Debug, Default, Clone)]
pub struct MtimeStamper {
    last_stamped_ms: Option<i64>,
}

impl MtimeStamper {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn last_stamped_ms(&self) -> Option<i64> {
        self.last_stamped_ms
    }

    /// Aplica un orden usando el reloj del sistema.
    ///
    /// `paths` va en el orden visible deseado: la **primera** ruta recibe el
    /// `mtime` más reciente y aparece primero al ordenar por fecha descendente.
    pub fn apply_order(&mut self, paths: &[PathBuf], interval_ms: u64) -> ApplyOrderResult {
        self.apply_order_with_clock(paths, interval_ms, || now_unix_ms())
    }

    /// Variante determinista con un reloj fijo inyectado (tests).
    pub fn apply_order_at(
        &mut self,
        paths: &[PathBuf],
        interval_ms: u64,
        now_ms: i64,
    ) -> ApplyOrderResult {
        self.apply_order_with_clock(paths, interval_ms, || now_ms)
    }

    fn apply_order_with_clock<F: FnMut() -> i64>(
        &mut self,
        paths: &[PathBuf],
        interval_ms: u64,
        mut clock: F,
    ) -> ApplyOrderResult {
        let interval_ms = interval_ms.max(1);
        let interval = interval_ms as i64;
        let requested = paths.len();
        if paths.is_empty() {
            return ApplyOrderResult {
                applied: 0,
                requested: 0,
                interval_ms,
                stamped: Vec::new(),
                errors: Vec::new(),
            };
        }

        // Piso por carpeta: mtime máximo entre audios directos, calculado una
        // sola vez por carpeta antes de estampar.
        let mut folder_floors: HashMap<PathBuf, i64> = HashMap::new();
        for path in paths {
            let folder = path
                .parent()
                .map(Path::to_path_buf)
                .unwrap_or_else(|| PathBuf::from("."));
            folder_floors
                .entry(folder.clone())
                .or_insert_with(|| folder_max_mtime_ms(&folder));
        }

        let mut results: Vec<Option<StampedMtime>> = vec![None; requested];
        let mut errors = Vec::new();

        // Se estampa del último visible al primero para que el primero reciba
        // el timestamp más reciente (orden visual = fecha descendente).
        for index in (0..requested).rev() {
            let path = &paths[index];
            if !path.exists() {
                errors.push(format!("not found: {}", path.display()));
                continue;
            }
            let folder = path
                .parent()
                .map(Path::to_path_buf)
                .unwrap_or_else(|| PathBuf::from("."));
            let disk_max = folder_floors.get(&folder).copied().unwrap_or(0);
            let now = clock();
            let mut floor = now.max(disk_max);
            if let Some(last) = self.last_stamped_ms {
                floor = floor.max(last);
            }
            let target_ms = floor.saturating_add(interval);
            self.last_stamped_ms = Some(target_ms);

            let ns = target_ms as i128 * 1_000_000;
            let times = FileTimestamp {
                atime_ns: ns,
                mtime_ns: ns,
            };
            if let Err(error) = restore_file_times(path, times) {
                errors.push(format!("{}: {error}", path.display()));
                continue;
            }
            results[index] = Some(StampedMtime {
                path: path.clone(),
                mtime_ms: target_ms,
            });
        }

        let stamped: Vec<StampedMtime> = results.into_iter().flatten().collect();
        ApplyOrderResult {
            applied: stamped.len(),
            requested,
            interval_ms,
            stamped,
            errors,
        }
    }
}

/// `mtime` máximo (ms) entre los archivos de audio directos de la carpeta.
fn folder_max_mtime_ms(folder: &Path) -> i64 {
    let Ok(entries) = std::fs::read_dir(folder) else {
        return 0;
    };
    let mut max_mtime = 0i64;
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_file() || !is_audio_path(&path) {
            continue;
        }
        let Ok(metadata) = entry.metadata() else {
            continue;
        };
        let Ok(modified) = metadata.modified() else {
            continue;
        };
        let Ok(duration) = modified.duration_since(std::time::UNIX_EPOCH) else {
            continue;
        };
        max_mtime = max_mtime.max(duration.as_millis() as i64);
    }
    max_mtime
}

/// Aplica orden `mtime` con un estado monotónico nuevo.
pub fn apply_order(paths: &[PathBuf], interval_ms: u64) -> ApplyOrderResult {
    MtimeStamper::new().apply_order(paths, interval_ms)
}

/// Ordena las rutas escaneadas según un `.m3u`: primero las entradas de la
/// playlist en su orden (coincidencia por ruta o nombre sin distinguir
/// mayúsculas), luego el resto de archivos escaneados en su orden original.
pub fn order_paths_by_m3u(m3u_path: &Path, scanned_files: &[PathBuf]) -> Result<Vec<PathBuf>> {
    let entries = soniq_m3u::parse_file(m3u_path)?;
    let mut by_key: HashMap<String, usize> = HashMap::new();
    let mut by_name: HashMap<String, Vec<usize>> = HashMap::new();
    for (index, path) in scanned_files.iter().enumerate() {
        let key = soniq_m3u::path_key(path).to_lowercase();
        by_key.insert(key, index);
        if let Some(name) = path.file_name().and_then(|value| value.to_str()) {
            by_name.entry(name.to_lowercase()).or_default().push(index);
        }
    }

    let mut used = vec![false; scanned_files.len()];
    let mut ordered: Vec<PathBuf> = Vec::new();
    for entry in entries {
        let key = soniq_m3u::path_key(&entry.path).to_lowercase();
        let mut matched = by_key.get(&key).copied();
        if matched.is_none() {
            if let Some(name) = entry
                .path
                .file_name()
                .and_then(|value| value.to_str())
                .map(str::to_lowercase)
            {
                if let Some(indices) = by_name.get(&name) {
                    matched = indices.iter().copied().find(|index| !used[*index]);
                }
            }
        }
        if let Some(index) = matched {
            if !used[index] {
                used[index] = true;
                ordered.push(scanned_files[index].clone());
            }
        }
    }
    for (index, path) in scanned_files.iter().enumerate() {
        if !used[index] {
            ordered.push(path.clone());
        }
    }
    Ok(ordered)
}

/// Aplica el orden M3U sobre los archivos escaneados: los de la playlist
/// primero (en su orden) y luego los no listados, con la primera pista de la
/// playlist recibiendo el `mtime` más reciente.
pub fn apply_order_from_m3u(
    stamper: &mut MtimeStamper,
    m3u_path: &Path,
    scanned_files: &[PathBuf],
    interval_ms: u64,
) -> Result<ApplyOrderResult> {
    let ordered = order_paths_by_m3u(m3u_path, scanned_files)?;
    Ok(stamper.apply_order(&ordered, interval_ms))
}
