//! Matcher nativo de Soniq.
//!
//! Porta `ytm-downloader/backend/matcher.py` manteniendo pesos, tolerancia,
//! umbrales, desempate de proveedores y reglas de fusión.

use crate::models::{FileInfo, MatchCandidate, Provider};
use crate::text::{round_confidence, string_similarity};

/// Peso de la similitud de título.
pub const WEIGHT_TITLE: f64 = 0.4;
/// Peso de la similitud de artista.
pub const WEIGHT_ARTIST: f64 = 0.3;
/// Peso de la similitud de duración.
pub const WEIGHT_DURATION: f64 = 0.2;
/// Peso de la similitud de álbum.
pub const WEIGHT_ALBUM: f64 = 0.1;

/// Diferencia de duración (ms) a partir de la cual la similitud es `0.0`.
pub const DURATION_TOLERANCE_MS: f64 = 10_000.0;

/// Confianza mínima para rellenar campos desde otro candidato.
pub const MERGE_MIN_CONFIDENCE: f64 = 0.550;

/// Confianza mínima para marcar el mejor candidato como "recomendado".
pub const RECOMMENDED_THRESHOLD: f64 = 0.9;

/// Umbral porcentual de auto-escritura (comparación estrictamente mayor).
pub const AUTO_WRITE_THRESHOLD_PCT: f64 = 80.0;

/// Componentes individuales de la puntuación de un candidato.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ScoreComponents {
    pub title: f64,
    pub artist: f64,
    pub duration: f64,
    pub album: f64,
}

impl ScoreComponents {
    /// Suma ponderada de los componentes (sin redondear).
    pub fn weighted(&self) -> f64 {
        WEIGHT_TITLE * self.title
            + WEIGHT_ARTIST * self.artist
            + WEIGHT_DURATION * self.duration
            + WEIGHT_ALBUM * self.album
    }
}

/// Similitud de duración idéntica a `_duration_similarity`.
///
/// Si falta alguna duración o es `0`, devuelve `0.0`; si no,
/// `max(0.0, 1.0 - abs(diff_ms) / 10_000)`.
pub fn duration_similarity(a_ms: i64, b_ms: i64) -> f64 {
    if a_ms == 0 || b_ms == 0 {
        return 0.0;
    }
    let diff = (a_ms - b_ms).unsigned_abs() as f64;
    (1.0 - diff / DURATION_TOLERANCE_MS).max(0.0)
}

/// Calcula los componentes de similitud de un candidato.
pub fn score_components(file: &FileInfo, candidate: &MatchCandidate) -> ScoreComponents {
    ScoreComponents {
        title: string_similarity(&file.title, &candidate.title),
        artist: string_similarity(&file.artist, &candidate.artist),
        duration: duration_similarity(file.duration_ms, candidate.duration_ms),
        album: string_similarity(&file.album, &candidate.album),
    }
}

/// Confianza sin redondear de un candidato (`score_candidate`).
pub fn score_candidate(file: &FileInfo, candidate: &MatchCandidate) -> f64 {
    score_components(file, candidate).weighted()
}

/// Confianza redondeada a 4 decimales, como se persiste y ordena.
pub fn confidence(file: &FileInfo, candidate: &MatchCandidate) -> f64 {
    round_confidence(score_candidate(file, candidate))
}

/// Puntúa y ordena candidatos en el sitio.
///
/// Orden: `(-confidence, provider_rank)` con desempate estable
/// **Apple > Spotify > Deezer > otros**.
pub fn score_and_sort(file: &FileInfo, candidates: &mut [MatchCandidate]) {
    for candidate in candidates.iter_mut() {
        candidate.confidence = Some(round_confidence(score_candidate(file, candidate)));
    }
    candidates.sort_by(|a, b| {
        let by_confidence = b.confidence_or_zero().total_cmp(&a.confidence_or_zero());
        by_confidence.then_with(|| a.source.rank().cmp(&b.source.rank()))
    });
}

/// Devuelve una copia puntuada y ordenada de los candidatos.
pub fn scored(file: &FileInfo, mut candidates: Vec<MatchCandidate>) -> Vec<MatchCandidate> {
    score_and_sort(file, &mut candidates);
    candidates
}

/// `true` si el mejor candidato alcanza el umbral de recomendación (`>= 0.9`).
pub fn best_match_is_recommended(candidates: &[MatchCandidate]) -> bool {
    candidates
        .first()
        .map(|candidate| candidate.confidence_or_zero() >= RECOMMENDED_THRESHOLD)
        .unwrap_or(false)
}

/// Regla de auto-escritura: `confidence * 100 > 80` (estrictamente mayor) y
/// `title`, `artist`, `album` y `cover_url` no vacíos.
///
/// La comparación de cadenas replica la veracidad de Python: solo la cadena
/// vacía cuenta como ausente (los espacios en blanco son válidos).
pub fn is_auto_write_eligible_with_threshold(
    candidate: &MatchCandidate,
    threshold_pct: f64,
) -> bool {
    candidate.confidence_or_zero() * 100.0 > threshold_pct
        && !candidate.title.is_empty()
        && !candidate.artist.is_empty()
        && !candidate.album.is_empty()
        && candidate
            .cover_url
            .as_deref()
            .map(|url| !url.is_empty())
            .unwrap_or(false)
}

pub fn is_auto_write_eligible(candidate: &MatchCandidate) -> bool {
    is_auto_write_eligible_with_threshold(candidate, AUTO_WRITE_THRESHOLD_PCT)
}

/// Elige el primer candidato elegible para auto-escritura.
///
/// Se asume que `candidates` ya viene ordenado por [`score_and_sort`]; ante
/// empate gana el primero (Apple > Spotify > Deezer).
pub fn auto_write_pick(candidates: &[MatchCandidate]) -> Option<&MatchCandidate> {
    auto_write_pick_with_threshold(candidates, AUTO_WRITE_THRESHOLD_PCT)
}

/// Variante de [`auto_write_pick`] con umbral porcentual configurable
/// (comparación estrictamente mayor: `confidence * 100 > threshold_pct`).
pub fn auto_write_pick_with_threshold(
    candidates: &[MatchCandidate],
    threshold_pct: f64,
) -> Option<&MatchCandidate> {
    candidates
        .iter()
        .find(|candidate| is_auto_write_eligible_with_threshold(candidate, threshold_pct))
}

/// Límites por proveedor: `(query_limit, min_results_for_fallback)`.
pub fn provider_limits(provider: &Provider) -> (usize, usize) {
    match provider {
        Provider::Spotify => (2, 2),
        Provider::Deezer => (1, 1),
        Provider::Apple => (1, 1),
        Provider::Other(_) => (5, 1),
    }
}

/// Campos que la fusión puede rellenar cuando el elegido los trae vacíos.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FillableField {
    Album,
    AlbumArtist,
    Year,
    Genre,
    TrackNumber,
    DiscNumber,
    Isrc,
    Composer,
    DurationMs,
    CoverUrl,
}

/// Orden de los campos rellenables, igual que `FILLABLE_FIELDS` del oráculo.
pub const FILLABLE_FIELDS: [FillableField; 10] = [
    FillableField::Album,
    FillableField::AlbumArtist,
    FillableField::Year,
    FillableField::Genre,
    FillableField::TrackNumber,
    FillableField::DiscNumber,
    FillableField::Isrc,
    FillableField::Composer,
    FillableField::DurationMs,
    FillableField::CoverUrl,
];

fn is_present_string(value: &Option<String>) -> bool {
    matches!(value, Some(text) if !text.is_empty())
}

/// Indica si un campo del candidato elegido ya tiene valor.
fn field_is_present(candidate: &MatchCandidate, field: FillableField) -> bool {
    match field {
        FillableField::Album => !candidate.album.is_empty(),
        FillableField::AlbumArtist => is_present_string(&candidate.album_artist),
        FillableField::Year => candidate.year.is_some(),
        FillableField::Genre => is_present_string(&candidate.genre),
        FillableField::TrackNumber => candidate.track_number.is_some(),
        FillableField::DiscNumber => candidate.disc_number.is_some(),
        FillableField::Isrc => is_present_string(&candidate.isrc),
        FillableField::Composer => is_present_string(&candidate.composer),
        // Paridad con el oráculo: `duration_ms` es numérico y `0` cuenta como
        // valor presente (`0 != ""` en Python), así que nunca se rellena.
        FillableField::DurationMs => true,
        FillableField::CoverUrl => is_present_string(&candidate.cover_url),
    }
}

/// Copia el valor del campo desde `source` al `merged` si trae contenido.
fn fill_field(merged: &mut MatchCandidate, field: FillableField, source: &MatchCandidate) {
    match field {
        FillableField::Album => {
            if !source.album.is_empty() {
                merged.album = source.album.clone();
            }
        }
        FillableField::AlbumArtist => {
            if is_present_string(&source.album_artist) {
                merged.album_artist = source.album_artist.clone();
            }
        }
        FillableField::Year => {
            if source.year.is_some() {
                merged.year = source.year;
            }
        }
        FillableField::Genre => {
            if is_present_string(&source.genre) {
                merged.genre = source.genre.clone();
            }
        }
        FillableField::TrackNumber => {
            if source.track_number.is_some() {
                merged.track_number = source.track_number;
            }
        }
        FillableField::DiscNumber => {
            if source.disc_number.is_some() {
                merged.disc_number = source.disc_number;
            }
        }
        FillableField::Isrc => {
            if is_present_string(&source.isrc) {
                merged.isrc = source.isrc.clone();
            }
        }
        FillableField::Composer => {
            if is_present_string(&source.composer) {
                merged.composer = source.composer.clone();
            }
        }
        FillableField::DurationMs => {
            // Nunca se rellena (ver `field_is_present`).
        }
        FillableField::CoverUrl => {
            if is_present_string(&source.cover_url) {
                merged.cover_url = source.cover_url.clone();
            }
        }
    }
}

fn comma_tokens(value: &str) -> Vec<String> {
    value
        .trim()
        .to_lowercase()
        .split(',')
        .map(str::to_string)
        .collect()
}

/// Indica si `other` contiene estrictamente todos los tokens de `chosen` y
/// además alguno extra (comparación sin distinguir mayúsculas).
fn artist_is_strict_superset(chosen: &str, other: &str) -> bool {
    let chosen_tokens = comma_tokens(chosen);
    let other_tokens = comma_tokens(other);
    chosen_tokens
        .iter()
        .all(|token| other_tokens.contains(token))
        && other_tokens
            .iter()
            .any(|token| !chosen_tokens.contains(token))
}

/// Completa los campos vacíos del candidato elegido usando los demás.
///
/// - `others` son los candidatos restantes de la misma búsqueda (sin el
///   elegido); se ordenan por `(provider_rank, -confidence)`.
/// - Solo se usan candidatos con `confidence >= 0.550`.
/// - Nunca sobrescribe un campo con valor y nunca borra datos.
pub fn merge_missing_fields(chosen: &MatchCandidate, others: &[MatchCandidate]) -> MatchCandidate {
    let mut merged = chosen.clone();
    let mut ordered: Vec<&MatchCandidate> = others.iter().collect();
    ordered.sort_by(|a, b| {
        a.source
            .rank()
            .cmp(&b.source.rank())
            .then_with(|| b.confidence_or_zero().total_cmp(&a.confidence_or_zero()))
    });

    let chosen_artist = merged.artist.trim().to_lowercase();
    if !chosen_artist.is_empty() {
        for other in &ordered {
            if other.confidence_or_zero() < MERGE_MIN_CONFIDENCE {
                continue;
            }
            let other_artist = other.artist.trim().to_lowercase();
            if other_artist.is_empty() || other_artist == chosen_artist {
                continue;
            }
            if artist_is_strict_superset(&chosen_artist, &other_artist) {
                merged.artist = other.artist.clone();
                break;
            }
        }
    }

    for field in FILLABLE_FIELDS {
        if field_is_present(&merged, field) {
            continue;
        }
        for other in &ordered {
            if other.confidence_or_zero() < MERGE_MIN_CONFIDENCE {
                continue;
            }
            if !field_is_present(other, field) {
                continue;
            }
            fill_field(&mut merged, field, other);
            break;
        }
    }

    merged
}

#[cfg(test)]
mod tests {
    use super::*;

    fn candidate(
        source: &str,
        title: &str,
        artist: &str,
        album: &str,
        duration_ms: i64,
    ) -> MatchCandidate {
        MatchCandidate {
            source: Provider::from(source),
            title: title.to_string(),
            artist: artist.to_string(),
            album: album.to_string(),
            duration_ms,
            ..MatchCandidate::default()
        }
    }

    #[test]
    fn duration_similarity_boundaries() {
        assert_eq!(duration_similarity(200_000, 200_000), 1.0);
        assert_eq!(duration_similarity(200_000, 210_000), 0.0);
        assert_eq!(duration_similarity(200_000, 210_001), 0.0);
        assert_eq!(duration_similarity(200_000, 205_000), 0.5);
        assert_eq!(duration_similarity(0, 205_000), 0.0);
        assert_eq!(duration_similarity(200_000, 0), 0.0);
    }

    #[test]
    fn exact_score_and_order() {
        let file = FileInfo::new("Midnight City", "M83", "Hurry Up, We're Dreaming", 244_000);
        let mut candidates = vec![candidate(
            "deezer",
            "Midnight City",
            "M83",
            "Hurry Up, We're Dreaming",
            244_000,
        )];
        candidates[0].cover_url = Some("https://deezer.test/cover.jpg".to_string());
        score_and_sort(&file, &mut candidates);
        assert_eq!(candidates[0].confidence, Some(1.0));
        assert!(best_match_is_recommended(&candidates));
        assert!(is_auto_write_eligible(&candidates[0]));
    }

    #[test]
    fn auto_write_is_strictly_above_80() {
        let file = FileInfo::new("Song", "Artist", "Album", 200_000);
        let mut candidates = vec![candidate("apple", "Song", "Artist", "Album", 210_000)];
        candidates[0].cover_url = Some("https://example.test/cover.jpg".to_string());
        score_and_sort(&file, &mut candidates);
        assert_eq!(candidates[0].confidence, Some(0.8));
        assert!(!is_auto_write_eligible(&candidates[0]));
    }

    #[test]
    fn auto_write_requires_cover_and_album() {
        let file = FileInfo::new("Song", "Artist", "Album", 200_000);
        let mut candidates = vec![candidate("apple", "Song", "Artist", "Album", 200_000)];
        score_and_sort(&file, &mut candidates);
        assert!(best_match_is_recommended(&candidates));
        assert!(!is_auto_write_eligible(&candidates[0]));

        candidates[0].cover_url = Some("https://example.test/cover.jpg".to_string());
        assert!(is_auto_write_eligible(&candidates[0]));

        candidates[0].album.clear();
        assert!(!is_auto_write_eligible(&candidates[0]));
    }

    #[test]
    fn merge_upgrades_artist_and_prefers_apple() {
        let mut chosen = candidate("deezer", "Pressure 9X19", "Pressure 9X19", "", 200_000);
        chosen.confidence = Some(0.92);
        let mut apple = candidate(
            "apple",
            "Pressure 9X19",
            "Pressure 9X19, YOVNGCHIMI",
            "Album X",
            200_000,
        );
        apple.confidence = Some(0.88);
        apple.year = Some(2024);
        apple.cover_url = Some("https://apple.test/x.jpg".to_string());
        let mut spotify = candidate(
            "spotify",
            "Pressure 9X19",
            "Pressure 9X19",
            "Album Y",
            200_000,
        );
        spotify.confidence = Some(0.87);
        spotify.year = Some(2023);
        spotify.cover_url = Some("https://spotify.test/y.jpg".to_string());

        let merged = merge_missing_fields(&chosen, &[spotify, apple]);
        assert_eq!(merged.artist, "Pressure 9X19, YOVNGCHIMI");
        assert_eq!(merged.album, "Album X");
        assert_eq!(merged.year, Some(2024));
        assert_eq!(
            merged.cover_url.as_deref(),
            Some("https://apple.test/x.jpg")
        );
    }

    #[test]
    fn merge_skips_below_min_confidence_and_keeps_zero_duration() {
        let mut chosen = candidate("deezer", "Song", "Artist", "", 0);
        chosen.confidence = Some(0.6);
        let mut low = candidate("apple", "Song", "Artist", "Album Low", 0);
        low.confidence = Some(0.54);
        low.cover_url = Some("https://low.test/x.jpg".to_string());
        let mut high = candidate("spotify", "Song", "Artist", "Album High", 123_000);
        high.confidence = Some(0.7);
        high.cover_url = Some("https://high.test/x.jpg".to_string());

        let merged = merge_missing_fields(&chosen, &[low, high]);
        assert_eq!(merged.album, "Album High");
        assert_eq!(merged.cover_url.as_deref(), Some("https://high.test/x.jpg"));
        // Paridad: la duración 0 no se considera "vacía" en el oráculo.
        assert_eq!(merged.duration_ms, 0);
        assert_eq!(merged.artist, "Artist");
    }

    #[test]
    fn merge_does_not_overwrite_present_fields() {
        let mut chosen = candidate("apple", "Song", "Artist", "Album", 100_000);
        chosen.confidence = Some(0.95);
        chosen.cover_url = Some("https://a.test/x.jpg".to_string());
        let mut spotify = candidate("spotify", "Song", "Artist", "", 90_000);
        spotify.confidence = Some(0.8);
        spotify.cover_url = Some("https://s.test/x.jpg".to_string());

        let merged = merge_missing_fields(&chosen, &[spotify]);
        assert_eq!(merged.album, "Album");
        assert_eq!(merged.duration_ms, 100_000);
        assert_eq!(merged.cover_url.as_deref(), Some("https://a.test/x.jpg"));
    }

    #[test]
    fn artist_upgrade_requires_strict_superset_tokens() {
        let mut chosen = candidate("deezer", "T", "A, B", "", 1000);
        chosen.confidence = Some(0.9);
        let mut other = candidate("apple", "T", "B, A", "", 1000);
        other.confidence = Some(0.8);
        assert_eq!(merge_missing_fields(&chosen, &[other]).artist, "A, B");

        let mut superset = candidate("apple", "T", "A, B, C", "", 1000);
        superset.confidence = Some(0.8);
        assert_eq!(merge_missing_fields(&chosen, &[superset]).artist, "A, B, C");
    }

    #[test]
    fn provider_limits_match_policy() {
        assert_eq!(provider_limits(&Provider::Apple), (1, 1));
        assert_eq!(provider_limits(&Provider::Spotify), (2, 2));
        assert_eq!(provider_limits(&Provider::Deezer), (1, 1));
        assert_eq!(provider_limits(&Provider::Other("x".into())), (5, 1));
    }
}
