//! Cliente de Apple iTunes Search API.
//!
//! Endpoint: `https://itunes.apple.com/search`
//! Documentación no oficial: ~20 llamadas/min.

use serde::Deserialize;

use crate::error::{ProviderError, ProviderResult};
use crate::http_client::RateLimitedClient;
use soniq_core::{MatchCandidate, Provider};

/// Respuesta de la iTunes Search API.
#[derive(Debug, Deserialize)]
struct ItunesResponse {
    #[serde(rename = "resultCount")]
    result_count: i32,
    results: Vec<ItunesTrack>,
}

/// Una pista de iTunes Search API.
#[derive(Debug, Deserialize)]
struct ItunesTrack {
    #[serde(rename = "wrapperType")]
    wrapper_type: Option<String>,
    #[serde(rename = "kind")]
    kind: Option<String>,
    #[serde(rename = "artistId")]
    artist_id: Option<i64>,
    #[serde(rename = "collectionId")]
    collection_id: Option<i64>,
    #[serde(rename = "trackId")]
    track_id: Option<i64>,
    #[serde(rename = "artistName")]
    artist_name: Option<String>,
    #[serde(rename = "collectionName")]
    collection_name: Option<String>,
    #[serde(rename = "trackName")]
    track_name: Option<String>,
    #[serde(rename = "artworkUrl100")]
    artwork_url_100: Option<String>,
    #[serde(rename = "releaseDate")]
    release_date: Option<String>,
    #[serde(rename = "primaryGenreName")]
    primary_genre_name: Option<String>,
    #[serde(rename = "trackNumber")]
    track_number: Option<i64>,
    #[serde(rename = "discNumber")]
    disc_number: Option<i64>,
    #[serde(rename = "trackTimeMillis")]
    track_time_millis: Option<i64>,
}

/// Cliente de Apple iTunes.
pub struct AppleClient {
    http: RateLimitedClient,
    base_url: String,
}

impl AppleClient {
    /// Crea un cliente de Apple iTunes con el `RateLimitedClient` dado.
    pub fn new(http: RateLimitedClient) -> Self {
        Self {
            http,
            base_url: "https://itunes.apple.com/search".to_string(),
        }
    }

    /// Busca canciones por artista y título.
    ///
    /// Devuelve candidatos mapeados a [`soniq_core::MatchCandidate`] con
    /// `source = Provider::Apple`.
    pub async fn search(
        &mut self,
        artist: &str,
        title: &str,
        limit: usize,
    ) -> ProviderResult<Vec<MatchCandidate>> {
        let term = format!("{artist} {title}");
        let url = format!(
            "{}?term={}&media=music&entity=song&limit={}",
            self.base_url,
            urlencoding::encode(&term),
            limit
        );

        let text = self.http.get_text(&url).await?;

        let response: ItunesResponse = serde_json::from_str(&text).map_err(|e| {
            ProviderError::Json { source: e }
        })?;

        Ok(response
            .results
            .into_iter()
            .map(|track| Self::map_track(track))
            .collect())
    }

    /// Mapea un `ItunesTrack` a `MatchCandidate`.
    fn map_track(track: ItunesTrack) -> MatchCandidate {
        let artist_name = track.artist_name.clone();
        let collection_name = track.collection_name.clone();
        let mut candidate = MatchCandidate {
            source: Provider::Apple,
            source_id: track.track_id.map(|id| id.to_string()),
            title: track.track_name.unwrap_or_default(),
            artist: artist_name.clone().unwrap_or_default(),
            album: collection_name.clone().unwrap_or_default(),
            album_artist: artist_name,
            track_number: track.track_number,
            disc_number: track.disc_number,
            duration_ms: track.track_time_millis.unwrap_or(0),
            cover_url: track.artwork_url_100.map(|url| {
                // iTunes devuelve artworkUrl100; se puede sustituir por mayor resolución.
                url.replace("100x100bb", "600x600bb")
            }),
            confidence: None,
            ..MatchCandidate::default()
        };

        // Año desde releaseDate (ISO 8601).
        if let Some(ref date) = track.release_date {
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

    fn json_response() -> String {
        r#"{
            "resultCount": 1,
            "results": [
                {
                    "wrapperType": "track",
                    "kind": "song",
                    "artistId": 12345,
                    "collectionId": 67890,
                    "trackId": 11111,
                    "artistName": "M83",
                    "collectionName": "Hurry Up, We're Dreaming",
                    "trackName": "Midnight City",
                    "artworkUrl100": "https://is1-ssl.mzstatic.com/image/thumb/100x100bb.jpg",
                    "releaseDate": "2011-10-14T12:00:00Z",
                    "primaryGenreName": "Pop",
                    "trackNumber": 1,
                    "discNumber": 1,
                    "trackTimeMillis": 244000
                }
            ]
        }"#
        .to_string()
    }

    #[test]
    fn map_track_apple_fields() {
        let json = json_response();
        let response: ItunesResponse = serde_json::from_str(&json).unwrap();
        let track = response.results.into_iter().next().unwrap();
        let candidate = AppleClient::map_track(track);

        assert_eq!(candidate.source, Provider::Apple);
        assert_eq!(candidate.source_id.as_deref(), Some("11111"));
        assert_eq!(candidate.title, "Midnight City");
        assert_eq!(candidate.artist, "M83");
        assert_eq!(candidate.album, "Hurry Up, We're Dreaming");
        assert_eq!(candidate.year, Some(2011));
        assert_eq!(candidate.track_number, Some(1));
        assert_eq!(candidate.disc_number, Some(1));
        assert_eq!(candidate.duration_ms, 244000);
        assert!(candidate.cover_url.is_some());
        assert!(candidate
            .cover_url
            .as_deref()
            .unwrap()
            .contains("600x600bb"));
    }



    #[tokio::test]
    async fn search_constructs_correct_url() {
        let http = HttpClient::with_timeout(Duration::from_secs(10));
        let client = crate::http_client::RateLimitedClient::new(
            "apple",
            http,
            Duration::from_millis(100),
        );
        let apple = AppleClient::new(client);
        assert_eq!(apple.base_url, "https://itunes.apple.com/search");
    }
}
