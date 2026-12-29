//! Tests de integración de `soniq-metadata` con WAV sintéticos temporales.

use std::io::Write;
use std::path::{Path, PathBuf};

use soniq_core::{capture_file_times, restore_file_times, FileTimestamp, MatchCandidate, Provider};
use soniq_metadata::{
    analyze_file, apply_order_from_m3u, is_audio_path, is_auto_write_eligible,
    order_paths_by_m3u, pick_auto_write, prepare_for_write, read_file_info, read_local_metadata,
    scan_folder, spotify_track_id, write_metadata, write_metadata_with_cover, FinalMetadata,
    MtimeStamper, WriteOptions, DEFAULT_ORDER_INTERVAL_MS,
};
use soniq_providers::ProviderRegistry;
use soniq_tags::read_tags;

fn write_silent_wav(path: &Path) {
    let sample_rate: u32 = 8_000;
    let samples: Vec<i16> = vec![0; 4_000];
    let data_len = (samples.len() * 2) as u32;
    let mut bytes = Vec::new();
    bytes.extend_from_slice(b"RIFF");
    bytes.extend_from_slice(&(36 + data_len).to_le_bytes());
    bytes.extend_from_slice(b"WAVE");
    bytes.extend_from_slice(b"fmt ");
    bytes.extend_from_slice(&16u32.to_le_bytes());
    bytes.extend_from_slice(&1u16.to_le_bytes());
    bytes.extend_from_slice(&1u16.to_le_bytes());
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

fn temp_wav_named(directory: &tempfile::TempDir, name: &str) -> PathBuf {
    let path = directory.path().join(name);
    write_silent_wav(&path);
    path
}

#[test]
fn scan_folder_lists_direct_audio_files_sorted() {
    let directory = tempfile::tempdir().unwrap();
    let b = temp_wav_named(&directory, "b.MP3");
    let a = temp_wav_named(&directory, "a.wav");
    std::fs::write(directory.path().join("nota.txt"), b"hola").unwrap();
    let nested = directory.path().join("sub");
    std::fs::create_dir(&nested).unwrap();
    write_silent_wav(&nested.join("nested.wav"));

    let files = scan_folder(directory.path()).unwrap();
    let names: Vec<&str> = files.iter().map(|entry| entry.name.as_str()).collect();
    assert_eq!(names, vec!["a.wav", "b.MP3"]);
    assert_eq!(files[0].path, a);
    assert_eq!(files[1].path, b);
    assert!(files[0].size_bytes > 0);
    assert!(files[0].mtime_ms > 0);
    assert!(is_audio_path(Path::new("x.m4a")));
    assert!(!is_audio_path(Path::new("x.txt")));
    assert!(scan_folder(directory.path().join("missing")).is_err());
}

#[test]
fn reads_local_metadata_with_embedded_cover_and_fallback_title() {
    let directory = tempfile::tempdir().unwrap();
    let path = temp_wav_named(&directory, "sin tags.wav");
    let untagged = read_local_metadata(&path).unwrap();
    assert_eq!(untagged.tags.title, "sin tags");
    assert!(untagged.cover.is_none());
    assert!((untagged.duration_ms - 500).abs() <= 5);

    let cover = png_bytes(120, 80, [20, 120, 200]);
    let final_meta = FinalMetadata {
        title: Some("Canción".to_string()),
        artist: Some("Artista".to_string()),
        album: Some("Álbum".to_string()),
        album_artist: Some("AA".to_string()),
        year: Some(2024),
        genre: Some("Pop".to_string()),
        track_number: Some(2),
        disc_number: None,
        isrc: Some("USABC1234567".to_string()),
        composer: Some("Comp".to_string()),
        lyrics: Some("[00:01.00] Hola\n[00:02.00] Mundo".to_string()),
        cover_url: Some("http://127.0.0.1:1/never.jpg".to_string()),
        cover_bytes: Some(cover),
        clear_cover: false,
    };
    let outcome =
        write_metadata_with_cover(&path, &final_meta, None, WriteOptions::default()).unwrap();
    assert!(!outcome.cover_embedded);

    // `write_metadata` usa `cover_bytes` sin descargar `cover_url`.
    let outcome =
        futures_lite_block(write_metadata(&path, &final_meta, WriteOptions::default())).unwrap();
    assert!(outcome.cover_embedded);

    let local = read_local_metadata(&path).unwrap();
    assert_eq!(local.tags.title, "Canción");
    assert_eq!(local.tags.artist, "Artista");
    assert_eq!(local.tags.album, "Álbum");
    assert_eq!(local.tags.album_artist, "AA");
    assert_eq!(local.tags.year, Some(2024));
    assert_eq!(local.tags.genre, "Pop");
    assert_eq!(local.tags.track_number, Some(2));
    assert_eq!(local.tags.disc_number, Some(1));
    assert_eq!(local.tags.isrc, "USABC1234567");
    assert_eq!(local.tags.composer, "Comp");
    assert_eq!(local.tags.lyrics, "[00:01.00] Hola\n[00:02.00] Mundo");
    let embedded = local.cover.expect("portada");
    assert_eq!(embedded.mime, "image/jpeg");
    assert_eq!(embedded.format.as_deref(), Some("JPEG"));
    assert_eq!((embedded.width, embedded.height), (80, 80));
    assert!(embedded.data.starts_with(&[0xFF, 0xD8]));
    assert!(embedded.data_url.starts_with("data:image/jpeg;base64,"));
    assert_eq!(embedded.size_bytes, embedded.data.len());

    let info = read_file_info(&path);
    assert_eq!(info.title, "Canción");
    assert_eq!(info.artist, "Artista");
    assert_eq!(info.album, "Álbum");
    assert!(info.duration_ms > 0);
    let missing_info = read_file_info(directory.path().join("ausente.wav"));
    assert_eq!(missing_info.title, "ausente");
    assert_eq!(missing_info.artist, "");
    assert_eq!(missing_info.duration_ms, 0);
}

#[test]
fn read_local_metadata_does_not_modify_file_or_mtime() {
    let directory = tempfile::tempdir().unwrap();
    let path = temp_wav_named(&directory, "inspect.wav");
    let before = std::fs::metadata(&path).unwrap();
    let before_mtime = before.modified().unwrap();
    let before_len = before.len();

    // Lectura pura de Inspect: no debe tocar el archivo ni su mtime.
    let local = read_local_metadata(&path).unwrap();
    assert_eq!(local.tags.title, "inspect");

    let after = std::fs::metadata(&path).unwrap();
    assert_eq!(after.modified().unwrap(), before_mtime);
    assert_eq!(after.len(), before_len);
    assert_eq!(local.path, path);
}

#[test]
fn read_local_metadata_falls_back_on_corrupt_audio() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("corrupto.wav");
    std::fs::write(&path, b"esto no es un archivo de audio valido").unwrap();

    let local = read_local_metadata(&path).unwrap();
    assert_eq!(local.tags.title, "corrupto");
    assert_eq!(local.duration_ms, 0);
    assert!(local.cover.is_none());
    assert_eq!(local.lyrics_status, soniq_core::LyricsStatus::None);
}

#[test]
fn analyze_file_surfaces_provider_errors_without_failing() {
    let directory = tempfile::tempdir().unwrap();
    let path = temp_wav_named(&directory, "pista.wav");
    let mut registry = ProviderRegistry::new()
        .with_spotify("soniq-python-inexistente", "spotify-bridge-inexistente.py");

    let result = futures_lite_block(analyze_file(&path, &mut registry, None));
    assert!(result.matches.is_empty());
    assert!(
        result.errors.iter().any(|error| error.contains("Spotify")),
        "errores: {:?}",
        result.errors
    );
    assert!(!result.warnings.is_empty());
    assert_eq!(result.source_file, path);
}

#[test]
fn writer_clears_cover_and_reports_cover_download_errors() {
    let directory = tempfile::tempdir().unwrap();
    let path = temp_wav_named(&directory, "portada.wav");

    let with_cover = FinalMetadata {
        title: Some("Pista".to_string()),
        ..FinalMetadata::default()
    };
    let outcome = write_metadata_with_cover(
        &path,
        &with_cover,
        Some(png_bytes(64, 64, [10, 20, 30])),
        WriteOptions::default(),
    )
    .unwrap();
    assert!(outcome.cover_embedded);
    assert!(outcome.cover_error.is_none());
    assert!(read_local_metadata(&path).unwrap().cover.is_some());

    let cleared = FinalMetadata {
        clear_cover: true,
        ..FinalMetadata::default()
    };
    let outcome =
        write_metadata_with_cover(&path, &cleared, None, WriteOptions::default()).unwrap();
    assert!(!outcome.cover_embedded);
    assert!(outcome.cover_error.is_none());
    assert!(read_local_metadata(&path).unwrap().cover.is_none());

    let failing = FinalMetadata {
        title: Some("Nuevo".to_string()),
        cover_url: Some("no-es-una-url-valida".to_string()),
        ..FinalMetadata::default()
    };
    let outcome =
        futures_lite_block(write_metadata(&path, &failing, WriteOptions::default())).unwrap();
    assert!(!outcome.cover_embedded);
    assert!(outcome.cover_error.is_some());
    // El fallo de portada no impide escribir el resto de tags.
    assert_eq!(read_local_metadata(&path).unwrap().tags.title, "Nuevo");

    let clear_with_url = FinalMetadata {
        clear_cover: true,
        cover_url: Some("no-es-una-url-valida".to_string()),
        ..FinalMetadata::default()
    };
    let outcome = futures_lite_block(write_metadata(
        &path,
        &clear_with_url,
        WriteOptions::default(),
    ))
    .unwrap();
    assert!(!outcome.cover_embedded);
    assert!(outcome.cover_error.is_none());
}

/// Ejecuta un future controlado por nosotros sin añadir dependencias extra al
/// crate: `write_metadata` solo hace trabajo síncrono cuando ya hay
/// `cover_bytes`, así que un runtime actual mínimo basta.
fn futures_lite_block<F: std::future::Future>(future: F) -> F::Output {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(future)
}

#[test]
fn writing_preserves_mtime_by_default_and_never_renames() {
    let directory = tempfile::tempdir().unwrap();
    let path = temp_wav_named(&directory, "original.wav");
    let old = FileTimestamp {
        atime_ns: 1_600_000_000_000_000_000,
        mtime_ns: 1_600_000_000_123_456_700,
    };
    restore_file_times(&path, old).unwrap();

    let metadata = FinalMetadata {
        title: Some("Título".to_string()),
        artist: Some("Artista".to_string()),
        lyrics: None,
        ..FinalMetadata::default()
    };
    write_metadata_with_cover(&path, &metadata, None, WriteOptions::default()).unwrap();
    let after = capture_file_times(&path).unwrap();
    assert_eq!(after.atime_ns, old.atime_ns);
    assert_eq!(after.mtime_ns, old.mtime_ns);
    assert_eq!(
        std::fs::read_dir(directory.path())
            .unwrap()
            .filter_map(Result::ok)
            .count(),
        1
    );

    // `None` conserva la letra existente; `Some("")` la limpia.
    let tagged = FinalMetadata {
        title: Some("Título".to_string()),
        lyrics: Some("[00:01.00] Línea".to_string()),
        ..FinalMetadata::default()
    };
    write_metadata_with_cover(&path, &tagged, None, WriteOptions::default()).unwrap();
    assert_eq!(
        read_tags(&path).unwrap().lyrics_status,
        soniq_core::LyricsStatus::Synced
    );
    let keep = FinalMetadata {
        title: Some(String::new()),
        lyrics: None,
        ..FinalMetadata::default()
    };
    write_metadata_with_cover(&path, &keep, None, WriteOptions::default()).unwrap();
    let tags = read_tags(&path).unwrap();
    assert_eq!(tags.title, "Título");
    assert!(tags.lyrics.is_some());

    write_metadata_with_cover(&path, &metadata, None, WriteOptions::default()).unwrap();
    let cleared = FinalMetadata {
        title: Some("Título".to_string()),
        lyrics: Some(String::new()),
        ..FinalMetadata::default()
    };
    write_metadata_with_cover(&path, &cleared, None, WriteOptions::default()).unwrap();
    let tags = read_tags(&path).unwrap();
    assert_eq!(tags.lyrics, None);
    assert_eq!(tags.lyrics_status, soniq_core::LyricsStatus::None);
}

#[test]
fn auto_write_threshold_is_strict_and_requires_complete_fields() {
    let complete = MatchCandidate {
        source: Provider::Apple,
        title: "T".to_string(),
        artist: "A".to_string(),
        album: "Álbum".to_string(),
        cover_url: Some("https://cover/1.jpg".to_string()),
        confidence: Some(0.8001),
        ..MatchCandidate::default()
    };
    assert!(is_auto_write_eligible(&complete, 80.0));
    let at_boundary = MatchCandidate {
        confidence: Some(0.80),
        ..complete.clone()
    };
    assert!(!is_auto_write_eligible(&at_boundary, 80.0));
    assert!(is_auto_write_eligible(&at_boundary, 79.9));
    let no_cover = MatchCandidate {
        cover_url: None,
        ..complete.clone()
    };
    assert!(!is_auto_write_eligible(&no_cover, 80.0));
    let no_album = MatchCandidate {
        album: String::new(),
        ..complete.clone()
    };
    assert!(!is_auto_write_eligible(&no_album, 80.0));

    let list = vec![at_boundary, complete.clone()];
    let picked = pick_auto_write(&list, 80.0).expect("segundo candidato");
    assert_eq!(picked.confidence, Some(0.8001));
    assert!(pick_auto_write(&list, 90.0).is_none());
}

#[test]
fn prepare_merges_missing_fields_and_picks_best_cover_without_lyrics() {
    let runtime = futures_lite_block(async {
        let selected = MatchCandidate {
            source: Provider::Deezer,
            title: "Canción".to_string(),
            artist: "Artista".to_string(),
            album: String::new(),
            cover_url: None,
            confidence: Some(0.92),
            ..MatchCandidate::default()
        };
        let apple = MatchCandidate {
            source: Provider::Apple,
            title: "Canción".to_string(),
            artist: "Artista".to_string(),
            album: "Álbum Apple".to_string(),
            album_artist: Some("AA".to_string()),
            year: Some(2020),
            cover_url: Some("https://apple/cover.jpg".to_string()),
            confidence: Some(0.86),
            ..MatchCandidate::default()
        };
        let deezer_hq = MatchCandidate {
            source: Provider::Deezer,
            title: "Canción".to_string(),
            artist: "Artista".to_string(),
            cover_url: Some("https://deezer/cover.jpg".to_string()),
            confidence: Some(0.99),
            ..MatchCandidate::default()
        };
        prepare_for_write(None, &[selected, apple, deezer_hq], 0, false, None).await
    });

    assert!(runtime.errors.is_empty());
    assert_eq!(runtime.matched.album, "Álbum Apple");
    assert_eq!(runtime.matched.album_artist.as_deref(), Some("AA"));
    assert_eq!(runtime.matched.year, Some(2020));
    assert_eq!(
        runtime.matched.cover_url.as_deref(),
        Some("https://apple/cover.jpg")
    );
    assert!(runtime.lyrics.is_none());
    assert!(runtime.lyrics_provider.is_none());

    let invalid = futures_lite_block(prepare_for_write(None, &[], 0, false, None));
    assert!(!invalid.errors.is_empty());
}

#[test]
fn spotify_ids_are_extracted_from_raw_uri_and_url() {
    assert_eq!(
        spotify_track_id("4uLU6hMCjMI75M1A2tKUQC").as_deref(),
        Some("4uLU6hMCjMI75M1A2tKUQC")
    );
    assert_eq!(
        spotify_track_id("spotify:track:4uLU6hMCjMI75M1A2tKUQC?si=abc").as_deref(),
        Some("4uLU6hMCjMI75M1A2tKUQC")
    );
    assert_eq!(
        spotify_track_id("https://open.spotify.com/track/4uLU6hMCjMI75M1A2tKUQC?si=xyz").as_deref(),
        Some("4uLU6hMCjMI75M1A2tKUQC")
    );
    assert_eq!(
        spotify_track_id("https://open.spotify.com/intl-es/track/abc123/"),
        Some("abc123".to_string())
    );
    assert_eq!(spotify_track_id("   "), None);
    assert_eq!(spotify_track_id("https://open.spotify.com/album/xyz"), None);
    assert_eq!(spotify_track_id("texto con espacios"), None);
}

#[test]
fn order_paths_by_m3u_puts_listed_entries_first_and_preserves_order() {
    let directory = tempfile::tempdir().unwrap();
    let a = temp_wav_named(&directory, "a.wav");
    let b = temp_wav_named(&directory, "b.wav");
    let c = temp_wav_named(&directory, "c.wav");
    let d = temp_wav_named(&directory, "d.wav");
    let m3u = directory.path().join("lista.m3u8");
    std::fs::write(
        &m3u,
        "#EXTM3U\n#EXTINF:0,C\nc.wav\n#EXTINF:0,A\na.wav\n#EXTINF:0,X\nno-existe.wav\n",
    )
    .unwrap();
    let scanned = vec![a.clone(), b.clone(), c.clone(), d.clone()];
    let ordered = order_paths_by_m3u(&m3u, &scanned).unwrap();
    assert_eq!(ordered, vec![c, a, b, d]);
}

#[test]
fn apply_order_gives_most_recent_mtime_to_first_visible_path() {
    let directory = tempfile::tempdir().unwrap();
    let a = temp_wav_named(&directory, "a.wav");
    let b = temp_wav_named(&directory, "b.wav");
    let c = temp_wav_named(&directory, "c.wav");
    let future_now = 4_000_000_000_000i64;
    let mut stamper = MtimeStamper::new();
    let result = stamper.apply_order_at(&[a.clone(), b.clone(), c.clone()], 2_000, future_now);

    assert_eq!(result.applied, 3);
    assert_eq!(result.requested, 3);
    assert_eq!(result.interval_ms, 2_000);
    assert!(result.errors.is_empty());
    assert_eq!(result.stamped.len(), 3);
    assert_eq!(result.stamped[0].path, a);
    assert_eq!(result.stamped[0].mtime_ms, future_now + 6_000);
    assert_eq!(result.stamped[1].mtime_ms, future_now + 4_000);
    assert_eq!(result.stamped[2].mtime_ms, future_now + 2_000);

    // El estado monotónico nunca retrocede aunque el reloj vuelva atrás.
    let second = stamper.apply_order_at(&[b.clone()], 2_000, 1_000);
    assert!(second.stamped[0].mtime_ms > result.stamped[0].mtime_ms);
    assert_eq!(DEFAULT_ORDER_INTERVAL_MS, 2_000);

    // Un path ausente se reporta sin abortar al resto.
    let missing = directory.path().join("ausente.wav");
    let with_missing = MtimeStamper::new().apply_order_at(&[missing, a], 2_000, future_now);
    assert_eq!(with_missing.applied, 1);
    assert_eq!(with_missing.errors.len(), 1);
}

#[test]
fn apply_order_from_m3u_orders_m3u_tracks_first() {
    let directory = tempfile::tempdir().unwrap();
    let a = temp_wav_named(&directory, "a.wav");
    let b = temp_wav_named(&directory, "b.wav");
    let c = temp_wav_named(&directory, "c.wav");
    let m3u = directory.path().join("lista.m3u");
    std::fs::write(&m3u, "#EXTM3U\n#EXTINF:0,C\nc.wav\n#EXTINF:0,A\na.wav\n").unwrap();
    let scanned = vec![a.clone(), b.clone(), c.clone()];
    let mut stamper = MtimeStamper::new();
    let result = apply_order_from_m3u(&mut stamper, &m3u, &scanned, 2_000).unwrap();
    assert_eq!(result.applied, 3);
    assert_eq!(result.stamped[0].path, c);
    assert_eq!(result.stamped[1].path, a);
    assert_eq!(result.stamped[2].path, b);
    assert!(result.stamped[0].mtime_ms > result.stamped[1].mtime_ms);
    assert!(result.stamped[1].mtime_ms > result.stamped[2].mtime_ms);

    // Verificación real en disco: el orden por mtime descendente coincide.
    let mut actual = vec![a, b, c];
    actual.sort_by_key(|path| std::cmp::Reverse(capture_file_times(path).unwrap().mtime_ns));
    let expected: Vec<PathBuf> = result
        .stamped
        .iter()
        .map(|item| item.path.clone())
        .collect();
    assert_eq!(actual, expected);
}
