//! Escritura de metadatos finales sin renombrar, con `preserve_mtime` por
//! defecto y portada normalizada JPEG 95.

use std::path::Path;
use std::time::Duration;

use soniq_core::MatchCandidate;
use soniq_tags::{write_tags, TagUpdate, WriteTagOptions};
use tracing::warn;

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
        }
    }

    /// Construye los metadatos a partir del resultado de `prepare_for_write`.
    pub fn from_prepare(prepare: &PrepareResult) -> Self {
        let mut metadata = Self::from_candidate(&prepare.matched);
        metadata.lyrics = prepare.lyrics.clone();
        metadata
    }
}

/// Opciones de escritura de metadatos locales.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WriteOptions {
    /// Conserva `atime`/`mtime` originales (por defecto `true`).
    pub preserve_mtime: bool,
    /// Recorta a cuadrado centrado y recodifica la portada en JPEG 95.
    pub process_cover: bool,
}

impl Default for WriteOptions {
    fn default() -> Self {
        Self {
            preserve_mtime: true,
            process_cover: true,
        }
    }
}

/// Resultado de una escritura de metadatos.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WriteOutcome {
    pub cover_embedded: bool,
}

async fn fetch_cover_bytes(url: &str) -> Option<Vec<u8>> {
    let url = url.trim();
    if url.is_empty() {
        return None;
    }
    let client = match reqwest::Client::builder()
        .timeout(Duration::from_secs(10))
        .build()
    {
        Ok(client) => client,
        Err(error) => {
            warn!("No se pudo crear cliente HTTP para portada: {error}");
            return None;
        }
    };
    match client.get(url).send().await {
        Ok(response) if response.status().is_success() => match response.bytes().await {
            Ok(bytes) if !bytes.is_empty() => Some(bytes.to_vec()),
            Ok(_) => None,
            Err(error) => {
                warn!("No se pudo leer la portada {url}: {error}");
                None
            }
        },
        Ok(response) => {
            warn!("Portada {url} respondió HTTP {}", response.status());
            None
        }
        Err(error) => {
            warn!("No se pudo descargar la portada {url}: {error}");
            None
        }
    }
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
        clear_cover: false,
    }
}

/// Escribe metadatos con bytes de portada ya resueltos (sin red).
pub fn write_metadata_with_cover(
    path: impl AsRef<Path>,
    metadata: &FinalMetadata,
    cover_bytes: Option<Vec<u8>>,
    options: WriteOptions,
) -> Result<WriteOutcome> {
    let path = path.as_ref();
    let cover = cover_bytes.filter(|bytes| !bytes.is_empty());
    let cover_embedded = cover.is_some();
    let update = build_tag_update(metadata, cover);
    let tag_options = WriteTagOptions {
        preserve_mtime: options.preserve_mtime,
        process_cover: options.process_cover,
    };
    write_tags(path, &update, tag_options).map_err(MetadataError::from)?;
    Ok(WriteOutcome { cover_embedded })
}

/// Descarga la portada (si hace falta) y escribe los metadatos en el archivo.
///
/// Nunca renombra el archivo. Un fallo al descargar la portada no impide
/// escribir el resto de los tags.
pub async fn write_metadata(
    path: impl AsRef<Path>,
    metadata: &FinalMetadata,
    options: WriteOptions,
) -> Result<WriteOutcome> {
    let cover_bytes = if let Some(bytes) = metadata
        .cover_bytes
        .as_ref()
        .filter(|bytes| !bytes.is_empty())
    {
        Some(bytes.clone())
    } else if let Some(url) = metadata.cover_url.as_deref() {
        fetch_cover_bytes(url).await
    } else {
        None
    };
    write_metadata_with_cover(path, metadata, cover_bytes, options)
}
