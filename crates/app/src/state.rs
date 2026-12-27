//! Estado de dominio de la app y tareas de fondo.
//!
//! Nada de este módulo depende de GPUI: las operaciones largas (`sync`,
//! `dry-run`, `approve`, importación y `update-deps`) corren en hilos de
//! sistema y se comunican con la UI mediante un canal `mpsc`.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::sync::Arc;
use std::thread;
use std::time::{Duration, SystemTime};

use serde::Deserialize;
use soniq_core::{
    auto_write_pick, capture_file_times, now_unix_ms, score_and_sort, FileInfo, LyricsStatus,
    MatchCandidate, Provider, TrackStatus,
};
use soniq_downloader::{DownloadResult, TrackDownloadStatus, YtDlpOptions, YtDlpRunner};
use soniq_m3u::{M3uEntry, WriteEntry, WriteOptions};
use soniq_providers::http_client::{HttpClient, RateLimitedClient};
use soniq_providers::{BetterLyricsClient, ProviderRegistry};
use soniq_storage::{
    get_setting, set_setting, Database, PlaylistRecord, SnapshotEntry, TrackRecord,
    KEY_SPOTIFY_VENV, KEY_YT_DLP,
};
use soniq_sync::{RemoteTrack, SyncEngine};
use soniq_tags::{write_tags, TagUpdate, WriteTagOptions};
use tokio::runtime::Runtime;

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
    Download,
}

impl Operation {
    pub fn status_text(self) -> &'static str {
        match self {
            Operation::DryRun => "Ejecutando dry-run...",
            Operation::Sync => "Sincronizando...",
            Operation::Approve => "Aprobando snapshot...",
            Operation::Import => "Importando...",
            Operation::UpdateDeps => "Actualizando dependencias...",
            Operation::Download => "Descargando...",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Operation::DryRun => "dry-run",
            Operation::Sync => "sync",
            Operation::Approve => "aprobar snapshot",
            Operation::Import => "importar",
            Operation::UpdateDeps => "update-deps",
            Operation::Download => "descarga",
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
    /// URL de YouTube configurada para esta playlist (vacía si no hay).
    pub youtube_url: String,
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
    /// Resultado de un re-escaneo de metadatos (top-5 candidatos).
    MetadataCandidates {
        video_id: String,
        result: Result<Vec<MatchCandidate>, String>,
    },
    /// Resultado de aplicar un candidato o una edición manual.
    MetadataApplied {
        video_id: String,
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
        let youtube_url = get_setting(&db, &youtube_url_key(record.id))
            .ok()
            .flatten()
            .unwrap_or_default();
        summaries.push(PlaylistSummary {
            record,
            snapshot_version,
            track_count: tracks.len(),
            pending,
            downloaded,
            missing,
            failed,
            youtube_url,
        });
    }
    Ok(summaries)
}

pub fn load_tracks(db: &Database, playlist_id: i64) -> Result<Vec<TrackRecord>, String> {
    db.list_playlist_tracks(playlist_id)
        .map_err(|error| format!("no se pudieron leer las pistas: {error}"))
}

/// Clave de `app_settings` para la URL de YouTube de una playlist.
pub fn youtube_url_key(playlist_id: i64) -> String {
    format!("app.playlist.{playlist_id}.youtube_url")
}

/// Clave de `app_settings` para el umbral de coincidencia de metadatos.
pub const KEY_MATCH_THRESHOLD: &str = "app.match_threshold";
/// Umbral por defecto (paridad estricta `> 80` con `core::matcher::AUTO_WRITE_THRESHOLD_PCT`).
pub const DEFAULT_MATCH_THRESHOLD: i64 = 80;

/// Lee el umbral de coincidencia de `app_settings` (default 80).
pub fn load_match_threshold(db: &Database) -> Result<i64, String> {
    Ok(get_setting(db, KEY_MATCH_THRESHOLD)
        .map_err(|error| format!("no se pudo leer el umbral de coincidencia: {error}"))?
        .map(|value| {
            value
                .trim()
                .parse::<i64>()
                .unwrap_or(DEFAULT_MATCH_THRESHOLD)
                .clamp(0, 100)
        })
        .unwrap_or(DEFAULT_MATCH_THRESHOLD))
}

/// Guarda el umbral de coincidencia en `app_settings`.
pub fn save_match_threshold(db: &mut Database, value: i64) -> Result<(), String> {
    set_setting(db, KEY_MATCH_THRESHOLD, &value.clamp(0, 100).to_string())
        .map_err(|error| format!("no se pudo guardar el umbral de coincidencia: {error}"))
}

/// Guarda la URL de YouTube de una playlist en `app_settings`.
pub fn save_youtube_url(db_path: &Path, playlist_id: i64, url: &str) -> Result<(), String> {
    let mut db = open_db(db_path)?;
    set_setting(&mut db, &youtube_url_key(playlist_id), url.trim())
        .map_err(|error| format!("no se pudo guardar la URL de YouTube: {error}"))
}

/// Normaliza un título para comparar entradas locales y remotas.
fn normalize_title(text: &str) -> String {
    text.to_lowercase()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

/// Título de una entrada `.m3u`: `#EXTINF` si existe, si no el nombre de archivo.
fn entry_title(entry: &M3uEntry) -> String {
    match entry.title.as_deref().map(str::trim) {
        Some(title) if !title.is_empty() => title.to_string(),
        _ => entry
            .path
            .file_stem()
            .map(|stem| stem.to_string_lossy().into_owned())
            .unwrap_or_default(),
    }
}

/// Extrae un `videoId` de un nombre de archivo con el patrón `Título [videoId]`.
fn bracket_video_id(text: &str) -> Option<String> {
    let start = text.rfind('[')?;
    let end = text[start + 1..].find(']')? + start + 1;
    let candidate = &text[start + 1..end];
    if candidate.len() >= 6
        && candidate
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || ch == '-' || ch == '_')
    {
        Some(candidate.to_string())
    } else {
        None
    }
}

/// Objetivo de resolución: una pista conocida (remota o local) con `videoId`.
#[derive(Debug, Clone)]
struct MatchTarget {
    video_id: String,
    title: String,
    duration_ms: Option<i64>,
}

impl MatchTarget {
    fn from_remote(track: &RemoteTrack) -> Self {
        Self {
            video_id: track.video_id.clone(),
            title: track.title.clone(),
            duration_ms: track.duration_ms,
        }
    }

    fn from_local(track: &TrackRecord) -> Self {
        Self {
            video_id: track.video_id.clone(),
            title: track.title.clone(),
            duration_ms: (track.duration_ms > 0).then_some(track.duration_ms),
        }
    }
}

/// Similitud mínima de título para resolver una entrada local sin `[id]`.
const RESOLVE_TITLE_THRESHOLD: f64 = 0.80;
/// Diferencia máxima (ms) al comparar duraciones de entrada y pista.
const RESOLVE_DURATION_TOLERANCE_MS: i64 = 5_000;
/// Margen mínimo frente al segundo mejor candidato para aceptar un match ambiguo.
const RESOLVE_AMBIGUITY_MARGIN: f64 = 0.03;

/// Resuelve el `videoId` de cada entrada local contra los objetivos dados.
///
/// Primero usa el `[videoId]` del nombre de archivo; si no hay, compara el
/// título normalizado (y la duración cuando ambas existen) exigiendo un mejor
/// candidato claro. Cada objetivo se usa una sola vez.
fn resolve_entries(entries: &[M3uEntry], targets: &[MatchTarget]) -> Vec<Option<String>> {
    let mut used: HashSet<usize> = HashSet::new();
    let mut resolved: Vec<Option<String>> = vec![None; entries.len()];

    for (index, entry) in entries.iter().enumerate() {
        if let Some(id) = bracket_video_id(&entry.path.to_string_lossy()) {
            if let Some(pos) = targets
                .iter()
                .enumerate()
                .find(|(pos, target)| target.video_id == id && !used.contains(pos))
                .map(|(pos, _)| pos)
            {
                used.insert(pos);
                resolved[index] = Some(id);
            }
        }
    }

    for (index, entry) in entries.iter().enumerate() {
        if resolved[index].is_some() {
            continue;
        }
        let title = normalize_title(&entry_title(entry));
        if title.is_empty() {
            continue;
        }
        let entry_ms = entry.duration_ms();
        let mut candidates: Vec<(f64, usize)> = Vec::new();
        for (pos, target) in targets.iter().enumerate() {
            if used.contains(&pos) {
                continue;
            }
            let target_title = normalize_title(&target.title);
            if target_title.is_empty() {
                continue;
            }
            if let (Some(a), Some(b)) = (entry_ms, target.duration_ms) {
                if (a - b).abs() > RESOLVE_DURATION_TOLERANCE_MS {
                    continue;
                }
            }
            let score = soniq_core::string_similarity(&title, &target_title);
            if score >= RESOLVE_TITLE_THRESHOLD {
                candidates.push((score, pos));
            }
        }
        if candidates.is_empty() {
            continue;
        }
        candidates.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap_or(std::cmp::Ordering::Equal));
        let (best_score, best_pos) = candidates[0];
        let ambiguous = candidates
            .get(1)
            .is_some_and(|(second, _)| best_score - second < RESOLVE_AMBIGUITY_MARGIN);
        if ambiguous {
            continue;
        }
        used.insert(best_pos);
        resolved[index] = Some(targets[best_pos].video_id.clone());
    }

    resolved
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

/// Extrae las pistas de una playlist de YouTube con `yt-dlp --flat-playlist`.
///
/// Usa cookies si hay un `cookies.txt` configurado y existente. Todo proceso es
/// silencioso (`CREATE_NO_WINDOW` en Windows vía `run_silent`).
fn fetch_remote_tracks(
    yt_dlp: &str,
    youtube_url: &str,
    cookies: Option<&str>,
) -> Result<Vec<RemoteTrack>, String> {
    let mut args: Vec<String> = vec![
        "--flat-playlist".to_string(),
        "--dump-json".to_string(),
        "--no-warnings".to_string(),
    ];
    if let Some(cookies) = cookies.map(str::trim).filter(|c| !c.is_empty()) {
        if Path::new(cookies).is_file() {
            args.push("--cookies".to_string());
            args.push(cookies.to_string());
        }
    }
    args.push(youtube_url.trim().to_string());

    let arg_refs: Vec<&str> = args.iter().map(String::as_str).collect();
    let output =
        soniq_downloader::process::run_silent(yt_dlp, &arg_refs, Some(Duration::from_secs(180)))
            .map_err(|error| format!("no se pudo ejecutar yt-dlp: {error}"))?;
    if !output.success {
        return Err(format!(
            "yt-dlp falló al extraer la playlist: {}",
            output.stderr.trim()
        ));
    }
    parse_yt_dump(&output.stdout)
}

/// Convierte la salida `--dump-json` (una línea por pista) en `RemoteTrack`.
fn parse_yt_dump(stdout: &str) -> Result<Vec<RemoteTrack>, String> {
    let mut tracks = Vec::new();
    for (position, line) in stdout
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .enumerate()
    {
        let value: serde_json::Value = serde_json::from_str(line)
            .map_err(|error| format!("JSON de yt-dlp inválido: {error}"))?;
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
        let artist = value
            .get("uploader")
            .and_then(|v| v.as_str())
            .or_else(|| value.get("channel").and_then(|v| v.as_str()))
            .map(str::to_string);
        let duration_ms = value
            .get("duration")
            .and_then(|v| v.as_f64())
            .map(|seconds| (seconds * 1000.0) as i64);
        tracks.push(RemoteTrack {
            video_id,
            title,
            artist,
            duration_ms,
            yt_position: Some(position as i64),
        });
    }
    if tracks.is_empty() {
        return Err(
            "yt-dlp no devolvió ninguna pista (¿URL privada o cookies faltantes?)".to_string(),
        );
    }
    Ok(tracks)
}

/// Lanza el sync real contra YouTube (`dry-run` o normal) en un hilo de fondo.
pub fn spawn_fetch_sync(
    db_path: PathBuf,
    playlist_id: i64,
    youtube_url: String,
    yt_dlp: String,
    cookies: Option<String>,
    cancelled: Arc<AtomicBool>,
    dry_run: bool,
    tx: Sender<BackgroundMessage>,
) {
    let operation = if dry_run {
        Operation::DryRun
    } else {
        Operation::Sync
    };
    thread::spawn(move || {
        let result = run_fetch_sync(
            &db_path,
            playlist_id,
            &youtube_url,
            &yt_dlp,
            cookies.as_deref(),
            &cancelled,
            dry_run,
            &tx,
        );
        let _ = tx.send(BackgroundMessage::Finished { operation, result });
    });
}

fn run_fetch_sync(
    db_path: &Path,
    playlist_id: i64,
    youtube_url: &str,
    yt_dlp: &str,
    cookies: Option<&str>,
    cancelled: &AtomicBool,
    dry_run: bool,
    tx: &Sender<BackgroundMessage>,
) -> Result<String, String> {
    if youtube_url.trim().is_empty() {
        return Err("Configura una URL de YouTube para esta playlist en el Inspector.".to_string());
    }
    send_log(
        tx,
        LogLevel::Info,
        format!("Descargando lista de YouTube con `{yt_dlp}`…"),
    );
    let remote = fetch_remote_tracks(yt_dlp, youtube_url, cookies)?;
    send_log(
        tx,
        LogLevel::Info,
        format!("YouTube devolvió {} pista(s).", remote.len()),
    );

    let mut db = open_db(db_path)?;
    let playlist = db
        .get_playlist(playlist_id)
        .map_err(|error| format!("no se pudo leer la playlist: {error}"))?
        .ok_or_else(|| format!("la playlist #{playlist_id} no existe"))?;

    // Resolver el videoId de las entradas locales del .m3u.
    let m3u_path = Path::new(&playlist.m3u_path);
    let local_entries = if m3u_path.exists() {
        soniq_m3u::parse_file(m3u_path)
            .map_err(|error| format!("error al leer el .m3u: {error}"))?
    } else {
        Vec::new()
    };
    let targets: Vec<MatchTarget> = remote.iter().map(MatchTarget::from_remote).collect();
    let resolved = resolve_entries(&local_entries, &targets);
    let resolved_count = resolved.iter().filter(|id| id.is_some()).count();
    send_log(
        tx,
        LogLevel::Info,
        format!(
            "{resolved_count}/{} entrada(s) del .m3u resueltas a un videoId.",
            local_entries.len()
        ),
    );

    if !dry_run {
        let remote_positions: HashMap<&str, i64> = remote
            .iter()
            .map(|track| (track.video_id.as_str(), track.yt_position.unwrap_or(0)))
            .collect();
        for video_id in resolved.iter().flatten() {
            let position = remote_positions.get(video_id.as_str()).copied();
            db.upsert_playlist_track(playlist_id, video_id, position, true)
                .map_err(|error| format!("no se pudo registrar la membresía: {error}"))?;
        }
    }

    let mut engine = SyncEngine::new(&mut db).interval_ms(2_000);
    if dry_run {
        engine = engine.dry_run();
    }
    let result = engine
        .sync_playlist(playlist_id, &remote)
        .map_err(|error| format!("error del diff incremental: {error}"))?;
    drop(engine);

    let downloaded_count = if dry_run {
        0
    } else {
        process_new_pending_downloads(&db, &playlist, &remote, yt_dlp, cancelled, tx)?
    };

    let appended = if dry_run {
        0
    } else {
        append_downloaded_to_m3u(&db, &playlist, &remote)?
    };

    let tag = if dry_run { "dry-run" } else { "sync" };
    Ok(format!(
        "[{tag}] '{}': aprobadas={}, nuevas={}, missing={}, fallidas={}, resueltas={resolved_count}, descargadas={downloaded_count}, añadidas_al_m3u={appended}",
        result.playlist_title,
        result.already_approved_count,
        result.new_pending_count,
        result.missing_remote_count,
        result.failed_count
    ))
}

/// Anexa al `.m3u` las pistas descargadas que aún no están, preservando el orden
/// existente. Si no hay nada que añadir no toca el archivo (ni su `mtime`).
fn append_downloaded_to_m3u(
    db: &Database,
    playlist: &PlaylistRecord,
    remote: &[RemoteTrack],
) -> Result<usize, String> {
    let m3u_path = Path::new(&playlist.m3u_path);
    if !m3u_path.exists() {
        return Ok(0);
    }
    let existing = soniq_m3u::parse_file(m3u_path)
        .map_err(|error| format!("error al leer el .m3u: {error}"))?;
    let mut write_entries: Vec<WriteEntry> = existing.iter().map(WriteEntry::from_entry).collect();
    let mut seen_paths: Vec<PathBuf> = write_entries
        .iter()
        .map(|entry| entry.path.clone())
        .collect();

    let remote_position: HashMap<&str, i64> = remote
        .iter()
        .map(|track| (track.video_id.as_str(), track.yt_position.unwrap_or(0)))
        .collect();
    let remote_by_id: HashMap<&str, &RemoteTrack> = remote
        .iter()
        .map(|track| (track.video_id.as_str(), track))
        .collect();

    let mut downloaded: Vec<TrackRecord> = db
        .list_playlist_tracks(playlist.id)
        .map_err(|error| format!("no se pudieron leer las pistas: {error}"))?
        .into_iter()
        .filter(|track| {
            matches!(track.status, TrackStatus::Downloaded | TrackStatus::Pending)
                && track.local_path.is_some()
        })
        .collect();
    downloaded.sort_by_key(|track| {
        remote_position
            .get(track.video_id.as_str())
            .copied()
            .unwrap_or(i64::MAX)
    });

    let mut appended = 0usize;
    for track in downloaded {
        let Some(local_path) = &track.local_path else {
            continue;
        };
        let path = PathBuf::from(local_path);
        if seen_paths.iter().any(|seen| seen == &path) {
            continue;
        }
        let remote_track = remote_by_id.get(track.video_id.as_str());
        write_entries.push(WriteEntry {
            path: path.clone(),
            title: remote_track
                .map(|remote| remote.title.clone())
                .unwrap_or_else(|| track.title.clone()),
            duration_ms: remote_track
                .and_then(|remote| remote.duration_ms)
                .unwrap_or(track.duration_ms),
        });
        seen_paths.push(path);
        appended += 1;
    }

    if appended == 0 {
        return Ok(0);
    }

    soniq_m3u::write_atomic(m3u_path, &write_entries, WriteOptions::default())
        .map_err(|error| format!("error al escribir el .m3u: {error}"))?;
    Ok(appended)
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
///
/// Resuelve el `videoId` de cada entrada del `.m3u` contra las pistas ya
/// registradas en SQLite (pobladas por el sync), guarda el snapshot con las
/// entradas bloqueadas (`is_locked = 1`) y registra la membresía resuelta.
pub fn spawn_approve(db_path: PathBuf, playlist_id: i64, tx: Sender<BackgroundMessage>) {
    thread::spawn(move || {
        let result = run_approve(&db_path, playlist_id);
        let _ = tx.send(BackgroundMessage::Finished {
            operation: Operation::Approve,
            result,
        });
    });
}

fn run_approve(db_path: &Path, playlist_id: i64) -> Result<String, String> {
    let mut db = open_db(db_path)?;
    let playlist = db
        .get_playlist(playlist_id)
        .map_err(|error| format!("no se pudo leer la playlist: {error}"))?
        .ok_or_else(|| format!("la playlist #{playlist_id} no existe"))?;

    let m3u_path = Path::new(&playlist.m3u_path);
    let entries = if m3u_path.exists() {
        soniq_m3u::parse_file(m3u_path)
            .map_err(|error| format!("error al leer el .m3u: {error}"))?
    } else {
        Vec::new()
    };

    let playlist_tracks = db
        .list_playlist_tracks(playlist_id)
        .map_err(|error| format!("no se pudieron leer las pistas: {error}"))?;
    let targets: Vec<MatchTarget> = playlist_tracks
        .iter()
        .map(MatchTarget::from_local)
        .collect();
    let resolved = resolve_entries(&entries, &targets);

    let mut snapshot_entries: Vec<SnapshotEntry> = Vec::with_capacity(entries.len());
    let mut resolved_count = 0usize;
    for (position, entry) in entries.iter().enumerate() {
        let video_id = resolved[position].clone();
        if video_id.is_some() {
            resolved_count += 1;
        }
        snapshot_entries.push(SnapshotEntry {
            position: position as i64,
            video_id,
            entry_path: entry.path.to_string_lossy().into_owned(),
            extinf_ms: entry.duration_ms().unwrap_or(0),
            extinf_title: entry.title.clone().unwrap_or_default(),
            is_locked: true,
        });
    }

    let updated_at = now_unix_ms();
    let snapshot_id = db
        .create_snapshot(
            playlist_id,
            updated_at,
            Some("aprobado desde la app"),
            &snapshot_entries,
        )
        .map_err(|error| format!("error al crear el snapshot: {error}"))?;
    for entry in &snapshot_entries {
        if let Some(video_id) = &entry.video_id {
            let _ = db.upsert_playlist_track(playlist_id, video_id, Some(entry.position), true);
        }
    }

    Ok(format!(
        "Snapshot aprobado para la playlist #{playlist_id} (id={snapshot_id}, {resolved_count}/{} entradas bloqueadas con videoId).",
        snapshot_entries.len()
    ))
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

/// Aplica un candidato sobre una pista ya descargada: escribe tags, portada,
/// letras, renombra a `Artista - Título.m4a` y actualiza el registro como
/// `Downloaded`. Los `cover_bytes` y `lyrics` ya deben estar resueltos.
fn apply_candidate_to_track(
    db: &Database,
    track: &TrackRecord,
    pick: &MatchCandidate,
    cover_bytes: Option<Vec<u8>>,
    lyrics: Option<String>,
    tx: &Sender<BackgroundMessage>,
    updated_at: i64,
) -> Result<(), String> {
    let local_path = track
        .local_path
        .as_deref()
        .ok_or_else(|| format!("la pista {} no tiene ruta local", track.video_id))?;
    let output_dir = Path::new(local_path)
        .parent()
        .ok_or_else(|| format!("no se pudo obtener la carpeta de {}", local_path))?;

    let new_name = format!(
        "{} - {}.m4a",
        sanitize_filename(&pick.artist),
        sanitize_filename(&pick.title)
    );
    let new_path = output_dir.join(&new_name);

    let has_lyrics = lyrics.is_some();
    let tag_update = TagUpdate {
        title: Some(pick.title.clone()),
        artist: Some(pick.artist.clone()),
        album: if pick.album.is_empty() {
            None
        } else {
            Some(pick.album.clone())
        },
        track_number: pick.track_number,
        cover: cover_bytes,
        lyrics,
        ..TagUpdate::default()
    };
    if let Err(error) = write_tags(
        Path::new(local_path),
        &tag_update,
        WriteTagOptions::default(),
    ) {
        send_log(
            tx,
            LogLevel::Warning,
            format!("no se pudieron escribir tags para {}: {error}", track.title),
        );
    }

    if let Err(error) = fs::rename(local_path, &new_path) {
        send_log(
            tx,
            LogLevel::Error,
            format!("no se pudo renombrar {}: {error}", track.title),
        );
    }

    let final_path = new_path.to_string_lossy().into_owned();
    let times = capture_file_times(Path::new(&final_path))
        .ok()
        .map(|t| t.mtime_ns as i64);
    let file_size = std::fs::metadata(&final_path)
        .ok()
        .map(|m| m.len() as i64)
        .unwrap_or(0);

    let track_record = TrackRecord {
        video_id: track.video_id.clone(),
        yt_url: track.yt_url.clone(),
        title: pick.title.clone(),
        artist: pick.artist.clone(),
        album: if pick.album.is_empty() {
            String::new()
        } else {
            pick.album.clone()
        },
        duration_ms: track.duration_ms,
        local_path: Some(final_path.clone()),
        file_size: Some(file_size),
        file_mtime_ns: times,
        status: TrackStatus::Downloaded,
        metadata_score: Some(pick.confidence_or_zero()),
        lyrics_status: if has_lyrics {
            LyricsStatus::Plain
        } else {
            LyricsStatus::None
        },
        last_seen_yt_at: Some(updated_at),
        last_error: None,
        updated_at,
    };
    db.upsert_track(&track_record)
        .map_err(|error| format!("no se pudo actualizar la pista: {error}"))?;

    send_log(
        tx,
        LogLevel::Success,
        format!(
            "Etiquetado y renombrado: {} (score {:.0}%)",
            new_name,
            pick.confidence_or_zero() * 100.0
        ),
    );
    Ok(())
}

/// Devuelve un valor de jitter pseudoaleatorio (0..500 ms) basado en el
/// reloj del sistema, sin depender de la crate `rand`.
fn jitter_ms() -> u64 {
    SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map(|d| d.subsec_nanos() as u64 % 500)
        .unwrap_or(0)
}

/// Determina si un mensaje de error de descarga es transitorio (reintentar)
/// en lugar de permanente (no sirve de nada reintentar).
///
/// Sigue la misma convención que `ErrorClass::Unknown`: un error no
/// reconocido se trata como retryable hasta agotar los intentos.
fn is_retryable_download_error(error: &str) -> bool {
    let msg = error.to_lowercase();
    let permanent_patterns = [
        "video unavailable",
        "private",
        "removed",
        "copyright",
        "401",
        "403",
        "unauthorized",
        "forbidden",
        "geo-blocked",
        "cookies",
        "sign in to confirm",
        "members only",
    ];
    // Si coincide con un patrón permanente, no se reintenta. Cualquier otro
    // error (transitorio o desconocido) se trata como retryable, siguiendo
    // la convención de ErrorClass::Unknown.
    !permanent_patterns.iter().any(|p| msg.contains(p))
}

/// Ejecuta `runner.download` con reintentos con backoff exponencial y jitter.
///
/// - Máximo `max_attempts` intentos (tope 3 por la Etapa 8).
/// - Backoff: 1 s, 2 s, 4 s + jitter (0..500 ms) entre intentos.
/// - Solo reintenta si el error es transitorio (`is_retryable_download_error`).
/// - Respeta la señal de cancelación entre intentos.
fn download_with_retry(
    runner: &YtDlpRunner,
    video_id: &str,
    title: &str,
    max_attempts: u32,
    cancelled: &AtomicBool,
    tx: &Sender<BackgroundMessage>,
) -> DownloadResult {
    let mut last_result = DownloadResult {
        video_id: video_id.to_string(),
        title: title.to_string(),
        local_path: None,
        file_size: None,
        status: TrackDownloadStatus::Pending,
        last_error: None,
    };

    for attempt in 1..=max_attempts {
        if cancelled.load(Ordering::Relaxed) {
            last_result.status = TrackDownloadStatus::Failed;
            last_result.last_error = Some("cancelado por el usuario".to_string());
            send_log(
                tx,
                LogLevel::Warning,
                format!("Descarga cancelada para {video_id} (intento {attempt})."),
            );
            break;
        }

        last_result = runner.download(video_id, title, None);

        match last_result.status {
            TrackDownloadStatus::Downloaded => return last_result,
            TrackDownloadStatus::Failed => {
                let is_retryable = last_result
                    .last_error
                    .as_deref()
                    .map(is_retryable_download_error)
                    .unwrap_or(false);
                if !is_retryable || attempt == max_attempts {
                    return last_result;
                }
                let backoff_ms = (1000u64 * 2u64.pow(attempt - 1)) + jitter_ms();
                send_log(
                    tx,
                    LogLevel::Warning,
                    format!(
                        "Reintento {attempt}/{max_attempts} para {video_id} en {backoff_ms} ms: {}",
                        last_result.last_error.clone().unwrap_or_default()
                    ),
                );
                std::thread::sleep(Duration::from_millis(backoff_ms));
            }
            _ => return last_result,
        }
    }
    last_result
}

/// Descarga y etiqueta las pistas `new_pending` (status `Pending` sin `local_path`)
/// en orden remoto, escribiendo metadatos cuando superan el umbral de auto-escritura.
///
/// `cancelled` permite abortar la corrida entre pistas (una sola corrida a la vez).
fn process_new_pending_downloads(
    db: &Database,
    playlist: &PlaylistRecord,
    remote: &[RemoteTrack],
    yt_dlp: &str,
    cancelled: &AtomicBool,
    tx: &Sender<BackgroundMessage>,
) -> Result<usize, String> {
    let output_dir = match &playlist.linked_folder {
        Some(folder) => PathBuf::from(folder),
        None => {
            send_log(
                tx,
                LogLevel::Warning,
                "Sin carpeta vinculada; no se pueden descargar pistas nuevas.".to_string(),
            );
            return Ok(0);
        }
    };
    fs::create_dir_all(&output_dir).map_err(|error| {
        format!(
            "no se pudo crear la carpeta vinculada {}: {error}",
            output_dir.display()
        )
    })?;

    let options = YtDlpOptions {
        executable: PathBuf::from(yt_dlp),
        output_dir: output_dir.clone(),
        container: "m4a".to_string(),
        embed_metadata: false,
        embed_thumbnail: false,
        retries: 0, // la app gestiona los reintentos con backoff/jitter (Etapa 8)
        ..YtDlpOptions::default()
    };
    let runner = YtDlpRunner::new(options);

    let rt =
        Runtime::new().map_err(|error| format!("no se pudo iniciar el runtime async: {error}"))?;

    // Proveedores de metadatos (Apple, Deezer, BetterLyrics y Spotify si hay puente).
    let http = HttpClient::with_timeout(Duration::from_secs(10));
    let mut registry = ProviderRegistry::with_all_providers(http);
    let spotify_venv = get_setting(db, KEY_SPOTIFY_VENV)
        .map_err(|error| format!("no se pudo leer la configuración de Spotify: {error}"))?
        .unwrap_or_default();
    if !spotify_venv.is_empty() {
        let python = python_in_venv(Path::new(&spotify_venv));
        if python.is_file() {
            registry = registry.with_spotify(python.to_string_lossy().into_owned(), "");
        }
    }

    // Cliente de letras (separado del registry porque `betterlyrics` es campo privado).
    let http_bl = HttpClient::with_timeout(Duration::from_secs(10));
    let mut betterlyrics = BetterLyricsClient::new(RateLimitedClient::new(
        "betterlyrics",
        http_bl,
        Duration::from_secs(1),
    ));

    let blocking_client = reqwest::blocking::Client::new();

    // Pistas pendientes sin descargar, ordenadas por posición remota (yt_position).
    let remote_position: HashMap<&str, i64> = remote
        .iter()
        .map(|track| (track.video_id.as_str(), track.yt_position.unwrap_or(0)))
        .collect();
    let mut pending: Vec<TrackRecord> = db
        .list_playlist_tracks(playlist.id)
        .map_err(|error| format!("no se pudieron leer las pistas: {error}"))?
        .into_iter()
        .filter(|track| track.status == TrackStatus::Pending && track.local_path.is_none())
        .collect();
    pending.sort_by_key(|track| {
        remote_position
            .get(track.video_id.as_str())
            .copied()
            .unwrap_or(i64::MAX)
    });

    let updated_at = now_unix_ms();
    let mut processed = 0usize;

    for track in pending {
        if cancelled.load(Ordering::Relaxed) {
            send_log(
                tx,
                LogLevel::Warning,
                "Descarga cancelada por el usuario; deteniendo entre pistas.".to_string(),
            );
            break;
        }

        let remote_track = remote
            .iter()
            .find(|r| r.video_id == track.video_id)
            .cloned();
        let title_for_download = remote_track
            .as_ref()
            .map(|r| r.title.as_str())
            .unwrap_or(track.title.as_str());

        send_log(
            tx,
            LogLevel::Info,
            format!("Descargando {} ({})…", track.title, track.video_id),
        );

        let result = download_with_retry(
            &runner,
            &track.video_id,
            title_for_download,
            3, // tope de 3 reintentos (Etapa 8)
            cancelled,
            tx,
        );
        match result.status {
            TrackDownloadStatus::Failed => {
                let _ =
                    db.mark_track_failed(&track.video_id, result.last_error.as_deref(), updated_at);
                send_log(
                    tx,
                    LogLevel::Error,
                    format!(
                        "Descarga falló para {}: {}",
                        track.title,
                        result.last_error.unwrap_or_default()
                    ),
                );
                continue;
            }
            TrackDownloadStatus::Downloaded => {}
            _ => continue,
        }

        let local_path = match result.local_path {
            Some(path) => path,
            None => {
                let _ = db.mark_track_failed(
                    &track.video_id,
                    Some("archivo no encontrado tras la descarga"),
                    updated_at,
                );
                continue;
            }
        };

        processed += 1;

        // --- Metadatos -----------------------------------------------------
        let file_info = FileInfo::new(&track.title, &track.artist, "", track.duration_ms);
        let mut candidates = rt.block_on(registry.search_all(&track.artist, &track.title));
        score_and_sort(&file_info, &mut candidates);

        let auto_pick = auto_write_pick(&candidates);

        match auto_pick {
            Some(pick) => {
                // Umbral superado (> 80): escribir tags, portada, letras y renombrar.
                let cover_bytes = pick
                    .cover_url
                    .as_deref()
                    .filter(|url| !url.is_empty())
                    .and_then(|url| download_cover_bytes(&blocking_client, url).ok());

                let lyrics = rt
                    .block_on(betterlyrics.search(&track.title, &track.artist))
                    .ok()
                    .and_then(|lr| {
                        if lr.status != LyricsStatus::Missing && !lr.lyrics.is_empty() {
                            Some(lr.lyrics)
                        } else {
                            None
                        }
                    });

                if let Err(error) =
                    apply_candidate_to_track(db, &track, pick, cover_bytes, lyrics, tx, updated_at)
                {
                    send_log(
                        tx,
                        LogLevel::Error,
                        format!("no se pudo aplicar el candidato a {}: {error}", track.title),
                    );
                }
            }
            None => {
                // Bajo umbral: no escribir tags, conservar `Título [videoId].m4a`,
                // marcar como needs_review (Pending) con score, sigue entrando al .m3u.
                let confidence = candidates
                    .first()
                    .map(|c| c.confidence_or_zero())
                    .unwrap_or(0.0);

                let times = capture_file_times(Path::new(&local_path))
                    .ok()
                    .map(|t| t.mtime_ns as i64);
                let file_size = std::fs::metadata(&local_path)
                    .ok()
                    .map(|m| m.len() as i64)
                    .unwrap_or(0);

                let track_record = TrackRecord {
                    video_id: track.video_id.clone(),
                    yt_url: Some(format!(
                        "https://www.youtube.com/watch?v={}",
                        track.video_id
                    )),
                    title: track.title.clone(),
                    artist: track.artist.clone(),
                    album: String::new(),
                    duration_ms: track.duration_ms,
                    local_path: Some(local_path.clone()),
                    file_size: Some(file_size),
                    file_mtime_ns: times,
                    status: TrackStatus::Pending, // needs_review
                    metadata_score: Some(confidence),
                    lyrics_status: LyricsStatus::None,
                    last_seen_yt_at: Some(updated_at),
                    last_error: None,
                    updated_at,
                };
                let _ = db.upsert_track(&track_record);

                send_log(
                    tx,
                    LogLevel::Warning,
                    format!(
                        "Por debajo del umbral: {} (score {:.0}%), queda para revisión manual",
                        track.title,
                        confidence * 100.0
                    ),
                );
            }
        }
    }

    Ok(processed)
}

/// Reintenta las pistas con status `failed` de la playlist: las resetea a
/// `Pending` (sin borrar nada) y vuelve a ejecutar la descarga + metadatos.
/// Respeta la señal de cancelación entre pistas.
pub fn retry_failed_downloads(
    db: &Database,
    playlist: &PlaylistRecord,
    remote: &[RemoteTrack],
    yt_dlp: &str,
    cancelled: &AtomicBool,
    tx: &Sender<BackgroundMessage>,
) -> Result<usize, String> {
    let failed: Vec<TrackRecord> = db
        .list_playlist_tracks(playlist.id)
        .map_err(|error| format!("no se pudieron leer las pistas: {error}"))?
        .into_iter()
        .filter(|track| track.status == TrackStatus::Failed)
        .collect();

    if failed.is_empty() {
        send_log(
            tx,
            LogLevel::Info,
            "No hay pistas fallidas para reintentar.".to_string(),
        );
        return Ok(0);
    }

    send_log(
        tx,
        LogLevel::Info,
        format!("Reintentando {} pista(s) fallida(s)…", failed.len()),
    );

    // Resetear a Pending para que `process_new_pending_downloads` las recoja.
    let updated_at = now_unix_ms();
    for track in &failed {
        let mut record = track.clone();
        record.status = TrackStatus::Pending;
        record.last_error = None;
        record.updated_at = updated_at;
        db.upsert_track(&record)
            .map_err(|error| format!("no se pudo resetear la pista {}: {error}", track.video_id))?;
    }

    process_new_pending_downloads(db, playlist, remote, yt_dlp, cancelled, tx)
}

/// Lanza `retry_failed_downloads` en un hilo de fondo.
pub fn spawn_download(
    db_path: PathBuf,
    playlist_id: i64,
    cancelled: Arc<AtomicBool>,
    tx: Sender<BackgroundMessage>,
) {
    thread::spawn(move || {
        let result = (|| -> Result<String, String> {
            let mut db = open_db(&db_path)?;
            let playlist = db
                .get_playlist(playlist_id)
                .map_err(|error| format!("no se pudo leer la playlist: {error}"))?
                .ok_or_else(|| format!("la playlist #{playlist_id} no existe"))?;
            let yt_dlp = get_setting(&db, KEY_YT_DLP)
                .map_err(|error| format!("no se pudo leer la configuración: {error}"))?
                .unwrap_or_default();
            if yt_dlp.is_empty() {
                return Err("yt-dlp no configurado en Ajustes.".to_string());
            }
            // Sin re-fetch de YouTube: se reintenta con los títulos almacenados
            // en la DB (process_new_pending_downloads usa track.title como fallback).
            let remote: Vec<RemoteTrack> = Vec::new();
            let count = retry_failed_downloads(&db, &playlist, &remote, &yt_dlp, &cancelled, &tx)?;
            Ok(format!(
                "Reintento de fallidas completado: {count} pista(s) procesada(s)."
            ))
        })();
        let _ = tx.send(BackgroundMessage::Finished {
            operation: Operation::Download,
            result,
        });
    });
}

/// Descarga los bytes de una imagen desde una URL (cliente bloqueante).
fn download_cover_bytes(client: &reqwest::blocking::Client, url: &str) -> Result<Vec<u8>, String> {
    let response = client
        .get(url)
        .send()
        .map_err(|error| format!("error al descargar portada: {error}"))?;
    if !response.status().is_success() {
        return Err(format!("portada HTTP {}", response.status()));
    }
    response
        .bytes()
        .map_err(|error| format!("error al leer portada: {error}"))
        .map(|bytes| bytes.to_vec())
}

/// Sanitiza un texto para usarlo como nombre de archivo en Windows.
fn sanitize_filename(text: &str) -> String {
    text.chars()
        .map(|c| match c {
            '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*' => '_',
            _ => c,
        })
        .collect()
}

/// Re-escanea metadatos para una pista usando solo título y artista (sin
/// duración ni álbum), puntuando y ordenando los candidatos. Devuelve hasta 5.
pub fn rescan_metadata(
    db: &Database,
    title: &str,
    artist: &str,
    tx: &Sender<BackgroundMessage>,
) -> Result<Vec<MatchCandidate>, String> {
    let rt =
        Runtime::new().map_err(|error| format!("no se pudo iniciar el runtime async: {error}"))?;

    let http = HttpClient::with_timeout(Duration::from_secs(10));
    let mut registry = ProviderRegistry::with_all_providers(http);
    let spotify_venv = get_setting(db, KEY_SPOTIFY_VENV)
        .map_err(|error| format!("no se pudo leer la configuración de Spotify: {error}"))?
        .unwrap_or_default();
    if !spotify_venv.is_empty() {
        let python = python_in_venv(Path::new(&spotify_venv));
        if python.is_file() {
            registry = registry.with_spotify(python.to_string_lossy().into_owned(), "");
        }
    }

    let mut candidates = rt.block_on(registry.search_all(artist, title));
    let file_info = FileInfo::new(title, artist, "", 0);
    score_and_sort(&file_info, &mut candidates);

    Ok(candidates.into_iter().take(5).collect())
}

/// Guarda una edición manual de título/artista/álbum sin tocar el archivo de
/// audio. La pista se mantiene en `Pending` (needs_review).
pub fn apply_manual_edit(
    db: &Database,
    track: &TrackRecord,
    title: String,
    artist: String,
    album: String,
) -> Result<(), String> {
    let mut record = track.clone();
    record.title = title;
    record.artist = artist;
    record.album = album;
    record.updated_at = now_unix_ms();
    db.upsert_track(&record)
        .map_err(|error| format!("no se pudo guardar la edición manual: {error}"))
}

/// Aplica un candidato elegido en la revisión manual: descarga portada, obtiene
/// letras, escribe tags, renombra a `Artista - Título.m4a` y marca `Downloaded`.
pub fn apply_manual_candidate(
    db: &Database,
    track: &TrackRecord,
    pick: &MatchCandidate,
    tx: &Sender<BackgroundMessage>,
) -> Result<(), String> {
    let local_path = track
        .local_path
        .as_deref()
        .ok_or_else(|| format!("la pista {} no tiene ruta local", track.video_id))?;
    let output_dir = Path::new(local_path)
        .parent()
        .ok_or_else(|| format!("no se pudo obtener la carpeta de {}", local_path))?;

    let blocking_client = reqwest::blocking::Client::new();
    let cover_bytes = pick
        .cover_url
        .as_deref()
        .filter(|url| !url.is_empty())
        .and_then(|url| download_cover_bytes(&blocking_client, url).ok());

    let rt =
        Runtime::new().map_err(|error| format!("no se pudo iniciar el runtime async: {error}"))?;
    let http_bl = HttpClient::with_timeout(Duration::from_secs(10));
    let mut betterlyrics = BetterLyricsClient::new(RateLimitedClient::new(
        "betterlyrics",
        http_bl,
        Duration::from_secs(1),
    ));
    let lyrics = rt
        .block_on(betterlyrics.search(&pick.title, &pick.artist))
        .ok()
        .and_then(|lr| {
            if lr.status != LyricsStatus::Missing && !lr.lyrics.is_empty() {
                Some(lr.lyrics)
            } else {
                None
            }
        });

    let updated_at = now_unix_ms();
    apply_candidate_to_track(db, track, pick, cover_bytes, lyrics, tx, updated_at)
}

/// Lanza un re-escaneo de metadatos en un hilo de fondo.
pub fn spawn_rescan_metadata(
    db_path: PathBuf,
    video_id: String,
    title: String,
    artist: String,
    tx: Sender<BackgroundMessage>,
) {
    thread::spawn(move || {
        let result = (|| -> Result<Vec<MatchCandidate>, String> {
            let db = open_db(&db_path)?;
            let _track = db
                .get_track(&video_id)
                .map_err(|error| format!("no se pudo leer la pista: {error}"))?
                .ok_or_else(|| format!("la pista {video_id} no existe"))?;
            rescan_metadata(&db, &title, &artist, &tx)
        })();
        let _ = tx.send(BackgroundMessage::MetadataCandidates { video_id, result });
    });
}

/// Lanza la aplicación de un candidato elegido en un hilo de fondo.
pub fn spawn_apply_candidate(
    db_path: PathBuf,
    video_id: String,
    pick: MatchCandidate,
    tx: Sender<BackgroundMessage>,
) {
    thread::spawn(move || {
        let result = (|| -> Result<String, String> {
            let db = open_db(&db_path)?;
            let track = db
                .get_track(&video_id)
                .map_err(|error| format!("no se pudo leer la pista: {error}"))?
                .ok_or_else(|| format!("la pista {video_id} no existe"))?;
            apply_manual_candidate(&db, &track, &pick, &tx)
                .map(|_| format!("Metadatos aplicados a '{video_id}'."))
        })();
        let _ = tx.send(BackgroundMessage::MetadataApplied { video_id, result });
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
            youtube_url: String::new(),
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

    // ------------------------------------------------------------------
    // Etapa 5: resolución de videoId en entradas locales del .m3u
    // ------------------------------------------------------------------

    fn m3u_entry(path: &str, title: Option<&str>, duration_ms: Option<i64>) -> M3uEntry {
        M3uEntry {
            path_line: path.to_string(),
            path: PathBuf::from(path),
            title: title.map(str::to_string),
            duration_seconds: duration_ms.map(|ms| ms as f64 / 1000.0),
        }
    }

    fn remote_track(video_id: &str, title: &str, duration_ms: Option<i64>) -> RemoteTrack {
        RemoteTrack {
            video_id: video_id.to_string(),
            title: title.to_string(),
            artist: Some("Artista".to_string()),
            duration_ms,
            yt_position: Some(0),
        }
    }

    #[test]
    fn resolve_entries_matches_bracket_video_id() {
        let entries = vec![m3u_entry("Canción [abc123].m4a", None, None)];
        let targets = vec![MatchTarget::from_remote(&remote_track(
            "abc123",
            "Otro Título",
            None,
        ))];

        let resolved = resolve_entries(&entries, &targets);
        assert_eq!(resolved, vec![Some("abc123".to_string())]);
    }

    #[test]
    fn resolve_entries_matches_title_and_duration() {
        let entries = vec![m3u_entry(
            "Canción.m4a",
            Some("Midnight City"),
            Some(244000),
        )];
        let targets = vec![MatchTarget::from_remote(&remote_track(
            "vid1",
            "Midnight City",
            Some(244000),
        ))];

        let resolved = resolve_entries(&entries, &targets);
        assert_eq!(resolved, vec![Some("vid1".to_string())]);
    }

    #[test]
    fn resolve_entries_ambiguous_does_not_resolve() {
        // Dos candidatos con puntuación muy similar: no se resuelve por ambigüedad.
        let entries = vec![m3u_entry("Canción.m4a", Some("Song"), Some(200000))];
        let targets = vec![
            MatchTarget::from_remote(&remote_track("vid_a", "Song", Some(200000))),
            MatchTarget::from_remote(&remote_track("vid_b", "Song", Some(200001))),
        ];

        let resolved = resolve_entries(&entries, &targets);
        assert_eq!(resolved, vec![None]);
    }

    #[test]
    fn resolve_entries_no_title_does_not_resolve() {
        let entries = vec![m3u_entry("archivo.m4a", None, None)];
        let targets = vec![MatchTarget::from_remote(&remote_track(
            "vid1", "Título", None,
        ))];

        let resolved = resolve_entries(&entries, &targets);
        assert_eq!(resolved, vec![None]);
    }

    #[test]
    fn resolve_entries_title_threshold_not_met() {
        let entries = vec![m3u_entry(
            "Canción.m4a",
            Some("Completamente Diferente"),
            None,
        )];
        let targets = vec![MatchTarget::from_remote(&remote_track(
            "vid1", "Canción", None,
        ))];

        let resolved = resolve_entries(&entries, &targets);
        assert_eq!(resolved, vec![None]);
    }

    #[test]
    fn resolve_entries_each_target_used_once() {
        let entries = vec![
            m3u_entry("Tema [abc123].m4a", None, None),
            m3u_entry("Otro.m4a", Some("Tema"), None),
        ];
        let targets = vec![MatchTarget::from_remote(&remote_track(
            "abc123", "Tema", None,
        ))];

        let resolved = resolve_entries(&entries, &targets);
        // El primer entry consume al único target; el segundo se queda sin resolver.
        assert_eq!(resolved, vec![Some("abc123".to_string()), None]);
    }

    // ------------------------------------------------------------------
    // Etapa 6: sanitización de nombres de archivo y umbral de auto-escritura
    // ------------------------------------------------------------------

    #[test]
    fn sanitize_filename_replaces_windows_forbidden_chars() {
        let input = r#"Artista <>"|/?*.txt"#;
        let output = sanitize_filename(input);
        // Ningún carácter prohibido de Windows debe permanecer.
        for c in ['<', '>', '"', '|', '/', '\\', '?', '*', ':'] {
            assert!(!output.contains(c), "carácter '{c}' no sanitizado");
        }
        // La parte no prohibida se conserva.
        assert!(output.starts_with("Artista "));
        assert!(output.ends_with(".txt"));
        // Cada carácter prohibido se convirtió en '_'.
        assert_eq!(output.matches('_').count(), 7);
        assert_eq!(sanitize_filename("Normal Name"), "Normal Name");
        assert_eq!(sanitize_filename(""), "");
    }

    #[test]
    fn auto_write_threshold_is_strictly_above_80() {
        use soniq_core::{auto_write_pick, FileInfo, MatchCandidate, Provider};

        let file = FileInfo::new("Song", "Artist", "Album", 200_000);
        let eligible = MatchCandidate {
            source: Provider::Apple,
            title: "Song".into(),
            artist: "Artist".into(),
            album: "Album".into(),
            cover_url: Some("https://example.test/cover.jpg".into()),
            confidence: Some(0.8001), // 80.01 > 80
            ..MatchCandidate::default()
        };
        let at_threshold = MatchCandidate {
            source: Provider::Apple,
            title: "Song".into(),
            artist: "Artist".into(),
            album: "Album".into(),
            cover_url: Some("https://example.test/cover.jpg".into()),
            confidence: Some(0.80), // exactamente 80, no es > 80
            ..MatchCandidate::default()
        };
        let below = MatchCandidate {
            source: Provider::Apple,
            title: "Song".into(),
            artist: "Artist".into(),
            album: "Album".into(),
            cover_url: Some("https://example.test/cover.jpg".into()),
            confidence: Some(0.79), // 79 < 80
            ..MatchCandidate::default()
        };

        // Lista ya ordenada (mejor primero): auto_write_pick elige el primero elegible.
        let mut candidates = vec![eligible.clone(), at_threshold.clone(), below.clone()];
        assert_eq!(auto_write_pick(&candidates), Some(&eligible));

        // Solo el que supera estrictamente 80 es elegible individualmente.
        assert!(soniq_core::is_auto_write_eligible(&eligible));
        assert!(!soniq_core::is_auto_write_eligible(&at_threshold));
        assert!(!soniq_core::is_auto_write_eligible(&below));
    }

    #[test]
    fn load_match_threshold_defaults_to_80() {
        // No hay DB real aquí; se valida la constante y el clamp.
        assert_eq!(crate::state::DEFAULT_MATCH_THRESHOLD, 80);
        assert_eq!(crate::state::KEY_MATCH_THRESHOLD, "app.match_threshold");
    }

    // ------------------------------------------------------------------
    // Etapa 7: revisión manual de metadatos
    // ------------------------------------------------------------------

    #[test]
    fn apply_manual_edit_updates_fields_without_changing_status() {
        let db = Database::open_in_memory().unwrap();
        let track = TrackRecord::pending("vid1", "Título original");
        db.upsert_track(&track).unwrap();

        let result = apply_manual_edit(
            &db,
            &track,
            "Nuevo Título".into(),
            "Nuevo Artista".into(),
            "Nuevo Álbum".into(),
        );
        assert!(result.is_ok());

        let updated = db.get_track("vid1").unwrap().unwrap();
        assert_eq!(updated.title, "Nuevo Título");
        assert_eq!(updated.artist, "Nuevo Artista");
        assert_eq!(updated.album, "Nuevo Álbum");
        // Sigue en Pending (needs_review): no se escribe ni se renombra nada.
        assert_eq!(updated.status, TrackStatus::Pending);
    }

    #[test]
    fn rescan_top5_limits_candidates_and_keeps_order() {
        use soniq_core::{score_and_sort, FileInfo, MatchCandidate, Provider};

        let file = FileInfo::new("Song", "Artist", "", 0);
        let mut candidates: Vec<MatchCandidate> = (0..10)
            .map(|i| MatchCandidate {
                source: Provider::Apple,
                title: format!("Song {i}"),
                artist: "Artist".into(),
                album: "".into(),
                cover_url: Some(format!("https://example.test/{i}.jpg")),
                confidence: Some(0.95 - (i as f64) * 0.05),
                ..MatchCandidate::default()
            })
            .collect();

        score_and_sort(&file, &mut candidates);
        let top5: Vec<_> = candidates.into_iter().take(5).collect();

        assert_eq!(top5.len(), 5);
        // Orden descendente de confianza.
        for pair in top5.windows(2) {
            assert!(
                pair[0].confidence_or_zero() >= pair[1].confidence_or_zero(),
                "candidatos no ordenados"
            );
        }
        // El mejor es el primero (score 0.95).
        assert_eq!(top5[0].title, "Song 0");
    }

    // ------------------------------------------------------------------
    // Etapa 8: reintentos con backoff/jitter
    // ------------------------------------------------------------------

    #[test]
    fn is_retryable_download_error_reconoce_errores_transitorios() {
        assert!(is_retryable_download_error(
            "timeout de yt-dlp después de 300 s"
        ));
        assert!(is_retryable_download_error(
            "error de proceso yt-dlp: connection reset by peer"
        ));
        assert!(is_retryable_download_error(
            "error de proceso yt-dlp: connection refused"
        ));
        assert!(is_retryable_download_error(
            "error de proceso yt-dlp: network error"
        ));
        assert!(is_retryable_download_error("código de salida 503"));
        assert!(is_retryable_download_error("código de salida 502"));
        assert!(is_retryable_download_error("código de salida 504"));
        assert!(is_retryable_download_error("etimedout"));
        assert!(is_retryable_download_error("temporarily unavailable"));
    }

    #[test]
    fn is_retryable_download_error_no_reintenta_errores_permanentes() {
        assert!(!is_retryable_download_error("video unavailable"));
        assert!(!is_retryable_download_error("video private"));
        assert!(!is_retryable_download_error("video removed"));
        assert!(!is_retryable_download_error("error 403 forbidden"));
        assert!(!is_retryable_download_error("error 401 unauthorized"));
        assert!(!is_retryable_download_error("copyright claim"));
        assert!(!is_retryable_download_error("geo-blocked"));
        assert!(!is_retryable_download_error("cookies required"));
        assert!(!is_retryable_download_error("sign in to confirm"));
    }

    #[test]
    fn is_retryable_download_error_desconocido_se_trata_como_retryable() {
        assert!(is_retryable_download_error("error desconocido raro"));
        assert!(is_retryable_download_error(""));
    }
}
