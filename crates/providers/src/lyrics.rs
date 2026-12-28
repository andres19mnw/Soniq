//! Clientes de letras nativos (BetterLyrics y LRCLIB) y modelos de resultado.
//!
//! - BetterLyrics: `https://lyrics-api.boidu.dev/getLyrics?s=<title>&a=<artist>[&d=<secs>]`
//!   con letras TTML sincronizadas convertidas a LRC.
//! - LRCLIB: `https://lrclib.net/api/search?track_name=...&artist_name=...`.
//!   Solo se aceptan registros con `syncedLyrics` no vacío; `plainLyrics` se
//!   descarta explícitamente.

use std::sync::OnceLock;

use serde::Deserialize;

use crate::error::{ProviderError, ProviderResult};
use crate::http_client::{HttpClient, RateLimitedClient};
use soniq_core::LyricsStatus;
use std::time::Duration;

/// Resultado de consulta de letras.
#[derive(Debug, Clone, PartialEq)]
pub struct LyricsResult {
    /// Proveedor que encontró la letra.
    pub provider: String,
    /// Letra en formato LRC (sincronizada) o texto plano.
    pub lyrics: String,
    /// Tipo de sincronización.
    pub sync_type: SyncType,
    /// Estado: `synced`, `plain` o `missing`.
    pub status: LyricsStatus,
    /// Duración de la pista reportada por el proveedor (segundos; 0 si no hay).
    pub duration_seconds: f64,
}

/// Tipo de sincronización de la letra.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SyncType {
    /// Letra sincronizada línea a línea (LRC).
    Line,
    /// Letra sincronizada palabra por palabra.
    Word,
    /// Letra sincronizada sílaba por sílaba.
    Syllable,
    /// Letra sin sincronización (texto plano).
    Plain,
    /// No se encontró letra.
    None,
}

impl Default for SyncType {
    fn default() -> Self {
        SyncType::None
    }
}

impl SyncType {
    /// `true` para tipos sincronizados aceptables (LRC).
    pub fn is_synced(self) -> bool {
        matches!(self, SyncType::Line | SyncType::Word | SyncType::Syllable)
    }

    /// Peso de calidad de sincronización usado por el gestor de letras.
    pub fn quality_score(self) -> f64 {
        match self {
            SyncType::Syllable => 1.0,
            SyncType::Word => 0.8,
            SyncType::Line => 0.6,
            SyncType::Plain => 0.2,
            SyncType::None => 0.0,
        }
    }
}

/// Resultado vacío (`missing`) para cuando ningún proveedor aporta una letra
/// sincronizada.
pub fn missing_lyrics_result() -> LyricsResult {
    LyricsResult {
        provider: String::new(),
        lyrics: String::new(),
        sync_type: SyncType::None,
        status: LyricsStatus::Missing,
        duration_seconds: 0.0,
    }
}

/// `true` si el texto contiene al menos una marca de tiempo LRC `[mm:ss...]`.
pub fn has_lrc_timestamps(text: &str) -> bool {
    text.lines().any(|line| {
        let trimmed = line.trim_start();
        let Some(rest) = trimmed.strip_prefix('[') else {
            return false;
        };
        let Some(end) = rest.find(']') else {
            return false;
        };
        let inside = &rest[..end];
        inside.contains(':') && inside.chars().any(|c| c.is_ascii_digit())
    })
}

/// `true` si un resultado es aceptable como letra sincronizada (LRC).
pub fn is_synced_lyrics_result(result: &LyricsResult) -> bool {
    result.status == LyricsStatus::Synced
        && result.sync_type.is_synced()
        && !result.lyrics.trim().is_empty()
        && has_lrc_timestamps(&result.lyrics)
}

fn decode_xml_entities(input: &str) -> String {
    input
        .replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&#39;", "'")
}

fn strip_tags(input: &str) -> String {
    static TAGS: OnceLock<regex::Regex> = OnceLock::new();
    let tags = TAGS.get_or_init(|| regex::Regex::new(r"(?is)<[^>]+>").expect("regex tags válida"));
    let replaced = tags.replace_all(input, " ");
    decode_xml_entities(&replaced)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

/// Convierte un timestamp TTML (`9.731` o `01:02.345`) a `[MM:SS.mmm]`.
pub fn ttml_timestamp_to_lrc(timestamp: &str) -> Option<String> {
    let trimmed = timestamp.trim();
    if trimmed.is_empty() {
        return None;
    }
    let total_millis: u64 = if trimmed.contains(':') {
        let parts: Vec<&str> = trimmed.split(':').collect();
        if parts.len() < 2 {
            return None;
        }
        let seconds: f64 = parts.last()?.parse().ok()?;
        if !seconds.is_finite() || seconds < 0.0 {
            return None;
        }
        let mut minutes: u64 = 0;
        for part in &parts[..parts.len() - 1] {
            minutes = minutes
                .checked_mul(60)?
                .checked_add(part.parse::<u64>().ok()?)?;
        }
        minutes
            .checked_mul(60_000)?
            .saturating_add((seconds * 1000.0).round() as u64)
    } else {
        let total: f64 = trimmed.parse().ok()?;
        if !total.is_finite() || total < 0.0 {
            return None;
        }
        (total * 1000.0).round() as u64
    };
    let total_minutes = total_millis / 60_000;
    let remainder_ms = total_millis % 60_000;
    let whole_seconds = remainder_ms / 1_000;
    let millis = remainder_ms % 1_000;
    Some(format!(
        "[{total_minutes:02}:{whole_seconds:02}.{millis:03}]"
    ))
}

fn sync_type_from_ttml_timing(timing: Option<&str>) -> SyncType {
    match timing.map(|value| value.trim().to_ascii_lowercase()) {
        Some(value) if value == "word" => SyncType::Word,
        Some(value) if value == "syllable" => SyncType::Syllable,
        _ => SyncType::Line,
    }
}

/// Convierte TTML a LRC. Devuelve `(lrc, sync_type)`.
pub fn ttml_to_lrc(ttml: &str) -> (String, SyncType) {
    static P: OnceLock<regex::Regex> = OnceLock::new();
    static BEGIN: OnceLock<regex::Regex> = OnceLock::new();
    static TIMING: OnceLock<regex::Regex> = OnceLock::new();
    let p_re = P.get_or_init(|| {
        regex::Regex::new(r"(?is)<(?:[a-z0-9_]+:)?p\b([^>]*)>(.*?)</(?:[a-z0-9_]+:)?p\s*>")
            .expect("regex TTML p válida")
    });
    let begin_re = BEGIN.get_or_init(|| {
        regex::Regex::new(r#"(?i)\bbegin\s*=\s*["']([^"']+)["']"#).expect("regex begin válida")
    });
    let timing_re = TIMING.get_or_init(|| {
        regex::Regex::new(r#"(?i)(?:[a-z0-9_]+:)?timing\s*=\s*["']([^"']+)["']"#)
            .expect("regex timing válida")
    });

    let timing = timing_re
        .captures(ttml)
        .and_then(|caps| caps.get(1).map(|m| m.as_str()));
    let sync_type = sync_type_from_ttml_timing(timing);

    let mut lines = Vec::new();
    for caps in p_re.captures_iter(ttml) {
        let attrs = caps.get(1).map(|m| m.as_str()).unwrap_or("");
        let Some(begin) = begin_re
            .captures(attrs)
            .and_then(|caps| caps.get(1).map(|m| m.as_str()))
        else {
            continue;
        };
        let Some(stamp) = ttml_timestamp_to_lrc(begin) else {
            continue;
        };
        let inner = caps.get(2).map(|m| m.as_str()).unwrap_or("");
        let text = strip_tags(inner);
        if text.is_empty() {
            continue;
        }
        lines.push(format!("{stamp} {text}"));
    }
    (lines.join("\n"), sync_type)
}

/// Respuesta de la API de BetterLyrics.
#[derive(Debug, Deserialize)]
struct BetterLyricsResponse {
    #[serde(default)]
    lyrics: Option<String>,
    #[serde(default)]
    ttml: Option<String>,
    #[serde(default, rename = "timing")]
    timing: Option<String>,
}

/// Cliente de BetterLyrics.
pub struct BetterLyricsClient {
    http: RateLimitedClient,
    base_url: String,
}

impl BetterLyricsClient {
    /// Crea un cliente de BetterLyrics con el `RateLimitedClient` dado.
    pub fn new(http: RateLimitedClient) -> Self {
        Self {
            http,
            base_url: "https://lyrics-api.boidu.dev/getLyrics".to_string(),
        }
    }

    /// Sobrescribe la URL base del endpoint (útil para tests/pruebas locales).
    pub fn with_base_url(mut self, base_url: impl Into<String>) -> Self {
        self.base_url = base_url.into();
        self
    }

    /// Busca letras para un título y artista.
    ///
    /// Devuelve `LyricsResult` con estado `missing` si no se encuentra letra.
    pub async fn search(&mut self, title: &str, artist: &str) -> ProviderResult<LyricsResult> {
        self.search_with_options(title, artist, None).await
    }

    /// Variante que envía la duración (`d`) cuando está disponible.
    pub async fn search_with_options(
        &mut self,
        title: &str,
        artist: &str,
        duration_seconds: Option<f64>,
    ) -> ProviderResult<LyricsResult> {
        let mut url = format!(
            "{}?s={}&a={}",
            self.base_url,
            urlencoding::encode(title),
            urlencoding::encode(artist)
        );
        if let Some(duration) = duration_seconds.filter(|value| value.is_finite() && *value > 0.0) {
            url.push_str(&format!("&d={}", duration.trunc() as i64));
        }

        let text = self.http.get_text(&url).await?;
        let response: BetterLyricsResponse =
            serde_json::from_str(&text).map_err(|e| ProviderError::Json { source: e })?;

        let duration = duration_seconds.unwrap_or(0.0);
        if let Some(ttml) = response
            .ttml
            .as_deref()
            .filter(|value| !value.trim().is_empty())
        {
            let (lrc, mut sync_type) = ttml_to_lrc(ttml);
            if lrc.trim().is_empty() {
                return Ok(missing_lyrics_result());
            }
            // Si el XML no declara timing, se puede usar el campo de la respuesta.
            if !ttml.to_ascii_lowercase().contains("timing") {
                if let Some(timing) = response.timing.as_deref() {
                    sync_type = sync_type_from_ttml_timing(Some(timing));
                }
            }
            return Ok(LyricsResult {
                provider: "betterlyrics".to_string(),
                lyrics: lrc,
                sync_type,
                status: LyricsStatus::Synced,
                duration_seconds: duration,
            });
        }

        let lyrics = response.lyrics.unwrap_or_default();
        if lyrics.trim().is_empty() {
            return Ok(missing_lyrics_result());
        }

        let synced = has_lrc_timestamps(&lyrics);
        let sync_type = if synced {
            match response.timing.as_deref() {
                Some("word") => SyncType::Word,
                Some("syllable") => SyncType::Syllable,
                _ => SyncType::Line,
            }
        } else {
            SyncType::Plain
        };
        let status = if synced {
            LyricsStatus::Synced
        } else {
            LyricsStatus::Plain
        };

        Ok(LyricsResult {
            provider: "betterlyrics".to_string(),
            lyrics,
            sync_type,
            status,
            duration_seconds: duration,
        })
    }
}

impl Default for BetterLyricsClient {
    fn default() -> Self {
        let http = HttpClient::with_user_agent(Duration::from_secs(10), "Soniq/0.1.0 (metadata)");
        let rate_limited = RateLimitedClient::new("betterlyrics", http, Duration::from_secs(1));
        Self::new(rate_limited)
    }
}

/// Un registro de búsqueda de LRCLIB.
#[derive(Debug, Clone, Deserialize, PartialEq)]
pub struct LrclibRecord {
    #[serde(default)]
    pub id: Option<i64>,
    #[serde(default, rename = "trackName")]
    pub track_name: Option<String>,
    #[serde(default, rename = "artistName")]
    pub artist_name: Option<String>,
    #[serde(default, rename = "albumName")]
    pub album_name: Option<String>,
    #[serde(default)]
    pub duration: Option<f64>,
    #[serde(default)]
    pub instrumental: Option<bool>,
    #[serde(default, rename = "plainLyrics")]
    pub plain_lyrics: Option<String>,
    #[serde(default, rename = "syncedLyrics")]
    pub synced_lyrics: Option<String>,
    #[serde(default)]
    pub isrc: Option<String>,
}

impl LrclibRecord {
    /// Devuelve la letra sincronizada no vacía, si existe.
    pub fn synced_text(&self) -> Option<&str> {
        if self.instrumental.unwrap_or(false) {
            return None;
        }
        self.synced_lyrics
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
    }
}

/// Puntúa y elige el mejor registro de LRCLIB con letra sincronizada.
///
/// Los registros sin `syncedLyrics` se descartan: nunca se usa `plainLyrics`.
pub fn pick_best_lrclib_record(
    records: &[LrclibRecord],
    title: &str,
    artist: &str,
    duration_seconds: Option<f64>,
    isrc: Option<&str>,
) -> Option<LrclibRecord> {
    let mut best: Option<(usize, f64)> = None;
    for (index, record) in records.iter().enumerate() {
        if record.synced_text().is_none() {
            continue;
        }
        let mut score = 0.0;
        let record_title = record.track_name.as_deref().unwrap_or("");
        let record_artist = record.artist_name.as_deref().unwrap_or("");
        score += 0.4 * soniq_core::string_similarity(title, record_title);
        score += 0.3 * soniq_core::string_similarity(artist, record_artist);
        if let Some(expected) = duration_seconds.filter(|value| value.is_finite() && *value > 0.0) {
            if let Some(actual) = record.duration.filter(|value| *value > 0.0) {
                let diff = (expected - actual).abs();
                if diff <= 2.0 {
                    score += 0.2;
                } else if diff <= 5.0 {
                    score += 0.1;
                }
            } else {
                score += 0.05;
            }
        }
        if let (Some(expected), Some(actual)) = (
            isrc.map(str::trim).filter(|value| !value.is_empty()),
            record
                .isrc
                .as_deref()
                .map(str::trim)
                .filter(|value| !value.is_empty()),
        ) {
            if expected.eq_ignore_ascii_case(actual) {
                score += 0.5;
            }
        }
        let better = match best {
            None => true,
            Some((_, best_score)) => score > best_score,
        };
        if better {
            best = Some((index, score));
        }
    }
    best.and_then(|(index, _)| records.get(index).cloned())
}

/// Cliente nativo de LRCLIB.
pub struct LrclibClient {
    http: RateLimitedClient,
    base_url: String,
}

impl LrclibClient {
    /// Crea un cliente LRCLIB con el `RateLimitedClient` dado.
    pub fn new(http: RateLimitedClient) -> Self {
        Self {
            http,
            base_url: "https://lrclib.net/api/search".to_string(),
        }
    }

    /// Sobrescribe la URL del endpoint de búsqueda (tests/locales).
    pub fn with_base_url(mut self, base_url: impl Into<String>) -> Self {
        self.base_url = base_url.into();
        self
    }

    /// Busca la mejor letra sincronizada para una pista.
    ///
    /// Acepta `duration_seconds` e `isrc` opcionales para priorizar coincidencias.
    /// Si no hay registros con `syncedLyrics` no vacío devuelve estado `missing`;
    /// nunca devuelve `plainLyrics`.
    pub async fn search(
        &mut self,
        title: &str,
        artist: &str,
        duration_seconds: Option<f64>,
        isrc: Option<&str>,
    ) -> ProviderResult<LyricsResult> {
        let title = title.trim();
        let artist = artist.trim();
        let mut query = Vec::new();
        if !title.is_empty() {
            query.push(format!("track_name={}", urlencoding::encode(title)));
        }
        if !artist.is_empty() {
            query.push(format!("artist_name={}", urlencoding::encode(artist)));
        }
        if query.is_empty() {
            if let Some(isrc) = isrc.map(str::trim).filter(|value| !value.is_empty()) {
                query.push(format!("q={}", urlencoding::encode(isrc)));
            } else if !title.is_empty() || !artist.is_empty() {
                let term = format!("{artist} {title}");
                query.push(format!("q={}", urlencoding::encode(term.trim())));
            } else {
                return Ok(missing_lyrics_result());
            }
        }
        let url = format!("{}?{}", self.base_url, query.join("&"));
        let text = self.http.get_text(&url).await?;
        let records: Vec<LrclibRecord> =
            serde_json::from_str(&text).map_err(|e| ProviderError::Json { source: e })?;

        let Some(record) = pick_best_lrclib_record(&records, title, artist, duration_seconds, isrc)
        else {
            return Ok(missing_lyrics_result());
        };
        let Some(lyrics) = record.synced_text() else {
            return Ok(missing_lyrics_result());
        };
        if !has_lrc_timestamps(lyrics) {
            return Ok(missing_lyrics_result());
        }

        Ok(LyricsResult {
            provider: "lrclib".to_string(),
            lyrics: lyrics.to_string(),
            sync_type: SyncType::Line,
            status: LyricsStatus::Synced,
            duration_seconds: record.duration.unwrap_or(0.0),
        })
    }
}

impl Default for LrclibClient {
    fn default() -> Self {
        let http = HttpClient::with_user_agent(Duration::from_secs(10), "Soniq/0.1.0 (metadata)");
        let rate_limited = RateLimitedClient::new("lrclib", http, Duration::from_millis(500));
        Self::new(rate_limited)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ttml_to_lrc_converts_timestamps() {
        let ttml = r#"<body><div><p begin="00:01.500">Primera línea</p><p begin="00:03.200">Segunda línea</p></div></body>"#;
        let lrc = ttml_to_lrc(ttml).0;
        assert!(lrc.contains("[00:01.500] Primera línea"));
        assert!(lrc.contains("[00:03.200] Segunda línea"));
    }

    #[test]
    fn ttml_nested_spans_and_seconds_timestamps() {
        let ttml = r#"<tt xmlns="http://www.w3.org/ns/ttml" xmlns:itunes="http://music.apple.com/lyric-ttml-internal" itunes:timing="word"><body><div><p begin="9.731"><span>Hola</span> <span>mundo</span></p><p begin="01:02.345">Otra &amp; línea</p></div></body></tt>"#;
        let (lrc, sync_type) = ttml_to_lrc(ttml);
        assert_eq!(sync_type, SyncType::Word);
        assert_eq!(lrc, "[00:09.731] Hola mundo\n[01:02.345] Otra & línea");
    }

    #[test]
    fn sync_type_from_timing() {
        let cases = [
            (Some("word"), SyncType::Word),
            (Some("syllable"), SyncType::Syllable),
            (Some("line"), SyncType::Line),
            (None, SyncType::Line),
            (Some("other"), SyncType::Line),
        ];
        for (timing, expected) in cases {
            assert_eq!(sync_type_from_ttml_timing(timing), expected);
        }
    }

    #[test]
    fn has_lrc_timestamps_only_accepts_timed_lines() {
        assert!(has_lrc_timestamps("[00:12.34] Hola"));
        assert!(!has_lrc_timestamps("Hola\nsin tiempos"));
        assert!(!has_lrc_timestamps(""));
    }

    #[test]
    fn lyrics_result_default() {
        let result = missing_lyrics_result();
        assert_eq!(result.status, LyricsStatus::Missing);
        assert_eq!(result.sync_type, SyncType::None);
        assert!(!is_synced_lyrics_result(&result));
    }

    #[test]
    fn lrclib_discards_plain_and_picks_synced() {
        let records = vec![
            LrclibRecord {
                id: Some(1),
                track_name: Some("Song".to_string()),
                artist_name: Some("Artist".to_string()),
                album_name: None,
                duration: Some(200.0),
                instrumental: Some(false),
                plain_lyrics: Some("Solo texto".to_string()),
                synced_lyrics: None,
                isrc: None,
            },
            LrclibRecord {
                id: Some(2),
                track_name: Some("Song".to_string()),
                artist_name: Some("Artist".to_string()),
                album_name: None,
                duration: Some(201.0),
                instrumental: Some(false),
                plain_lyrics: Some("Solo texto".to_string()),
                synced_lyrics: Some("[00:01.00] Línea".to_string()),
                isrc: Some("US123".to_string()),
            },
        ];
        let picked =
            pick_best_lrclib_record(&records, "Song", "Artist", Some(200.5), Some("US123"))
                .expect("registro sincronizado");
        assert_eq!(picked.id, Some(2));

        let only_plain = &records[..1];
        assert!(pick_best_lrclib_record(only_plain, "Song", "Artist", None, None).is_none());
    }

    #[test]
    fn lrclib_ignores_empty_synced_lyrics() {
        let records = vec![LrclibRecord {
            id: Some(3),
            track_name: Some("Song".to_string()),
            artist_name: Some("Artist".to_string()),
            album_name: None,
            duration: None,
            instrumental: None,
            plain_lyrics: Some("texto".to_string()),
            synced_lyrics: Some("   ".to_string()),
            isrc: None,
        }];
        assert!(pick_best_lrclib_record(&records, "Song", "Artist", None, None).is_none());
    }
}
