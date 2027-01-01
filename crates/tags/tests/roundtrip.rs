//! Roundtrip de lectura/escritura de tags sobre un WAV sintético.
//!
//! Los fixtures reales de MP3/M4A/FLAC/OPUS son opcionales y no se versionan
//! (`tests/fixtures/audio/real/`); el WAV se genera aquí para ejercitar `lofty`
//! sin dependencias externas.

use std::io::Write;
use std::path::{Path, PathBuf};

use soniq_core::{capture_file_times, restore_file_times, FileTimestamp, LyricsStatus};
use soniq_tags::{
    probe, read_tags, square_crop_embedded_cover, write_tags, TagUpdate, WriteTagOptions,
};

fn write_silent_wav(path: &Path) {
    let sample_rate: u32 = 8_000;
    let samples: Vec<i16> = vec![0; 4_000]; // 0.5 s mono 16-bit
    let data_len = (samples.len() * 2) as u32;
    let mut bytes = Vec::new();
    bytes.extend_from_slice(b"RIFF");
    bytes.extend_from_slice(&(36 + data_len).to_le_bytes());
    bytes.extend_from_slice(b"WAVE");
    bytes.extend_from_slice(b"fmt ");
    bytes.extend_from_slice(&16u32.to_le_bytes());
    bytes.extend_from_slice(&1u16.to_le_bytes()); // PCM
    bytes.extend_from_slice(&1u16.to_le_bytes()); // mono
    bytes.extend_from_slice(&sample_rate.to_le_bytes());
    bytes.extend_from_slice(&(sample_rate * 2).to_le_bytes());
    bytes.extend_from_slice(&2u16.to_le_bytes());
    bytes.extend_from_slice(&16u16.to_le_bytes());
    bytes.extend_from_slice(b"data");
    bytes.extend_from_slice(&data_len.to_le_bytes());
    for sample in samples {
        bytes.extend_from_slice(&sample.to_le_bytes());
    }
    let mut file = std::fs::File::create(path).unwrap();
    file.write_all(&bytes).unwrap();
}

fn png_bytes(width: u32, height: u32, color: [u8; 3]) -> Vec<u8> {
    let image: image::RgbImage = image::ImageBuffer::from_pixel(width, height, image::Rgb(color));
    let mut bytes = Vec::new();
    image
        .write_to(
            &mut std::io::Cursor::new(&mut bytes),
            image::ImageFormat::Png,
        )
        .unwrap();
    bytes
}

fn temp_wav() -> (tempfile::TempDir, PathBuf) {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("canción ñ.wav");
    write_silent_wav(&path);
    (directory, path)
}

fn full_update() -> TagUpdate {
    TagUpdate {
        title: Some("Déjà Vu 🎵".to_string()),
        artist: Some("Artiste & Cía".to_string()),
        album: Some("Álbum 夜".to_string()),
        album_artist: Some("Album Artist".to_string()),
        year: Some(2024),
        genre: Some("Synthwave".to_string()),
        track_number: Some(3),
        disc_number: Some(1),
        isrc: Some("USABC1234567".to_string()),
        composer: Some("Compositor".to_string()),
        lyrics: Some("[00:01.00] Hola\r\n[00:02.50] Mundo".to_string()),
        cover: Some(png_bytes(120, 80, [200, 40, 40])),
        clear_cover: false,
    }
}

#[test]
fn missing_and_untagged_files_never_fail() {
    let missing = probe("no/existe/archivo.mp3");
    assert!(!missing.exists);
    assert!(missing.title.is_empty());

    let (directory, path) = temp_wav();
    let tags = read_tags(&path).unwrap();
    assert!(tags.exists);
    // Sin tag de título: fallback al stem.
    assert_eq!(tags.title, "canción ñ");
    assert!(tags.artist.is_empty());
    assert!(tags.album.is_empty());
    assert_eq!(tags.lyrics_status, LyricsStatus::None);
    assert!((tags.duration_ms - 500).abs() <= 5, "duration={}", tags.duration_ms);
    assert!(tags.cover.is_none());
    assert!(directory.path().exists());
}

#[test]
fn full_roundtrip_with_unicode_lyrics_and_cover_crop() {
    let (_directory, path) = temp_wav();
    write_tags(
        &path,
        &full_update(),
        WriteTagOptions {
            process_cover: true,
            ..WriteTagOptions::default()
        },
    )
    .unwrap();

    let tags = read_tags(&path).unwrap();
    assert_eq!(tags.title, "Déjà Vu 🎵");
    assert_eq!(tags.artist, "Artiste & Cía");
    assert_eq!(tags.album, "Álbum 夜");
    assert_eq!(tags.album_artist.as_deref(), Some("Album Artist"));
    assert_eq!(tags.year, Some(2024));
    assert_eq!(tags.genre.as_deref(), Some("Synthwave"));
    assert_eq!(tags.track_number, Some(3));
    assert_eq!(tags.disc_number, Some(1));
    assert_eq!(tags.isrc.as_deref(), Some("USABC1234567"));
    assert_eq!(tags.composer.as_deref(), Some("Compositor"));
    assert_eq!(tags.lyrics_status, LyricsStatus::Synced);
    assert!(tags
        .lyrics
        .as_deref()
        .unwrap()
        .contains("[00:02.50] Mundo"));
    assert!((tags.duration_ms - 500).abs() <= 5);

    let cover = tags.cover.expect("portada embebida");
    assert_eq!(cover.mime, "image/jpeg");
    assert_eq!((cover.width, cover.height), (80, 80));
    assert!(cover.data.starts_with(&[0xFF, 0xD8]));
}

#[test]
fn square_crop_fixes_non_square_embedded_thumbnail() {
    let (_directory, path) = temp_wav();
    // Miniatura 16:9 como la que incrusta `yt-dlp` (sin recorte cuadrado).
    let raw = TagUpdate {
        cover: Some(png_bytes(120, 80, [10, 20, 30])),
        ..TagUpdate::default()
    };
    write_tags(
        &path,
        &raw,
        WriteTagOptions {
            process_cover: false,
            ..WriteTagOptions::default()
        },
    )
    .unwrap();
    let before = read_tags(&path).unwrap().cover.expect("portada");
    assert_eq!((before.width, before.height), (120, 80));

    assert!(square_crop_embedded_cover(&path).unwrap());
    let after = read_tags(&path).unwrap().cover.expect("portada");
    assert_eq!((after.width, after.height), (80, 80));
    assert_eq!(after.mime, "image/jpeg");
    assert!(after.data.starts_with(&[0xFF, 0xD8]));

    // Segunda pasada: ya es cuadrada, no re-codifica.
    assert!(!square_crop_embedded_cover(&path).unwrap());
}

#[test]
fn square_crop_without_cover_is_noop() {
    let (_directory, path) = temp_wav();
    assert!(!square_crop_embedded_cover(&path).unwrap());
    assert!(read_tags(&path).unwrap().cover.is_none());
}

#[test]
fn empty_values_do_not_erase_except_explicit_lyrics() {
    let (_directory, path) = temp_wav();
    write_tags(&path, &full_update(), WriteTagOptions::default()).unwrap();

    let clearing = TagUpdate {
        title: Some(String::new()),
        artist: Some(String::new()),
        album: Some(String::new()),
        genre: Some(String::new()),
        composer: Some(String::new()),
        lyrics: Some(String::new()),
        ..TagUpdate::default()
    };
    write_tags(&path, &clearing, WriteTagOptions::default()).unwrap();

    let tags = read_tags(&path).unwrap();
    assert_eq!(tags.title, "Déjà Vu 🎵");
    assert_eq!(tags.artist, "Artiste & Cía");
    assert_eq!(tags.album, "Álbum 夜");
    assert_eq!(tags.genre.as_deref(), Some("Synthwave"));
    assert_eq!(tags.composer.as_deref(), Some("Compositor"));
    // Excepción: lyrics vacío explícito sí limpia.
    assert_eq!(tags.lyrics, None);
    assert_eq!(tags.lyrics_status, LyricsStatus::None);
    // La portada y el resto de campos permanecen.
    assert!(tags.cover.is_some());
    assert_eq!(tags.year, Some(2024));
    assert_eq!(tags.isrc.as_deref(), Some("USABC1234567"));
}

#[test]
fn plain_lyrics_are_classified_as_plain() {
    let (_directory, path) = temp_wav();
    let update = TagUpdate {
        lyrics: Some("Solo texto\nsin tiempos".to_string()),
        ..TagUpdate::default()
    };
    write_tags(&path, &update, WriteTagOptions::default()).unwrap();
    let tags = read_tags(&path).unwrap();
    assert_eq!(tags.lyrics_status, LyricsStatus::Plain);
    assert_eq!(tags.lyrics.as_deref(), Some("Solo texto\nsin tiempos"));
}

#[test]
fn preserve_mtime_is_default_and_can_be_disabled() {
    let (_directory, path) = temp_wav();
    let old = FileTimestamp {
        atime_ns: 1_600_000_000_000_000_000,
        mtime_ns: 1_600_000_000_123_456_700,
    };
    restore_file_times(&path, old).unwrap();

    let update = TagUpdate {
        title: Some("Preservado".to_string()),
        ..TagUpdate::default()
    };
    write_tags(&path, &update, WriteTagOptions::default()).unwrap();
    let after = capture_file_times(&path).unwrap();
    assert_eq!(after.atime_ns, old.atime_ns);
    assert_eq!(after.mtime_ns, old.mtime_ns);

    std::thread::sleep(std::time::Duration::from_millis(30));
    write_tags(
        &path,
        &update,
        WriteTagOptions {
            preserve_mtime: false,
            ..WriteTagOptions::default()
        },
    )
    .unwrap();
    let after = capture_file_times(&path).unwrap();
    assert_ne!(after.mtime_ns, old.mtime_ns);
}

#[test]
fn atomic_write_leaves_no_temp_files_and_missing_file_errors() {
    let (directory, path) = temp_wav();
    write_tags(&path, &full_update(), WriteTagOptions::default()).unwrap();
    let leftovers: Vec<_> = std::fs::read_dir(directory.path())
        .unwrap()
        .filter_map(|entry| entry.ok())
        .filter(|entry| entry.file_name().to_string_lossy().contains("soniq-"))
        .collect();
    assert!(leftovers.is_empty(), "{leftovers:?}");

    let missing = directory.path().join("ausente.wav");
    assert!(write_tags(&missing, &full_update(), WriteTagOptions::default()).is_err());
}
