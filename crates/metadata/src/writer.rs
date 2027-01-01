//! Escritura de metadatos finales sin renombrar, con `preserve_mtime` por
//! defecto y portada normalizada JPEG 95.

use std::path::Path;
use std::time::Duration;

use tracing::warn;

use soniq_core::MatchCandidate;
use soniq_providers::HttpClient;
use soniq_tags::{write_tags, TagUpdate, WriteTagOptions};

use crate::pipeline::PrepareResult;
use crate::{MetadataError, Result};
/// Metadatos finales listos para escribir en un archivo local.
///
/// - `None` deja el tag existente intacto.
/// - Cadenas vacías no borran tags existentes (salvo `lyrics = Some("")`, que
///   limpia la letra explícitamente).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct FinalMetadata {
    pub title: Option<String>,
    pub artist: Option<String>,
    pub album: Option<String>,
    pub album_artist: Option<String>,
    pub year: Option<i64>,
    pub genre: Option<String>,
    pub track_number: Option<i64>,
    pub disc_number: Option<i64>,
    pub isrc: Option<String>,
    pub composer: Option<String>,
    pub lyrics: Option<String>,
    pub cover_url: Option<String>,
    /// Bytes de portada ya resueltos (tienen prioridad sobre `cover_url`).
    pub cover_bytes: Option<Vec<u8>>,
    /// Elimina la portada embebida (`CoverFront`) sin añadir una nueva.
    pub clear_cover: bool,
}

impl FinalMetadata {
    /// Construye los metadatos a partir de un candidato (sin letras).
    pub fn from_candidate(candidate: &MatchCandidate) -> Self {
        Self {
            title: Some(candidate.title.clone()),
            artist: Some(candidate.artist.clone()),
            album: Some(candidate.album.clone()),
            album_artist: candidate.album_artist.clone(),
            year: candidate.year,
            genre: candidate.genre.clone(),
            track_number: candidate.track_number,
            disc_number: candidate.disc_number,
            isrc: candidate.isrc.clone(),
            composer: candidate.composer.clone(),
            lyrics: None,
            cover_url: candidate.cover_url.clone(),
            cover_bytes: None,
            clear_cover: false,
        }
    }

    /// Construye los metadatos a partir del resultado de `prepare_for_write`.
    pub fn from_prepare(prepare: &PrepareResult) -> Self {
        let mut metadata = Self::from_candidate(&prepare.matched);
        metadata.lyrics = prepare.lyrics.clone();
        metadata
    }
}

/// Resultado de una escritura de metadatos.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WriteOutcome {
    pub cover_embedded: bool,
    /// Motivo legible si se pidió descargar una portada y falló.
    pub cover_error: Option<String>,
}

async fn fetch_cover_bytes(http: &HttpClient, url: &str) -> std::result::Result<Vec<u8>, String> {
    let bytes = http
        .get_bytes(url)
        .await
        .map_err(|error| format!("no se pudo descargar la portada {url}: {error}"))?;
    if bytes.is_empty() {
        return Err(format!("la portada {url} está vacía"));
    }
    Ok(bytes)
}

fn build_tag_update(metadata: &FinalMetadata, cover_bytes: Option<Vec<u8>>) -> TagUpdate {
    let disc_number = metadata.disc_number.filter(|value| *value > 0).or(Some(1));
    TagUpdate {
        title: metadata.title.clone(),
        artist: metadata.artist.clone(),
        album: metadata.album.clone(),
        album_artist: metadata.album_artist.clone(),
        year: metadata.year.filter(|value| *value > 0),
        genre: metadata.genre.clone(),
        track_number: metadata.track_number.filter(|value| *value > 0),
        disc_number,
        isrc: metadata.isrc.clone(),
        composer: metadata.composer.clone(),
        lyrics: metadata.lyrics.clone(),
        cover: cover_bytes.filter(|bytes| !bytes.is_empty()),
        clear_cover: metadata.clear_cover,
    }
}

/// Escribe metadatos con bytes de portada ya resueltos (sin red).
///
/// La portada se guarda tal cual (los proveedores la entregan cuadrada); solo
/// la miniatura descargada de YouTube se recorta en su propio flujo.
pub fn write_metadata_with_cover(
    path: impl AsRef<Path>,
    metadata: &FinalMetadata,
    cover_bytes: Option<Vec<u8>>,
) -> Result<WriteOutcome> {
    let path = path.as_ref();
    let cover = cover_bytes.filter(|bytes| !bytes.is_empty());
    let cover_embedded = cover.is_some();
    let update = build_tag_update(metadata, cover);
    write_tags(path, &update, WriteTagOptions::default()).map_err(MetadataError::from)?;
    Ok(WriteOutcome {
        cover_embedded,
        cover_error: None,
    })
}

/// Descarga la portada (si hace falta) con el cliente HTTP compartido y escribe
/// los metadatos en el archivo.
///
/// Nunca renombra el archivo. Un fallo al descargar la portada no impide
/// escribir el resto de los tags; el motivo queda en
/// [`WriteOutcome::cover_error`].
pub async fn write_metadata(
    path: impl AsRef<Path>,
    metadata: &FinalMetadata,
) -> Result<WriteOutcome> {
    let http = HttpClient::with_user_agent(Duration::from_secs(10), "Soniq/0.1.0 (metadata)");
    let mut cover_error = None;
    let cover_bytes = if let Some(bytes) = metadata
        .cover_bytes
        .as_ref()
        .filter(|bytes| !bytes.is_empty())
    {
        Some(bytes.clone())
    } else if metadata.clear_cover {
        None
    } else if let Some(url) = metadata
        .cover_url
        .as_deref()
        .map(str::trim)
        .filter(|url| !url.is_empty())
    {
        match fetch_cover_bytes(&http, url).await {
            Ok(bytes) => Some(bytes),
            Err(error) => {
                cover_error = Some(error.clone());
                warn!("No se pudo descargar la portada de {url}: {error}");
                None
            }
        }
    } else {
        None
    };
    let mut outcome = write_metadata_with_cover(path, metadata, cover_bytes)?;
    outcome.cover_error = cover_error;
    Ok(outcome)
}
