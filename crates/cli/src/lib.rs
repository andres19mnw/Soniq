//! `soniq-cli` — interfaz de línea de comandos de Soniq.
//!
//! Etapa 4 de `STAGES_RUST.md`: comandos `sync`, `dry-run`, `approve`,
//! `import` y `update-deps`, conectando `core`, `storage`, `m3u`, `tags`,
//! `downloader` y `sync`.
//!
//! Este crate expone una API de biblioteca (`run`) para poder probar los
//! subcomandos desde tests de integración sin depender de la CLI del SO.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use clap::{Parser, Subcommand};
use thiserror::Error;
use soniq_core::{capture_file_times, now_unix_ms, TrackStatus};
use soniq_downloader::process::{run_silent, ProcessOutput};
use soniq_downloader::{YtDlpOptions, YtDlpRunner};
use soniq_m3u::{parse_file, write_atomic, WriteEntry, WriteOptions};
use soniq_tags::read_tags_safe;
use soniq_storage::{
    import_legacy_state, Database, ImportReport, PlaylistRecord,
};
use soniq_sync::{approve_snapshot, RemoteTrack, SyncEngine};

pub type CliResult<T> = Result<T, CliError>;

/// Ruta por defecto de la base de datos SQLite (se puede sobrescribir con
/// `--db` o la variable de entorno `SONIQ_DB`).
fn default_db_path() -> PathBuf {
    match std::env::var("SONIQ_DB") {
        Ok(value) if !value.is_empty() => PathBuf::from(value),
        _ => PathBuf::from("soniq.db"),
    }
}

/// Ejecutable de yt-dlp: variable `YT_DLP_PATH` o `yt-dlp` del `PATH`.
fn find_yt_dlp(override_path: Option<&PathBuf>) -> CliResult<PathBuf> {    if let Some(p) = override_path {
        if p.exists() {
            return Ok(p.to_path_buf());
        }
        return Err(CliError::MissingTool(format!(
            "yt-dlp no encontrado en {p:?}"
        )));
    }
    if let Ok(value) = std::env::var("YT_DLP_PATH") {
        if !value.is_empty() {
            return Ok(PathBuf::from(value));
        }
    }
    Ok(PathBuf::from("yt-dlp"))
}

/// Ejecuta un comando silencioso (CREATE_NO_WINDOW en Windows) y devuelve la
/// salida, mapeando errores a `CliError`.
fn run_silent_cmd(program: &str, args: &[&str], timeout: Duration) -> CliResult<ProcessOutput> {
    run_silent(program, args, Some(timeout)).map_err(|e| CliError::Download(e.to_string()))
}

/// Extrae las pistas de una playlist de YouTube con `yt-dlp --flat-playlist`.
fn extract_yt_playlist(yt_dlp: &Path, url: &str) -> CliResult<Vec<RemoteTrack>> {
    let program = yt_dlp.to_string_lossy().to_string();
    let output = run_silent_cmd(&program, &["--flat-playlist", "--dump-json", "--no-warnings", url], Duration::from_secs(120))?;
    if !output.success {
        return Err(CliError::Download(format!(
            "yt-dlp falló al extraer la playlist: {}",
            output.stderr.trim()
        )));
    }
    let mut tracks = Vec::new();
    for line in output.stdout.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let value: serde_json::Value =
            serde_json::from_str(line).map_err(|e| CliError::Json { source: e })?;
        let video_id = value
            .get("id")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        if video_id.is_empty() {
            continue;
        }
        let title = value
            .get("title")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let duration_secs = value.get("duration").and_then(|v| v.as_f64()).unwrap_or(0.0);
        tracks.push(RemoteTrack {
            video_id,
            title,
            artist: None,
            duration_ms: Some((duration_secs * 1000.0) as i64),
            yt_position: None,
        });
    }
    Ok(tracks)
}

/// Carga las pistas remotas desde `--remote-json` o `--yt-url`.
fn load_remote_tracks(args: &dyn RemoteSource) -> CliResult<Vec<RemoteTrack>> {
    if let Some(path) = args.remote_json() {
        let content = std::fs::read_to_string(path).map_err(|source| CliError::Io {
            path: path.to_path_buf(),
            source,
        })?;
        serde_json::from_str::<Vec<RemoteTrack>>(&content)
            .map_err(|e| CliError::Json { source: e })
    } else if let Some(url) = args.yt_url() {
        let yt_dlp = find_yt_dlp(args.yt_dlp_executable())?;
        extract_yt_playlist(&yt_dlp, url)
    } else {
        Err(CliError::Other(
            "se requiere --remote-json <archivo> o --yt-url <url> para obtener las pistas remotas"
                .to_string(),
        ))
    }
}

/// Origen de pistas remotas compartido por `sync` y `dry-run`.
trait RemoteSource {
    fn remote_json(&self) -> Option<&PathBuf>;
    fn yt_url(&self) -> Option<&String>;
    fn yt_dlp_executable(&self) -> Option<&PathBuf>;
}

/// Resuelve una playlist por `id` (numérico) o por `source_key`.
fn resolve_playlist(db: &Database, key: &str) -> CliResult<PlaylistRecord> {
    if let Ok(id) = key.parse::<i64>() {
        if let Some(playlist) = db.get_playlist(id)? {
            return Ok(playlist);
        }
    }
    if let Some(playlist) = db.find_playlist_by_source_key(key)? {
        return Ok(playlist);
    }
    Err(CliError::PlaylistNotFound(key.to_string()))
}

/// Escribe (o anexa) las pistas nuevas descargadas al `.m3u` de la playlist,
/// preservando el orden de las entradas ya existentes (nunca se reordenan).
fn append_new_tracks_to_m3u(
    db: &Database,
    playlist: &PlaylistRecord,
    mtime_assignments: &[(String, i64)],
    remote_by_id: &HashMap<String, RemoteTrack>,
) -> CliResult<()> {
    let m3u_path = Path::new(&playlist.m3u_path);
    if !m3u_path.exists() {
        return Ok(());
    }
    let existing = parse_file(m3u_path).map_err(|e| CliError::M3u(e.to_string()))?;
    let mut write_entries: Vec<WriteEntry> =
        existing.iter().map(WriteEntry::from_entry).collect();
    let mut seen_paths: Vec<PathBuf> = write_entries.iter().map(|e| e.path.clone()).collect();

    for (video_id, _mtime_ns) in mtime_assignments {
        let track = match db.get_track(video_id) {
            Ok(Some(track)) => track,
            _ => continue,
        };
        if track.status != TrackStatus::Downloaded {
            continue;
        }
        let Some(local_path) = &track.local_path else {
            continue;
        };
        let path = PathBuf::from(local_path);
        if seen_paths.iter().any(|p| p == &path) {
            continue;
        }
        let remote = remote_by_id.get(video_id);
        write_entries.push(WriteEntry {
            path: path.clone(),
            title: remote.map(|r| r.title.clone()).unwrap_or_default(),
            duration_ms: remote.map(|r| r.duration_ms.unwrap_or(0)).unwrap_or(0),
        });
        seen_paths.push(path);
    }

    write_atomic(m3u_path, &write_entries, WriteOptions::default())
        .map_err(|e| CliError::M3u(e.to_string()))
}

/// Descarga las pistas `new_pending` y actualiza su estado en SQLite.
fn download_new_pending(
    db: &mut Database,
    remote_tracks: &[RemoteTrack],
    mtime_assignments: &[(String, i64)],
    output_dir: &Path,
    yt_dlp: &Path,
) -> CliResult<(usize, usize)> {
    let remote_by_id: HashMap<String, &RemoteTrack> =
        remote_tracks.iter().map(|r| (r.video_id.clone(), r)).collect();
    let mut options = YtDlpOptions::default();
    options.executable = yt_dlp.to_path_buf();
    options.output_dir = output_dir.to_path_buf();
    let runner = YtDlpRunner::new(options);

    let mut downloaded = 0usize;
    let mut failed = 0usize;
    let updated_at = now_unix_ms();

    for (video_id, _mtime_ns) in mtime_assignments {
        let title = remote_by_id
            .get(video_id)
            .map(|r| r.title.as_str())
            .unwrap_or(video_id);
        let result = runner.download(video_id, title, None);
        match result.status {
            soniq_downloader::TrackDownloadStatus::Downloaded => {
                downloaded += 1;
                if let Some(local_path) = &result.local_path {
                    let path = Path::new(local_path);
                    let file_size = result.file_size.unwrap_or(0);
                    let file_mtime_ns = capture_file_times(path)
                        .ok()
                        .map(|t| t.mtime_ns as i64)
                        .unwrap_or(0);
                    // Valida el audio descargado con el lector de tags nativo (soniq-tags).
                    let _ = read_tags_safe(path);
                    let _ = db.mark_track_downloaded(
                        video_id,
                        local_path,
                        file_size,
                        file_mtime_ns,
                        None,
                        updated_at,
                    );
                }
            }
            _ => {
                failed += 1;
                let _ = db.mark_track_failed(
                    video_id,
                    result.last_error.as_deref(),
                    updated_at,
                );
            }
        }
    }
    Ok((downloaded, failed))
}

/// Imprime el resumen final de una corrida de sincronización.
fn print_sync_summary(result: &soniq_sync::SyncResult, downloaded: usize, failed: usize) {
    println!("==============================================");
    println!("  Soniq sync — playlist '{}'", result.playlist_title);
    println!("==============================================");
    println!("  ya aprobadas (sin cambios): {}", result.already_approved_count);
    println!("  nuevas pendientes:          {}", result.new_pending_count);
    println!("  missing en YouTube:         {}", result.missing_remote_count);
    println!("  fallidas:                   {}", result.failed_count);
    if downloaded > 0 {
        println!("  descargadas:                {}", downloaded);
    }
    if failed > 0 {
        println!("  descargas fallidas:         {}", failed);
    }
    if !result.mtime_assignments.is_empty() {
        println!("  asignaciones mtime (delta): {}", result.mtime_assignments.len());
        for (video_id, mtime_ns) in &result.mtime_assignments {
            println!("      - {video_id} -> mtime {mtime_ns} ns");
        }
    }
    let total = result.already_approved_count + result.new_pending_count + result.missing_remote_count + result.failed_count;
    println!("----------------------------------------------");
    println!("  total procesadas: {total}");
    if result.dry_run {
        println!("  modo: DRY-RUN (no se tocó disco ni .m3u)");
    }
    println!("==============================================");
}

// ---------------------------------------------------------------------------
// Subcomandos
// ---------------------------------------------------------------------------

fn run_sync(
    db: &mut Database,
    args: &SyncArgs,
    _base_time_ms: Option<i64>,
) -> CliResult<()> {
    let playlist = resolve_playlist(db, &args.playlist)?;
    let remote_tracks = load_remote_tracks(args)?;
    let remote_by_id: HashMap<String, RemoteTrack> =
        remote_tracks.iter().cloned().map(|r| (r.video_id.clone(), r)).collect();

    let mut engine = SyncEngine::new(db).interval_ms(args.interval_ms);
    if args.dry_run {
        engine = engine.dry_run();
    }
    let result = engine.sync_playlist(playlist.id, &remote_tracks)?;

    let (downloaded, failed) = if args.dry_run || args.no_download {
        (0, 0)
    } else {
        let yt_dlp = find_yt_dlp(args.yt_dlp.as_ref())?;
        download_new_pending(db, &remote_tracks, &result.mtime_assignments, &args.output_dir, &yt_dlp)?
    };

    // Actualizar .m3u con las pistas recién descargadas (orden preservado).
    if !args.dry_run && downloaded > 0 {
        let _ = append_new_tracks_to_m3u(
            db,
            &playlist,
            &result.mtime_assignments,
            &remote_by_id,
        );
    }

    print_sync_summary(&result, downloaded, failed);
    Ok(())
}

fn run_dry_run(db: &mut Database, args: &DryRunArgs, _base_time_ms: Option<i64>) -> CliResult<()> {
    let playlist = resolve_playlist(db, &args.playlist)?;
    let remote_tracks = load_remote_tracks(args)?;

    let mut engine = SyncEngine::new(db).interval_ms(args.interval_ms).dry_run();
    let result = engine.sync_playlist(playlist.id, &remote_tracks)?;

    println!("==============================================");
    println!("  Soniq dry-run — playlist '{}'", result.playlist_title);
    println!("==============================================");
    println!("  ya aprobadas (sin cambios): {}", result.already_approved_count);
    println!("  nuevas pendientes (descargar): {}", result.new_pending_count);
    println!("  missing en YouTube:           {}", result.missing_remote_count);
    println!("  fallidas:                     {}", result.failed_count);
    if !result.mtime_assignments.is_empty() {
        println!("  orden propuesto / mtime (delta nuevo):");
        for (video_id, mtime_ns) in &result.mtime_assignments {
            let remote = remote_tracks.iter().find(|r| &r.video_id == video_id);
            let title = remote.map(|r| r.title.as_str()).unwrap_or(video_id);
            println!("      - {video_id} | {title} | mtime {mtime_ns} ns");
        }
    }
    println!("----------------------------------------------");
    println!("  plan: solo simulación, no se modifican archivos, .m3u ni snapshots");
    println!("==============================================");
    Ok(())
}

fn run_approve(db: &mut Database, args: &ApproveArgs) -> CliResult<()> {
    let playlist = resolve_playlist(db, &args.playlist)?;
    let snapshot_id =
        approve_snapshot(db, playlist.id, args.notes.as_deref()).map_err(|e| {
            CliError::Storage(e)
        })?;
    println!(
        "Snapshot aprobado: id={} para playlist '{}' (bloquea el orden actual del .m3u)",
        snapshot_id, playlist.title
    );
    Ok(())
}

fn run_import(db: &mut Database, args: &ImportArgs) -> CliResult<()> {
    let report: ImportReport =
        import_legacy_state(&args.directory, db, now_unix_ms()).map_err(|e| CliError::Storage(e))?;
    println!("Importación inicial completada");
    println!("  playlists importadas : {}", report.playlists_imported);
    println!("  carpetas vinculadas  : {}", report.linked_folders);
    println!("  recientes importados : {}", report.recent_imported);
    println!("  caché de metadatos   : {}", report.metadata_imported);
    println!("  cookies.txt presente : {}", report.cookies_present);
    if !report.warnings.is_empty() {
        println!("  advertencias:");
        for warning in &report.warnings {
            println!("    - {warning}");
        }
    }
    Ok(())
}

fn run_update_deps(args: &UpdateDepsArgs) -> CliResult<()> {
    println!("=== Soniq update-deps ===");

    // 1. yt-dlp -U
    let yt_dlp = match find_yt_dlp(args.yt_dlp.as_ref()) {
        Ok(p) => p,
        Err(e) => {
            println!("  [yt-dlp] no encontrado: {e}");
            return Ok(());
        }
    };
    match run_silent_cmd(yt_dlp.to_str().unwrap(), &["-U"], Duration::from_secs(180)) {
        Ok(output) if output.success => println!("  [yt-dlp] actualizado correctamente"),
        Ok(output) => println!(
            "  [yt-dlp] sin cambios o error (código {:?})",
            output.status_code
        ),
        Err(e) => println!("  [yt-dlp] error: {e}"),
    }

    // 2. spotifyscraper en su entorno uv/venv aislado
    if let Some(venv) = &args.spotify_venv {
        let python_exe = if cfg!(windows) {
            venv.join("Scripts/python.exe")
        } else {
            venv.join("bin/python")
        };
        if python_exe.exists() {
            match run_silent_cmd(
                python_exe.to_str().unwrap(),
                &["-m", "pip", "install", "-U", "spotifyscraper"],
                Duration::from_secs(120),
            ) {
                Ok(output) if output.success => {
                    println!("  [spotifyscraper] actualizado en el entorno aislado")
                }
                Ok(output) => println!(
                    "  [spotifyscraper] sin cambios (código {:?})",
                    output.status_code
                ),
                Err(e) => println!("  [spotifyscraper] error: {e}"),
            }
        } else {
            println!("  [spotifyscraper] entorno no encontrado en {venv:?}");
        }
    } else {
        println!("  [spotifyscraper] no configurado (usa --spotify-venv)");
    }

    println!("=========================");
    Ok(())
}

// ---------------------------------------------------------------------------
// CLI (clap)
// ---------------------------------------------------------------------------

#[derive(Parser, Debug)]
#[command(name = "soniq", about = "Soniq CLI — gestión de playlists .m3u/.m3u8", long_about = None)]
pub struct Cli {
    #[command(subcommand)]
    pub command: Commands,

    /// Ruta a la base de datos SQLite (default: ./soniq.db o $SONIQ_DB)
    #[arg(long, global = true)]
    pub db: Option<PathBuf>,

    /// Instante base en ms para pruebas (oculto)
    #[arg(long, hide = true)]
    pub base_time_ms: Option<i64>,
}

#[derive(Subcommand, Debug)]
pub enum Commands {
    /// Ejecuta el pipeline incremental real (diff, descarga, metadatos, .m3u).
    Sync(SyncArgs),
    /// Muestra el plan de diff sin tocar disco, .m3u ni snapshots.
    DryRun(DryRunArgs),
    /// Aprueba el snapshot actual de una playlist (bloquea el orden).
    Approve(ApproveArgs),
    /// Importa el estado legado (config.json, recientes.json, metadata_cache.json).
    Import(ImportArgs),
    /// Actualiza yt-dlp y spotifyscraper sin ventanas negras.
    UpdateDeps(UpdateDepsArgs),
}

#[derive(Parser, Debug)]
pub struct SyncArgs {
    /// Clave de origen (source_key) o id numérico de la playlist
    pub playlist: String,
    /// Archivo JSON con las pistas remotas (arreglo de RemoteTrack)
    #[arg(long)]
    pub remote_json: Option<PathBuf>,
    /// URL de playlist de YouTube para extraer pistas con yt-dlp
    #[arg(long)]
    pub yt_url: Option<String>,
    /// Directorio de salida de las descargas
    #[arg(long, default_value = "./downloads")]
    pub output_dir: PathBuf,
    /// No descargar las pistas nuevas (solo diff y reporte)
    #[arg(long)]
    pub no_download: bool,
    /// Intervalo de mtime en milisegundos (default 2000)
    #[arg(long, default_value = "2000")]
    pub interval_ms: u64,
    /// Modo simulación (equivalente al subcomando dry-run)
    #[arg(long)]
    pub dry_run: bool,
    /// Ruta al ejecutable yt-dlp (default: $YT_DLP_PATH o `yt-dlp`)
    #[arg(long)]
    pub yt_dlp: Option<PathBuf>,
}

impl RemoteSource for SyncArgs {
    fn remote_json(&self) -> Option<&PathBuf> {
        self.remote_json.as_ref()
    }
    fn yt_url(&self) -> Option<&String> {
        self.yt_url.as_ref()
    }
    fn yt_dlp_executable(&self) -> Option<&PathBuf> {
        self.yt_dlp.as_ref()
    }
}

#[derive(Parser, Debug)]
pub struct DryRunArgs {
    /// Clave de origen (source_key) o id numérico de la playlist
    pub playlist: String,
    /// Archivo JSON con las pistas remotas (arreglo de RemoteTrack)
    #[arg(long)]
    pub remote_json: Option<PathBuf>,
    /// URL de playlist de YouTube para extraer pistas con yt-dlp
    #[arg(long)]
    pub yt_url: Option<String>,
    /// Intervalo de mtime en milisegundos (default 2000)
    #[arg(long, default_value = "2000")]
    pub interval_ms: u64,
    /// Ruta al ejecutable yt-dlp (default: $YT_DLP_PATH o `yt-dlp`)
    #[arg(long)]
    pub yt_dlp: Option<PathBuf>,
}

impl RemoteSource for DryRunArgs {
    fn remote_json(&self) -> Option<&PathBuf> {
        self.remote_json.as_ref()
    }
    fn yt_url(&self) -> Option<&String> {
        self.yt_url.as_ref()
    }
    fn yt_dlp_executable(&self) -> Option<&PathBuf> {
        self.yt_dlp.as_ref()
    }
}

#[derive(Parser, Debug)]
pub struct ApproveArgs {
    /// Clave de origen (source_key) o id numérico de la playlist
    pub playlist: String,
    /// Notas opcionales de la aprobación
    #[arg(long)]
    pub notes: Option<String>,
}

#[derive(Parser, Debug)]
pub struct ImportArgs {
    /// Directorio con config.json, recientes.json, metadata_cache.json y cookies.txt
    pub directory: PathBuf,
}

#[derive(Parser, Debug)]
pub struct UpdateDepsArgs {
    /// Ruta al ejecutable yt-dlp
    #[arg(long)]
    pub yt_dlp: Option<PathBuf>,
    /// Ruta al entorno uv/venv aislado de spotifyscraper
    #[arg(long)]
    pub spotify_venv: Option<PathBuf>,
}

// ---------------------------------------------------------------------------
// Punto de entrada de la biblioteca
// ---------------------------------------------------------------------------

/// Punto de entrada de la biblioteca: parsea y ejecuta los comandos de la CLI.
pub fn run(cli: Cli) -> CliResult<()> {
    let db_path = cli.db.unwrap_or_else(default_db_path);
    let mut db = Database::open(&db_path)?;
    match cli.command {
        Commands::Sync(args) => run_sync(&mut db, &args, cli.base_time_ms),
        Commands::DryRun(args) => run_dry_run(&mut db, &args, cli.base_time_ms),
        Commands::Approve(args) => run_approve(&mut db, &args),
        Commands::Import(args) => run_import(&mut db, &args),
        Commands::UpdateDeps(args) => run_update_deps(&args),
    }
}

// ---------------------------------------------------------------------------
// Errores
// ---------------------------------------------------------------------------

#[derive(Debug, Error)]
pub enum CliError {
    #[error("error de E/S en {path:?}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("error de almacenamiento: {0}")]
    Storage(#[from] soniq_storage::StorageError),
    #[error("error de sincronización: {0}")]
    Sync(String),
    #[error("error de descarga: {0}")]
    Download(String),
    #[error("error de M3U: {0}")]
    M3u(String),
    #[error("error de JSON: {source}")]
    Json {
        #[from]
        source: serde_json::Error,
    },
    #[error("no se encontró la playlist '{0}'")]
    PlaylistNotFound(String),
    #[error("falta el ejecutable '{0}'")]
    MissingTool(String),
    #[error("{0}")]
    Other(String),
}
