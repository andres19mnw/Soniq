//! `soniq-app` — interfaz nativa de escritorio de Soniq sobre GPUI.
//!
//! Sin WebView, sin backend HTTP local y sin ventanas de consola: la UI se
//! dibuja directamente con GPUI (DirectX 11 en Windows) y las operaciones
//! largas se ejecutan en hilos de sistema, reportando su salida a `Logs`.
//!
//! Zonas:
//! - sidebar colapsable (botón o `Ctrl+B`) con `Playlists`, `Importar`, `Logs` y `Ajustes`;
//! - área central con las cuatro vistas;
//! - inspector derecho colapsable con metadatos reales de playlist y pista;
//! - pie del sidebar con la base de datos `soniq.db` y el estado global.

pub mod download_ui;
pub mod downloads;
mod icons;
mod input;
pub mod inspect_ui;
pub mod metadata_queue;
pub mod metadata_ui;
mod net;
pub mod playlist_ui;
mod settings_persist;
pub mod state;
mod theme;

pub use icons::Assets;
pub use input::TextInput;
pub use net::ReqwestHttpClient;

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::downloads::FolderItem;
use crate::metadata_queue::{FileSortBy, MetadataQueue, ProviderSearchProgress, SortDir};
use soniq_metadata::{AudioFileEntry, LocalMetadata};

use gpui::{
    actions, div, img, prelude::*, px, svg, AnyElement, App, ClickEvent, Context, Div, Entity,
    FontWeight, Hsla, Image, ImageFormat, ImageSource, InteractiveElement, IntoElement, KeyBinding,
    ObjectFit, ParentElement, Render, ScrollHandle, SharedString, Stateful, Styled, Window,
};
use soniq_core::{MatchCandidate, TrackStatus};
use soniq_downloader::{DownloadJobManager, DownloadJobSnapshot, PlaylistInfo, SearchResult};
use soniq_m3u::M3uEntry;
use soniq_storage::{
    load_app_settings, load_download_settings, load_metadata_settings, load_playlist_settings,
    AppSettingsDto, Database, DownloadHistoryEntry, DownloadSettings, MetadataSettings,
    PlaylistSettings, TrackRecord, KEY_COOKIES_CONFIGURED_AT, KEY_COOKIES_TXT,
};

use state::{
    label_for_track_status, load_playlist_summaries, load_tracks, now_clock, spawn_apply_candidate,
    spawn_approve, spawn_download, spawn_fetch_sync, spawn_import, spawn_modal_lyrics_refetch,
    spawn_rescan_metadata, spawn_sync, spawn_update_deps, tone_for_log_level,
    tone_for_track_status, BackgroundMessage, LogEntry, LogLevel, Operation, PlaylistSummary, Tone,
    View,
};

actions!(soniq_modal, [DismissPendingModal, DismissConfirmModal, ToggleSidebar]);

/// Registra los atajos de teclado globales de la app.
pub fn register_keybindings(cx: &mut App) {
    input::register_keybindings(cx);
    cx.bind_keys([
        KeyBinding::new("escape", DismissPendingModal, None),
        KeyBinding::new("escape", DismissConfirmModal, None),
        KeyBinding::new("ctrl-b", ToggleSidebar, None),
        KeyBinding::new("cmd-b", ToggleSidebar, None),
    ]);
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TrackFilter {
    All,
    Pending,
    Downloaded,
    Missing,
    Failed,
}

impl TrackFilter {
    fn label(self) -> &'static str {
        match self {
            TrackFilter::All => "Todas",
            TrackFilter::Pending => "Pendientes",
            TrackFilter::Downloaded => "Descargadas",
            TrackFilter::Missing => "Missing",
            TrackFilter::Failed => "Fallidas",
        }
    }

    fn matches(self, status: TrackStatus) -> bool {
        match self {
            TrackFilter::All => true,
            TrackFilter::Pending => status == TrackStatus::Pending,
            TrackFilter::Downloaded => status == TrackStatus::Downloaded,
            TrackFilter::Missing => status == TrackStatus::Missing,
            TrackFilter::Failed => status == TrackStatus::Failed,
        }
    }
}

struct SaveFeedback {
    ok: bool,
    message: String,
    at: Instant,
}

/// Acción destructiva que espera confirmación en un modal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConfirmAction {
    ResetSettings,
}

/// C8 (Y9): copia de los campos del modal de revisión para restaurarlos al
/// pulsar "Ninguno – editar manualmente".
#[derive(Debug, Clone, Default)]
struct PendingModalSnapshot {
    title: String,
    artist: String,
    album: String,
    album_artist: String,
    genre: String,
    year: String,
    track_number: String,
    disc_number: String,
    cover_url: String,
    lyrics: String,
    clear_cover: bool,
}

/// Estado completo de la ventana de Soniq.
pub struct SoniqApp {
    db_path: PathBuf,
    view: View,
    playlists: Vec<PlaylistSummary>,
    selected_playlist_id: Option<i64>,
    tracks: Vec<TrackRecord>,
    selected_track_id: Option<String>,
    track_filter: TrackFilter,
    inspector_open: bool,
    sidebar_open: bool,
    logs: Vec<LogEntry>,
    settings: AppSettingsDto,
    yt_dlp_input: Entity<TextInput>,
    ffmpeg_input: Entity<TextInput>,
    cookies_input: Entity<TextInput>,
    spotify_input: Entity<TextInput>,
    import_dir_input: Entity<TextInput>,
    remote_input: Entity<TextInput>,
    youtube_input: Entity<TextInput>,
    match_threshold_input: Entity<TextInput>,
    /// Valor en memoria del umbral de coincidencia (0-100), sincronizado con
    /// `match_threshold_input` y persistido en `soniq.db`.
    match_threshold: i64,
    /// Formulario «Nueva playlist» (oculto por defecto).
    new_playlist_open: bool,
    new_playlist_title: Entity<TextInput>,
    new_playlist_url: Entity<TextInput>,
    new_playlist_folder: Entity<TextInput>,
    new_playlist_m3u: Entity<TextInput>,
    remote_open: bool,
    busy: Option<Operation>,
    update_deps_result: Option<(bool, String)>,
    save_feedback: Option<SaveFeedback>,
    tx: Sender<BackgroundMessage>,
    log_scroll: ScrollHandle,
    inspector_scroll: ScrollHandle,
    tracks_scroll: ScrollHandle,
    settings_scroll: ScrollHandle,
    /// Campos de edición manual de la pista seleccionada (Inspector).
    inspector_edit_title: Entity<TextInput>,
    inspector_edit_artist: Entity<TextInput>,
    inspector_edit_album: Entity<TextInput>,
    /// Candidatos del último re-escaneo (top-5) y a qué pista pertenecen.
    inspector_candidates: Option<Vec<MatchCandidate>>,
    inspector_candidate_video_id: Option<String>,
    /// Proveedor del candidato aplicado a la pista seleccionada (si existe).
    inspector_provider: Option<String>,
    /// Diálogo de metadatos de una pista pendiente (estilo YouTube Downloader).
    pending_modal_track: Option<String>,
    pending_modal_title: Entity<TextInput>,
    pending_modal_artist: Entity<TextInput>,
    pending_modal_album: Entity<TextInput>,
    pending_modal_album_artist: Entity<TextInput>,
    pending_modal_genre: Entity<TextInput>,
    pending_modal_year: Entity<TextInput>,
    pending_modal_track_number: Entity<TextInput>,
    pending_modal_disc_number: Entity<TextInput>,
    pending_modal_cover_url: Entity<TextInput>,
    pending_modal_lyrics: Entity<input::TextArea>,
    /// C4 (Y9): evita que la lectura local tardía pise lo que el usuario
    /// escribió antes de que llegara `PendingModalLocalRead`.
    pending_modal_user_edited: bool,
    /// C8 (Y9): copia de los campos del modal para restaurarlos al pulsar
    /// "Ninguno – editar manualmente" (se toma al abrir y al seleccionar
    /// candidato).
    pending_modal_snapshot: Option<PendingModalSnapshot>,
    /// C2b (Y9): el usuario pidió quitar la portada embebida al guardar.
    pending_modal_clear_cover: bool,
    pending_modal_candidates: Option<Vec<MatchCandidate>>,
    pending_modal_candidate_video_id: Option<String>,
    pending_modal_selected_candidate: Option<usize>,
    pending_modal_error: Option<String>,
    pending_modal_scroll: ScrollHandle,
    /// Lectura local de tags/portada del archivo actual (modal de revisión).
    pending_modal_local: Option<LocalMetadata>,
    /// Señal de cancelación para la descarga en curso (una sola corrida a la vez).
    download_cancelled: Option<Arc<AtomicBool>>,
    /// Modal de confirmación para acciones destructivas (p. ej. restablecer
    /// ajustes). `None` = cerrado; `Some` = abierto con la acción a confirmar.
    confirm_action: Option<ConfirmAction>,
    /// Gestor compartido de jobs de descarga (Buscar/Playlist/Descargas).
    #[allow(dead_code)]
    download_manager: Arc<DownloadJobManager>,
    /// Últimas instantáneas de jobs de descarga recibidas del gestor.
    download_jobs_snapshots: HashMap<String, DownloadJobSnapshot>,
    /// Historial persistente de descargas (más reciente primero).
    download_history: Vec<DownloadHistoryEntry>,
    // --- Búsqueda y descargas (Etapa Y3) ---
    search_input: Entity<TextInput>,
    search_loading: bool,
    search_error: Option<String>,
    search_results: Option<Vec<SearchResult>>,
    search_pending_query: Option<String>,
    search_history: Vec<String>,
    search_download_target: Option<SearchResult>,
    search_scroll: ScrollHandle,
    download_opt_quality: String,
    download_opt_container: String,
    download_opt_embed_thumbnail: bool,
    download_opt_embed_metadata: bool,
    download_output_dir_input: Entity<TextInput>,
    download_recent_folders: Vec<String>,
    folder_browser_open: bool,
    folder_browser_path: String,
    folder_browser_parent: Option<String>,
    folder_browser_folders: Vec<downloads::FolderItem>,
    folder_browser_error: Option<String>,
    downloads_scroll: ScrollHandle,
    // --- Vista Playlist (Etapa Y4) ---
    playlist_input: Entity<TextInput>,
    playlist_loading: bool,
    playlist_error: Option<String>,
    playlist_pending_url: Option<String>,
    playlist_info: Option<PlaylistInfo>,
    playlist_history: Vec<String>,
    playlist_selected: HashSet<usize>,
    playlist_page: usize,
    playlist_page_size: u32,
    playlist_page_size_input: Entity<TextInput>,
    playlist_range_start_input: Entity<TextInput>,
    playlist_range_end_input: Entity<TextInput>,
    playlist_dragging: bool,
    playlist_drag_selecting: bool,
    playlist_drag_last: Option<usize>,
    playlist_download_pending: Option<download_ui::PlaylistDownloadPending>,
    playlist_settings: PlaylistSettings,
    playlist_opt_quality: String,
    playlist_opt_container: String,
    playlist_opt_embed_thumbnail: bool,
    playlist_opt_embed_metadata: bool,
    playlist_scroll: ScrollHandle,
    /// Scroll de la lista de archivos de la vista Metadata (auto-scroll al
    /// seleccionar con arrastre).
    metadata_list_scroll: ScrollHandle,
    // --- Vista Metadata (Etapa Y6) ---
    metadata_folder_input: Entity<TextInput>,
    metadata_scan_loading: bool,
    metadata_scan_path: String,
    metadata_scan_error: Option<String>,
    metadata_files: Vec<AudioFileEntry>,
    metadata_queue: MetadataQueue,
    metadata_page: usize,
    metadata_page_size: u32,
    metadata_page_size_input: Entity<TextInput>,
    metadata_settings: MetadataSettings,
    metadata_folder_browser_open: bool,
    metadata_folder_browser_path: String,
    metadata_folder_browser_parent: Option<String>,
    metadata_folder_browser_folders: Vec<FolderItem>,
    metadata_folder_browser_error: Option<String>,
    metadata_m3u_input: Entity<TextInput>,
    metadata_m3u_entries: Vec<M3uEntry>,
    metadata_m3u_name: Option<String>,
    metadata_query: String,
    metadata_query_input: Entity<TextInput>,
    metadata_sort_by: FileSortBy,
    metadata_sort_dir: SortDir,
    metadata_selected: HashSet<usize>,
    metadata_ordered_selection: Vec<usize>,
    metadata_display_order: Option<Vec<usize>>,
    metadata_reorder_enabled: bool,
    metadata_expanded: bool,
    metadata_drag_active: bool,
    metadata_drag_selecting: bool,
    metadata_drag_last: Option<usize>,
    /// Posición Y (px) del cursor mientras se arrastra, actualizada por los
    /// `on_mouse_move` de las filas y el contenedor scrolleable. Se usa para
    /// el auto-scroll al acercarse a los bordes de la lista.
    metadata_drag_mouse_y: Option<f32>,
    /// Posición Y donde inició el arrastre; el auto-scroll no arranca hasta que
    /// el puntero se mueve lo suficiente (un clic mantenido no debe scrollear).
    metadata_drag_origin_y: Option<f32>,
    metadata_autoscroll_generation: u64,
    metadata_reorder_from: Option<usize>,
    metadata_reorder_over: Option<usize>,
    metadata_recent_folders: Vec<String>,
    metadata_form_title: Entity<TextInput>,
    metadata_form_artist: Entity<TextInput>,
    metadata_form_album: Entity<TextInput>,
    metadata_form_album_artist: Entity<TextInput>,
    metadata_form_genre: Entity<TextInput>,
    metadata_form_year: Entity<TextInput>,
    metadata_form_track: Entity<TextInput>,
    metadata_form_disc: Entity<TextInput>,
    metadata_form_cover_url: Entity<TextInput>,
    metadata_form_lyrics: Entity<input::TextArea>,
    metadata_clear_cover: bool,
    metadata_spotify_input: Entity<TextInput>,
    metadata_expanded_candidate: Option<usize>,
    metadata_prepare_loading: bool,
    metadata_direct_writing: Option<usize>,
    metadata_write_loading: bool,
    metadata_write_error: Option<String>,
    metadata_deezer_loading: bool,
    metadata_spotify_loading: bool,
    metadata_lyrics_loading: bool,
    metadata_auto_writing: bool,
    metadata_auto_write_error: Option<String>,
    metadata_order_applying: Option<&'static str>,
    metadata_prefetch_in_flight: HashSet<PathBuf>,
    metadata_query_sub: Option<gpui::Subscription>,
    /// Observadores de los campos del editor de Metadata: mantienen en vivo
    /// el contador de campos completados, los indicadores de modificado y la
    /// vista previa de la portada al teclear.
    metadata_form_subs: Vec<gpui::Subscription>,
    // --- Vista Inspect (Etapa Y7) ---
    inspect_folder_input: Entity<TextInput>,
    inspect_scan_loading: bool,
    inspect_scan_error: Option<String>,
    inspect_files: Vec<AudioFileEntry>,
    inspect_page: usize,
    inspect_page_size: u32,
    inspect_page_size_input: Entity<TextInput>,
    inspect_folder_browser_open: bool,
    inspect_folder_browser_path: String,
    inspect_folder_browser_parent: Option<String>,
    inspect_folder_browser_folders: Vec<FolderItem>,
    inspect_folder_browser_error: Option<String>,
    inspect_recent_folders: Vec<String>,
    inspect_m3u_input: Entity<TextInput>,
    inspect_m3u_entries: Vec<M3uEntry>,
    inspect_query: String,
    inspect_query_input: Entity<TextInput>,
    inspect_query_sub: Option<gpui::Subscription>,
    inspect_sort_by: FileSortBy,
    inspect_sort_dir: SortDir,
    inspect_selected_index: Option<usize>,
    inspect_selected: HashSet<usize>,
    inspect_ordered_selection: Vec<usize>,
    inspect_drag_selecting: bool,
    inspect_drag_last: Option<usize>,
    inspect_local: Option<LocalMetadata>,
    inspect_local_error: Option<String>,
    inspect_local_loading: bool,
    // Inspect: lista a la Metadata (scroll, arrastre, auto-scroll, reordenar).
    inspect_scan_path: String,
    inspect_list_scroll: ScrollHandle,
    inspect_expanded: bool,
    inspect_display_order: Option<Vec<usize>>,
    inspect_reorder_enabled: bool,
    inspect_drag_active: bool,
    inspect_drag_mouse_y: Option<f32>,
    inspect_drag_origin_y: Option<f32>,
    inspect_autoscroll_generation: u64,
    inspect_reorder_from: Option<usize>,
    inspect_reorder_over: Option<usize>,
    inspect_m3u_name: Option<String>,
    // Inspect: pantalla de revisión a pantalla completa (solo lectura), con el
    // mismo flujo canción por canción que la cola de procesamiento de Metadata.
    inspect_reviewing: bool,
    inspect_review_order: Vec<usize>,
    inspect_review_pos: usize,
    download_settings: DownloadSettings,
    // --- Vista Ajustes (Etapa Y8) ---
    cookies_status: String,
    cookies_configured_at: Option<String>,
    yt_dlp_version: Option<String>,
    yt_dlp_latest_version: Option<String>,
    yt_dlp_checking: bool,
    yt_dlp_update_available: bool,
    // Preferencias editables de Ajustes (Etapa Y8).
    settings_download_embed_thumbnail: bool,
    settings_download_embed_metadata: bool,
    settings_playlist_embed_thumbnail: bool,
    settings_playlist_embed_metadata: bool,
    settings_playlist_skip_existing: bool,
    settings_metadata_prefetch_lyrics: bool,
    settings_metadata_auto_write_enabled: bool,
    // Entradas de preferencias de Ajustes (Etapa Y8).
    settings_download_quality_input: Entity<TextInput>,
    settings_download_container_input: Entity<TextInput>,
    settings_playlist_quality_input: Entity<TextInput>,
    settings_playlist_container_input: Entity<TextInput>,
    settings_playlist_retries_input: Entity<TextInput>,
    settings_metadata_auto_write_threshold_input: Entity<TextInput>,
}

impl SoniqApp {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let db_path = AppSettingsDto::default().db_path();
        let mut logs: Vec<LogEntry> = Vec::new();
        let mut startup_log = |level: LogLevel, message: String| {
            logs.push(LogEntry {
                time: now_clock(),
                level,
                message,
            });
        };

        startup_log(
            LogLevel::Info,
            format!("Soniq iniciado · DB: {}", db_path.display()),
        );

        let mut settings = AppSettingsDto::default();
        let mut cookies_configured_at: Option<String> = None;
        let mut playlists: Vec<PlaylistSummary> = Vec::new();
        let mut tracks: Vec<TrackRecord> = Vec::new();
        let mut selected_playlist_id: Option<i64> = None;
        let mut match_threshold = state::DEFAULT_MATCH_THRESHOLD;
        let mut download_settings = DownloadSettings::default();
        let mut playlist_settings = PlaylistSettings::default();
        let mut metadata_settings = MetadataSettings::default();
        let mut search_history: Vec<String> = Vec::new();
        let mut download_recent_folders: Vec<String> = Vec::new();
        let mut playlist_history: Vec<String> = Vec::new();

        match Database::open(&db_path) {
            Ok(db) => {
                // Zoom de interfaz: se aplica antes del primer render para que
                // la ventana abra ya con la tipografía elegida.
                theme::set_ui_scale_percent(state::load_ui_scale(&db));
                match load_app_settings(&db) {
                    Ok(loaded) => settings = loaded,
                    Err(error) => startup_log(
                        LogLevel::Error,
                        format!("No se pudieron cargar los ajustes: {error}"),
                    ),
                }
                cookies_configured_at = soniq_storage::get_setting(&db, KEY_COOKIES_CONFIGURED_AT)
                    .ok()
                    .flatten()
                    .filter(|value| !value.trim().is_empty());
                match load_download_settings(&db) {
                    Ok(loaded) => download_settings = loaded,
                    Err(error) => startup_log(
                        LogLevel::Warning,
                        format!("No se pudieron cargar los ajustes de descarga: {error}"),
                    ),
                }
                match load_playlist_settings(&db) {
                    Ok(loaded) => playlist_settings = loaded,
                    Err(error) => startup_log(
                        LogLevel::Warning,
                        format!("No se pudieron cargar los ajustes de playlist: {error}"),
                    ),
                }
                match load_metadata_settings(&db) {
                    Ok(loaded) => metadata_settings = loaded,
                    Err(error) => startup_log(
                        LogLevel::Warning,
                        format!("No se pudieron cargar los ajustes de metadata: {error}"),
                    ),
                }
                search_history =
                    downloads::list_recent(&db_path, downloads::HISTORY_SEARCH).unwrap_or_default();
                download_recent_folders =
                    downloads::list_recent(&db_path, downloads::HISTORY_FOLDER_DOWNLOADS)
                        .unwrap_or_default();
                playlist_history =
                    downloads::list_recent(&db_path, downloads::HISTORY_PLAYLIST_URL)
                        .unwrap_or_default();
                match state::load_match_threshold(&db) {
                    Ok(threshold) => match_threshold = threshold,
                    Err(error) => startup_log(LogLevel::Warning, error),
                }
                match load_playlist_summaries(&db) {
                    Ok(summaries) => {
                        playlists = summaries;
                        if let Some(first) = playlists.first() {
                            selected_playlist_id = Some(first.record.id);
                            match load_tracks(&db, first.record.id) {
                                Ok(loaded_tracks) => tracks = loaded_tracks,
                                Err(error) => startup_log(LogLevel::Error, error),
                            }
                        }
                        startup_log(
                            LogLevel::Info,
                            format!("{} playlist(s) cargada(s) desde soniq.db.", playlists.len()),
                        );
                    }
                    Err(error) => startup_log(LogLevel::Error, error),
                }
            }
            Err(error) => startup_log(
                LogLevel::Error,
                format!("No se pudo abrir {}: {error}", db_path.display()),
            ),
        }

        // Estado de las cookies de YouTube.
        let cookies_status = if settings.cookies_txt.trim().is_empty() {
            "No configurado".to_string()
        } else if Path::new(&settings.cookies_txt).is_file() {
            "Configurado".to_string()
        } else {
            "Archivo no encontrado".to_string()
        };

        let yt_initial = settings.yt_dlp.clone();
        let ffmpeg_initial = settings.ffmpeg.clone();
        let cookies_initial = settings.cookies_txt.clone();
        let spotify_initial = settings.spotify_venv.clone();
        let current_dir = std::env::current_dir()
            .unwrap_or_default()
            .to_string_lossy()
            .to_string();

        let yt_dlp_input =
            cx.new(|cx| TextInput::new("yt-dlp o ruta al ejecutable", yt_initial, cx));
        let ffmpeg_input =
            cx.new(|cx| TextInput::new("ffmpeg o ruta al ejecutable", ffmpeg_initial, cx));
        let cookies_input =
            cx.new(|cx| TextInput::new("ruta al archivo cookies.txt", cookies_initial, cx));
        let spotify_input =
            cx.new(|cx| TextInput::new("directorio del entorno uv/venv", spotify_initial, cx));
        let match_threshold_input = cx.new(|cx| {
            TextInput::new(
                "umbral de coincidencia (0-100, default 80)",
                match_threshold.to_string(),
                cx,
            )
        });
        let inspector_edit_title = cx.new(|cx| TextInput::new("título", String::new(), cx));
        let inspector_edit_artist = cx.new(|cx| TextInput::new("artista", String::new(), cx));
        let inspector_edit_album = cx.new(|cx| TextInput::new("álbum", String::new(), cx));
        let pending_modal_title = cx.new(|cx| TextInput::new("título", String::new(), cx));
        let pending_modal_artist = cx.new(|cx| TextInput::new("artista", String::new(), cx));
        let pending_modal_album = cx.new(|cx| TextInput::new("álbum", String::new(), cx));
        let pending_modal_album_artist = cx.new(|cx| TextInput::new("album_artist", String::new(), cx));
        let pending_modal_genre = cx.new(|cx| TextInput::new("género", String::new(), cx));
        let pending_modal_year = cx.new(|cx| TextInput::new("año", String::new(), cx));
        let pending_modal_track_number = cx.new(|cx| TextInput::new("track", String::new(), cx));
        let pending_modal_disc_number = cx.new(|cx| TextInput::new("disc", String::new(), cx));
        let pending_modal_cover_url = cx.new(|cx| TextInput::new("URL de portada", String::new(), cx));
        let pending_modal_lyrics =
            cx.new(|cx| input::TextArea::new("letras (LRC)…", String::new(), cx));
        let import_dir_input = cx.new(|cx| {
            TextInput::new(
                "directorio con config.json, recientes.json, metadata_cache.json y .m3u",
                current_dir,
                cx,
            )
        });
        let remote_input = cx.new(|cx| {
            TextInput::new(
                r#"[]  ·  array JSON: [{"video_id":"...","title":"..."}]"#,
                "",
                cx,
            )
        });
        let youtube_initial = playlists
            .iter()
            .find(|summary| Some(summary.record.id) == selected_playlist_id)
            .map(|summary| summary.youtube_url.clone())
            .unwrap_or_default();
        let youtube_input = cx.new(|cx| {
            TextInput::new(
                "https://www.youtube.com/playlist?list=...",
                youtube_initial,
                cx,
            )
        });
        let new_playlist_title =
            cx.new(|cx| TextInput::new("nombre de la playlist", String::new(), cx));
        let new_playlist_url = cx.new(|cx| {
            TextInput::new(
                "https://www.youtube.com/playlist?list=...",
                String::new(),
                cx,
            )
        });
        let new_playlist_folder = cx.new(|cx| {
            TextInput::new(
                "carpeta de descarga (vacío = Música/Soniq/<título>)",
                String::new(),
                cx,
            )
        });
        let new_playlist_m3u = cx.new(|cx| {
            TextInput::new(
                "archivo .m3u (vacío = <carpeta>/<título>.m3u)",
                String::new(),
                cx,
            )
        });
        let search_input = cx.new(|cx| {
            TextInput::new(
                "Buscar canciones, artistas o pega una URL de YouTube",
                String::new(),
                cx,
            )
        });
        let default_download_dir = download_recent_folders.first().cloned().unwrap_or_else(|| {
            std::env::current_dir()
                .unwrap_or_default()
                .join("Descargas")
                .to_string_lossy()
                .into_owned()
        });
        let download_output_dir_input =
            cx.new(|cx| TextInput::new("carpeta de descarga", default_download_dir, cx));
        let playlist_input = cx.new(|cx| {
            TextInput::new(
                "https://www.youtube.com/playlist?list=...",
                String::new(),
                cx,
            )
        });
        let playlist_page_size_input = cx
            .new(|cx| TextInput::new("10-1000", playlist_settings.tracks_per_page.to_string(), cx));
        let playlist_range_start_input = cx.new(|cx| TextInput::new("Inicio", String::new(), cx));
        let metadata_folder_input = cx.new(|cx| TextInput::new("carpeta de audio", String::new(), cx));
        let metadata_page_size_input = cx.new(|cx| {
            TextInput::new(
                "25-1000",
                metadata_settings.files_per_page.to_string(),
                cx,
            )
        });
        let metadata_m3u_input = cx.new(|cx| TextInput::new("ruta al archivo .m3u", String::new(), cx));
        let metadata_query_input =
            cx.new(|cx| TextInput::new("Buscar archivos por título…", String::new(), cx));
        let metadata_form_title = cx.new(|cx| TextInput::new("Título", String::new(), cx));
        let metadata_form_artist = cx.new(|cx| TextInput::new("Artista", String::new(), cx));
        let metadata_form_album = cx.new(|cx| TextInput::new("Álbum", String::new(), cx));
        let metadata_form_album_artist =
            cx.new(|cx| TextInput::new("Álbum artista", String::new(), cx));
        let metadata_form_genre = cx.new(|cx| TextInput::new("Género", String::new(), cx));
        let metadata_form_year = cx.new(|cx| TextInput::new("Año", String::new(), cx));
        let metadata_form_track = cx.new(|cx| TextInput::new("Track", String::new(), cx));
        let metadata_form_disc = cx.new(|cx| TextInput::new("Disc", String::new(), cx));
        let metadata_form_cover_url =
            cx.new(|cx| TextInput::new("https://example.com/cover.jpg", String::new(), cx));
        let metadata_form_lyrics = cx.new(|cx| {
            input::TextArea::new("Letras sincronizadas (LRC)…", String::new(), cx)
                .with_fill_height()
        });
        let metadata_spotify_input = cx.new(|cx| {
            TextInput::new("ID o URL de pista de Spotify", String::new(), cx)
        });
        let metadata_recent_folders =
            downloads::list_recent(&db_path, downloads::HISTORY_FOLDER_METADATA)
                .unwrap_or_default();
        let inspect_folder_input = cx.new(|cx| TextInput::new("carpeta de audio", String::new(), cx));
        let inspect_page_size_default = metadata_settings.files_per_page;
        let inspect_page_size_input = cx.new(|cx| {
            TextInput::new("25-1000", inspect_page_size_default.to_string(), cx)
        });
        let inspect_m3u_input = cx.new(|cx| TextInput::new("ruta al archivo .m3u", String::new(), cx));
        let inspect_query_input = cx.new(|cx| TextInput::new("buscar por nombre", String::new(), cx));
        // Inspect comparte el historial de carpetas con Metadata para acceder
        // rápido a las mismas rutas.
        let inspect_recent_folders =
            downloads::list_recent(&db_path, downloads::HISTORY_FOLDER_METADATA)
                .unwrap_or_default();
        // Entradas de preferencias de Ajustes (Etapa Y8).
        let settings_download_quality_input = cx.new(|cx| {
            TextInput::new("calidad (best/high/medium/low)", download_settings.quality.clone(), cx)
        });
        let settings_download_container_input = cx.new(|cx| {
            TextInput::new("formato (auto/m4a/opus/original)", download_settings.container.clone(), cx)
        });
        let settings_playlist_quality_input = cx.new(|cx| {
            TextInput::new("calidad (best/high/medium/low)", playlist_settings.quality.clone(), cx)
        });
        let settings_playlist_container_input = cx.new(|cx| {
            TextInput::new("formato (auto/m4a/opus/original)", playlist_settings.container.clone(), cx)
        });
        let settings_playlist_retries_input = cx.new(|cx| {
            TextInput::new("reintentos (0-5)", playlist_settings.retries.to_string(), cx)
        });
        let settings_metadata_auto_write_threshold_input = cx.new(|cx| {
            TextInput::new("umbral auto-write (0-100)", metadata_settings.auto_write_threshold.to_string(), cx)
        });
        let playlist_range_end_input = cx.new(|cx| TextInput::new("Fin", String::new(), cx));
        let playlist_page_size = playlist_settings.tracks_per_page;
        let download_opt_quality = download_settings.quality.clone();
        let download_opt_container = download_settings.container.clone();
        let download_opt_embed_thumbnail = download_settings.embed_thumbnail;
        let download_opt_embed_metadata = download_settings.embed_metadata;

        let (tx, rx) = mpsc::channel::<BackgroundMessage>();

        let job_tx = tx.clone();
        let download_manager = Arc::new(DownloadJobManager::new(move |snapshot| {
            let _ = job_tx.send(BackgroundMessage::DownloadJob(snapshot));
        }));
        let download_history = downloads::load_history(&db_path)
            .map_err(|error| startup_log(LogLevel::Warning, error))
            .unwrap_or_default();

        // Escape cierra el diálogo de metadatos pendientes. Se registra como
        // listener global de la app para que funcione aunque no haya foco.
        let weak_self = cx.weak_entity();
        App::on_action(cx, move |_: &DismissPendingModal, cx: &mut App| {
            if let Some(entity) = weak_self.upgrade() {
                entity.update(cx, |app, cx| {
                    if app.pending_modal_track.is_some() {
                        app.close_pending_modal(cx);
                    } else if app.confirm_action.is_some() {
                        app.close_confirm_modal(cx);
                    } else if app.metadata_folder_browser_open {
                        app.close_metadata_folder_browser(cx);
                    } else if app.inspect_folder_browser_open {
                        app.close_inspect_folder_browser(cx);
                    } else if app.folder_browser_open {
                        app.close_folder_browser(cx);
                    }
                });
            }
        });

        let weak_self = cx.weak_entity();
        App::on_action(cx, move |_: &ToggleSidebar, cx: &mut App| {
            if let Some(entity) = weak_self.upgrade() {
                entity.update(cx, |app, cx| {
                    app.sidebar_open = !app.sidebar_open;
                    cx.notify();
                });
            }
        });

        let mut app = Self {
            db_path,
            view: View::Playlists,
            playlists,
            selected_playlist_id,
            tracks,
            selected_track_id: None,
            track_filter: TrackFilter::All,
            inspector_open: true,
            sidebar_open: true,
            logs,
            settings,
            yt_dlp_input,
            ffmpeg_input,
            cookies_input,
            spotify_input,
            import_dir_input,
            remote_input,
            youtube_input,
            match_threshold_input,
            match_threshold,
            new_playlist_open: false,
            new_playlist_title,
            new_playlist_url,
            new_playlist_folder,
            new_playlist_m3u,
            remote_open: false,
            cookies_status,
            cookies_configured_at,
            busy: None,
            update_deps_result: None,
            save_feedback: None,
            tx,
            log_scroll: ScrollHandle::new(),
            inspector_scroll: ScrollHandle::new(),
            tracks_scroll: ScrollHandle::new(),
            settings_scroll: ScrollHandle::new(),
            inspector_edit_title,
            inspector_edit_artist,
            inspector_edit_album,
            inspector_candidates: None,
            inspector_candidate_video_id: None,
            inspector_provider: None,
            pending_modal_track: None,
            pending_modal_title,
            pending_modal_artist,
            pending_modal_album,
            pending_modal_album_artist,
            pending_modal_genre,
            pending_modal_year,
            pending_modal_track_number,
            pending_modal_disc_number,
            pending_modal_cover_url,
            pending_modal_lyrics,
            pending_modal_user_edited: false,
            pending_modal_snapshot: None,
            pending_modal_clear_cover: false,
            pending_modal_candidates: None,
            pending_modal_candidate_video_id: None,
            pending_modal_selected_candidate: None,
            pending_modal_error: None,
            pending_modal_scroll: ScrollHandle::new(),
            pending_modal_local: None,
            download_cancelled: None,
            confirm_action: None,
            download_manager,
            download_jobs_snapshots: HashMap::new(),
            download_history,
            search_input,
            search_loading: false,
            search_error: None,
            search_results: None,
            search_pending_query: None,
            search_history,
            search_download_target: None,
            search_scroll: ScrollHandle::new(),
            download_opt_quality,
            download_opt_container,
            download_opt_embed_thumbnail,
            download_opt_embed_metadata,
            download_output_dir_input,
            download_recent_folders,
            folder_browser_open: false,
            folder_browser_path: String::new(),
            folder_browser_parent: None,
            folder_browser_folders: Vec::new(),
            folder_browser_error: None,
            downloads_scroll: ScrollHandle::new(),
            playlist_input,
            playlist_loading: false,
            playlist_error: None,
            playlist_pending_url: None,
            playlist_info: None,
            playlist_history,
            playlist_selected: HashSet::new(),
            playlist_page: 0,
            playlist_page_size,
            playlist_page_size_input,
            playlist_range_start_input,
            playlist_range_end_input,
            playlist_dragging: false,
            playlist_drag_selecting: true,
            playlist_drag_last: None,
            playlist_download_pending: None,
            playlist_settings: playlist_settings.clone(),
            playlist_opt_quality: playlist_settings.quality.clone(),
            playlist_opt_container: playlist_settings.container.clone(),
            playlist_opt_embed_thumbnail: playlist_settings.embed_thumbnail,
            playlist_opt_embed_metadata: playlist_settings.embed_metadata,
            playlist_scroll: ScrollHandle::new(),
            metadata_list_scroll: ScrollHandle::new(),
            // --- Vista Metadata (Etapa Y6) ---
            metadata_folder_input,
            metadata_scan_loading: false,
            metadata_scan_path: String::new(),
            metadata_scan_error: None,
            metadata_files: Vec::new(),
            metadata_queue: MetadataQueue::new(),
            metadata_page: 0,
            metadata_page_size: metadata_settings.files_per_page,
            metadata_page_size_input,
            metadata_settings: metadata_settings.clone(),
            metadata_folder_browser_open: false,
            metadata_folder_browser_path: String::new(),
            metadata_folder_browser_parent: None,
            metadata_folder_browser_folders: Vec::new(),
            metadata_folder_browser_error: None,
            metadata_m3u_input,
            settings_download_quality_input,
            settings_download_container_input,
            settings_playlist_quality_input,
            settings_playlist_container_input,
            settings_playlist_retries_input,
            settings_metadata_auto_write_threshold_input,
            metadata_m3u_entries: Vec::new(),
            metadata_m3u_name: None,
            metadata_query: String::new(),
            metadata_query_input,
            metadata_sort_by: FileSortBy::Modified,
            metadata_sort_dir: SortDir::Desc,
            metadata_selected: HashSet::new(),
            metadata_ordered_selection: Vec::new(),
            metadata_display_order: None,
            metadata_reorder_enabled: false,
            metadata_expanded: false,
            metadata_drag_active: false,
            metadata_drag_selecting: true,
            metadata_drag_last: None,
            metadata_drag_mouse_y: None,
            metadata_drag_origin_y: None,
            metadata_autoscroll_generation: 0,
            metadata_reorder_from: None,
            metadata_reorder_over: None,
            metadata_recent_folders,
            metadata_form_title,
            metadata_form_artist,
            metadata_form_album,
            metadata_form_album_artist,
            metadata_form_genre,
            metadata_form_year,
            metadata_form_track,
            metadata_form_disc,
            metadata_form_cover_url,
            metadata_form_lyrics,
            metadata_clear_cover: false,
            metadata_spotify_input,
            metadata_expanded_candidate: None,
            metadata_prepare_loading: false,
            metadata_direct_writing: None,
            metadata_write_loading: false,
            metadata_write_error: None,
            metadata_deezer_loading: false,
            metadata_spotify_loading: false,
            metadata_lyrics_loading: false,
            metadata_auto_writing: false,
            metadata_auto_write_error: None,
            metadata_order_applying: None,
            metadata_prefetch_in_flight: HashSet::new(),
            metadata_query_sub: None,
            metadata_form_subs: Vec::new(),
            // --- Vista Inspect (Etapa Y7) ---
            inspect_folder_input,
            inspect_scan_loading: false,
            inspect_scan_error: None,
            inspect_files: Vec::new(),
            inspect_page: 0,
            inspect_page_size: inspect_page_size_default,
            inspect_page_size_input,
            inspect_folder_browser_open: false,
            inspect_folder_browser_path: String::new(),
            inspect_folder_browser_parent: None,
            inspect_folder_browser_folders: Vec::new(),
            inspect_folder_browser_error: None,
            inspect_recent_folders,
            inspect_m3u_input,
            inspect_m3u_entries: Vec::new(),
            inspect_query: String::new(),
            inspect_query_input,
            inspect_query_sub: None,
            inspect_sort_by: FileSortBy::Name,
            inspect_sort_dir: SortDir::Asc,
            inspect_selected_index: None,
            inspect_selected: HashSet::new(),
            inspect_ordered_selection: Vec::new(),
            inspect_drag_selecting: false,
            inspect_drag_last: None,
            inspect_local: None,
            inspect_local_error: None,
            inspect_local_loading: false,
            inspect_scan_path: String::new(),
            inspect_list_scroll: ScrollHandle::new(),
            inspect_expanded: false,
            inspect_display_order: None,
            inspect_reorder_enabled: false,
            inspect_drag_active: false,
            inspect_drag_mouse_y: None,
            inspect_drag_origin_y: None,
            inspect_autoscroll_generation: 0,
            inspect_reorder_from: None,
            inspect_reorder_over: None,
            inspect_m3u_name: None,
            inspect_reviewing: false,
            inspect_review_order: Vec::new(),
            inspect_review_pos: 0,
            yt_dlp_version: None,
            yt_dlp_latest_version: None,
            yt_dlp_checking: false,
            yt_dlp_update_available: false,
            settings_download_embed_thumbnail: download_settings.embed_thumbnail,
            settings_download_embed_metadata: download_settings.embed_metadata,
            settings_playlist_embed_thumbnail: playlist_settings.embed_thumbnail,
            settings_playlist_embed_metadata: playlist_settings.embed_metadata,
            settings_playlist_skip_existing: playlist_settings.skip_existing,
            settings_metadata_prefetch_lyrics: metadata_settings.prefetch_lyrics,
            settings_metadata_auto_write_enabled: metadata_settings.auto_write_enabled,
            download_settings,
        };

        // Observa cambios del buscador local de Metadata (filtra sin botón).
        let query_sub = cx.observe(&app.metadata_query_input, |this: &mut Self, input, cx| {
            let value = input.read(cx).value();
            if this.metadata_query != value {
                this.metadata_query = value;
                this.metadata_page = 0;
                this.metadata_display_order = None;
                cx.notify();
            }
        });
        app.metadata_query_sub = Some(query_sub);

        // Observa los campos del editor de Metadata para refrescar en vivo
        // el estado de edición (contador, modificados y portada).
        let form_subs = vec![
            cx.observe(&app.metadata_form_title, |_this: &mut Self, _input, cx| {
                cx.notify();
            }),
            cx.observe(&app.metadata_form_artist, |_this: &mut Self, _input, cx| {
                cx.notify();
            }),
            cx.observe(&app.metadata_form_album, |_this: &mut Self, _input, cx| {
                cx.notify();
            }),
            cx.observe(
                &app.metadata_form_album_artist,
                |_this: &mut Self, _input, cx| {
                    cx.notify();
                },
            ),
            cx.observe(&app.metadata_form_genre, |_this: &mut Self, _input, cx| {
                cx.notify();
            }),
            cx.observe(&app.metadata_form_year, |_this: &mut Self, _input, cx| {
                cx.notify();
            }),
            cx.observe(&app.metadata_form_track, |_this: &mut Self, _input, cx| {
                cx.notify();
            }),
            cx.observe(&app.metadata_form_disc, |_this: &mut Self, _input, cx| {
                cx.notify();
            }),
            cx.observe(
                &app.metadata_form_cover_url,
                |_this: &mut Self, _input, cx| {
                    cx.notify();
                },
            ),
            cx.observe(&app.metadata_form_lyrics, |_this: &mut Self, _input, cx| {
                cx.notify();
            }),
        ];
        app.metadata_form_subs = form_subs;

        // Observa cambios del buscador local de Inspect (filtra sin botón).
        let inspect_query_sub =
            cx.observe(&app.inspect_query_input, |this: &mut Self, input, cx| {
                let value = input.read(cx).value();
                if this.inspect_query != value {
                    this.inspect_query = value;
                    this.inspect_page = 0;
                    cx.notify();
                }
            });
        app.inspect_query_sub = Some(inspect_query_sub);

        // Consultar versión de yt-dlp al iniciar (sin consola).
        let yt_dlp_for_version = app.settings.yt_dlp.clone();
        let tx_for_version = app.tx.clone();
        state::spawn_check_yt_dlp_version(yt_dlp_for_version, tx_for_version);

        Self::spawn_message_pump(rx, cx);
        app
    }

    fn spawn_message_pump(rx: Receiver<BackgroundMessage>, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| loop {
            cx.background_executor()
                .timer(Duration::from_millis(60))
                .await;

            let mut messages = Vec::new();
            while let Ok(message) = rx.try_recv() {
                messages.push(message);
            }

            let keep_going = this.update(cx, |app, cx| {
                let mut changed = false;
                for message in messages {
                    app.handle_message(message, cx);
                    changed = true;
                }
                if app.prune_feedback() {
                    changed = true;
                }
                if changed {
                    cx.notify();
                }
                app.save_feedback.is_some()
            });

            match keep_going {
                Ok(true) => {}
                Ok(false) => {
                    // Sin feedback pendiente: el bucle sigue despierto para
                    // recoger mensajes de los hilos de fondo.
                }
                Err(_) => break,
            }
        })
        .detach();
    }

    // ---------------------------------------------------------------------
    // Lógica de estado
    // ---------------------------------------------------------------------

    fn push_log(&mut self, level: LogLevel, message: impl Into<String>) {
        self.logs.push(LogEntry {
            time: now_clock(),
            level,
            message: message.into(),
        });
        if self.logs.len() > 800 {
            let excess = self.logs.len() - 800;
            self.logs.drain(0..excess);
        }
        self.log_scroll.scroll_to_bottom();
    }

    fn prune_feedback(&mut self) -> bool {
        if let Some(feedback) = &self.save_feedback {
            if feedback.at.elapsed() >= Duration::from_secs(3) {
                self.save_feedback = None;
                return true;
            }
        }
        false
    }

    fn navigate(&mut self, view: View, cx: &mut Context<Self>) {
        self.view = view;
        if view == View::Logs {
            self.log_scroll.scroll_to_bottom();
        }
        cx.notify();
    }

    fn selected_summary(&self) -> Option<&PlaylistSummary> {
        let selected = self.selected_playlist_id?;
        self.playlists
            .iter()
            .find(|summary| summary.record.id == selected)
    }

    fn selected_track(&self) -> Option<&TrackRecord> {
        let selected = self.selected_track_id.as_deref()?;
        self.tracks.iter().find(|track| track.video_id == selected)
    }

    fn refresh_inspector_provider(&mut self, db: &Database) {
        self.inspector_provider = self
            .selected_track_id
            .as_deref()
            .and_then(|video_id| state::load_track_provider(db, video_id).ok().flatten());
    }

    fn reload_tracks_in(&mut self, db: &Database) {
        match self.selected_playlist_id {
            Some(playlist_id) => match load_tracks(db, playlist_id) {
                Ok(tracks) => {
                    if let Some(selected) = &self.selected_track_id {
                        if !tracks.iter().any(|track| &track.video_id == selected) {
                            self.selected_track_id = None;
                        }
                    }
                    self.tracks = tracks;
                    self.refresh_inspector_provider(db);
                }
                Err(error) => self.push_log(LogLevel::Error, error),
            },
            None => {
                self.tracks.clear();
                self.selected_track_id = None;
                self.inspector_provider = None;
            }
        }
    }

    fn reload_data(&mut self) {
        match Database::open(&self.db_path) {
            Ok(db) => match load_playlist_summaries(&db) {
                Ok(summaries) => {
                    self.playlists = summaries;
                    let selection_still_exists = self
                        .selected_playlist_id
                        .map(|id| self.playlists.iter().any(|item| item.record.id == id))
                        .unwrap_or(false);
                    if !selection_still_exists {
                        self.selected_playlist_id =
                            self.playlists.first().map(|item| item.record.id);
                        self.selected_track_id = None;
                        self.track_filter = TrackFilter::All;
                    }
                    self.reload_tracks_in(&db);
                }
                Err(error) => self.push_log(LogLevel::Error, error),
            },
            Err(error) => self.push_log(
                LogLevel::Error,
                format!("No se pudo abrir {}: {error}", self.db_path.display()),
            ),
        }
    }

    fn select_playlist(&mut self, playlist_id: i64, cx: &mut Context<Self>) {
        if self.selected_playlist_id != Some(playlist_id) {
            self.selected_playlist_id = Some(playlist_id);
            self.selected_track_id = None;
            self.track_filter = TrackFilter::All;
            self.remote_open = false;
            self.tracks.clear();
            self.close_pending_modal(cx);
        }
        self.clear_inspector_edit_fields(cx);
        match Database::open(&self.db_path) {
            Ok(db) => self.reload_tracks_in(&db),
            Err(error) => self.push_log(
                LogLevel::Error,
                format!("No se pudo abrir {}: {error}", self.db_path.display()),
            ),
        }
        self.sync_youtube_input(cx);
        self.tracks_scroll.scroll_to_top_of_item(0);
        cx.notify();
    }

    fn select_track(&mut self, video_id: String, cx: &mut Context<Self>) {
        self.selected_track_id = Some(video_id);
        if let Some(track) = self.selected_track().cloned() {
            self.set_inspector_edit_fields(&track, cx);
            // Las pistas pendientes abren el diálogo de metadatos editable.
            if track.status == TrackStatus::Pending {
                self.open_pending_modal(&track, cx);
            }
        }
        match Database::open(&self.db_path) {
            Ok(db) => self.refresh_inspector_provider(&db),
            Err(_) => self.inspector_provider = None,
        }
        cx.notify();
    }

    fn open_pending_modal(&mut self, track: &TrackRecord, cx: &mut Context<Self>) {
        self.pending_modal_track = Some(track.video_id.clone());
        // C4 (Y9): captura de "el usuario editó" por campo (ver `render`):
        // `pending_modal_user_edited` se marca en `select_pending_candidate` y
        // en la lectura local no se vuelca nada si está a `true`.
        self.pending_modal_user_edited = false;
        self.pending_modal_snapshot = None;
        self.pending_modal_title
            .update(cx, |input, cx| input.set_value(track.title.clone(), cx));
        self.pending_modal_artist
            .update(cx, |input, cx| input.set_value(track.artist.clone(), cx));
        self.pending_modal_album
            .update(cx, |input, cx| input.set_value(track.album.clone(), cx));
        // Limpiar campos adicionales (no hay datos en TrackRecord para ellos).
        self.pending_modal_album_artist
            .update(cx, |input, cx| input.set_value(String::new(), cx));
        self.pending_modal_genre
            .update(cx, |input, cx| input.set_value(String::new(), cx));
        self.pending_modal_year
            .update(cx, |input, cx| input.set_value(String::new(), cx));
        self.pending_modal_track_number
            .update(cx, |input, cx| input.set_value(String::new(), cx));
        self.pending_modal_disc_number
            .update(cx, |input, cx| input.set_value(String::new(), cx));
        self.pending_modal_cover_url
            .update(cx, |input, cx| input.set_value(String::new(), cx));
        self.pending_modal_lyrics
            .update(cx, |input, cx| input.set_value(String::new(), cx));
        self.pending_modal_clear_cover = false;
        self.pending_modal_user_edited = false;
        // C8 (Y9): snapshot de los campos iniciales para "Ninguno".
        self.capture_pending_modal_snapshot(cx);
        self.pending_modal_candidates = None;
        self.pending_modal_candidate_video_id = None;
        self.pending_modal_selected_candidate = None;
        self.pending_modal_error = None;
        self.pending_modal_local = None;

        // Leer tags locales y portada embebida del archivo actual (si existe).
        if let Some(local_path) = track.local_path.as_deref() {
            state::spawn_pending_modal_read_local(
                track.video_id.clone(),
                std::path::PathBuf::from(local_path),
                self.tx.clone(),
            );
        }
    }

    fn close_pending_modal(&mut self, cx: &mut Context<Self>) {
        if self.pending_modal_track.is_none()
            && self.pending_modal_candidates.is_none()
            && self.pending_modal_error.is_none()
        {
            return;
        }
        self.pending_modal_track = None;
        self.pending_modal_candidates = None;
        self.pending_modal_candidate_video_id = None;
        self.pending_modal_selected_candidate = None;
        self.pending_modal_error = None;
        self.pending_modal_local = None;
        self.pending_modal_clear_cover = false;
        self.pending_modal_user_edited = false;
        cx.notify();
    }

    fn select_pending_candidate(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(candidate) = self
            .pending_modal_candidates
            .as_ref()
            .and_then(|candidates| candidates.get(index))
            .cloned()
        else {
            return;
        };
        // C8 (Y9): snapshot antes de volcar el candidato, para que "Ninguno"
        // restaure los campos previos.
        self.capture_pending_modal_snapshot(cx);
        self.pending_modal_title
            .update(cx, |input, cx| input.set_value(candidate.title.clone(), cx));
        self.pending_modal_artist.update(cx, |input, cx| {
            input.set_value(candidate.artist.clone(), cx)
        });
        self.pending_modal_album
            .update(cx, |input, cx| input.set_value(candidate.album.clone(), cx));
        self.pending_modal_album_artist.update(cx, |input, cx| {
            input.set_value(candidate.album_artist.clone().unwrap_or_default(), cx)
        });
        self.pending_modal_genre.update(cx, |input, cx| {
            input.set_value(candidate.genre.clone().unwrap_or_default(), cx)
        });
        self.pending_modal_year.update(cx, |input, cx| {
            input.set_value(
                candidate.year.map(|y| y.to_string()).unwrap_or_default(),
                cx,
            )
        });
        self.pending_modal_track_number.update(cx, |input, cx| {
            input.set_value(
                candidate.track_number.map(|t| t.to_string()).unwrap_or_default(),
                cx,
            )
        });
        self.pending_modal_disc_number.update(cx, |input, cx| {
            input.set_value(
                candidate.disc_number.map(|d| d.to_string()).unwrap_or_default(),
                cx,
            )
        });
        self.pending_modal_cover_url.update(cx, |input, cx| {
            input.set_value(candidate.cover_url.clone().unwrap_or_default(), cx)
        });
        self.pending_modal_selected_candidate = Some(index);
        self.pending_modal_error = None;
        // C4 (Y9): elegir un candidato es una acción explícita; después la
        // lectura local no debe pisar esos valores.
        self.pending_modal_user_edited = true;
        cx.notify();
    }

    /// C8 (Y9): captura los campos actuales del modal como snapshot (se llama
    /// al abrir y antes de volcar un candidato).
    fn capture_pending_modal_snapshot(&mut self, cx: &mut Context<Self>) {
        self.pending_modal_snapshot = Some(PendingModalSnapshot {
            title: self.pending_modal_title.read(cx).value(),
            artist: self.pending_modal_artist.read(cx).value(),
            album: self.pending_modal_album.read(cx).value(),
            album_artist: self.pending_modal_album_artist.read(cx).value(),
            genre: self.pending_modal_genre.read(cx).value(),
            year: self.pending_modal_year.read(cx).value(),
            track_number: self.pending_modal_track_number.read(cx).value(),
            disc_number: self.pending_modal_disc_number.read(cx).value(),
            cover_url: self.pending_modal_cover_url.read(cx).value(),
            lyrics: self.pending_modal_lyrics.read(cx).value(),
            clear_cover: self.pending_modal_clear_cover,
        });
    }

    /// Selecciona un candidato, vuelca sus campos y lo aplica de inmediato.
    fn apply_pending_candidate(&mut self, index: usize, cx: &mut Context<Self>) {
        if self.busy.is_some() {
            return;
        }
        self.select_pending_candidate(index, cx);
        self.save_pending_modal(cx);
    }

    /// "Ninguno – editar manualmente": limpia la selección de candidato y
    /// conserva los campos actuales para que el usuario los corrija a mano.
    ///
    /// C8 (Y9): si hay una copia de los campos previos (al abrir el modal o
    /// al elegir un candidato), los restaura para no perder lo que el usuario
    /// tenía antes de seleccionar.
    fn clear_pending_candidate(&mut self, cx: &mut Context<Self>) {
        self.pending_modal_selected_candidate = None;
        self.pending_modal_error = None;
        if let Some(snapshot) = self.pending_modal_snapshot.clone() {
            self.pending_modal_title
                .update(cx, |input, cx| input.set_value(snapshot.title, cx));
            self.pending_modal_artist
                .update(cx, |input, cx| input.set_value(snapshot.artist, cx));
            self.pending_modal_album
                .update(cx, |input, cx| input.set_value(snapshot.album, cx));
            self.pending_modal_album_artist
                .update(cx, |input, cx| input.set_value(snapshot.album_artist, cx));
            self.pending_modal_genre
                .update(cx, |input, cx| input.set_value(snapshot.genre, cx));
            self.pending_modal_year
                .update(cx, |input, cx| input.set_value(snapshot.year, cx));
            self.pending_modal_track_number
                .update(cx, |input, cx| input.set_value(snapshot.track_number, cx));
            self.pending_modal_disc_number
                .update(cx, |input, cx| input.set_value(snapshot.disc_number, cx));
            self.pending_modal_cover_url
                .update(cx, |input, cx| input.set_value(snapshot.cover_url, cx));
            self.pending_modal_lyrics
                .update(cx, |input, cx| input.set_value(snapshot.lyrics, cx));
            self.pending_modal_clear_cover = snapshot.clear_cover;
            self.pending_modal_user_edited = false;
        }
        cx.notify();
    }

    /// "Atrás": limpia la selección del candidato actual y vuelve al inicio
    /// del cuerpo del modal (campos + lista de candidatos).
    fn back_pending_modal_to_candidates(&mut self, cx: &mut Context<Self>) {
        self.pending_modal_selected_candidate = None;
        self.pending_modal_error = None;
        self.pending_modal_scroll.scroll_to_top_of_item(0);
        cx.notify();
    }

    fn start_modal_rescan(&mut self, cx: &mut Context<Self>) {
        if self.busy.is_some() {
            return;
        }
        let Some(video_id) = self.pending_modal_track.clone() else {
            return;
        };
        let title = self.pending_modal_title.read(cx).value().trim().to_string();
        let artist = self
            .pending_modal_artist
            .read(cx)
            .value()
            .trim()
            .to_string();
        // C6 (Y9): el álbum editado en el modal se usa como override de scoring.
        let album = self.pending_modal_album.read(cx).value().trim().to_string();
        if title.is_empty() && artist.is_empty() {
            self.pending_modal_error =
                Some("Escribe al menos un título o artista para re-escanear.".to_string());
            cx.notify();
            return;
        }
        self.pending_modal_error = None;
        self.pending_modal_candidates = None;
        self.pending_modal_candidate_video_id = None;
        self.pending_modal_selected_candidate = None;
        self.busy = Some(Operation::Sync);
        self.push_log(
            LogLevel::Info,
            format!("Re-escaneando metadatos de '{title}' / '{artist}'…"),
        );
        spawn_rescan_metadata(
            self.db_path.clone(),
            video_id,
            title,
            artist,
            if album.is_empty() { None } else { Some(album) },
            self.tx.clone(),
        );
        cx.notify();
    }

    /// C6 (Y9): "Re-consultar letras" del modal — consulta BetterLyrics/LRCLIB
    /// con el título/artista actuales y rellena el textarea de letras.
    fn refetch_modal_lyrics(&mut self, cx: &mut Context<Self>) {
        if self.busy.is_some() {
            return;
        }
        let Some(video_id) = self.pending_modal_track.clone() else {
            return;
        };
        let title = self.pending_modal_title.read(cx).value().trim().to_string();
        let artist = self
            .pending_modal_artist
            .read(cx)
            .value()
            .trim()
            .to_string();
        if title.is_empty() && artist.is_empty() {
            self.pending_modal_error =
                Some("Escribe al menos un título o artista para consultar letras.".to_string());
            cx.notify();
            return;
        }
        let duration_ms = self
            .tracks
            .iter()
            .find(|track| track.video_id == video_id)
            .map(|track| track.duration_ms)
            .unwrap_or(0);
        self.pending_modal_error = None;
        self.busy = Some(Operation::Sync);
        self.push_log(
            LogLevel::Info,
            format!("Consultando letras de '{title}' / '{artist}'…"),
        );
        spawn_modal_lyrics_refetch(
            self.db_path.clone(),
            video_id,
            title,
            artist,
            duration_ms,
            self.tx.clone(),
        );
        cx.notify();
    }

    fn save_pending_modal(&mut self, cx: &mut Context<Self>) {
        if self.busy.is_some() {
            return;
        }
        let Some(video_id) = self.pending_modal_track.clone() else {
            return;
        };
        let Some(track) = self
            .tracks
            .iter()
            .find(|track| track.video_id == video_id)
            .cloned()
        else {
            return;
        };
        let title = self.pending_modal_title.read(cx).value().trim().to_string();
        let artist = self
            .pending_modal_artist
            .read(cx)
            .value()
            .trim()
            .to_string();
        let album = self.pending_modal_album.read(cx).value().trim().to_string();
        let album_artist = self
            .pending_modal_album_artist
            .read(cx)
            .value()
            .trim()
            .to_string();
        let genre = self.pending_modal_genre.read(cx).value().trim().to_string();
        // C5 (Y9): validación numérica explícita (vacío = sin valor; texto o
        // rango inválido = error visible, no se guarda en silencio).
        let year_raw = self.pending_modal_year.read(cx).value().trim().to_string();
        let track_raw = self
            .pending_modal_track_number
            .read(cx)
            .value()
            .trim()
            .to_string();
        let disc_raw = self
            .pending_modal_disc_number
            .read(cx)
            .value()
            .trim()
            .to_string();
        let (year, track_number, disc_number) = match (
            parse_optional_i64(&year_raw),
            parse_optional_i64(&track_raw),
            parse_optional_i64(&disc_raw),
        ) {
            (Ok(year), Ok(track_number), Ok(disc_number)) => {
                let invalid_year = year.is_some_and(|value| !(1..=9999).contains(&value));
                let invalid_track = track_number.is_some_and(|value| value <= 0);
                let invalid_disc = disc_number.is_some_and(|value| value <= 0);
                if invalid_year || invalid_track || invalid_disc {
                    self.pending_modal_error = Some(
                        "Año (1-9999), track y disc (> 0) deben ser valores válidos; \
                         deja el campo vacío para quitarlo."
                            .to_string(),
                    );
                    cx.notify();
                    return;
                }
                (year, track_number, disc_number)
            }
            _ => {
                self.pending_modal_error = Some(
                    "Año, track y disc deben ser números enteros (vacío = sin valor).".to_string(),
                );
                cx.notify();
                return;
            }
        };
        // C1/C2 (Y9): portada y letras editadas se guardan con el resto.
        let cover_url = self
            .pending_modal_cover_url
            .read(cx)
            .value()
            .trim()
            .to_string();
        let lyrics = self.pending_modal_lyrics.read(cx).value().trim().to_string();
        let clear_cover = self.pending_modal_clear_cover;
        if title.is_empty() {
            self.pending_modal_error = Some("El título no puede estar vacío.".to_string());
            cx.notify();
            return;
        }
        self.pending_modal_error = None;

        if track.local_path.is_none() {
            // Sin archivo descargado solo existe la edición en SQLite.
            let result = (|| -> Result<String, String> {
                let db = Database::open(&self.db_path)
                    .map_err(|error| format!("no se pudo abrir la base de datos: {error}"))?;
                let current = db
                    .get_track(&video_id)
                    .map_err(|error| format!("no se pudo leer la pista: {error}"))?
                    .ok_or_else(|| format!("la pista {video_id} no existe"))?;
                state::apply_manual_edit(&db, &current, title, artist, album)
                    .map(|_| format!("Edición manual guardada para '{video_id}'."))
            })();
            match result {
                Ok(text) => {
                    self.push_log(LogLevel::Success, text);
                    self.close_pending_modal(cx);
                    self.reload_data();
                    if let Some(track) = self.selected_track().cloned() {
                        self.set_inspector_edit_fields(&track, cx);
                    }
                }
                Err(error) => {
                    self.pending_modal_error = Some(error.clone());
                    self.push_log(LogLevel::Error, error);
                }
            }
            cx.notify();
            return;
        }

        let selected_candidate = self
            .pending_modal_selected_candidate
            .and_then(|index| {
                self.pending_modal_candidates
                    .as_ref()
                    .and_then(|candidates| candidates.get(index))
            })
            .cloned();
        self.busy = Some(Operation::Sync);
        if let Some(candidate) = selected_candidate {
            // Candidato elegido: conserva portada/letras y aplica los campos
            // editados por el usuario.
            let pick = MatchCandidate {
                title: title.clone(),
                artist: artist.clone(),
                album: album.clone(),
                album_artist: if album_artist.is_empty() {
                    None
                } else {
                    Some(album_artist.clone())
                },
                genre: if genre.is_empty() {
                    None
                } else {
                    Some(genre.clone())
                },
                year,
                track_number,
                disc_number,
                cover_url: if cover_url.is_empty() {
                    candidate.cover_url.clone()
                } else {
                    Some(cover_url.clone())
                },
                ..candidate
            };
            self.push_log(
                LogLevel::Info,
                format!(
                    "Aplicando candidato '{} - {}' ({})…",
                    pick.artist, pick.title, pick.source
                ),
            );
            spawn_apply_candidate(
                self.db_path.clone(),
                video_id,
                pick,
                if lyrics.is_empty() { None } else { Some(lyrics) },
                self.tx.clone(),
            );
        } else {
            self.push_log(
                LogLevel::Info,
                format!("Guardando metadatos de '{title}' / '{artist}'…"),
            );
            state::spawn_accept_metadata(
                self.db_path.clone(),
                video_id,
                title,
                artist,
                album,
                if album_artist.is_empty() { None } else { Some(album_artist) },
                if genre.is_empty() { None } else { Some(genre) },
                year,
                track_number,
                disc_number,
                if cover_url.is_empty() { None } else { Some(cover_url) },
                clear_cover,
                if lyrics.is_empty() { None } else { Some(lyrics) },
                self.tx.clone(),
            );
        }
        cx.notify();
    }

    fn handle_message(&mut self, message: BackgroundMessage, cx: &mut Context<Self>) {
        match message {
            BackgroundMessage::Log(level, text) => {
                self.push_log(level, text);
            }
            BackgroundMessage::Finished { operation, result } => {
                self.busy = None;
                self.download_cancelled = None;
                let ok = result.is_ok();
                match &result {
                    Ok(text) => self.push_log(LogLevel::Success, text.clone()),
                    Err(text) => self.push_log(LogLevel::Error, text.clone()),
                }
                match operation {
                    Operation::Import => {
                        if ok {
                            self.view = View::Playlists;
                            self.reload_data();
                        }
                    }
                    Operation::UpdateDeps => {
                        self.update_deps_result = Some((
                            ok,
                            if ok {
                                "Dependencias actualizadas. El detalle está en Logs.".to_string()
                            } else {
                                "La actualización terminó con errores. Revisa Logs.".to_string()
                            },
                        ));
                    }
                    Operation::DryRun
                    | Operation::Sync
                    | Operation::Approve
                    | Operation::Download => {
                        self.reload_data();
                        self.sync_youtube_input(cx);
                    }
                }
                self.log_scroll.scroll_to_bottom();
                cx.notify();
            }
            BackgroundMessage::MetadataCandidates { video_id, result } => {
                self.busy = None;
                let modal_matches = self.pending_modal_track.as_deref() == Some(video_id.as_str());
                match result {
                    Ok(candidates) => {
                        if modal_matches {
                            self.pending_modal_candidates = Some(candidates.clone());
                            self.pending_modal_candidate_video_id = Some(video_id.clone());
                            self.pending_modal_selected_candidate = None;
                            self.pending_modal_error = None;
                        }
                        self.inspector_candidates = Some(candidates);
                        self.inspector_candidate_video_id = Some(video_id);
                        self.push_log(
                            LogLevel::Success,
                            "Re-escaneo completado. Selecciona un candidato para aplicar."
                                .to_string(),
                        );
                    }
                    Err(error) => {
                        if modal_matches {
                            self.pending_modal_candidates = None;
                            self.pending_modal_candidate_video_id = None;
                            self.pending_modal_selected_candidate = None;
                            self.pending_modal_error =
                                Some(format!("El re-escaneo falló: {error}"));
                        }
                        self.inspector_candidates = None;
                        self.inspector_candidate_video_id = None;
                        self.push_log(LogLevel::Error, format!("Re-escaneo falló: {error}"));
                    }
                }
                cx.notify();
            }
            BackgroundMessage::MetadataApplied { video_id, result } => {
                self.busy = None;
                self.inspector_candidates = None;
                self.inspector_candidate_video_id = None;
                let modal_matches = self.pending_modal_track.as_deref() == Some(video_id.as_str());
                match result {
                    Ok(text) => {
                        self.push_log(LogLevel::Success, text);
                        if modal_matches {
                            self.close_pending_modal(cx);
                        }
                        self.reload_data();
                        if let Some(track) = self.selected_track().cloned() {
                            self.set_inspector_edit_fields(&track, cx);
                        }
                    }
                    Err(error) => {
                        if modal_matches {
                            self.pending_modal_error = Some(format!("No se pudo guardar: {error}"));
                        }
                        self.push_log(LogLevel::Error, format!("No se pudo aplicar: {error}"));
                    }
                }
                cx.notify();
            }
            BackgroundMessage::DownloadJob(snapshot) => {
                let terminal = snapshot.state.is_terminal();
                let job_id = snapshot.id.clone();
                if terminal {
                    match snapshot.state {
                        soniq_downloader::JobState::Completed => {
                            if snapshot.failed > 0 {
                                self.push_log(
                                    LogLevel::Warning,
                                    format!("Descarga con fallos: {}", snapshot.message),
                                );
                            } else {
                                self.push_log(
                                    LogLevel::Success,
                                    format!("Descarga completada: {}", snapshot.message),
                                );
                            }
                        }
                        soniq_downloader::JobState::Failed => self.push_log(
                            LogLevel::Error,
                            format!(
                                "Descarga falló: {}",
                                snapshot
                                    .error
                                    .clone()
                                    .unwrap_or_else(|| snapshot.message.clone())
                            ),
                        ),
                        soniq_downloader::JobState::Cancelled => self.push_log(
                            LogLevel::Warning,
                            format!("Descarga cancelada: {}", snapshot.message),
                        ),
                        _ => {}
                    }
                }
                self.download_jobs_snapshots.insert(job_id, snapshot);
                if terminal {
                    match downloads::load_history(&self.db_path) {
                        Ok(history) => self.download_history = history,
                        Err(error) => self.push_log(LogLevel::Warning, error),
                    }
                }
                cx.notify();
            }
            BackgroundMessage::SearchCompleted { query, result } => {
                if self.search_pending_query.as_deref() == Some(query.as_str()) {
                    self.search_pending_query = None;
                    self.search_loading = false;
                    match result {
                        Ok(results) => {
                            self.search_error = None;
                            self.search_results = Some(results);
                        }
                        Err(error) => {
                            self.search_results = None;
                            self.search_error = Some(error);
                        }
                    }
                    cx.notify();
                }
            }
            BackgroundMessage::PlaylistInspected { url, result } => {
                if self.playlist_pending_url.as_deref() == Some(url.as_str()) {
                    self.playlist_pending_url = None;
                    self.playlist_loading = false;
                    match result {
                        Ok(info) => {
                            self.playlist_error = None;
                            self.playlist_selected.clear();
                            self.playlist_page = 0;
                            self.playlist_dragging = false;
                            self.playlist_drag_last = None;
                            self.playlist_download_pending = None;
                            self.playlist_info = Some(info);
                        }
                        Err(error) => {
                            self.playlist_info = None;
                            self.playlist_error = Some(error);
                        }
                    }
                    cx.notify();
                }
            }
            BackgroundMessage::MetadataScanned { path: _, result } => {
                self.metadata_scan_loading = false;
                match result {
                    Ok(files) => self.metadata_scan_done(files, cx),
                    Err(error) => {
                        self.metadata_scan_error = Some(error);
                        cx.notify();
                    }
                }
            }
            BackgroundMessage::MetadataAnalyzed {
                path,
                origin,
                result,
                prefetched_lyrics,
            } => {
                self.metadata_handle_analyzed(path, origin, result, prefetched_lyrics, cx);
            }
            BackgroundMessage::MetadataLyrics { path, kind, result } => {
                // C6 (Y9): el "Re-consultar letras" del modal no toca la vista
                // Metadata; rellena el textarea de letras del modal.
                if kind == state::MetadataLyricsKind::ModalRefetch {
                    let video_id = path
                        .to_string_lossy()
                        .trim_start_matches("modal:")
                        .to_string();
                    if self.pending_modal_track.as_deref() == Some(video_id.as_str()) {
                        match result {
                            Ok(Some((lyrics, provider))) => {
                                self.pending_modal_lyrics.update(cx, |input, cx| {
                                    input.set_value(lyrics, cx)
                                });
                                self.pending_modal_error = None;
                                self.push_log(
                                    LogLevel::Success,
                                    format!("Letras sincronizadas ({provider}) cargadas en el modal."),
                                );
                            }
                            Ok(None) => {
                                self.pending_modal_error = Some(
                                    "Sin letras sincronizadas para este título/artista.".to_string(),
                                );
                            }
                            Err(error) => {
                                self.pending_modal_error =
                                    Some(format!("No se pudieron consultar las letras: {error}"));
                            }
                        }
                    }
                    cx.notify();
                    return;
                }
                self.metadata_handle_lyrics(path, kind, result, cx);
            }
            BackgroundMessage::MetadataEditPrepared {
                path,
                candidate_index,
                result,
            } => {
                self.metadata_handle_edit_prepared(path, candidate_index, result, cx);
            }
            BackgroundMessage::MetadataWriteDone { path, kind, result } => {
                self.metadata_handle_write_done(path, kind, result, cx);
            }
            BackgroundMessage::MetadataAutoWritePrepared {
                path,
                candidate_index,
                result,
            } => {
                self.metadata_handle_auto_write_prepared(path, candidate_index, result, cx);
            }
            BackgroundMessage::MetadataLocalRead { path, result } => {
                self.metadata_handle_local_read(path, result, cx);
            }
            BackgroundMessage::MetadataAutoWriteDeferred { path, reason } => {
                self.push_log(LogLevel::Warning, reason);
                let _ = path;
                cx.notify();
            }
            BackgroundMessage::MetadataDeezerEnriched {
                path,
                candidate_index,
                result,
            } => {
                self.metadata_handle_deezer(path, candidate_index, result, cx);
            }
            BackgroundMessage::MetadataSpotifyLookedUp { path, result } => {
                self.metadata_handle_spotify(path, result, cx);
            }
            BackgroundMessage::MetadataOrderApplied { result } => {
                self.metadata_handle_order_applied(result, cx);
            }
            BackgroundMessage::InspectRead { path, result } => {
                // Ignorar lecturas tardías de otra canción (navegación rápida
                // en la pantalla de revisión): solo aplican a la actual.
                let current_path = self
                    .inspect_selected_index
                    .and_then(|index| self.inspect_files.get(index))
                    .map(|file| file.path.clone());
                if current_path.as_deref() == Some(path.as_path()) {
                    self.inspect_local_loading = false;
                    match result {
                        Ok(local) => {
                            self.inspect_local = Some(local);
                            self.inspect_local_error = None;
                            self.inspect_scan_error = None;
                        }
                        Err(error) => {
                            self.inspect_local = None;
                            self.inspect_local_error = Some(error);
                        }
                    }
                    self.inspect_scan_loading = false;
                }
                cx.notify();
            }
            BackgroundMessage::PendingModalLocalRead { video_id, result } => {
                if self.pending_modal_track.as_deref() == Some(video_id.as_str()) {
                    match result {
                        Ok(local) => {
                            self.pending_modal_local = Some(local.clone());
                            // C4 (Y9): la lectura local solo vuelca los campos
                            // que el usuario NO haya editado a mano; si ya
                            // escribió algo o eligió candidato, no pisa nada.
                            if !self.pending_modal_user_edited {
                                self.pending_modal_album_artist
                                    .update(cx, |input, cx| {
                                        input.set_value(local.tags.album_artist.clone(), cx)
                                    });
                                self.pending_modal_genre
                                    .update(cx, |input, cx| input.set_value(local.tags.genre.clone(), cx));
                                self.pending_modal_year
                                    .update(cx, |input, cx| {
                                        input.set_value(
                                            local.tags.year.map(|y| y.to_string()).unwrap_or_default(),
                                            cx,
                                        )
                                    });
                                self.pending_modal_track_number
                                    .update(cx, |input, cx| {
                                        input.set_value(
                                            local.tags.track_number.map(|t| t.to_string()).unwrap_or_default(),
                                            cx,
                                        )
                                    });
                                self.pending_modal_disc_number
                                    .update(cx, |input, cx| {
                                        input.set_value(
                                            local.tags.disc_number.map(|d| d.to_string()).unwrap_or_default(),
                                            cx,
                                        )
                                    });
                                if !local.tags.lyrics.is_empty() {
                                    self.pending_modal_lyrics.update(cx, |input, cx| {
                                        input.set_value(local.tags.lyrics.clone(), cx)
                                    });
                                }
                            }
                        }
                        Err(_) => {
                            self.pending_modal_local = None;
                        }
                    }
                }
                cx.notify();
            }
            BackgroundMessage::InspectScanned { path, result } => {
                self.inspect_scan_loading = false;
                match result {
                    Ok(files) => {
                        self.inspect_scan_error = None;
                        self.inspect_scan_path = path;
                        self.inspect_files = files;
                        self.inspect_page = 0;
                        self.inspect_selected_index = None;
                        self.inspect_local = None;
                        // Igual que Metadata: un escaneo nuevo reinicia selección,
                        // orden manual y estado de arrastre.
                        self.inspect_selected.clear();
                        self.inspect_ordered_selection.clear();
                        self.inspect_display_order = None;
                        self.inspect_drag_active = false;
                        self.inspect_drag_last = None;
                        self.inspect_drag_mouse_y = None;
                        self.inspect_drag_origin_y = None;
                        self.inspect_autoscroll_generation =
                            self.inspect_autoscroll_generation.wrapping_add(1);
                        self.inspect_reorder_from = None;
                        self.inspect_reorder_over = None;
                        // Un escaneo nuevo cancela la revisión en curso.
                        self.inspect_reviewing = false;
                        self.inspect_review_order.clear();
                        self.inspect_review_pos = 0;
                        cx.notify();
                    }
                    Err(error) => {
                        self.inspect_scan_error = Some(error);
                        cx.notify();
                    }
                }
            }
            BackgroundMessage::YtDlpVersionFetched { version } => {
                self.yt_dlp_version = Some(version.clone());
                self.yt_dlp_checking = false;
                // Comparar la versión instalada contra la última de GitHub
                // (cuando se conozca). Si no hay última versión, no hay aviso.
                if let Some(latest) = self.yt_dlp_latest_version.as_deref() {
                    if !latest.starts_with("Error") {
                        self.yt_dlp_update_available = version != latest;
                    }
                }
                cx.notify();
            }
            BackgroundMessage::YtDlpLatestVersionFetched { version } => {
                if version.starts_with("Error") {
                    self.yt_dlp_latest_version = None;
                    self.yt_dlp_update_available = false;
                } else {
                    self.yt_dlp_latest_version = Some(version.clone());
                    // Recalcular el aviso con la versión instalada conocida.
                    if let Some(installed) = self.yt_dlp_version.as_deref() {
                        if !installed.starts_with("Error") {
                            self.yt_dlp_update_available = installed != version;
                        }
                    }
                }
                cx.notify();
            }
        }
    }

    fn start_sync(&mut self, dry_run: bool, cx: &mut Context<Self>) {
        if self.busy.is_some() {
            return;
        }
        let Some(playlist_id) = self.selected_playlist_id else {
            self.push_log(LogLevel::Warning, "Selecciona una playlist primero.");
            cx.notify();
            return;
        };
        let title = self
            .selected_summary()
            .map(|summary| summary.record.title.clone())
            .unwrap_or_else(|| format!("playlist #{playlist_id}"));
        let remote_json = self.remote_input.read(cx).value();
        if remote_json.trim().is_empty() {
            self.push_log(
                LogLevel::Warning,
                "El estado remoto está vacío: pega un JSON válido o usa «Obtener y sincronizar» \
                 en el Inspector."
                    .to_string(),
            );
            cx.notify();
            return;
        }
        let operation = if dry_run {
            Operation::DryRun
        } else {
            Operation::Sync
        };
        self.busy = Some(operation);
        self.push_log(
            LogLevel::Info,
            format!("Iniciando {} para '{title}'…", operation.label()),
        );
        spawn_sync(
            self.db_path.clone(),
            playlist_id,
            dry_run,
            remote_json,
            self.tx.clone(),
        );
        cx.notify();
    }

    fn save_selected_youtube_url(&mut self, cx: &mut Context<Self>) {
        let Some(playlist_id) = self.selected_playlist_id else {
            return;
        };
        let url = self.youtube_input.read(cx).value();
        if let Err(error) = state::save_youtube_url(&self.db_path, playlist_id, &url) {
            self.push_log(LogLevel::Error, error);
            return;
        }
        if let Some(summary) = self
            .playlists
            .iter_mut()
            .find(|summary| summary.record.id == playlist_id)
        {
            summary.youtube_url = url.trim().to_string();
        }
    }

    fn clear_new_playlist_form(&mut self, cx: &mut Context<Self>) {
        self.new_playlist_title
            .update(cx, |input, cx| input.set_value(String::new(), cx));
        self.new_playlist_url
            .update(cx, |input, cx| input.set_value(String::new(), cx));
        self.new_playlist_folder
            .update(cx, |input, cx| input.set_value(String::new(), cx));
        self.new_playlist_m3u
            .update(cx, |input, cx| input.set_value(String::new(), cx));
    }

    fn toggle_new_playlist_form(&mut self, cx: &mut Context<Self>) {
        self.new_playlist_open = !self.new_playlist_open;
        if !self.new_playlist_open {
            self.clear_new_playlist_form(cx);
        }
        cx.notify();
    }

    fn create_new_playlist(&mut self, cx: &mut Context<Self>) {
        if self.busy.is_some() {
            return;
        }
        let request = state::NewPlaylistRequest {
            title: self.new_playlist_title.read(cx).value().trim().to_string(),
            youtube_url: self.new_playlist_url.read(cx).value().trim().to_string(),
            folder: self.new_playlist_folder.read(cx).value().trim().to_string(),
            m3u_path: self.new_playlist_m3u.read(cx).value().trim().to_string(),
        };
        match state::create_playlist(&self.db_path, &request) {
            Ok((playlist_id, message)) => {
                self.push_log(LogLevel::Success, message);
                self.new_playlist_open = false;
                self.clear_new_playlist_form(cx);
                self.reload_data();
                self.select_playlist(playlist_id, cx);
                self.log_scroll.scroll_to_bottom();
            }
            Err(error) => self.push_log(LogLevel::Error, error),
        }
        cx.notify();
    }

    fn sync_youtube_input(&mut self, cx: &mut Context<Self>) {
        let url = self
            .selected_summary()
            .map(|summary| summary.youtube_url.clone())
            .unwrap_or_default();
        self.youtube_input
            .update(cx, |input, cx| input.set_value(url, cx));
    }

    fn start_fetch_sync(&mut self, dry_run: bool, cx: &mut Context<Self>) {
        if self.busy.is_some() {
            return;
        }
        let Some(playlist_id) = self.selected_playlist_id else {
            self.push_log(LogLevel::Warning, "Selecciona una playlist primero.");
            cx.notify();
            return;
        };
        let youtube_url = self.youtube_input.read(cx).value();
        if youtube_url.trim().is_empty() {
            self.push_log(
                LogLevel::Warning,
                "Configura una URL de YouTube para esta playlist en el Inspector.",
            );
            cx.notify();
            return;
        }
        self.save_selected_youtube_url(cx);
        let yt_dlp = state::resolve_yt_dlp(&self.yt_dlp_input.read(cx).value());
        let cookies = self.cookies_input.read(cx).value();
        let title = self
            .selected_summary()
            .map(|summary| summary.record.title.clone())
            .unwrap_or_else(|| format!("playlist #{playlist_id}"));
        let operation = if dry_run {
            Operation::DryRun
        } else {
            Operation::Sync
        };
        self.busy = Some(operation);
        self.push_log(
            LogLevel::Info,
            format!(
                "Iniciando {} desde YouTube para '{title}'…",
                operation.label()
            ),
        );
        // Cancelación de la corrida en curso (una sola a la vez).
        let cancelled = Arc::new(AtomicBool::new(false));
        self.download_cancelled = Some(cancelled.clone());
        spawn_fetch_sync(
            self.db_path.clone(),
            playlist_id,
            youtube_url,
            yt_dlp,
            Some(cookies),
            cancelled,
            dry_run,
            self.tx.clone(),
        );
        cx.notify();
    }

    fn start_retry_failed(&mut self, cx: &mut Context<Self>) {
        if self.busy.is_some() {
            return;
        }
        let Some(playlist_id) = self.selected_playlist_id else {
            self.push_log(LogLevel::Warning, "Selecciona una playlist primero.");
            cx.notify();
            return;
        };
        let cancelled = Arc::new(AtomicBool::new(false));
        self.download_cancelled = Some(cancelled.clone());
        self.busy = Some(Operation::Download);
        self.push_log(LogLevel::Info, "Reintentando pistas fallidas…".to_string());
        spawn_download(
            self.db_path.clone(),
            playlist_id,
            cancelled,
            self.tx.clone(),
        );
        cx.notify();
    }

    fn start_approve(&mut self, cx: &mut Context<Self>) {
        if self.busy.is_some() {
            return;
        }
        let Some(playlist_id) = self.selected_playlist_id else {
            self.push_log(LogLevel::Warning, "Selecciona una playlist primero.");
            cx.notify();
            return;
        };
        let title = self
            .selected_summary()
            .map(|summary| summary.record.title.clone())
            .unwrap_or_else(|| format!("playlist #{playlist_id}"));
        self.busy = Some(Operation::Approve);
        self.push_log(LogLevel::Info, format!("Aprobando snapshot de '{title}'…"));
        spawn_approve(self.db_path.clone(), playlist_id, self.tx.clone());
        cx.notify();
    }

    fn start_rescan_metadata(&mut self, cx: &mut Context<Self>) {
        if self.busy.is_some() {
            return;
        }
        let Some(track) = self.selected_track().cloned() else {
            self.push_log(LogLevel::Warning, "Selecciona una pista primero.");
            cx.notify();
            return;
        };
        let title = self
            .inspector_edit_title
            .read(cx)
            .value()
            .trim()
            .to_string();
        let artist = self
            .inspector_edit_artist
            .read(cx)
            .value()
            .trim()
            .to_string();
        if title.is_empty() && artist.is_empty() {
            self.push_log(
                LogLevel::Warning,
                "Escribe al menos un título o artista para re-escanear.".to_string(),
            );
            cx.notify();
            return;
        }
        if title.is_empty() {
            self.inspector_edit_title
                .update(cx, |input, cx| input.set_value(track.title.clone(), cx));
        }
        if artist.is_empty() {
            self.inspector_edit_artist
                .update(cx, |input, cx| input.set_value(track.artist.clone(), cx));
        }
        let title = self.inspector_edit_title.read(cx).value();
        let artist = self.inspector_edit_artist.read(cx).value();
        let video_id = track.video_id.clone();
        self.busy = Some(Operation::Sync); // reusa el busy para bloquear UI
        self.push_log(
            LogLevel::Info,
            format!("Re-escanando metadatos de '{title}' / '{artist}'…"),
        );
        spawn_rescan_metadata(
            self.db_path.clone(),
            video_id,
            title,
            artist,
            None, // el Inspector no expone override de álbum
            self.tx.clone(),
        );
        cx.notify();
    }

    fn start_apply_candidate(&mut self, cx: &mut Context<Self>, pick: MatchCandidate) {
        if self.busy.is_some() {
            return;
        }
        let Some(track) = self.selected_track() else {
            self.push_log(LogLevel::Warning, "Selecciona una pista primero.");
            cx.notify();
            return;
        };
        let video_id = track.video_id.clone();
        self.busy = Some(Operation::Sync);
        self.push_log(
            LogLevel::Info,
            format!(
                "Aplicando candidato '{} - {}' ({})…",
                pick.artist, pick.title, pick.source
            ),
        );
        spawn_apply_candidate(
            self.db_path.clone(),
            video_id,
            pick,
            None, // el Inspector no expone letras; se conservan las del candidato
            self.tx.clone(),
        );
        cx.notify();
    }

    fn save_manual_edit(&mut self, cx: &mut Context<Self>) {
        let Some(track) = self.selected_track().cloned() else {
            self.push_log(LogLevel::Warning, "Selecciona una pista primero.");
            cx.notify();
            return;
        };
        let title = self
            .inspector_edit_title
            .read(cx)
            .value()
            .trim()
            .to_string();
        let artist = self
            .inspector_edit_artist
            .read(cx)
            .value()
            .trim()
            .to_string();
        let album = self
            .inspector_edit_album
            .read(cx)
            .value()
            .trim()
            .to_string();
        if title.is_empty() {
            self.push_log(
                LogLevel::Warning,
                "El título no puede estar vacío.".to_string(),
            );
            cx.notify();
            return;
        }
        let db_path = self.db_path.clone();
        let video_id = track.video_id.clone();
        let result = (|| -> Result<String, String> {
            let db = Database::open(&db_path)
                .map_err(|error| format!("no se pudo abrir la base de datos: {error}"))?;
            let track = db
                .get_track(&video_id)
                .map_err(|error| format!("no se pudo leer la pista: {error}"))?
                .ok_or_else(|| format!("la pista {video_id} no existe"))?;
            state::apply_manual_edit(&db, &track, title, artist, album)
                .map(|_| format!("Edición manual guardada para '{video_id}'."))
        })();
        match result {
            Ok(text) => {
                self.push_log(LogLevel::Success, text);
                self.reload_data();
            }
            Err(error) => {
                self.push_log(LogLevel::Error, error);
            }
        }
        cx.notify();
    }

    fn start_accept_metadata(&mut self, cx: &mut Context<Self>) {
        if self.busy.is_some() {
            return;
        }
        let Some(track) = self.selected_track().cloned() else {
            self.push_log(LogLevel::Warning, "Selecciona una pista primero.");
            cx.notify();
            return;
        };
        if track.local_path.is_none() {
            self.push_log(
                LogLevel::Warning,
                "La pista no tiene archivo local; no se pueden aceptar metadatos.",
            );
            cx.notify();
            return;
        }
        let title = self
            .inspector_edit_title
            .read(cx)
            .value()
            .trim()
            .to_string();
        let artist = self
            .inspector_edit_artist
            .read(cx)
            .value()
            .trim()
            .to_string();
        let album = self
            .inspector_edit_album
            .read(cx)
            .value()
            .trim()
            .to_string();
        if title.is_empty() {
            self.push_log(
                LogLevel::Warning,
                "El título no puede estar vacío.".to_string(),
            );
            cx.notify();
            return;
        }
        let video_id = track.video_id.clone();
        self.busy = Some(Operation::Sync);
        self.push_log(
            LogLevel::Info,
            format!("Aceptando metadatos de '{title}' / '{artist}'…"),
        );
        state::spawn_accept_metadata(
            self.db_path.clone(),
            video_id,
            title,
            artist,
            album,
            None,
            None,
            None,
            None,
            None,
            None,
            false, // clear_cover: el Inspector no expone "Quitar portada"
            None,
            self.tx.clone(),
        );
        cx.notify();
    }

    fn set_inspector_edit_fields(&mut self, track: &TrackRecord, cx: &mut Context<Self>) {
        self.inspector_edit_title
            .update(cx, |input, cx| input.set_value(track.title.clone(), cx));
        self.inspector_edit_artist
            .update(cx, |input, cx| input.set_value(track.artist.clone(), cx));
        self.inspector_edit_album
            .update(cx, |input, cx| input.set_value(track.album.clone(), cx));
        self.inspector_candidates = None;
        self.inspector_candidate_video_id = None;
    }

    fn clear_inspector_edit_fields(&mut self, cx: &mut Context<Self>) {
        self.inspector_edit_title
            .update(cx, |input, cx| input.set_value(String::new(), cx));
        self.inspector_edit_artist
            .update(cx, |input, cx| input.set_value(String::new(), cx));
        self.inspector_edit_album
            .update(cx, |input, cx| input.set_value(String::new(), cx));
        self.inspector_candidates = None;
        self.inspector_candidate_video_id = None;
    }

    fn start_import(&mut self, cx: &mut Context<Self>) {
        if self.busy.is_some() {
            return;
        }
        let typed = self.import_dir_input.read(cx).value();
        let directory = match state::resolve_import_dir(&typed) {
            Ok(directory) => directory,
            Err(error) => {
                self.push_log(LogLevel::Error, error);
                cx.notify();
                return;
            }
        };
        self.busy = Some(Operation::Import);
        self.push_log(
            LogLevel::Info,
            format!("Iniciando importación desde {}…", directory.display()),
        );
        spawn_import(self.db_path.clone(), directory, self.tx.clone());
        cx.notify();
    }

    fn start_update_deps(&mut self, cx: &mut Context<Self>) {
        if self.busy.is_some() {
            return;
        }
        let yt_dlp = self.yt_dlp_input.read(cx).value();
        let spotify_venv = self.spotify_input.read(cx).value();
        self.busy = Some(Operation::UpdateDeps);
        self.update_deps_result = None;
        self.push_log(LogLevel::Info, "Iniciando actualización de dependencias…");
        spawn_update_deps(yt_dlp, spotify_venv, self.tx.clone());
        cx.notify();
    }

    // --- Setters de Ajustes (chips de selección y steppers) ---

    fn set_download_quality_option(&mut self, quality: String, cx: &mut Context<Self>) {
        settings_persist::set_download_quality(&mut self.download_settings, &quality);
        let _ = self
            .settings_download_quality_input
            .update(cx, |input, cx| input.set_value(quality, cx));
        cx.notify();
    }

    fn set_download_container_option(&mut self, container: String, cx: &mut Context<Self>) {
        settings_persist::set_download_container(&mut self.download_settings, &container);
        let _ = self
            .settings_download_container_input
            .update(cx, |input, cx| input.set_value(container, cx));
        cx.notify();
    }

    fn set_playlist_quality_option(&mut self, quality: String, cx: &mut Context<Self>) {
        settings_persist::set_playlist_quality(&mut self.playlist_settings, &quality);
        let _ = self
            .settings_playlist_quality_input
            .update(cx, |input, cx| input.set_value(quality, cx));
        cx.notify();
    }

    fn set_playlist_container_option(&mut self, container: String, cx: &mut Context<Self>) {
        settings_persist::set_playlist_container(&mut self.playlist_settings, &container);
        let _ = self
            .settings_playlist_container_input
            .update(cx, |input, cx| input.set_value(container, cx));
        cx.notify();
    }

    /// Cambia el zoom de la tipografía de toda la app y lo persiste en
    /// `soniq.db` para que se recupere al reiniciar.
    fn set_ui_scale_option(&mut self, percent: u32, cx: &mut Context<Self>) {
        let applied = theme::set_ui_scale_percent(percent);
        match Database::open(&self.db_path) {
            Ok(mut db) => {
                if let Err(error) = state::save_ui_scale(&mut db, applied) {
                    self.push_log(LogLevel::Warning, error);
                }
            }
            Err(error) => self.push_log(
                LogLevel::Warning,
                format!("No se pudo guardar el zoom de interfaz: {error}"),
            ),
        }
        cx.notify();
    }

    fn bump_settings_retries(&mut self, delta: i64, cx: &mut Context<Self>) {
        let next = settings_persist::bump_playlist_retries(&mut self.playlist_settings, delta);
        let _ = self
            .settings_playlist_retries_input
            .update(cx, |input, cx| input.set_value(next.to_string(), cx));
        cx.notify();
    }

    fn bump_settings_auto_write_threshold(&mut self, delta: i64, cx: &mut Context<Self>) {
        let next = settings_persist::bump_auto_write_threshold(&mut self.metadata_settings, delta);
        let _ = self
            .settings_metadata_auto_write_threshold_input
            .update(cx, |input, cx| input.set_value(next.to_string(), cx));
        cx.notify();
    }

    fn bump_settings_prefetch_concurrency(&mut self, delta: i64, cx: &mut Context<Self>) {
        settings_persist::bump_prefetch_concurrency(&mut self.metadata_settings, delta);
        cx.notify();
    }

    fn set_metadata_page_size_option(&mut self, size: u32, cx: &mut Context<Self>) {
        settings_persist::set_metadata_page_size(
            &mut self.metadata_settings,
            &mut self.metadata_page_size,
            &mut self.metadata_page,
            &mut self.metadata_display_order,
            size,
        );
        let _ = self
            .metadata_page_size_input
            .update(cx, |input, cx| input.set_value(size.to_string(), cx));
        cx.notify();
    }

    fn set_playlist_page_size_option(&mut self, size: u32, cx: &mut Context<Self>) {
        settings_persist::set_playlist_page_size(
            &mut self.playlist_settings,
            &mut self.playlist_page_size,
            &mut self.playlist_page,
            size,
        );
        let _ = self
            .playlist_page_size_input
            .update(cx, |input, cx| input.set_value(size.to_string(), cx));
        cx.notify();
    }

    fn save_settings(&mut self, cx: &mut Context<Self>) {
        let draft = settings_persist::SettingsDraft {
            yt_dlp: self.yt_dlp_input.read(cx).value().trim().to_string(),
            ffmpeg: self.ffmpeg_input.read(cx).value().trim().to_string(),
            cookies_txt: self.cookies_input.read(cx).value().trim().to_string(),
            spotify_venv: self.spotify_input.read(cx).value().trim().to_string(),
            match_threshold: self
                .match_threshold_input
                .read(cx)
                .value()
                .trim()
                .to_string(),
            download_quality: self
                .settings_download_quality_input
                .read(cx)
                .value()
                .trim()
                .to_string(),
            download_container: self
                .settings_download_container_input
                .read(cx)
                .value()
                .trim()
                .to_string(),
            download_embed_thumbnail: self.settings_download_embed_thumbnail,
            download_embed_metadata: self.settings_download_embed_metadata,
            playlist_quality: self
                .settings_playlist_quality_input
                .read(cx)
                .value()
                .trim()
                .to_string(),
            playlist_container: self
                .settings_playlist_container_input
                .read(cx)
                .value()
                .trim()
                .to_string(),
            playlist_embed_thumbnail: self.settings_playlist_embed_thumbnail,
            playlist_embed_metadata: self.settings_playlist_embed_metadata,
            playlist_skip_existing: self.settings_playlist_skip_existing,
            playlist_retries: self
                .settings_playlist_retries_input
                .read(cx)
                .value()
                .trim()
                .to_string(),
            playlist_tracks_per_page: self
                .playlist_page_size_input
                .read(cx)
                .value()
                .trim()
                .to_string(),
            metadata_prefetch_delay_ms: self.metadata_settings.prefetch_delay_ms,
            metadata_prefetch_count: self.metadata_settings.prefetch_count,
            metadata_prefetch_concurrency: self.metadata_settings.prefetch_concurrency,
            metadata_prefetch_lyrics: self.settings_metadata_prefetch_lyrics,
            metadata_auto_write_enabled: self.settings_metadata_auto_write_enabled,
            metadata_auto_write_threshold: self
                .settings_metadata_auto_write_threshold_input
                .read(cx)
                .value()
                .trim()
                .to_string(),
            metadata_files_per_page: self
                .metadata_page_size_input
                .read(cx)
                .value()
                .trim()
                .to_string(),
        };
        let result = (|| -> Result<settings_persist::SavedSettings, String> {
            let mut db = Database::open(&self.db_path)
                .map_err(|error| format!("no se pudo abrir la base de datos: {error}"))?;
            settings_persist::persist_settings(&mut db, &draft)
        })();
        match result {
            Ok(saved) => {
                let playlist_page_size = saved.playlist.tracks_per_page;
                let playlist_opt_quality = saved.playlist.quality.clone();
                let playlist_opt_container = saved.playlist.container.clone();
                let playlist_opt_embed_thumbnail = saved.playlist.embed_thumbnail;
                let playlist_opt_embed_metadata = saved.playlist.embed_metadata;
                let download_opt_quality = saved.download.quality.clone();
                let download_opt_container = saved.download.container.clone();
                let download_opt_embed_thumbnail = saved.download.embed_thumbnail;
                let download_opt_embed_metadata = saved.download.embed_metadata;
                self.settings = saved.app;
                self.match_threshold = saved.match_threshold;
                self.download_settings = saved.download;
                self.playlist_settings = saved.playlist;
                self.metadata_settings = saved.metadata;
                self.playlist_page_size = playlist_page_size;
                self.playlist_opt_quality = playlist_opt_quality;
                self.playlist_opt_container = playlist_opt_container;
                self.playlist_opt_embed_thumbnail = playlist_opt_embed_thumbnail;
                self.playlist_opt_embed_metadata = playlist_opt_embed_metadata;
                self.download_opt_quality = download_opt_quality;
                self.download_opt_container = download_opt_container;
                self.download_opt_embed_thumbnail = download_opt_embed_thumbnail;
                self.download_opt_embed_metadata = download_opt_embed_metadata;
                self.playlist_page_size_input.update(cx, |input, cx| {
                    input.set_value(playlist_page_size.to_string(), cx);
                });
                self.save_feedback = Some(SaveFeedback {
                    ok: true,
                    message: "Guardado en soniq.db".to_string(),
                    at: Instant::now(),
                });
                self.push_log(LogLevel::Success, "Ajustes guardados en soniq.db.");
            }
            Err(error) => {
                let message = format!("No se pudieron guardar los ajustes: {error}");
                self.save_feedback = Some(SaveFeedback {
                    ok: false,
                    message: "No se pudo guardar".to_string(),
                    at: Instant::now(),
                });
                self.push_log(LogLevel::Error, message);
            }
        }
        cx.notify();
    }

    // --- Acciones de Ajustes (Etapa Y8) ---

    /// Abre el modal de confirmación para una acción destructiva.
    fn open_confirm_modal(&mut self, action: ConfirmAction, cx: &mut Context<Self>) {
        self.confirm_action = Some(action);
        cx.notify();
    }

    /// Cierra el modal de confirmación sin ejecutar nada.
    fn close_confirm_modal(&mut self, cx: &mut Context<Self>) {
        if self.confirm_action.is_none() {
            return;
        }
        self.confirm_action = None;
        cx.notify();
    }

    /// Restablece **todos** los ajustes a sus valores por defecto (inputs,
    /// structs en memoria y rutas) y **persiste** el resultado en SQLite para
    /// que sobrevivan al reinicio (hallazgo Y8-4).
    fn start_reset_settings(&mut self, cx: &mut Context<Self>) {
        // Rutas por defecto (vacías; la app resuelve yt-dlp/ffmpeg del PATH).
        let default_yt_dlp = String::new();
        let default_ffmpeg = String::new();
        let default_cookies = String::new();
        let default_spotify = String::new();
        let default_threshold = state::DEFAULT_MATCH_THRESHOLD;

        let _ = self
            .yt_dlp_input
            .update(cx, |input, cx| input.set_value(default_yt_dlp.clone(), cx));
        let _ = self
            .ffmpeg_input
            .update(cx, |input, cx| input.set_value(default_ffmpeg.clone(), cx));
        let _ = self
            .cookies_input
            .update(cx, |input, cx| input.set_value(default_cookies.clone(), cx));
        let _ = self
            .spotify_input
            .update(cx, |input, cx| input.set_value(default_spotify.clone(), cx));
        let _ = self.match_threshold_input.update(
            cx,
            |input, cx| input.set_value(default_threshold.to_string(), cx),
        );
        self.match_threshold = default_threshold;
        self.settings = AppSettingsDto {
            yt_dlp: default_yt_dlp,
            ffmpeg: default_ffmpeg,
            cookies_txt: default_cookies,
            spotify_venv: default_spotify,
        };
        self.cookies_status = "No configurado".to_string();
        self.cookies_configured_at = None;

        self.download_settings = DownloadSettings::default();
        self.playlist_settings = PlaylistSettings::default();
        self.metadata_settings = MetadataSettings::default();
        let _ = self
            .settings_download_quality_input
            .update(cx, |input, cx| input.set_value("best", cx));
        let _ = self
            .settings_download_container_input
            .update(cx, |input, cx| input.set_value("auto", cx));
        self.settings_download_embed_thumbnail = true;
        self.settings_download_embed_metadata = true;
        let _ = self
            .settings_playlist_quality_input
            .update(cx, |input, cx| input.set_value("best", cx));
        let _ = self
            .settings_playlist_container_input
            .update(cx, |input, cx| input.set_value("auto", cx));
        let _ = self
            .settings_playlist_retries_input
            .update(cx, |input, cx| input.set_value("2", cx));
        let _ = self
            .playlist_page_size_input
            .update(cx, |input, cx| input.set_value("100", cx));
        self.settings_playlist_embed_thumbnail = true;
        self.settings_playlist_embed_metadata = true;
        self.settings_playlist_skip_existing = false;
        let _ = self.settings_metadata_auto_write_threshold_input.update(
            cx,
            |input, cx| input.set_value("80", cx),
        );
        let _ = self
            .metadata_page_size_input
            .update(cx, |input, cx| input.set_value("100", cx));
        self.settings_metadata_prefetch_lyrics = true;
        self.settings_metadata_auto_write_enabled = true;

        // Persistir en SQLite (mismas claves que `save_settings`).
        let result = (|| -> Result<(), String> {
            let mut db = Database::open(&self.db_path)
                .map_err(|error| format!("no se pudo abrir la base de datos: {error}"))?;
            settings_persist::reset_settings(&mut db)?;
            Ok(())
        })();
        match result {
            Ok(()) => {
                self.save_feedback = Some(SaveFeedback {
                    ok: true,
                    message: "Valores por defecto restablecidos y guardados.".to_string(),
                    at: Instant::now(),
                });
                self.push_log(LogLevel::Info, "Valores por defecto restablecidos.".to_string());
            }
            Err(error) => {
                self.save_feedback = Some(SaveFeedback {
                    ok: false,
                    message: "No se pudo guardar".to_string(),
                    at: Instant::now(),
                });
                self.push_log(
                    LogLevel::Error,
                    format!("No se pudieron guardar los valores por defecto: {error}"),
                );
            }
        }
        cx.notify();
    }

    fn start_delete_cookies(&mut self, cx: &mut Context<Self>) {
        let path = self.cookies_input.read(cx).value().trim().to_string();
        // Borrar el archivo del disco si existe.
        if !path.is_empty() {
            let file = Path::new(&path);
            if file.is_file() {
                if let Err(error) = std::fs::remove_file(file) {
                    self.push_log(
                        LogLevel::Error,
                        format!("No se pudo eliminar '{}': {error}", file.display()),
                    );
                }
            }
        }
        // Eliminar la configuración de SQLite inmediatamente (no esperar a
        // «Guardar ajustes»).
        let result = (|| -> Result<(), String> {
            let mut db = Database::open(&self.db_path)
                .map_err(|error| format!("no se pudo abrir la base de datos: {error}"))?;
            soniq_storage::set_setting(&mut db, KEY_COOKIES_TXT, "")
                .map_err(|error| format!("no se pudo eliminar la configuración: {error}"))?;
            soniq_storage::set_setting(&mut db, KEY_COOKIES_CONFIGURED_AT, "")
                .map_err(|error| format!("no se pudo eliminar la fecha: {error}"))?;
            Ok(())
        })();
        match result {
            Ok(()) => {
                self.cookies_input
                    .update(cx, |input, cx| input.set_value(String::new(), cx));
                self.cookies_status = "No configurado".to_string();
                self.cookies_configured_at = None;
                self.settings.cookies_txt = String::new();
                self.push_log(LogLevel::Info, "Cookies eliminadas.".to_string());
            }
            Err(error) => {
                self.push_log(LogLevel::Error, error);
            }
        }
        cx.notify();
    }

    /// Ejecuta la acción destructiva confirmada en el modal.
    fn confirm_action_action(&mut self, cx: &mut Context<Self>) {
        match self.confirm_action.take() {
            Some(ConfirmAction::ResetSettings) => self.start_reset_settings(cx),
            None => cx.notify(),
        }
    }

    fn start_check_yt_dlp_version(&mut self, cx: &mut Context<Self>) {
        self.yt_dlp_checking = true;
        self.yt_dlp_version = None;
        self.yt_dlp_update_available = false;
        cx.notify();
        // Usar el valor actual del input (no el guardado) para consultar la
        // versión instalada (etapa Y8, hallazgo 5).
        let yt_dlp = self.yt_dlp_input.read(cx).value().trim().to_string();
        let tx = self.tx.clone();
        state::spawn_check_yt_dlp_version(yt_dlp, tx);
        // Consulta opcional de la última versión en GitHub.
        let tx_latest = self.tx.clone();
        state::spawn_check_yt_dlp_latest_version(tx_latest);
    }

    fn start_import_cookies(&mut self, cx: &mut Context<Self>) {
        let path = self.cookies_input.read(cx).value().trim().to_string();
        if path.is_empty() {
            self.push_log(
                LogLevel::Warning,
                "Indica una ruta al archivo cookies.txt.".to_string(),
            );
            cx.notify();
            return;
        }
        let source = Path::new(&path);
        if !source.is_file() {
            self.cookies_status = "Archivo no encontrado".to_string();
            self.push_log(
                LogLevel::Error,
                format!("El archivo '{path}' no existe."),
            );
            cx.notify();
            return;
        }
        // Copiar el archivo a la carpeta de la base de datos (junto a soniq.db)
        // y registrar la ruta destino en SQLite inmediatamente.
        let db_dir = self.db_path.parent().unwrap_or(Path::new("."));
        let dest = db_dir.join("cookies.txt");
        let configured_at = now_clock();
        let result = (|| -> Result<String, String> {
            std::fs::copy(source, &dest)
                .map_err(|error| format!("no se pudo copiar a '{}': {error}", dest.display()))?;
            let dest_display = dest.to_string_lossy().into_owned();
            let mut db = Database::open(&self.db_path)
                .map_err(|error| format!("no se pudo abrir la base de datos: {error}"))?;
            soniq_storage::set_setting(&mut db, KEY_COOKIES_TXT, &dest_display)
                .map_err(|error| format!("no se pudo registrar la ruta: {error}"))?;
            soniq_storage::set_setting(&mut db, KEY_COOKIES_CONFIGURED_AT, &configured_at)
                .map_err(|error| format!("no se pudo registrar la fecha: {error}"))?;
            Ok(dest_display)
        })();
        match result {
            Ok(dest_display) => {
                self.cookies_input
                    .update(cx, |input, cx| input.set_value(dest_display.clone(), cx));
                self.cookies_status = "Configurado".to_string();
                self.cookies_configured_at = Some(configured_at);
                self.settings.cookies_txt = dest_display.clone();
                self.push_log(
                    LogLevel::Success,
                    format!("Cookies importadas a '{dest_display}'."),
                );
            }
            Err(error) => {
                self.push_log(LogLevel::Error, error);
            }
        }
        cx.notify();
    }

    fn status_text(&self) -> &'static str {
        match self.busy {
            Some(operation) => operation.status_text(),
            None => "Listo",
        }
    }

    // ---------------------------------------------------------------------
    // Render
    // ---------------------------------------------------------------------

    fn sidebar_toggle(&self, open: bool, cx: &mut Context<Self>) -> Stateful<Div> {
        icon_button(
            if open {
                "collapse-sidebar"
            } else {
                "expand-sidebar"
            },
            icons::SIDEBAR,
            !open,
            false,
            cx.listener(move |this: &mut Self, _: &ClickEvent, _window, cx| {
                this.sidebar_open = !this.sidebar_open;
                cx.notify();
            }),
        )
    }

    fn db_status_row(&self) -> Div {
        let busy = self.busy.is_some();
        let state = self.status_text();
        let state_color = if busy {
            theme::accent()
        } else {
            theme::positive()
        };
        let db_name = self
            .db_path
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("soniq.db")
            .to_string();
        div()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(5.0))
            .px(px(8.0))
            .child(svg_icon(icons::DATABASE, 12.0, theme::text_disabled()))
            .child(
                div()
                    .text_size(theme::ts(9.0))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme::text_disabled())
                    .child("DB:"),
            )
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.0))
                    .font_family("Consolas")
                    .text_size(theme::ts(9.5))
                    .text_color(theme::text_secondary())
                    .truncate()
                    .child(db_name),
            )
            .child(
                div()
                    .size(px(6.0))
                    .flex_shrink_0()
                    .rounded(px(999.0))
                    .bg(state_color),
            )
            .child(
                div()
                    .max_w(px(72.0))
                    .flex_shrink_0()
                    .text_size(theme::ts(9.5))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(if busy {
                        theme::accent()
                    } else {
                        theme::text_secondary()
                    })
                    .truncate()
                    .child(state),
            )
    }

    fn render_sidebar(&mut self, cx: &mut Context<Self>) -> AnyElement {
        div()
            .w(px(theme::sidebar_width()))
            .h_full()
            .flex_shrink_0()
            .flex()
            .flex_col()
            .bg(theme::surface())
            .border_r_1()
            .border_color(theme::border())
            // Marca
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(10.0))
                    .px(px(16.0))
                    .pt(px(18.0))
                    .pb(px(18.0))
                    .child(
                        div()
                            .size(px(34.0))
                            .flex_shrink_0()
                            .rounded(px(9.0))
                            .bg(theme::accent())
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(svg_icon(icons::MUSIC, 18.0, theme::bg())),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(1.0))
                            .min_w(px(0.0))
                            .child(
                                div()
                                    .text_size(theme::ts(15.5))
                                    .line_height(theme::lh(19.0))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(theme::text())
                                    .child("Soniq"),
                            )
                            .child(
                                div()
                                    .text_size(theme::ts(9.5))
                                    .line_height(theme::lh(12.0))
                                    .text_color(theme::text_disabled())
                                    .whitespace_nowrap()
                                    .child("Metadata Studio"),
                            ),
                    )
                    .child(div().flex_1())
                    .child(self.sidebar_toggle(true, cx)),
            )
            // Navegación superior: solo 3 vistas.
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(2.0))
                    .px(px(10.0))
                    .children(sidebar_nav_entries().into_iter().map(
                        |(view, icon_data)| {
                            nav_item(view, icon_data, self.view == view, cx)
                        },
                    )),
            )
            .child(div().flex_1())
            // Ajustes anclado al pie de la sidebar.
            .child(
                div()
                    .mx(px(10.0))
                    .pt(px(8.0))
                    .border_t_1()
                    .border_color(theme::border())
                    .child(nav_item(
                        View::Settings,
                        icons::SETTINGS,
                        self.view == View::Settings,
                        cx,
                    )),
            )
            // Pie fijo: base de datos y estado global, compactos.
            .child(div().h(px(8.0)))
            .child(
                div()
                    .mx(px(10.0))
                    .pt(px(10.0))
                    .pb(px(10.0))
                    .border_t_1()
                    .border_color(theme::border())
                    .child(self.db_status_row()),
            )
            .into_any_element()
    }

    /// Barra compacta que sustituye a la sidebar cuando está oculta: mantiene
    /// accesibles la navegación, el toggle y el estado de la base de datos.
    fn render_collapsed_nav(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let mut nav = div()
            .flex()
            .flex_row()
            .items_center()
            .flex_wrap()
            .gap(px(2.0))
            .flex_1()
            .min_w(px(0.0))
            .px(px(4.0));
        for (view, icon_data) in sidebar_nav_entries() {
            nav = nav.child(compact_nav_item(view, icon_data, self.view == view, cx));
        }
        div()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(8.0))
            .px(px(12.0))
            .py(px(6.0))
            .w_full()
            .flex_shrink_0()
            .bg(theme::surface())
            .border_b_1()
            .border_color(theme::border())
            .child(self.sidebar_toggle(false, cx))
            .child(nav)
            .child(
                div()
                    .w(px(theme::sidebar_width()))
                    .flex_shrink_0()
                    .child(self.db_status_row()),
            )
            .into_any_element()
    }

    fn view_header(&self, title: &'static str, subtitle: String, cx: &mut Context<Self>) -> Div {
        div()
            .flex()
            .flex_row()
            .items_start()
            .justify_between()
            .gap(px(16.0))
            .px(px(24.0))
            .pt(px(20.0))
            .pb(px(14.0))
            .flex_shrink_0()
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(3.0))
                    .flex_1()
                    .min_w(px(0.0))
                    .child(
                        div()
                            .text_size(theme::ts(21.0))
                            .line_height(theme::lh(26.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme::text())
                            .child(title),
                    )
                    .child(
                        div()
                            .text_size(theme::ts(11.5))
                            .line_height(theme::lh(16.0))
                            .text_color(theme::text_secondary())
                            .child(subtitle),
                    ),
            )
            // El toggle del Inspector solo aparece en "Playlist M3U"; en el
            // resto de vistas el Inspector está oculto y el botón sobra.
            .when(self.view == View::Playlists, |el| {
                el.child(self.inspector_toggle(cx))
            })
    }

    fn inspector_toggle(&self, cx: &mut Context<Self>) -> Stateful<Div> {
        let open = self.inspector_open;
        button(
            "toggle-inspector",
            "Inspector",
            Some(icons::INSPECTOR),
            if open {
                ButtonKind::Tonal
            } else {
                ButtonKind::Ghost
            },
            false,
            cx.listener(|this: &mut Self, _: &ClickEvent, _window, cx| {
                this.inspector_open = !this.inspector_open;
                cx.notify();
            }),
        )
    }

    fn render_view(&mut self, cx: &mut Context<Self>) -> AnyElement {
        match self.view {
            View::Search => self.render_search(cx),
            View::Downloads => self.render_downloads(cx),
            View::Playlist => self.render_playlist(cx),
            View::Playlists => self.render_playlists(cx),
            View::Import => self.render_import(cx),
            View::Logs => self.render_logs(cx),
            View::Settings => self.render_settings(cx),
            View::Metadata => self.render_metadata(cx),
            View::Inspect => self.render_inspect(cx),
        }
    }

    fn render_playlists(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let count = self.playlists.len();
        let subtitle = if count == 0 {
            "Gestiona tus playlists locales y su sincronización".to_string()
        } else if count == 1 {
            "1 playlist · Dry-run, Sync y aprobación de snapshots".to_string()
        } else {
            format!("{count} playlists · Dry-run, Sync y aprobación de snapshots")
        };

        let header = self.view_header("Playlist M3U", subtitle, cx);

        let busy = self.busy.is_some();
        let form_open = self.new_playlist_open;
        let toolbar = div()
            .px(px(24.0))
            .pb(px(12.0))
            .flex()
            .flex_row()
            .items_center()
            .gap(px(10.0))
            .flex_shrink_0()
            .child(button(
                "toggle-new-playlist",
                if form_open {
                    "Cerrar formulario"
                } else {
                    "Nueva playlist"
                },
                Some(icons::PLAYLISTS),
                if form_open {
                    ButtonKind::Ghost
                } else {
                    ButtonKind::Secondary
                },
                busy,
                cx.listener(|this: &mut Self, _: &ClickEvent, _window, cx| {
                    this.toggle_new_playlist_form(cx);
                }),
            ))
            .when(!form_open, |el| {
                el.child(hint(
                    "Cada playlist nueva lleva su URL de YouTube, su carpeta de descarga y su archivo .m3u.",
                ))
            });
        let new_form = if form_open {
            self.render_new_playlist_form(cx)
        } else {
            div().into_any_element()
        };

        if self.playlists.is_empty() {
            let mut container = div()
                .flex()
                .flex_col()
                .flex_1()
                .min_h(px(0.0))
                .w_full()
                .child(header)
                .child(toolbar);
            if form_open {
                return container.child(new_form).into_any_element();
            }
            container = container.child(
                div()
                    .flex_1()
                    .flex()
                    .items_center()
                    .justify_center()
                    .px(px(24.0))
                    .pb(px(32.0))
                    .child(
                        div()
                            .w_full()
                            .max_w(px(460.0))
                            .flex()
                            .flex_col()
                            .items_center()
                            .gap(px(10.0))
                            .p(px(28.0))
                            .rounded(px(theme::CONTAINER_RADIUS))
                            .bg(theme::surface())
                            .border_1()
                            .border_color(theme::border())
                            .child(
                                div()
                                    .size(px(48.0))
                                    .rounded(px(10.0))
                                    .bg(theme::elevated())
                                    .border_1()
                                    .border_color(theme::border())
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .child(svg_icon(
                                        icons::PLAYLISTS,
                                        23.0,
                                        theme::text_secondary(),
                                    )),
                            )
                            .child(
                                div()
                                    .text_size(theme::ts(15.0))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(theme::text())
                                    .child("Sin playlists"),
                            )
                            .child(
                                div()
                                    .text_size(theme::ts(12.0))
                                    .line_height(theme::lh(18.0))
                                    .text_color(theme::text_secondary())
                                    .text_center()
                                    .child(
                                        "Crea una playlist nueva con su URL de YouTube, carpeta y .m3u, o importa tu estado heredado.",
                                    ),
                            )
                            .child(
                                div()
                                    .mt(px(6.0))
                                    .flex()
                                    .flex_row()
                                    .gap(px(8.0))
                                    .child(button(
                                        "empty-new-playlist",
                                        "Nueva playlist",
                                        Some(icons::PLAYLISTS),
                                        ButtonKind::Primary,
                                        false,
                                        cx.listener(
                                            |this: &mut Self, _: &ClickEvent, _window, cx| {
                                                if !this.new_playlist_open {
                                                    this.toggle_new_playlist_form(cx);
                                                }
                                            },
                                        ),
                                    ))
                                    .child(button(
                                        "go-import",
                                        "Ir a Importar",
                                        Some(icons::IMPORT),
                                        ButtonKind::Secondary,
                                        false,
                                        cx.listener(
                                            |this: &mut Self, _: &ClickEvent, _window, cx| {
                                                this.navigate(View::Import, cx);
                                            },
                                        ),
                                    )),
                            ),
                    ),
            );
            return container.into_any_element();
        }

        let selected_id = self.selected_playlist_id;
        let playlist_rows: Vec<AnyElement> = self
            .playlists
            .iter()
            .map(|summary| {
                let is_selected = selected_id == Some(summary.record.id);
                playlist_row(summary, is_selected, busy, cx).into_any_element()
            })
            .collect();

        let selected_summary = self.selected_summary().cloned();
        let detail = self.render_selected_playlist(selected_summary, cx);

        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h(px(0.0))
            .w_full()
            .child(header)
            .child(toolbar)
            .child(new_form)
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_h(px(0.0))
                    .px(px(24.0))
                    .gap(px(12.0))
                    .child(
                        div()
                            .id("playlists-scroll")
                            .flex()
                            .flex_col()
                            .gap(px(6.0))
                            .max_h(px(212.0))
                            .flex_shrink_0()
                            .overflow_y_scroll()
                            .children(playlist_rows),
                    )
                    .child(
                        div()
                            .h(px(1.0))
                            .w_full()
                            .flex_shrink_0()
                            .bg(theme::border()),
                    )
                    .child(detail),
            )
            .into_any_element()
    }

    fn render_new_playlist_form(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let busy = self.busy.is_some();
        div()
            .px(px(24.0))
            .pb(px(12.0))
            .flex_shrink_0()
            .child(
                div()
                    .w_full()
                    .max_w(px(780.0))
                    .flex()
                    .flex_col()
                    .gap(px(10.0))
                    .p(px(16.0))
                    .rounded(px(theme::CONTAINER_RADIUS))
                    .bg(theme::surface())
                    .border_1()
                    .border_color(theme::border())
                    .child(section_label("NUEVA PLAYLIST"))
                    .child(hint(
                        "Se crea una playlist independiente: no modifica las existentes. La carpeta de descarga y el .m3u se crean si no existen.",
                    ))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(4.0))
                            .child(inspector_label("Título"))
                            .child(self.new_playlist_title.clone()),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(4.0))
                            .child(inspector_label("Origen de YouTube (URL)"))
                            .child(self.new_playlist_url.clone()),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(4.0))
                            .child(inspector_label("Carpeta de descarga"))
                            .child(self.new_playlist_folder.clone()),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(4.0))
                            .child(inspector_label("Archivo .m3u"))
                            .child(self.new_playlist_m3u.clone()),
                    )
                    .child(hint(
                        "Si dejas la carpeta vacía se usa <Música>/Soniq/<título>. Si dejas el .m3u vacío se usa <carpeta>/<título>.m3u. No se sobrescribe un .m3u existente.",
                    ))
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .gap(px(8.0))
                            .child(button(
                                "new-playlist-create",
                                "Crear playlist",
                                Some(icons::APPROVE),
                                ButtonKind::Primary,
                                busy,
                                cx.listener(|this: &mut Self, _: &ClickEvent, _window, cx| {
                                    this.create_new_playlist(cx);
                                }),
                            ))
                            .child(button(
                                "new-playlist-cancel",
                                "Cancelar",
                                None,
                                ButtonKind::Ghost,
                                busy,
                                cx.listener(|this: &mut Self, _: &ClickEvent, _window, cx| {
                                    this.toggle_new_playlist_form(cx);
                                }),
                            )),
                    ),
            )
            .into_any_element()
    }

    fn render_selected_playlist(
        &mut self,
        selected: Option<PlaylistSummary>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(summary) = selected else {
            return div()
                .flex_1()
                .min_h(px(0.0))
                .flex()
                .items_center()
                .justify_center()
                .child(
                    div()
                        .text_size(theme::ts(12.0))
                        .text_color(theme::text_secondary())
                        .child("Selecciona una playlist para ver sus pistas."),
                )
                .into_any_element();
        };

        let busy = self.busy.is_some();
        let dry_busy = self.busy == Some(Operation::DryRun);
        let sync_busy = self.busy == Some(Operation::Sync);
        let approve_busy = self.busy == Some(Operation::Approve);
        let download_busy = self.busy == Some(Operation::Download);
        let count_failed = self
            .tracks
            .iter()
            .filter(|track| track.status == TrackStatus::Failed)
            .count();

        let header = div()
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .gap(px(14.0))
            .flex_shrink_0()
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(2.0))
                    .flex_1()
                    .min_w(px(0.0))
                    .child(
                        div()
                            .text_size(theme::ts(15.0))
                            .line_height(theme::lh(20.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme::text())
                            .truncate()
                            .child(summary.record.title.clone()),
                    )
                    .child(
                        div()
                            .font_family("Consolas")
                            .text_size(theme::ts(10.5))
                            .line_height(theme::lh(14.0))
                            .text_color(theme::text_disabled())
                            .truncate()
                            .child(summary.record.m3u_path.clone()),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(8.0))
                    .flex_shrink_0()
                    .child(button(
                        "dry-run-btn",
                        if dry_busy { "Dry-run…" } else { "Dry-run" },
                        Some(icons::DRY_RUN),
                        ButtonKind::Secondary,
                        busy,
                        cx.listener(|this: &mut Self, _: &ClickEvent, _window, cx| {
                            this.start_sync(true, cx);
                        }),
                    ))
                    .child(button(
                        "sync-btn",
                        if sync_busy {
                            "Sincronizando…"
                        } else {
                            "Sync"
                        },
                        Some(icons::SYNC),
                        ButtonKind::Primary,
                        busy,
                        cx.listener(|this: &mut Self, _: &ClickEvent, _window, cx| {
                            this.start_sync(false, cx);
                        }),
                    ))
                    .when(!summary.youtube_url.trim().is_empty(), |el| {
                        el.child(button(
                            "update-now-btn",
                            if sync_busy {
                                "Actualizando…"
                            } else {
                                "Actualizar ahora"
                            },
                            Some(icons::SYNC),
                            ButtonKind::Primary,
                            busy,
                            cx.listener(|this: &mut Self, _: &ClickEvent, _window, cx| {
                                this.start_fetch_sync(false, cx);
                            }),
                        ))
                    })
                    .child(button(
                        "approve-btn",
                        if approve_busy {
                            "Aprobando…"
                        } else {
                            "Aprobar snapshot"
                        },
                        Some(icons::APPROVE),
                        ButtonKind::Secondary,
                        busy,
                        cx.listener(|this: &mut Self, _: &ClickEvent, _window, cx| {
                            this.start_approve(cx);
                        }),
                    ))
                    .child(button(
                        "retry-failed-btn",
                        if download_busy {
                            format!("Reintentar fallidas ({count_failed})…")
                        } else if count_failed > 0 {
                            format!("Reintentar fallidas ({count_failed})")
                        } else {
                            "Reintentar fallidas".to_string()
                        },
                        Some(icons::SYNC),
                        ButtonKind::Secondary,
                        busy || download_busy,
                        cx.listener(|this: &mut Self, _: &ClickEvent, _window, cx| {
                            this.start_retry_failed(cx);
                        }),
                    ))
                    .child(if busy && self.download_cancelled.is_some() {
                        button(
                            "cancel-btn",
                            "Cancelar",
                            Some(icons::CLOSE),
                            ButtonKind::DangerGhost,
                            false,
                            cx.listener(|this: &mut Self, _: &ClickEvent, _window, _cx| {
                                if let Some(cancelled) = &this.download_cancelled {
                                    cancelled.store(true, Ordering::Relaxed);
                                    this.push_log(
                                        LogLevel::Warning,
                                        "Cancelación solicitada…".to_string(),
                                    );
                                }
                            }),
                        )
                        .into_any_element()
                    } else {
                        div().into_any_element()
                    }),
            );

        // Filtros de pistas.
        let active_filter = self.track_filter;
        let count_all = self.tracks.len();
        let count_pending = self
            .tracks
            .iter()
            .filter(|track| track.status == TrackStatus::Pending)
            .count();
        let count_downloaded = self
            .tracks
            .iter()
            .filter(|track| track.status == TrackStatus::Downloaded)
            .count();
        let count_missing = self
            .tracks
            .iter()
            .filter(|track| track.status == TrackStatus::Missing)
            .count();

        let filter_row = div()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(6.0))
            .flex_wrap()
            .flex_shrink_0()
            .child(
                div()
                    .text_size(theme::ts(9.5))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme::text_disabled())
                    .mr(px(2.0))
                    .child("ESTADO"),
            )
            .child(filter_chip(
                TrackFilter::All,
                count_all,
                active_filter == TrackFilter::All,
                cx,
            ))
            .child(filter_chip(
                TrackFilter::Pending,
                count_pending,
                active_filter == TrackFilter::Pending,
                cx,
            ))
            .child(filter_chip(
                TrackFilter::Downloaded,
                count_downloaded,
                active_filter == TrackFilter::Downloaded,
                cx,
            ))
            .child(filter_chip(
                TrackFilter::Missing,
                count_missing,
                active_filter == TrackFilter::Missing,
                cx,
            ))
            .child(filter_chip(
                TrackFilter::Failed,
                count_failed,
                active_filter == TrackFilter::Failed,
                cx,
            ));

        // Pistas filtradas.
        let filtered: Vec<TrackRecord> = self
            .tracks
            .iter()
            .filter(|track| active_filter.matches(track.status))
            .cloned()
            .collect();
        let selected_track = self.selected_track_id.clone();

        let track_rows: Vec<AnyElement> = filtered
            .iter()
            .map(|track| {
                let is_selected = selected_track.as_deref() == Some(track.video_id.as_str());
                track_row(track, is_selected, cx).into_any_element()
            })
            .collect();

        let empty_text = if self.tracks.is_empty() {
            "Esta playlist todavía no tiene pistas en soniq.db."
        } else {
            "No hay pistas con el filtro seleccionado."
        };

        let mut tracks_list = div()
            .id("tracks-scroll")
            .track_scroll(&self.tracks_scroll)
            .flex()
            .flex_col()
            .gap(px(2.0))
            .flex_1()
            .min_h(px(0.0))
            .overflow_y_scroll()
            .pr(px(4.0));
        if track_rows.is_empty() {
            tracks_list = tracks_list.child(
                div()
                    .flex()
                    .items_center()
                    .justify_center()
                    .py(px(28.0))
                    .child(
                        div()
                            .text_size(theme::ts(12.0))
                            .text_color(theme::text_secondary())
                            .child(empty_text),
                    ),
            );
        } else {
            tracks_list = tracks_list.children(track_rows);
        }

        // Panel colapsable de pistas remotas (JSON) usado por Dry-run/Sync.
        let remote_open = self.remote_open;
        let mut remote_panel = div().flex().flex_col().gap(px(8.0)).flex_shrink_0().child(
            div()
                .id("remote-toggle")
                .flex()
                .flex_row()
                .items_center()
                .gap(px(6.0))
                .cursor_pointer()
                .text_size(theme::ts(11.0))
                .text_color(theme::text_secondary())
                .hover(|style| style.text_color(theme::text()))
                .on_click(cx.listener(|this: &mut Self, _: &ClickEvent, _window, cx| {
                    this.remote_open = !this.remote_open;
                    cx.notify();
                }))
                .child(svg_icon(
                    if remote_open {
                        icons::CHEVRON_UP
                    } else {
                        icons::CHEVRON_DOWN
                    },
                    13.0,
                    theme::text_secondary(),
                ))
                .child("Pistas remotas (JSON)")
                .child(
                    div()
                        .text_size(theme::ts(10.0))
                        .text_color(theme::text_disabled())
                        .child("· usado por Dry-run / Sync"),
                ),
        );
        if remote_open {
            remote_panel = remote_panel.child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(7.0))
                    .p(px(12.0))
                    .rounded(px(theme::CONTAINER_RADIUS))
                    .bg(theme::surface())
                    .border_1()
                    .border_color(theme::border())
                    .child(
                        div()
                            .text_size(theme::ts(10.5))
                            .line_height(theme::lh(15.0))
                            .text_color(theme::text_secondary())
                            .child(
                                "Array JSON de objetos { video_id, title, artist, duration_ms, yt_position }. Vacío equivale a []; la salida y los errores van a Logs.",
                            ),
                    )
                    .child(self.remote_input.clone()),
            );
        }

        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h(px(0.0))
            .gap(px(10.0))
            .pb(px(12.0))
            .child(header)
            .child(filter_row)
            .child(tracks_list)
            .child(remote_panel)
            .into_any_element()
    }

    fn render_import(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let header = self.view_header(
            "Importar",
            "Migrar estado heredado a soniq.db".to_string(),
            cx,
        );
        let busy = self.busy.is_some();
        let importing = self.busy == Some(Operation::Import);
        let import_button = button(
            "import-btn",
            if importing {
                "Importando…"
            } else {
                "Importar a soniq.db"
            },
            Some(icons::IMPORT),
            ButtonKind::Primary,
            busy,
            cx.listener(|this: &mut Self, _: &ClickEvent, _window, cx| {
                this.start_import(cx);
            }),
        );

        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h(px(0.0))
            .w_full()
            .child(header)
            .child(
                div()
                    .id("import-scroll")
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_h(px(0.0))
                    .overflow_y_scroll()
                    .px(px(24.0))
                    .pb(px(24.0))
                    .child(
                        div()
                            .w_full()
                            .max_w(px(780.0))
                            .flex_shrink_0()
                            .flex()
                            .flex_col()
                            .gap(px(14.0))
                            .p(px(20.0))
                            .rounded(px(theme::CONTAINER_RADIUS))
                            .bg(theme::surface())
                            .border_1()
                            .border_color(theme::border())
                            .child(section_label("DIRECTORIO DE ORIGEN"))
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .gap(px(6.0))
                                    .child(self.import_dir_input.clone())
                                    .child(hint(
                                        "Se leen config.json, recientes.json, metadata_cache.json y los .m3u/.m3u8 del directorio. Puedes pegar la carpeta o cualquiera de esos archivos; si pegas un archivo se usa su carpeta.",
                                    )),
                            )
                            .child(divider())
                            .child(section_label("ARCHIVOS QUE SE IMPORTAN"))
                            .child(file_row(
                                icons::FILE,
                                "config.json",
                                "Playlists registradas y carpetas vinculadas",
                            ))
                            .child(file_row(
                                icons::FILE,
                                "recientes.json",
                                "Playlists recientes",
                            ))
                            .child(file_row(
                                icons::FILE,
                                "metadata_cache.json",
                                "Caché de metadatos: título, artista, álbum y duración",
                            ))
                            .child(file_row(
                                icons::MUSIC,
                                "*.m3u / *.m3u8",
                                "Playlists locales referenciadas",
                            ))
                            .child(divider())
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .justify_between()
                                    .gap(px(16.0))
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w(px(0.0))
                                            .text_size(theme::ts(10.5))
                                            .line_height(theme::lh(15.0))
                                            .text_color(theme::text_disabled())
                                            .child(
                                                "Los archivos locales y las entradas ya aprobadas se conservan; solo se reportan missing/failed.",
                                            ),
                                    )
                                    .child(import_button),
                            ),
                    ),
            )
            .into_any_element()
    }

    fn render_logs(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let subtitle = if self.logs.is_empty() {
            "Salida en tiempo real de las operaciones".to_string()
        } else {
            format!(
                "{} entrada(s) · salida en tiempo real de las operaciones",
                self.logs.len()
            )
        };
        let header = self.view_header("Logs", subtitle, cx);
        let clear_disabled = self.logs.is_empty();
        let clear_button = button(
            "clear-logs",
            "Limpiar",
            Some(icons::TRASH),
            ButtonKind::DangerGhost,
            clear_disabled,
            cx.listener(|this: &mut Self, _: &ClickEvent, _window, cx| {
                this.logs.clear();
                cx.notify();
            }),
        );

        let mut console = div()
            .id("logs-scroll")
            .track_scroll(&self.log_scroll)
            .flex()
            .flex_col()
            .flex_1()
            .min_h(px(0.0))
            .w_full()
            .overflow_y_scroll()
            .rounded(px(theme::CONTAINER_RADIUS))
            .bg(theme::bg())
            .border_1()
            .border_color(theme::border())
            .p(px(8.0));

        if self.logs.is_empty() {
            console = console.child(
                div()
                    .flex_1()
                    .flex()
                    .flex_col()
                    .items_center()
                    .justify_center()
                    .gap(px(8.0))
                    .py(px(40.0))
                    .child(svg_icon(icons::LOGS, 24.0, theme::text_disabled()))
                    .child(
                        div()
                            .text_size(theme::ts(12.5))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme::text_secondary())
                            .child("Sin registros todavía"),
                    )
                    .child(
                        div()
                            .text_size(theme::ts(11.0))
                            .text_color(theme::text_disabled())
                            .child("Las operaciones de playlists, importación y dependencias aparecerán aquí."),
                    ),
            );
        } else {
            for entry in &self.logs {
                console = console.child(log_row(entry));
            }
        }

        let mut page = div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h(px(0.0))
            .w_full()
            .child(header);
        if let Some(progress) = self.metadata_queue.provider_search_progress() {
            page = page.child(provider_search_progress_card(progress));
        }
        page.child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .px(px(24.0))
                .pb(px(10.0))
                .flex_shrink_0()
                .child(
                    div()
                        .text_size(theme::ts(10.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme::text_disabled())
                        .child("CONSOLA"),
                )
                .child(clear_button),
        )
        .child(
            div()
                .flex()
                .flex_col()
                .flex_1()
                .min_h(px(0.0))
                .px(px(24.0))
                .pb(px(20.0))
                .child(console),
        )
        .into_any_element()
    }

    fn render_settings(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let header = self.view_header(
            "Ajustes",
            "Preferencias, rutas, autenticación y mantenimiento".to_string(),
            cx,
        );
        let busy = self.busy.is_some();
        let updating = self.busy == Some(Operation::UpdateDeps);
        let checking_version = self.yt_dlp_checking;

        let feedback_element = if let Some(feedback) = &self.save_feedback {
            let color = if feedback.ok {
                theme::positive()
            } else {
                theme::error()
            };
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(6.0))
                .child(svg_icon(
                    if feedback.ok {
                        icons::CHECK
                    } else {
                        icons::WARNING
                    },
                    13.0,
                    color,
                ))
                .child(
                    div()
                        .text_size(theme::ts(11.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(color)
                        .child(feedback.message.clone()),
                )
                .into_any_element()
        } else {
            hint("Se guardan en soniq.db y se recargan al iniciar.").into_any_element()
        };

        let save_button = button(
            "save-settings",
            "Guardar ajustes",
            Some(icons::CHECK),
            ButtonKind::Primary,
            false,
            cx.listener(|this: &mut Self, _: &ClickEvent, _window, cx| {
                this.save_settings(cx);
            }),
        );

        let reset_button = button(
            "reset-settings",
            "Restablecer valores por defecto",
            Some(icons::WARNING),
            ButtonKind::DangerGhost,
            busy,
            cx.listener(|this: &mut Self, _: &ClickEvent, _window, cx| {
                this.open_confirm_modal(ConfirmAction::ResetSettings, cx);
            }),
        );

        // Valores actuales leídos de los structs (no de los inputs de texto).
        let playlist_retries_value = self.playlist_settings.retries as i64;
        let metadata_auto_write_threshold_value = self.metadata_settings.auto_write_threshold;
        let metadata_prefetch_concurrency_value =
            self.metadata_settings.prefetch_concurrency as i64;

        // ===== Tarjeta: Interfaz =====
        // Cambia el zoom de la tipografía de toda la app (se guarda en la
        // clave `app.ui_scale` y se aplica antes del primer render).
        let current_ui_scale = theme::ui_scale_percent();
        let mut ui_scale_chips = div()
            .flex()
            .flex_row()
            .flex_wrap()
            .items_center()
            .gap(px(6.0));
        for percent in theme::UI_SCALE_PRESETS {
            ui_scale_chips = ui_scale_chips.child(download_ui::option_chip(
                format!("settings-ui-scale-{percent}"),
                format!("{percent} %"),
                percent == current_ui_scale,
                cx.listener(move |this: &mut Self, _: &ClickEvent, _window, cx| {
                    this.set_ui_scale_option(percent, cx);
                }),
            ));
        }
        let interface_card = div()
            .min_w(px(0.0))
            .flex_shrink_0()
            .flex()
            .flex_col()
            .gap(px(14.0))
            .p(px(20.0))
            .rounded(px(theme::CONTAINER_RADIUS))
            .bg(theme::surface())
            .border_1()
            .border_color(theme::border())
            .child(section_label("INTERFAZ"))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(6.0))
                    .child(inspector_label("Zoom de texto"))
                    .child(ui_scale_chips),
            )
            .child(hint(
                "Escala la tipografía de toda la app. El cambio se aplica al instante y se recuerda al reiniciar.",
            ));

        // ===== Tarjeta: Descargas =====
        let downloads_card = div()
            .min_w(px(0.0))
            .flex_shrink_0()
            .flex()
            .flex_col()
            .gap(px(14.0))
            .p(px(20.0))
            .rounded(px(theme::CONTAINER_RADIUS))
            .bg(theme::surface())
            .border_1()
            .border_color(theme::border())
            .child(section_label("DESCARGAS"))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(6.0))
                    .child(inspector_label("Calidad por defecto"))
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .flex_wrap()
                            .items_center()
                            .gap(px(6.0))
                            .children(download_quality_chips(
                                self.download_settings.quality.clone(),
                                cx,
                            )),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(6.0))
                    .child(inspector_label("Formato por defecto"))
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .flex_wrap()
                            .items_center()
                            .gap(px(6.0))
                            .children(download_container_chips(
                                self.download_settings.container.clone(),
                                cx,
                            )),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .flex_wrap()
                    .items_center()
                    .gap(px(8.0))
                    .child(button(
                        "settings-download-embed-thumbnail",
                        if self.settings_download_embed_thumbnail {
                            "Incrustar portada (activado)"
                        } else {
                            "Incrustar portada"
                        },
                        None,
                        ButtonKind::Secondary,
                        false,
                        cx.listener(move |this: &mut Self, _: &ClickEvent, _window, _cx| {
                            this.settings_download_embed_thumbnail =
                                !this.settings_download_embed_thumbnail;
                        }),
                    ))
                    .child(button(
                        "settings-download-embed-metadata",
                        if self.settings_download_embed_metadata {
                            "Incrustar metadatos (activado)"
                        } else {
                            "Incrustar metadatos"
                        },
                        None,
                        ButtonKind::Secondary,
                        false,
                        cx.listener(move |this: &mut Self, _: &ClickEvent, _window, _cx| {
                            this.settings_download_embed_metadata =
                                !this.settings_download_embed_metadata;
                        }),
                    )),
            );

        // ===== Tarjeta: Playlists =====
        let playlists_card = div()
            .min_w(px(0.0))
            .flex_shrink_0()
            .flex()
            .flex_col()
            .gap(px(14.0))
            .p(px(20.0))
            .rounded(px(theme::CONTAINER_RADIUS))
            .bg(theme::surface())
            .border_1()
            .border_color(theme::border())
            .child(section_label("PLAYLISTS"))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(6.0))
                    .child(inspector_label("Calidad por defecto"))
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .flex_wrap()
                            .items_center()
                            .gap(px(6.0))
                            .children(playlist_quality_chips(
                                self.playlist_settings.quality.clone(),
                                cx,
                            )),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(6.0))
                    .child(inspector_label("Formato por defecto"))
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .flex_wrap()
                            .items_center()
                            .gap(px(6.0))
                            .children(playlist_container_chips(
                                self.playlist_settings.container.clone(),
                                cx,
                            )),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(6.0))
                    .child(inspector_label("Reintentos (0-5)"))
                    .child(stepper_row(
                        "settings-playlist-retries",
                        playlist_retries_value,
                        0,
                        5,
                        cx,
                        Self::bump_settings_retries,
                    )),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(6.0))
                    .child(inspector_label("Pistas por página (10-1000)"))
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .flex_wrap()
                            .items_center()
                            .gap(px(6.0))
                            .children(page_size_chips(
                                "settings-playlist-page-size",
                                self.playlist_page_size,
                                1000,
                                cx,
                                Self::set_playlist_page_size_option,
                            )),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .flex_wrap()
                    .items_center()
                    .gap(px(8.0))
                    .child(button(
                        "settings-playlist-embed-thumbnail",
                        if self.settings_playlist_embed_thumbnail {
                            "Incrustar portada (activado)"
                        } else {
                            "Incrustar portada"
                        },
                        None,
                        ButtonKind::Secondary,
                        false,
                        cx.listener(move |this: &mut Self, _: &ClickEvent, _window, _cx| {
                            this.settings_playlist_embed_thumbnail =
                                !this.settings_playlist_embed_thumbnail;
                        }),
                    ))
                    .child(button(
                        "settings-playlist-embed-metadata",
                        if self.settings_playlist_embed_metadata {
                            "Incrustar metadatos (activado)"
                        } else {
                            "Incrustar metadatos"
                        },
                        None,
                        ButtonKind::Secondary,
                        false,
                        cx.listener(move |this: &mut Self, _: &ClickEvent, _window, _cx| {
                            this.settings_playlist_embed_metadata =
                                !this.settings_playlist_embed_metadata;
                        }),
                    ))
                    .child(button(
                        "settings-playlist-skip-existing",
                        if self.settings_playlist_skip_existing {
                            "Omitir ya descargadas (activado)"
                        } else {
                            "Omitir ya descargadas"
                        },
                        None,
                        ButtonKind::Secondary,
                        false,
                        cx.listener(move |this: &mut Self, _: &ClickEvent, _window, _cx| {
                            this.settings_playlist_skip_existing =
                                !this.settings_playlist_skip_existing;
                        }),
                    )),
            );

        // ===== Tarjeta: Metadata =====
        let metadata_card = div()
            .min_w(px(0.0))
            .flex_shrink_0()
            .flex()
            .flex_col()
            .gap(px(14.0))
            .p(px(20.0))
            .rounded(px(theme::CONTAINER_RADIUS))
            .bg(theme::surface())
            .border_1()
            .border_color(theme::border())
            .child(section_label("METADATA"))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(6.0))
                    .child(inspector_label("Umbral auto-write (0-100)"))
                    .child(div().flex().flex_row().items_center().gap(px(8.0)).child(
                        button(
                            "settings-metadata-auto-write-threshold-minus",
                            "−",
                            None,
                            ButtonKind::Secondary,
                            metadata_auto_write_threshold_value <= 0,
                            cx.listener(|this: &mut Self, _: &ClickEvent, _window, cx| {
                                this.bump_settings_auto_write_threshold(-1, cx);
                            }),
                        ),
                    ).child(
                        div()
                            .w(px(72.0))
                            .flex_shrink_0()
                            .child(self.settings_metadata_auto_write_threshold_input.clone()),
                    ).child(
                        button(
                            "settings-metadata-auto-write-threshold-plus",
                            "+",
                            None,
                            ButtonKind::Secondary,
                            metadata_auto_write_threshold_value >= 100,
                            cx.listener(|this: &mut Self, _: &ClickEvent, _window, cx| {
                                this.bump_settings_auto_write_threshold(1, cx);
                            }),
                        ),
                    ))
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(6.0))
                    .child(inspector_label("Prefetch en paralelo (1-10)"))
                    .child(stepper_row(
                        "settings-metadata-prefetch-concurrency",
                        metadata_prefetch_concurrency_value,
                        1,
                        10,
                        cx,
                        Self::bump_settings_prefetch_concurrency,
                    ))
                    .child(hint(
                        "Canciones analizadas de fondo a la vez; cada proveedor aplica su propio rate limit global.",
                    )),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(6.0))
                    .child(inspector_label("Archivos por página (25-1000)"))
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .flex_wrap()
                            .items_center()
                            .gap(px(6.0))
                            .children(page_size_chips(
                                "settings-metadata-page-size",
                                self.metadata_page_size,
                                1000,
                                cx,
                                Self::set_metadata_page_size_option,
                            )),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .flex_wrap()
                    .items_center()
                    .gap(px(8.0))
                    .child(button(
                        "settings-metadata-prefetch-lyrics",
                        if self.settings_metadata_prefetch_lyrics {
                            "Prefetch de letras (activado)"
                        } else {
                            "Prefetch de letras"
                        },
                        None,
                        ButtonKind::Secondary,
                        false,
                        cx.listener(move |this: &mut Self, _: &ClickEvent, _window, _cx| {
                            this.settings_metadata_prefetch_lyrics =
                                !this.settings_metadata_prefetch_lyrics;
                        }),
                    ))
                    .child(button(
                        "settings-metadata-auto-write",
                        if self.settings_metadata_auto_write_enabled {
                            "Auto-write activado (activado)"
                        } else {
                            "Auto-write activado"
                        },
                        None,
                        ButtonKind::Secondary,
                        false,
                        cx.listener(move |this: &mut Self, _: &ClickEvent, _window, _cx| {
                            this.settings_metadata_auto_write_enabled =
                                !this.settings_metadata_auto_write_enabled;
                        }),
                    )),
            );

        // ===== Tarjeta: Rutas de herramientas =====
        let routes_card = div()
            .min_w(px(0.0))
            .flex_shrink_0()
            .flex()
            .flex_col()
            .gap(px(12.0))
            .p(px(20.0))
            .rounded(px(theme::CONTAINER_RADIUS))
            .bg(theme::surface())
            .border_1()
            .border_color(theme::border())
            .child(section_label("RUTAS DE HERRAMIENTAS"))
            .child(settings_row("yt-dlp", &self.yt_dlp_input))
            .child(settings_row("ffmpeg", &self.ffmpeg_input))
            .child(settings_row("cookies.txt", &self.cookies_input))
            .child(settings_row("Spotify uv/venv", &self.spotify_input));

        // ===== Tarjeta: Autenticación YouTube =====
        let cookies_card = div()
            .min_w(px(0.0))
            .flex_shrink_0()
            .flex()
            .flex_col()
            .gap(px(14.0))
            .p(px(20.0))
            .rounded(px(theme::CONTAINER_RADIUS))
            .bg(theme::surface())
            .border_1()
            .border_color(theme::border())
            .child(section_label("AUTENTICACIÓN YOUTUBE"))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(3.0))
                    .child(
                        div()
                            .text_size(theme::ts(12.5))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme::text())
                            .child("Estado de cookies"),
                    )
                    .child(
                        div()
                            .text_size(theme::ts(11.0))
                            .text_color(theme::text_secondary())
                            .child(format!(
                                "{} {}",
                                self.cookies_status,
                                self.cookies_configured_at
                                    .as_deref()
                                    .map(|at| format!("({at})"))
                                    .unwrap_or_default()
                            )),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(8.0))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.0))
                            .child(self.cookies_input.clone()),
                    )
                    .child(button(
                        "settings-import-cookies",
                        "Importar cookies",
                        None,
                        ButtonKind::Secondary,
                        busy,
                        cx.listener(move |this: &mut Self, _: &ClickEvent, _window, cx| {
                            this.start_import_cookies(cx);
                        }),
                    ))
                    .child(button(
                        "settings-delete-cookies",
                        "Eliminar cookies",
                        None,
                        ButtonKind::DangerGhost,
                        busy || self.cookies_status == "No configurado",
                        cx.listener(|this: &mut Self, _: &ClickEvent, _window, cx| {
                            this.start_delete_cookies(cx);
                        }),
                    )),
            )
            .child(hint(
                "Las descargas de YouTube usan cookies.txt si está configurado. El archivo se lee en cada descarga y no se modifica.",
            ));

        // ===== Tarjeta: Versión de yt-dlp =====
        let yt_dlp_card = div()
            .min_w(px(0.0))
            .flex_shrink_0()
            .flex()
            .flex_col()
            .gap(px(14.0))
            .p(px(20.0))
            .rounded(px(theme::CONTAINER_RADIUS))
            .bg(theme::surface())
            .border_1()
            .border_color(theme::border())
            .child(section_label("VERSIÓN DE YT-DLP"))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(8.0))
                    .child(
                        div()
                            .text_size(theme::ts(12.5))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme::text())
                            .child("Versión instalada"),
                    )
                    .child(
                        div()
                            .text_size(theme::ts(11.0))
                            .font_family("Consolas")
                            .text_color(theme::text_secondary())
                            .child(
                                self.yt_dlp_version
                                    .as_deref()
                                    .unwrap_or("No consultada")
                                    .to_string(),
                            ),
                    )
                    .child(button(
                        "settings-check-yt-dlp-version",
                        if checking_version {
                            "Consultando…"
                        } else {
                            "Consultar versión"
                        },
                        Some(icons::SYNC),
                        ButtonKind::Secondary,
                        busy || checking_version,
                        cx.listener(|this: &mut Self, _: &ClickEvent, _window, cx| {
                            this.start_check_yt_dlp_version(cx);
                        }),
                    )),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(6.0))
                    .child(if self.yt_dlp_update_available {
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(4.0))
                            .child(svg_icon(icons::WARNING, 13.0, theme::warning()))
                            .child(
                                div()
                                    .text_size(theme::ts(10.5))
                                    .text_color(theme::warning())
                                    .child("Hay una actualización disponible"),
                            )
                            .into_any_element()
                    } else if self.yt_dlp_version.is_some() {
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(4.0))
                            .child(svg_icon(icons::CHECK, 13.0, theme::positive()))
                            .child(
                                div()
                                    .text_size(theme::ts(10.5))
                                    .text_color(theme::positive())
                                    .child("Actualizado"),
                            )
                            .into_any_element()
                    } else {
                        div().into_any_element()
                    }),
            )
            .child(hint(
                "La versión instalada se consulta con `yt-dlp --version`; el aviso compara contra la última release de GitHub.",
            ));

        // ===== Tarjeta: Mantenimiento =====
        let mut maintenance_card = div()
            .w_full()
            .flex_shrink_0()
            .flex()
            .flex_col()
            .gap(px(14.0))
            .p(px(20.0))
            .rounded(px(theme::CONTAINER_RADIUS))
            .bg(theme::surface())
            .border_1()
            .border_color(theme::border())
            .child(section_label("MANTENIMIENTO"))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap(px(16.0))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(3.0))
                            .flex_1()
                            .min_w(px(0.0))
                            .child(
                                div()
                                    .text_size(theme::ts(12.5))
                                    .line_height(theme::lh(17.0))
                                    .text_color(theme::text())
                                    .child("Actualizar dependencias"),
                            )
                            .child(hint(
                                "Actualiza yt-dlp con `pip install --upgrade yt-dlp` usando el Python de su entorno, y spotifyscraper en el entorno Spotify. Corre en segundo plano, sin ventanas de consola; la salida va a Logs.",
                            )),
                    )
                    .child(button(
                        "update-deps-btn",
                        if updating {
                            "Actualizando…"
                        } else {
                            "update-deps"
                        },
                        Some(icons::SYNC),
                        ButtonKind::Secondary,
                        busy,
                        cx.listener(|this: &mut Self, _: &ClickEvent, _window, cx| {
                            this.start_update_deps(cx);
                        }),
                    )),
            );

        if let Some((ok, message)) = &self.update_deps_result {
            let color = if *ok {
                theme::positive()
            } else {
                theme::error()
            };
            maintenance_card = maintenance_card.child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(7.0))
                    .child(svg_icon(
                        if *ok { icons::CHECK } else { icons::WARNING },
                        14.0,
                        color,
                    ))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.0))
                            .text_size(theme::ts(11.0))
                            .line_height(theme::lh(15.0))
                            .text_color(color)
                            .child(message.clone()),
                    ),
            );
        }

        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h(px(0.0))
            .w_full()
            .child(header)
            .child(
                div()
                    .id("settings-scroll")
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_h(px(0.0))
                    .track_scroll(&self.settings_scroll)
                    .overflow_y_scroll()
                    .px(px(24.0))
                    .pb(px(24.0))
                    .child(
                        div()
                            .w_full()
                            .flex()
                            .flex_col()
                            .gap(px(16.0))
                            .child(
                                // Dos columnas verticales con las tarjetas
                                // repartidas por altura para evitar huecos.
                                div()
                                    .w_full()
                                    .flex()
                                    .flex_row()
                                    .items_start()
                                    .gap(px(16.0))
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w(px(0.0))
                                            .flex()
                                            .flex_col()
                                            .gap(px(16.0))
                                            .child(interface_card)
                                            .child(downloads_card)
                                            .child(playlists_card)
                                            .child(metadata_card),
                                    )
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w(px(0.0))
                                            .flex()
                                            .flex_col()
                                            .gap(px(16.0))
                                            .child(routes_card)
                                            .child(cookies_card)
                                            .child(yt_dlp_card)
                                            .child(maintenance_card),
                                    ),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .justify_between()
                                    .gap(px(14.0))
                                    .min_h(px(32.0))
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w(px(0.0))
                                            .flex()
                                            .items_center()
                                            .child(feedback_element),
                                    )
                                    .child(
                                        div()
                                            .flex()
                                            .flex_row()
                                            .gap(px(8.0))
                                            .child(save_button)
                                            .child(reset_button),
                                    ),
                            ),
                    ),
            )
            .into_any_element()
    }

    fn render_inspector(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let close_button = icon_button(
            "close-inspector",
            icons::CLOSE,
            false,
            false,
            cx.listener(|this: &mut Self, _: &ClickEvent, _window, cx| {
                this.inspector_open = false;
                cx.notify();
            }),
        );

        let mut body = div()
            .id("inspector-scroll")
            .track_scroll(&self.inspector_scroll)
            .flex()
            .flex_col()
            .gap(px(14.0))
            .flex_1()
            .min_h(px(0.0))
            .overflow_y_scroll()
            .px(px(16.0))
            .py(px(14.0));

        match self.selected_summary().cloned() {
            Some(summary) => {
                let (approval_label, approval_tone) = summary.approval_status();

                let mut playlist_section = div()
                    .flex()
                    .flex_col()
                    .gap(px(8.0))
                    .flex_shrink_0()
                    .child(section_label("PLAYLIST"))
                    .child(
                        div()
                            .text_size(theme::ts(14.0))
                            .line_height(theme::lh(19.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme::text())
                            .whitespace_normal()
                            .child(summary.record.title.clone()),
                    )
                    .child(
                        div()
                            .font_family("Consolas")
                            .text_size(theme::ts(10.5))
                            .line_height(theme::lh(15.0))
                            .text_color(theme::text_secondary())
                            .whitespace_normal()
                            .child(summary.record.m3u_path.clone()),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(8.0))
                            .child(inspector_label("Estado"))
                            .child(badge(approval_label, approval_tone)),
                    )
                    .child(inspector_field(
                        "Snapshot aprobado",
                        &summary
                            .snapshot_version
                            .map(|version| format!("v{version}"))
                            .unwrap_or_else(|| "Sin snapshot".to_string()),
                        if summary.is_approved() {
                            theme::text()
                        } else {
                            theme::text_secondary()
                        },
                        false,
                    ))
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .flex_wrap()
                            .gap(px(6.0))
                            .child(stat_pill("Pendientes", summary.pending, Tone::Warning))
                            .child(stat_pill("Descargadas", summary.downloaded, Tone::Success))
                            .child(stat_pill("Missing", summary.missing, Tone::Warning))
                            .child(stat_pill("Fallidas", summary.failed, Tone::Error)),
                    )
                    .child(inspector_field(
                        "Carpeta vinculada",
                        summary
                            .record
                            .linked_folder
                            .as_deref()
                            .unwrap_or("Sin carpeta vinculada"),
                        if summary.record.linked_folder.is_some() {
                            theme::text()
                        } else {
                            theme::text_secondary()
                        },
                        false,
                    ))
                    .child(inspector_field(
                        "source_key",
                        &summary.record.source_key,
                        theme::text_secondary(),
                        true,
                    ));

                playlist_section = playlist_section.child(divider());
                body = body.child(playlist_section);

                // YouTube: URL remota + fetch real (panel JSON sigue siendo el modo manual).
                let fetch_busy = self.busy.is_some();
                let youtube_card = div()
                    .flex()
                    .flex_col()
                    .gap(px(8.0))
                    .flex_shrink_0()
                    .child(section_label("YOUTUBE"))
                    .child(hint(
                        "URL de la playlist remota. «Obtener y sincronizar» resuelve el videoId de las entradas locales del .m3u y aplica el diff.",
                    ))
                    .child(self.youtube_input.clone())
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .flex_wrap()
                            .gap(px(6.0))
                            .child(button(
                                "youtube-save",
                                "Guardar URL",
                                None,
                                ButtonKind::Ghost,
                                fetch_busy,
                                cx.listener(
                                    |this: &mut Self, _: &ClickEvent, _window, cx| {
                                        this.save_selected_youtube_url(cx);
                                        this.push_log(
                                            LogLevel::Success,
                                            "URL de YouTube guardada.",
                                        );
                                        cx.notify();
                                    },
                                ),
                            ))
                            .child(button(
                                "youtube-fetch",
                                "Obtener y sincronizar",
                                Some(icons::SYNC),
                                ButtonKind::Primary,
                                fetch_busy,
                                cx.listener(
                                    |this: &mut Self, _: &ClickEvent, _window, cx| {
                                        this.start_fetch_sync(false, cx);
                                    },
                                ),
                            ))
                            .child(button(
                                "youtube-dry",
                                "Dry-run",
                                Some(icons::DRY_RUN),
                                ButtonKind::Secondary,
                                fetch_busy,
                                cx.listener(
                                    |this: &mut Self, _: &ClickEvent, _window, cx| {
                                        this.start_fetch_sync(true, cx);
                                    },
                                ),
                            )),
                    );
                body = body.child(youtube_card);
                body = body.child(divider());

                // Pista seleccionada.
                let selected_track = self.selected_track().cloned();
                body = body.child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(9.0))
                        .flex_shrink_0()
                        .child(section_label("PISTA SELECCIONADA"))
                        .when_some(selected_track, |el, track| {
                            let tone = tone_for_track_status(track.status);
                            let status_label = label_for_track_status(track.status);
                            el.child(
                                div()
                                    .text_size(theme::ts(13.5))
                                    .line_height(theme::lh(18.0))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(theme::text())
                                    .whitespace_normal()
                                    .child(if track.title.is_empty() {
                                        "(sin título)".to_string()
                                    } else {
                                        track.title.clone()
                                    }),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .gap(px(8.0))
                                    .flex_wrap()
                                    .child(badge(status_label, tone))
                                    .child(
                                        div()
                                            .font_family("Consolas")
                                            .text_size(theme::ts(10.0))
                                            .text_color(theme::text_secondary())
                                            .child(track.video_id.clone()),
                                    ),
                            )
                            .child(inspector_field(
                                "Artista",
                                if track.artist.is_empty() {
                                    "Sin artista"
                                } else {
                                    track.artist.as_str()
                                },
                                if track.artist.is_empty() {
                                    theme::text_secondary()
                                } else {
                                    theme::text()
                                },
                                false,
                            ))
                            .when(!track.album.is_empty(), |el| {
                                el.child(inspector_field(
                                    "Álbum",
                                    &track.album,
                                    theme::text(),
                                    false,
                                ))
                            })
                            // ------------------------------------------------------------------
                            // Edición manual de metadatos (Etapa 7)
                            // ------------------------------------------------------------------
                            .child(divider())
                            .child(section_label("EDICIÓN MANUAL"))
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .gap(px(8.0))
                                    .flex_shrink_0()
                                    .child(
                                        div()
                                            .text_size(theme::ts(9.5))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(theme::text_disabled())
                                            .child("TÍTULO"),
                                    )
                                    .child(self.inspector_edit_title.clone())
                                    .child(
                                        div()
                                            .text_size(theme::ts(9.5))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(theme::text_disabled())
                                            .child("ARTISTA"),
                                    )
                                    .child(self.inspector_edit_artist.clone())
                                    .child(
                                        div()
                                            .text_size(theme::ts(9.5))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(theme::text_disabled())
                                            .child("ÁLBUM"),
                                    )
                                    .child(self.inspector_edit_album.clone())
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .flex_wrap()
                                    .gap(px(6.0))
                                    .flex_shrink_0()
                                    .child(button(
                                        "inspector-save-manual",
                                        "Guardar edición manual",
                                        None,
                                        ButtonKind::Ghost,
                                        self.busy.is_some(),
                                        cx.listener(
                                            |this: &mut Self, _: &ClickEvent, _window, cx| {
                                                this.save_manual_edit(cx);
                                            },
                                        ),
                                    ))
                                    .when(
                                        track.status == TrackStatus::Pending
                                            && track.local_path.is_some(),
                                        |el| {
                                            el.child(button(
                                                "inspector-accept-metadata",
                                                "Aceptar metadatos",
                                                Some(icons::APPROVE),
                                                ButtonKind::Secondary,
                                                self.busy.is_some(),
                                                cx.listener(
                                                    |this: &mut Self,
                                                     _: &ClickEvent,
                                                     _window,
                                                     cx| {
                                                        this.start_accept_metadata(cx);
                                                    },
                                                ),
                                            ))
                                        },
                                    )
                                    .when(track.status == TrackStatus::Pending, |el| {
                                        el.child(button(
                                            "inspector-rescan",
                                            "Re-escaneo",
                                            Some(icons::SYNC),
                                            ButtonKind::Secondary,
                                            self.busy.is_some(),
                                            cx.listener(
                                                |this: &mut Self, _: &ClickEvent, _window, cx| {
                                                    this.start_rescan_metadata(cx);
                                                },
                                            ),
                                        ))
                                    })
                            )
                            // Candidatos del re-escaneo (top-5).
                            .when(
                                self.inspector_candidates.is_some()
                                    && self
                                        .inspector_candidate_video_id
                                        .as_deref()
                                        == Some(track.video_id.as_str()),
                                |el| {
                                    let candidates = self
                                        .inspector_candidates
                                        .as_ref()
                                        .map(Vec::as_slice)
                                        .unwrap_or(&[]);
                                    if !candidates.is_empty() {
                                        let candidate_buttons: Vec<AnyElement> = candidates
                                            .iter()
                                            .enumerate()
                                            .map(|(idx, pick)| {
                                                let provider = pick.source.as_str();
                                                let score = pick.confidence_or_zero() * 100.0;
                                                let label = format!(
                                                    "{provider} · {score:.0}%  |  {} - {}",
                                                    pick.artist, pick.title
                                                );
                                                let pick_for_click = pick.clone();
                                                button(
                                                    format!("inspector-apply-{idx}"),
                                                    label,
                                                    None,
                                                    ButtonKind::Ghost,
                                                    self.busy.is_some(),
                                                    cx.listener(
                                                        move |this: &mut Self, _: &ClickEvent, _window, cx| {
                                                            this.start_apply_candidate(cx, pick_for_click.clone());
                                                        },
                                                    ),
                                                )
                                                .into_any_element()
                                            })
                                            .collect();
                                        el.child(divider())
                                            .child(section_label("CANDIDATOS (TOP-5)"))
                                            .child(
                                                div()
                                                    .flex()
                                                    .flex_col()
                                                    .gap(px(5.0))
                                                    .flex_shrink_0()
                                                    .children(candidate_buttons),
                                            )
                                    } else {
                                        el
                                    }
                                },
                            )
                            .child(inspector_field(
                                "Proveedor de match",
                                self.inspector_provider
                                    .as_deref()
                                    .unwrap_or("No registrado"),
                                if self.inspector_provider.is_some() {
                                    theme::text()
                                } else {
                                    theme::text_secondary()
                                },
                                false,
                            ))
                            .child(inspector_field(
                                "Ruta local",
                                track.local_path.as_deref().unwrap_or("Sin ruta local"),
                                if track.local_path.is_some() {
                                    theme::text()
                                } else {
                                    theme::text_secondary()
                                },
                                true,
                            ))
                            .child(match &track.last_error {
                                Some(error) => {
                                    inspector_field("Último error", error, theme::error(), false)
                                }
                                None => inspector_field(
                                    "Último error",
                                    "Ninguno",
                                    theme::text_secondary(),
                                    false,
                                ),
                            })
                            .when_some(track.metadata_score, |el, score| {
                                el.child(inspector_field(
                                    "Calidad de match",
                                    &format!("{:.0}%", (score * 100.0).clamp(0.0, 100.0)),
                                    theme::text(),
                                    false,
                                ))
                            })
                        })
                        .when(self.selected_track().is_none(), |el| {
                            el.child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .gap(px(4.0))
                                    .p(px(12.0))
                                    .rounded(px(theme::CONTAINER_RADIUS))
                                    .bg(theme::bg())
                                    .border_1()
                                    .border_color(theme::border())
                                    .child(
                                        div()
                                            .text_size(theme::ts(11.5))
                                            .text_color(theme::text_secondary())
                                            .child("Ninguna pista seleccionada"),
                                    )
                                    .child(
                                        div()
                                            .text_size(theme::ts(10.5))
                                            .line_height(theme::lh(15.0))
                                            .text_color(theme::text_disabled())
                                            .child(
                                                "Selecciona una pista en la lista para ver su estado, proveedor, ruta local y último error.",
                                            ),
                                    ),
                            )
                        }),
                );
            }
            None => {
                body = body.child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(6.0))
                        .p(px(14.0))
                        .rounded(px(theme::CONTAINER_RADIUS))
                        .bg(theme::bg())
                        .border_1()
                        .border_color(theme::border())
                        .child(
                            div()
                                .text_size(theme::ts(12.0))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(theme::text_secondary())
                                .child("Sin playlist seleccionada"),
                        )
                        .child(
                            div()
                                .text_size(theme::ts(10.5))
                                .line_height(theme::lh(15.0))
                                .text_color(theme::text_disabled())
                                .child(
                                    "Importa tu estado heredado o elige una playlist para inspeccionar su snapshot y sus pistas.",
                                ),
                        ),
                );
            }
        }

        div()
            .w(px(theme::inspector_width()))
            .h_full()
            .flex_shrink_0()
            .flex()
            .flex_col()
            .bg(theme::surface())
            .border_l_1()
            .border_color(theme::border())
            .child(
                div()
                    .h(px(58.0))
                    .flex_shrink_0()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .px(px(16.0))
                    .border_b_1()
                    .border_color(theme::border())
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(8.0))
                            .child(svg_icon(icons::INSPECTOR, 15.0, theme::text_secondary()))
                            .child(
                                div()
                                    .text_size(theme::ts(13.0))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(theme::text())
                                    .child("Inspector"),
                            ),
                    )
                    .child(close_button),
            )
            .child(body)
            .into_any_element()
    }

    /// Diálogo modal de metadatos para una pista pendiente (estilo YouTube
    /// Downloader): campos editables, re-escaneo de proveedores, lista de
    /// candidatos seleccionables y guardado/aplicación.
    fn render_pending_modal(&mut self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let video_id = self.pending_modal_track.clone()?;
        let track = self
            .tracks
            .iter()
            .find(|track| track.video_id == video_id)
            .cloned();
        let busy = self.busy.is_some();
        let title_value = self.pending_modal_title.read(cx).value();
        let artist_value = self.pending_modal_artist.read(cx).value();
        let can_save = !busy && !title_value.trim().is_empty();
        let has_local = track
            .as_ref()
            .and_then(|track| track.local_path.as_deref())
            .is_some();
        let selected = self.pending_modal_selected_candidate;
        let error = self.pending_modal_error.clone();
        let scanned = self.pending_modal_candidate_video_id.as_deref() == Some(video_id.as_str());
        let candidates: Vec<MatchCandidate> = if scanned {
            self.pending_modal_candidates.clone().unwrap_or_default()
        } else {
            Vec::new()
        };
        let status_label = track
            .as_ref()
            .map(|track| label_for_track_status(track.status))
            .unwrap_or("pending");
        let status_tone = track
            .as_ref()
            .map(|track| tone_for_track_status(track.status))
            .unwrap_or(Tone::Warning);
        let score_line = track
            .as_ref()
            .and_then(|track| track.metadata_score)
            .map(|score| format!("Score actual: {:.0}%", (score * 100.0).clamp(0.0, 100.0)));
        let file_line = track
            .as_ref()
            .and_then(|track| track.local_path.as_deref())
            .and_then(|path| std::path::Path::new(path).file_name())
            .map(|name| name.to_string_lossy().into_owned());
        let provider_line = self.inspector_provider.clone();
        let header_title = track
            .as_ref()
            .map(|track| track.title.clone())
            .filter(|title| !title.trim().is_empty())
            .unwrap_or_else(|| "Pista pendiente".to_string());

        let close_button = icon_button(
            "pending-modal-close-x",
            icons::CLOSE,
            false,
            false,
            cx.listener(|this: &mut Self, _: &ClickEvent, _window, cx| {
                this.close_pending_modal(cx);
            }),
        );

        let mut header_meta = div()
            .flex()
            .flex_col()
            .gap(px(2.0))
            .min_w(px(0.0))
            .flex_1()
            .child(section_label("METADATOS DE PISTA"))
            .child(
                div()
                    .text_size(theme::ts(15.0))
                    .line_height(theme::lh(20.0))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme::text())
                    .whitespace_nowrap()
                    .truncate()
                    .child(header_title),
            )
            .child(
                div()
                    .font_family("Consolas")
                    .text_size(theme::ts(10.5))
                    .text_color(theme::text_secondary())
                    .child(format!("YouTube · {video_id}")),
            );
        if score_line.is_some() || provider_line.is_some() || file_line.is_some() {
            let mut meta_row = div()
                .flex()
                .flex_row()
                .flex_wrap()
                .items_center()
                .gap(px(8.0));
            if let Some(score_line) = score_line {
                meta_row = meta_row.child(
                    div()
                        .text_size(theme::ts(10.5))
                        .text_color(theme::text_secondary())
                        .child(score_line),
                );
            }
            if let Some(provider) = provider_line {
                meta_row = meta_row.child(
                    div()
                        .text_size(theme::ts(10.5))
                        .text_color(theme::text_secondary())
                        .child(format!("Proveedor: {}", provider_label(&provider))),
                );
            }
            if let Some(file) = file_line {
                meta_row = meta_row.child(
                    div()
                        .font_family("Consolas")
                        .text_size(theme::ts(10.0))
                        .text_color(theme::text_disabled())
                        .truncate()
                        .child(file),
                );
            }
            header_meta = header_meta.child(meta_row);
        }

        let header = div()
            .flex()
            .flex_row()
            .items_start()
            .gap(px(12.0))
            .px(px(20.0))
            .py(px(16.0))
            .border_b_1()
            .border_color(theme::border())
            .child(
                div()
                    .mt(px(2.0))
                    .size(px(32.0))
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(px(theme::CONTROL_RADIUS))
                    .bg(theme::accent_soft())
                    .child(svg_icon(icons::MUSIC, 16.0, theme::accent())),
            )
            .child(header_meta)
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(6.0))
                    .flex_shrink_0()
                    .child(badge(status_label, status_tone))
                    .child(close_button),
            );

        let field = |label: &'static str, input: Entity<TextInput>| {
            div()
                .flex()
                .flex_col()
                .gap(px(5.0))
                .flex_1()
                .min_w(px(0.0))
                .child(
                    div()
                        .text_size(theme::ts(9.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme::text_disabled())
                        .child(label.to_uppercase()),
                )
                .child(input)
        };

        let mut body = div()
            .id("pending-modal-scroll")
            .track_scroll(&self.pending_modal_scroll)
            .flex()
            .flex_col()
            .gap(px(12.0))
            .flex_1()
            .min_h(px(0.0))
            .overflow_y_scroll()
            .px(px(20.0))
            .py(px(16.0))
            .child(field("Título", self.pending_modal_title.clone()))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .gap(px(10.0))
                    .child(field("Artista", self.pending_modal_artist.clone()))
                    .child(field("Álbum", self.pending_modal_album.clone())),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .gap(px(10.0))
                    .child(field("Album artista", self.pending_modal_album_artist.clone()))
                    .child(field("Género", self.pending_modal_genre.clone())),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .gap(px(10.0))
                    .child(field("Año", self.pending_modal_year.clone()))
                    .child(field("Track", self.pending_modal_track_number.clone()))
                    .child(field("Disc", self.pending_modal_disc_number.clone())),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(5.0))
                    .flex_1()
                    .min_w(px(0.0))
                    .child(
                        div()
                            .text_size(theme::ts(9.5))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme::text_disabled())
                            .child("URL DE PORTADA"),
                    )
                    .child(self.pending_modal_cover_url.clone())
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(6.0))
                            .child(button(
                                "pending-modal-clear-cover",
                                if self.pending_modal_clear_cover {
                                    "Portada se quitará al guardar"
                                } else {
                                    "Quitar portada"
                                },
                                None,
                                ButtonKind::Ghost,
                                busy,
                                cx.listener(|this: &mut Self, _: &ClickEvent, _window, cx| {
                                    this.pending_modal_clear_cover = !this.pending_modal_clear_cover;
                                    this.pending_modal_cover_url
                                        .update(cx, |input, cx| input.set_value(String::new(), cx));
                                    this.pending_modal_error = None;
                                    cx.notify();
                                }),
                            )),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(5.0))
                    .flex_1()
                    .min_w(px(0.0))
                    .child(
                        div()
                            .text_size(theme::ts(9.5))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme::text_disabled())
                            .child("LETRAS (LRC)"),
                    )
                    .child(self.pending_modal_lyrics.clone()),
            );

        // Portada y letras actuales del archivo (lectura local, solo lectura).
        if let Some(local) = self.pending_modal_local.clone() {
            // C3 (Y9): la portada embebida se muestra como imagen real
            // (decodificando su mime), igual que en Inspect.
            let cover_block = if let Some(cover) = &local.cover {
                let format =
                    ImageFormat::from_mime_type(&cover.mime).unwrap_or(ImageFormat::Png);
                let image = Image::from_bytes(format, cover.data.clone());
                div()
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap(px(6.0))
                    .child(
                        img(ImageSource::Image(std::sync::Arc::new(image)))
                            .size(px(88.0))
                            .rounded(px(4.0))
                            .object_fit(ObjectFit::Cover)
                            .border_1()
                            .border_color(theme::border()),
                    )
                    .child(
                        div()
                            .text_size(theme::ts(9.5))
                            .text_color(theme::text_disabled())
                            .whitespace_normal()
                            .child(format!(
                                "{} · {} · {}x{}",
                                cover.mime,
                                cover.format.as_deref().unwrap_or("?"),
                                cover.width,
                                cover.height
                            )),
                    )
            } else {
                div()
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap(px(6.0))
                    .child(svg_icon(icons::MUSIC, 32.0, theme::text_disabled()))
                    .child(
                        div()
                            .text_size(theme::ts(9.5))
                            .text_color(theme::text_disabled())
                            .child("Sin portada embebida"),
                    )
            };
            let lyrics_preview = if local.tags.lyrics.trim().is_empty() {
                "Sin letras en el archivo.".to_string()
            } else {
                local.tags.lyrics.clone()
            };
            body = body.child(
                div()
                    .flex()
                    .flex_row()
                    .items_start()
                    .gap(px(10.0))
                    .p(px(10.0))
                    .rounded(px(theme::CONTROL_RADIUS))
                    .bg(theme::bg())
                    .border_1()
                    .border_color(theme::border())
                    .child(cover_block)
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .flex_1()
                            .min_w(px(0.0))
                            .gap(px(4.0))
                            .child(section_label("ACTUAL EN EL ARCHIVO"))
                            .child(
                                div()
                                    .text_size(theme::ts(11.0))
                                    .line_height(theme::lh(15.0))
                                    .text_color(theme::text_secondary())
                                    .whitespace_normal()
                                    .child(lyrics_preview),
                            ),
                    ),
            );
        }

        body = body.child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(8.0))
                .child(button(
                    "pending-modal-rescan",
                    "Re-escanear proveedores",
                    Some(icons::SYNC),
                    ButtonKind::Secondary,
                    busy,
                    cx.listener(|this: &mut Self, _: &ClickEvent, _window, cx| {
                        this.start_modal_rescan(cx);
                    }),
                ))
                // C6 (Y9): re-consulta letras sincronizadas con el título/artista
                // actuales y rellena el textarea.
                .child(button(
                    "pending-modal-refetch-lyrics",
                    "Re-consultar letras",
                    None,
                    ButtonKind::Secondary,
                    busy,
                    cx.listener(|this: &mut Self, _: &ClickEvent, _window, cx| {
                        this.refetch_modal_lyrics(cx);
                    }),
                ))
                .when(
                    !title_value.trim().is_empty() && !artist_value.trim().is_empty(),
                    |el| {
                        el.child(
                            div()
                                .text_size(theme::ts(10.5))
                                .text_color(theme::text_disabled())
                                .child(
                                    "El re-escaneo usa el título y el artista escritos arriba.",
                                ),
                        )
                    },
                ),
        );

        if let Some(error) = error {
            body = body.child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(6.0))
                    .p(px(10.0))
                    .rounded(px(theme::CONTROL_RADIUS))
                    .bg(theme::error().opacity(0.10))
                    .border_1()
                    .border_color(theme::error().opacity(0.30))
                    .child(svg_icon(icons::ALERT, 14.0, theme::error()))
                    .child(
                        div()
                            .text_size(theme::ts(11.5))
                            .text_color(theme::error())
                            .whitespace_normal()
                            .child(error),
                    ),
            );
        }

        body = body
            .child(divider())
            .child(section_label("CANDIDATOS DE PROVEEDORES"));

        // Acciones de candidato: "Ninguno – editar manualmente" y "Atrás".
        if scanned && !candidates.is_empty() {
            body = body.child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(8.0))
                    .child(button(
                        "pending-modal-none",
                        "Ninguno – editar manualmente",
                        None,
                        ButtonKind::Ghost,
                        busy,
                        cx.listener(|this: &mut Self, _: &ClickEvent, _window, cx| {
                            this.clear_pending_candidate(cx);
                        }),
                    ))
                    .when(selected.is_some(), |el| {
                        el.child(button(
                            "pending-modal-back",
                            "Atrás",
                            Some(icons::CHEVRON_UP),
                            ButtonKind::Ghost,
                            busy,
                            cx.listener(|this: &mut Self, _: &ClickEvent, _window, cx| {
                                this.back_pending_modal_to_candidates(cx);
                            }),
                        ))
                    }),
            );
        }

        if scanned && candidates.is_empty() {
            body = body.child(
                div()
                    .p(px(12.0))
                    .rounded(px(theme::CONTROL_RADIUS))
                    .bg(theme::bg())
                    .border_1()
                    .border_color(theme::border())
                    .text_size(theme::ts(11.5))
                    .text_color(theme::text_secondary())
                    .whitespace_normal()
                    .child(
                        "Sin coincidencias. Ajusta el título o el artista (por ejemplo, quita el \
                         nombre del canal) y vuelve a re-escanear, o guarda los metadatos \
                         editados manualmente.",
                    ),
            );
        } else if !scanned {
            body = body.child(
                div()
                    .text_size(theme::ts(11.5))
                    .line_height(theme::lh(16.0))
                    .text_color(theme::text_secondary())
                    .whitespace_normal()
                    .child(
                        "Re-escanea con Apple Music, Deezer, Spotify y BetterLyrics para obtener \
                         candidatos. También puedes corregir los campos a mano y guardar.",
                    ),
            );
        } else {
            let mut rows: Vec<AnyElement> = Vec::with_capacity(candidates.len());
            for (index, candidate) in candidates.iter().enumerate() {
                let is_selected = selected == Some(index);
                let score_pct = candidate.confidence_or_zero() * 100.0;
                let is_best = index == 0 && score_pct > state::DEFAULT_MATCH_THRESHOLD as f64;
                let provider = provider_label(candidate.source.as_str());
                let provider_badge = provider.clone();
                let title = if candidate.title.trim().is_empty() {
                    "(sin título)".to_string()
                } else {
                    candidate.title.clone()
                };
                let artist = if candidate.artist.trim().is_empty() {
                    "(sin artista)".to_string()
                } else {
                    candidate.artist.clone()
                };
                let mut details = format!("{artist} · {title}");
                if !candidate.album.trim().is_empty() {
                    details.push_str(&format!(" · {}", candidate.album));
                }
                if candidate.duration_ms > 0 {
                    details.push_str(&format!(
                        " · {}",
                        format_minutes_seconds(candidate.duration_ms)
                    ));
                }
                // C7 (Y9): detalles completos del candidato (misma información
                // relevante que la vista Metadata antes de aplicar).
                let mut extra_details: Vec<String> = Vec::new();
                if let Some(year) = candidate.year {
                    extra_details.push(format!("año {year}"));
                }
                if let Some(album_artist) = candidate.album_artist.as_deref() {
                    if !album_artist.trim().is_empty() {
                        extra_details.push(format!("album artista {album_artist}"));
                    }
                }
                if let Some(genre) = candidate.genre.as_deref() {
                    if !genre.trim().is_empty() {
                        extra_details.push(format!("género {genre}"));
                    }
                }
                if let Some(track_number) = candidate.track_number {
                    extra_details.push(format!("track {track_number}"));
                }
                if let Some(disc_number) = candidate.disc_number {
                    extra_details.push(format!("disc {disc_number}"));
                }
                if let Some(isrc) = candidate.isrc.as_deref() {
                    if !isrc.trim().is_empty() {
                        extra_details.push(format!("ISRC {isrc}"));
                    }
                }
                if let Some(composer) = candidate.composer.as_deref() {
                    if !composer.trim().is_empty() {
                        extra_details.push(format!("compositor {composer}"));
                    }
                }
                if candidate.has_cover() {
                    if let Some(cover_url) = candidate.cover_url.as_deref() {
                        extra_details.push(format!("portada {}", cover_url.trim()));
                    }
                }
                let mut meta_row = div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(6.0))
                    .child(badge(provider_badge, Tone::Neutral))
                    .child(
                        div()
                            .text_size(theme::ts(11.0))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(if is_best {
                                theme::positive()
                            } else {
                                theme::text_secondary()
                            })
                            .child(format!("{score_pct:.0}%")),
                    );
                if is_best {
                    meta_row = meta_row.child(badge("Mejor", Tone::Success));
                }
                if candidate.has_cover() {
                    meta_row = meta_row.child(badge("Portada", Tone::Neutral));
                }
                let row = div()
                    .id(SharedString::from(format!("pending-candidate-{index}")))
                    .flex()
                    .flex_col()
                    .gap(px(5.0))
                    .p(px(10.0))
                    .rounded(px(theme::CONTROL_RADIUS))
                    .bg(if is_selected {
                        theme::accent_soft()
                    } else {
                        theme::bg()
                    })
                    .border_1()
                    .border_color(if is_selected {
                        theme::accent().opacity(0.55)
                    } else {
                        theme::border()
                    })
                    .cursor_pointer()
                    .hover(|style| style.border_color(theme::accent().opacity(0.40)))
                    .on_click(
                        cx.listener(move |this: &mut Self, _: &ClickEvent, _window, cx| {
                            this.select_pending_candidate(index, cx);
                        }),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .justify_between()
                            .gap(px(8.0))
                            .child(meta_row)
                            .child(button(
                                format!("pending-candidate-apply-{index}"),
                                "Aplicar",
                                Some(icons::APPROVE),
                                ButtonKind::Ghost,
                                busy,
                                cx.listener(move |this: &mut Self, _: &ClickEvent, _window, cx| {
                                    this.apply_pending_candidate(index, cx);
                                    cx.stop_propagation();
                                }),
                            )),
                    )
                    .child(
                        div()
                            .text_size(theme::ts(11.5))
                            .line_height(theme::lh(16.0))
                            .text_color(theme::text())
                            .whitespace_normal()
                            .child(details),
                    )
                    .when(!extra_details.is_empty(), |el| {
                        el.child(
                            div()
                                .text_size(theme::ts(10.0))
                                .line_height(theme::lh(14.0))
                                .font_family("Consolas")
                                .text_color(theme::text_secondary())
                                .whitespace_normal()
                                .child(extra_details.join(" · ")),
                        )
                    })
                    .into_any_element();
                rows.push(row);
            }
            body = body.child(div().flex().flex_col().gap(px(8.0)).children(rows));
        }

        if busy {
            body = body.child(div().text_size(theme::ts(11.0)).text_color(theme::accent()).child(
                format!(
                    "{}…",
                    self.busy.map(|op| op.label()).unwrap_or("Trabajando")
                ),
            ));
        }

        let save_label = if !has_local {
            "Guardar edición"
        } else if selected.is_some() {
            "Aplicar candidato"
        } else {
            "Guardar metadatos"
        };

        let footer = div()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(8.0))
            .px(px(20.0))
            .py(px(14.0))
            .border_t_1()
            .border_color(theme::border())
            .child(button(
                "pending-modal-cancel",
                "Cancelar",
                None,
                ButtonKind::Ghost,
                false,
                cx.listener(|this: &mut Self, _: &ClickEvent, _window, cx| {
                    this.close_pending_modal(cx);
                }),
            ))
            .child(div().flex_1())
            .child(
                div()
                    .text_size(theme::ts(10.5))
                    .text_color(theme::text_disabled())
                    .child(if has_local {
                        "Guardar escribe los tags y renombra el archivo."
                    } else {
                        "Sin archivo local: solo actualiza la base de datos."
                    }),
            )
            .child(button(
                "pending-modal-save",
                save_label,
                Some(icons::APPROVE),
                ButtonKind::Primary,
                !can_save,
                cx.listener(|this: &mut Self, _: &ClickEvent, _window, cx| {
                    this.save_pending_modal(cx);
                }),
            ));

        let card = div()
            .id("pending-modal-card")
            .w_full()
            .max_w(px(720.0))
            .max_h(px(640.0))
            .flex()
            .flex_col()
            .rounded(px(theme::CONTAINER_RADIUS))
            .bg(theme::surface())
            .border_1()
            .border_color(theme::border())
            .shadow(vec![gpui::BoxShadow {
                color: gpui::Hsla {
                    h: 0.0,
                    s: 0.0,
                    l: 0.0,
                    a: 0.55,
                },
                offset: gpui::point(px(0.0), px(12.0)),
                blur_radius: px(32.0),
                spread_radius: px(0.0),
            }])
            .overflow_hidden()
            .on_mouse_down_out(cx.listener(
                |this: &mut Self, _: &gpui::MouseDownEvent, _window, cx| {
                    this.close_pending_modal(cx);
                },
            ))
            .child(header)
            .child(body)
            .child(footer);

        Some(
            div()
                .id("pending-modal-backdrop")
                .absolute()
                .top(px(0.0))
                .left(px(0.0))
                .size_full()
                .flex()
                .items_center()
                .justify_center()
                .p(px(24.0))
                .bg(theme::bg().opacity(0.72))
                .occlude()
                .child(card)
                .into_any_element(),
        )
    }

    /// Modal de confirmación para acciones destructivas (p. ej. restablecer
    /// ajustes). Estilo idéntico a `pending_modal`: backdrop oscuro, tarjeta
    /// centrada y cierre con Escape o clic fuera.
    fn render_confirm_modal(&mut self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let action = self.confirm_action?;
        let busy = self.busy.is_some();

        let (title, message, confirm_label) = match action {
            ConfirmAction::ResetSettings => (
                "Restablecer valores por defecto",
                "Se borrarán todas las rutas y preferencias de Ajustes (yt-dlp, ffmpeg, cookies, Spotify, calidad, formato, umbral, paginación, etc.) y se guardarán los valores por defecto en soniq.db. Esta acción no se puede deshacer.",
                "Restablecer",
            ),
        };

        let cancel_button = button(
            "confirm-modal-cancel",
            "Cancelar",
            None,
            ButtonKind::Secondary,
            busy,
            cx.listener(|this: &mut Self, _: &ClickEvent, _window, cx| {
                this.close_confirm_modal(cx);
            }),
        );
        let confirm_button = button(
            "confirm-modal-confirm",
            confirm_label,
            Some(icons::WARNING),
            ButtonKind::DangerGhost,
            busy,
            cx.listener(|this: &mut Self, _: &ClickEvent, _window, cx| {
                this.confirm_action_action(cx);
            }),
        );

        let card = div()
            .id("confirm-modal-card")
            .w_full()
            .max_w(px(460.0))
            .max_h(px(420.0))
            .flex()
            .flex_col()
            .gap(px(14.0))
            .rounded(px(theme::CONTAINER_RADIUS))
            .bg(theme::surface())
            .border_1()
            .border_color(theme::border())
            .shadow(vec![gpui::BoxShadow {
                color: gpui::Hsla {
                    h: 0.0,
                    s: 0.0,
                    l: 0.0,
                    a: 0.55,
                },
                offset: gpui::point(px(0.0), px(12.0)),
                blur_radius: px(32.0),
                spread_radius: px(0.0),
            }])
            .overflow_hidden()
            .on_mouse_down_out(cx.listener(
                |this: &mut Self, _: &gpui::MouseDownEvent, _window, cx| {
                    this.close_confirm_modal(cx);
                },
            ))
            .p(px(20.0))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(8.0))
                    .child(svg_icon(icons::WARNING, 16.0, theme::error()))
                    .child(
                        div()
                            .text_size(theme::ts(14.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme::text())
                            .child(title),
                    ),
            )
            .child(
                div()
                    .id("confirm-modal-body")
                    .flex()
                    .flex_col()
                    .gap(px(14.0))
                    .flex_1()
                    .min_h(px(0.0))
                    .overflow_y_scroll()
                    .child(
                        div()
                            .text_size(theme::ts(11.5))
                            .line_height(theme::lh(17.0))
                            .text_color(theme::text_secondary())
                            .whitespace_normal()
                            .child(message),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_end()
                    .gap(px(8.0))
                    .child(cancel_button)
                    .child(confirm_button),
            );

        Some(
            div()
                .id("confirm-modal-backdrop")
                .absolute()
                .top(px(0.0))
                .left(px(0.0))
                .size_full()
                .flex()
                .items_center()
                .justify_center()
                .p(px(24.0))
                .bg(theme::bg().opacity(0.72))
                .occlude()
                .child(card)
                .into_any_element(),
        )
    }

}

impl Render for SoniqApp {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let view = self.render_view(cx);
        let sidebar = if self.sidebar_open {
            Some(self.render_sidebar(cx))
        } else {
            None
        };
        let collapsed_nav = if self.sidebar_open {
            None
        } else {
            Some(self.render_collapsed_nav(cx))
        };
        // El Inspector solo tiene sentido en "Playlist M3U": en el resto de
        // vistas se oculta por completo para que el área principal ocupe todo
        // el ancho.
        let inspector = if self.inspector_open && self.view == View::Playlists {
            Some(self.render_inspector(cx))
        } else {
            None
        };
        let pending_modal = self.render_pending_modal(cx);
        let confirm_modal = self.render_confirm_modal(cx);
        let folder_browser = self.render_folder_browser(cx);
        let metadata_folder_browser = self.render_metadata_folder_browser(cx);
        let inspect_folder_browser = self.render_inspect_folder_browser(cx);

        div()
            .relative()
            .flex()
            .flex_col()
            .size_full()
            .overflow_hidden()
            .bg(theme::bg())
            .text_color(theme::text())
            .font_family("Segoe UI")
            .text_size(theme::ts(12.5))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .flex_1()
                    .min_h(px(0.0))
                    .w_full()
                    .when_some(sidebar, |el, sidebar| el.child(sidebar))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .flex_1()
                            .min_w(px(0.0))
                            .h_full()
                            .overflow_hidden()
                            .when_some(collapsed_nav, |el, bar| el.child(bar))
                            .child(view),
                    )
                    .when_some(inspector, |el, inspector| el.child(inspector)),
            )
            .when_some(pending_modal, |el, modal| el.child(modal))
            .when_some(confirm_modal, |el, modal| el.child(modal))
            .when_some(folder_browser, |el, modal| el.child(modal))
            .when_some(metadata_folder_browser, |el, modal| el.child(modal))
            .when_some(inspect_folder_browser, |el, modal| el.child(modal))
    }
}

// -------------------------------------------------------------------------
// Helpers visuales
// -------------------------------------------------------------------------

fn tone_color(tone: Tone) -> Hsla {
    match tone {
        Tone::Neutral => theme::text_secondary(),
        Tone::Success => theme::positive(),
        Tone::Warning => theme::warning(),
        Tone::Error => theme::error(),
    }
}

/// C5 (Y9): parsea un campo numérico opcional del modal. `Ok(None)` = vacío;
/// `Err` = texto no numérico (el modal muestra error y no guarda).
fn parse_optional_i64(value: &str) -> Result<Option<i64>, ()> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    trimmed.parse::<i64>().map(Some).map_err(|_| ())
}

#[cfg(test)]
mod tests {
    use super::parse_optional_i64;

    #[test]
    fn parse_optional_i64_acepta_vacios_y_numeros() {
        assert_eq!(parse_optional_i64(""), Ok(None));
        assert_eq!(parse_optional_i64("   "), Ok(None));
        assert_eq!(parse_optional_i64("1999"), Ok(Some(1999)));
        assert_eq!(parse_optional_i64("-5"), Ok(Some(-5)));
        assert_eq!(parse_optional_i64("abc"), Err(()));
        assert_eq!(parse_optional_i64("12.5"), Err(()));
    }
}

fn provider_label(source: &str) -> String {
    match source.to_ascii_lowercase().as_str() {
        "apple" | "itunes" => "Apple Music".to_string(),
        "deezer" => "Deezer".to_string(),
        "spotify" => "Spotify".to_string(),
        "betterlyrics" => "BetterLyrics".to_string(),
        "manual" => "Manual".to_string(),
        _ => source.to_string(),
    }
}

fn format_minutes_seconds(duration_ms: i64) -> String {
    let total_seconds = (duration_ms.max(0) as u64) / 1000;
    let minutes = total_seconds / 60;
    let seconds = total_seconds % 60;
    format!("{minutes}:{seconds:02}")
}

fn svg_icon(data: &'static [u8], size: f32, color: Hsla) -> impl IntoElement {
    svg()
        .path(icons::icon_path(data))
        .size(px(size))
        .text_color(color)
        .flex_shrink_0()
}

#[derive(Clone, Copy)]
enum ButtonKind {
    Primary,
    Secondary,
    Ghost,
    Tonal,
    DangerGhost,
}

fn button(
    id: impl Into<SharedString>,
    label: impl Into<SharedString>,
    icon: Option<&'static [u8]>,
    kind: ButtonKind,
    disabled: bool,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Stateful<Div> {
    let (bg_color, fg_color, border_color, hover_bg, hover_border): (Hsla, Hsla, Hsla, Hsla, Hsla) =
        match kind {
            ButtonKind::Primary => (
                theme::accent(),
                theme::bg(),
                theme::accent(),
                theme::accent_hover(),
                theme::accent_hover(),
            ),
            ButtonKind::Secondary => (
                theme::elevated(),
                theme::text(),
                theme::border(),
                theme::color(0x24282D),
                theme::color(0x3A3F46),
            ),
            ButtonKind::Ghost => (
                theme::bg().opacity(0.0),
                theme::text_secondary(),
                theme::bg().opacity(0.0),
                theme::elevated(),
                theme::border(),
            ),
            ButtonKind::Tonal => (
                theme::accent_soft(),
                theme::accent(),
                theme::accent().opacity(0.30),
                theme::accent_tint(),
                theme::accent().opacity(0.45),
            ),
            ButtonKind::DangerGhost => (
                theme::bg().opacity(0.0),
                theme::error(),
                theme::bg().opacity(0.0),
                theme::error().opacity(0.10),
                theme::error().opacity(0.25),
            ),
        };
    let fg: Hsla = fg_color;
    let icon_fg: Hsla = if disabled { theme::text_disabled() } else { fg };
    let hover_bg: Hsla = hover_bg;
    let hover_border: Hsla = hover_border;

    let mut element = div()
        .id(id.into())
        .flex()
        .flex_row()
        .items_center()
        .justify_center()
        .gap(px(6.0))
        .h(theme::sz(32.0))
        .px(px(12.0))
        .rounded(px(theme::CONTROL_RADIUS))
        .border_1()
        .border_color(if disabled {
            border_color.opacity(0.5)
        } else {
            border_color
        })
        .bg(bg_color)
        .text_size(theme::ts(12.0))
        .font_weight(FontWeight::MEDIUM)
        .text_color(if disabled { theme::text_disabled() } else { fg })
        .whitespace_nowrap()
        .flex_shrink_0();
    if let Some(icon_data) = icon {
        element = element.child(svg_icon(icon_data, 14.0, icon_fg));
    }
    element = element.child(label.into());
    if disabled {
        element.opacity(0.55)
    } else {
        element
            .cursor_pointer()
            .hover(move |style| style.bg(hover_bg).border_color(hover_border))
            .active(|style| style.opacity(0.86))
            .on_click(on_click)
    }
}

fn icon_button(
    id: impl Into<SharedString>,
    icon: &'static [u8],
    active: bool,
    disabled: bool,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Stateful<Div> {
    let icon_color = if active {
        theme::accent()
    } else {
        theme::text_secondary()
    };
    let element = div()
        .id(id.into())
        .size(px(28.0))
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(theme::CONTROL_RADIUS))
        .bg(if active {
            theme::accent_soft()
        } else {
            theme::bg().opacity(0.0)
        })
        .child(svg_icon(icon, 16.0, icon_color))
        .flex_shrink_0();
    if disabled {
        element.opacity(0.5)
    } else {
        element
            .cursor_pointer()
            .hover(|style| style.bg(theme::elevated()))
            .active(|style| style.opacity(0.85))
            .on_click(on_click)
    }
}

fn sidebar_nav_entries() -> [(View, &'static [u8]); 8] {
    [
        (View::Playlists, icons::PLAYLISTS),
        (View::Search, icons::SEARCH),
        (View::Downloads, icons::DOWNLOAD),
        (View::Playlist, icons::PLAYLISTS),
        (View::Metadata, icons::MUSIC),
        (View::Inspect, icons::INSPECTOR),
        (View::Import, icons::IMPORT),
        (View::Logs, icons::LOGS),
    ]
}

fn compact_nav_item(
    view: View,
    icon_data: &'static [u8],
    active: bool,
    cx: &mut Context<SoniqApp>,
) -> Stateful<Div> {
    let label = match view {
        View::Playlist => "Playlist",
        _ => view.label(),
    };
    let text_color = if active {
        theme::text()
    } else {
        theme::text_secondary()
    };
    let icon_color = if active {
        theme::accent()
    } else {
        theme::text_secondary()
    };
    let element = div()
        .id(SharedString::from(format!("compact-nav-{}", view.key())))
        .h(theme::sz(26.0))
        .flex()
        .flex_row()
        .items_center()
        .gap(px(5.0))
        .px(px(8.0))
        .rounded(px(theme::CONTROL_RADIUS))
        .bg(if active {
            theme::accent_soft()
        } else {
            theme::bg().opacity(0.0)
        })
        .text_size(theme::ts(11.0))
        .font_weight(if active {
            FontWeight::MEDIUM
        } else {
            FontWeight::NORMAL
        })
        .text_color(text_color)
        .cursor_pointer()
        .active(|style| style.opacity(0.85))
        .on_click(
            cx.listener(move |this: &mut SoniqApp, _: &ClickEvent, _window, cx| {
                this.navigate(view, cx);
            }),
        )
        .child(svg_icon(icon_data, 13.0, icon_color))
        .child(label);
    if active {
        element
    } else {
        element.hover(|style| style.bg(theme::elevated()).text_color(theme::text()))
    }
}

fn nav_item(
    view: View,
    icon_data: &'static [u8],
    active: bool,
    cx: &mut Context<SoniqApp>,
) -> Stateful<Div> {
    let text_color = if active {
        theme::text()
    } else {
        theme::text_secondary()
    };
    let icon_color = if active {
        theme::accent()
    } else {
        theme::text_secondary()
    };
    let element = div()
        .id(SharedString::from(format!("nav-{}", view.key())))
        .w_full()
        .h(theme::sz(36.0))
        .flex()
        .flex_row()
        .items_center()
        .gap(px(9.0))
        .px(px(10.0))
        .rounded(px(theme::CONTROL_RADIUS))
        .bg(if active {
            theme::accent_soft()
        } else {
            theme::bg().opacity(0.0)
        })
        .text_size(theme::ts(12.5))
        .font_weight(if active {
            FontWeight::MEDIUM
        } else {
            FontWeight::NORMAL
        })
        .text_color(text_color)
        .cursor_pointer()
        .active(|style| style.opacity(0.85))
        .on_click(
            cx.listener(move |this: &mut SoniqApp, _: &ClickEvent, _window, cx| {
                this.navigate(view, cx);
            }),
        )
        .child(div().w(px(2.0)).h(px(16.0)).rounded(px(1.0)).bg(if active {
            theme::accent()
        } else {
            theme::accent().opacity(0.0)
        }))
        .child(svg_icon(icon_data, 16.0, icon_color))
        .child(view.label());
    if active {
        element
    } else {
        element.hover(|style| style.bg(theme::elevated()).text_color(theme::text()))
    }
}

fn badge(label: impl Into<SharedString>, tone: Tone) -> Div {
    let color = tone_color(tone);
    div()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(5.0))
        .h(theme::sz(22.0))
        .px(px(8.0))
        .rounded(px(999.0))
        .bg(color.opacity(0.12))
        .border_1()
        .border_color(color.opacity(0.22))
        .text_color(color)
        .text_size(theme::ts(10.5))
        .font_weight(FontWeight::MEDIUM)
        .whitespace_nowrap()
        .flex_shrink_0()
        .child(div().size(px(5.0)).rounded(px(999.0)).bg(color))
        .child(label.into())
}

fn stat_pill(label: &'static str, count: usize, tone: Tone) -> Div {
    let color = tone_color(tone);
    div()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(5.0))
        .h(px(23.0))
        .px(px(8.0))
        .rounded(px(5.0))
        .bg(color.opacity(0.09))
        .border_1()
        .border_color(color.opacity(0.18))
        .text_size(theme::ts(10.0))
        .text_color(theme::text_secondary())
        .whitespace_nowrap()
        .child(label)
        .child(
            div()
                .text_size(theme::ts(11.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(color)
                .child(count.to_string()),
        )
}

fn playlist_row(
    summary: &PlaylistSummary,
    selected: bool,
    busy: bool,
    cx: &mut Context<SoniqApp>,
) -> Stateful<Div> {
    let (badge_label, badge_tone) = summary.sync_badge();
    let playlist_id = summary.record.id;
    let track_label = if summary.track_count == 1 {
        "1 pista".to_string()
    } else {
        format!("{} pistas", summary.track_count)
    };
    let title_color = theme::text();

    div()
        .id(SharedString::from(format!("playlist-row-{playlist_id}")))
        .w_full()
        .h(px(54.0))
        .flex_shrink_0()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(12.0))
        .px(px(14.0))
        .rounded(px(theme::CONTAINER_RADIUS))
        .border_1()
        .border_color(if selected {
            theme::accent().opacity(0.55)
        } else {
            theme::border()
        })
        .bg(if selected {
            theme::elevated()
        } else {
            theme::surface()
        })
        .cursor_pointer()
        .hover(|style| {
            style
                .bg(theme::elevated())
                .border_color(theme::color(0x353A41))
        })
        .active(|style| style.opacity(0.9))
        .on_click(
            cx.listener(move |this: &mut SoniqApp, _: &ClickEvent, _window, cx| {
                this.select_playlist(playlist_id, cx);
            }),
        )
        .child(
            div()
                .size(px(32.0))
                .flex_shrink_0()
                .rounded(px(theme::CONTROL_RADIUS))
                .border_1()
                .border_color(if selected {
                    theme::accent().opacity(0.25)
                } else {
                    theme::border()
                })
                .bg(if selected {
                    theme::accent_soft()
                } else {
                    theme::bg()
                })
                .flex()
                .items_center()
                .justify_center()
                .child(svg_icon(
                    icons::PLAYLISTS,
                    16.0,
                    if selected {
                        theme::accent()
                    } else {
                        theme::text_secondary()
                    },
                )),
        )
        .child(
            div()
                .flex()
                .flex_col()
                .gap(px(2.0))
                .flex_1()
                .min_w(px(0.0))
                .child(
                    div()
                        .text_size(theme::ts(13.0))
                        .line_height(theme::lh(17.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(title_color)
                        .truncate()
                        .child(summary.record.title.clone()),
                )
                .child(
                    div()
                        .font_family("Consolas")
                        .text_size(theme::ts(10.0))
                        .line_height(theme::lh(14.0))
                        .text_color(theme::text_secondary())
                        .truncate()
                        .child(summary.record.m3u_path.clone()),
                ),
        )
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(10.0))
                .flex_shrink_0()
                .child(
                    div()
                        .text_size(theme::ts(11.0))
                        .text_color(theme::text_secondary())
                        .whitespace_nowrap()
                        .child(track_label),
                )
                .child(badge(badge_label, badge_tone))
                .when(!summary.youtube_url.trim().is_empty(), |el| {
                    let pid = summary.record.id;
                    el.child(
                        button(
                            format!("playlist-update-{playlist_id}"),
                            "Actualizar ahora",
                            Some(icons::SYNC),
                            ButtonKind::Ghost,
                            busy,
                            cx.listener(move |this: &mut SoniqApp, _: &ClickEvent, _window, cx| {
                                if this.selected_playlist_id != Some(pid) {
                                    this.select_playlist(pid, cx);
                                }
                                this.start_fetch_sync(false, cx);
                            }),
                        ),
                    )
                }),
        )
}

fn track_row(track: &TrackRecord, selected: bool, cx: &mut Context<SoniqApp>) -> Stateful<Div> {
    let tone = tone_for_track_status(track.status);
    let status_label = label_for_track_status(track.status);
    let video_id = track.video_id.clone();
    let click_id = video_id.clone();
    let title = if track.title.is_empty() {
        "(sin título)".to_string()
    } else {
        track.title.clone()
    };
    let subtitle = if track.artist.is_empty() {
        "Sin artista".to_string()
    } else {
        track.artist.clone()
    };

    div()
        .id(SharedString::from(format!("track-row-{video_id}")))
        .w_full()
        .min_h(px(44.0))
        .flex_shrink_0()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(10.0))
        .px(px(10.0))
        .py(px(6.0))
        .rounded(px(theme::CONTROL_RADIUS))
        .border_1()
        .border_color(if selected {
            theme::accent().opacity(0.40)
        } else {
            theme::bg().opacity(0.0)
        })
        .bg(if selected {
            theme::elevated()
        } else {
            theme::bg().opacity(0.0)
        })
        .cursor_pointer()
        .hover(|style| style.bg(theme::surface()))
        .active(|style| style.opacity(0.9))
        .on_click(
            cx.listener(move |this: &mut SoniqApp, _: &ClickEvent, _window, cx| {
                this.select_track(click_id.clone(), cx);
            }),
        )
        .child(
            div()
                .size(px(26.0))
                .flex_shrink_0()
                .rounded(px(5.0))
                .bg(if selected {
                    theme::accent_soft()
                } else {
                    theme::surface()
                })
                .flex()
                .items_center()
                .justify_center()
                .child(svg_icon(
                    icons::MUSIC,
                    13.0,
                    if selected {
                        theme::accent()
                    } else {
                        tone_color(tone)
                    },
                )),
        )
        .child(
            div()
                .flex()
                .flex_col()
                .gap(px(1.0))
                .flex_1()
                .min_w(px(0.0))
                .child(
                    div()
                        .text_size(theme::ts(12.5))
                        .line_height(theme::lh(16.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(theme::text())
                        .truncate()
                        .child(title),
                )
                .child(
                    div()
                        .text_size(theme::ts(10.5))
                        .line_height(theme::lh(14.0))
                        .text_color(theme::text_secondary())
                        .truncate()
                        .child(subtitle),
                ),
        )
        .child(
            div()
                .font_family("Consolas")
                .text_size(theme::ts(9.5))
                .text_color(theme::text_disabled())
                .whitespace_nowrap()
                .flex_shrink_0()
                .child(video_id),
        )
        .child(badge(status_label, tone))
}

fn filter_chip(
    filter: TrackFilter,
    count: usize,
    active: bool,
    cx: &mut Context<SoniqApp>,
) -> Stateful<Div> {
    div()
        .id(SharedString::from(format!("filter-{}", filter.label())))
        .flex()
        .flex_row()
        .items_center()
        .gap(px(5.0))
        .h(px(26.0))
        .px(px(9.0))
        .rounded(px(theme::CONTROL_RADIUS))
        .border_1()
        .border_color(if active {
            theme::accent().opacity(0.30)
        } else {
            theme::bg().opacity(0.0)
        })
        .bg(if active {
            theme::accent_soft()
        } else {
            theme::bg().opacity(0.0)
        })
        .text_size(theme::ts(11.0))
        .font_weight(if active {
            FontWeight::MEDIUM
        } else {
            FontWeight::NORMAL
        })
        .text_color(if active {
            theme::accent()
        } else {
            theme::text_secondary()
        })
        .cursor_pointer()
        .hover(|style| style.bg(theme::elevated()).text_color(theme::text()))
        .active(|style| style.opacity(0.85))
        .on_click(
            cx.listener(move |this: &mut SoniqApp, _: &ClickEvent, _window, cx| {
                this.track_filter = filter;
                cx.notify();
            }),
        )
        .child(filter.label())
        .child(
            div()
                .text_size(theme::ts(10.0))
                .text_color(if active {
                    theme::accent()
                } else {
                    theme::text_disabled()
                })
                .child(count.to_string()),
        )
}

/// Tarjeta de progreso en vivo de la búsqueda de proveedores de Metadata,
/// visible en `Logs` mientras el prefetch sigue analizando canciones.
fn provider_search_progress_card(progress: ProviderSearchProgress) -> Div {
    let percent = progress.percent();
    let detail = if progress.in_flight > 0 {
        format!("{} en curso", progress.in_flight)
    } else {
        "Preparando búsqueda…".to_string()
    };
    div()
        .mx(px(24.0))
        .mb(px(12.0))
        .p(px(12.0))
        .rounded(px(theme::CONTAINER_RADIUS))
        .bg(theme::surface())
        .border_1()
        .border_color(theme::border())
        .flex_shrink_0()
        .flex()
        .flex_col()
        .gap(px(8.0))
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(8.0))
                .child(svg_icon(icons::SEARCH, 14.0, theme::accent()))
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.0))
                        .text_size(theme::ts(11.5))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(theme::text())
                        .child(progress.label()),
                )
                .child(
                    div()
                        .flex_shrink_0()
                        .text_size(theme::ts(10.0))
                        .text_color(theme::text_secondary())
                        .child(detail),
                )
                .child(
                    div()
                        .flex_shrink_0()
                        .text_size(theme::ts(10.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme::accent())
                        .child(format!("{percent:.0}%")),
                ),
        )
        .child(
            div()
                .w_full()
                .h(px(4.0))
                .rounded(px(2.0))
                .bg(theme::elevated())
                .child(
                    div()
                        .h_full()
                        .w(gpui::relative(percent / 100.0))
                        .rounded(px(2.0))
                        .bg(theme::accent()),
                ),
        )
}

fn log_row(entry: &LogEntry) -> Div {
    let tone = tone_for_log_level(entry.level);
    let (level_label, message_color) = match entry.level {
        LogLevel::Info => ("INFO", theme::text()),
        LogLevel::Success => ("OK", theme::positive()),
        LogLevel::Warning => ("AVISO", theme::warning()),
        LogLevel::Error => ("ERROR", theme::error()),
    };
    let level_color = match entry.level {
        LogLevel::Info => theme::text_secondary(),
        _ => tone_color(tone),
    };

    div()
        .w_full()
        .flex_shrink_0()
        .flex()
        .flex_row()
        .items_start()
        .gap(px(10.0))
        .px(px(10.0))
        .py(px(5.0))
        .rounded(px(4.0))
        .hover(|style| style.bg(theme::surface()))
        .child(
            div()
                .flex_shrink_0()
                .font_family("Consolas")
                .text_size(theme::ts(10.0))
                .line_height(theme::lh(16.0))
                .text_color(theme::text_disabled())
                .child(entry.time.clone()),
        )
        .child(
            div()
                .w(px(46.0))
                .flex_shrink_0()
                .text_size(theme::ts(9.5))
                .line_height(theme::lh(16.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(level_color)
                .child(level_label),
        )
        .child(
            div()
                .flex_1()
                .min_w(px(0.0))
                .text_size(theme::ts(11.5))
                .line_height(theme::lh(16.0))
                .text_color(message_color)
                .whitespace_normal()
                .child(entry.message.clone()),
        )
}

fn section_label(label: impl Into<String>) -> Div {
    let label = label.into();
    div()
        .text_size(theme::ts(9.5))
        .line_height(theme::lh(12.0))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(theme::text_disabled())
        .child(label)
}

fn hint(text: impl Into<String>) -> Div {
    let text = text.into();
    div()
        .text_size(theme::ts(10.5))
        .line_height(theme::lh(15.0))
        .text_color(theme::text_disabled())
        .whitespace_normal()
        .child(text)
}

fn divider() -> Div {
    div().h(px(1.0)).w_full().bg(theme::border())
}

fn file_row(icon_data: &'static [u8], filename: &'static str, description: &'static str) -> Div {
    div()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(10.0))
        .py(px(3.0))
        .child(svg_icon(icon_data, 15.0, theme::text_secondary()))
        .child(
            div()
                .w(px(170.0))
                .flex_shrink_0()
                .font_family("Consolas")
                .text_size(theme::ts(11.5))
                .text_color(theme::text())
                .child(filename),
        )
        .child(
            div()
                .flex_1()
                .min_w(px(0.0))
                .text_size(theme::ts(11.5))
                .text_color(theme::text_secondary())
                .whitespace_normal()
                .child(description),
        )
}

const SETTINGS_QUALITY_OPTIONS: [(&str, &str); 4] = [
    ("best", "Mejor"),
    ("high", "Alta"),
    ("medium", "Media"),
    ("low", "Baja"),
];

const SETTINGS_CONTAINER_OPTIONS: [(&str, &str); 4] = [
    ("auto", "Auto"),
    ("m4a", "M4A"),
    ("opus", "Opus"),
    ("original", "Original"),
];

fn download_quality_chips(current: String, cx: &Context<SoniqApp>) -> Vec<gpui::Stateful<Div>> {
    SETTINGS_QUALITY_OPTIONS
        .iter()
        .enumerate()
        .map(|(index, (value, label))| {
            let id = format!("settings-download-quality-{index}");
            let value = value.to_string();
            download_ui::option_chip(
                id,
                *label,
                value == current,
                cx.listener(move |this: &mut SoniqApp, _: &ClickEvent, _window, cx| {
                    this.set_download_quality_option(value.clone(), cx);
                }),
            )
        })
        .collect()
}

fn download_container_chips(current: String, cx: &Context<SoniqApp>) -> Vec<gpui::Stateful<Div>> {
    SETTINGS_CONTAINER_OPTIONS
        .iter()
        .enumerate()
        .map(|(index, (value, label))| {
            let id = format!("settings-download-container-{index}");
            let value = value.to_string();
            download_ui::option_chip(
                id,
                *label,
                value == current,
                cx.listener(move |this: &mut SoniqApp, _: &ClickEvent, _window, cx| {
                    this.set_download_container_option(value.clone(), cx);
                }),
            )
        })
        .collect()
}

fn playlist_quality_chips(current: String, cx: &Context<SoniqApp>) -> Vec<gpui::Stateful<Div>> {
    SETTINGS_QUALITY_OPTIONS
        .iter()
        .enumerate()
        .map(|(index, (value, label))| {
            let id = format!("settings-playlist-quality-{index}");
            let value = value.to_string();
            download_ui::option_chip(
                id,
                *label,
                value == current,
                cx.listener(move |this: &mut SoniqApp, _: &ClickEvent, _window, cx| {
                    this.set_playlist_quality_option(value.clone(), cx);
                }),
            )
        })
        .collect()
}

fn playlist_container_chips(current: String, cx: &Context<SoniqApp>) -> Vec<gpui::Stateful<Div>> {
    SETTINGS_CONTAINER_OPTIONS
        .iter()
        .enumerate()
        .map(|(index, (value, label))| {
            let id = format!("settings-playlist-container-{index}");
            let value = value.to_string();
            download_ui::option_chip(
                id,
                *label,
                value == current,
                cx.listener(move |this: &mut SoniqApp, _: &ClickEvent, _window, cx| {
                    this.set_playlist_container_option(value.clone(), cx);
                }),
            )
        })
        .collect()
}

/// Chips con presets de tamaño de página (los extremos `min`/`max` siempre
/// presentes junto a los pasos intermedios).
fn page_size_chips(
    id_base: &str,
    current: u32,
    max: u32,
    cx: &Context<SoniqApp>,
    on_select: fn(&mut SoniqApp, u32, &mut Context<SoniqApp>),
) -> Vec<gpui::Stateful<Div>> {
    let presets: Vec<u32> = if max >= 1000 {
        vec![10, 25, 50, 100, 250, 500, 1000]
    } else {
        vec![25, 50, 100, 200, 500, 1000]
    };
    presets
        .into_iter()
        .filter(|preset| *preset <= max)
        .enumerate()
        .map(|(index, preset)| {
            let id = format!("{id_base}-{index}");
            download_ui::option_chip(
                id,
                &preset.to_string(),
                current == preset,
                cx.listener(move |this: &mut SoniqApp, _: &ClickEvent, _window, cx| {
                    on_select(this, preset, cx);
                }),
            )
        })
        .collect()
}

/// Fila de stepper: botón `−`, valor en medio y botón `+`. El valor se
/// mantiene en el struct y se refleja en los chips/inputs al guardar.
fn stepper_row(
    id_base: &str,
    value: i64,
    min: i64,
    max: i64,
    cx: &Context<SoniqApp>,
    on_bump: fn(&mut SoniqApp, i64, &mut Context<SoniqApp>),
) -> Div {
    let step = if max - min > 20 { 1 } else { 1 };
    div()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(8.0))
        .child(button(
            format!("{id_base}-minus"),
            "−",
            None,
            ButtonKind::Secondary,
            value <= min,
            cx.listener(move |this: &mut SoniqApp, _: &ClickEvent, _window, cx| {
                on_bump(this, -step, cx);
            }),
        ))
        .child(
            div()
                .w(px(56.0))
                .text_center()
                .text_size(theme::ts(12.5))
                .font_weight(FontWeight::MEDIUM)
                .text_color(theme::text())
                .child(value.to_string()),
        )
        .child(button(
            format!("{id_base}-plus"),
            "+",
            None,
            ButtonKind::Secondary,
            value >= max,
            cx.listener(move |this: &mut SoniqApp, _: &ClickEvent, _window, cx| {
                on_bump(this, step, cx);
            }),
        ))
}

fn settings_row(label: &'static str, input: &Entity<TextInput>) -> Div {
    div()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(16.0))
        .child(
            div()
                .w(px(140.0))
                .flex_shrink_0()
                .text_size(theme::ts(12.0))
                .font_weight(FontWeight::MEDIUM)
                .text_color(theme::text())
                .child(label),
        )
        .child(div().flex_1().min_w(px(0.0)).child(input.clone()))
}

fn inspector_label(label: impl Into<String>) -> Div {
    let label = label.into();
    div()
        .text_size(theme::ts(10.5))
        .font_weight(FontWeight::MEDIUM)
        .text_color(theme::text_secondary())
        .child(label)
}

fn inspector_field(label: &'static str, value: &str, color: Hsla, mono: bool) -> Div {
    let mut value_element = div()
        .w_full()
        .text_size(theme::ts(11.5))
        .line_height(theme::lh(16.0))
        .text_color(color)
        .whitespace_normal()
        .child(value.to_string());
    if mono {
        value_element = value_element
            .font_family("Consolas")
            .text_size(theme::ts(10.5))
            .line_height(theme::lh(15.0));
    }
    div()
        .flex()
        .flex_col()
        .gap(px(2.0))
        .w_full()
        .child(
            div()
                .text_size(theme::ts(9.5))
                .line_height(theme::lh(12.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(theme::text_disabled())
                .child(label.to_uppercase()),
        )
        .child(value_element)
}


