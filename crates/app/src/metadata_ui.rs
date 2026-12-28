//! Vista GPUI de Metadata (Etapa Y6): escaneo de carpeta, cola de procesamiento,
//! candidatos de proveedores, formulario de edición y escritura de tags.
//! Toda la lógica pura vive en `metadata_queue`; aquí solo se orquestan las
//! tareas de fondo y se pinta el estado.

use std::path::{Path, PathBuf};

use gpui::{
    div, prelude::*, px, AnyElement, App, ClickEvent, Context, Div, FontWeight, InteractiveElement,
    IntoElement, MouseButton, ParentElement, SharedString, Styled, Window,
};
use soniq_core::{FileInfo, MatchCandidate, Provider};
use soniq_metadata::{FinalMetadata, scan_folder};
use soniq_m3u::M3uEntry;
use soniq_storage::{Database, MetadataSettings};

use crate::metadata_queue::{
    self, AutoLyricsStatus, AutoWriteDecision, FileSortBy, MetadataQueue, MetadataQueueEntry,
    MetadataFields, QueueEntryStatus, SortDir,
};
use crate::state::{
    self, BackgroundMessage, LogLevel, MetadataAnalysisOrigin, MetadataLyricsKind,
    MetadataWriteKind,
};
use crate::{
    badge, button, format_minutes_seconds, hint, icon_button, inspector_label, section_label,
    svg_icon, ButtonKind, SoniqApp, Tone,
};
use crate::{download_ui::thumbnail, icons, theme};
use crate::divider;

/// Fila de la lista de archivos: índice dentro de la entrada de la cola y si
/// está seleccionada como la entrada activa del formulario.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct FileRow {
    queue_index: usize,
}

impl SoniqApp {
    // -----------------------------------------------------------------------
    // Acciones: carpeta y escaneo
    // -----------------------------------------------------------------------

    pub(crate) fn start_metadata_scan(&mut self, cx: &mut Context<Self>) {
        if self.metadata_scan_loading {
            return;
        }
        let folder = self.metadata_folder_input.read(cx).value().trim().to_string();
        if folder.is_empty() {
            self.push_log(
                LogLevel::Warning,
                "Indica una carpeta para escanear.".to_string(),
            );
            cx.notify();
            return;
        }
        if !Path::new(&folder).is_dir() {
            self.metadata_scan_error =
                Some(format!("La carpeta '{}' no existe.", folder));
            cx.notify();
            return;
        }
        self.metadata_scan_error = None;
        self.metadata_scan_loading = true;
        self.metadata_scan_path = folder.clone();
        self.metadata_files.clear();
        self.metadata_queue.reset();
        self.metadata_page = 0;
        cx.notify();

        let tx = self.tx.clone();
        let db_path = self.db_path.clone();
        std::thread::spawn(move || {
            let _db = Database::open(&db_path); // valida que se abra
            let _ = tx.send(BackgroundMessage::MetadataScanned {
                path: path_for_message(folder.clone()),
                result: scan_folder(Path::new(&folder))
                    .map_err(|error| error.to_string()),
            });
        });
    }

    pub(crate) fn metadata_scan_done(&mut self, files: Vec<soniq_metadata::AudioFileEntry>, cx: &mut Context<Self>) {
        self.metadata_scan_loading = false;
        self.metadata_files = files.clone();
        self.metadata_page = 0;
        self.metadata_queue.start(files);
        cx.notify();
    }

    pub(crate) fn open_metadata_folder_browser(&mut self, cx: &mut Context<Self>) {
        self.metadata_folder_browser_open = true;
        let typed = self.metadata_folder_input.read(cx).value().trim().to_string();
        if !typed.is_empty() && Path::new(&typed).is_dir() {
            self.browse_metadata_folder_to(&typed, cx);
        } else {
            self.browse_metadata_folder_to("", cx);
        }
    }

    pub(crate) fn browse_metadata_folder_to(&mut self, path: &str, cx: &mut Context<Self>) {
        match crate::downloads::browse_folders(path) {
            Ok(result) => {
                self.metadata_folder_browser_path = result.path;
                self.metadata_folder_browser_parent = result.parent;
                self.metadata_folder_browser_folders = result.folders;
                self.metadata_folder_browser_error = None;
            }
            Err(error) => {
                self.metadata_folder_browser_error = Some(error);
                self.metadata_folder_browser_folders.clear();
            }
        }
        cx.notify();
    }

    pub(crate) fn metadata_folder_browser_up(&mut self, cx: &mut Context<Self>) {
        if let Some(parent) = self.metadata_folder_browser_parent.clone() {
            self.browse_metadata_folder_to(&parent, cx);
        }
    }

    pub(crate) fn metadata_folder_browser_select(&mut self, cx: &mut Context<Self>) {
        let path = self.metadata_folder_browser_path.clone();
        if path.trim().is_empty() {
            return;
        }
        self.metadata_folder_input
            .update(cx, |input, cx| input.set_value(path.clone(), cx));
        self.close_metadata_folder_browser(cx);
    }

    pub(crate) fn close_metadata_folder_browser(&mut self, cx: &mut Context<Self>) {
        self.metadata_folder_browser_open = false;
        self.metadata_folder_browser_error = None;
        self.metadata_folder_browser_folders.clear();
        cx.notify();
    }

    // -----------------------------------------------------------------------
    // Acciones: lista, orden y paginación
    // -----------------------------------------------------------------------

    pub(crate) fn metadata_set_query(&mut self, query: String, cx: &mut Context<Self>) {
        self.metadata_query = query;
        self.metadata_page = 0;
        cx.notify();
    }

    pub(crate) fn metadata_set_sort(&mut self, sort_by: FileSortBy, cx: &mut Context<Self>) {
        if self.metadata_sort_by == sort_by {
            self.metadata_sort_dir = self.metadata_sort_dir.flipped();
        } else {
            self.metadata_sort_by = sort_by;
            self.metadata_sort_dir = SortDir::Asc;
        }
        self.metadata_page = 0;
        cx.notify();
    }

    pub(crate) fn metadata_select_file(&mut self, queue_index: usize, cx: &mut Context<Self>) {
        // Pone la entrada seleccionada como actual de la cola y la analiza si
        // aún está pendiente.
        if let Some(entry) = self.metadata_queue.entry_by_path(
            &self.metadata_queue.entries[queue_index].file.path,
        ) {
            let _ = entry;
        }
        self.metadata_queue.current_index = queue_index;
        self.metadata_page = self.page_for_queue_index(queue_index);
        if let Some(entry) = self.metadata_queue.current_mut() {
            if entry.status == QueueEntryStatus::Pending {
                self.start_metadata_analyze_current(cx);
            }
        }
        cx.notify();
    }

    fn page_for_queue_index(&self, queue_index: usize) -> usize {
        let page_size = self.metadata_page_size as usize;
        if page_size == 0 {
            return 0;
        }
        // Contamos cuántas entradas filtradas/ordenadas preceden a queue_index.
        let ordered = metadata_queue::filtered_sorted_indices(
            &self.metadata_files,
            &self.metadata_query,
            self.metadata_sort_by,
            self.metadata_sort_dir,
            self.metadata_m3u_names().as_deref(),
        );
        let position = ordered.iter().position(|&i| i == queue_index).unwrap_or(0);
        position / page_size
    }

    pub(crate) fn metadata_toggle_all(&mut self, cx: &mut Context<Self>) {
        let ordered = metadata_queue::filtered_sorted_indices(
            &self.metadata_files,
            &self.metadata_query,
            self.metadata_sort_by,
            self.metadata_sort_dir,
            self.metadata_m3u_names().as_deref(),
        );
        let pending_count = ordered
            .iter()
            .filter(|&&i| self.metadata_queue.entries[i].status == QueueEntryStatus::Pending)
            .count();
        let all_pending = pending_count > 0
            && ordered
                .iter()
                .all(|&i| self.metadata_queue.entries[i].status.is_terminal()
                    || self.metadata_queue.entries[i].status == QueueEntryStatus::Pending);
        for &i in &ordered {
            if all_pending
                && self.metadata_queue.entries[i].status == QueueEntryStatus::Pending
            {
                // Analizar cada una en orden; la UI las procesará de a una.
            }
        }
        // Seleccionar la primera pendiente como actual.
        if let Some(&first) = ordered.iter().find(|&&i| {
            self.metadata_queue.entries[i].status == QueueEntryStatus::Pending
        }) {
            self.metadata_select_file(first, cx);
        }
        cx.notify();
    }

    pub(crate) fn metadata_clear_selection(&mut self, cx: &mut Context<Self>) {
        self.metadata_queue.current_index = 0;
        self.metadata_queue.advance_to_actionable();
        cx.notify();
    }

    pub(crate) fn metadata_set_page(&mut self, page: usize, cx: &mut Context<Self>) {
        self.metadata_page = page;
        cx.notify();
    }

    pub(crate) fn metadata_apply_page_size(&mut self, cx: &mut Context<Self>) {
        let raw = self.metadata_page_size_input.read(cx).value();
        let size = raw
            .trim()
            .parse::<u32>()
            .map(|value| value.clamp(25, 1000))
            .unwrap_or(self.metadata_page_size.clamp(25, 1000));
        self.metadata_page_size = size;
        self.metadata_page = 0;
        self.metadata_page_size_input
            .update(cx, |input, cx| input.set_value(size.to_string(), cx));
        cx.notify();
    }

    pub(crate) fn metadata_prev_page(&mut self, cx: &mut Context<Self>) {
        if self.metadata_page > 0 {
            self.metadata_page -= 1;
            cx.notify();
        }
    }

    pub(crate) fn metadata_next_page(&mut self, cx: &mut Context<Self>) {
        let ordered = metadata_queue::filtered_sorted_indices(
            &self.metadata_files,
            &self.metadata_query,
            self.metadata_sort_by,
            self.metadata_sort_dir,
            self.metadata_m3u_names().as_deref(),
        );
        let page_size = self.metadata_page_size as usize;
        let total_pages = if ordered.is_empty() {
            1
        } else {
            ordered.len().div_ceil(page_size)
        };
        if self.metadata_page + 1 < total_pages {
            self.metadata_page += 1;
            cx.notify();
        }
    }

    // -----------------------------------------------------------------------
    // Acciones: .m3u
    // -----------------------------------------------------------------------

    pub(crate) fn metadata_load_m3u(&mut self, cx: &mut Context<Self>) {
        let path = self.metadata_m3u_input.read(cx).value().trim().to_string();
        if path.is_empty() {
            self.metadata_scan_error = Some("Indica una ruta al archivo .m3u.".to_string());
            cx.notify();
            return;
        }
        let path_buf = PathBuf::from(&path);
        if !path_buf.is_file() {
            self.metadata_scan_error =
                Some(format!("El archivo '{}' no existe.", path));
            cx.notify();
            return;
        }
        self.metadata_scan_error = None;
        let path_for_msg = path.clone();
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            let entries = soniq_m3u::parse_file(&path_buf)
                .map_err(|error| error.to_string());
            let _ = tx.send(BackgroundMessage::MetadataScanned {
                path: path_for_msg,
                result: entries.map(|entries| {
                    // Convertimos M3uEntry en una lista sintética de nombres para
                    // el orden M3U; los archivos reales ya están en metadata_files.
                    let _ = entries;
                    Vec::new()
                }),
            });
        });
        // Nota: el parseo real de .m3u se aplica al orden en
        // metadata_apply_m3u_order una vez que los archivos están escaneados.
        cx.notify();
    }

    /// Devuelve los nombres de archivo del .m3u cargado (si lo hay), para usar
    /// como orden de referencia.
    fn metadata_m3u_names(&self) -> Option<Vec<String>> {
        if self.metadata_m3u_entries.is_empty() {
            return None;
        }
        Some(
            self.metadata_m3u_entries
                .iter()
                .filter_map(|entry| {
                    entry.path.file_name().map(|name| name.to_string_lossy().into_owned())
                })
                .collect(),
        )
    }

    pub(crate) fn metadata_clear_m3u(&mut self, cx: &mut Context<Self>) {
        self.metadata_m3u_input
            .update(cx, |input, cx| input.set_value(String::new(), cx));
        self.metadata_m3u_entries.clear();
        self.metadata_scan_error = None;
        cx.notify();
    }

    pub(crate) fn metadata_apply_m3u_order(&mut self, cx: &mut Context<Self>) {
        if self.metadata_files.is_empty() {
            self.push_log(LogLevel::Warning, "Escanea una carpeta primero.".to_string());
            cx.notify();
            return;
        }
        let m3u_path = self.metadata_m3u_input.read(cx).value().trim().to_string();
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
        self.metadata_m3u_entries = entries.clone();
        let scanned_paths: Vec<PathBuf> = self
            .metadata_files
            .iter()
            .map(|file| file.path.clone())
            .collect();
        let names = metadata_queue::m3u_entry_names(&entries);
        let ordered_paths =
            metadata_queue::m3u_paths_in_order(&self.metadata_files, &names);
        let mut ordered_files: Vec<soniq_metadata::AudioFileEntry> = Vec::new();
        let mut used = vec![false; self.metadata_files.len()];
        for path in &ordered_paths {
            if let Some(pos) = self.metadata_files.iter().position(|f| &f.path == path) {
                if !used[pos] {
                    used[pos] = true;
                    ordered_files.push(self.metadata_files[pos].clone());
                }
            }
        }
        for (i, file) in self.metadata_files.iter().enumerate() {
            if !used[i] {
                ordered_files.push(file.clone());
            }
        }
        self.metadata_queue.start(ordered_files);
        self.metadata_page = 0;
        self.push_log(
            LogLevel::Success,
            format!(
                "Orden M3U aplicado: {} entrada(s) coincidente(s).",
                metadata_queue::m3u_matched_count(&self.metadata_files, &names)
            ),
        );
        cx.notify();
    }

    pub(crate) fn metadata_apply_order_selection(&mut self, cx: &mut Context<Self>) {
        let interval_ms = self.metadata_settings.prefetch_delay_ms.max(2000);
        let paths: Vec<PathBuf> = self.metadata_queue.entries.iter().map(|e| e.file.path.clone()).collect();
        let tx = self.tx.clone();
        let db_path = self.db_path.clone();
        state::spawn_metadata_apply_order(db_path, paths, interval_ms.into(), tx);
        cx.notify();
    }

    // -----------------------------------------------------------------------
    // Acciones: cola de procesamiento
    // -----------------------------------------------------------------------

    pub(crate) fn start_metadata_analyze_current(&mut self, cx: &mut Context<Self>) {
        let Some(entry) = self.metadata_queue.current().cloned() else {
            return;
        };
        if entry.status != QueueEntryStatus::Pending && entry.status != QueueEntryStatus::Ready {
            return;
        }
        self.metadata_queue.current_mut().map(|e| e.status = QueueEntryStatus::Analyzing);
        let path = entry.file.path.clone();
        let overrides = None; // sin overrides en el análisis inicial
        state::spawn_metadata_analyze(
            self.db_path.clone(),
            path,
            overrides,
            MetadataAnalysisOrigin::Initial,
            self.tx.clone(),
        );
        cx.notify();
    }

    pub(crate) fn start_metadata_analyze_with_overrides(
        &mut self,
        overrides: soniq_metadata::AnalyzeOverrides,
        cx: &mut Context<Self>,
    ) {
        let Some(entry) = self.metadata_queue.current().cloned() else {
            return;
        };
        let path = entry.file.path.clone();
        self.metadata_queue.current_mut().map(|e| {
            e.status = QueueEntryStatus::Analyzing;
        });
        state::spawn_metadata_analyze(
            self.db_path.clone(),
            path,
            Some(overrides),
            MetadataAnalysisOrigin::Rescan,
            self.tx.clone(),
        );
        cx.notify();
    }

    pub(crate) fn start_metadata_lyrics_current(&mut self, cx: &mut Context<Self>) {
        let Some(entry) = self.metadata_queue.current().cloned() else {
            return;
        };
        let best = metadata_queue::best_confidence_index(&entry.matches);
        let Some(best) = best else {
            self.push_log(
                LogLevel::Warning,
                "No hay candidatos para consultar letras.".to_string(),
            );
            cx.notify();
            return;
        };
        let candidate = &entry.matches[best];
        let path = entry.file.path.clone();
        state::spawn_metadata_lyrics(
            self.db_path.clone(),
            path,
            candidate.title.clone(),
            candidate.artist.clone(),
            candidate.duration_ms,
            candidate.isrc.clone(),
            MetadataLyricsKind::AutoInitial,
            self.tx.clone(),
        );
        cx.notify();
    }

    pub(crate) fn start_metadata_prepare_edit(
        &mut self,
        candidate_index: usize,
        cx: &mut Context<Self>,
    ) {
        let Some(entry) = self.metadata_queue.current().cloned() else {
            return;
        };
        let path = entry.file.path.clone();
        let matches = entry.matches.clone();
        state::spawn_metadata_prepare_edit(
            self.db_path.clone(),
            path,
            matches,
            candidate_index,
            true,
            self.tx.clone(),
        );
        cx.notify();
    }

    pub(crate) fn start_metadata_write_current(&mut self, cx: &mut Context<Self>) {
        let Some(entry) = self.metadata_queue.current().cloned() else {
            return;
        };
        let Some(fields) = &entry.fields else {
            self.push_log(
                LogLevel::Warning,
                "No hay campos de metadatos para escribir.".to_string(),
            );
            cx.notify();
            return;
        };
        let metadata = match fields.to_final_metadata(entry.lyrics_cleared) {
            Ok(m) => m,
            Err(error) => {
                self.push_log(LogLevel::Error, error);
                cx.notify();
                return;
            }
        };
        let path = entry.file.path.clone();
        state::spawn_metadata_write(
            self.db_path.clone(),
            path,
            metadata,
            MetadataWriteKind::Direct,
            self.tx.clone(),
        );
        cx.notify();
    }

    pub(crate) fn metadata_skip_current(&mut self, cx: &mut Context<Self>) {
        self.metadata_queue.finish_current(QueueEntryStatus::Skipped);
        cx.notify();
    }

    pub(crate) fn metadata_next_current(&mut self, cx: &mut Context<Self>) {
        self.metadata_queue.finish_current(QueueEntryStatus::Completed);
        cx.notify();
    }

    pub(crate) fn metadata_defer_current(&mut self, cx: &mut Context<Self>) {
        self.metadata_queue.defer_current();
        cx.notify();
    }

    pub(crate) fn metadata_go_back(&mut self, cx: &mut Context<Self>) {
        self.metadata_queue.go_back();
        cx.notify();
    }

    pub(crate) fn metadata_toggle_auto_write(&mut self, cx: &mut Context<Self>) {
        self.metadata_settings.auto_write_enabled = !self.metadata_settings.auto_write_enabled;
        cx.notify();
    }

    pub(crate) fn metadata_pause_auto_write(&mut self, cx: &mut Context<Self>) {
        self.metadata_queue.auto_write_paused = !self.metadata_queue.auto_write_paused;
        cx.notify();
    }

    // -----------------------------------------------------------------------
    // Render: Metadata
    // -----------------------------------------------------------------------

    pub(crate) fn render_metadata(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let header = self.view_header(
            "Metadata",
            "Escanea una carpeta, elige candidatos de proveedores y escribe tags sin renombrar archivos."
                .to_string(),
            cx,
        );

        let busy = self.metadata_scan_loading || self.metadata_queue.is_active();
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
                            .child(self.metadata_folder_input.clone()),
                    )
                    .child(button(
                        "metadata-browse-folder",
                        "Examinar",
                        Some(icons::FOLDER),
                        ButtonKind::Secondary,
                        busy,
                        cx.listener(|this: &mut Self, _: &ClickEvent, _window, cx| {
                            this.open_metadata_folder_browser(cx);
                        }),
                    ))
                    .child(button(
                        "metadata-scan",
                        if self.metadata_scan_loading {
                            "Escaneando…"
                        } else {
                            "Escanear carpeta"
                        },
                        Some(icons::SEARCH),
                        ButtonKind::Primary,
                        busy || self.metadata_folder_input.read(cx).value().trim().is_empty(),
                        cx.listener(|this: &mut Self, _: &ClickEvent, _window, cx| {
                            this.start_metadata_scan(cx);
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
                            .child(self.metadata_m3u_input.clone()),
                    )
                    .child(button(
                        "metadata-load-m3u",
                        "Cargar",
                        None,
                        ButtonKind::Ghost,
                        busy,
                        cx.listener(|this: &mut Self, _: &ClickEvent, _window, cx| {
                            this.metadata_load_m3u(cx);
                        }),
                    ))
                    .child(button(
                        "metadata-apply-m3u",
                        "Aplicar orden M3U",
                        Some(icons::SYNC),
                        ButtonKind::Secondary,
                        busy || self.metadata_files.is_empty(),
                        cx.listener(|this: &mut Self, _: &ClickEvent, _window, cx| {
                            this.metadata_apply_m3u_order(cx);
                        }),
                    )),
            );

        let mut content = div()
            .id("metadata-content")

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

        if let Some(error) = &self.metadata_scan_error {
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

        if self.metadata_scan_loading {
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
        } else if self.metadata_files.is_empty() {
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
                        "Soporta .mp3, .m4a, .flac, .ogg, .wav, .wma y .aac. Luego elige candidatos y escribe tags.",
                    )),
            );
        } else {
            content = content.child(self.render_metadata_list(cx));
            content = content.child(self.render_metadata_queue(cx));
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

    fn render_metadata_list(&mut self, cx: &mut Context<Self>) -> Div {
        let total = self.metadata_files.len();
        let ordered = metadata_queue::filtered_sorted_indices(
            &self.metadata_files,
            &self.metadata_query,
            self.metadata_sort_by,
            self.metadata_sort_dir,
            self.metadata_m3u_names().as_deref(),
        );
        let page_size = self.metadata_page_size as usize;
        let total_pages = if total == 0 { 1 } else { ordered.len().div_ceil(page_size) };
        let current_page = self.metadata_page.min(total_pages.saturating_sub(1));
        let start = current_page.saturating_mul(page_size);
        let end = (start + page_size).min(ordered.len());
        let visible: Vec<usize> = ordered[start..end].to_vec();

        let sort_button = |label: &'static str, sort_by: FileSortBy, active: bool| {
            button(
                format!("metadata-sort-{sort_by:?}"),
                label,
                None,
                ButtonKind::Ghost,
                active,
                cx.listener(move |this: &mut Self, _: &ClickEvent, _window, cx| {
                    this.metadata_set_sort(sort_by, cx);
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
            .child(sort_button("Nombre", FileSortBy::Name, self.metadata_sort_by == FileSortBy::Name))
            .child(sort_button("Fecha agregada", FileSortBy::Added, self.metadata_sort_by == FileSortBy::Added))
            .child(sort_button("Fecha modificada", FileSortBy::Modified, self.metadata_sort_by == FileSortBy::Modified))
            .child(sort_button("Tamaño", FileSortBy::Size, self.metadata_sort_by == FileSortBy::Size))
            .child(sort_button("M3U", FileSortBy::M3u, self.metadata_sort_by == FileSortBy::M3u));

        let mut rows: Vec<AnyElement> = Vec::with_capacity(visible.len());
        for &queue_index in &visible {
            let entry = &self.metadata_queue.entries[queue_index];
            let selected = self.metadata_queue.current_index == queue_index;
            let status_color = match entry.status {
                QueueEntryStatus::Completed => Tone::Success,
                QueueEntryStatus::Skipped => Tone::Neutral,
                QueueEntryStatus::Error => Tone::Error,
                QueueEntryStatus::Deferred => Tone::Warning,
                QueueEntryStatus::Analyzing => Tone::Neutral,
                _ => Tone::Warning,
            };
            let best = metadata_queue::best_candidate_index(&entry.matches, entry.selected_index);
            let best_label = best.map(|i| {
                let c = &entry.matches[i];
                format!("{:.0}%", c.confidence_or_zero() * 100.0)
            });
            let row_for_click = queue_index;
            rows.push(
                div()
                    .id(SharedString::from(format!("metadata-file-{queue_index}")))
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
                            this.metadata_select_file(row_for_click, cx);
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
                            .child(format!("{}", queue_index + 1)),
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
                                    .child(entry.file.name.clone()),
                            )
                            .child(
                                div()
                                    .text_size(px(10.0))
                                    .text_color(theme::text_secondary())
                                    .truncate()
                                    .child(entry.status.label()),
                            ),
                    )
                    .child(
                        div()
                            .text_size(px(10.5))
                            .text_color(theme::text_secondary())
                            .whitespace_nowrap()
                            .child(best_label.unwrap_or_else(|| "–".to_string())),
                    )
                    .child(
                        badge(entry.status.label(), status_color),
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

        if visible.is_empty() && !self.metadata_files.is_empty() {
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
                            .child(self.metadata_page_size_input.clone()),
                    )
                    .child(button(
                        "metadata-apply-page-size",
                        "Aplicar",
                        None,
                        ButtonKind::Secondary,
                        false,
                        cx.listener(|this: &mut Self, _: &ClickEvent, _window, cx| {
                            this.metadata_apply_page_size(cx);
                        }),
                    ))
                    .child(button(
                        "metadata-prev-page",
                        "Anterior",
                        None,
                        ButtonKind::Ghost,
                        current_page == 0,
                        cx.listener(move |this: &mut Self, _: &ClickEvent, _window, cx| {
                            this.metadata_prev_page(cx);
                        }),
                    ))
                    .child(
                        div()
                            .text_size(px(10.5))
                            .text_color(theme::text_secondary())
                            .child(format!("{} / {}", current_page + 1, total_pages)),
                    )
                    .child(button(
                        "metadata-next-page",
                        "Siguiente",
                        None,
                        ButtonKind::Ghost,
                        current_page + 1 >= total_pages,
                        cx.listener(move |this: &mut Self, _: &ClickEvent, _window, cx| {
                            this.metadata_next_page(cx);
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

    fn render_metadata_queue(&mut self, cx: &mut Context<Self>) -> Div {
        let current = self.metadata_queue.current().cloned();
        let done = self.metadata_queue.is_done();
        let completed = self.metadata_queue.completed_count();
        let total = self.metadata_queue.len();

        let auto_write_enabled = self.metadata_settings.auto_write_enabled;
        let auto_write_paused = self.metadata_queue.auto_write_paused;
        let decision = current
            .as_ref()
            .map(|_| self.metadata_queue.auto_write_decision(&self.metadata_settings))
            .unwrap_or(AutoWriteDecision::Wait);

        let mut queue_card = div()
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
                    .text_size(px(9.5))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme::text_disabled())
                    .child(format!("COLA DE PROCESAMIENTO ({completed}/{total})")),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .flex_wrap()
                    .items_center()
                    .gap(px(8.0))
                    .child(button(
                        "metadata-auto-write",
                        if auto_write_enabled {
                            "Auto-write activado"
                        } else {
                            "Auto-write desactivado"
                        },
                        None,
                        ButtonKind::Secondary,
                        false,
                        cx.listener(|this: &mut Self, _: &ClickEvent, _window, cx| {
                            this.metadata_toggle_auto_write(cx);
                        }),
                    ))
                    .child(button(
                        "metadata-pause-auto-write",
                        if auto_write_paused {
                            "Reanudar auto-write"
                        } else {
                            "Pausar auto-write"
                        },
                        None,
                        ButtonKind::Secondary,
                        false,
                        cx.listener(|this: &mut Self, _: &ClickEvent, _window, cx| {
                            this.metadata_pause_auto_write(cx);
                        }),
                    ))
                    .child(button(
                        "metadata-apply-order",
                        "Aplicar orden mtime",
                        Some(icons::SYNC),
                        ButtonKind::Secondary,
                        total == 0,
                        cx.listener(|this: &mut Self, _: &ClickEvent, _window, cx| {
                            this.metadata_apply_order_selection(cx);
                        }),
                    )),
            );

        if done {
            queue_card = queue_card.child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(6.0))
                    .p(px(10.0))
                    .rounded(px(theme::CONTROL_RADIUS))
                    .bg(theme::positive().opacity(0.10))
                    .border_1()
                    .border_color(theme::positive().opacity(0.30))
                    .child(svg_icon(icons::CHECK, 14.0, theme::positive()))
                    .child(
                        div()
                            .text_size(px(11.5))
                            .text_color(theme::positive())
                            .child("Todo procesado"),
                    ),
            );
            return queue_card;
        }

        let Some(entry) = current.as_ref() else {
            return queue_card.child(hint("No hay entradas en la cola."));
        };

        // Mejor candidato y decisión de auto-write.
        let best = metadata_queue::best_candidate_index(&entry.matches, entry.selected_index);
        let auto_write_candidate = best.and_then(|i| {
            if metadata_queue::pick_auto_write_index(&entry.matches, self.metadata_settings.auto_write_threshold as f64).map(|j| j == i).unwrap_or(false) {
                Some(i)
            } else {
                None
            }
        });

        let decision_row = match decision {
            AutoWriteDecision::Write { candidate_index } => {
                let c = &entry.matches[candidate_index];
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(6.0))
                    .p(px(8.0))
                    .rounded(px(theme::CONTROL_RADIUS))
                    .bg(theme::positive().opacity(0.10))
                    .border_1()
                    .border_color(theme::positive().opacity(0.30))
                    .child(svg_icon(icons::SYNC, 13.0, theme::positive()))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.0))
                            .text_size(px(11.0))
                            .text_color(theme::positive())
                            .child(format!(
                                "Auto-write: '{} - {}' ({:.0}%, {})",
                                c.artist, c.title, c.confidence_or_zero() * 100.0,
                                c.source
                            )),
                    )
                    .child(button(
                        "metadata-write-now",
                        "Escribir ahora",
                        Some(icons::APPROVE),
                        ButtonKind::Primary,
                        false,
                        cx.listener(move |this: &mut Self, _: &ClickEvent, _window, cx| {
                            this.start_metadata_prepare_edit(candidate_index, cx);
                            this.start_metadata_write_current(cx);
                        }),
                    ))
            }
            AutoWriteDecision::Defer => div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(6.0))
                .p(px(8.0))
                .rounded(px(theme::CONTROL_RADIUS))
                .bg(theme::warning().opacity(0.10))
                .border_1()
                .border_color(theme::warning().opacity(0.30))
                .child(svg_icon(icons::ALERT, 13.0, theme::warning()))
                .child(
                    div()
                        .text_size(px(11.0))
                        .text_color(theme::warning())
                        .child("Sin candidato elegible: diferido para revisión manual."),
                ),
            AutoWriteDecision::Wait => div().into(),
        };

        let mut body = div()
            .flex()
            .flex_col()
            .gap(px(10.0))
            .child(decision_row)
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(8.0))
                    .child(inspector_label("Entrada actual"))
                    .child(
                        div()
                            .text_size(px(12.0))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme::text())
                            .truncate()
                            .child(entry.file.name.clone()),
                    )
                    .child(div().flex_1())
                    .child(
                        div()
                            .text_size(px(10.5))
                            .text_color(theme::text_secondary())
                            .child(entry.status.label()),
                    ),
            )
            .child(self.render_metadata_form(entry, cx));

        queue_card = queue_card.child(body);
        queue_card
    }

    fn render_metadata_form(&mut self, entry: &MetadataQueueEntry, cx: &mut Context<Self>) -> Div {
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
            .child(section_label("METADATOS DE LA ENTRADA ACTUAL"));

        let fields = entry.fields.as_ref();
        let file_lyrics = entry.file_lyrics.as_deref().unwrap_or("");
        let prepared_lyrics = entry.prepared_lyrics.as_deref().unwrap_or("");

        // Portada.
        let cover_url = fields.map(|f| f.cover_url.clone()).unwrap_or_default();
        let cover_card = div()
            .w_full()
            .flex()
            .flex_col()
            .gap(px(6.0))
            .child(inspector_label("Portada"))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(8.0))
                    .child(thumbnail(if cover_url.is_empty() { None } else { Some(cover_url.as_str()) }, 72.0))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(2.0))
                            .flex_1()
                            .min_w(px(0.0))
                            .child(
                                div()
                                    .text_size(px(11.5))
                                    .text_color(theme::text_secondary())
                                    .child(if cover_url.is_empty() {
                                        "Sin portada".to_string()
                                    } else {
                                        cover_url.clone()
                                    })
                                    .truncate(),
                            ),
                    ),
            );
        card = card.child(cover_card);

        // Campos editables.
        let field = |label: &'static str, value: String| {
            div()
                .flex()
                .flex_col()
                .gap(px(4.0))
                .child(
                    div()
                        .text_size(px(9.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme::text_disabled())
                        .child(label.to_uppercase()),
                )
                .child(
                    div()
                        .text_size(px(11.5))
                        .text_color(theme::text())
                        .whitespace_normal()
                        .child(value),
                )
        };

        card = card.child(
            div()
                .flex()
                .flex_row()
                .flex_wrap()
                .gap(px(10.0))
                .child(field("Título", fields.map(|f| f.title.clone()).unwrap_or_default()))
                .child(field("Artista", fields.map(|f| f.artist.clone()).unwrap_or_default()))
                .child(field("Álbum", fields.map(|f| f.album.clone()).unwrap_or_default()))
        );
        card = card.child(
            div()
                .flex()
                .flex_row()
                .flex_wrap()
                .gap(px(10.0))
                .child(field("Álbum artista", fields.map(|f| f.album_artist.clone()).unwrap_or_default()))
                .child(field("Género", fields.map(|f| f.genre.clone()).unwrap_or_default()))
                .child(field("Año", fields.map(|f| f.year.clone()).unwrap_or_default()))
                .child(field("Track", fields.map(|f| f.track.clone()).unwrap_or_default()))
                .child(field("Disc", fields.map(|f| f.disc.clone()).unwrap_or_default()))
        );

        // Letras.
        let lyrics_value = fields.and_then(|f| (!f.lyrics.is_empty()).then_some(f.lyrics.clone())).unwrap_or_else(|| prepared_lyrics.to_string());
        card = card.child(
            div()
                .flex()
                .flex_col()
                .gap(px(4.0))
                .child(
                    div()
                        .text_size(px(9.5))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme::text_disabled())
                        .child("LETRAS (LRC)")
                )
                .child(
                    div()
                        .text_size(px(11.0))
                        .text_color(if lyrics_value.is_empty() { theme::text_disabled() } else { theme::text() })
                        .whitespace_normal()
                        .child(if lyrics_value.is_empty() {
                            "Sin letras sincronizadas".to_string()
                        } else {
                            lyrics_value.clone()
                        })
                )
        );

        // Candidatos.
        card = card.child(divider());
        card = card.child(section_label("CANDIDATOS DE PROVEEDORES"));
        if entry.matches.is_empty() {
            card = card.child(hint("No se encontraron candidatos. Analiza la entrada o re-escanear con campos editados."));
        } else {
            let mut rows: Vec<AnyElement> = Vec::with_capacity(entry.matches.len());
            for (index, candidate) in entry.matches.iter().enumerate() {
                let is_selected = entry.selected_index.map(|i| i as usize == index).unwrap_or(false);
                let is_best = index == metadata_queue::best_candidate_index(&entry.matches, entry.selected_index).unwrap_or(usize::MAX);
                let score_pct = candidate.confidence_or_zero() * 100.0;
                let provider = provider_label(candidate.source.as_str());
                let row_for_click = index;
                let mut meta = div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(6.0))
                    .child(badge(provider, Tone::Neutral))
                    .child(
                        div()
                            .text_size(px(11.0))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(if is_best { theme::positive() } else { theme::text_secondary() })
                            .child(format!("{score_pct:.0}%")),
                    );
                if is_best {
                    meta = meta.child(badge("Mejor", Tone::Success));
                }
                if candidate.has_cover() {
                    meta = meta.child(badge("Portada", Tone::Neutral));
                }
                let details = format!(
                    "{} · {} · {}",
                    candidate.artist, candidate.title,
                    if candidate.album.is_empty() {
                        String::new()
                    } else {
                        format!(" · {}", candidate.album)
                    }
                );
                rows.push(
                    div()
                        .id(SharedString::from(format!("metadata-candidate-{index}")))
                        .flex()
                        .flex_col()
                        .gap(px(5.0))
                        .p(px(10.0))
                        .rounded(px(theme::CONTROL_RADIUS))
                        .bg(if is_selected { theme::accent_soft() } else { theme::bg() })
                        .border_1()
                        .border_color(if is_selected { theme::accent().opacity(0.55) } else { theme::border() })
                        .cursor_pointer()
                        .on_click(
                            cx.listener(move |this: &mut Self, _: &ClickEvent, _window, cx| {
                                this.start_metadata_prepare_edit(row_for_click, cx);
                            }),
                        )
                        .child(meta)
                        .child(
                            div()
                                .text_size(px(11.5))
                                .text_color(theme::text())
                                .whitespace_normal()
                                .child(details),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .gap(px(6.0))
                                .child(button(
                                    format!("metadata-write-{index}"),
                                    "Escribir",
                                    Some(icons::APPROVE),
                                    ButtonKind::Ghost,
                                    false,
                                    cx.listener(move |this: &mut Self, _: &ClickEvent, _window, cx| {
                                        this.start_metadata_prepare_edit(row_for_click, cx);
                                        this.start_metadata_write_current(cx);
                                    }),
                                ))
                                .child(button(
                                    format!("metadata-edit-{index}"),
                                    "Editar",
                                    None,
                                    ButtonKind::Ghost,
                                    false,
                                    cx.listener(move |this: &mut Self, _: &ClickEvent, _window, cx| {
                                        this.start_metadata_prepare_edit(row_for_click, cx);
                                    }),
                                )),
                        )
                        .into_any_element(),
                );
            }
            card = card.child(div().flex().flex_col().gap(px(6.0)).children(rows));
        }

        // Acciones de la entrada.
        card = card.child(
            div()
                .flex()
                .flex_row()
                .flex_wrap()
                .items_center()
                .gap(px(6.0))
                .child(button(
                    "metadata-analyze",
                    "Analizar",
                    Some(icons::SEARCH),
                    ButtonKind::Secondary,
                    entry.status == QueueEntryStatus::Analyzing,
                    cx.listener(|this: &mut Self, _: &ClickEvent, _window, cx| {
                        this.start_metadata_analyze_current(cx);
                    }),
                ))
                .child(button(
                    "metadata-lyrics",
                    "Letras",
                    Some(icons::MUSIC),
                    ButtonKind::Secondary,
                    entry.status == QueueEntryStatus::Analyzing || entry.matches.is_empty(),
                    cx.listener(|this: &mut Self, _: &ClickEvent, _window, cx| {
                        this.start_metadata_lyrics_current(cx);
                    }),
                ))
                .child(button(
                    "metadata-deezer",
                    "Detalles Deezer",
                    None,
                    ButtonKind::Ghost,
                    false,
                    cx.listener(|this: &mut Self, _: &ClickEvent, _window, cx| {
                        this.start_metadata_deezer_current(cx);
                    }),
                ))
                .child(button(
                    "metadata-spotify",
                    "Buscar Spotify",
                    None,
                    ButtonKind::Ghost,
                    false,
                    cx.listener(|this: &mut Self, _: &ClickEvent, _window, cx| {
                        this.start_metadata_spotify_current(cx);
                    }),
                ))
                .child(div().flex_1())
                .child(button(
                    "metadata-skip",
                    "Skip",
                    None,
                    ButtonKind::Ghost,
                    false,
                    cx.listener(|this: &mut Self, _: &ClickEvent, _window, cx| {
                        this.metadata_skip_current(cx);
                    }),
                ))
                .child(button(
                    "metadata-next",
                    "Siguiente",
                    Some(icons::ARROW_RIGHT),
                    ButtonKind::Primary,
                    false,
                    cx.listener(|this: &mut Self, _: &ClickEvent, _window, cx| {
                        this.metadata_next_current(cx);
                    }),
                )),
        );

        card
    }

    // -----------------------------------------------------------------------
    // Acciones pendientes (stubs que se cablean a los mensajes de fondo)
    // -----------------------------------------------------------------------

    pub(crate) fn start_metadata_deezer_current(&mut self, _cx: &mut Context<Self>) {
        let Some(entry) = self.metadata_queue.current() else {
            return;
        };
        let best = metadata_queue::best_candidate_index(&entry.matches, entry.selected_index);
        if let Some(index) = best {
            let matches = entry.matches.clone();
            state::spawn_metadata_deezer(
                self.db_path.clone(),
                entry.file.path.clone(),
                matches,
                index,
                self.tx.clone(),
            );
        }
    }

    pub(crate) fn start_metadata_spotify_current(&mut self, _cx: &mut Context<Self>) {
        // El usuario pega una ID/URL de Spotify en un campo; por ahora usamos
        // el título del mejor candidato como consulta.
        let Some(entry) = self.metadata_queue.current() else {
            return;
        };
        let best = metadata_queue::best_candidate_index(&entry.matches, entry.selected_index);
        if let Some(index) = best {
            let candidate = &entry.matches[index];
            let query = format!("{} {}", candidate.artist, candidate.title);
            state::spawn_metadata_spotify(
                self.db_path.clone(),
                entry.file.path.clone(),
                query,
                self.tx.clone(),
            );
        }
    }
}

/// Convierte una ruta en un `String`Owned para el mensaje (evita mover el PathBuf original).
fn path_for_message(folder: String) -> String {
    folder
}

/// Etiqueta legible de proveedor.
fn provider_label(provider: &str) -> String {
    match provider {
        "Apple" => "Apple Music".to_string(),
        "Spotify" => "Spotify".to_string(),
        "Deezer" => "Deezer".to_string(),
        other => other.to_string(),
    }
}

/// Chip de alternancia reutilizable para la vista Metadata.
fn toggle_chip(
    id: impl Into<SharedString>,
    label: &'static str,
    enabled: bool,
    listener: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> AnyElement {
    let label_text = if enabled {
        SharedString::from(format!("{label} (activado)"))
    } else {
        SharedString::from(label)
    };
    button(
        id,
        label_text,
        None,
        ButtonKind::Secondary,
        false,
        listener,
    )
    .into_any_element()
}
