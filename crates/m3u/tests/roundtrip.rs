//! Roundtrip de escritura atómica y `preserve_mtime`.

use std::path::PathBuf;

use soniq_core::{capture_file_times, restore_file_times, FileTimestamp};
use soniq_m3u::{parse_file, render, write_atomic, WriteEntry, WriteOptions};

fn entry(directory: &std::path::Path, relative: &str, title: &str, duration_ms: i64) -> WriteEntry {
    WriteEntry {
        path: directory.join(relative),
        title: title.to_string(),
        duration_ms,
    }
}

#[test]
fn renders_header_ms_and_forward_slashes() {
    let base = PathBuf::from(r"C:\Music\Playlists");
    let entries = vec![WriteEntry {
        path: PathBuf::from(r"C:\Music\Library\Artist\01 - Song.mp3"),
        title: "Song, With Comma".to_string(),
        duration_ms: 123_456,
    }];
    let rendered = render(&base, &entries);
    #[cfg(windows)]
    assert_eq!(
        rendered,
        "#EXTM3U\n#EXTINF:123456,Song, With Comma\n../Library/Artist/01 - Song.mp3\n"
    );
    assert!(rendered.starts_with("#EXTM3U\n"));
    assert!(rendered.contains("\n#EXTINF:123456,"));
    assert!(rendered.ends_with(".mp3\n"));
}

#[test]
fn atomic_write_roundtrips_utf8() {
    let directory = tempfile::tempdir().unwrap();
    let playlist = directory.path().join("ñandú.m3u8");
    let entries = vec![
        entry(directory.path(), "Artiste/Álbum/01 - Déjà Vu.mp3", "Déjà Vu 🎵", 215_000),
        entry(directory.path(), "YOASOBI/01 - 夜に駆ける.m4a", "夜に駆ける", 198_000),
    ];

    write_atomic(&playlist, &entries, WriteOptions::default()).unwrap();
    let parsed = parse_file(&playlist).unwrap();
    assert_eq!(parsed.len(), 2);
    assert_eq!(parsed[0].title.as_deref(), Some("Déjà Vu 🎵"));
    assert_eq!(parsed[0].duration_ms(), Some(215_000));
    assert_eq!(parsed[1].title.as_deref(), Some("夜に駆ける"));
    assert_eq!(parsed[1].path, directory.path().join("YOASOBI/01 - 夜に駆ける.m4a"));

    // No quedan temporales junto a la playlist.
    let leftovers: Vec<_> = std::fs::read_dir(directory.path())
        .unwrap()
        .filter_map(|entry| entry.ok())
        .filter(|entry| entry.file_name().to_string_lossy().contains("soniq-"))
        .collect();
    assert!(leftovers.is_empty(), "{leftovers:?}");
}

#[test]
fn preserve_mtime_is_the_default() {
    let directory = tempfile::tempdir().unwrap();
    let playlist = directory.path().join("list.m3u");
    std::fs::write(&playlist, "#EXTM3U\n").unwrap();
    let original = FileTimestamp {
        atime_ns: 1_600_000_000_000_000_000,
        mtime_ns: 1_600_000_000_123_456_700,
    };
    restore_file_times(&playlist, original).unwrap();

    write_atomic(
        &playlist,
        &[entry(directory.path(), "a.mp3", "A", 1_000)],
        WriteOptions::default(),
    )
    .unwrap();

    let after = capture_file_times(&playlist).unwrap();
    assert_eq!(after.atime_ns, original.atime_ns);
    assert_eq!(after.mtime_ns, original.mtime_ns);
}

#[test]
fn disabling_preserve_mtime_lets_the_file_change() {
    let directory = tempfile::tempdir().unwrap();
    let playlist = directory.path().join("list.m3u");
    std::fs::write(&playlist, "#EXTM3U\n").unwrap();
    let original = FileTimestamp {
        atime_ns: 1_600_000_000_000_000_000,
        mtime_ns: 1_600_000_000_123_456_700,
    };
    restore_file_times(&playlist, original).unwrap();
    std::thread::sleep(std::time::Duration::from_millis(30));

    write_atomic(
        &playlist,
        &[entry(directory.path(), "a.mp3", "A", 1_000)],
        WriteOptions {
            preserve_mtime: false,
        },
    )
    .unwrap();

    let after = capture_file_times(&playlist).unwrap();
    assert_ne!(after.mtime_ns, original.mtime_ns);
}
