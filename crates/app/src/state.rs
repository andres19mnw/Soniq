//! Estado de dominio de la app y tareas de fondo.
//!
//! Nada de este módulo depende de GPUI: las operaciones largas (`sync`,
//! `dry-run`, `approve`, importación y `update-deps`) corren en hilos de
//! sistema y se comunican con la UI mediante un canal `mpsc`.

use std::path::{Path, PathBuf};
use std::sync::mpsc::Sender;
use std::thread;
use std::time::Duration;

use serde::Deserialize;
use soniq_core::{now_unix_ms, TrackStatus};
use soniq_storage::{Database, PlaylistRecord, TrackRecord};
use soniq_sync::{RemoteTrack, SyncEngine};

/// Vistas de primer nivel de la sidebar. Solo existen estas cuatro.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum View {
    Playlists,
    Import,
    Logs,
    Settings,
}

impl View {
    pub fn label(self) -> &'static str {
        match self {
            View::Playlists => "Playlists",
            View::Import => "Importar",
            View::Logs => "Logs",
            View::Settings => "Ajustes",
        }
    }

    pub fn key(self) -> &'static str {
        match self {
            View::Playlists => "playlists",
            View::Import => "import",
            View::Logs => "logs",
            View::Settings => "settings",
        }
    }
}

/// Operación larga en curso. Solo se ejecuta una a la vez.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Operation {
    DryRun,
    Sync,
    Approve,
    Import,
    UpdateDeps,
}

impl Operation {
    pub fn status_text(self) -> &'static str {
        match self {
            Operation::DryRun => "Ejecutando dry-run...",
            Operation::Sync => "Sincronizando...",
            Operation::Approve => "Aprobando snapshot...",
            Operation::Import => "Importando...",
            Operation::UpdateDeps => "Actualizando dependencias...",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Operation::DryRun => "dry-run",
            Operation::Sync => "sync",
            Operation::Approve => "aprobar snapshot",
            Operation::Import => "importar",
            Operation::UpdateDeps => "update-deps",
        }
    }
}

/// Tono semántico de un texto, chip o icono.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tone {
    Neutral,
    Success,
    Warning,
    Error,
}

/// Severidad de una entrada de `Logs`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LogLevel {
    Info,
    Success,
    Warning,
    Error,
}

#[derive(Debug, Clone)]
pub struct LogEntry {
    pub time: String,
    pub level: LogLevel,
    pub message: String,
}

/// Playlist con los contadores reales que necesita la UI.
#[derive(Debug, Clone)]
pub struct PlaylistSummary {
    pub record: PlaylistRecord,
    pub snapshot_version: Option<i64>,
    pub track_count: usize,
    pub pending: usize,
    pub downloaded: usize,
    pub missing: usize,
    pub failed: usize,
}

impl PlaylistSummary {
    /// `true` si existe un snapshot aprobado para esta playlist.
    pub fn is_approved(&self) -> bool {
        self.record.approved_snapshot.is_some()
    }

    /// Etiqueta corta de estado de sincronización para la fila compacta.
    pub fn sync_badge(&self) -> (String, Tone) {
        if self.failed > 0 {
            (format!("{} fallidas", self.failed), Tone::Error)
        } else if self.missing > 0 {
            (format!("{} missing", self.missing), Tone::Warning)
        } else if self.pending > 0 {
            (format!("{} pendientes", self.pending), Tone::Warning)
        } else if self.is_approved() {
            ("Aprobada".to_string(), Tone::Success)
        } else {
            ("Sin aprobar".to_string(), Tone::Neutral)
        }
    }

    /// Estado de aprobación usado por el Inspector.
    pub fn approval_status(&self) -> (&'static str, Tone) {
        if self.is_approved() {
            ("approved", Tone::Success)
        } else {
            ("pending", Tone::Warning)
        }
    }
}

/// Mensajes que los hilos de fondo envían a la UI.
#[derive(Debug)]
pub enum BackgroundMessage {
    Log(LogLevel, String),
    Finished {
        operation: Operation,
        result: Result<String, String>,
    },
}

pub fn tone_for_track_status(status: TrackStatus) -> Tone {
    match status {
        TrackStatus::Pending => Tone::Warning,
        TrackStatus::Downloaded => Tone::Success,
        TrackStatus::Missing => Tone::Warning,
        TrackStatus::Failed => Tone::Error,
    }
}

pub fn label_for_track_status(status: TrackStatus) -> &'static str {
    match status {
        TrackStatus::Pending => "pending",
        TrackStatus::Downloaded => "downloaded",
        TrackStatus::Missing => "missing",
        TrackStatus::Failed => "failed",
    }
}

pub fn tone_for_log_level(level: LogLevel) -> Tone {
    match level {
        LogLevel::Info => Tone::Neutral,
        LogLevel::Success => Tone::Success,
        LogLevel::Warning => Tone::Warning,
        LogLevel::Error => Tone::Error,
    }
}

/// Hora UTC `HH:MM:SS` a partir de milisegundos Unix (sin dependencias extra).
pub fn format_clock_from_ms(now_ms: i64) -> String {
    let secs = now_ms.div_euclid(1000).rem_euclid(86_400);
    format!(
        "{:02}:{:02}:{:02}",
        secs / 3_600,
        (secs % 3_600) / 60,
        secs % 60
    )
}

pub fn now_clock() -> String {
    format_clock_from_ms(now_unix_ms())
}

/// Carga las playlists y sus contadores reales desde SQLite.
pub fn load_playlist_summaries(db: &Database) -> Result<Vec<PlaylistSummary>, String> {
    let playlists = db
        .list_playlists()
        .map_err(|error| format!("no se pudieron leer las playlists: {error}"))?;
    let mut summaries = Vec::with_capacity(playlists.len());
    for record in playlists {
        let tracks = db.list_playlist_tracks(record.id).map_err(|error| {
            format!(
                "no se pudieron leer las pistas de '{}': {error}",
                record.title
            )
        })?;
        let mut pending = 0;
        let mut downloaded = 0;
        let mut missing = 0;
        let mut failed = 0;
        for track in &tracks {
            match track.status {
                TrackStatus::Pending => pending += 1,
                TrackStatus::Downloaded => downloaded += 1,
                TrackStatus::Missing => missing += 1,
                TrackStatus::Failed => failed += 1,
            }
        }
        let snapshot_version = db
            .latest_snapshot(record.id)
            .ok()
            .flatten()
            .map(|snapshot| snapshot.record.version);
        summaries.push(PlaylistSummary {
            record,
            snapshot_version,
            track_count: tracks.len(),
            pending,
            downloaded,
            missing,
            failed,
        });
    }
    Ok(summaries)
}

pub fn load_tracks(db: &Database, playlist_id: i64) -> Result<Vec<TrackRecord>, String> {
    db.list_playlist_tracks(playlist_id)
        .map_err(|error| format!("no se pudieron leer las pistas: {error}"))
}

/// Parseo del array JSON usado como estado remoto de YouTube.
pub fn parse_remote_tracks(remote_json: &str) -> Result<Vec<RemoteTrack>, String> {
    let trimmed = remote_json.trim();
    if trimmed.is_empty() {
        return Ok(Vec::new());
    }
    serde_json::from_str::<Vec<RemoteTrack>>(trimmed)
        .map_err(|error| format!("JSON remoto inválido: {error}"))
}

fn open_db(db_path: &Path) -> Result<Database, String> {
    Database::open(db_path)
        .map_err(|error| format!("no se pudo abrir {}: {error}", db_path.display()))
}

/// Lanza `sync` o `dry-run` en un hilo de fondo.
pub fn spawn_sync(
    db_path: PathBuf,
    playlist_id: i64,
    dry_run: bool,
    remote_json: String,
    tx: Sender<BackgroundMessage>,
) {
    let operation = if dry_run {
        Operation::DryRun
    } else {
        Operation::Sync
    };
    thread::spawn(move || {
        let result = run_sync(&db_path, playlist_id, dry_run, &remote_json);
        let _ = tx.send(BackgroundMessage::Finished { operation, result });
    });
}

fn run_sync(
    db_path: &Path,
    playlist_id: i64,
    dry_run: bool,
    remote_json: &str,
) -> Result<String, String> {
    let remote = parse_remote_tracks(remote_json)?;
    let mut db = open_db(db_path)?;
    let mut engine = SyncEngine::new(&mut db).interval_ms(2_000);
    if dry_run {
        engine = engine.dry_run();
    }
    let result = engine
        .sync_playlist(playlist_id, &remote)
        .map_err(|error| {
            format!(
                "error de {}: {error}",
                if dry_run { "dry-run" } else { "sync" }
            )
        })?;
    let tag = if dry_run { "dry-run" } else { "sync" };
    Ok(format!(
        "[{tag}] '{}': aprobadas={}, nuevas={}, missing={}, fallidas={}",
        result.playlist_title,
        result.already_approved_count,
        result.new_pending_count,
        result.missing_remote_count,
        result.failed_count
    ))
}

/// Aprueba el snapshot actual de la playlist en un hilo de fondo.
pub fn spawn_approve(db_path: PathBuf, playlist_id: i64, tx: Sender<BackgroundMessage>) {
    thread::spawn(move || {
        let result = (|| -> Result<String, String> {
            let mut db = open_db(&db_path)?;
            let snapshot_id = soniq_sync::approve_snapshot(&mut db, playlist_id, None)
                .map_err(|error| format!("error al aprobar snapshot: {error}"))?;
            Ok(format!(
                "Snapshot aprobado para la playlist #{playlist_id} (id={snapshot_id})."
            ))
        })();
        let _ = tx.send(BackgroundMessage::Finished {
            operation: Operation::Approve,
            result,
        });
    });
}

/// Archivos que definen un directorio de estado heredado.
const LEGACY_FILES: [&str; 3] = ["config.json", "recientes.json", "metadata_cache.json"];

/// Convierte una ruta escrita o pegada en el directorio de estado heredado.
///
/// Acepta la carpeta (`playlist-manager`) o cualquiera de sus archivos: al
/// pegar una ruta desde el explorador es habitual terminar en
/// `...\playlist-manager\config.json`, así que en ese caso se usa su carpeta.
pub fn import_dir_from_path(raw: &Path) -> Result<PathBuf, String> {
    if raw.is_dir() {
        return Ok(raw.to_path_buf());
    }
    if raw.is_file() {
        if let Some(parent) = raw.parent().filter(|parent| !parent.as_os_str().is_empty()) {
            return Ok(parent.to_path_buf());
        }
    }
    Err(format!("la ruta de origen no existe: {}", raw.display()))
}

/// Resuelve el texto del campo `Importar` (vacío = directorio actual).
pub fn resolve_import_dir(input: &str) -> Result<PathBuf, String> {
    // "Copiar como ruta" del explorador agrega comillas alrededor de la ruta.
    let trimmed = input.trim().trim_matches('"').trim();
    if trimmed.is_empty() {
        return std::env::current_dir()
            .map_err(|error| format!("no se pudo obtener el directorio actual: {error}"));
    }
    import_dir_from_path(Path::new(trimmed))
}

/// Importa el estado heredado desde `directory` en un hilo de fondo.
pub fn spawn_import(db_path: PathBuf, directory: PathBuf, tx: Sender<BackgroundMessage>) {
    thread::spawn(move || {
        let result = (|| -> Result<String, String> {
            let directory = import_dir_from_path(&directory)?;
            if !LEGACY_FILES
                .iter()
                .any(|name| directory.join(name).is_file())
            {
                return Err(format!(
                    "no se encontró estado heredado en {}: faltan config.json, recientes.json y metadata_cache.json",
                    directory.display()
                ));
            }
            let mut db = open_db(&db_path)?;
            let report = soniq_storage::import_legacy_state(&directory, &mut db, now_unix_ms())
                .map_err(|error| format!("error de importación: {error}"))?;
            if report.cookies_present {
                let _ = tx.send(BackgroundMessage::Log(
                    LogLevel::Info,
                    "cookies.txt detectado en el directorio de origen.".to_string(),
                ));
            }
            for warning in &report.warnings {
                let _ = tx.send(BackgroundMessage::Log(
                    LogLevel::Warning,
                    format!("aviso de importación: {warning}"),
                ));
            }
            Ok(format!(
                "Importación completada: playlists={}, vinculadas={}, recientes={}, caché={}",
                report.playlists_imported,
                report.linked_folders,
                report.recent_imported,
                report.metadata_imported
            ))
        })();
        let _ = tx.send(BackgroundMessage::Finished {
            operation: Operation::Import,
            result,
        });
    });
}

fn clip_line(line: &str) -> String {
    const MAX_CHARS: usize = 500;
    if line.chars().count() <= MAX_CHARS {
        line.to_string()
    } else {
        let mut clipped: String = line.chars().take(MAX_CHARS).collect();
        clipped.push('…');
        clipped
    }
}

fn send_log(tx: &Sender<BackgroundMessage>, level: LogLevel, message: impl Into<String>) {
    let _ = tx.send(BackgroundMessage::Log(level, message.into()));
}

fn emit_output(tx: &Sender<BackgroundMessage>, stdout: &str, stderr: &str, failed: bool) {
    for line in stdout
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
    {
        let level = if failed {
            LogLevel::Warning
        } else {
            LogLevel::Info
        };
        send_log(tx, level, clip_line(line));
    }
    for line in stderr
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
    {
        let level = if failed {
            LogLevel::Error
        } else {
            LogLevel::Warning
        };
        send_log(tx, level, clip_line(line));
    }
}

/// Resuelve el ejecutable de `yt-dlp` a partir de la ruta configurada.
pub fn resolve_yt_dlp(configured: &str) -> String {
    let trimmed = configured.trim();
    if !trimmed.is_empty() {
        return trimmed.to_string();
    }
    match std::env::var("YT_DLP_PATH") {
        Ok(value) if !value.trim().is_empty() => value,
        _ => "yt-dlp".to_string(),
    }
}

/// Deriva el `python.exe` hermano de `Scripts` a partir del `yt-dlp` configurado.
///
/// Si la ruta apunta a `<python>\Scripts\yt-dlp.exe`, devuelve
/// `<python>\python.exe` cuando ese archivo existe. En cualquier otro caso
/// (ruta no estándar o ejecutable ausente) cae a `python` del `PATH`.
pub fn python_for_yt_dlp(yt_dlp: &str) -> String {
    let path = Path::new(yt_dlp.trim());
    if let Some(dir) = path.parent() {
        let is_scripts = dir
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name.eq_ignore_ascii_case("Scripts"));
        if is_scripts {
            if let Some(root) = dir.parent() {
                let candidate = if cfg!(windows) {
                    root.join("python.exe")
                } else {
                    root.join("bin").join("python")
                };
                if candidate.is_file() {
                    return candidate.to_string_lossy().into_owned();
                }
            }
        }
    }
    "python".to_string()
}

/// Intérprete Python dentro de un entorno virtual `uv`/`venv`.
pub fn python_in_venv(venv: &Path) -> PathBuf {
    if cfg!(windows) {
        venv.join("Scripts").join("python.exe")
    } else {
        venv.join("bin").join("python")
    }
}

/// Actualiza `yt-dlp` y `spotifyscraper` (si hay entorno Spotify) sin ventanas.
pub fn spawn_update_deps(
    yt_dlp_configured: String,
    spotify_venv: String,
    tx: Sender<BackgroundMessage>,
) {
    thread::spawn(move || {
        let mut had_error = false;
        let mut summary_parts: Vec<String> = Vec::new();

        send_log(&tx, LogLevel::Info, "update-deps: iniciando actualización…");

        // --- yt-dlp ---------------------------------------------------------
        // El `yt-dlp` instalado por pip no se actualiza con `-U`: se usa el
        // Python que lo contiene (`<python>\Scripts\yt-dlp.exe` -> `<python>\python.exe`).
        let yt_dlp = resolve_yt_dlp(&yt_dlp_configured);
        let python = python_for_yt_dlp(&yt_dlp);
        let yt_dlp_command = format!("{python} -m pip install --upgrade yt-dlp");
        send_log(
            &tx,
            LogLevel::Info,
            format!("Ejecutando `{yt_dlp_command}`…"),
        );
        match soniq_downloader::process::run_silent(
            &python,
            &["-m", "pip", "install", "--upgrade", "yt-dlp"],
            Some(Duration::from_secs(180)),
        ) {
            Ok(output) if output.success => {
                emit_output(&tx, &output.stdout, &output.stderr, false);
                send_log(&tx, LogLevel::Success, "yt-dlp actualizado correctamente.");
                summary_parts.push("yt-dlp actualizado".to_string());
            }
            Ok(output) => {
                emit_output(&tx, &output.stdout, &output.stderr, true);
                send_log(
                    &tx,
                    LogLevel::Error,
                    format!(
                        "yt-dlp terminó con código {}.",
                        output
                            .status_code
                            .map(|code| code.to_string())
                            .unwrap_or_else(|| "desconocido".to_string())
                    ),
                );
                had_error = true;
            }
            Err(error) => {
                send_log(
                    &tx,
                    LogLevel::Error,
                    format!("No se pudo ejecutar `{yt_dlp_command}`: {error}"),
                );
                had_error = true;
            }
        }

        // --- spotifyscraper en entorno aislado ------------------------------
        let venv_trimmed = spotify_venv.trim();
        if venv_trimmed.is_empty() {
            send_log(
                &tx,
                LogLevel::Warning,
                "Spotify uv/venv no configurado; se omite spotifyscraper.",
            );
            summary_parts.push("spotifyscraper omitido (sin entorno)".to_string());
        } else {
            let python = python_in_venv(Path::new(venv_trimmed));
            if !python.is_file() {
                send_log(
                    &tx,
                    LogLevel::Error,
                    format!(
                        "No se encontró el Python del entorno Spotify: {}",
                        python.display()
                    ),
                );
                had_error = true;
            } else {
                send_log(
                    &tx,
                    LogLevel::Info,
                    format!(
                        "Actualizando spotifyscraper con `{} -m pip install -U spotifyscraper`…",
                        python.display()
                    ),
                );
                match soniq_downloader::process::run_silent(
                    python.to_string_lossy().as_ref(),
                    &["-m", "pip", "install", "-U", "spotifyscraper"],
                    Some(Duration::from_secs(180)),
                ) {
                    Ok(output) if output.success => {
                        emit_output(&tx, &output.stdout, &output.stderr, false);
                        send_log(
                            &tx,
                            LogLevel::Success,
                            "spotifyscraper actualizado en el entorno aislado.",
                        );
                        summary_parts.push("spotifyscraper actualizado".to_string());
                    }
                    Ok(output) => {
                        emit_output(&tx, &output.stdout, &output.stderr, true);
                        send_log(
                            &tx,
                            LogLevel::Error,
                            format!(
                                "spotifyscraper terminó con código {}.",
                                output
                                    .status_code
                                    .map(|code| code.to_string())
                                    .unwrap_or_else(|| "desconocido".to_string())
                            ),
                        );
                        had_error = true;
                    }
                    Err(error) => {
                        send_log(
                            &tx,
                            LogLevel::Error,
                            format!("No se pudo ejecutar pip en el entorno Spotify: {error}"),
                        );
                        had_error = true;
                    }
                }
            }
        }

        let result = if had_error {
            Err("update-deps finalizó con errores; revisa los mensajes de Logs.".to_string())
        } else {
            Ok(format!(
                "update-deps finalizado: {}.",
                summary_parts.join("; ")
            ))
        };
        let _ = tx.send(BackgroundMessage::Finished {
            operation: Operation::UpdateDeps,
            result,
        });
    });
}

/// Entrada JSON de referencia para el cuadro de pistas remotas.
#[derive(Debug, Deserialize)]
#[allow(dead_code)]
struct RemoteTrackExample {
    video_id: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clock_formats_utc_hms() {
        assert_eq!(format_clock_from_ms(0), "00:00:00");
        assert_eq!(format_clock_from_ms(3_661_000), "01:01:01");
        assert_eq!(format_clock_from_ms(86_400_000 + 59_000), "00:00:59");
    }

    #[test]
    fn remote_json_accepts_empty_and_valid_array() {
        assert!(parse_remote_tracks("   ").unwrap().is_empty());
        let parsed = parse_remote_tracks(
            r#"[{"video_id":"abc123","title":"Tema","artist":"Artista","duration_ms":120000,"yt_position":0}]"#,
        )
        .unwrap();
        assert_eq!(parsed.len(), 1);
        assert_eq!(parsed[0].video_id, "abc123");
    }

    #[test]
    fn remote_json_reports_invalid_payload() {
        let error = parse_remote_tracks("{no es un array}").unwrap_err();
        assert!(error.starts_with("JSON remoto inválido:"));
    }

    #[test]
    fn yt_dlp_resolution_prefers_configured_value() {
        assert_eq!(
            resolve_yt_dlp("  C:/tools/yt-dlp.exe  "),
            "C:/tools/yt-dlp.exe"
        );
        assert!(!resolve_yt_dlp("").is_empty());
    }

    fn temp_dir(tag: &str) -> PathBuf {
        std::env::temp_dir().join(format!(
            "soniq-{tag}-{}-{}",
            std::process::id(),
            soniq_core::now_unix_ms()
        ))
    }

    #[test]
    fn import_dir_accepts_directory() {
        let root = temp_dir("import-dir");
        std::fs::create_dir_all(&root).unwrap();

        assert_eq!(resolve_import_dir(root.to_str().unwrap()).unwrap(), root);

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn import_dir_uses_parent_of_pasted_file() {
        let root = temp_dir("import-file");
        std::fs::create_dir_all(&root).unwrap();
        let file = root.join("metadata_cache.json");
        std::fs::write(&file, b"{}").unwrap();

        let quoted = format!("\"{}\"", file.display());
        assert_eq!(resolve_import_dir(&quoted).unwrap(), root);
        assert_eq!(resolve_import_dir(file.to_str().unwrap()).unwrap(), root);

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn import_dir_reports_missing_path() {
        let missing = temp_dir("import-missing").join("playlist-manager");
        let error = resolve_import_dir(missing.to_str().unwrap()).unwrap_err();
        assert!(error.starts_with("la ruta de origen no existe:"), "{error}");
    }

    #[test]
    fn python_for_yt_dlp_falls_back_to_path() {
        assert_eq!(python_for_yt_dlp("yt-dlp"), "python");
        assert_eq!(python_for_yt_dlp("C:/tools/yt-dlp.exe"), "python");
    }

    #[cfg(windows)]
    #[test]
    fn python_for_yt_dlp_derives_sibling_of_scripts() {
        let root = std::env::temp_dir().join(format!(
            "soniq-ytdlp-{}-{}",
            std::process::id(),
            soniq_core::now_unix_ms()
        ));
        let scripts = root.join("Scripts");
        std::fs::create_dir_all(&scripts).unwrap();
        let python = root.join("python.exe");
        std::fs::write(&python, b"").unwrap();
        let yt_dlp = scripts.join("yt-dlp.exe");
        std::fs::write(&yt_dlp, b"").unwrap();

        assert_eq!(
            python_for_yt_dlp(yt_dlp.to_str().unwrap()),
            python.to_string_lossy().as_ref()
        );

        let _ = std::fs::remove_dir_all(&root);
    }

    #[cfg(windows)]
    #[test]
    fn python_for_yt_dlp_missing_python_uses_path() {
        let root = std::env::temp_dir().join(format!(
            "soniq-ytdlp-missing-{}-{}",
            std::process::id(),
            soniq_core::now_unix_ms()
        ));
        let scripts = root.join("Scripts");
        std::fs::create_dir_all(&scripts).unwrap();
        let yt_dlp = scripts.join("yt-dlp.exe");
        std::fs::write(&yt_dlp, b"").unwrap();

        assert_eq!(python_for_yt_dlp(yt_dlp.to_str().unwrap()), "python");

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn sync_badge_priority_is_failed_missing_pending_approved() {
        let record = PlaylistRecord {
            id: 1,
            source_key: "k".into(),
            title: "Lista".into(),
            m3u_path: "lista.m3u".into(),
            linked_folder: None,
            approved_snapshot: Some(7),
            updated_at: 0,
        };
        let mut summary = PlaylistSummary {
            record,
            snapshot_version: Some(1),
            track_count: 4,
            pending: 0,
            downloaded: 4,
            missing: 0,
            failed: 0,
        };
        assert_eq!(summary.sync_badge().0, "Aprobada");
        assert_eq!(summary.approval_status().0, "approved");
        summary.pending = 2;
        assert_eq!(summary.sync_badge().0, "2 pendientes");
        summary.missing = 1;
        assert_eq!(summary.sync_badge().0, "1 missing");
        summary.failed = 3;
        assert_eq!(summary.sync_badge().0, "3 fallidas");
        summary.record.approved_snapshot = None;
        assert_eq!(summary.approval_status().0, "pending");
    }
}
