//! Paridad del parser M3U contra `tests/fixtures/m3u/expected_parse.json`.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::Deserialize;
use soniq_m3u::{
    broken_entries, dedup_by_basename, dedup_by_path, duplicate_basenames, parse_file,
    relative_to, to_forward_slashes,
};

const FIXTURES: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../tests/fixtures/m3u");

#[derive(Debug, Deserialize)]
struct Oracle {
    files: BTreeMap<String, Vec<ExpectedEntry>>,
}

#[derive(Debug, Deserialize)]
struct ExpectedEntry {
    path_line: String,
    is_absolute: bool,
    resolved_relative: String,
    title: Option<String>,
    duration_seconds: Option<f64>,
}

fn fixtures_dir() -> PathBuf {
    Path::new(FIXTURES)
        .canonicalize()
        .expect("directorio de fixtures m3u")
}

fn load() -> Oracle {
    let raw = std::fs::read_to_string(fixtures_dir().join("expected_parse.json"))
        .expect("leer expected_parse.json");
    serde_json::from_str(&raw).expect("parsear expected_parse.json")
}

fn is_absolute_on_platform(line: &str) -> bool {
    if cfg!(windows) {
        // Replica `ntpath.isabs` usado por el oráculo.
        let bytes = line.as_bytes();
        if bytes.len() >= 2 && bytes[1] == b':' && bytes[0].is_ascii_alphabetic() {
            return matches!(bytes.get(2), Some(b'/') | Some(b'\\'));
        }
        matches!(bytes.first(), Some(b'/') | Some(b'\\'))
    } else {
        line.starts_with('/')
    }
}

#[test]
fn parser_matches_expected_parse_json() {
    let oracle = load();
    let base = fixtures_dir();
    assert_eq!(oracle.files.len(), 14);

    for (file, expected_entries) in &oracle.files {
        let entries = parse_file(base.join(file)).unwrap_or_else(|error| {
            panic!("no se pudo parsear {file}: {error}");
        });
        assert_eq!(
            entries.len(),
            expected_entries.len(),
            "número de entradas de {file}"
        );

        for (index, (entry, expected)) in entries.iter().zip(expected_entries).enumerate() {
            let context = format!("{file}[{index}]");
            assert_eq!(entry.path_line, expected.path_line, "{context} path_line");
            let expected_absolute = if cfg!(windows) {
                expected.is_absolute
            } else {
                is_absolute_on_platform(&expected.path_line)
            };
            assert_eq!(
                entry.is_absolute(),
                expected_absolute,
                "{context} is_absolute"
            );
            assert_eq!(entry.title, expected.title, "{context} title");
            match (entry.duration_seconds, expected.duration_seconds) {
                (Some(actual), Some(expected)) => assert!(
                    (actual - expected).abs() < 1e-9,
                    "{context} duration: {actual} != {expected}"
                ),
                (None, None) => {}
                (actual, expected) => {
                    panic!("{context} duration: {actual:?} != {expected:?}")
                }
            }

            if is_absolute_on_platform(&expected.path_line) {
                // En Windows el oráculo relativizó desde otra ubicación; solo
                // comprobamos que la ruta absoluta se conservó.
                assert_eq!(entry.path, PathBuf::from(&expected.path_line), "{context} ruta absoluta");
            } else {
                assert_eq!(
                    to_forward_slashes(&relative_to(&base, &entry.path)),
                    expected.resolved_relative,
                    "{context} resolved_relative"
                );
            }
        }
    }
}

#[test]
fn duplicate_and_broken_reporting_matches_policy() {
    let base = fixtures_dir();
    let duplicates = parse_file(base.join("duplicate_basenames.m3u")).unwrap();
    let groups = duplicate_basenames(&duplicates);
    assert_eq!(groups.len(), 1);
    assert_eq!(groups[0].basename, "01 - Song.mp3");
    assert_eq!(groups[0].indices, vec![0, 1, 2, 3]);

    let by_path = dedup_by_path(&duplicates);
    assert_eq!(by_path.len(), 3);
    assert_eq!(by_path[0].title.as_deref(), Some("Same Name A"));
    assert_eq!(by_path[2].path_line, "C/01 - Song.mp3");

    let by_basename = dedup_by_basename(&duplicates);
    assert_eq!(by_basename.len(), 1);
    assert_eq!(by_basename[0].title.as_deref(), Some("Same Name A"));

    let broken = parse_file(base.join("broken_paths.m3u")).unwrap();
    assert_eq!(broken_entries(&broken), vec![0, 1, 2]);
}

#[test]
fn bom_is_preserved_as_first_path_entry() {
    let entries = parse_file(fixtures_dir().join("bom.m3u8")).unwrap();
    assert_eq!(entries.len(), 2);
    assert_eq!(entries[0].path_line, "\u{feff}#EXTM3U");
    assert_eq!(entries[0].title, None);
    assert_eq!(entries[0].duration_seconds, None);
    assert_eq!(entries[1].title.as_deref(), Some("BOM First Line"));
}

#[test]
fn empty_playlist_has_no_entries() {
    assert!(parse_file(fixtures_dir().join("empty.m3u")).unwrap().is_empty());
}
