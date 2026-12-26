//! Normalización de artistas heredada de `ytm-downloader/backend/matcher.py`.
//!
//! Se aplica **solo** para consultar proveedores y decidir el fallback; el
//! scoring del matcher usa el `artist` original de [`crate::FileInfo`].
//! Los patrones y el orden de las operaciones replican el oráculo Python.

use std::sync::OnceLock;

use regex::Regex;

fn noise_suffix() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r"(?i)\s*[-\u{2013}\u{2014}]\s*(?:written?(?:\s+officially)?\s+by|writer\s*[:\u{2013}\u{2014}]|composed?\s+by|composer\s*[:\u{2013}\u{2014}]|produced?\s+by|producer\s*[:\u{2013}\u{2014}]).*$",
        )
        .expect("regex de sufijo de ruido válida")
    })
}

fn noise_suffix_bracket() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r"(?i)\s*[\(\[](?:[?\w\s]*?)(?:written\s+by|composed\s+by|produced\s+by|written\s+officially|official(?:ly)?\s+(?:by|video|audio|music\s*video))[\)\]]?\s*$",
        )
        .expect("regex de sufijo entre corchetes válida")
    })
}

fn suffix_noise() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r"(?i)\s*[\(\[](?:original|remix|version|live|acoustic|radio|edit|deluxe|explicit|clean|mono|stereo|remastered|remaster|single|album|bonus)[\)\]]?\s*$",
        )
        .expect("regex de ruido de versión válida")
    })
}

fn noise_separators() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"\s*[,;/&]\s*").expect("regex de separadores válida"))
}

fn multi_artist_separator() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"\s*[&,+]\s*").expect("regex multi-artista válida"))
}

fn noisy_prefixes() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r"(?i)^(?:writer|written|composer|composed|producer|produced|remixed?\s+by|arranged?\s+by):\s*",
        )
        .expect("regex de prefijos ruidosos válida")
    })
}

/// Normaliza un tag de artista ruidoso.
///
/// - `"Artist - Writer: Someone"` → `"Artist"`
/// - `"Artist (Official Video)"` → `"Artist"`
/// - `"A, B & C"` → `"A, B, C"`
/// - `"A, a"` → `"A"` (deduplicación sin distinguir mayúsculas)
/// - `"Writer: Someone"` → sin cambios (si no queda nada, cae al original)
/// - `""`/espacios → `""`
pub fn normalize_artist(raw: &str) -> String {
    if raw.is_empty() {
        return String::new();
    }

    let mut text = raw.trim().to_string();
    if text.is_empty() {
        return String::new();
    }

    let cleaned = noise_suffix().replace(&text, "").trim().to_string();
    if !cleaned.is_empty() {
        text = cleaned;
    }

    let cleaned = noise_suffix_bracket()
        .replace(&text, "")
        .trim()
        .to_string();
    if !cleaned.is_empty() {
        text = cleaned;
    }

    let cleaned = suffix_noise().replace(&text, "").trim().to_string();
    if !cleaned.is_empty() && cleaned.to_lowercase() != text.to_lowercase() {
        text = cleaned;
    }

    let parts: Vec<String> = noise_separators()
        .split(&text)
        .map(str::trim)
        .filter(|part| !part.is_empty())
        .map(str::to_string)
        .collect();

    if parts.is_empty() {
        return raw.trim().to_string();
    }

    let filtered: Vec<&String> = parts
        .iter()
        .filter(|part| !noisy_prefixes().is_match(part))
        .collect();

    if filtered.is_empty() {
        return parts
            .first()
            .cloned()
            .unwrap_or_else(|| raw.trim().to_string());
    }

    let mut seen: Vec<String> = Vec::new();
    let mut deduped: Vec<String> = Vec::new();
    for part in filtered {
        let key = part.to_lowercase();
        if !seen.contains(&key) {
            seen.push(key);
            deduped.push(part.clone());
        }
    }

    deduped.join(", ")
}

/// Parte un artista normalizado en artistas individuales para el fallback.
///
/// El oráculo usa `re.split(r"\s*[&,+]\s*", ...)` y descarta vacíos.
pub fn artist_parts(normalized_artist: &str) -> Vec<String> {
    multi_artist_separator()
        .split(normalized_artist)
        .map(str::trim)
        .filter(|part| !part.is_empty())
        .map(str::to_string)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalization_cases_match_oracle() {
        let cases = [
            ("Artist - Writer: Someone", "Artist"),
            ("Artist (Official Video)", "Artist"),
            ("Artist (Remix)", "Artist"),
            ("Artist - Live", "Artist - Live"),
            ("A, B & C", "A, B, C"),
            ("A; B / C", "A, B, C"),
            ("A & B", "A, B"),
            ("A, a", "A"),
            ("Writer: Someone", "Writer: Someone"),
            ("Artist - Composer: X", "Artist"),
            ("Artist feat. Guest", "Artist feat. Guest"),
            ("  ", ""),
            ("Los Niños", "Los Niños"),
        ];
        for (input, expected) in cases {
            assert_eq!(normalize_artist(input), expected, "entrada {input:?}");
        }
    }

    #[test]
    fn empty_and_none_like_inputs() {
        assert_eq!(normalize_artist(""), "");
        assert_eq!(normalize_artist("\t \n"), "");
    }

    #[test]
    fn artist_parts_split_and_trim() {
        assert_eq!(
            artist_parts("A, B & C+D"),
            vec!["A".to_string(), "B".to_string(), "C".to_string(), "D".to_string()]
        );
        assert!(artist_parts("   ").is_empty());
    }
}
