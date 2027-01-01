//! Vistas GPUI de Buscar y Descargas + componentes compartidos (opciones de
//! descarga, navegador de carpetas, miniaturas y barra de progreso).

use std::path::PathBuf;

use gpui::{
    div, img, prelude::*, px, relative, AnyElement, ClickEvent, Context, Div, FontWeight,
    InteractiveElement, IntoElement, ObjectFit, ParentElement, SharedString, Stateful, Styled,
    StyledImage, Window,
};
use soniq_downloader::{
    DownloadJobOptions, DownloadJobSnapshot, JobState, SearchFilter, SearchResult, YtDlpOptions,
    YtDlpRunner, YtDlpVideoInfo,
};
use soniq_storage::{DownloadHistoryEntry, DownloadHistoryStatus};

use crate::downloads::{
    self, DownloadTrackInput, FolderItem, PlaylistDownloadRequest, SingleDownloadRequest,
    HISTORY_FOLDER_DOWNLOADS, HISTORY_LIMIT_FOLDER, HISTORY_LIMIT_SEARCH, HISTORY_SEARCH,
};
use crate::state::{BackgroundMessage, LogLevel};
use crate::{
    badge, button, format_minutes_seconds, hint, icon_button, inspector_label, section_label,
    svg_icon, ButtonKind, SoniqApp, Tone,
};
use crate::{icons, theme};

const QUALITY_OPTIONS: [(&str, &str); 4] = [
    ("best", "Mejor"),
    ("high", "Alta"),
    ("medium", "Media"),
    ("low", "Baja"),
];

const CONTAINER_OPTIONS: [(&str, &str); 4] = [
    ("auto", "Auto"),
    ("m4a", "M4A"),
    ("opus", "Opus"),
    ("original", "Original"),
];

/// Datos pendientes para iniciar una descarga de playlist seleccionada.
#[derive(Debug, Clone)]
pub struct PlaylistDownloadPending {
    pub playlist_title: String,
    pub total_tracks: usize,
    pub entries: Vec<DownloadTrackInput>,
}

impl SoniqApp {
    // ------------------------------------------------------------------
    // Acciones: buscar y descargar
    // ------------------------------------------------------------------

    pub(crate) fn start_search(&mut self, cx: &mut Context<Self>) {
        if self.search_loading {
            return;
        }
        let query = self.search_input.read(cx).value().trim().to_string();
        if query.is_empty() {
            return;
        }
        let _ = downloads::add_recent(&self.db_path, HISTORY_SEARCH, &query, HISTORY_LIMIT_SEARCH);
        self.search_history =
            downloads::list_recent(&self.db_path, HISTORY_SEARCH).unwrap_or_default();
        self.search_loading = true;
        self.search_error = None;
        self.search_results = None;
        self.search_download_target = None;
        self.search_pending_query = Some(query.clone());
        self.search_scroll.scroll_to_top_of_item(0);

        let tool = downloads::load_tool_config(&self.db_path);
        let tx = self.tx.clone();
        let query_for_thread = query.clone();
        std::thread::spawn(move || {
            let runner = YtDlpRunner::new(YtDlpOptions {
                executable: PathBuf::from(&tool.yt_dlp),
                cookies: tool.cookies.clone(),
                ..YtDlpOptions::default()
            });
            let result = if looks_like_youtube_url(&query_for_thread) {
                runner
                    .get_video_info(&query_for_thread)
                    .map(|info| vec![search_result_from_video_info(&info)])
                    .map_err(|error| error.to_string())
            } else {
                runner
                    .search(&query_for_thread, 5, SearchFilter::Songs)
                    .map_err(|error| error.to_string())
            };
            let _ = tx.send(BackgroundMessage::SearchCompleted {
                query: query_for_thread,
                result,
            });
        });
        cx.notify();
    }

    pub(crate) fn run_search_query(&mut self, query: String, cx: &mut Context<Self>) {
        self.search_input
            .update(cx, |input, cx| input.set_value(query, cx));
        self.start_search(cx);
    }

    pub(crate) fn remove_search_history_entry(&mut self, query: &str, cx: &mut Context<Self>) {
        let _ = downloads::remove_recent(&self.db_path, HISTORY_SEARCH, query);
        self.search_history =
            downloads::list_recent(&self.db_path, HISTORY_SEARCH).unwrap_or_default();
        cx.notify();
    }

    pub(crate) fn clear_search_history(&mut self, cx: &mut Context<Self>) {
        let _ = downloads::clear_recent(&self.db_path, HISTORY_SEARCH);
        self.search_history.clear();
        cx.notify();
    }

    pub(crate) fn select_search_download(&mut self, result: SearchResult, cx: &mut Context<Self>) {
        self.playlist_download_pending = None;
        self.search_download_target = Some(result);
        cx.notify();
    }

    pub(crate) fn close_search_download(&mut self, cx: &mut Context<Self>) {
        self.search_download_target = None;
        self.playlist_download_pending = None;
        cx.notify();
    }

    pub(crate) fn set_quality_option(&mut self, quality: &str, cx: &mut Context<Self>) {
        if self.playlist_download_pending.is_some() {
            self.playlist_opt_quality = quality.to_string();
        } else {
            self.download_opt_quality = quality.to_string();
        }
        cx.notify();
    }

    pub(crate) fn set_container_option(&mut self, container: &str, cx: &mut Context<Self>) {
        if self.playlist_download_pending.is_some() {
            self.playlist_opt_container = container.to_string();
        } else {
            self.download_opt_container = container.to_string();
        }
        cx.notify();
    }

    pub(crate) fn toggle_embed_thumbnail(&mut self, cx: &mut Context<Self>) {
        if self.playlist_download_pending.is_some() {
            self.playlist_opt_embed_thumbnail = !self.playlist_opt_embed_thumbnail;
        } else {
            self.download_opt_embed_thumbnail = !self.download_opt_embed_thumbnail;
        }
        cx.notify();
    }

    pub(crate) fn toggle_embed_metadata(&mut self, cx: &mut Context<Self>) {
        if self.playlist_download_pending.is_some() {
            self.playlist_opt_embed_metadata = !self.playlist_opt_embed_metadata;
        } else {
            self.download_opt_embed_metadata = !self.download_opt_embed_metadata;
        }
        cx.notify();
    }

    pub(crate) fn apply_recent_folder(&mut self, path: String, cx: &mut Context<Self>) {
        self.download_output_dir_input
            .update(cx, |input, cx| input.set_value(path, cx));
        cx.notify();
    }

    pub(crate) fn remove_recent_folder(&mut self, path: &str, cx: &mut Context<Self>) {
        let _ = downloads::remove_recent(&self.db_path, HISTORY_FOLDER_DOWNLOADS, path);
        self.download_recent_folders =
            downloads::list_recent(&self.db_path, HISTORY_FOLDER_DOWNLOADS).unwrap_or_default();
        cx.notify();
    }

    fn remember_download_folder(&mut self, path: &str) {
        let _ = downloads::add_recent(
            &self.db_path,
            HISTORY_FOLDER_DOWNLOADS,
            path,
            HISTORY_LIMIT_FOLDER,
        );
        self.download_recent_folders =
            downloads::list_recent(&self.db_path, HISTORY_FOLDER_DOWNLOADS).unwrap_or_default();
    }

    pub(crate) fn start_download_from_options(&mut self, cx: &mut Context<Self>) {
        let output_dir = self
            .download_output_dir_input
            .read(cx)
            .value()
            .trim()
            .to_string();
        if output_dir.is_empty() {
            self.push_log(
                LogLevel::Warning,
                "Indica una carpeta de salida para la descarga.",
            );
            cx.notify();
            return;
        }
        let tool = downloads::load_tool_config(&self.db_path);

        if let Some(pending) = self.playlist_download_pending.clone() {
            if pending.entries.is_empty() {
                self.push_log(
                    LogLevel::Warning,
                    "Selecciona al menos una pista para descargar.",
                );
                cx.notify();
                return;
            }
            let options = DownloadJobOptions {
                output_dir: output_dir.clone(),
                quality: self.playlist_opt_quality.clone(),
                container: self.playlist_opt_container.clone(),
                embed_thumbnail: self.playlist_opt_embed_thumbnail,
                embed_metadata: self.playlist_opt_embed_metadata,
                skip_existing: self.playlist_settings.skip_existing,
                overwrite: false,
                retries: self.playlist_settings.retries,
            };
            let count = pending.entries.len();
            let request = PlaylistDownloadRequest {
                playlist_title: pending.playlist_title.clone(),
                total_tracks: pending.total_tracks,
                entries: pending.entries,
                options,
            };
            match downloads::start_playlist_download(
                self.db_path.clone(),
                request,
                tool.yt_dlp,
                tool.cookies,
                self.download_manager.clone(),
                self.tx.clone(),
            ) {
                Ok(job_id) => {
                    if let Some(snapshot) = self.download_manager.get_job(&job_id) {
                        self.download_jobs_snapshots.insert(job_id, snapshot);
                    }
                    self.remember_download_folder(&output_dir);
                    self.push_log(
                        LogLevel::Info,
                        format!(
                            "Descarga de playlist encolada para '{}' ({count} pista(s)).",
                            pending.playlist_title
                        ),
                    );
                    self.playlist_download_pending = None;
                    self.search_download_target = None;
                }
                Err(error) => self.push_log(LogLevel::Error, error),
            }
            cx.notify();
            return;
        }

        let Some(target) = self.search_download_target.clone() else {
            return;
        };
        let options = DownloadJobOptions {
            output_dir: output_dir.clone(),
            quality: self.download_opt_quality.clone(),
            container: self.download_opt_container.clone(),
            embed_thumbnail: self.download_opt_embed_thumbnail,
            embed_metadata: self.download_opt_embed_metadata,
            skip_existing: false,
            overwrite: false,
            retries: 2,
        };
        let request = SingleDownloadRequest {
            track: DownloadTrackInput::from_search(&target),
            options,
        };
        match downloads::start_single_download(
            self.db_path.clone(),
            request,
            tool.yt_dlp,
            tool.cookies,
            self.download_manager.clone(),
            self.tx.clone(),
        ) {
            Ok(job_id) => {
                if let Some(snapshot) = self.download_manager.get_job(&job_id) {
                    self.download_jobs_snapshots.insert(job_id, snapshot);
                }
                self.remember_download_folder(&output_dir);
                self.push_log(
                    LogLevel::Info,
                    format!("Descarga encolada para '{}'.", target.title),
                );
                self.search_download_target = None;
            }
            Err(error) => self.push_log(LogLevel::Error, error),
        }
        cx.notify();
    }

    // ------------------------------------------------------------------
    // Navegador de carpetas
    // ------------------------------------------------------------------

    pub(crate) fn open_folder_browser(&mut self, cx: &mut Context<Self>) {
        let typed = self
            .download_output_dir_input
            .read(cx)
            .value()
            .trim()
            .to_string();
        self.folder_browser_open = true;
        if !typed.is_empty() && std::path::Path::new(&typed).is_dir() {
            self.browse_folder_to(&typed, cx);
        } else {
            self.browse_folder_to("", cx);
        }
    }

    pub(crate) fn browse_folder_to(&mut self, path: &str, cx: &mut Context<Self>) {
        match downloads::browse_folders(path) {
            Ok(result) => {
                self.folder_browser_path = result.path;
                self.folder_browser_parent = result.parent;
                self.folder_browser_folders = result.folders;
                self.folder_browser_error = None;
            }
            Err(error) => {
                self.folder_browser_error = Some(error);
                self.folder_browser_folders.clear();
            }
        }
        cx.notify();
    }

    pub(crate) fn folder_browser_up(&mut self, cx: &mut Context<Self>) {
        if let Some(parent) = self.folder_browser_parent.clone() {
            self.browse_folder_to(&parent, cx);
        }
    }

    pub(crate) fn folder_browser_select(&mut self, cx: &mut Context<Self>) {
        let path = self.folder_browser_path.clone();
        if path.trim().is_empty() {
            return;
        }
        self.download_output_dir_input
            .update(cx, |input, cx| input.set_value(path.clone(), cx));
        self.remember_download_folder(&path);
        self.close_folder_browser(cx);
    }

    pub(crate) fn close_folder_browser(&mut self, cx: &mut Context<Self>) {
        self.folder_browser_open = false;
        self.folder_browser_error = None;
        self.folder_browser_folders.clear();
        cx.notify();
    }

    // ------------------------------------------------------------------
    // Acciones: jobs e historial de descargas
    // ------------------------------------------------------------------

    fn sync_job_from_manager(&mut self, job_id: &str) {
        if let Some(snapshot) = self.download_manager.get_job(job_id) {
            self.download_jobs_snapshots
                .insert(job_id.to_string(), snapshot);
        }
    }

    pub(crate) fn pause_job(&mut self, job_id: String, cx: &mut Context<Self>) {
        downloads::pause_download(&self.download_manager, &job_id);
        self.sync_job_from_manager(&job_id);
        cx.notify();
    }

    pub(crate) fn resume_job(&mut self, job_id: String, cx: &mut Context<Self>) {
        downloads::resume_download(&self.download_manager, &job_id);
        self.sync_job_from_manager(&job_id);
        cx.notify();
    }

    pub(crate) fn cancel_job(&mut self, job_id: String, cx: &mut Context<Self>) {
        downloads::cancel_download(&self.download_manager, &job_id);
        self.sync_job_from_manager(&job_id);
        cx.notify();
    }

    fn refresh_download_history(&mut self) {
        if let Ok(history) = downloads::load_history(&self.db_path) {
            self.download_history = history;
        }
    }

    pub(crate) fn open_history_folder(&mut self, path: String, cx: &mut Context<Self>) {
        if let Err(error) = downloads::open_folder(&path) {
            self.push_log(LogLevel::Warning, error);
        }
        cx.notify();
    }

    pub(crate) fn delete_history_entry(&mut self, id: i64, cx: &mut Context<Self>) {
        if let Err(error) = downloads::delete_history(&self.db_path, id) {
            self.push_log(LogLevel::Error, error);
        }
        self.refresh_download_history();
        cx.notify();
    }

    pub(crate) fn clear_download_history(&mut self, cx: &mut Context<Self>) {
        match downloads::clear_history(&self.db_path) {
            Ok(_) => {
                self.push_log(LogLevel::Info, "Historial de descargas limpiado.");
                self.download_history.clear();
            }
            Err(error) => self.push_log(LogLevel::Error, error),
        }
        cx.notify();
    }

    pub(crate) fn retry_history_entry(&mut self, id: i64, cx: &mut Context<Self>) {
        let tool = downloads::load_tool_config(&self.db_path);
        match downloads::retry_failed_history(
            self.db_path.clone(),
            id,
            tool.yt_dlp,
            tool.cookies,
            self.download_manager.clone(),
            self.tx.clone(),
        ) {
            Ok(job_id) => {
                if let Some(snapshot) = self.download_manager.get_job(&job_id) {
                    self.download_jobs_snapshots.insert(job_id, snapshot);
                }
                self.push_log(LogLevel::Info, "Reintento de descarga encolado.");
                self.refresh_download_history();
            }
            Err(error) => self.push_log(LogLevel::Error, error),
        }
        cx.notify();
    }

    // ------------------------------------------------------------------
    // Render: Buscar
    // ------------------------------------------------------------------

    pub(crate) fn render_search(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let header = self.view_header(
            "Buscar",
            "Busca canciones o pega una URL de YouTube y descÃ¡rgala con opciones.".to_string(),
            cx,
        );
        let query_value = self.search_input.read(cx).value();
        let can_search = !self.search_loading && !query_value.trim().is_empty();
        let search_button = button(
            "search-submit",
            if self.search_loading {
                "Buscandoâ€¦"
            } else {
                "Buscar"
            },
            Some(icons::SEARCH),
            ButtonKind::Primary,
            !can_search,
            cx.listener(|this: &mut SoniqApp, _: &ClickEvent, _window, cx| {
                this.start_search(cx);
            }),
        );

        let mut search_bar = div()
            .w_full()
            .flex()
            .flex_col()
            .gap(px(10.0))
            .p(px(16.0))
            .rounded(px(theme::CONTAINER_RADIUS))
            .bg(theme::surface())
            .border_1()
            .border_color(theme::border())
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
                            .child(self.search_input.clone()),
                    )
                    .child(search_button),
            );

        if !self.search_history.is_empty() {
            let mut history_row = div()
                .flex()
                .flex_row()
                .flex_wrap()
                .items_center()
                .gap(px(6.0));
            for (index, query) in self.search_history.clone().into_iter().enumerate() {
                let query_for_click = query.clone();
                let query_for_remove = query.clone();
                history_row = history_row.child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(2.0))
                        .h(px(28.0))
                        .pl(px(8.0))
                        .pr(px(2.0))
                        .rounded(px(theme::CONTROL_RADIUS))
                        .bg(theme::elevated())
                        .border_1()
                        .border_color(theme::border())
                        .child(
                            div()
                                .id(SharedString::from(format!("search-history-{index}")))
                                .cursor_pointer()
                                .text_size(theme::ts(10.5))
                                .text_color(theme::text_secondary())
                                .hover(|style| style.text_color(theme::text()))
                                .child(query)
                                .on_click(cx.listener(
                                    move |this: &mut SoniqApp, _: &ClickEvent, _window, cx| {
                                        this.run_search_query(query_for_click.clone(), cx);
                                    },
                                )),
                        )
                        .child(icon_button(
                            format!("search-history-remove-{index}"),
                            icons::CLOSE,
                            false,
                            false,
                            cx.listener(move |this: &mut SoniqApp, _: &ClickEvent, _window, cx| {
                                this.remove_search_history_entry(&query_for_remove, cx);
                            }),
                        )),
                );
            }
            history_row = history_row.child(button(
                "search-history-clear",
                "Limpiar",
                None,
                ButtonKind::Ghost,
                false,
                cx.listener(|this: &mut SoniqApp, _: &ClickEvent, _window, cx| {
                    this.clear_search_history(cx);
                }),
            ));
            search_bar = search_bar
                .child(section_label("BÃšSQUEDAS RECIENTES"))
                .child(history_row);
        }

        let mut content = div()
            .id("search-content")
            .track_scroll(&self.search_scroll)
            .flex()
            .flex_col()
            .gap(px(12.0))
            .flex_1()
            .min_h(px(0.0))
            .w_full()
            .overflow_y_scroll()
            .px(px(24.0))
            .pb(px(24.0))
            .child(search_bar);

        if self.search_download_target.is_some() {
            content = content.child(self.render_download_options_panel(cx));
        }

        if let Some(error) = self.search_error.clone() {
            content = content.child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(8.0))
                    .p(px(12.0))
                    .rounded(px(theme::CONTROL_RADIUS))
                    .bg(theme::error().opacity(0.10))
                    .border_1()
                    .border_color(theme::error().opacity(0.30))
                    .child(svg_icon(icons::ALERT, 15.0, theme::error()))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.0))
                            .text_size(theme::ts(11.5))
                            .text_color(theme::error())
                            .whitespace_normal()
                            .child(error),
                    ),
            );
        }

        if self.search_loading {
            content = content.child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(8.0))
                    .p(px(14.0))
                    .rounded(px(theme::CONTROL_RADIUS))
                    .bg(theme::surface())
                    .border_1()
                    .border_color(theme::border())
                    .child(svg_icon(icons::SYNC, 15.0, theme::accent()))
                    .child(
                        div()
                            .text_size(theme::ts(12.0))
                            .text_color(theme::text_secondary())
                            .child("Buscando en YouTubeâ€¦"),
                    ),
            );
        } else if let Some(results) = self.search_results.clone() {
            if results.is_empty() {
                content = content.child(
                    div()
                        .flex()
                        .flex_col()
                        .items_center()
                        .gap(px(6.0))
                        .p(px(28.0))
                        .rounded(px(theme::CONTAINER_RADIUS))
                        .bg(theme::surface())
                        .border_1()
                        .border_color(theme::border())
                        .child(svg_icon(icons::SEARCH, 26.0, theme::text_disabled()))
                        .child(
                            div()
                                .text_size(theme::ts(13.0))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(theme::text())
                                .child("Sin resultados"),
                        )
                        .child(hint(
                            "Prueba con otro tÃ­tulo o artista, o pega una URL de YouTube.",
                        )),
                );
            } else {
                let mut rows: Vec<AnyElement> = Vec::with_capacity(results.len());
                for (index, result) in results.into_iter().enumerate() {
                    let selected = self
                        .search_download_target
                        .as_ref()
                        .map(|target| target.video_id == result.video_id)
                        .unwrap_or(false);
                    let result_for_click = result.clone();
                    let duration = result
                        .duration_seconds
                        .map(|seconds| format_minutes_seconds(seconds * 1000))
                        .unwrap_or_default();
                    let artist = result
                        .artist
                        .clone()
                        .unwrap_or_else(|| "Artista desconocido".to_string());
                    rows.push(
                        div()
                            .id(SharedString::from(format!("search-result-{index}")))
                            .w_full()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(12.0))
                            .p(px(12.0))
                            .rounded(px(theme::CONTAINER_RADIUS))
                            .bg(theme::surface())
                            .border_1()
                            .border_color(if selected {
                                theme::accent().opacity(0.55)
                            } else {
                                theme::border()
                            })
                            .hover(|style| style.border_color(theme::accent().opacity(0.35)))
                            .child(thumbnail(result.thumbnail_url.as_deref(), 48.0))
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .gap(px(2.0))
                                    .flex_1()
                                    .min_w(px(0.0))
                                    .child(
                                        div()
                                            .text_size(theme::ts(12.5))
                                            .line_height(theme::lh(16.0))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(theme::text())
                                            .truncate()
                                            .child(result.title.clone()),
                                    )
                                    .child(
                                        div()
                                            .text_size(theme::ts(10.5))
                                            .line_height(theme::lh(14.0))
                                            .text_color(theme::text_secondary())
                                            .truncate()
                                            .child(artist),
                                    ),
                            )
                            .child(
                                div()
                                    .text_size(theme::ts(10.5))
                                    .text_color(theme::text_secondary())
                                    .whitespace_nowrap()
                                    .child(duration),
                            )
                            .child(button(
                                format!("search-download-{index}"),
                                "Descargar",
                                Some(icons::DOWNLOAD),
                                ButtonKind::Secondary,
                                false,
                                cx.listener(
                                    move |this: &mut SoniqApp, _: &ClickEvent, _window, cx| {
                                        this.select_search_download(result_for_click.clone(), cx);
                                    },
                                ),
                            ))
                            .into_any_element(),
                    );
                }
                content = content
                    .child(section_label("RESULTADOS"))
                    .child(div().flex().flex_col().gap(px(8.0)).children(rows));
            }
        } else if self.search_error.is_none() && !self.search_loading {
            content = content.child(
                div()
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap(px(8.0))
                    .p(px(32.0))
                    .rounded(px(theme::CONTAINER_RADIUS))
                    .bg(theme::surface())
                    .border_1()
                    .border_color(theme::border())
                    .child(svg_icon(icons::SEARCH, 28.0, theme::text_disabled()))
                    .child(
                        div()
                            .text_size(theme::ts(13.5))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme::text())
                            .child("Busca mÃºsica en YouTube"),
                    )
                    .child(hint(
                        "Escribe una canciÃ³n o artista; si pegas una URL de video se consulta directamente.",
                    )),
            );
        }

        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h(px(0.0))
            .w_full()
            .child(header)
            .child(content)
            .into_any_element()
    }

    pub(crate) fn render_download_options_panel(&mut self, cx: &mut Context<Self>) -> Div {
        let playlist_pending = self.playlist_download_pending.clone();
        let search_target = self.search_download_target.clone();
        let has_target = playlist_pending.is_some() || search_target.is_some();
        let (target_title, target_url) = if let Some(pending) = &playlist_pending {
            (
                pending.playlist_title.clone(),
                format!("{} pista(s) seleccionada(s)", pending.entries.len()),
            )
        } else if let Some(target) = &search_target {
            (target.title.clone(), target.url.clone())
        } else {
            (String::new(), String::new())
        };
        let output_dir_empty = self
            .download_output_dir_input
            .read(cx)
            .value()
            .trim()
            .is_empty();
        let playlist_context = playlist_pending.is_some();
        let quality = if playlist_context {
            self.playlist_opt_quality.clone()
        } else {
            self.download_opt_quality.clone()
        };
        let container = if playlist_context {
            self.playlist_opt_container.clone()
        } else {
            self.download_opt_container.clone()
        };
        let embed_thumbnail = if playlist_context {
            self.playlist_opt_embed_thumbnail
        } else {
            self.download_opt_embed_thumbnail
        };
        let embed_metadata = if playlist_context {
            self.playlist_opt_embed_metadata
        } else {
            self.download_opt_embed_metadata
        };
        let recent_folders = self.download_recent_folders.clone();

        let mut quality_row = div()
            .flex()
            .flex_row()
            .flex_wrap()
            .items_center()
            .gap(px(6.0));
        for (value, label) in QUALITY_OPTIONS {
            quality_row = quality_row.child(option_chip(
                format!("download-quality-{value}"),
                label,
                quality == value,
                cx.listener(move |this: &mut SoniqApp, _: &ClickEvent, _window, cx| {
                    this.set_quality_option(value, cx);
                }),
            ));
        }

        let mut container_row = div()
            .flex()
            .flex_row()
            .flex_wrap()
            .items_center()
            .gap(px(6.0));
        for (value, label) in CONTAINER_OPTIONS {
            container_row = container_row.child(option_chip(
                format!("download-container-{value}"),
                label,
                container == value,
                cx.listener(move |this: &mut SoniqApp, _: &ClickEvent, _window, cx| {
                    this.set_container_option(value, cx);
                }),
            ));
        }

        let mut recent_row = div()
            .flex()
            .flex_row()
            .flex_wrap()
            .items_center()
            .gap(px(6.0));
        for (index, folder) in recent_folders.into_iter().enumerate() {
            let folder_for_click = folder.clone();
            let folder_for_remove = folder.clone();
            recent_row = recent_row.child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(2.0))
                    .h(px(26.0))
                    .pl(px(8.0))
                    .pr(px(2.0))
                    .rounded(px(theme::CONTROL_RADIUS))
                    .bg(theme::elevated())
                    .border_1()
                    .border_color(theme::border())
                    .child(
                        div()
                            .id(SharedString::from(format!("recent-folder-{index}")))
                            .cursor_pointer()
                            .text_size(theme::ts(10.0))
                            .text_color(theme::text_secondary())
                            .hover(|style| style.text_color(theme::text()))
                            .child(folder.clone())
                            .on_click(cx.listener(
                                move |this: &mut SoniqApp, _: &ClickEvent, _window, cx| {
                                    this.apply_recent_folder(folder_for_click.clone(), cx);
                                },
                            )),
                    )
                    .child(icon_button(
                        format!("recent-folder-remove-{index}"),
                        icons::CLOSE,
                        false,
                        false,
                        cx.listener(move |this: &mut SoniqApp, _: &ClickEvent, _window, cx| {
                            this.remove_recent_folder(&folder_for_remove, cx);
                        }),
                    )),
            );
        }

        let mut card = div()
            .w_full()
            .flex()
            .flex_col()
            .gap(px(12.0))
            .p(px(16.0))
            .rounded(px(theme::CONTAINER_RADIUS))
            .bg(theme::surface())
            .border_1()
            .border_color(theme::accent().opacity(0.35))
            .child(section_label("OPCIONES DE DESCARGA"))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(2.0))
                    .child(
                        div()
                            .text_size(theme::ts(12.5))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme::text())
                            .truncate()
                            .child(target_title),
                    )
                    .child(
                        div()
                            .font_family("Consolas")
                            .text_size(theme::ts(10.0))
                            .text_color(theme::text_disabled())
                            .truncate()
                            .child(target_url),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(5.0))
                    .child(inspector_label("Carpeta de salida"))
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
                                    .child(self.download_output_dir_input.clone()),
                            )
                            .child(icon_button(
                                "download-browse-folder",
                                icons::FOLDER,
                                false,
                                false,
                                cx.listener(|this: &mut SoniqApp, _: &ClickEvent, _window, cx| {
                                    this.open_folder_browser(cx);
                                }),
                            )),
                    ),
            );
        if !self.download_recent_folders.is_empty() {
            card = card
                .child(section_label("CARPETAS RECIENTES"))
                .child(recent_row);
        }
        card = card
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(5.0))
                    .child(inspector_label("Calidad"))
                    .child(quality_row),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(5.0))
                    .child(inspector_label("Formato"))
                    .child(container_row),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .flex_wrap()
                    .items_center()
                    .gap(px(6.0))
                    .child(toggle_chip(
                        "download-embed-thumbnail",
                        "Incrustar portada",
                        embed_thumbnail,
                        cx.listener(|this: &mut SoniqApp, _: &ClickEvent, _window, cx| {
                            this.toggle_embed_thumbnail(cx);
                        }),
                    ))
                    .child(toggle_chip(
                        "download-embed-metadata",
                        "Incrustar metadatos",
                        embed_metadata,
                        cx.listener(|this: &mut SoniqApp, _: &ClickEvent, _window, cx| {
                            this.toggle_embed_metadata(cx);
                        }),
                    )),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(8.0))
                    .child(button(
                        "download-options-close",
                        "Cerrar",
                        None,
                        ButtonKind::Ghost,
                        false,
                        cx.listener(|this: &mut SoniqApp, _: &ClickEvent, _window, cx| {
                            this.close_search_download(cx);
                        }),
                    ))
                    .child(div().flex_1())
                    .child(button(
                        "download-options-start",
                        "Iniciar descarga",
                        Some(icons::DOWNLOAD),
                        ButtonKind::Primary,
                        output_dir_empty || !has_target,
                        cx.listener(|this: &mut SoniqApp, _: &ClickEvent, _window, cx| {
                            this.start_download_from_options(cx);
                        }),
                    )),
            );
        card
    }

    // ------------------------------------------------------------------
    // Render: Descargas
    // ------------------------------------------------------------------

    pub(crate) fn render_downloads(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let mut active: Vec<DownloadJobSnapshot> = self
            .download_jobs_snapshots
            .values()
            .filter(|snapshot| !snapshot.state.is_terminal())
            .cloned()
            .collect();
        active.sort_by(|a, b| b.created_at.cmp(&a.created_at));
        let completed: Vec<DownloadHistoryEntry> = self
            .download_history
            .iter()
            .filter(|entry| entry.status == DownloadHistoryStatus::Completed)
            .cloned()
            .collect();
        let failed: Vec<DownloadHistoryEntry> = self
            .download_history
            .iter()
            .filter(|entry| entry.status == DownloadHistoryStatus::Failed)
            .cloned()
            .collect();
        let subtitle = if active.is_empty() {
            "Tu biblioteca de descargas y el historial persistente".to_string()
        } else if active.len() == 1 {
            "1 descarga activa Â· historial persistente".to_string()
        } else {
            format!(
                "{} descargas activas Â· historial persistente",
                active.len()
            )
        };
        let header = self.view_header("Descargas", subtitle, cx);

        let mut body = div()
            .id("downloads-content")
            .track_scroll(&self.downloads_scroll)
            .flex()
            .flex_col()
            .gap(px(12.0))
            .flex_1()
            .min_h(px(0.0))
            .w_full()
            .overflow_y_scroll()
            .px(px(24.0))
            .pb(px(24.0));

        if !active.is_empty() {
            let mut cards: Vec<AnyElement> = Vec::with_capacity(active.len());
            for snapshot in active {
                cards.push(render_job_card(&snapshot, cx));
            }
            body = body
                .child(section_label("ACTIVAS"))
                .child(div().flex().flex_col().gap(px(8.0)).children(cards));
        }

        let clear_button = if self.download_history.is_empty() {
            div().into_any_element()
        } else {
            button(
                "downloads-clear-history",
                "Limpiar historial",
                Some(icons::TRASH),
                ButtonKind::DangerGhost,
                false,
                cx.listener(|this: &mut SoniqApp, _: &ClickEvent, _window, cx| {
                    this.clear_download_history(cx);
                }),
            )
            .into_any_element()
        };
        body = body.child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(8.0))
                .child(section_label("COMPLETADAS"))
                .child(clear_button),
        );

        if completed.is_empty() {
            body = body.child(
                div()
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap(px(6.0))
                    .p(px(26.0))
                    .rounded(px(theme::CONTAINER_RADIUS))
                    .bg(theme::surface())
                    .border_1()
                    .border_color(theme::border())
                    .child(svg_icon(icons::DOWNLOAD, 24.0, theme::text_disabled()))
                    .child(
                        div()
                            .text_size(theme::ts(12.5))
                            .text_color(theme::text_secondary())
                            .child("No hay descargas completadas"),
                    ),
            );
        } else {
            let rows: Vec<AnyElement> = completed
                .iter()
                .map(|entry| render_history_row(entry, false, cx))
                .collect();
            body = body.child(div().flex().flex_col().gap(px(6.0)).children(rows));
        }

        if !failed.is_empty() {
            let rows: Vec<AnyElement> = failed
                .iter()
                .map(|entry| render_history_row(entry, true, cx))
                .collect();
            body = body
                .child(section_label("FALLIDAS"))
                .child(div().flex().flex_col().gap(px(6.0)).children(rows));
        }

        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h(px(0.0))
            .w_full()
            .child(header)
            .child(body)
            .into_any_element()
    }

    // ------------------------------------------------------------------
    // Render: modal de navegador de carpetas
    // ------------------------------------------------------------------

    pub(crate) fn render_folder_browser(&mut self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if !self.folder_browser_open {
            return None;
        }
        let path = self.folder_browser_path.clone();
        let parent = self.folder_browser_parent.clone();
        let folders: Vec<FolderItem> = self.folder_browser_folders.clone();
        let error = self.folder_browser_error.clone();
        let can_select = !path.trim().is_empty() && error.is_none();

        let close_button = icon_button(
            "folder-browser-close-x",
            icons::CLOSE,
            false,
            false,
            cx.listener(|this: &mut SoniqApp, _: &ClickEvent, _window, cx| {
                this.close_folder_browser(cx);
            }),
        );

        let header = div()
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .gap(px(12.0))
            .px(px(18.0))
            .py(px(14.0))
            .border_b_1()
            .border_color(theme::border())
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(2.0))
                    .flex_1()
                    .min_w(px(0.0))
                    .child(
                        div()
                            .text_size(theme::ts(14.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme::text())
                            .child("Elegir carpeta"),
                    )
                    .child(
                        div()
                            .font_family("Consolas")
                            .text_size(theme::ts(10.0))
                            .text_color(theme::text_disabled())
                            .truncate()
                            .child(if path.is_empty() {
                                "Unidades".to_string()
                            } else {
                                path.clone()
                            }),
                    ),
            )
            .child(close_button);

        let mut body = div()
            .flex()
            .flex_col()
            .gap(px(8.0))
            .flex_1()
            .min_h(px(0.0))
            .p(px(16.0));
        if let Some(_parent) = parent {
            body = body.child(button(
                "folder-browser-up",
                "Subir un nivel",
                Some(icons::FOLDER),
                ButtonKind::Ghost,
                false,
                cx.listener(|this: &mut SoniqApp, _: &ClickEvent, _window, cx| {
                    this.folder_browser_up(cx);
                }),
            ));
        }
        if let Some(error) = error {
            body = body.child(
                div()
                    .p(px(10.0))
                    .rounded(px(theme::CONTROL_RADIUS))
                    .bg(theme::error().opacity(0.10))
                    .border_1()
                    .border_color(theme::error().opacity(0.30))
                    .text_size(theme::ts(11.5))
                    .text_color(theme::error())
                    .whitespace_normal()
                    .child(error),
            );
        }
        let mut list = div()
            .id("folder-browser-list")
            .flex()
            .flex_col()
            .gap(px(4.0))
            .max_h(px(300.0))
            .overflow_y_scroll();
        if folders.is_empty() {
            list = list.child(hint("No hay subcarpetas en esta ubicaciÃ³n."));
        } else {
            for (index, folder) in folders.into_iter().enumerate() {
                let folder_name = folder.name.clone();
                let folder_path = folder.path.clone();
                list = list.child(
                    div()
                        .id(SharedString::from(format!("folder-browser-item-{index}")))
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(9.0))
                        .w_full()
                        .px(px(10.0))
                        .py(px(8.0))
                        .rounded(px(theme::CONTROL_RADIUS))
                        .border_1()
                        .border_color(theme::border())
                        .bg(theme::elevated())
                        .text_size(theme::ts(12.0))
                        .text_color(theme::text())
                        .cursor_pointer()
                        .hover(|style| style.border_color(theme::accent().opacity(0.45)))
                        .child(svg_icon(icons::FOLDER, 15.0, theme::text_secondary()))
                        .child(folder_name)
                        .on_click(cx.listener(
                            move |this: &mut SoniqApp, _: &ClickEvent, _window, cx| {
                                this.browse_folder_to(&folder_path, cx);
                            },
                        )),
                );
            }
        }
        body = body.child(list);

        let footer = div()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(8.0))
            .px(px(18.0))
            .py(px(13.0))
            .border_t_1()
            .border_color(theme::border())
            .child(button(
                "folder-browser-cancel",
                "Cancelar",
                None,
                ButtonKind::Ghost,
                false,
                cx.listener(|this: &mut SoniqApp, _: &ClickEvent, _window, cx| {
                    this.close_folder_browser(cx);
                }),
            ))
            .child(div().flex_1())
            .child(button(
                "folder-browser-select",
                "Seleccionar esta carpeta",
                Some(icons::APPROVE),
                ButtonKind::Primary,
                !can_select,
                cx.listener(|this: &mut SoniqApp, _: &ClickEvent, _window, cx| {
                    this.folder_browser_select(cx);
                }),
            ));

        let card = div()
            .id("folder-browser-card")
            .w_full()
            .max_w(px(560.0))
            .max_h(px(560.0))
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
                    this.close_folder_browser(cx);
                },
            ))
            .child(header)
            .child(body)
            .child(footer);

        Some(
            div()
                .id("folder-browser-backdrop")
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

// -------------------------------------------------------------------------
// Componentes y helpers de la vista de descargas
// -------------------------------------------------------------------------

fn looks_like_youtube_url(input: &str) -> bool {
    let lower = input.trim().to_ascii_lowercase();
    (lower.starts_with("http://") || lower.starts_with("https://"))
        && (lower.contains("youtube.com") || lower.contains("youtu.be"))
}

fn search_result_from_video_info(info: &YtDlpVideoInfo) -> SearchResult {
    SearchResult {
        video_id: info.id.clone(),
        title: info.title.clone(),
        artist: info.artist_name(),
        album: info
            .album
            .clone()
            .filter(|value| !value.trim().is_empty())
            .or_else(|| {
                info.playlist_title
                    .clone()
                    .filter(|value| !value.trim().is_empty())
            }),
        url: info.resolved_url(),
        thumbnail_url: info.best_thumbnail(),
        duration_seconds: info.duration_seconds(),
        uploader: info
            .uploader
            .clone()
            .filter(|value| !value.trim().is_empty()),
        channel: info
            .channel
            .clone()
            .filter(|value| !value.trim().is_empty()),
        search_position: Some(1),
        source: "youtube".to_string(),
    }
}

pub(crate) fn option_chip(
    id: impl Into<SharedString>,
    label: impl Into<SharedString>,
    selected: bool,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut gpui::App) + 'static,
) -> Stateful<Div> {
    div()
        .id(id.into())
        .flex()
        .flex_row()
        .items_center()
        .gap(px(5.0))
        .h(theme::sz(26.0))
        .px(px(10.0))
        .rounded(px(theme::CONTROL_RADIUS))
        .border_1()
        .border_color(if selected {
            theme::accent().opacity(0.40)
        } else {
            theme::border()
        })
        .bg(if selected {
            theme::accent_soft()
        } else {
            theme::elevated()
        })
        .text_size(theme::ts(11.0))
        .font_weight(if selected {
            FontWeight::MEDIUM
        } else {
            FontWeight::NORMAL
        })
        .text_color(if selected {
            theme::accent()
        } else {
            theme::text_secondary()
        })
        .cursor_pointer()
        .hover(|style| style.border_color(theme::accent().opacity(0.35)))
        .active(|style| style.opacity(0.85))
        .on_click(on_click)
        .child(label.into())
}

fn toggle_chip(
    id: impl Into<SharedString>,
    label: &'static str,
    enabled: bool,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut gpui::App) + 'static,
) -> Stateful<Div> {
    let mut chip = option_chip(id, label, enabled, on_click);
    if enabled {
        chip = chip.child(svg_icon(icons::CHECK, 11.0, theme::accent()));
    }
    chip
}

/// Extrae la resolución (`ANCHOxALTO`) de una URL de portada. Devuelve el
/// patrón encontrado (`600x600bb`, `300x300`, etc.) o `None` si la URL no lo
/// trae embebido. Las URLs de Spotify (`i.scdn.co`) no traen resolución, pero
/// todas devuelven `640x640`, así que se informa como valor fijo.
pub(crate) fn cover_resolution(url: &str) -> Option<String> {
    let re = regex::Regex::new(r"(\d{2,4}x\d{2,4})").ok()?;
    if let Some(caps) = re.captures(url) {
        return Some(caps[1].to_string());
    }
    if url.contains("i.scdn.co") {
        return Some("640x640".to_string());
    }
    None
}

pub(crate) fn thumbnail(url: Option<&str>, size: f32) -> AnyElement {
    // La imagen se envuelve en un div con tamaño fijo y `overflow_hidden`:
    // sin el envoltorio el `<img>` de GPUI puede desbordar su caja (la
    // miniatura "se pasaba" del hueco que le correspondía en la fila).
    if let Some(url) = url.map(str::trim).filter(|value| !value.is_empty()) {
        div()
            .size(px(size))
            .flex_shrink_0()
            .rounded(px(6.0))
            .overflow_hidden()
            .child(
                img(SharedString::from(url.to_string()))
                    .size(px(size))
                    .object_fit(ObjectFit::Cover)
                    .with_fallback(move || placeholder_thumbnail(size)),
            )
            .into_any_element()
    } else {
        placeholder_thumbnail(size)
    }
}

fn placeholder_thumbnail(size: f32) -> AnyElement {
    div()
        .size(px(size))
        .flex_shrink_0()
        .rounded(px(6.0))
        .bg(theme::elevated())
        .border_1()
        .border_color(theme::border())
        .flex()
        .items_center()
        .justify_center()
        .child(svg_icon(
            icons::MUSIC,
            (size * 0.4).max(12.0),
            theme::text_disabled(),
        ))
        .into_any_element()
}

fn progress_bar(percent: f64, height: f32) -> Div {
    let fraction = (percent / 100.0).clamp(0.0, 1.0) as f32;
    div()
        .w_full()
        .h(px(height))
        .rounded(px(999.0))
        .bg(theme::elevated())
        .overflow_hidden()
        .child(
            div()
                .h_full()
                .w(relative(fraction))
                .rounded(px(999.0))
                .bg(theme::accent()),
        )
}

fn job_state_label_tone(state: JobState) -> (&'static str, Tone) {
    match state {
        JobState::Queued => ("En cola", Tone::Neutral),
        JobState::Running => ("Descargando", Tone::Success),
        JobState::Paused => ("Pausado", Tone::Warning),
        JobState::Completed => ("Completada", Tone::Success),
        JobState::Failed => ("Fallida", Tone::Error),
        JobState::Cancelled => ("Cancelada", Tone::Warning),
    }
}

fn render_job_card(snapshot: &DownloadJobSnapshot, cx: &mut Context<SoniqApp>) -> AnyElement {
    let job_id = snapshot.id.clone();
    let title = snapshot
        .playlist_title
        .clone()
        .or_else(|| snapshot.title.clone())
        .unwrap_or_else(|| "Descarga".to_string());
    let (state_label, state_tone) = job_state_label_tone(snapshot.state);
    let is_paused = snapshot.state == JobState::Paused;
    let is_running = snapshot.state == JobState::Running;
    let progress = snapshot.progress.clamp(0.0, 100.0);
    let message = snapshot.message.clone();
    let current = snapshot.current_track.clone();
    let is_playlist = snapshot.kind == soniq_downloader::DownloadJobKind::Playlist;

    let pause_resume = if is_paused {
        let id = job_id.clone();
        button(
            format!("job-resume-{job_id}"),
            "Reanudar",
            Some(icons::PLAY),
            ButtonKind::Secondary,
            false,
            cx.listener(move |this: &mut SoniqApp, _: &ClickEvent, _window, cx| {
                this.resume_job(id.clone(), cx);
            }),
        )
    } else {
        let id = job_id.clone();
        button(
            format!("job-pause-{job_id}"),
            "Pausar",
            Some(icons::PAUSE),
            ButtonKind::Secondary,
            !is_running,
            cx.listener(move |this: &mut SoniqApp, _: &ClickEvent, _window, cx| {
                this.pause_job(id.clone(), cx);
            }),
        )
    };
    let cancel_id = job_id.clone();
    let cancel_button = button(
        format!("job-cancel-{job_id}"),
        "Cancelar",
        Some(icons::CLOSE),
        ButtonKind::DangerGhost,
        false,
        cx.listener(move |this: &mut SoniqApp, _: &ClickEvent, _window, cx| {
            this.cancel_job(cancel_id.clone(), cx);
        }),
    );

    let mut card = div()
        .id(SharedString::from(format!("job-card-{job_id}")))
        .w_full()
        .flex()
        .flex_col()
        .gap(px(8.0))
        .p(px(14.0))
        .rounded(px(theme::CONTAINER_RADIUS))
        .bg(theme::surface())
        .border_1()
        .border_color(if is_paused {
            theme::warning().opacity(0.35)
        } else {
            theme::border()
        })
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(10.0))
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
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(theme::text())
                                .truncate()
                                .child(title),
                        )
                        .child(
                            div()
                                .text_size(theme::ts(10.5))
                                .text_color(theme::text_secondary())
                                .truncate()
                                .child(message),
                        ),
                )
                .child(badge(state_label, state_tone))
                .child(pause_resume)
                .child(cancel_button),
        );

    let mut info_row = div()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(10.0))
        .text_size(theme::ts(10.5))
        .text_color(theme::text_secondary());
    if is_playlist {
        info_row = info_row.child(format!(
            "{}/{} pistas",
            snapshot.completed_tracks, snapshot.selected_tracks
        ));
    }
    info_row = info_row.child(format!("{progress:.0}%"));
    if let Some(speed) = snapshot.speed_bytes_per_second {
        info_row = info_row.child(format!("{:.1} MB/s", speed / 1_048_576.0));
    }
    if let Some(eta) = snapshot.eta_seconds {
        info_row = info_row.child(format!("ETA {}", format_eta(Some(eta))));
    }
    card = card.child(progress_bar(progress, 5.0)).child(info_row);

    if let Some(track) = current {
        let mut track_row = div()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(10.0))
            .pt(px(2.0))
            .child(thumbnail(track.thumbnail_url.as_deref(), 36.0))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(2.0))
                    .flex_1()
                    .min_w(px(0.0))
                    .child(
                        div()
                            .text_size(theme::ts(11.5))
                            .text_color(theme::text())
                            .truncate()
                            .child(track.title.clone()),
                    )
                    .child(
                        div()
                            .text_size(theme::ts(10.0))
                            .text_color(theme::text_secondary())
                            .truncate()
                            .child(
                                track
                                    .artist
                                    .clone()
                                    .unwrap_or_else(|| "YouTube".to_string()),
                            ),
                    ),
            );
        if let Some(song_percent) = snapshot.song_percent {
            track_row = track_row.child(
                div()
                    .w(px(140.0))
                    .flex()
                    .flex_col()
                    .gap(px(3.0))
                    .child(progress_bar(song_percent, 4.0))
                    .child(
                        div()
                            .text_size(theme::ts(9.5))
                            .text_color(theme::text_disabled())
                            .child(format!("{song_percent:.0}%")),
                    ),
            );
        }
        card = card.child(track_row);
    }

    if let Some(error) = snapshot.error.clone() {
        card = card.child(
            div()
                .text_size(theme::ts(10.5))
                .text_color(theme::error())
                .whitespace_normal()
                .child(error),
        );
    }

    card.into_any_element()
}

fn render_history_row(
    entry: &DownloadHistoryEntry,
    failed: bool,
    cx: &mut Context<SoniqApp>,
) -> AnyElement {
    let id = entry.id;
    let title = if entry.title.trim().is_empty() {
        "Sin tÃ­tulo".to_string()
    } else {
        entry.title.clone()
    };
    let artist = entry
        .artist
        .clone()
        .unwrap_or_else(|| "Artista desconocido".to_string());
    let date = format_date_from_ms(entry.updated_at);
    let duration = entry
        .duration_ms
        .map(format_minutes_seconds)
        .unwrap_or_default();
    let open_path = entry
        .filepath
        .clone()
        .or_else(|| Some(entry.output_dir.clone()))
        .filter(|path| !path.trim().is_empty());

    let mut card = div()
        .id(SharedString::from(format!("history-row-{id}")))
        .w_full()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(12.0))
        .p(px(12.0))
        .rounded(px(theme::CONTAINER_RADIUS))
        .bg(theme::surface())
        .border_1()
        .border_color(if failed {
            theme::error().opacity(0.28)
        } else {
            theme::border()
        })
        .child(thumbnail(entry.thumbnail_url.as_deref(), 40.0))
        .child(
            div()
                .flex()
                .flex_col()
                .gap(px(2.0))
                .flex_1()
                .min_w(px(0.0))
                .child(
                    div()
                        .text_size(theme::ts(12.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(theme::text())
                        .truncate()
                        .child(title),
                )
                .child(
                    div()
                        .text_size(theme::ts(10.0))
                        .text_color(theme::text_secondary())
                        .truncate()
                        .child(artist),
                )
                .when(failed, |el| {
                    el.child(
                        div()
                            .text_size(theme::ts(10.0))
                            .text_color(theme::error())
                            .whitespace_normal()
                            .child(
                                entry
                                    .error
                                    .clone()
                                    .unwrap_or_else(|| "Descarga fallida".to_string()),
                            ),
                    )
                })
                .when(!failed, |el| {
                    let path = entry
                        .filepath
                        .clone()
                        .or_else(|| Some(entry.output_dir.clone()))
                        .unwrap_or_default();
                    if path.trim().is_empty() {
                        el
                    } else {
                        el.child(
                            div()
                                .font_family("Consolas")
                                .text_size(theme::ts(9.5))
                                .text_color(theme::text_disabled())
                                .truncate()
                                .child(path),
                        )
                    }
                }),
        )
        .child(
            div()
                .flex()
                .flex_col()
                .items_end()
                .gap(px(2.0))
                .flex_shrink_0()
                .when(!duration.is_empty(), |el| {
                    el.child(
                        div()
                            .text_size(theme::ts(10.0))
                            .text_color(theme::text_secondary())
                            .child(duration),
                    )
                })
                .child(
                    div()
                        .text_size(theme::ts(9.5))
                        .text_color(theme::text_disabled())
                        .child(date),
                ),
        );

    if failed {
        let retry_id = id;
        card = card.child(button(
            format!("history-retry-{id}"),
            "Reintentar",
            Some(icons::SYNC),
            ButtonKind::Secondary,
            false,
            cx.listener(move |this: &mut SoniqApp, _: &ClickEvent, _window, cx| {
                this.retry_history_entry(retry_id, cx);
            }),
        ));
    } else if let Some(path) = open_path {
        let open_path = path.clone();
        card = card.child(icon_button(
            format!("history-open-{id}"),
            icons::FOLDER,
            false,
            false,
            cx.listener(move |this: &mut SoniqApp, _: &ClickEvent, _window, cx| {
                this.open_history_folder(open_path.clone(), cx);
            }),
        ));
    }
    let remove_id = id;
    card = card.child(icon_button(
        format!("history-remove-{id}"),
        icons::TRASH,
        false,
        false,
        cx.listener(move |this: &mut SoniqApp, _: &ClickEvent, _window, cx| {
            this.delete_history_entry(remove_id, cx);
        }),
    ));

    card.into_any_element()
}

fn format_eta(seconds: Option<u64>) -> String {
    let Some(seconds) = seconds else {
        return String::new();
    };
    if seconds < 60 {
        format!("{seconds}s")
    } else if seconds < 3600 {
        format!("{}m {}s", seconds / 60, seconds % 60)
    } else {
        format!("{}h {}m", seconds / 3600, (seconds % 3600) / 60)
    }
}

fn format_date_from_ms(ms: i64) -> String {
    if ms <= 0 {
        return String::new();
    }
    let days = ms.div_euclid(86_400_000);
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let mut year = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    if month <= 2 {
        year += 1;
    }
    format!("{day:02}/{month:02}/{year}")
}
