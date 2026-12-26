//! Modelos de dominio compartidos por todo el workspace Soniq.

use std::fmt;
use std::str::FromStr;
use std::sync::Arc;

use serde::de::Error as DeError;
use serde::{Deserialize, Deserializer, Serialize, Serializer};

/// Origen de un candidato de metadatos.
///
/// El contrato heredado usa cadenas (`"apple"`, `"spotify"`, `"deezer"`) y el
/// desempate depende de un ranking fijo: **Apple > Spotify > Deezer**.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Provider {
    Apple,
    Spotify,
    Deezer,
    /// Cualquier otro proveedor (o fuente desconocida).
    Other(String),
}

impl Provider {
    /// Convierte el nombre textual de un proveedor en su variante.
    pub fn from_source(source: &str) -> Self {
        match source.to_ascii_lowercase().as_str() {
            "apple" => Provider::Apple,
            "spotify" => Provider::Spotify,
            "deezer" => Provider::Deezer,
            _ => Provider::Other(source.to_string()),
        }
    }

    /// Nombre textual del proveedor, tal como se persiste y serializa.
    pub fn as_str(&self) -> &str {
        match self {
            Provider::Apple => "apple",
            Provider::Spotify => "spotify",
            Provider::Deezer => "deezer",
            Provider::Other(name) => name,
        }
    }

    /// Ranking de desempate: `apple=0`, `spotify=1`, `deezer=2`, otros `=99`.
    pub fn rank(&self) -> u8 {
        match self {
            Provider::Apple => 0,
            Provider::Spotify => 1,
            Provider::Deezer => 2,
            Provider::Other(_) => 99,
        }
    }
}

impl fmt::Display for Provider {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl From<&str> for Provider {
    fn from(value: &str) -> Self {
        Provider::from_source(value)
    }
}

impl From<String> for Provider {
    fn from(value: String) -> Self {
        Provider::from_source(&value)
    }
}

impl Default for Provider {
    fn default() -> Self {
        Provider::Other(String::new())
    }
}

impl Serialize for Provider {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.as_str())
    }
}

impl<'de> Deserialize<'de> for Provider {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = String::deserialize(deserializer)?;
        if value.is_empty() {
            return Err(D::Error::custom("el proveedor no puede estar vacío"));
        }
        Ok(Provider::from_source(&value))
    }
}

/// Metadatos de un archivo local contra los que se compara un candidato.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileInfo {
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub artist: String,
    #[serde(default)]
    pub album: String,
    #[serde(default)]
    pub duration_ms: i64,
}

impl FileInfo {
    /// Construye un `FileInfo` a partir de sus campos.
    pub fn new(
        title: impl Into<String>,
        artist: impl Into<String>,
        album: impl Into<String>,
        duration_ms: i64,
    ) -> Self {
        Self {
            title: title.into(),
            artist: artist.into(),
            album: album.into(),
            duration_ms,
        }
    }
}

/// Candidato de metadatos bajo el contrato heredado `MatchCandidate`.
///
/// Los campos opcionales usan `None` para "ausente" y el campo `album` usa
/// cadena vacía, igual que el oráculo Python.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct MatchCandidate {
    pub source: Provider,
    #[serde(default)]
    pub source_id: Option<String>,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub artist: String,
    #[serde(default)]
    pub album: String,
    #[serde(default)]
    pub album_artist: Option<String>,
    #[serde(default)]
    pub year: Option<i64>,
    #[serde(default)]
    pub genre: Option<String>,
    #[serde(default)]
    pub track_number: Option<i64>,
    #[serde(default)]
    pub disc_number: Option<i64>,
    #[serde(default)]
    pub isrc: Option<String>,
    #[serde(default)]
    pub composer: Option<String>,
    #[serde(default)]
    pub duration_ms: i64,
    #[serde(default)]
    pub cover_url: Option<String>,
    #[serde(default)]
    pub confidence: Option<f64>,
}

impl MatchCandidate {
    /// Confianza efectiva (0.0 cuando aún no se ha puntuado).
    pub fn confidence_or_zero(&self) -> f64 {
        self.confidence.unwrap_or(0.0)
    }

    /// `true` si `cover_url` está presente y no vacía.
    pub fn has_cover(&self) -> bool {
        self.cover_url
            .as_deref()
            .map(|url| !url.trim().is_empty())
            .unwrap_or(false)
    }
}

/// Estado de una pista en el manifiesto local.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TrackStatus {
    Pending,
    Downloaded,
    Missing,
    Failed,
}

impl TrackStatus {
    /// Representación persistida en SQLite.
    pub fn as_str(self) -> &'static str {
        match self {
            TrackStatus::Pending => "pending",
            TrackStatus::Downloaded => "downloaded",
            TrackStatus::Missing => "missing",
            TrackStatus::Failed => "failed",
        }
    }
}

impl fmt::Display for TrackStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for TrackStatus {
    type Err = crate::error::CoreError;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value {
            "pending" => Ok(TrackStatus::Pending),
            "downloaded" => Ok(TrackStatus::Downloaded),
            "missing" => Ok(TrackStatus::Missing),
            "failed" => Ok(TrackStatus::Failed),
            other => Err(crate::error::CoreError::InvalidEnum {
                kind: "track_status",
                value: other.to_string(),
            }),
        }
    }
}

/// Estado de la letra asociada a una pista.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LyricsStatus {
    None,
    Synced,
    Plain,
    Missing,
}

impl LyricsStatus {
    /// Representación persistida en SQLite.
    pub fn as_str(self) -> &'static str {
        match self {
            LyricsStatus::None => "none",
            LyricsStatus::Synced => "synced",
            LyricsStatus::Plain => "plain",
            LyricsStatus::Missing => "missing",
        }
    }
}

impl fmt::Display for LyricsStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for LyricsStatus {
    type Err = crate::error::CoreError;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value {
            "none" => Ok(LyricsStatus::None),
            "synced" => Ok(LyricsStatus::Synced),
            "plain" => Ok(LyricsStatus::Plain),
            "missing" => Ok(LyricsStatus::Missing),
            other => Err(crate::error::CoreError::InvalidEnum {
                kind: "lyrics_status",
                value: other.to_string(),
            }),
        }
    }
}

/// Estado de una corrida de sincronización.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SyncRunStatus {
    Running,
    Completed,
    PartialError,
    Cancelled,
}

impl SyncRunStatus {
    /// Representación persistida en SQLite.
    pub fn as_str(self) -> &'static str {
        match self {
            SyncRunStatus::Running => "running",
            SyncRunStatus::Completed => "completed",
            SyncRunStatus::PartialError => "partial_error",
            SyncRunStatus::Cancelled => "cancelled",
        }
    }

    /// `true` para estados terminales.
    pub fn is_terminal(self) -> bool {
        !matches!(self, SyncRunStatus::Running)
    }
}

impl fmt::Display for SyncRunStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for SyncRunStatus {
    type Err = crate::error::CoreError;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value {
            "running" => Ok(SyncRunStatus::Running),
            "completed" => Ok(SyncRunStatus::Completed),
            "partial_error" => Ok(SyncRunStatus::PartialError),
            "cancelled" => Ok(SyncRunStatus::Cancelled),
            other => Err(crate::error::CoreError::InvalidEnum {
                kind: "sync_run_status",
                value: other.to_string(),
            }),
        }
    }
}

/// Referencia a un proveedor serializable en JSON (alias de conveniencia).
pub type ProviderRef = Arc<str>;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn provider_roundtrip_and_rank() {
        assert_eq!(Provider::from_source("apple"), Provider::Apple);
        assert_eq!(Provider::from_source("SPOTIFY"), Provider::Spotify);
        assert_eq!(Provider::from_source("deezer").rank(), 2);
        assert_eq!(Provider::from_source("lastfm").rank(), 99);
        assert_eq!(Provider::Apple.rank(), 0);
        assert_eq!(Provider::Spotify.rank(), 1);
        assert_eq!(Provider::Apple.as_str(), "apple");
    }

    #[test]
    fn provider_serde_uses_strings() {
        let candidate: MatchCandidate =
            serde_json::from_str(r#"{"source":"apple","title":"T","artist":"A"}"#).unwrap();
        assert_eq!(candidate.source, Provider::Apple);
        let json = serde_json::to_string(&candidate).unwrap();
        assert!(json.contains("\"source\":\"apple\""));
    }

    #[test]
    fn status_enums_roundtrip() {
        for status in [
            TrackStatus::Pending,
            TrackStatus::Downloaded,
            TrackStatus::Missing,
            TrackStatus::Failed,
        ] {
            assert_eq!(status.as_str().parse::<TrackStatus>().unwrap(), status);
        }
        for status in [
            LyricsStatus::None,
            LyricsStatus::Synced,
            LyricsStatus::Plain,
            LyricsStatus::Missing,
        ] {
            assert_eq!(status.as_str().parse::<LyricsStatus>().unwrap(), status);
        }
        assert_eq!(
            SyncRunStatus::PartialError.as_str().parse::<SyncRunStatus>().unwrap(),
            SyncRunStatus::PartialError
        );
        assert!("invalid".parse::<TrackStatus>().is_err());
    }
}
