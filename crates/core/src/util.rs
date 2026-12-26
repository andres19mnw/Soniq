//! Utilidades de formato compartidas.

/// Formatea una duración en milisegundos como `MM:SS`.
///
/// Reproduce el comportamiento de `playlist-manager`:
/// - trunca los segundos (`int(seconds)`),
/// - trunca cada parte al entero,
/// - los minutos pueden superar 59 (`3661.7 s -> "61:01"`),
/// - valores ausentes/negativos se muestran como `"00:00"`.
pub fn format_duration_ms(duration_ms: i64) -> String {
    format_duration_seconds(duration_ms as f64 / 1000.0)
}

/// Formatea una duración en segundos como `MM:SS` (ver [`format_duration_ms`]).
pub fn format_duration_seconds(duration_seconds: f64) -> String {
    if !duration_seconds.is_finite() || duration_seconds <= 0.0 {
        return "00:00".to_string();
    }
    let total_seconds = duration_seconds.trunc() as i64;
    let minutes = total_seconds / 60;
    let seconds = total_seconds % 60;
    format!("{minutes:02}:{seconds:02}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_like_legacy_oracle() {
        assert_eq!(format_duration_ms(0), "00:00");
        assert_eq!(format_duration_ms(244_000), "04:04");
        assert_eq!(format_duration_ms(354_000), "05:54");
        assert_eq!(format_duration_ms(3_661_700), "61:01");
        assert_eq!(format_duration_ms(59_900), "00:59");
        assert_eq!(format_duration_seconds(59.999), "00:59");
        assert_eq!(format_duration_seconds(-5.0), "00:00");
    }
}
