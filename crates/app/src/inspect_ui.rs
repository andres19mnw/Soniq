//! Vista GPUI de Inspect (Etapa Y7): visor de tags y portada embebida solo
//! lectura, sin red ni escrituras. Reutiliza la lógica de orden/paginación de
//! `metadata_queue` y la lectura local de `soniq-metadata`.

use std::path::{Path, PathBuf};

use gpui::{
    div, prelude::*, px, AnyElement, ClickEvent, Context, Div, FontWeight, InteractiveElement,
    IntoElement, MouseButton, ParentElement, SharedString, Styled,
};
use soniq_metadata::{read_local_metadata, scan_folder, AudioFileEntry, LocalMetadata};

use crate::metadata_queue::{self, FileSortBy, SortDir};
use crate::state::{self, BackgroundMessage, LogLevel};
use crate::{
    badge, button, divider, format_minutes_seconds, hint, icon_button, inspector_label,
    section_label, svg_icon, ButtonKind, SoniqApp, Tone,
};
use crate::{download_ui::thumbnail, icons, theme};

impl SoniqApp {
    // -----------------------------------------------------------------------
    // Acciones: carpeta y escaneo
    // -----------------------------------------------------------------------

    pub(crate) fn start_inspect_scan(&mut self, cx: &mut Context<Self>) {
        if self.inspect_scan_loading {
            return;
        }
        let folder = self.inspect_folder_input.read(cx).value().trim().to_string();
        if folder.is_empty() {
            self.push_log(LogLevel::Warning, "Indica una carpeta para inspeccionar.".to_string());
            cx.notify();
            return;
        }
        if !Path::new(&folder).is_dir() {
            self.inspect_scan_error = Some(format!("La carpeta '{}' no existe.", folder));
            cx.notify();
            return;
        }
        self.inspect_scan_error = None;
        self.inspect_scan_loading = true;
        self.inspect_files.clear();
        self.inspect_page = 0;
        self.inspect_selected_index = None;
        self.inspect_local = None;
        cx.notify();

        let tx = self.tx.clone();
        let db_path = self.db_path.clone();
        std::thread::spawn(move || {
            let _ = tx.send(BackgroundMessage::InspectScanned {
                path: path_for_message(folder.clone()),
                result: scan_folder(Path::new(&folder)).map_err(|error| error.to_string()),
            });
        });
    }

    pub(crate) fn open_inspect_folder_browser(&mut self, cx: &mut Context<Self>) {
        self.inspect_folder_browser_open = true;
        let typed = self.inspect_folder_input.read(cx).value().trim().to_string();
        if !typed.is_empty() && Path::new(&typed).is_dir() {
            self.browse_inspect_folder_to(&typed, cx);
        } else {
            self.browse_inspect_folder_to("", cx);
        }
    }

    pub(crate) fn browse_inspect_folder_to(&mut self, path: &str, cx: &mut Context<Self>) {
        match crate::downloads::browse_folders(path) {
            Ok(result) => {
                self.inspect_folder_browser_path = result.path;
                self.inspect_folder_browser_parent = result.parent;
                self.inspect_folder_browser_folders = result.folders;
                self.inspect_folder_browser_error = None;
            }
            Err(error) => {
                self.inspect_folder_browser_error = Some(error);
                self.inspect_folder_browser_folders.clear();
            }
        }
        cx.notify();
    }

    pub(crate) fn inspect_folder_browser_up(&mut self, cx: &mut Context<Self>) {
        if let Some(parent) = self.inspect_folder_browser_parent.clone() {
            self.browse_inspect_folder_to(&parent, cx);
        }
    }

    pub(crate) fn inspect_folder_browser_select(&mut self, cx: &mut Context<Self>) {
        let path = self.inspect_folder_browser_path.clone();
        if path.trim().is_empty() {
            return;
        }
        self.inspect_folder_input
            .update(cx, |input, cx| input.set_value(path.clone(), cx));
        self.close_inspect_folder_browser(cx);
    }

    pub(crate) fn close_inspect_folder_browser(&mut self, cx: &mut Context<Self>) {
        self.inspect_folder_browser_open = false;
        self.inspect_folder_browser_error = None;
        self.inspect_folder_browser_folders.clear();
        cx.notify();
    }

    // -----------------------------------------------------------------------
    // Acciones: lista, orden y paginación
    // -----------------------------------------------------------------------

    pub(crate) fn inspect_set_query(&mut self, query: String, cx: &mut Context<Self>) {
        self.inspect_query = query;
        self.inspect_page = 0;
        cx.notify();
    }

    pub(crate) fn inspect_set_sort(&mut self, sort_by: FileSortBy, cx: &mut Context<Self>) {
        if self.inspect_sort_by == sort_by {
            self.inspect_sort_dir = self.inspect_sort_dir.flipped();
        } else {
            self.inspect_sort_by = sort_by;
            self.inspect_sort_dir = SortDir::Asc;
        }
        self.inspect_page = 0;
        cx.notify();
    }

    pub(crate) fn inspect_select_file(&mut self, index: usize, cx: &mut Context<Self>) {
        if self.inspect_selected_index == Some(index) {
            return;
        }
        self.inspect_selected_index = Some(index);
        self.inspect_local = None;
        let path = self.inspect_files[index].path.clone();
        state::spawn_metadata_read_local(path, self.tx.clone());
        cx.notify();
    }

    pub(crate) fn inspect_set_page(&mut self, page: usize, cx: &mut Context<Self>) {
        self.inspect_page = page;
        cx.notify();
    }

    pub(crate) fn inspect_apply_page_size(&mut self, cx: &mut Context<Self>) {
        let raw = self.inspect_page_size_input.read(cx).value();
        let size = raw
            .trim()
            .parse::<u32>()
            .map(|value| value.clamp(25, 1000))
            .unwrap_or(self.inspect_page_size.clamp(25, 1000));
        self.inspect_page_size = size;
        self.inspect_page = 0;
        self.inspect_page_size_input
            .update(cx, |input, cx| input.set_value(size.to_string(), cx));
        cx.notify();
    }

    pub(crate) fn inspect_prev_page(&mut self, cx: &mut Context<Self>) {
        if self.inspect_page > 0 {
            self.inspect_page -= 1;
            cx.notify();
        }
    }

    pub(crate) fn inspect_next_page(&mut self, cx: &mut Context<Self>) {
        let ordered = metadata_queue::filtered_sorted_indices(
            &self.inspect_files,
            &self.inspect_query,
            self.inspect_sort_by,
            self.inspect_sort_dir,
            self.inspect_m3u_names().as_deref(),
        );
        let page_size = self.inspect_page_size as usize;
        let total_pages = if ordered.is_empty() { 1 } else { ordered.len().div_ceil(page_size) };
        if self.inspect_page + 1 < total_pages {
            self.inspect_page += 1;
            cx.notify();
        }
    }

    // -----------------------------------------------------------------------
    // Acciones: .m3u (solo lectura de orden)
    // -----------------------------------------------------------------------

    pub(crate) fn inspect_load_m3u(&mut self, cx: &mut Context<Self>) {
        let path = self.inspect_m3u_input.read(cx).value().trim().to_string();
        if path.is_empty() {
            self.inspect_scan_error = Some("Indica una ruta al archivo .m3u.".to_string());
            cx.notify();
            return;
        }
        let path_buf = PathBuf::from(&path);
        if !path_buf.is_file() {
            self.inspect_scan_error = Some(format!("El archivo '{}' no existe.", path));
            cx.notify();
            return;
        }
        match soniq_m3u::parse_file(&path_buf) {
            Ok(entries) => {
                self.inspect_m3u_entries = entries;
                self.inspect_scan_error = None;
                cx.notify();
            }
            Err(error) => {
                self.inspect_scan_error = Some(format!("error al leer el .m3u: {error}"));
                cx.notify();
            }
        }
    }

    pub(crate) fn inspect_clear_m3u(&mut self, cx: &mut Context<Self>) {
        self.inspect_m3u_input
            .update(cx, |input, cx| input.set_value(String::new(), cx));
        self.inspect_m3u_entries.clear();
        self.inspect_scan_error = None;
        cx.notify();
    }

    pub(crate) fn inspect_apply_m3u_order(&mut self, cx: &mut Context<Self>) {
        if self.inspect_files.is_empty() {
            self.push_log(LogLevel::Warning, "Escanea una carpeta primero.".to_string());
            cx.notify();
            return;
        }
        let m3u_path = self.inspect_m3u_input.read(cx).value().trim().to_string();
        if m3u_path.is_empty() {
            self.push_log(
                LogLevel::Warning,
                "Indica un archivo .m3u para aplicar el orden.".to_string(),
            );
            cx.notify();
            return;
        }
        let path_buf = PathBuf::from(&m3u_path);
        if !path_buf.is_file() {
            self.push_log(
                LogLevel::Error,
                format!("El archivo '{}' no existe.", m3u_path),
            );
            cx.notify();
            return;
        }
        let entries = match soniq_m3u::parse_file(&path_buf) {
            Ok(entries) => entries,
            Err(error) => {
                self.push_log(LogLevel::Error, format!("error al leer el .m3u: {error}"));
                cx.notify();
                return;
            }
        };
        self.inspect_m3u_entries = entries.clone();
        let names = metadata_queue::m3u_entry_names(&entries);
        let ordered_paths = metadata_queue::m3u_paths_in_order(&self.inspect_files, &names);
        let mut ordered_files: Vec<AudioFileEntry> = Vec::new();
        let mut used = vec![false; self.inspect_files.len()];
        for path in &ordered_paths {
            if let Some(pos) = self.inspect_files.iter().position(|f| &f.path == path) {
                if !used[pos] {
                    used[pos] = true;
                    ordered_files.push(self.inspect_files[pos].clone());
                }
            }
        }
        for (i, file) in self.inspect_files.iter().enumerate() {
            if !used[i] {
                ordered_files.push(file.clone());
            }
        }
        self.inspect_files = ordered_files;
        self.inspect_page = 0;
        self.inspect_selected_index = None;
        self.inspect_local = None;
        self.push_log(
            LogLevel::Success,
            format!(
                "Orden M3U aplicado: {} entrada(s) coincidente(s).",
                metadata_queue::m3u_matched_count(&self.inspect_files, &names)
            ),
        );
        cx.notify();
    }

    pub(crate) fn inspect_apply_order_selection(&mut self, cx: &mut Context<Self>) {
        let interval_ms = self.inspect_page_size.max(2000);
        let paths: Vec<PathBuf> = self.inspect_files.iter().map(|f| f.path.clone()).collect();
        state::spawn_metadata_apply_order(
            self.db_path.clone(),
            paths,
            interval_ms.into(),
            self.tx.clone(),
        );
        cx.notify();
    }

    // -----------------------------------------------------------------------
    // Render: Inspect
    // -----------------------------------------------------------------------

    pub(crate) fn render_inspect(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let header = self.view_header(
            "Inspect",
            "Etiquetas locales y portada embebida. Solo lectura: sin red, sin escrituras."
                .to_string(),
            cx,
        );

        let busy = self.inspect_scan_loading;
        let header_card = div()
            .w_full()
            .flex()
            .flex_col()
            .gap(px(10.0))
            .p(px(16.0))
            .rounded(px(theme::CONTAINER_RADIUS))
            .bg(theme::surface())
            .border_1()
            .border_color(theme::border())
            .child(section_label("CARPETA"))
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
                            .child(self.inspect_folder_input.clone()),
                    )
                    .child(button(
                        "inspect-browse-folder",
                        "Examinar",
                        Some(icons::FOLDER),
                        ButtonKind::Secondary,
                        busy,
                        cx.listener(|this: &mut Self, _: &ClickEvent, _window, cx| {
                            this.open_inspect_folder_browser(cx);
                        }),
                    ))
                    .child(button(
                        "inspect-scan",
                        if self.inspect_scan_loading {
                            "Escaneando…"
                        } else {
                            "Escanear carpeta"
                        },
                        Some(icons::SEARCH),
                        ButtonKind::Primary,
                        busy || self.inspect_folder_input.read(cx).value().trim().is_empty(),
                        cx.listener(|this: &mut Self, _: &ClickEvent, _window, cx| {
                            this.start_inspect_scan(cx);
                        }),
                    )),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .flex_wrap()
                    .items_center()
                    .gap(px(6.0))
                    .child(section_label(".M3U (opcional)"))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.0))
                            .child(self.inspect_m3u_input.clone()),
                    )
                    .child(button(
                        "inspect-load-m3u",
                        "Cargar",
                        None,
                        ButtonKind::Ghost,
                        busy,
                        cx.listener(|this: &mut Self, _: &ClickEvent, _window, cx| {
                            this.inspect_load_m3u(cx);
                        }),
                    ))
                    .child(button(
                        "inspect-apply-m3u",
                        "Aplicar orden M3U",
                        Some(icons::SYNC),
                        ButtonKind::Secondary,
                        busy || self.inspect_files.is_empty(),
                        cx.listener(|this: &mut Self, _: &ClickEvent, _window, cx| {
                            this.inspect_apply_m3u_order(cx);
                        }),
                    )),
            );

        let mut content = div()
            .id("inspect-content")
            .flex()
            .flex_col()
            .gap(px(12.0))
            .flex_1()
            .min_h(px(0.0))
            .w_full()
            .overflow_y_scroll()
            .px(px(24.0))
            .pb(px(24.0))
            .child(header_card);

        if let Some(error) = &self.inspect_scan_error {
            content = content.child(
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
                            .text_size(px(11.5))
                            .text_color(theme::error())
                            .whitespace_normal()
                            .child(error.clone()),
                    ),
            );
        }

        if self.inspect_scan_loading {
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
                            .text_size(px(12.0))
                            .text_color(theme::text_secondary())
                            .child("Escaneando carpeta…"),
                    ),
            );
        } else if self.inspect_files.is_empty() {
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
                    .child(svg_icon(icons::MUSIC, 28.0, theme::text_disabled()))
                    .child(
                        div()
                            .text_size(px(13.5))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme::text())
                            .child("Escanea una carpeta de audio"),
                    )
                    .child(hint(
                        "Soporta .mp3, .m4a, .flac, .ogg, .wav, .wma y .aac. Selecciona un archivo para ver sus tags y portada embebida.",
                    )),
            );
        } else {
            content = content.child(self.render_inspect_list(cx));
            content = content.child(self.render_inspect_detail(cx));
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

    /// Devuelve los nombres de archivo del .m3u cargado (si lo hay).
    fn inspect_m3u_names(&self) -> Option<Vec<String>> {
        if self.inspect_m3u_entries.is_empty() {
            return None;
        }
        Some(
            self.inspect_m3u_entries
                .iter()
                .filter_map(|entry| {
                    entry.path.file_name().map(|name| name.to_string_lossy().into_owned())
                })
                .collect(),
        )
    }

    fn render_inspect_list(&mut self, cx: &mut Context<Self>) -> Div {
        let total = self.inspect_files.len();
        let ordered = metadata_queue::filtered_sorted_indices(
            &self.inspect_files,
            &self.inspect_query,
            self.inspect_sort_by,
            self.inspect_sort_dir,
            self.inspect_m3u_names().as_deref(),
        );
        let page_size = self.inspect_page_size as usize;
        let total_pages = if total == 0 { 1 } else { ordered.len().div_ceil(page_size) };
        let current_page = self.inspect_page.min(total_pages.saturating_sub(1));
        let start = current_page.saturating_mul(page_size);
        let end = (start + page_size).min(ordered.len());
        let visible: Vec<usize> = ordered[start..end].to_vec();

        let sort_button = |label: &'static str, sort_by: FileSortBy, active: bool| {
            button(
                format!("inspect-sort-{sort_by:?}"),
                label,
                None,
                ButtonKind::Ghost,
                active,
                cx.listener(move |this: &mut Self, _: &ClickEvent, _window, cx| {
                    this.inspect_set_sort(sort_by, cx);
                }),
            )
        };

        let sort_row = div()
            .flex()
            .flex_row()
            .flex_wrap()
            .items_center()
            .gap(px(6.0))
            .child(section_label("ORDENAR POR"))
            .child(sort_button("Nombre", FileSortBy::Name, self.inspect_sort_by == FileSortBy::Name))
            .child(sort_button(
                "Fecha agregada",
                FileSortBy::Added,
                self.inspect_sort_by == FileSortBy::Added,
            ))
            .child(sort_button(
                "Fecha modificada",
                FileSortBy::Modified,
                self.inspect_sort_by == FileSortBy::Modified,
            ))
            .child(sort_button("Tamaño", FileSortBy::Size, self.inspect_sort_by == FileSortBy::Size))
            .child(sort_button("M3U", FileSortBy::M3u, self.inspect_sort_by == FileSortBy::M3u));

        let mut rows: Vec<AnyElement> = Vec::with_capacity(visible.len());
        for &index in &visible {
            let file = &self.inspect_files[index];
            let selected = self.inspect_selected_index == Some(index);
            rows.push(
                div()
                    .id(SharedString::from(format!("inspect-file-{index}")))
                    .w_full()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(10.0))
                    .p(px(9.0))
                    .rounded(px(theme::CONTROL_RADIUS))
                    .border_1()
                    .border_color(if selected {
                        theme::accent().opacity(0.55)
                    } else {
                        theme::border()
                    })
                    .bg(if selected {
                        theme::accent_soft()
                    } else {
                        theme::surface()
                    })
                    .cursor_pointer()
                    .on_click(
                        cx.listener(move |this: &mut Self, _: &ClickEvent, _window, cx| {
                            this.inspect_select_file(index, cx);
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
                            .w(px(30.0))
                            .flex_shrink_0()
                            .text_size(px(10.0))
                            .text_color(theme::text_disabled())
                            .whitespace_nowrap()
                            .child(format!("{}", index + 1)),
                    )
                    .child(thumbnail(None::<&str>, 32.0))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(1.0))
                            .flex_1()
                            .min_w(px(0.0))
                            .child(
                                div()
                                    .text_size(px(12.0))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(theme::text())
                                    .truncate()
                                    .child(file.name.clone()),
                            )
                            .child(
                                div()
                                    .text_size(px(10.0))
                                    .text_color(theme::text_secondary())
                                    .truncate()
                                    .child(format!("{} KB", file.size_bytes / 1024)),
                            ),
                    )
                    .into_any_element(),
            );
        }

        let mut list = div()
            .flex()
            .flex_col()
            .gap(px(4.0))
            .child(sort_row)
            .child(div().flex().flex_col().gap(px(4.0)).children(rows));

        if visible.is_empty() && !self.inspect_files.is_empty() {
            list = list.child(hint("No hay archivos que coincidan con la búsqueda."));
        }

        // Paginación.
        let showing_from = start + 1;
        let showing_to = end;
        let paginator = div()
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
                    .text_size(px(10.5))
                    .text_color(theme::text_disabled())
                    .child(format!("Mostrando {showing_from}–{showing_to} de {}", ordered.len())),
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
                            .child(self.inspect_page_size_input.clone()),
                    )
                    .child(button(
                        "inspect-apply-page-size",
                        "Aplicar",
                        None,
                        ButtonKind::Secondary,
                        false,
                        cx.listener(|this: &mut Self, _: &ClickEvent, _window, cx| {
                            this.inspect_apply_page_size(cx);
                        }),
                    ))
                    .child(button(
                        "inspect-prev-page",
                        "Anterior",
                        None,
                        ButtonKind::Ghost,
                        current_page == 0,
                        cx.listener(move |this: &mut Self, _: &ClickEvent, _window, cx| {
                            this.inspect_prev_page(cx);
                        }),
                    ))
                    .child(
                        div()
                            .text_size(px(10.5))
                            .text_color(theme::text_secondary())
                            .child(format!("{} / {}", current_page + 1, total_pages)),
                    )
                    .child(button(
                        "inspect-next-page",
                        "Siguiente",
                        None,
                        ButtonKind::Ghost,
                        current_page + 1 >= total_pages,
                        cx.listener(move |this: &mut Self, _: &ClickEvent, _window, cx| {
                            this.inspect_next_page(cx);
                        }),
                    )),
            );

        div()
            .w_full()
            .flex()
            .flex_col()
            .gap(px(10.0))
            .child(
                div()
                    .text_size(px(9.5))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme::text_disabled())
                    .child(format!("ARCHIVOS ({total})")),
            )
            .child(list)
            .child(paginator)
            .into()
    }

    fn render_inspect_detail(&mut self, cx: &mut Context<Self>) -> Div {
        let mut card = div()
            .w_full()
            .flex()
            .flex_col()
            .gap(px(10.0))
            .p(px(14.0))
            .rounded(px(theme::CONTAINER_RADIUS))
            .bg(theme::elevated())
            .border_1()
            .border_color(theme::border())
            .child(section_label("ETIQUETAS (SOLO LECTURA)"));

        let selected = self.inspect_selected_index;
        let file = selected.and_then(|i| self.inspect_files.get(i).cloned());

        let local = match &self.inspect_local {
            Some(local) => local,
            None => {
                card = card.child(
                    div()
                        .flex()
                        .flex_col()
                        .items_center()
                        .gap(px(8.0))
                        .p(px(24.0))
                        .rounded(px(theme::CONTAINER_RADIUS))
                        .bg(theme::bg())
                        .border_1()
                        .border_color(theme::border())
                        .child(svg_icon(icons::INSPECTOR, 24.0, theme::text_disabled()))
                        .child(
                            div()
                                .text_size(px(12.0))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(theme::text_secondary())
                                .child(if let Some(f) = &file {
                                    format!(
                                        "Selecciona '{}' para inspeccionar sus tags.",
                                        f.name
                                    )
                                } else {
                                    "Selecciona un archivo de la lista para inspeccionar sus tags."
                                        .to_string()
                                }),
                        ),
                );
                return card;
            }
        };

        // Portada embebida.
        let cover_block = if let Some(cover) = &local.cover {
            div()
                .flex()
                .flex_col()
                .items_center()
                .gap(px(6.0))
                .child(
                    div()
                        .size(px(88.0))
                        .bg(theme::accent_soft())
                        .rounded(px(4.0))
                        .overflow_hidden()
                        .flex()
                        .items_center()
                        .justify_center()
                        .border_1()
                        .border_color(theme::border())
                        .child(
                            div()
                                .text_size(px(8.0))
                                .text_color(theme::text_disabled())
                                .child("portada"),
                        ),
                )
                .child(
                    div()
                        .text_size(px(9.5))
                        .text_color(theme::text_disabled())
                        .whitespace_normal()
                        .child(format!(
                            "{} · {} · {}x{} · {} bytes",
                            cover.mime,
                            cover.format.as_deref().unwrap_or("?"),
                            cover.width,
                            cover.height,
                            cover.size_bytes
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
                        .text_size(px(9.5))
                        .text_color(theme::text_disabled())
                        .child("Sin portada embebida"),
                )
        };

        card = card.child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(10.0))
                .child(
                    div()
                        .size(px(96.0))
                        .rounded(px(6.0))
                        .border_1()
                        .border_color(theme::border())
                        .bg(theme::bg())
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(cover_block),
                )
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(2.0))
                        .child(
                            div()
                                .text_size(px(11.5))
                                .text_color(theme::text_secondary())
                                .child(if local.cover.is_some() {
                                    "Portada embebida"
                                } else {
                                    "Sin portada embebida"
                                }),
                        ),
                ),
        );

        card = card.child(
            div()
                .flex()
                .flex_row()
                .flex_wrap()
                .gap(px(10.0))
                .child(field_row("Título", &local.tags.title))
                .child(field_row("Artista", &local.tags.artist))
                .child(field_row("Álbum", &local.tags.album))
        );
        card = card.child(
            div()
                .flex()
                .flex_row()
                .flex_wrap()
                .gap(px(10.0))
                .child(field_row("Álbum artista", &local.tags.album_artist))
                .child(field_row("Género", &local.tags.genre))
                .child(field_row(
                    "Año",
                    &local.tags.year.map(|v| v.to_string()).unwrap_or_default(),
                ))
                .child(field_row(
                    "Track",
                    &local.tags.track_number.map(|v| v.to_string()).unwrap_or_default(),
                ))
                .child(field_row(
                    "Disc",
                    &local.tags.disc_number.map(|v| v.to_string()).unwrap_or_default(),
                ))
        );
        card = card.child(
            div()
                .flex()
                .flex_row()
                .flex_wrap()
                .gap(px(10.0))
                .child(field_row("ISRC", &local.tags.isrc))
                .child(field_row("Compositor", &local.tags.composer))
        );

        // Duración y letras.
        let duration = if local.duration_ms > 0 {
            format_minutes_seconds(local.duration_ms)
        } else {
            "–".to_string()
        };
        card = card.child(
            div()
                .flex()
                .flex_row()
                .flex_wrap()
                .gap(px(10.0))
                .child(field_row("Duración", &duration))
                .child(field_row(
                    "Letras",
                    &if local.tags.lyrics.is_empty() {
                        "Sin letras".to_string()
                    } else {
                        format!("{} caracteres", local.tags.lyrics.len())
                    },
                )),
        );

        // Letras (si las hay).
        if !local.tags.lyrics.is_empty() {
            card = card.child(divider());
            card = card.child(section_label("LETRAS"));
            card = card.child(
                div()
                    .text_size(px(10.5))
                    .text_color(theme::text_secondary())
                    .whitespace_normal()
                    .child(local.tags.lyrics.clone()),
            );
        }

        // Ruta y estado.
        card = card.child(divider());
        card = card.child(section_label("ARCHIVO"));
        card = card.child(
            div()
                .flex()
                .flex_col()
                .gap(px(4.0))
                .child(field_row("Ruta", &path_display(&local.path)))
                .child(field_row(
                    "Tamaño",
                    &format!(
                        "{} bytes",
                        local.path.metadata().map(|m| m.len()).unwrap_or(0)
                    ),
                )),
        );

        // Nota de solo lectura.
        card = card.child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(6.0))
                .p(px(10.0))
                .rounded(px(theme::CONTROL_RADIUS))
                .bg(theme::accent_soft())
                .border_1()
                .border_color(theme::border())
                .child(svg_icon(icons::INFO, 14.0, theme::text_secondary()))
                .child(
                    div()
                        .text_size(px(10.5))
                        .text_color(theme::text_secondary())
                        .whitespace_normal()
                        .child(
                            "Solo lectura: no se modifica el archivo ni su mtime, y no se contactan proveedores.",
                        ),
                ),
        );

        card
    }
}

/// Fila de campo de solo lectura.
fn field_row(label: &str, value: &str) -> Div {
    div()
        .flex()
        .flex_col()
        .gap(px(2.0))
        .child(
            div()
                .text_size(px(9.5))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(theme::text_disabled())
                .child(label.to_uppercase()),
        )
        .child(
            div()
                .text_size(px(11.0))
                .text_color(theme::text())
                .whitespace_normal()
                .truncate()
                .child(if value.is_empty() {
                    "–".to_string()
                } else {
                    value.to_string()
                }),
        )
}

/// Texto de pantalla para una ruta.
fn path_display(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

/// Convierte una ruta en un `String`Owned para el mensaje.
fn path_for_message(folder: String) -> String {
    folder
}
