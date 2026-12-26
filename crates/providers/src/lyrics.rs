//! Cliente de letras (BetterLyrics) y modelos de resultado.
//!
//! Endpoint: `https://lyrics-api.boidu.dev/getLyrics?s=<title>&a=<artist>[&d=<secs>]`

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

    /// Busca letras para un título y artista.
    ///
    /// Devuelve `LyricsResult` con estado `none` si no se encuentra letra.
    pub async fn search(
        &mut self,
        title: &str,
        artist: &str,
    ) -> ProviderResult<LyricsResult> {
        let url = format!(
            "{}?s={}&a={}",
            self.base_url,
            urlencoding::encode(title),
            urlencoding::encode(artist)
        );

        let text = self.http.get_text(&url).await?;
        let response: BetterLyricsResponse =
            serde_json::from_str(&text).map_err(|e| ProviderError::Json { source: e })?;

        let lyrics = response.lyrics.unwrap_or_default();
        if lyrics.is_empty() {
            return Ok(LyricsResult {
                provider: "betterlyrics".to_string(),
                lyrics: String::new(),
                sync_type: SyncType::None,
                status: LyricsStatus::Missing,
            });
        }

        let sync_type = match response.timing.as_deref() {
            Some("word") => SyncType::Word,
            Some("syllable") => SyncType::Syllable,
            Some("line") | None => SyncType::Line,
            _ => SyncType::Plain,
        };

        let status = match sync_type {
            SyncType::Line | SyncType::Word | SyncType::Syllable => LyricsStatus::Synced,
            SyncType::Plain => LyricsStatus::Plain,
            SyncType::None => LyricsStatus::Missing,
        };

        let lrc = if let Some(ttml) = response.ttml {
            Self::ttml_to_lrc(&ttml)
        } else {
            lyrics
        };

        Ok(LyricsResult {
            provider: "betterlyrics".to_string(),
            lyrics: lrc,
            sync_type,
            status,
        })
    }

    /// Convierte TTML (XML) a formato LRC `[MM:SS.mmm] texto`.
    fn ttml_to_lrc(ttml: &str) -> String {
        use std::sync::OnceLock;
        static RE: OnceLock<regex::Regex> = OnceLock::new();
        let re = RE.get_or_init(|| {
            regex::Regex::new(r##"<p[^>]*begin="([^"]+)"[^>]*>([^<]+)</p>"##)
                .expect("regex TTML válida")
        });

        let mut lrc = String::new();
        for caps in re.captures_iter(ttml) {
            let timestamp = caps.get(1).map(|m| m.as_str()).unwrap_or("");
            let text = caps.get(2).map(|m| m.as_str()).unwrap_or("");
            if !text.is_empty() {
                lrc.push_str(&format!("[{}] {}\n", timestamp, text));
            }
        }
        lrc
    }
}

impl Default for BetterLyricsClient {
    fn default() -> Self {
        let http = HttpClient::with_timeout(std::time::Duration::from_secs(10));
        let rate_limited =
            crate::http_client::RateLimitedClient::new("betterlyrics", http, Duration::from_secs(1));
        Self::new(rate_limited)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ttml_to_lrc_converts_timestamps() {
        let ttml = r#"<body><div><p begin="00:01.500">Primera línea</p><p begin="00:03.200">Segunda línea</p></div></body>"#;
        let lrc = BetterLyricsClient::ttml_to_lrc(ttml);
        assert!(lrc.contains("[00:01.500] Primera línea"));
        assert!(lrc.contains("[00:03.200] Segunda línea"));
    }

    #[test]
    fn sync_type_from_timing() {
        let cases = [
            (Some("word"), SyncType::Word),
            (Some("syllable"), SyncType::Syllable),
            (Some("line"), SyncType::Line),
            (None, SyncType::Line),
            (Some("other"), SyncType::Plain),
        ];
        for (timing, expected) in cases {
            let actual = match timing {
                Some("word") => SyncType::Word,
                Some("syllable") => SyncType::Syllable,
                Some("line") | None => SyncType::Line,
                _ => SyncType::Plain,
            };
            assert_eq!(actual, expected);
        }
    }

    #[test]
    fn lyrics_result_default() {
        let result = LyricsResult {
            provider: "test".to_string(),
            lyrics: String::new(),
            sync_type: SyncType::None,
            status: LyricsStatus::Missing,
        };
        assert_eq!(result.status, LyricsStatus::Missing);
        assert_eq!(result.sync_type, SyncType::None);
    }
}
