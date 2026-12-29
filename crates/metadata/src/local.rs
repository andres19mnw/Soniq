//! Lectura local de tags, info básica y portada embebida (sin red).

use std::path::{Path, PathBuf};

use soniq_core::{FileInfo, LyricsStatus};
use soniq_tags::{AudioTags, CoverArt};

use crate::{MetadataError, Result};

/// Lectura de tags completa para la vista Inspect.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LocalTags {
    pub title: String,
    pub artist: String,
    pub album: String,
    pub album_artist: String,
    pub year: Option<i64>,
    pub genre: String,
    pub track_number: Option<i64>,
    pub disc_number: Option<i64>,
    pub isrc: String,
    pub composer: String,
    pub lyrics: String,
}

/// Portada embebida descrita para Inspección/UI.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EmbeddedCover {
    pub mime: String,
    pub format: Option<String>,
    pub width: u32,
    pub height: u32,
    pub size_bytes: usize,
    pub data: Vec<u8>,
    pub data_url: String,
}

/// Metadatos locales completos de un archivo (solo lectura, cero red).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalMetadata {
    pub path: PathBuf,
    pub tags: LocalTags,
    pub duration_ms: i64,
    pub lyrics_status: LyricsStatus,
    pub cover: Option<EmbeddedCover>,
}

/// Lee los tags de un archivo de audio (wrapper de `soniq-tags`).
pub fn read_tags(path: impl AsRef<Path>) -> Result<AudioTags> {
    // El path usado en el error se conserva vía la conversión transparente.
    Ok(soniq_tags::read_tags(path)?)
}

fn title_stem(path: &Path) -> String {
    path.file_stem()
        .map(|stem| stem.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// Información local mínima para alimentar al matcher.
///
/// Si el archivo no se puede leer devuelve título stem, artista/álbum vacíos
/// y duración 0 (mismo fallback que el oráculo Python).
pub fn read_file_info(path: impl AsRef<Path>) -> FileInfo {
    let path = path.as_ref();
    let tags = soniq_tags::read_tags_safe(path);
    if !tags.exists {
        return FileInfo::new(title_stem(path), "", "", 0);
    }
    let title = if tags.title.is_empty() {
        title_stem(path)
    } else {
        tags.title
    };
    FileInfo::new(title, tags.artist, tags.album, tags.duration_ms)
}

fn base64_encode(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut output = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = *chunk.get(1).unwrap_or(&0) as u32;
        let b2 = *chunk.get(2).unwrap_or(&0) as u32;
        let triple = (b0 << 16) | (b1 << 8) | b2;
        output.push(ALPHABET[((triple >> 18) & 0x3F) as usize] as char);
        output.push(ALPHABET[((triple >> 12) & 0x3F) as usize] as char);
        if chunk.len() > 1 {
            output.push(ALPHABET[((triple >> 6) & 0x3F) as usize] as char);
        } else {
            output.push('=');
        }
        if chunk.len() > 2 {
            output.push(ALPHABET[(triple & 0x3F) as usize] as char);
        } else {
            output.push('=');
        }
    }
    output
}

fn cover_format_name(data: &[u8]) -> Option<&'static str> {
    let format = image::guess_format(data).ok()?;
    Some(match format {
        image::ImageFormat::Png => "PNG",
        image::ImageFormat::Jpeg => "JPEG",
        image::ImageFormat::WebP => "WEBP",
        image::ImageFormat::Gif => "GIF",
        image::ImageFormat::Bmp => "BMP",
        image::ImageFormat::Tiff => "TIFF",
        image::ImageFormat::Ico => "ICO",
        _ => "UNKNOWN",
    })
}

fn embedded_cover(cover: CoverArt) -> EmbeddedCover {
    let format = cover_format_name(&cover.data).map(str::to_string);
    let data_url = format!("data:{};base64,{}", cover.mime, base64_encode(&cover.data));
    EmbeddedCover {
        size_bytes: cover.data.len(),
        mime: cover.mime,
        format,
        width: cover.width,
        height: cover.height,
        data: cover.data,
        data_url,
    }
}

/// Lee todos los tags, duración y portada embebida de un archivo local.
pub fn read_local_metadata(path: impl AsRef<Path>) -> Result<LocalMetadata> {
    let path = path.as_ref();
    if !path.exists() {
        return Err(MetadataError::io(
            path,
            std::io::Error::new(std::io::ErrorKind::NotFound, "archivo de audio ausente"),
        ));
    }
    // Lectura tolerante: un archivo con tags corruptos o un formato no soportado
    // se muestra con los valores disponibles/fallback en vez de romper Inspect.
    let tags = soniq_tags::read_tags_safe(path);
    let title = if tags.title.is_empty() {
        title_stem(path)
    } else {
        tags.title.clone()
    };
    let local_tags = LocalTags {
        title,
        artist: tags.artist.clone(),
        album: tags.album.clone(),
        album_artist: tags.album_artist.clone().unwrap_or_default(),
        year: tags.year,
        genre: tags.genre.clone().unwrap_or_default(),
        track_number: tags.track_number,
        disc_number: tags.disc_number,
        isrc: tags.isrc.clone().unwrap_or_default(),
        composer: tags.composer.clone().unwrap_or_default(),
        lyrics: tags.lyrics.clone().unwrap_or_default(),
    };
    Ok(LocalMetadata {
        path: path.to_path_buf(),
        tags: local_tags,
        duration_ms: tags.duration_ms,
        lyrics_status: tags.lyrics_status,
        cover: tags.cover.map(embedded_cover),
    })
}
