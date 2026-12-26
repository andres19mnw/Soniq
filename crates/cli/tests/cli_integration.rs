//! Tests de integración para los subcomandos de `soniq-cli`.
//!
//! Usan directorios temporales y la API de biblioteca (`soniq_cli::run`)
//! para probar `dry-run`, `approve` e `import` sin tocar el disco real ni
//! depender de `yt-dlp`.

use soniq_cli::{ApproveArgs, Cli, Commands, DryRunArgs, ImportArgs, SyncArgs};
use soniq_core::now_unix_ms;
use soniq_storage::Database;
use tempfile::TempDir;

fn build_cli(db_path: &std::path::Path, command: Commands) -> Cli {
    Cli {
        command,
        db: Some(db_path.to_path_buf()),
        base_time_ms: None,
    }
}

/// Crea una base de datos con una playlist y devuelve (db, playlist_id).
fn setup_db_with_playlist(db_path: &std::path::Path) -> (Database, i64) {
    let db = Database::open(db_path).unwrap();
    let id = db
        .upsert_playlist(
            "yt_playlist_test",
            "Test Playlist",
            "/tmp/test.m3u",
            None,
            now_unix_ms(),
        )
        .unwrap();
    (db, id)
}

fn write_remote_json(dir: &std::path::Path, tracks: &[serde_json::Value]) -> std::path::PathBuf {
    let path = dir.join("remote.json");
    let content = serde_json::to_string(tracks).unwrap();
    std::fs::write(&path, content).unwrap();
    path
}

#[test]
fn dry_run_no_mutation() {
    let dir = TempDir::new().unwrap();
    let db_path = dir.path().join("test.db");
    let (db, playlist_id) = setup_db_with_playlist(&db_path);

    let remote_path = write_remote_json(
        dir.path(),
        &[serde_json::json!({
            "video_id": "vid_new",
            "title": "New Song",
            "artist": "Artist",
            "duration_ms": 244_000,
            "yt_position": 0
        })],
    );

    let cli = build_cli(
        &db_path,
        Commands::DryRun(DryRunArgs {
            playlist: "yt_playlist_test".to_string(),
            remote_json: Some(remote_path),
            yt_url: None,
            interval_ms: 2_000,
            yt_dlp: None,
        }),
    );
    soniq_cli::run(cli).unwrap();

    // En dry-run no debe haberse insertado la pista ni creado snapshot.
    assert!(db.get_track("vid_new").unwrap().is_none());
    assert!(db.latest_snapshot(playlist_id).unwrap().is_none());
}

#[test]
fn sync_then_approve_marks_tracks() {
    let dir = TempDir::new().unwrap();
    let db_path = dir.path().join("test.db");
    let (mut db, playlist_id) = setup_db_with_playlist(&db_path);

    let remote_path = write_remote_json(
        dir.path(),
        &[serde_json::json!({
            "video_id": "vid_new",
            "title": "New Song",
            "artist": "Artist",
            "duration_ms": 244_000,
            "yt_position": 0
        })],
    );

    // Primera sync (sin snapshot): vid_new es new_pending.
    let cli = build_cli(
        &db_path,
        Commands::Sync(SyncArgs {
            playlist: "yt_playlist_test".to_string(),
            remote_json: Some(remote_path.clone()),
            yt_url: None,
            output_dir: dir.path().join("downloads"),
            no_download: true,
            interval_ms: 2_000,
            dry_run: false,
            yt_dlp: None,
        }),
    );
    soniq_cli::run(cli).unwrap();
    let track = db.get_track("vid_new").unwrap().unwrap();
    assert_eq!(track.status, soniq_core::TrackStatus::Pending);

    // Aprobar snapshot.
    let cli = build_cli(
        &db_path,
        Commands::Approve(ApproveArgs {
            playlist: "yt_playlist_test".to_string(),
            notes: Some("primera aprobación".to_string()),
        }),
    );
    // `approve_snapshot` lee el .m3u; como /tmp/test.m3u no existe, crea
    // snapshot vacío pero con versión.
    let result = soniq_cli::run(cli);
    assert!(result.is_ok(), "approve falló: {result:?}");
    let snapshot = db.latest_snapshot(playlist_id).unwrap().unwrap();
    assert!(snapshot.entries.is_empty()); // .m3u inexistente → sin entradas

    // Segunda sync tras approve: vid_new sigue new_pending (no está en snapshot).
    let cli = build_cli(
        &db_path,
        Commands::Sync(SyncArgs {
            playlist: "yt_playlist_test".to_string(),
            remote_json: Some(remote_path),
            yt_url: None,
            output_dir: dir.path().join("downloads"),
            no_download: true,
            interval_ms: 2_000,
            dry_run: false,
            yt_dlp: None,
        }),
    );
    soniq_cli::run(cli).unwrap();
    let track = db.get_track("vid_new").unwrap().unwrap();
    assert_eq!(track.status, soniq_core::TrackStatus::Pending);
}

#[test]
fn import_legacy_state() {
    let dir = TempDir::new().unwrap();

    // config.json
    let config = serde_json::json!({
        "carpetas_vinculadas": {
            "C:/Music/Playlists/roadtrip.m3u": "C:/Music/Library"
        },
        "playlists_registradas": ["C:/Music/Playlists/roadtrip.m3u"]
    });
    std::fs::write(dir.path().join("config.json"), serde_json::to_string(&config).unwrap()).unwrap();

    // recientes.json
    let recientes = serde_json::json!(["C:/Music/Playlists/roadtrip.m3u"]);
    std::fs::write(
        dir.path().join("recientes.json"),
        serde_json::to_string(&recientes).unwrap(),
    )
    .unwrap();

    // metadata_cache.json
    let cache = serde_json::json!({
        "C:/Music/Library/a.mp3": {
            "mtime": 1000.0,
            "size": 1234,
            "datos": { "titulo": "Song A", "artista": "Artist A", "album": "Album A", "duracion_seg": 244.0 }
        }
    });
    std::fs::write(
        dir.path().join("metadata_cache.json"),
        serde_json::to_string(&cache).unwrap(),
    )
    .unwrap();

    let db_path = dir.path().join("soniq.db");
    let db = Database::open(&db_path).unwrap();

    let cli = build_cli(
        &db_path,
        Commands::Import(ImportArgs {
            directory: dir.path().to_path_buf(),
        }),
    );
    soniq_cli::run(cli).unwrap();

    // Verificar que se importó la playlist y la caché.
    let playlist = db
        .find_playlist_by_source_key("c:/music/playlists/roadtrip.m3u")
        .unwrap()
        .unwrap();
    assert_eq!(playlist.title, "roadtrip");
    assert!(playlist.linked_folder.is_some());

    let cache_entry = db
        .get_metadata_cache("C:/Music/Library/a.mp3")
        .unwrap()
        .unwrap();
    assert_eq!(cache_entry.title, "Song A");
    assert_eq!(cache_entry.duration_ms, 244_000);

    let recents = db.list_recent_playlists(10).unwrap();
    assert_eq!(recents.len(), 1);
    assert_eq!(recents[0].m3u_path, "C:/Music/Playlists/roadtrip.m3u");
}
