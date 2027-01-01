//! `soniq-tags` — lectura/escritura nativa de tags, portadas y `preserve_mtime`.
//!
//! Contrato heredado (`REQUIREMENTS_RUST.md` §4 y `tests/fixtures/audio`):
//! - lectura con `lofty` de MP3/M4A/FLAC/OPUS/WAV y fallback de título al stem;
//! - al escribir, un valor vacío **no** borra el tag existente, salvo
//!   `lyrics = Some("")`, que limpia la letra de forma explícita;
//! - portadas recortadas al cuadrado centrado y recodificadas en JPEG 95;
//! - `preserve_mtime = true` por defecto (captura y restaura `atime_ns`/`mtime_ns`);
//! - escritura atómica: se trabaja sobre una copia temporal y se renombra.

mod cover;

use std::fs;
use std::path::{Path, PathBuf};

use lofty::config::WriteOptions as LoftyWriteOptions;
use lofty::error::{FileEncodingError, FileParseError};
use lofty::file::{AudioFile, TaggedFileExt};
use lofty::picture::{MimeType, Picture, PictureType};
use lofty::probe::Probe;
use lofty::tag::{Accessor, ItemKey, Tag};
use soniq_core::{capture_file_times, restore_file_times, LyricsStatus, MatchCandidate};

pub use cover::{normalize_cover, square_cover_jpeg, COVER_JPEG_QUALITY, COVER_MIN_CONFIDENCE};

/// Error del crate `soniq-tags`.
#[derive(Debug, thiserror::Error)]
pub enum TagError {
    #[error("error de E/S en {path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },

    #[error("no se pudo leer el audio {path}: {source}")]
    Read {
        path: PathBuf,
        #[source]
        source: FileParseError,
    },

    #[error("no se pudieron escribir los tags de {path}: {source}")]
    Write {
        path: PathBuf,
        #[source]
        source: FileEncodingError,
    },

    #[error("el formato de {path} no admite escritura de tags")]
    UnsupportedWrite { path: PathBuf },

    #[error(transparent)]
    Image(#[from] image::ImageError),
}

impl TagError {
    fn io(path: impl Into<PathBuf>, source: std::io::Error) -> Self {
        Self::Io {
            path: path.into(),
            source,
        }
    }
}

/// Alias de resultado del crate.
pub type Result<T> = std::result::Result<T, TagError>;

/// Portada embebida leída de un archivo de audio.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CoverArt {
    pub data: Vec<u8>,
    pub mime: String,
    pub width: u32,
    pub height: u32,
}

impl CoverArt {
    fn from_picture(picture: &Picture) -> Self {
        let data = picture.data().to_vec();
        let mime = picture
            .mime_type()
            .map(|mime| mime.as_str().to_string())
            .unwrap_or_else(|| guess_mime(&data).to_string());
        let (width, height) = image::load_from_memory(&data)
            .map(|image| (image.width(), image.height()))
            .unwrap_or((0, 0));
        Self {
            data,
            mime,
            width,
            height,
        }
    }
}

/// Metadatos leídos de un archivo de audio.
#[derive(Debug, Clone, PartialEq)]
pub struct AudioTags {
    pub path: PathBuf,
    /// `false` cuando el archivo no existe o no se pudo parsear.
    pub exists: bool,
    pub title: String,
    pub artist: String,
    pub album: String,
    pub album_artist: Option<String>,
    pub year: Option<i64>,
    pub genre: Option<String>,
    pub track_number: Option<i64>,
    pub disc_number: Option<i64>,
    pub isrc: Option<String>,
    pub composer: Option<String>,
    pub lyrics: Option<String>,
    pub lyrics_status: LyricsStatus,
    pub duration_ms: i64,
    pub cover: Option<CoverArt>,
}

impl AudioTags {
    /// Resultado vacío para archivos ausentes o ilegibles.
    pub fn missing(path: impl Into<PathBuf>) -> Self {
        Self {
            path: path.into(),
            exists: false,
            title: String::new(),
            artist: String::new(),
            album: String::new(),
            album_artist: None,
            year: None,
            genre: None,
            track_number: None,
            disc_number: None,
            isrc: None,
            composer: None,
            lyrics: None,
            lyrics_status: LyricsStatus::None,
            duration_ms: 0,
            cover: None,
        }
    }
}

/// Cambios a aplicar sobre un archivo. `None` deja el tag intacto; una cadena
/// vacía no borra (salvo `lyrics`).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct TagUpdate {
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
    /// `Some("")` limpia la letra explícitamente.
    pub lyrics: Option<String>,
    /// Imagen cruda; se guarda tal cual salvo que `process_cover` esté activo.
    pub cover: Option<Vec<u8>>,
    pub clear_cover: bool,
}

/// Opciones de escritura de tags.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WriteTagOptions {
    /// Captura y restaura `atime_ns`/`mtime_ns` del audio.
    pub preserve_mtime: bool,
    /// Recorta a cuadrado centrado y recodifica la portada en JPEG 95. Solo lo
    /// usa el recorte de la miniatura descargada; el resto de portadas
    /// (proveedores, ya cuadradas) se escriben sin re-codificar.
    pub process_cover: bool,
}

impl Default for WriteTagOptions {
    fn default() -> Self {
        Self {
            preserve_mtime: true,
            process_cover: false,
        }
    }
}

/// Recorta a cuadrado centrado la portada ya incrustada en `path` (la que deja
/// `yt-dlp`/`ffmpeg` al descargar) y la recodifica en JPEG 95, sin tocar el
/// resto de tags ni el `mtime`.
///
/// Devuelve `Ok(true)` si la portada se reemplazó; `Ok(false)` si no había
/// portada o ya era cuadrada (no se re-codifica para no perder calidad).
pub fn square_crop_embedded_cover(path: impl AsRef<Path>) -> Result<bool> {
    let path = path.as_ref();
    let tags = read_tags(path)?;
    let Some(cover) = tags.cover else {
        return Ok(false);
    };
    if cover.width == cover.height {
        return Ok(false);
    }
    let update = TagUpdate {
        cover: Some(cover.data),
        ..TagUpdate::default()
    };
    write_tags(
        path,
        &update,
        WriteTagOptions {
            process_cover: true,
            ..WriteTagOptions::default()
        },
    )?;
    Ok(true)
}

/// Clasifica una letra ausente/vacía, sincronizada (LRC) o plana.
pub fn classify_lyrics(text: Option<&str>) -> LyricsStatus {
    match text {
        None => LyricsStatus::None,
        Some(value) => {
            if value.trim().is_empty() {
                return LyricsStatus::None;
            }
            if value.lines().any(is_lrc_timestamp_line) {
                LyricsStatus::Synced
            } else {
                LyricsStatus::Plain
            }
        }
    }
}

fn is_lrc_timestamp_line(line: &str) -> bool {
    let trimmed = line.trim_start();
    let Some(rest) = trimmed.strip_prefix('[') else {
        return false;
    };
    let Some(end) = rest.find(']') else {
        return false;
    };
    let inside = &rest[..end];
    inside.contains(':') && inside.chars().any(|c| c.is_ascii_digit())
}

fn guess_mime(data: &[u8]) -> &'static str {
    if data.starts_with(&[0x89, b'P', b'N', b'G']) {
        "image/png"
    } else if data.starts_with(&[0xFF, 0xD8]) {
        "image/jpeg"
    } else if data.starts_with(b"GIF8") {
        "image/gif"
    } else if data.starts_with(b"BM") {
        "image/bmp"
    } else {
        "application/octet-stream"
    }
}

fn parse_year(raw: &str) -> Option<i64> {
    let trimmed = raw.trim();
    let digits: String = trimmed
        .chars()
        .take_while(|c| c.is_ascii_digit())
        .take(4)
        .collect();
    if digits.len() == 4 {
        return digits.parse().ok();
    }
    trimmed.parse().ok()
}

fn title_fallback(path: &Path) -> String {
    path.file_stem()
        .map(|stem| stem.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// Lee los tags de un archivo de audio.
pub fn read_tags(path: impl AsRef<Path>) -> Result<AudioTags> {
    let path = path.as_ref();
    let tagged = Probe::open(path)
        .map_err(|source| TagError::Read {
            path: path.to_path_buf(),
            source,
        })?
        .guess_file_type()
        .map_err(|source| TagError::io(path, source))?
        .read()
        .map_err(|source| TagError::Read {
            path: path.to_path_buf(),
            source,
        })?;

    let duration_ms = tagged.properties().duration().as_millis() as i64;
    let tag = tagged.primary_tag().or_else(|| tagged.first_tag());

    let mut result = AudioTags::missing(path);
    result.exists = true;
    result.duration_ms = duration_ms;

    if let Some(tag) = tag {
        result.title = tag.title().map(|value| value.into_owned()).unwrap_or_default();
        result.artist = tag.artist().map(|value| value.into_owned()).unwrap_or_default();
        result.album = tag.album().map(|value| value.into_owned()).unwrap_or_default();
        result.album_artist = tag
            .get_string(ItemKey::AlbumArtist)
            .map(str::to_string)
            .filter(|value| !value.is_empty());
        result.year = tag
            .get_string(ItemKey::RecordingDate)
            .or_else(|| tag.get_string(ItemKey::Year))
            .and_then(parse_year);
        result.genre = tag
            .genre()
            .map(|value| value.into_owned())
            .filter(|value| !value.is_empty());
        result.track_number = tag.track().map(|value| value as i64);
        result.disc_number = tag.disk().map(|value| value as i64);
        result.isrc = tag
            .get_string(ItemKey::Isrc)
            .map(str::to_string)
            .filter(|value| !value.is_empty());
        result.composer = tag
            .get_string(ItemKey::Composer)
            .map(str::to_string)
            .filter(|value| !value.is_empty());
        result.lyrics = tag
            .get_string(ItemKey::Lyrics)
            .or_else(|| tag.get_string(ItemKey::UnsyncLyrics))
            .map(str::to_string)
            .filter(|value| !value.is_empty());

        let picture = tag
            .get_picture_type(PictureType::CoverFront)
            .or_else(|| tag.pictures().first());
        result.cover = picture.map(CoverArt::from_picture);
    }

    if result.title.is_empty() {
        result.title = title_fallback(path);
    }
    result.lyrics_status = classify_lyrics(result.lyrics.as_deref());
    Ok(result)
}

/// Variante que nunca falla: devuelve [`AudioTags::missing`] si el archivo no
/// existe o no se puede leer.
pub fn read_tags_safe(path: impl AsRef<Path>) -> AudioTags {
    let path = path.as_ref();
    read_tags(path).unwrap_or_else(|_| AudioTags::missing(path))
}

fn set_text_if_nonempty(tag: &mut Tag, key: ItemKey, value: &Option<String>) {
    if let Some(text) = value {
        if !text.is_empty() {
            tag.insert_text(key, text.clone());
        }
    }
}

/// Descarta todas las portadas embebidas del tag.
///
/// Los contenedores M4A/MP4 no guardan el tipo de imagen (`lofty` las devuelve
/// como `PictureType::Other`), así que `remove_picture_type(CoverFront)` dejaba
/// intacta la miniatura que `yt-dlp`/`ffmpeg` incrustan al descargar y el
/// reproductor seguía mostrando la portada vieja. Soniq es dueño de la portada:
/// reemplazarla o quitarla implica eliminar todas las existentes.
fn remove_all_pictures(tag: &mut Tag) {
    while !tag.pictures().is_empty() {
        tag.remove_picture(0);
    }
}

fn apply_update(tag: &mut Tag, update: &TagUpdate, options: WriteTagOptions) -> Result<()> {
    if let Some(value) = &update.title {
        if !value.is_empty() {
            tag.set_title(value.clone());
        }
    }
    if let Some(value) = &update.artist {
        if !value.is_empty() {
            tag.set_artist(value.clone());
        }
    }
    if let Some(value) = &update.album {
        if !value.is_empty() {
            tag.set_album(value.clone());
        }
    }
    set_text_if_nonempty(tag, ItemKey::AlbumArtist, &update.album_artist);
    set_text_if_nonempty(tag, ItemKey::Genre, &update.genre);
    set_text_if_nonempty(tag, ItemKey::Isrc, &update.isrc);
    set_text_if_nonempty(tag, ItemKey::Composer, &update.composer);

    if let Some(year) = update.year {
        tag.insert_text(ItemKey::RecordingDate, year.to_string());
        tag.insert_text(ItemKey::Year, year.to_string());
    }
    if let Some(track) = update.track_number {
        if let Ok(value) = u32::try_from(track) {
            tag.set_track(value);
        }
    }
    if let Some(disc) = update.disc_number {
        if let Ok(value) = u32::try_from(disc) {
            tag.set_disk(value);
        }
    }

    if let Some(lyrics) = &update.lyrics {
        if lyrics.is_empty() {
            // Única excepción a la política de no borrar: limpieza explícita.
            tag.remove_key(ItemKey::Lyrics);
            tag.remove_key(ItemKey::UnsyncLyrics);
        } else {
            // ID3v2 no admite `Lyrics`; el resto de formatos prefiere
            // `Lyrics`. Se escriben ambos (ignorando el no soportado).
            tag.insert_text(ItemKey::Lyrics, lyrics.clone());
            tag.insert_text(ItemKey::UnsyncLyrics, lyrics.clone());
        }
    }

    if update.clear_cover {
        remove_all_pictures(tag);
    }
    if let Some(raw) = &update.cover {
        if !raw.is_empty() {
            let data = if options.process_cover {
                normalize_cover(raw)?
            } else {
                raw.clone()
            };
            let mime = if options.process_cover {
                MimeType::Jpeg
            } else {
                MimeType::from_str(guess_mime(&data))
            };
            let picture = Picture::unchecked(data)
                .pic_type(PictureType::CoverFront)
                .mime_type(mime)
                .description("Cover")
                .build();
            remove_all_pictures(tag);
            tag.push_picture(picture);
        }
    }
    Ok(())
}

/// Escribe tags de forma atómica, respetando `preserve_mtime` por defecto.
pub fn write_tags(
    path: impl AsRef<Path>,
    update: &TagUpdate,
    options: WriteTagOptions,
) -> Result<()> {
    let path = path.as_ref();
    if !path.exists() {
        return Err(TagError::io(
            path,
            std::io::Error::new(std::io::ErrorKind::NotFound, "archivo de audio ausente"),
        ));
    }

    let original_times = if options.preserve_mtime {
        capture_file_times(path).ok()
    } else {
        None
    };

    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    let file_name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "audio".to_string());
    let temp_path = parent.join(format!(
        ".{file_name}.soniq-{}-{}.tmp",
        std::process::id(),
        soniq_core::now_unix_ms()
    ));

    let result = (|| -> Result<()> {
        fs::copy(path, &temp_path).map_err(|source| TagError::io(&temp_path, source))?;

        let mut tagged = Probe::open(&temp_path)
            .map_err(|source| TagError::Read {
                path: temp_path.clone(),
                source,
            })?
            .guess_file_type()
            .map_err(|source| TagError::io(&temp_path, source))?
            .read()
            .map_err(|source| TagError::Read {
                path: temp_path.clone(),
                source,
            })?;

        let tag_type = tagged.primary_tag_type();
        if tagged.primary_tag().is_none() {
            tagged.insert_tag(Tag::new(tag_type));
        }
        {
            let tag = tagged
                .primary_tag_mut()
                .ok_or_else(|| TagError::UnsupportedWrite {
                    path: path.to_path_buf(),
                })?;
            apply_update(tag, update, options)?;
        }

        tagged
            .save_to_path(&temp_path, LoftyWriteOptions::default())
            .map_err(|source| TagError::Write {
                path: temp_path.clone(),
                source,
            })?;
        drop(tagged);

        fs::rename(&temp_path, path).map_err(|source| TagError::io(path, source))?;
        Ok(())
    })();

    if result.is_err() {
        let _ = fs::remove_file(&temp_path);
        return result;
    }

    if let Some(times) = original_times {
        restore_file_times(path, times).map_err(|source| TagError::io(path, source))?;
    }
    Ok(())
}

/// Elige la portada candidata según el umbral (`>= 0.80`) y la prioridad
/// **Apple > Spotify > Deezer**, desempatando por confianza.
///
/// La selección manual del usuario no pasa por aquí (no se filtra por umbral).
pub fn pick_cover_candidate(candidates: &[MatchCandidate]) -> Option<&MatchCandidate> {
    let mut eligible: Vec<&MatchCandidate> = candidates
        .iter()
        .filter(|candidate| {
            candidate.has_cover() && candidate.confidence_or_zero() >= COVER_MIN_CONFIDENCE
        })
        .collect();
    eligible.sort_by(|a, b| {
        a.source
            .rank()
            .cmp(&b.source.rank())
            .then_with(|| b.confidence_or_zero().total_cmp(&a.confidence_or_zero()))
    });
    eligible.into_iter().next()
}

/// Alias de comodidad para leer tags sin fallar.
pub fn probe(path: impl AsRef<Path>) -> AudioTags {
    read_tags_safe(path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use soniq_core::Provider;

    #[test]
    fn classifies_lyrics_status() {
        assert_eq!(classify_lyrics(None), LyricsStatus::None);
        assert_eq!(classify_lyrics(Some("   ")), LyricsStatus::None);
        assert_eq!(
            classify_lyrics(Some("[00:12.34] Hola\n[00:15.00] Mundo")),
            LyricsStatus::Synced
        );
        assert_eq!(
            classify_lyrics(Some("Hola mundo\nsin tiempos")),
            LyricsStatus::Plain
        );
    }

    #[test]
    fn parses_years() {
        assert_eq!(parse_year("2024"), Some(2024));
        assert_eq!(parse_year("2024-05-01"), Some(2024));
        assert_eq!(parse_year(""), None);
    }

    #[test]
    fn cover_write_replaces_pictures_of_any_type() {
        // M4A/MP4 no guardan tipo de imagen: `yt-dlp` deja la miniatura como
        // `Other`. Al escribir una portada nueva debe quedar solo esa.
        let mut tag = Tag::new(lofty::tag::TagType::Id3v2);
        tag.push_picture(
            Picture::unchecked(vec![0x0A, 0x0B])
                .pic_type(PictureType::Other)
                .mime_type(MimeType::Jpeg)
                .build(),
        );
        tag.push_picture(
            Picture::unchecked(vec![0x0C, 0x0D])
                .pic_type(PictureType::CoverFront)
                .mime_type(MimeType::Jpeg)
                .build(),
        );

        let image = image::RgbImage::from_pixel(8, 8, image::Rgb([1, 2, 3]));
        let mut png = Vec::new();
        image
            .write_to(
                &mut std::io::Cursor::new(&mut png),
                image::ImageFormat::Png,
            )
            .expect("png de prueba");

        let update = TagUpdate {
            cover: Some(png),
            ..TagUpdate::default()
        };
        apply_update(&mut tag, &update, WriteTagOptions::default()).expect("aplicar portada");

        assert_eq!(tag.pictures().len(), 1);
        let picture = &tag.pictures()[0];
        assert_eq!(picture.pic_type(), PictureType::CoverFront);
        // Sin recorte (`process_cover = false` por defecto): bytes intactos.
        assert!(picture.data().starts_with(&[0x89, b'P', b'N', b'G']));
    }

    #[test]
    fn clear_cover_removes_pictures_of_any_type() {
        let mut tag = Tag::new(lofty::tag::TagType::Id3v2);
        tag.push_picture(
            Picture::unchecked(vec![0x0A])
                .pic_type(PictureType::Other)
                .mime_type(MimeType::Jpeg)
                .build(),
        );

        let update = TagUpdate {
            clear_cover: true,
            ..TagUpdate::default()
        };
        apply_update(&mut tag, &update, WriteTagOptions::default()).expect("quitar portada");
        assert!(tag.pictures().is_empty());
    }

    #[test]
    fn pick_cover_respects_threshold_and_priority() {
        let mut deezer = MatchCandidate {
            source: Provider::Deezer,
            confidence: Some(0.99),
            cover_url: Some("https://deezer/cover.jpg".to_string()),
            ..MatchCandidate::default()
        };
        let mut spotify = MatchCandidate {
            source: Provider::Spotify,
            confidence: Some(0.95),
            cover_url: Some("https://spotify/cover.jpg".to_string()),
            ..MatchCandidate::default()
        };
        let mut apple = MatchCandidate {
            source: Provider::Apple,
            confidence: Some(0.81),
            cover_url: Some("https://apple/cover.jpg".to_string()),
            ..MatchCandidate::default()
        };

        let binding = [deezer.clone(), spotify.clone(), apple.clone()];
        let picked = pick_cover_candidate(&binding).expect("portada elegible");
        assert_eq!(picked.source, Provider::Apple);

        // Por debajo del umbral se ignora aunque la prioridad sea mayor.
        apple.confidence = Some(0.79);
        let binding = [deezer.clone(), spotify.clone(), apple.clone()];
        let picked = pick_cover_candidate(&binding).expect("portada elegible");
        assert_eq!(picked.source, Provider::Spotify);

        // Sin cover_url no se elige.
        spotify.cover_url = None;
        deezer.cover_url = None;
        assert!(pick_cover_candidate(&[deezer, spotify, apple]).is_none());
    }
}
