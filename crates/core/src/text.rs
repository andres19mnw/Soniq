//! Similitud de texto compatible con `rapidfuzz.fuzz.token_sort_ratio`.
//!
//! `RapidFuzz` no tiene equivalente exacto en un crate Rust, así que se
//! reimplementa el algoritmo relevante:
//!
//! 1. El llamador ya aplica `.lower()` (aquí se vuelve a aplicar por seguridad).
//! 2. Se parte por espacios en blanco, se ordenan los tokens y se unen con un
//!    espacio (`token_sort`). Los tokens conservan su puntuación, igual que
//!    `RapidFuzz` cuando `processor=None`.
//! 3. La similitud es la distancia `Indel` normalizada por la suma de
//!    longitudes: `ratio = 1 - (a.len + b.len - 2*lcs) / (a.len + b.len)`.
//!    Esto equivale a `2*lcs / (a.len + b.len)` y usa puntos de código Unicode.
//!
//! Calibrado contra `tests/fixtures/matcher/golden_cases.json` (RapidFuzz
//! 3.14.5): `"After Hours"` vs `"After Hours (Deluxe)"` → `0.709677`.

/// Longitud de la subsecuencia común más larga, medida en `char`.
fn lcs_len(a: &[char], b: &[char]) -> usize {
    if a.is_empty() || b.is_empty() {
        return 0;
    }
    // Dos filas para O(min(n, m)) memoria.
    let (short, long) = if a.len() <= b.len() { (a, b) } else { (b, a) };
    let mut previous = vec![0usize; short.len() + 1];
    let mut current = vec![0usize; short.len() + 1];
    for &c_long in long {
        for (index, &c_short) in short.iter().enumerate() {
            current[index + 1] = if c_short == c_long {
                previous[index] + 1
            } else {
                previous[index + 1].max(current[index])
            };
        }
        std::mem::swap(&mut previous, &mut current);
        current.fill(0);
    }
    previous[short.len()]
}

/// Normaliza un texto al formato que compara `RapidFuzz::token_sort_ratio`:
/// minúsculas, tokens separados por espacios, ordenados y unidos por un espacio.
pub fn token_sort(value: &str) -> String {
    let lowered = value.to_lowercase();
    let mut tokens: Vec<&str> = lowered.split_whitespace().collect();
    tokens.sort_unstable();
    tokens.join(" ")
}

/// Ratio de similitud `token_sort` en el rango `0.0..=1.0`.
///
/// Devuelve `0.0` si alguna de las cadenas queda vacía tras normalizar, igual
/// que `matcher._string_similarity` en el oráculo Python.
pub fn token_sort_ratio(a: &str, b: &str) -> f64 {
    let left = token_sort(a);
    let right = token_sort(b);
    if left.is_empty() || right.is_empty() {
        return 0.0;
    }
    let left_chars: Vec<char> = left.chars().collect();
    let right_chars: Vec<char> = right.chars().collect();
    let lcs = lcs_len(&left_chars, &right_chars);
    let total = left_chars.len() + right_chars.len();
    (2.0 * lcs as f64) / total as f64
}

/// Similitud de texto del matcher (`_string_similarity`).
pub fn string_similarity(a: &str, b: &str) -> f64 {
    if a.is_empty() || b.is_empty() {
        return 0.0;
    }
    token_sort_ratio(a, b)
}

/// Normaliza un título para comparación: minúsculas y espacios colapsados.
///
/// Se usa para resolver entradas del `.m3u` (o rutas) contra pistas por
/// título, donde solo importan mayúsculas/espacios, no el orden de tokens.
pub fn normalize_track_title(text: &str) -> String {
    text.to_lowercase()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

/// Redondeo decimal equivalente a `round(value, decimals)` de Python.
///
/// Python redondea el valor binario exacto con desempate al par; `format!` en
/// Rust usa la misma política, así que se formatea y se vuelve a parsear.
pub fn round_decimal(value: f64, decimals: u32) -> f64 {
    if !value.is_finite() {
        return value;
    }
    let formatted = format!("{value:.decimals$}", decimals = decimals as usize);
    formatted.parse::<f64>().unwrap_or(value)
}

/// Redondeo a 4 decimales, como usa el matcher antes de ordenar.
pub fn round_confidence(value: f64) -> f64 {
    round_decimal(value, 4)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn approx(a: f64, b: f64) {
        assert!((a - b).abs() < 1e-9, "{a} != {b}");
    }

    #[test]
    fn token_sort_matches_rapidfuzz_examples() {
        approx(token_sort_ratio("After Hours", "After Hours (Deluxe)"), 0.709_677_419_354_838_7);
        approx(token_sort_ratio("Song A", "Completely Different"), 0.153_846_153_846_153_85);
        approx(token_sort_ratio("Artist A", "Other Artist"), 0.6);
        approx(token_sort_ratio("Cancion del Mar", "Canción del Mar"), 0.933_333_333_333_333_2);
        approx(token_sort_ratio("Los Ninos", "Los Niños"), 0.888_888_888_888_888_8);
        approx(token_sort_ratio("", "x"), 0.0);
    }

    #[test]
    fn token_sort_is_order_insensitive() {
        approx(token_sort_ratio("Bohemian Rhapsody", "rhapsody bohemian"), 1.0);
    }

    #[test]
    fn round_matches_python_half_even() {
        assert_eq!(round_confidence(0.900_000_000_000_000_1), 0.9);
        assert_eq!(round_confidence(0.951_000_000_000_000_1), 0.951);
        // 2.5 y 3.5 al entero: Python redondea al par.
        assert_eq!(round_decimal(2.5, 0), 2.0);
        assert_eq!(round_decimal(3.5, 0), 4.0);
    }
}
