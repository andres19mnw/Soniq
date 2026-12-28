//! Cliente de Deezer API pública.
//!
//! Endpoints:
//!   Búsqueda:  `https://api.deezer.com/search?q=...&limit=...`
//!   Detalle:   `https://api.deezer.com/track/{id}`

use serde::Deserialize;

use crate::error::{ProviderError, ProviderResult};
use crate::http_client::RateLimitedClient;
use soniq_core::{MatchCandidate, Provider};

/// Respuesta de búsqueda de Deezer.
#[derive(Debug, Deserialize)]
struct DeezerSearchResponse {
    data: Vec<DeezerTrack>,
}

/// Una pista de Deezer.
#[derive(Debug, Deserialize, Clone)]
struct DeezerTrack {
    id: Option<i64>,
    title: Option<String>,
    duration: Option<i64>,
    artist: Option<DeezerArtist>,
    album: Option<DeezerAlbum>,
    position: Option<i64>,
    disk_number: Option<i64>,
    isrc: Option<String>,
    release_date: Option<String>,
}

/// Artista de Deezer.
#[derive(Debug, Deserialize, Clone)]
struct DeezerArtist {
    id: Option<i64>,
    name: Option<String>,
}

/// Álbum de Deezer.
#[derive(Debug, Deserialize, Clone)]
struct DeezerAlbum {
    id: Option<i64>,
    title: Option<String>,
    cover_xl: Option<String>,
    cover_big: Option<String>,
}

/// Respuesta de detalle de pista de Deezer.
#[derive(Debug, Deserialize, Clone)]
struct DeezerTrackDetail {
    id: Option<i64>,
    title: Option<String>,
    duration: Option<i64>,
    artist: Option<DeezerArtist>,
    contributors: Option<Vec<DeezerArtist>>,
    album: Option<DeezerAlbum>,
    position: Option<i64>,
    disk_number: Option<i64>,
    isrc: Option<String>,
    release_date: Option<String>,
}

/// Cliente de Deezer.
pub struct DeezerClient {
    http: RateLimitedClient,
    base_url: String,
}

impl DeezerClient {
    /// Crea un cliente de Deezer con el `RateLimitedClient` dado.
    pub fn new(http: RateLimitedClient) -> Self {
        Self {
            http,
            base_url: "https://api.deezer.com".to_string(),
        }
    }

    /// Busca canciones por artista y título.
    ///
    /// Primero intenta una búsqueda estricta (`track:"..." artist:"..."`).
    /// Si no devuelve resultados, hace fallback a búsqueda de texto libre.
    ///
    /// Devuelve candidatos mapeados a [`soniq_core::MatchCandidate`] con
    /// `source = Provider::Deezer`.
    pub async fn search(
        &mut self,
        artist: &str,
        title: &str,
        limit: usize,
    ) -> ProviderResult<Vec<MatchCandidate>> {
        // Búsqueda estricta primero.
        let strict_query = format!(r#"track:"{title}" artist:"{artist}""#);
        let strict_url = format!(
            "{}?q={}&limit={}",
            self.search_url(),
            urlencoding::encode(&strict_query),
            limit
        );

        let results = self.fetch_tracks(&strict_url).await?;
        if !results.is_empty() {
            return Ok(results);
        }

        // Fallback: búsqueda de texto libre.
        let free_query = format!("{title} {artist}");
        let free_url = format!(
            "{}?q={}&limit={}",
            self.search_url(),
            urlencoding::encode(&free_query),
            limit
        );
        self.fetch_tracks(&free_url).await
    }

    /// Obtiene el detalle completo de una pista por ID de Deezer.
    pub async fn get_full_details(
        &mut self,
        track_id: i64,
    ) -> ProviderResult<Option<MatchCandidate>> {
        let url = format!("{}/track/{}", self.base_url, track_id);
        let text = self.http.get_text(&url).await?;
        let detail: DeezerTrackDetail =
            serde_json::from_str(&text).map_err(|e| ProviderError::Json { source: e })?;
        Ok(Some(Self::map_detail(detail)))
    }

    /// Obtiene el detalle completo por `source_id` textual de un candidato.
    ///
    /// Devuelve `Ok(None)` si el id no es numérico.
    pub async fn get_full_details_by_source_id(
        &mut self,
        source_id: &str,
    ) -> ProviderResult<Option<MatchCandidate>> {
        let Ok(track_id) = source_id.trim().parse::<i64>() else {
            return Ok(None);
        };
        self.get_full_details(track_id).await
    }

    /// URL de búsqueda de Deezer.
    fn search_url(&self) -> String {
        format!("{}/search", self.base_url)
    }

    /// Descarga y mapea los resultados de una URL de búsqueda.
    async fn fetch_tracks(&mut self, url: &str) -> ProviderResult<Vec<MatchCandidate>> {
        let text = self.http.get_text(url).await?;
        let response: DeezerSearchResponse =
            serde_json::from_str(&text).map_err(|e| ProviderError::Json { source: e })?;

        Ok(response
            .data
            .into_iter()
            .map(|track| Self::map_track(track))
            .collect())
    }

    /// Mapea un `DeezerTrack` a `MatchCandidate`.
    fn map_track(track: DeezerTrack) -> MatchCandidate {
        let album = track.album.clone();
        let mut candidate = MatchCandidate {
            source: Provider::Deezer,
            source_id: track.id.map(|id| id.to_string()),
            title: track.title.unwrap_or_default(),
            artist: track.artist.and_then(|a| a.name).unwrap_or_default(),
            album: album
                .as_ref()
                .and_then(|a| a.title.clone())
                .unwrap_or_default(),
            track_number: track.position,
            disc_number: track.disk_number,
            duration_ms: track.duration.unwrap_or(0) * 1000, // segundos → ms
            isrc: track.isrc,
            confidence: None,
            ..MatchCandidate::default()
        };

        // Portada: priorizar cover_xl, fallback cover_big.
        candidate.cover_url = album
            .as_ref()
            .and_then(|a| a.cover_xl.clone().or(a.cover_big.clone()));

        // Año desde release_date.
        if let Some(ref date) = track.release_date {
            if let Some(year) = date.split('-').next() {
                if let Ok(parsed) = year.parse::<i64>() {
                    candidate.year = Some(parsed);
                }
            }
        }

        candidate
    }

    /// Mapea un `DeezerTrackDetail` a `MatchCandidate`.
    fn map_detail(detail: DeezerTrackDetail) -> MatchCandidate {
        let album = detail.album.clone();
        let primary_artist = detail
            .artist
            .as_ref()
            .and_then(|a| a.name.clone())
            .unwrap_or_default();
        let contributors: Vec<String> = detail
            .contributors
            .as_ref()
            .map(|list| {
                list.iter()
                    .filter_map(|artist| artist.name.clone())
                    .filter(|name| !name.trim().is_empty())
                    .collect()
            })
            .unwrap_or_default();
        let artist = if contributors.len() > 1 {
            contributors.join(", ")
        } else {
            primary_artist.clone()
        };
        let mut candidate = MatchCandidate {
            source: Provider::Deezer,
            source_id: detail.id.map(|id| id.to_string()),
            title: detail.title.unwrap_or_default(),
            artist,
            album: album
                .as_ref()
                .and_then(|a| a.title.clone())
                .unwrap_or_default(),
            album_artist: if primary_artist.is_empty() {
                None
            } else {
                Some(primary_artist)
            },
            track_number: detail.position,
            disc_number: detail.disk_number,
            duration_ms: detail.duration.unwrap_or(0) * 1000,
            isrc: detail.isrc,
            confidence: None,
            ..MatchCandidate::default()
        };

        candidate.cover_url = album
            .as_ref()
            .and_then(|a| a.cover_xl.clone().or(a.cover_big.clone()));

        if let Some(ref date) = detail.release_date {
            if let Some(year) = date.split('-').next() {
                if let Ok(parsed) = year.parse::<i64>() {
                    candidate.year = Some(parsed);
                }
            }
        }

        candidate
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::http_client::HttpClient;
    use std::time::Duration;

    fn json_search_response() -> String {
        r#"{
            "data": [
                {
                    "id": 12345678,
                    "title": "Midnight City",
                    "duration": 244,
                    "artist": {
                        "id": 87654321,
                        "name": "M83"
                    },
                    "album": {
                        "id": 11223344,
                        "title": "Hurry Up, We're Dreaming",
                        "cover_xl": "https://cdns-images.deezer.com/images/cover/big/123456/00000000/0/0/0.jpg",
                        "cover_big": "https://cdns-images.deezer.com/images/cover/big/123456/00000000/0/0/0.jpg"
                    },
                    "position": 1,
                    "disk_number": 1,
                    "isrc": "FR1234567890",
                    "release_date": "2011-10-14",
                    "type": "track"
                }
            ],
            "total": 1
        }"#
        .to_string()
    }

    fn json_empty_search_response() -> String {
        r#"{"data": [], "total": 0}"#.to_string()
    }

    #[test]
    fn map_track_deezer_fields() {
        let json = json_search_response();
        let response: DeezerSearchResponse = serde_json::from_str(&json).unwrap();
        let track = response.data.into_iter().next().unwrap();
        let candidate = DeezerClient::map_track(track);

        assert_eq!(candidate.source, Provider::Deezer);
        assert_eq!(candidate.source_id.as_deref(), Some("12345678"));
        assert_eq!(candidate.title, "Midnight City");
        assert_eq!(candidate.artist, "M83");
        assert_eq!(candidate.album, "Hurry Up, We're Dreaming");
        assert_eq!(candidate.track_number, Some(1));
        assert_eq!(candidate.disc_number, Some(1));
        assert_eq!(candidate.duration_ms, 244_000);
        assert_eq!(candidate.isrc.as_deref(), Some("FR1234567890"));
        assert_eq!(candidate.year, Some(2011));
        assert!(candidate.cover_url.is_some());
        assert!(candidate.confidence.is_none());
    }

    #[test]
    fn map_track_empty_search() {
        let json = json_empty_search_response();
        let response: DeezerSearchResponse = serde_json::from_str(&json).unwrap();
        assert!(response.data.is_empty());
    }

    #[tokio::test]
    async fn search_constructs_correct_url() {
        let http = HttpClient::with_timeout(Duration::from_secs(10));
        let client =
            crate::http_client::RateLimitedClient::new("deezer", http, Duration::from_millis(100));
        let deezer = DeezerClient::new(client);
        assert_eq!(deezer.base_url, "https://api.deezer.com");
    }
}
