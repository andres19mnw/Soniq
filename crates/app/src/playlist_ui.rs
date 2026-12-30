//! Vista GPUI de Playlist (inspección y descarga selectiva), Etapa Y4.

use std::path::PathBuf;

use gpui::{
    div, prelude::*, px, AnyElement, ClickEvent, Context, FontWeight, InteractiveElement,
    IntoElement, MouseButton, ParentElement, SharedString, Styled,
};
use soniq_downloader::{PlaylistEntry, YtDlpOptions, YtDlpRunner};
use soniq_storage::{save_playlist_settings, Database};

use crate::download_ui::{thumbnail, PlaylistDownloadPending};
use crate::downloads::{
    self, DownloadTrackInput, HISTORY_LIMIT_PLAYLIST_URL, HISTORY_PLAYLIST_URL,
};
use crate::state::{BackgroundMessage, LogLevel};
use crate::{
    button, format_minutes_seconds, hint, icon_button, section_label, svg_icon, ButtonKind,
    SoniqApp,
};
use crate::{icons, theme};

impl SoniqApp {
    pub(crate) fn start_playlist_inspect(&mut self, cx: &mut Context<Self>) {
        if self.playlist_loading {
            return;
        }
        let url = self.playlist_input.read(cx).value().trim().to_string();
        if url.is_empty() {
            return;
        }
        let _ = downloads::add_recent(
            &self.db_path,
            HISTORY_PLAYLIST_URL,
            &url,
            HISTORY_LIMIT_PLAYLIST_URL,
        );
        self.playlist_history =
            downloads::list_recent(&self.db_path, HISTORY_PLAYLIST_URL).unwrap_or_default();
        self.playlist_loading = true;
        self.playlist_error = None;
        self.playlist_pending_url = Some(url.clone());
        self.playlist_info = None;
        self.playlist_selected.clear();
        self.playlist_page = 0;
        self.playlist_download_pending = None;
        self.playlist_dragging = false;
        self.playlist_drag_last = None;
        self.playlist_scroll.scroll_to_top_of_item(0);

        let tool = downloads::load_tool_config(&self.db_path);
        let tx = self.tx.clone();
        let url_for_thread = url.clone();
        std::thread::spawn(move || {
            let runner = YtDlpRunner::new(YtDlpOptions {
                executable: PathBuf::from(&tool.yt_dlp),
                cookies: tool.cookies.clone(),
                ..YtDlpOptions::default()
            });
            let result = runner
                .inspect_playlist(&url_for_thread)
                .map_err(|error| error.to_string());
            let _ = tx.send(BackgroundMessage::PlaylistInspected {
                url: url_for_thread,
                result,
            });
        });
        cx.notify();
    }

    pub(crate) fn load_playlist_url(&mut self, url: String, cx: &mut Context<Self>) {
        self.playlist_input
            .update(cx, |input, cx| input.set_value(url, cx));
        self.start_playlist_inspect(cx);
    }

    pub(crate) fn remove_playlist_history_entry(&mut self, url: &str, cx: &mut Context<Self>) {
        let _ = downloads::remove_recent(&self.db_path, HISTORY_PLAYLIST_URL, url);
        self.playlist_history =
            downloads::list_recent(&self.db_path, HISTORY_PLAYLIST_URL).unwrap_or_default();
        cx.notify();
    }

    pub(crate) fn clear_playlist_history(&mut self, cx: &mut Context<Self>) {
        let _ = downloads::clear_recent(&self.db_path, HISTORY_PLAYLIST_URL);
        self.playlist_history.clear();
        cx.notify();
    }

    fn apply_playlist_selection(&mut self, position: usize, selected: bool) {
        if selected {
            self.playlist_selected.insert(position);
        } else {
            self.playlist_selected.remove(&position);
        }
    }

    pub(crate) fn begin_playlist_drag(&mut self, position: usize, cx: &mut Context<Self>) {
        let selected = self.playlist_selected.contains(&position);
        self.playlist_drag_selecting = !selected;
        self.playlist_dragging = true;
        self.playlist_drag_last = Some(position);
        self.apply_playlist_selection(position, self.playlist_drag_selecting);
        self.playlist_download_pending = None;
        cx.notify();
    }

    pub(crate) fn continue_playlist_drag(&mut self, position: usize, cx: &mut Context<Self>) {
        if !self.playlist_dragging || self.playlist_drag_last == Some(position) {
            return;
        }
        let previous = self.playlist_drag_last.unwrap_or(position);
        self.playlist_drag_last = Some(position);
        let selecting = self.playlist_drag_selecting;
        let lo = previous.min(position);
        let hi = previous.max(position);
        for candidate in lo..=hi {
            self.apply_playlist_selection(candidate, selecting);
        }
        self.playlist_download_pending = None;
        cx.notify();
    }

    pub(crate) fn end_playlist_drag(&mut self, cx: &mut Context<Self>) {
        if self.playlist_dragging {
            self.playlist_dragging = false;
            self.playlist_drag_last = None;
            cx.notify();
        }
    }

    pub(crate) fn toggle_playlist_all(&mut self, cx: &mut Context<Self>) {
        let Some(info) = self.playlist_info.clone() else {
            return;
        };
        let total = info.total_tracks;
        if total > 0 && self.playlist_selected.len() >= total {
            self.playlist_selected.clear();
        } else {
            self.playlist_selected = (1..=total).collect();
        }
        self.playlist_download_pending = None;
        cx.notify();
    }

    pub(crate) fn clear_playlist_selection(&mut self, cx: &mut Context<Self>) {
        self.playlist_selected.clear();
        self.playlist_download_pending = None;
        cx.notify();
    }

    pub(crate) fn select_playlist_range(&mut self, cx: &mut Context<Self>) {
        let Some(info) = self.playlist_info.clone() else {
            return;
        };
        let total = info.total_tracks;
        if total == 0 {
            return;
        }
        let start = self
            .playlist_range_start_input
            .read(cx)
            .value()
            .trim()
            .parse::<usize>();
        let end = self
            .playlist_range_end_input
            .read(cx)
            .value()
            .trim()
            .parse::<usize>();
        let (Ok(start), Ok(end)) = (start, end) else {
            self.push_log(
                LogLevel::Warning,
                format!(
                    "Escribe un rango numérico válido entre 1 y {total} para seleccionar pistas."
                ),
            );
            cx.notify();
            return;
        };
        let raw_lo = start.min(end);
        let raw_hi = start.max(end);
        let lo = raw_lo.clamp(1, total);
        let hi = raw_hi.clamp(1, total);
        if raw_lo < 1 || raw_hi > total {
            self.push_log(
                LogLevel::Warning,
                format!("Rango ajustado a las pistas disponibles (1–{total})."),
            );
        }
        for position in lo..=hi {
            self.playlist_selected.insert(position);
        }
        self.playlist_range_start_input
            .update(cx, |input, cx| input.set_value(String::new(), cx));
        self.playlist_range_end_input
            .update(cx, |input, cx| input.set_value(String::new(), cx));
        self.playlist_download_pending = None;
        cx.notify();
    }

    pub(crate) fn set_playlist_page(&mut self, page: usize, cx: &mut Context<Self>) {
        self.playlist_page = page;
        cx.notify();
    }

    pub(crate) fn apply_playlist_page_size(&mut self, cx: &mut Context<Self>) {
        let raw = self.playlist_page_size_input.read(cx).value();
        let size = raw
            .trim()
            .parse::<u32>()
            .map(|value| value.clamp(10, 1000))
            .unwrap_or(self.playlist_page_size.clamp(10, 1000));
        self.playlist_page_size = size;
        self.playlist_page = 0;
        self.playlist_download_pending = None;
        self.playlist_settings.tracks_per_page = size;
        self.playlist_page_size_input
            .update(cx, |input, cx| input.set_value(size.to_string(), cx));
        if let Ok(mut db) = Database::open(&self.db_path) {
            let _ = save_playlist_settings(&mut db, &self.playlist_settings);
        }
        cx.notify();
    }

    fn prepare_playlist_download_pending(&mut self) -> bool {
        let Some(info) = self.playlist_info.clone() else {
            return false;
        };
        let entries: Vec<DownloadTrackInput> = info
            .entries
            .iter()
            .filter(|entry| self.playlist_selected.contains(&entry.position))
            .map(DownloadTrackInput::from_playlist_entry)
            .collect();
        if entries.is_empty() {
            self.push_log(
                LogLevel::Warning,
                "Selecciona al menos una pista para descargar.",
            );
            return false;
        }
        self.search_download_target = None;
        self.playlist_download_pending = Some(PlaylistDownloadPending {
            playlist_title: info.title,
            total_tracks: info.total_tracks,
            entries,
        });
        true
    }

    pub(crate) fn toggle_playlist_options(&mut self, cx: &mut Context<Self>) {
        if self.playlist_download_pending.is_some() {
            self.playlist_download_pending = None;
            cx.notify();
            return;
        }
        if self.prepare_playlist_download_pending() {
            cx.notify();
        }
    }

    pub(crate) fn start_playlist_download_now(&mut self, cx: &mut Context<Self>) {
        if self.playlist_download_pending.is_none() && !self.prepare_playlist_download_pending() {
            return;
        }
        self.start_download_from_options(cx);
    }

    pub(crate) fn render_playlist(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let header = self.view_header(
            "Playlist downloader",
            "Inspecciona una playlist de YouTube y descarga solo las pistas que elijas."
                .to_string(),
            cx,
        );
        let url_value = self.playlist_input.read(cx).value();
        let can_load = !self.playlist_loading && !url_value.trim().is_empty();
        let load_button = button(
            "playlist-load",
            if self.playlist_loading {
                "Cargando…"
            } else {
                "Cargar"
            },
            Some(icons::SEARCH),
            ButtonKind::Primary,
            !can_load,
            cx.listener(|this: &mut Self, _: &ClickEvent, _window, cx| {
                this.start_playlist_inspect(cx);
            }),
        );

        let mut url_card = div()
            .w_full()
            .flex()
            .flex_col()
            .gap(px(10.0))
            .p(px(16.0))
            .rounded(px(theme::CONTAINER_RADIUS))
            .bg(theme::surface())
            .border_1()
            .border_color(theme::border())
            .child(section_label("URL DE PLAYLIST"))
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
                            .child(self.playlist_input.clone()),
                    )
                    .child(load_button),
            );
        if !self.playlist_history.is_empty() {
            let mut history_row = div()
                .flex()
                .flex_row()
                .flex_wrap()
                .items_center()
                .gap(px(6.0));
            for (index, url) in self.playlist_history.clone().into_iter().enumerate() {
                let url_for_click = url.clone();
                let url_for_remove = url.clone();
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
                                .id(SharedString::from(format!("playlist-history-{index}")))
                                .cursor_pointer()
                                .text_size(theme::ts(10.5))
                                .text_color(theme::text_secondary())
                                .hover(|style| style.text_color(theme::text()))
                                .child(clip_url(&url))
                                .on_click(cx.listener(
                                    move |this: &mut Self, _: &ClickEvent, _window, cx| {
                                        this.load_playlist_url(url_for_click.clone(), cx);
                                    },
                                )),
                        )
                        .child(icon_button(
                            format!("playlist-history-remove-{index}"),
                            icons::CLOSE,
                            false,
                            false,
                            cx.listener(move |this: &mut Self, _: &ClickEvent, _window, cx| {
                                this.remove_playlist_history_entry(&url_for_remove, cx);
                            }),
                        )),
                );
            }
            history_row = history_row.child(button(
                "playlist-history-clear",
                "Limpiar",
                None,
                ButtonKind::Ghost,
                false,
                cx.listener(|this: &mut Self, _: &ClickEvent, _window, cx| {
                    this.clear_playlist_history(cx);
                }),
            ));
            url_card = url_card
                .child(section_label("PLAYLISTS RECIENTES"))
                .child(history_row);
        }

        let mut content = div()
            .id("playlist-content")
            .track_scroll(&self.playlist_scroll)
            .flex()
            .flex_col()
            .gap(px(12.0))
            .flex_1()
            .min_h(px(0.0))
            .w_full()
            .overflow_y_scroll()
            .px(px(24.0))
            .pb(px(24.0))
            .child(url_card);

        if let Some(error) = self.playlist_error.clone() {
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

        if self.playlist_loading {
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
                            .child("Cargando playlist…"),
                    ),
            );
        } else if let Some(info) = self.playlist_info.clone() {
            let selected = self.playlist_selected.clone();
            let selected_count = selected.len();
            let total_tracks = info.total_tracks;
            let duration = format_total_duration(info.total_duration_seconds);
            let uploader = info
                .uploader
                .clone()
                .filter(|value| !value.trim().is_empty())
                .unwrap_or_else(|| "YouTube".to_string());

            content = content.child(
                div()
                    .w_full()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(14.0))
                    .p(px(14.0))
                    .rounded(px(theme::CONTAINER_RADIUS))
                    .bg(theme::surface())
                    .border_1()
                    .border_color(theme::border())
                    .child(thumbnail(info.thumbnail_url.as_deref(), 88.0))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(3.0))
                            .flex_1()
                            .min_w(px(0.0))
                            .child(
                                div()
                                    .text_size(theme::ts(17.0))
                                    .line_height(theme::lh(22.0))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(theme::text())
                                    .truncate()
                                    .child(if info.title.trim().is_empty() {
                                        "Playlist sin título".to_string()
                                    } else {
                                        info.title.clone()
                                    }),
                            )
                            .child(
                                div()
                                    .text_size(theme::ts(11.5))
                                    .text_color(theme::text_secondary())
                                    .truncate()
                                    .child(uploader),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .gap(px(10.0))
                                    .text_size(theme::ts(10.5))
                                    .text_color(theme::text_disabled())
                                    .child(format!("{total_tracks} pista(s)"))
                                    .child(duration),
                            ),
                    ),
            );

            let batch_bar = div()
                .w_full()
                .flex()
                .flex_row()
                .flex_wrap()
                .items_center()
                .justify_between()
                .gap(px(10.0))
                .p(px(14.0))
                .rounded(px(theme::CONTAINER_RADIUS))
                .bg(theme::surface())
                .border_1()
                .border_color(theme::border())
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
                                .child(format!("{selected_count} pista(s) seleccionada(s)")),
                        )
                        .child(hint(
                            "Marca filas con clic o arrastrando; también puedes usar rangos.",
                        )),
                )
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(8.0))
                        .child(button(
                            "playlist-toggle-options",
                            if self.playlist_download_pending.is_some() {
                                "Ocultar opciones"
                            } else {
                                "Opciones"
                            },
                            Some(icons::SETTINGS),
                            ButtonKind::Secondary,
                            selected_count == 0,
                            cx.listener(|this: &mut Self, _: &ClickEvent, _window, cx| {
                                this.toggle_playlist_options(cx);
                            }),
                        ))
                        .child(button(
                            "playlist-download-selected",
                            "Descargar",
                            Some(icons::DOWNLOAD),
                            ButtonKind::Primary,
                            selected_count == 0,
                            cx.listener(|this: &mut Self, _: &ClickEvent, _window, cx| {
                                this.start_playlist_download_now(cx);
                            }),
                        )),
                );
            content = content.child(batch_bar);

            if self.playlist_download_pending.is_some() {
                content = content.child(self.render_download_options_panel(cx));
            }

            let all_selected = total_tracks > 0 && selected_count >= total_tracks;
            content = content.child(
                div()
                    .w_full()
                    .flex()
                    .flex_row()
                    .flex_wrap()
                    .items_center()
                    .gap(px(8.0))
                    .child(button(
                        "playlist-toggle-all",
                        if all_selected {
                            "Quitar todas"
                        } else {
                            "Seleccionar todo"
                        },
                        Some(icons::APPROVE),
                        ButtonKind::Secondary,
                        total_tracks == 0,
                        cx.listener(|this: &mut Self, _: &ClickEvent, _window, cx| {
                            this.toggle_playlist_all(cx);
                        }),
                    ))
                    .child(button(
                        "playlist-clear-selection",
                        "Limpiar selección",
                        Some(icons::CLOSE),
                        ButtonKind::Ghost,
                        selected_count == 0,
                        cx.listener(|this: &mut Self, _: &ClickEvent, _window, cx| {
                            this.clear_playlist_selection(cx);
                        }),
                    ))
                    .child(div().flex_1())
                    .child(section_label("SELECCIONAR RANGO"))
                    .child(
                        div()
                            .w(px(58.0))
                            .child(self.playlist_range_start_input.clone()),
                    )
                    .child(
                        div()
                            .w(px(58.0))
                            .child(self.playlist_range_end_input.clone()),
                    )
                    .child(button(
                        "playlist-select-range",
                        "Seleccionar",
                        None,
                        ButtonKind::Secondary,
                        total_tracks == 0,
                        cx.listener(|this: &mut Self, _: &ClickEvent, _window, cx| {
                            this.select_playlist_range(cx);
                        }),
                    )),
            );

            let page_size = self.playlist_page_size.clamp(10, 1000) as usize;
            let total_pages = if total_tracks == 0 {
                1
            } else {
                total_tracks.div_ceil(page_size)
            };
            let current_page = self.playlist_page.min(total_pages.saturating_sub(1));
            let start_index = current_page.saturating_mul(page_size);
            let end_index = (start_index + page_size).min(info.entries.len());
            let visible_entries: Vec<PlaylistEntry> = if start_index < info.entries.len() {
                info.entries[start_index..end_index].to_vec()
            } else {
                Vec::new()
            };

            if info.entries.is_empty() {
                content = content.child(
                    div()
                        .flex()
                        .flex_col()
                        .items_center()
                        .gap(px(6.0))
                        .p(px(24.0))
                        .rounded(px(theme::CONTAINER_RADIUS))
                        .bg(theme::surface())
                        .border_1()
                        .border_color(theme::border())
                        .child(svg_icon(icons::MUSIC, 24.0, theme::text_disabled()))
                        .child(
                            div()
                                .text_size(theme::ts(12.5))
                                .text_color(theme::text_secondary())
                                .child("La playlist no tiene pistas"),
                        ),
                );
            } else {
                let mut rows: Vec<AnyElement> = Vec::with_capacity(visible_entries.len());
                for entry in visible_entries {
                    rows.push(render_playlist_track_row(
                        &entry,
                        selected.contains(&entry.position),
                        cx,
                    ));
                }
                content = content.child(div().flex().flex_col().gap(px(4.0)).children(rows));

                let showing_from = start_index + 1;
                let showing_to = end_index;
                content = content.child(
                    div()
                        .w_full()
                        .flex()
                        .flex_row()
                        .flex_wrap()
                        .items_center()
                        .justify_between()
                        .gap(px(8.0))
                        .pt(px(4.0))
                        .child(
                            div()
                                .text_size(theme::ts(10.5))
                                .text_color(theme::text_disabled())
                                .child(format!(
                                    "Mostrando {showing_from}–{showing_to} de {}",
                                    info.entries.len()
                                )),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(8.0))
                                .child(section_label("POR PÁGINA"))
                                .child(
                                    div()
                                        .w(px(64.0))
                                        .child(self.playlist_page_size_input.clone()),
                                )
                                .child(button(
                                    "playlist-apply-page-size",
                                    "Aplicar",
                                    None,
                                    ButtonKind::Secondary,
                                    false,
                                    cx.listener(|this: &mut Self, _: &ClickEvent, _window, cx| {
                                        this.apply_playlist_page_size(cx);
                                    }),
                                ))
                                .child(button(
                                    "playlist-prev-page",
                                    "Anterior",
                                    None,
                                    ButtonKind::Ghost,
                                    current_page == 0,
                                    cx.listener(
                                        move |this: &mut Self, _: &ClickEvent, _window, cx| {
                                            let next = current_page.saturating_sub(1);
                                            this.set_playlist_page(next, cx);
                                        },
                                    ),
                                ))
                                .child(
                                    div()
                                        .text_size(theme::ts(10.5))
                                        .text_color(theme::text_secondary())
                                        .child(format!("{} / {}", current_page + 1, total_pages)),
                                )
                                .child(button(
                                    "playlist-next-page",
                                    "Siguiente",
                                    None,
                                    ButtonKind::Ghost,
                                    current_page + 1 >= total_pages,
                                    cx.listener(
                                        move |this: &mut Self, _: &ClickEvent, _window, cx| {
                                            let next = current_page + 1;
                                            this.set_playlist_page(next, cx);
                                        },
                                    ),
                                )),
                        ),
                );
            }
        } else if self.playlist_error.is_none() && !self.playlist_loading {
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
                    .child(svg_icon(icons::PLAYLISTS, 28.0, theme::text_disabled()))
                    .child(
                        div()
                            .text_size(theme::ts(13.5))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme::text())
                            .child("Inspecciona una playlist de YouTube"),
                    )
                    .child(hint(
                        "Pega una URL de playlist para ver sus pistas, seleccionar algunas y descargarlas.",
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
}

fn clip_url(url: &str) -> String {
    if url.chars().count() <= 46 {
        url.to_string()
    } else {
        let prefix: String = url.chars().take(43).collect();
        format!("{prefix}…")
    }
}

fn format_total_duration(seconds: i64) -> String {
    let seconds = seconds.max(0);
    if seconds >= 3600 {
        format!("{}h {}m", seconds / 3600, (seconds % 3600) / 60)
    } else if seconds >= 60 {
        format!("{}m {}s", seconds / 60, seconds % 60)
    } else {
        format!("{seconds}s")
    }
}

fn render_playlist_track_row(
    entry: &PlaylistEntry,
    selected: bool,
    cx: &mut Context<SoniqApp>,
) -> AnyElement {
    let position = entry.position;
    let title = if entry.title.trim().is_empty() {
        "(sin título)".to_string()
    } else {
        entry.title.clone()
    };
    let artist = entry
        .artist
        .clone()
        .unwrap_or_else(|| "Artista desconocido".to_string());
    let duration = entry
        .duration_seconds
        .map(|seconds| format_minutes_seconds(seconds * 1000))
        .unwrap_or_default();

    div()
        .id(SharedString::from(format!("playlist-track-{position}")))
        .w_full()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(10.0))
        .p(px(9.0))
        .rounded(px(theme::CONTROL_RADIUS))
        .border_1()
        .border_color(if selected {
            theme::accent().opacity(0.45)
        } else {
            theme::border()
        })
        .bg(if selected {
            theme::accent_soft()
        } else {
            theme::surface()
        })
        .cursor_pointer()
        .hover(|style| style.border_color(theme::accent().opacity(0.35)))
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(
                move |this: &mut SoniqApp, _: &gpui::MouseDownEvent, _window, cx| {
                    this.begin_playlist_drag(position, cx);
                },
            ),
        )
        .on_mouse_move(cx.listener(
            move |this: &mut SoniqApp, _: &gpui::MouseMoveEvent, _window, cx| {
                this.continue_playlist_drag(position, cx);
            },
        ))
        .on_mouse_up(
            MouseButton::Left,
            cx.listener(|this: &mut SoniqApp, _: &gpui::MouseUpEvent, _window, cx| {
                this.end_playlist_drag(cx);
            }),
        )
        .on_mouse_up_out(
            MouseButton::Left,
            cx.listener(|this: &mut SoniqApp, _: &gpui::MouseUpEvent, _window, cx| {
                this.end_playlist_drag(cx);
            }),
        )
        .child(
            div()
                .size(px(18.0))
                .flex_shrink_0()
                .rounded(px(4.0))
                .border_1()
                .border_color(if selected {
                    theme::accent()
                } else {
                    theme::color(0x3A3F46)
                })
                .bg(if selected {
                    theme::accent()
                } else {
                    theme::bg()
                })
                .flex()
                .items_center()
                .justify_center()
                .when(selected, |el| {
                    el.child(svg_icon(icons::CHECK, 11.0, theme::bg()))
                }),
        )
        .child(
            div()
                .w(px(34.0))
                .flex_shrink_0()
                .text_size(theme::ts(10.0))
                .text_color(theme::text_disabled())
                .whitespace_nowrap()
                .child(format!("{position}.")),
        )
        .child(thumbnail(entry.thumbnail_url.as_deref(), 38.0))
        .child(
            div()
                .flex()
                .flex_col()
                .gap(px(1.0))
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
                ),
        )
        .child(
            div()
                .text_size(theme::ts(10.5))
                .text_color(theme::text_secondary())
                .whitespace_nowrap()
                .child(duration),
        )
        .into_any_element()
}
