//! Tests de integración de `soniq-storage`.

use std::path::{Path, PathBuf};

use soniq_core::{LyricsStatus, SyncRunStatus, TrackStatus};
use soniq_storage::{
    import_legacy_state, normalize_path_key, Database, MetadataCacheEntry, RecentPlaylist,
    ReviewState, SnapshotEntry, TrackRecord, SCHEMA_VERSION,
};

fn fixtures_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/fixtures/json")
        .canonicalize()
        .expect("fixtures json")
}

#[test]
fn track_roundtrip_and_missing_never_deletes() {
    let database = Database::open_in_memory().unwrap();
    let mut track = TrackRecord::pending("abc123", "Midnight City");
    track.artist = "M83".to_string();
    track.album = "Hurry Up, We're Dreaming".to_string();
    track.duration_ms = 244_000;
    track.status = TrackStatus::Downloaded;
    track.lyrics_status = LyricsStatus::Synced;
    track.local_path = Some(r"C:\Music\M83\01 - Midnight City.mp3".to_string());
    track.file_size = Some(9_876_543);
    track.file_mtime_ns = Some(1_735_689_600_123_456_000);
    track.metadata_score = Some(0.9876);
    track.updated_at = 1_735_689_700;

    database.upsert_track(&track).unwrap();
    assert_eq!(database.get_track("abc123").unwrap(), Some(track.clone()));
    assert_eq!(database.count_tracks().unwrap(), 1);

    assert!(database
        .mark_track_missing("abc123", Some("privado"), 1_735_689_800)
        .unwrap());
    let updated = database.get_track("abc123").unwrap().unwrap();
    assert_eq!(updated.status, TrackStatus::Missing);
    assert_eq!(updated.last_error.as_deref(), Some("privado"));
    // La pista y sus datos de archivo se conservan.
    assert_eq!(updated.local_path, track.local_path);
    assert_eq!(database.count_tracks().unwrap(), 1);
    assert_eq!(database.list_tracks_by_status(TrackStatus::Missing).unwrap().len(), 1);
    assert!(database.list_tracks_by_status(TrackStatus::Downloaded).unwrap().is_empty());
}

#[test]
fn playlist_and_snapshot_lock_order() {
    let mut database = Database::open_in_memory().unwrap();
    let playlist_id = database
        .upsert_playlist(
            &normalize_path_key(r"C:\Music\Playlists\roadtrip.m3u"),
            "roadtrip",
            "C:/Music/Playlists/roadtrip.m3u",
            Some("C:/Music/Roadtrip"),
            1_000,
        )
        .unwrap();

    // Segundo upsert conserva el vínculo si no se envía carpeta.
    let same_id = database
        .upsert_playlist(
            &normalize_path_key(r"C:\Music\Playlists\roadtrip.m3u"),
            "roadtrip",
            "C:/Music/Playlists/roadtrip.m3u",
            None,
            2_000,
        )
        .unwrap();
    assert_eq!(same_id, playlist_id);
    let playlist = database.get_playlist(playlist_id).unwrap().unwrap();
    assert_eq!(playlist.linked_folder.as_deref(), Some("C:/Music/Roadtrip"));

    let entries = vec![
        SnapshotEntry {
            position: 0,
            video_id: Some("v1".to_string()),
            entry_path: "A/01.mp3".to_string(),
            extinf_ms: 1_000,
            extinf_title: "A".to_string(),
            is_locked: true,
        },
        SnapshotEntry {
            position: 1,
            video_id: None,
            entry_path: "B/02.mp3".to_string(),
            extinf_ms: 2_000,
            extinf_title: "B".to_string(),
            is_locked: true,
        },
    ];
    let snapshot_id = database
        .create_snapshot(playlist_id, 3_000, Some("primera aprobación"), &entries)
        .unwrap();

    let snapshot = database.latest_snapshot(playlist_id).unwrap().unwrap();
    assert_eq!(snapshot.record.id, snapshot_id);
    assert_eq!(snapshot.record.version, 1);
    assert_eq!(snapshot.entries, entries);
    assert!(snapshot.is_locked(0));
    assert!(!snapshot.is_locked(7));
    assert_eq!(
        database.get_playlist(playlist_id).unwrap().unwrap().approved_snapshot,
        Some(snapshot_id)
    );

    let second_id = database
        .create_snapshot(playlist_id, 4_000, None, &entries[..1])
        .unwrap();
    let latest = database.latest_snapshot(playlist_id).unwrap().unwrap();
    assert_eq!(latest.record.id, second_id);
    assert_eq!(latest.record.version, 2);
    assert_eq!(latest.entries.len(), 1);
    // El snapshot anterior sigue disponible tal cual.
    assert_eq!(database.snapshot_by_id(snapshot_id).unwrap().unwrap().entries.len(), 2);
}

#[test]
fn metadata_cache_requires_exact_size_and_mtime() {
    let database = Database::open_in_memory().unwrap();
    database
        .put_metadata_cache(&MetadataCacheEntry {
            abs_path: r"C:\Music\Song.mp3".to_string(),
            size_bytes: 123,
            mtime_ns: 456,
            title: "Song".to_string(),
            artist: "Artist".to_string(),
            album: "Album".to_string(),
            duration_ms: 1_500,
            updated_at: 1,
        })
        .unwrap();

    assert_eq!(database.count_metadata_cache().unwrap(), 1);
    // Se acepta separador `/` al consultar.
    let hit = database
        .get_valid_metadata_cache("C:/Music/Song.mp3", 123, 456)
        .unwrap()
        .expect("hit de caché");
    assert_eq!(hit.title, "Song");
    assert_eq!(hit.duration_ms, 1_500);
    assert!(database
        .get_valid_metadata_cache("C:/Music/Song.mp3", 124, 456)
        .unwrap()
        .is_none());
    assert!(database
        .get_valid_metadata_cache("C:/Music/Song.mp3", 123, 457)
        .unwrap()
        .is_none());
}

#[test]
fn recents_are_ordered_deduplicated_and_trimmed() {
    let mut database = Database::open_in_memory().unwrap();
    for index in 0..12 {
        database
            .record_recent(&format!("C:/Music/p{index}.m3u"), 1_000 + index, 10)
            .unwrap();
    }
    // Reabrir la primera la mueve al frente sin duplicar.
    database.record_recent("C:/Music/p0.m3u", 9_999, 10).unwrap();

    let recents = database.list_recent_playlists(10).unwrap();
    assert_eq!(recents.len(), 10);
    assert_eq!(recents[0].m3u_path, "C:/Music/p0.m3u");
    assert!(recents.iter().all(|recent| recent.last_opened_at > 0));
    let unique: std::collections::BTreeSet<_> =
        recents.iter().map(|recent| recent.m3u_path.clone()).collect();
    assert_eq!(unique.len(), recents.len());
}

#[test]
fn sync_runs_lifecycle() {
    let database = Database::open_in_memory().unwrap();
    let run_id = database.start_sync_run(true, 100).unwrap();
    let run = database.get_sync_run(run_id).unwrap().unwrap();
    assert!(run.dry_run);
    assert_eq!(run.status, SyncRunStatus::Running);
    assert_eq!(run.finished_at, None);

    assert!(database
        .finish_sync_run(
            run_id,
            SyncRunStatus::PartialError,
            200,
            Some(r#"{"missing":1}"#),
        )
        .unwrap());
    let run = database.get_sync_run(run_id).unwrap().unwrap();
    assert_eq!(run.status, SyncRunStatus::PartialError);
    assert_eq!(run.finished_at, Some(200));
    assert_eq!(run.summary_json.as_deref(), Some(r#"{"missing":1}"#));
}

/// Copia los archivos de referencia con los nombres que espera el importador.
fn copy_reference_files_to_temp() -> tempfile::TempDir {
    let directory = tempfile::tempdir().unwrap();
    for (src_name, dst_name) in [
        ("config.reference.json", "config.json"),
        ("metadata_cache.reference.json", "metadata_cache.json"),
        ("recientes.reference.json", "recientes.json"),
    ] {
        let src = fixtures_dir().join(src_name);
        let dst = directory.path().join(dst_name);
        std::fs::copy(&src, &dst).unwrap_or_else(|_| panic!("no se pudo copiar {src_name}"));
    }
    directory
}

#[test]
fn importer_reads_reference_fixtures() {
    let temp_dir = copy_reference_files_to_temp();
    let mut database = Database::open_in_memory().unwrap();
    let report = import_legacy_state(temp_dir.path(), &mut database, 1_700_000_000).unwrap();

    assert_eq!(report.playlists_imported, 4);
    assert_eq!(report.linked_folders, 2);
    assert_eq!(report.recent_imported, 5);
    assert_eq!(report.metadata_imported, 7);
    assert!(!report.cookies_present);
    assert!(report.warnings.iter().all(|warning| !warning.contains("ignorado")), "{:?}", report.warnings);

    let playlists = database.list_playlists().unwrap();
    assert_eq!(playlists.len(), 4);
    let roadtrip = database
        .find_playlist_by_source_key(&normalize_path_key(
            r"C:\Users\Example\Music\Playlists\roadtrip.m3u",
        ))
        .unwrap()
        .expect("roadtrip importada");
    assert_eq!(roadtrip.title, "roadtrip");
    assert_eq!(roadtrip.m3u_path, "C:/Users/Example/Music/Playlists/roadtrip.m3u");
    assert_eq!(
        roadtrip.linked_folder.as_deref(),
        Some(r"C:\Users\Example\Music\Roadtrip")
    );

    let empty = database
        .find_playlist_by_source_key(&normalize_path_key(
            r"C:\Users\Example\Music\Playlists\empty.m3u",
        ))
        .unwrap()
        .expect("empty importada");
    assert_eq!(empty.linked_folder, None);

    let mix = database
        .get_valid_metadata_cache(
            r"C:\Users\Example\Music\Library\Long Set\Continuous Mix.mp3",
            123_456_789,
            1_736_208_000_000_000_000,
        )
        .unwrap()
        .expect("entrada de caché");
    assert_eq!(mix.title, "Continuous Mix");
    assert_eq!(mix.duration_ms, 3_661_700);

    let recents = database.list_recent_playlists(10).unwrap();
    assert_eq!(recents[0].m3u_path, "C:/Users/Example/Music/Playlists/favorites.m3u8");
    assert_eq!(recents.len(), 5);
    assert_eq!(recents[0].last_opened_at, 1_700_000_000);
}

#[test]
fn importer_is_idempotent() {
    let temp_dir = copy_reference_files_to_temp();
    let mut database = Database::open_in_memory().unwrap();
    import_legacy_state(temp_dir.path(), &mut database, 1_700_000_000).unwrap();
    import_legacy_state(temp_dir.path(), &mut database, 1_700_000_100).unwrap();

    assert_eq!(database.list_playlists().unwrap().len(), 4);
    assert_eq!(database.count_metadata_cache().unwrap(), 7);
    assert_eq!(database.list_recent_playlists(10).unwrap().len(), 5);
}

#[test]
fn importer_accepts_forward_slashes_and_reports_bad_json() {
    let directory = tempfile::tempdir().unwrap();
    std::fs::write(
        directory.path().join("metadata_cache.json"),
        r#"{
            "C:/Music/Forward/Song.mp3": {
                "mtime": 10.0,
                "size": 5,
                "datos": {"titulo": "Forward", "artista": "A", "album": "B", "duracion_seg": 2.5}
            }
        }"#,
    )
    .unwrap();
    std::fs::write(directory.path().join("config.json"), "{no es json").unwrap();
    std::fs::write(directory.path().join("recientes.json"), "[no es json").unwrap();

    let mut database = Database::open_in_memory().unwrap();
    let report = import_legacy_state(directory.path(), &mut database, 50).unwrap();
    assert_eq!(report.playlists_imported, 0);
    assert_eq!(report.metadata_imported, 1);
    assert_eq!(report.recent_imported, 0);
    assert_eq!(report.warnings.len(), 2);

    let entry = database
        .get_valid_metadata_cache(r"C:\Music\Forward\Song.mp3", 5, 10_000_000_000)
        .unwrap()
        .expect("hit con separadores mezclados");
    assert_eq!(entry.duration_ms, 2_500);
    assert_eq!(entry.title, "Forward");
}

#[test]
fn importer_ignores_missing_files_without_failing() {
    let directory = tempfile::tempdir().unwrap();
    let mut database = Database::open_in_memory().unwrap();
    let report = import_legacy_state(directory.path(), &mut database, 1).unwrap();
    assert_eq!(report.playlists_imported, 0);
    assert!(report.warnings.iter().any(|warning| warning.contains("config.json")));
    assert!(report.warnings.iter().any(|warning| warning.contains("metadata_cache.json")));
}

#[test]
fn migration_v4_adds_columns_and_is_idempotent_on_legacy_database() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("legacy.db");
    {
        let conn = rusqlite::Connection::open(&path).unwrap();
        conn.execute_batch(soniq_storage::INIT_SQL).unwrap();
        conn.execute(
            "INSERT INTO playlists (source_key, title, m3u_path, linked_folder, updated_at) \
             VALUES ('k', 'Lista', 'a.m3u', NULL, 1)",
            [],
        )
        .unwrap();
        conn.pragma_update(None, "user_version", 3).unwrap();
    }

    let database = Database::open(&path).unwrap();
    assert_eq!(database.schema_version().unwrap(), SCHEMA_VERSION);
    for (table, column) in [
        ("playlists", "youtube_url"),
        ("playlist_tracks", "in_m3u"),
        ("playlist_tracks", "m3u_position"),
        ("playlist_tracks", "review_state"),
        ("playlist_tracks", "approved_at"),
        ("tracks", "cover_width"),
        ("tracks", "cover_height"),
        ("tracks", "lyrics_provider"),
        ("tracks", "metadata_provider"),
    ] {
        assert!(
            database.has_column(table, column).unwrap(),
            "falta {table}.{column}"
        );
    }

    // La playlist previa sobrevive con los valores por defecto.
    let playlists = database.list_playlists().unwrap();
    assert_eq!(playlists.len(), 1);
    assert_eq!(playlists[0].title, "Lista");
    assert_eq!(playlists[0].youtube_url, None);

    // Reaplicar la migración no falla ni pierde datos.
    database.migrate().unwrap();
    assert_eq!(database.list_playlists().unwrap().len(), 1);
    assert_eq!(database.schema_version().unwrap(), SCHEMA_VERSION);
}

#[test]
fn playlist_configuration_review_state_and_m3u_membership_roundtrip() {
    let database = Database::open_in_memory().unwrap();
    let playlist_id = database
        .upsert_playlist(
            &normalize_path_key(r"C:\Music\lista.m3u"),
            "Lista",
            "C:/Music/lista.m3u",
            Some("C:/Music/Carpeta"),
            1_000,
        )
        .unwrap();
    let configured = database
        .update_playlist_configuration(
            playlist_id,
            "Lista editada",
            Some("https://www.youtube.com/playlist?list=PL123"),
            Some("D:/Otra"),
            "D:/Otra/lista.m3u",
            2_000,
        )
        .unwrap();
    assert!(configured);
    let playlist = database.get_playlist(playlist_id).unwrap().unwrap();
    assert_eq!(playlist.title, "Lista editada");
    assert_eq!(
        playlist.youtube_url.as_deref(),
        Some("https://www.youtube.com/playlist?list=PL123")
    );
    assert_eq!(playlist.linked_folder.as_deref(), Some("D:/Otra"));
    assert_eq!(playlist.m3u_path, "D:/Otra/lista.m3u");

    // Limpiar URL y carpeta con None.
    assert!(database
        .update_playlist_configuration(playlist_id, "Solo local", None, None, "D:/Otra/lista.m3u", 3_000)
        .unwrap());
    let playlist = database.get_playlist(playlist_id).unwrap().unwrap();
    assert_eq!(playlist.youtube_url, None);
    assert_eq!(playlist.linked_folder, None);

    database
        .upsert_track(&TrackRecord::pending("vid1", "Tema"))
        .unwrap();
    database
        .upsert_playlist_track(playlist_id, "vid1", Some(0), true)
        .unwrap();

    let member = database
        .get_playlist_member(playlist_id, "vid1")
        .unwrap()
        .expect("membresía");
    assert!(!member.in_m3u);
    assert_eq!(member.m3u_position, None);
    assert_eq!(member.review_state, ReviewState::Auto);
    assert_eq!(member.approved_at, None);

    assert!(database
        .set_playlist_member_m3u(playlist_id, "vid1", true, Some(3))
        .unwrap());
    assert!(database
        .set_playlist_member_review_state(playlist_id, "vid1", ReviewState::PendingReview, None)
        .unwrap());
    let member = database
        .get_playlist_member(playlist_id, "vid1")
        .unwrap()
        .unwrap();
    assert!(member.in_m3u);
    assert_eq!(member.m3u_position, Some(3));
    assert_eq!(member.review_state, ReviewState::PendingReview);

    // Aprobar marca la pista pero NO crea snapshot ni bloquea orden.
    assert!(database
        .approve_playlist_member(playlist_id, "vid1", 4_000)
        .unwrap());
    let member = database
        .get_playlist_member(playlist_id, "vid1")
        .unwrap()
        .unwrap();
    assert_eq!(member.review_state, ReviewState::Approved);
    assert_eq!(member.approved_at, Some(4_000));
    assert!(database.latest_snapshot(playlist_id).unwrap().is_none());
    assert_eq!(
        database.get_playlist(playlist_id).unwrap().unwrap().approved_snapshot,
        None
    );

    // Guardar artefactos: None conserva lo previo.
    assert!(database
        .save_track_artifacts("vid1", Some(1200), Some(1200), Some("betterlyrics"), Some("apple"))
        .unwrap());
    assert!(database
        .save_track_artifacts("vid1", None, None, None, Some("deezer"))
        .unwrap());
    let track = database.get_track("vid1").unwrap().unwrap();
    assert_eq!(track.cover_width, Some(1200));
    assert_eq!(track.cover_height, Some(1200));
    assert_eq!(track.lyrics_provider.as_deref(), Some("betterlyrics"));
    assert_eq!(track.metadata_provider.as_deref(), Some("deezer"));
    assert!(!database
        .save_track_artifacts("no_existe", Some(1), Some(1), None, None)
        .unwrap());
}

#[test]
fn save_playlist_configuration_updates_source_key_and_youtube_setting_transactionally() {
    let mut database = Database::open_in_memory().unwrap();
    let playlist_id = database
        .upsert_playlist(
            &normalize_path_key("C:/Music/uno.m3u"),
            "Uno",
            "C:/Music/uno.m3u",
            Some("C:/Music/Uno"),
            1_000,
        )
        .unwrap();
    let other_id = database
        .upsert_playlist(
            &normalize_path_key("C:/Music/dos.m3u"),
            "Dos",
            "C:/Music/dos.m3u",
            None,
            1_000,
        )
        .unwrap();

    assert!(database
        .save_playlist_configuration(
            playlist_id,
            "Uno editada",
            Some("https://www.youtube.com/playlist?list=PL123"),
            Some("D:/Otra"),
            "D:/Otra/uno.m3u",
            2_000,
        )
        .unwrap());
    let saved = database.get_playlist(playlist_id).unwrap().unwrap();
    assert_eq!(saved.title, "Uno editada");
    assert_eq!(saved.source_key, normalize_path_key("D:/Otra/uno.m3u"));
    assert_eq!(saved.m3u_path, "D:/Otra/uno.m3u");
    assert_eq!(saved.linked_folder.as_deref(), Some("D:/Otra"));
    assert_eq!(
        saved.youtube_url.as_deref(),
        Some("https://www.youtube.com/playlist?list=PL123")
    );
    let setting_key = format!("app.playlist.{playlist_id}.youtube_url");
    assert_eq!(
        soniq_storage::get_setting(&database, &setting_key)
            .unwrap()
            .as_deref(),
        Some("https://www.youtube.com/playlist?list=PL123")
    );
    assert!(database
        .find_playlist_by_source_key(&normalize_path_key("D:/Otra/uno.m3u"))
        .unwrap()
        .is_some());

    // Un .m3u ya asociado a otra playlist se rechaza sin cambios parciales.
    let error = database
        .save_playlist_configuration(
            playlist_id,
            "Uno editada",
            None,
            None,
            "C:/Music/dos.m3u",
            3_000,
        )
        .unwrap_err();
    assert!(error.to_string().contains("Dos"), "{error}");
    let unchanged = database.get_playlist(playlist_id).unwrap().unwrap();
    assert_eq!(unchanged.m3u_path, "D:/Otra/uno.m3u");
    assert_eq!(
        unchanged.youtube_url.as_deref(),
        Some("https://www.youtube.com/playlist?list=PL123")
    );
    assert_eq!(
        soniq_storage::get_setting(&database, &setting_key)
            .unwrap()
            .as_deref(),
        Some("https://www.youtube.com/playlist?list=PL123")
    );
    assert_eq!(
        database
            .get_playlist(other_id)
            .unwrap()
            .unwrap()
            .m3u_path,
        "C:/Music/dos.m3u"
    );

    // Limpiar URL elimina también la clave espejo de app_settings.
    assert!(database
        .save_playlist_configuration(
            playlist_id,
            "Solo local",
            None,
            None,
            "D:/Otra/uno.m3u",
            4_000,
        )
        .unwrap());
    assert_eq!(
        soniq_storage::get_setting(&database, &setting_key).unwrap(),
        None
    );
    let cleared = database.get_playlist(playlist_id).unwrap().unwrap();
    assert_eq!(cleared.youtube_url, None);
    assert_eq!(cleared.linked_folder, None);
}

#[test]
fn delete_playlist_cascades_soniq_data_and_keeps_tracks() {
    let mut database = Database::open_in_memory().unwrap();
    let playlist_id = database
        .upsert_playlist(
            &normalize_path_key(r"C:\Music\borrar.m3u"),
            "Borrar",
            "C:/Music/borrar.m3u",
            Some("C:/Music/Borrar"),
            1_000,
        )
        .unwrap();
    let other_id = database
        .upsert_playlist(
            &normalize_path_key(r"C:\Music\conservar.m3u"),
            "Conservar",
            "C:/Music/conservar.m3u",
            None,
            1_000,
        )
        .unwrap();
    database
        .upsert_track(&TrackRecord::pending("vid1", "Tema"))
        .unwrap();
    database
        .upsert_playlist_track(playlist_id, "vid1", Some(0), true)
        .unwrap();
    database
        .upsert_playlist_track(other_id, "vid1", Some(0), true)
        .unwrap();
    let entry = SnapshotEntry {
        position: 0,
        video_id: Some("vid1".to_string()),
        entry_path: "tema.m4a".to_string(),
        extinf_ms: 1_000,
        extinf_title: "Tema".to_string(),
        is_locked: true,
    };
    database
        .create_snapshot(playlist_id, 2_000, None, &[entry])
        .unwrap();
    soniq_storage::set_setting(
        &mut database,
        &format!("app.playlist.{playlist_id}.youtube_url"),
        "https://www.youtube.com/playlist?list=PL123",
    )
    .unwrap();

    assert!(database.delete_playlist(playlist_id).unwrap());
    assert!(!database.delete_playlist(playlist_id).unwrap());

    assert!(database.get_playlist(playlist_id).unwrap().is_none());
    assert!(database
        .latest_snapshot(playlist_id)
        .unwrap()
        .is_none());
    let snapshot_entries: i64 = database
        .connection()
        .query_row("SELECT COUNT(*) FROM playlist_snapshot_entries", [], |row| {
            row.get(0)
        })
        .unwrap();
    assert_eq!(snapshot_entries, 0);
    assert!(database
        .list_playlist_tracks(playlist_id)
        .unwrap()
        .is_empty());
    assert!(soniq_storage::get_setting(
        &database,
        &format!("app.playlist.{playlist_id}.youtube_url")
    )
    .unwrap()
    .is_none());

    // La otra playlist y la fila de `tracks` permanecen intactas.
    assert!(database.get_playlist(other_id).unwrap().is_some());
    assert_eq!(database.list_playlist_tracks(other_id).unwrap().len(), 1);
    assert!(database.get_track("vid1").unwrap().is_some());
}

#[test]
fn review_threshold_comes_from_configuration() {
    let mut database = Database::open_in_memory().unwrap();
    // La configuración por defecto es la heredada (80), pero es un dato de
    // configuración, no una constante de la lógica de revisión.
    assert_eq!(
        database.review_threshold_pct().unwrap(),
        soniq_storage::DEFAULT_MATCH_THRESHOLD as f64
    );

    let mut settings = soniq_storage::load_metadata_settings(&database).unwrap();
    settings.auto_write_threshold = 65;
    soniq_storage::save_metadata_settings(&mut database, &settings).unwrap();
    assert_eq!(database.review_threshold_pct().unwrap(), 65.0);
}

#[test]
fn writable_database_uses_wal_and_persists() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("soniq.db");
    {
        let mut database = Database::open(&path).unwrap();
        database
            .replace_recent_playlists(&[RecentPlaylist {
                m3u_path: "C:/Music/a.m3u".to_string(),
                last_opened_at: 1,
            }])
            .unwrap();
    }
    let database = Database::open(&path).unwrap();
    assert_eq!(database.list_recent_playlists(10).unwrap().len(), 1);
    let journal_mode: String = database
        .connection()
        .query_row("PRAGMA journal_mode", [], |row| row.get(0))
        .unwrap();
    assert_eq!(journal_mode.to_ascii_lowercase(), "wal");
}
