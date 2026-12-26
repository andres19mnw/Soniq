//! Cálculo de `mtime` secuencial para el delta nuevo.
//!
//! Solo se aplica a pistas `new_pending`. La lista se invierte para que
//! la primera pista nueva en el `.m3u` reciba el `mtime` más reciente.

use soniq_core::fs_time::now_unix_ms;

/// Calcula las asignaciones de `mtime` secuencial para el delta nuevo.
///
/// `new_pending` son los video_ids en el orden en que aparecen en el `.m3u`.
/// Se invierte la lista internamente: la primera pista del `.m3u` recibe el
/// `mtime` más reciente (`now`), y cada pista siguiente recibe
/// `interval_ms` menos.
///
/// `base_time_ms` permite inyectar el tiempo base en tests (por defecto `now`).
///
/// Devuelve `Vec<(video_id, mtime_ns)>` en el **orden original del `.m3u`**.
pub fn compute_mtime_assignments(
    new_pending: &[String],
    interval_ms: u64,
    base_time_ms: Option<i64>,
) -> Vec<(String, i64)> {
    let base = base_time_ms.unwrap_or_else(now_unix_ms);
    let n = new_pending.len();

    if n == 0 {
        return Vec::new();
    }

    // Calcular mtime para cada pista en el orden original del .m3u.
    // Índice 0 (primero en .m3u) → mtime más reciente (now).
    // Último en .m3u → mtime más antiguo (now - (n-1)*interval_ms).
    let mut assignments: Vec<(String, i64)> = Vec::with_capacity(n);
    for (i, video_id) in new_pending.iter().enumerate() {
        let offset_ms = i as i64 * interval_ms as i64;
        let mtime_ms = base - offset_ms;
        let mtime_ns = mtime_ms * 1_000_000;
        assignments.push((video_id.clone(), mtime_ns));
    }

    assignments
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_list_returns_empty() {
        let result = compute_mtime_assignments(&[], 2_000, Some(1_000_000_000_000));
        assert!(result.is_empty());
    }

    #[test]
    fn single_track_gets_base_time() {
        let result = compute_mtime_assignments(&["vid1".to_string()], 2_000, Some(1_000_000_000_000));
        assert_eq!(result.len(), 1);
        assert_eq!(result[0].0, "vid1");
        assert_eq!(result[0].1, 1_000_000_000_000_000_000); // ms * 1_000_000 = ns
    }

    #[test]
    fn first_track_gets_most_recent_mtime() {
        let base_ms = 1_000_000_000_000;
        let interval_ms = 2_000;
        let result = compute_mtime_assignments(
            &["vid_a".to_string(), "vid_b".to_string(), "vid_c".to_string()],
            interval_ms,
            Some(base_ms),
        );

        assert_eq!(result.len(), 3);

        // vid_a es primero en .m3u → mtime más reciente
        assert_eq!(result[0].0, "vid_a");
        assert_eq!(result[0].1, base_ms * 1_000_000);

        // vid_b es segundo → mtime - interval
        assert_eq!(result[1].0, "vid_b");
        assert_eq!(result[1].1, (base_ms - interval_ms as i64) * 1_000_000);

        // vid_c es tercero → mtime - 2*interval
        assert_eq!(result[2].0, "vid_c");
        assert_eq!(result[2].1, (base_ms - 2 * interval_ms as i64) * 1_000_000);
    }

    #[test]
    fn uses_current_time_when_base_not_provided() {
        let result = compute_mtime_assignments(&["vid1".to_string()], 2_000, None);
        assert_eq!(result.len(), 1);
        let now = now_unix_ms();
        let expected_ns = now * 1_000_000;
        // Permitir pequeña diferencia por ejecución entre llamadas
        assert!((result[0].1 - expected_ns).abs() < 1_000_000_000, "mtime demasiado lejos de ahora");
    }

    #[test]
    fn default_interval_is_2000_ms() {
        let base_ms = 1_000_000_000_000;
        let result = compute_mtime_assignments(
            &["a".to_string(), "b".to_string()],
            crate::DEFAULT_INTERVAL_MS,
            Some(base_ms),
        );
        assert_eq!(result[1].1, (base_ms - 2_000) * 1_000_000);
    }
}
