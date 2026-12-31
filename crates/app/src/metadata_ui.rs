//! Vista GPUI de Metadata (Etapa Y6): escaneo de carpeta, cola de procesamiento,
//! candidatos de proveedores, formulario de edición y escritura de tags.
//! Toda la lógica pura vive en `metadata_queue`; aquí solo se orquestan las
//! tareas de fondo y se pinta el estado.

use std::path::{Path, PathBuf};
use std::time::Duration;

use gpui::{
    div, img, prelude::*, px, AnyElement, ClickEvent, Context, Div, FontWeight, Image, ImageFormat,
    ImageSource, InteractiveElement, IntoElement, MouseButton, MouseDownEvent, MouseMoveEvent,
    MouseUpEvent, ObjectFit, ParentElement, SharedString, Styled,
};
use soniq_core::MatchCandidate;
use soniq_m3u::M3uEntry;
use soniq_metadata::{AnalyzeOverrides, AudioFileEntry};
use soniq_storage::{Database, MetadataSettings};

use crate::downloads::{
    self, FolderItem, HISTORY_FOLDER_METADATA, HISTORY_LIMIT_FOLDER,
};
use crate::metadata_queue::{
    self, AutoLyricsAction, AutoLyricsStatus, AutoWriteDecision, FileSortBy, MetadataFields,
    MetadataQueueEntry, ProviderSearchProgress, QueueEntryStatus, SortDir,
};
use crate::state::{
    self, BackgroundMessage, LogLevel, MetadataAnalysisOrigin, MetadataLyricsKind,
    MetadataWriteKind,
};
use crate::{
    badge, button, divider, hint, icon_button, inspector_label, section_label, svg_icon,
    ButtonKind, SoniqApp, Tone,
};
use crate::{download_ui::thumbnail, icons, theme};

/// Intervalo fijo (ms) para estampar el orden `mtime` desde Metadata (paridad YTDL).
const METADATA_ORDER_INTERVAL_MS: u64 = 2000;

/// Auto-scroll continuo al arrastrar en las listas de archivos (Metadata e
/// Inspect comparten el mecanismo).
pub(crate) const AUTOSCROLL_TICK_MS: u64 = 30;
pub(crate) const AUTOSCROLL_EDGE: f32 = 56.0;
pub(crate) const AUTOSCROLL_STEP: f32 = 16.0;
/// Movimiento mínimo desde el clic para considerarlo arrastre y auto-scrollear.
pub(crate) const AUTOSCROLL_DRAG_THRESHOLD: f32 = 4.0;

/// Calcula el nuevo offset Y tras un paso de auto-scroll, o `None` si el
/// cursor no está en la franja superior/inferior o ya no se puede mover.
pub(crate) fn autoscroll_next_offset(
    offset_y: f32,
    max_height: f32,
    viewport_top: f32,
    viewport_bottom: f32,
    mouse_y: f32,
    edge: f32,
    step: f32,
) -> Option<f32> {
    if max_height <= 0.0 {
        return None;
    }
    let near_top = mouse_y <= viewport_top + edge;
    let near_bottom = mouse_y >= viewport_bottom - edge;
    if !near_top && !near_bottom {
        return None;
    }
    let new_y = if near_top {
        (offset_y + step).min(0.0)
    } else {
        (offset_y - step).max(-max_height)
    };
    if (new_y - offset_y).abs() <= f32::EPSILON {
        None
    } else {
        Some(new_y)
    }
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
        self.remember_metadata_folder(&folder);
        self.metadata_scan_error = None;
        self.metadata_scan_loading = true;
        self.metadata_scan_path = folder.clone();
        self.metadata_files.clear();
        self.metadata_queue.reset();
        self.metadata_prefetch_in_flight.clear();
        self.metadata_selected.clear();
        self.metadata_ordered_selection.clear();
        self.metadata_display_order = None;
        self.metadata_page = 0;
        cx.notify();

        let tx = self.tx.clone();
        let db_path = self.db_path.clone();
        std::thread::spawn(move || {
            let _db = Database::open(&db_path); // valida que se abra
            let _ = tx.send(BackgroundMessage::MetadataScanned {
                path: path_for_message(folder.clone()),
                result: scan_files(Path::new(&folder)),
            });
        });
    }

    pub(crate) fn metadata_scan_done(&mut self, files: Vec<AudioFileEntry>, cx: &mut Context<Self>) {
        self.metadata_scan_loading = false;
        self.metadata_files = files;
        self.metadata_page = 0;
        self.metadata_selected.clear();
        self.metadata_ordered_selection.clear();
        self.metadata_display_order = None;
        self.metadata_queue.reset();
        self.metadata_prefetch_in_flight.clear();
        self.metadata_auto_writing = false;
        self.metadata_auto_write_error = None;
        self.metadata_write_error = None;
        self.metadata_clear_form(cx);
        cx.notify();
    }

    fn remember_metadata_folder(&mut self, path: &str) {
        let _ = downloads::add_recent(
            &self.db_path,
            HISTORY_FOLDER_METADATA,
            path,
            HISTORY_LIMIT_FOLDER,
        );
        self.metadata_recent_folders =
            downloads::list_recent(&self.db_path, HISTORY_FOLDER_METADATA).unwrap_or_default();
    }

    pub(crate) fn apply_metadata_recent_folder(&mut self, path: String, cx: &mut Context<Self>) {
        self.metadata_folder_input
            .update(cx, |input, cx| input.set_value(path, cx));
        self.start_metadata_scan(cx);
    }

    pub(crate) fn remove_metadata_recent_folder(&mut self, path: &str, cx: &mut Context<Self>) {
        let _ = downloads::remove_recent(&self.db_path, HISTORY_FOLDER_METADATA, path);
        self.metadata_recent_folders =
            downloads::list_recent(&self.db_path, HISTORY_FOLDER_METADATA).unwrap_or_default();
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
        match downloads::browse_folders(path) {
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
        self.remember_metadata_folder(&path);
        self.close_metadata_folder_browser(cx);
    }

    pub(crate) fn close_metadata_folder_browser(&mut self, cx: &mut Context<Self>) {
        self.metadata_folder_browser_open = false;
        self.metadata_folder_browser_error = None;
        self.metadata_folder_browser_folders.clear();
        cx.notify();
    }

    // -----------------------------------------------------------------------
    // Acciones: lista, selección, orden y paginación
    // -----------------------------------------------------------------------

    /// Índices de `metadata_files` filtrados, ordenados y con el reorden manual
    /// aplicado (orden visible final).
    fn metadata_ordered_indices(&self) -> Vec<usize> {
        let base = metadata_queue::filtered_sorted_indices(
            &self.metadata_files,
            &self.metadata_query,
            self.metadata_sort_by,
            self.metadata_sort_dir,
            self.metadata_m3u_names().as_deref(),
        );
        metadata_queue::apply_manual_order(&base, self.metadata_display_order.as_deref())
    }

    fn metadata_visible_position(&self, file_index: usize) -> Option<usize> {
        self.metadata_ordered_indices()
            .iter()
            .position(|index| *index == file_index)
    }

    pub(crate) fn metadata_set_sort(&mut self, sort_by: FileSortBy, cx: &mut Context<Self>) {
        if self.metadata_sort_by == sort_by {
            self.metadata_sort_dir = self.metadata_sort_dir.flipped();
        } else {
            self.metadata_sort_by = sort_by;
            self.metadata_sort_dir = SortDir::Asc;
        }
        self.metadata_page = 0;
        self.metadata_display_order = None;
        cx.notify();
    }

    pub(crate) fn metadata_select_page(&mut self, indices: &[usize], cx: &mut Context<Self>) {
        metadata_queue::toggle_selection_set(
            &mut self.metadata_selected,
            &mut self.metadata_ordered_selection,
            indices,
        );
        cx.notify();
    }

    pub(crate) fn metadata_deselect_all(&mut self, cx: &mut Context<Self>) {
        metadata_queue::clear_selection(
            &mut self.metadata_selected,
            &mut self.metadata_ordered_selection,
        );
        cx.notify();
    }

    pub(crate) fn metadata_begin_drag_select(
        &mut self,
        index: usize,
        mouse_y: Option<f32>,
        cx: &mut Context<Self>,
    ) {
        if self.metadata_reorder_enabled {
            if let Some(position) = self.metadata_visible_position(index) {
                self.metadata_reorder_from = Some(position);
            }
        }
        let now_selected = metadata_queue::toggle_selection(
            &mut self.metadata_selected,
            &mut self.metadata_ordered_selection,
            index,
        );
        self.metadata_drag_active = true;
        self.metadata_drag_selecting = now_selected;
        self.metadata_drag_last = Some(index);
        self.metadata_drag_mouse_y = mouse_y;
        self.metadata_drag_origin_y = mouse_y;
        self.metadata_start_autoscroll_loop(cx);
        cx.notify();
    }

    /// Fila (índice de archivo) que queda bajo `mouse_y` con el offset vertical
    /// `offset_y` aplicado. `bounds_for_item` devuelve coordenadas de layout
    /// (sin scroll), así que se suma el offset para pasar a pantalla.
    fn metadata_row_under_cursor(&self, mouse_y: f32, offset_y: f32) -> Option<usize> {
        let ordered = self.metadata_ordered_indices();
        let page_size = self.metadata_page_size.max(1) as usize;
        let total_pages = if ordered.is_empty() {
            1
        } else {
            ordered.len().div_ceil(page_size)
        };
        let current_page = self.metadata_page.min(total_pages.saturating_sub(1));
        let visible = metadata_queue::visible_page_indices(&ordered, current_page, page_size);
        if visible.is_empty() {
            return None;
        }
        let mut bands = Vec::with_capacity(visible.len());
        for position in 0..visible.len() {
            let Some(row) = self.metadata_list_scroll.bounds_for_item(position) else {
                break;
            };
            bands.push((
                f32::from(row.top()) + offset_y,
                f32::from(row.bottom()) + offset_y,
            ));
        }
        let position = metadata_queue::row_at_y(&bands, mouse_y)?;
        visible.get(position).copied()
    }

    /// Un tick del auto-scroll: si el cursor está en la franja superior o
    /// inferior desplaza el scroll un paso y, con el offset resultante, extiende
    /// la selección (o el reordenamiento) a la fila que queda bajo el cursor.
    /// Así el arrastre funciona como en el explorador aunque el ratón esté
    /// quieto.
    fn metadata_autoscroll_tick(&mut self, cx: &mut Context<Self>) {
        if !self.metadata_drag_active {
            return;
        }
        let Some(mouse_y) = self.metadata_drag_mouse_y else {
            return;
        };
        let Some(origin_y) = self.metadata_drag_origin_y else {
            return;
        };
        if (mouse_y - origin_y).abs() < AUTOSCROLL_DRAG_THRESHOLD {
            return;
        }
        let viewport = self.metadata_list_scroll.bounds();
        let offset = self.metadata_list_scroll.offset();
        let max = self.metadata_list_scroll.max_offset();
        let new_y = autoscroll_next_offset(
            f32::from(offset.y),
            f32::from(max.height),
            f32::from(viewport.top()),
            f32::from(viewport.bottom()),
            mouse_y,
            AUTOSCROLL_EDGE,
            AUTOSCROLL_STEP,
        );
        let mut scrolled = false;
        if let Some(new_y) = new_y {
            self.metadata_list_scroll
                .set_offset(gpui::Point::new(offset.x, gpui::Pixels::from(new_y)));
            scrolled = true;
        }
        let effective_offset_y = new_y.unwrap_or_else(|| f32::from(offset.y));
        if let Some(file_index) = self.metadata_row_under_cursor(mouse_y, effective_offset_y) {
            self.metadata_drag_over(file_index, cx);
        }
        if scrolled {
            cx.notify();
        }
    }

    /// Bucle de auto-scroll continuo mientras dure el arrastre: aunque el
    /// ratón quede quieto en el borde, cada tick desplaza el scroll un paso y
    /// actualiza la selección. La generación invalida bucles anteriores si se
    /// inicia otro arrastre.
    fn metadata_start_autoscroll_loop(&mut self, cx: &mut Context<Self>) {
        self.metadata_autoscroll_generation = self.metadata_autoscroll_generation.wrapping_add(1);
        let generation = self.metadata_autoscroll_generation;
        cx.spawn(async move |this, cx| loop {
            cx.background_executor()
                .timer(Duration::from_millis(AUTOSCROLL_TICK_MS))
                .await;
            let keep_going = this.update(cx, |app, cx| {
                if app.metadata_autoscroll_generation != generation || !app.metadata_drag_active {
                    return false;
                }
                app.metadata_autoscroll_tick(cx);
                true
            });
            if !matches!(keep_going, Ok(true)) {
                break;
            }
        })
        .detach();
    }

    /// Paso inmediato desde los `on_mouse_move` de las filas y del contenedor
    /// scrolleable, complementario al bucle continuo.
    fn metadata_autoscroll_from_cursor(&mut self, cx: &mut Context<Self>) {
        self.metadata_autoscroll_tick(cx);
    }

    pub(crate) fn metadata_drag_over(&mut self, index: usize, cx: &mut Context<Self>) {
        if let Some(from) = self.metadata_reorder_from {
            if let Some(to) = self.metadata_visible_position(index) {
                if to != from {
                    let base = metadata_queue::filtered_sorted_indices(
                        &self.metadata_files,
                        &self.metadata_query,
                        self.metadata_sort_by,
                        self.metadata_sort_dir,
                        self.metadata_m3u_names().as_deref(),
                    );
                    let new_order = metadata_queue::reorder_display_order(
                        &base,
                        self.metadata_display_order.as_deref(),
                        from,
                        to,
                    );
                    self.metadata_display_order = Some(new_order);
                    self.metadata_reorder_from = Some(to);
                    self.metadata_reorder_over = Some(to);
                    // En modo reordenar, mantener visible la fila arrastrada.
                    self.metadata_auto_scroll_to_visible(index);
                    cx.notify();
                }
            }
            return;
        }
        if !self.metadata_drag_active {
            return;
        }
        let Some(last) = self.metadata_drag_last else {
            return;
        };
        if last == index {
            return;
        }
        let already = self.metadata_selected.contains(&index);
        let wants_select = self.metadata_drag_selecting;
        if (wants_select && !already) || (!wants_select && already) {
            metadata_queue::toggle_selection(
                &mut self.metadata_selected,
                &mut self.metadata_ordered_selection,
                index,
            );
        }
        self.metadata_drag_last = Some(index);
        cx.notify();
    }

    pub(crate) fn metadata_end_drag(&mut self, cx: &mut Context<Self>) {
        if self.metadata_drag_active
            || self.metadata_reorder_from.is_some()
            || self.metadata_reorder_over.is_some()
        {
            self.metadata_drag_active = false;
            self.metadata_drag_last = None;
            self.metadata_drag_mouse_y = None;
            self.metadata_drag_origin_y = None;
            self.metadata_autoscroll_generation =
                self.metadata_autoscroll_generation.wrapping_add(1);
            self.metadata_reorder_from = None;
            self.metadata_reorder_over = None;
            cx.notify();
        }
    }

    /// Auto-scroll de la lista al reordenar: si la fila con `file_index` está
    /// fuera de la ventana visible, se mueve el scroll lo mínimo necesario
    /// (arriba/abajo) para dejarla a la vista. El handle `metadata_list_scroll`
    /// trackea las filas hijas del contenedor (cada una con su `id`), así que
    /// `bounds_for_item` recibe su posición en la página.
    fn metadata_auto_scroll_to_visible(&mut self, file_index: usize) {
        let margin = px(8.0);
        let Some(position) = self.metadata_visible_row_position(file_index) else {
            return;
        };
        let Some(row) = self.metadata_list_scroll.bounds_for_item(position) else {
            return;
        };
        let viewport = self.metadata_list_scroll.bounds();
        let offset = self.metadata_list_scroll.offset();
        let max = self.metadata_list_scroll.max_offset();
        let top = viewport.top() + margin;
        let bottom = viewport.bottom() - margin;
        // `bounds_for_item` está en coordenadas de layout (sin scroll): sumar
        // el offset actual lo lleva a coordenadas de pantalla.
        let row_top = row.top() + offset.y;
        let row_bottom = row.bottom() + offset.y;
        if row_top < top {
            let target_y = (offset.y + (top - row_top)).min(px(0.0));
            self.metadata_list_scroll
                .set_offset(gpui::Point::new(offset.x, target_y));
        } else if row_bottom > bottom {
            let target_y = (offset.y - (row_bottom - bottom)).max(-max.height);
            self.metadata_list_scroll
                .set_offset(gpui::Point::new(offset.x, target_y));
        }
    }

    /// Posición (índice dentro de la página) de la fila `file_index` en el
    /// orden visible actual; `None` si no está en la página.
    fn metadata_visible_row_position(&self, file_index: usize) -> Option<usize> {
        let ordered = self.metadata_ordered_indices();
        let page_size = self.metadata_page_size.max(1) as usize;
        let total_pages = if ordered.is_empty() {
            1
        } else {
            ordered.len().div_ceil(page_size)
        };
        let current_page = self.metadata_page.min(total_pages.saturating_sub(1));
        metadata_queue::visible_page_indices(&ordered, current_page, page_size)
            .iter()
            .position(|index| *index == file_index)
    }

    pub(crate) fn metadata_toggle_reorder(&mut self, cx: &mut Context<Self>) {
        self.metadata_reorder_enabled = !self.metadata_reorder_enabled;
        self.metadata_reorder_from = None;
        self.metadata_reorder_over = None;
        cx.notify();
    }

    pub(crate) fn metadata_toggle_expanded(&mut self, cx: &mut Context<Self>) {
        self.metadata_expanded = !self.metadata_expanded;
        cx.notify();
    }

    pub(crate) fn metadata_prev_page(&mut self, cx: &mut Context<Self>) {
        if self.metadata_page > 0 {
            self.metadata_page -= 1;
            cx.notify();
        }
    }

    pub(crate) fn metadata_next_page(&mut self, cx: &mut Context<Self>) {
        let ordered = self.metadata_ordered_indices();
        let page_size = (self.metadata_page_size.max(1)) as usize;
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

    pub(crate) fn metadata_apply_page_size(&mut self, cx: &mut Context<Self>) {
        let raw = self.metadata_page_size_input.read(cx).value();
        let size = raw
            .trim()
            .parse::<u32>()
            .map(|value| value.clamp(25, 1000))
            .unwrap_or(self.metadata_page_size.clamp(25, 1000));
        self.metadata_page_size = size;
        self.metadata_settings.files_per_page = size;
        self.metadata_page = 0;
        self.metadata_display_order = None;
        self.metadata_page_size_input
            .update(cx, |input, cx| input.set_value(size.to_string(), cx));
        if let Err(error) = save_page_size(&self.db_path, &self.metadata_settings) {
            self.push_log(
                LogLevel::Warning,
                format!("No se pudo guardar archivos por página: {error}"),
            );
        }
        cx.notify();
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
            self.metadata_scan_error = Some(format!("El archivo '{}' no existe.", path));
            cx.notify();
            return;
        }
        match soniq_m3u::parse_file(&path_buf) {
            Ok(entries) => {
                let count = entries.len();
                let name = path_buf
                    .file_name()
                    .map(|name| name.to_string_lossy().into_owned());
                let (sort_by, sort_dir, page, display_order, loaded, name) =
                    m3u_load_state(entries, name);
                self.metadata_m3u_entries = loaded;
                self.metadata_m3u_name = name;
                self.metadata_scan_error = None;
                // Igual que la lista de YTDL: al cargar un M3U se ordena por M3U asc.
                self.metadata_sort_by = sort_by;
                self.metadata_sort_dir = sort_dir;
                self.metadata_page = page;
                self.metadata_display_order = display_order;
                self.push_log(
                    LogLevel::Info,
                    format!(
                        ".m3u cargado: {} entrada(s). Usa «Aplicar orden M3U» para estampar el orden.",
                        count
                    ),
                );
            }
            Err(error) => {
                self.metadata_scan_error =
                    Some(format!("error al leer el .m3u: {error}"));
            }
        }
        cx.notify();
    }

    /// Devuelve los nombres de archivo del .m3u cargado (si lo hay), para usar
    /// como orden de referencia.
    fn metadata_m3u_names(&self) -> Option<Vec<String>> {
        if self.metadata_m3u_entries.is_empty() {
            return None;
        }
        Some(metadata_queue::m3u_entry_names(&self.metadata_m3u_entries))
    }

    pub(crate) fn metadata_clear_m3u(&mut self, cx: &mut Context<Self>) {
        self.metadata_m3u_input
            .update(cx, |input, cx| input.set_value(String::new(), cx));
        let (sort_by, sort_dir, page, display_order, entries, name) =
            m3u_clear_state(self.metadata_sort_by, self.metadata_sort_dir);
        self.metadata_m3u_entries = entries;
        self.metadata_m3u_name = name;
        self.metadata_scan_error = None;
        self.metadata_sort_by = sort_by;
        self.metadata_sort_dir = sort_dir;
        self.metadata_page = page;
        self.metadata_display_order = display_order;
        cx.notify();
    }

    pub(crate) fn metadata_apply_m3u_order(&mut self, cx: &mut Context<Self>) {
        if self.metadata_order_applying.is_some() {
            return;
        }
        if self.metadata_files.is_empty() {
            self.push_log(LogLevel::Warning, "Escanea una carpeta primero.".to_string());
            cx.notify();
            return;
        }
        if self.metadata_m3u_entries.is_empty() {
            self.push_log(
                LogLevel::Warning,
                "Carga primero un archivo .m3u.".to_string(),
            );
            cx.notify();
            return;
        }
        let names = metadata_queue::m3u_entry_names(&self.metadata_m3u_entries);
        // `m3u_paths_in_order` devuelve las pistas de la M3U primero (en orden de
        // playlist) y luego los no listados. El estampador de Rust da el `mtime`
        // más reciente a la primera ruta, así que la primera pista M3U queda
        // arriba al ordenar por fecha modificada descendente (paridad YTDL).
        let paths = metadata_queue::m3u_paths_in_order(&self.metadata_files, &names);
        if paths.is_empty() {
            cx.notify();
            return;
        }
        let matched = metadata_queue::m3u_matched_count(&self.metadata_files, &names);
        self.metadata_order_applying = Some("m3u");
        if self.metadata_auto_write_error.is_some() {
            self.metadata_auto_write_error = None;
        }
        state::spawn_metadata_apply_order(
            self.db_path.clone(),
            paths,
            METADATA_ORDER_INTERVAL_MS,
            self.tx.clone(),
        );
        self.push_log(
            LogLevel::Info,
            format!(
                "Aplicando orden M3U a {} archivo(s) ({} coincidencias)…",
                self.metadata_files.len(),
                matched
            ),
        );
        cx.notify();
    }

    pub(crate) fn metadata_apply_order_selection(&mut self, cx: &mut Context<Self>) {
        if self.metadata_order_applying.is_some() {
            return;
        }
        let mut paths: Vec<PathBuf> = self
            .metadata_ordered_selection
            .iter()
            .filter(|index| self.metadata_selected.contains(index))
            .filter_map(|index| self.metadata_files.get(*index))
            .map(|file| file.path.clone())
            .collect();
        if paths.is_empty() {
            self.push_log(
                LogLevel::Warning,
                "Selecciona archivos para aplicar el orden.".to_string(),
            );
            cx.notify();
            return;
        }
        // Paridad YTDL: el último seleccionado recibe el `mtime` más reciente
        // (el backend Python estampa en orden ascendente). El estampador de
        // Rust da el más reciente a la primera ruta, por eso se invierte.
        paths.reverse();
        let count = paths.len();
        self.metadata_order_applying = Some("selection");
        state::spawn_metadata_apply_order(
            self.db_path.clone(),
            paths,
            METADATA_ORDER_INTERVAL_MS,
            self.tx.clone(),
        );
        self.push_log(
            LogLevel::Info,
            format!("Aplicando orden mtime a {} archivo(s)…", count),
        );
        cx.notify();
    }

    // -----------------------------------------------------------------------
    // Acciones: cola de procesamiento
    // -----------------------------------------------------------------------

    pub(crate) fn metadata_start_queue(&mut self, cx: &mut Context<Self>) {
        if self.metadata_files.is_empty() {
            return;
        }
        let indices = metadata_queue::queue_start_indices(
            None,
            &self.metadata_selected,
            &self.metadata_ordered_selection,
            self.metadata_files.len(),
        );
        if indices.is_empty() {
            return;
        }
        let files: Vec<AudioFileEntry> = indices
            .iter()
            .filter_map(|index| self.metadata_files.get(*index).cloned())
            .collect();
        if files.is_empty() {
            return;
        }
        self.metadata_queue.reset();
        self.metadata_prefetch_in_flight.clear();
        self.metadata_queue.start(files);
        // Igual que YTDL: el orden de selección se consume al iniciar la cola.
        self.metadata_ordered_selection.clear();
        self.metadata_write_error = None;
        self.metadata_auto_write_error = None;
        self.metadata_auto_writing = false;
        self.metadata_expanded_candidate = None;
        self.metadata_after_queue_advance(cx);
        if let Some(progress) = self.metadata_queue.provider_search_progress() {
            let prefetch_concurrency = self.metadata_settings.prefetch_concurrency.clamp(1, 10);
            self.push_log(
                LogLevel::Info,
                format!(
                    "{} · {} en curso · prefetch en paralelo: {}",
                    progress.label(),
                    progress.in_flight,
                    prefetch_concurrency
                ),
            );
        }
    }

    pub(crate) fn metadata_after_queue_advance(&mut self, cx: &mut Context<Self>) {
        self.metadata_prepare_loading = false;
        self.metadata_direct_writing = None;
        self.metadata_write_loading = false;
        self.metadata_write_error = None;
        self.metadata_expanded_candidate = None;
        self.metadata_deezer_loading = false;
        self.metadata_spotify_loading = false;
        self.metadata_lyrics_loading = false;
        if self.metadata_queue.is_active() && !self.metadata_queue.is_done() {
            let current = self.metadata_queue.current().cloned();
            match current {
                Some(entry) => {
                    if entry.fields.is_none()
                        && matches!(
                            entry.status,
                            QueueEntryStatus::Pending | QueueEntryStatus::Error
                        )
                    {
                        self.start_metadata_analyze_current(cx);
                    } else {
                        self.metadata_sync_form_inputs(cx);
                        self.metadata_run_current_effects(cx);
                    }
                }
                // La cola sigue activa pero no hay entrada actual (índice fuera
                // de rango con entradas Error/Deferred sin envolver): en vez de
                // quedar atrapado en "No hay entradas en la cola", se vuelve a
                // la lista de archivos.
                None => {
                    self.metadata_back_to_files(cx);
                    return;
                }
            }
            self.metadata_schedule_prefetch(cx);
        } else {
            self.metadata_clear_form(cx);
        }
        cx.notify();
    }

    pub(crate) fn start_metadata_analyze_current(&mut self, cx: &mut Context<Self>) {
        let Some(entry) = self.metadata_queue.current().cloned() else {
            return;
        };
        if let Some(current) = self.metadata_queue.current_mut() {
            current.status = QueueEntryStatus::Analyzing;
            current.error = None;
            current.auto_lyrics_status = AutoLyricsStatus::Idle;
            current.prepared_lyrics = None;
            current.prepared_lyrics_provider = None;
        }
        state::spawn_metadata_analyze(
            self.db_path.clone(),
            entry.file.path,
            None,
            MetadataAnalysisOrigin::Initial,
            self.tx.clone(),
        );
        cx.notify();
    }

    pub(crate) fn start_metadata_analyze_with_overrides(
        &mut self,
        overrides: AnalyzeOverrides,
        cx: &mut Context<Self>,
    ) {
        let Some(entry) = self.metadata_queue.current().cloned() else {
            return;
        };
        state::spawn_metadata_analyze(
            self.db_path.clone(),
            entry.file.path,
            Some(overrides),
            MetadataAnalysisOrigin::Rescan,
            self.tx.clone(),
        );
        cx.notify();
    }

    /// Efectos automáticos de la entrada actual: auto-letras y auto-write.
    ///
    /// Las letras se consultan aquí, después de la búsqueda de metadatos y
    /// solo para la canción actual cuyo mejor candidato supera el umbral
    /// configurado; nunca bloquean el pool de prefetch.
    pub(crate) fn metadata_run_current_effects(&mut self, cx: &mut Context<Self>) {
        if !self.metadata_queue.is_active() || self.metadata_queue.is_done() {
            return;
        }
        if self.metadata_settings.prefetch_lyrics {
            let threshold_pct = self.metadata_settings.auto_write_threshold as f64;
            match self.metadata_queue.auto_lyrics_action(threshold_pct) {
                AutoLyricsAction::None => {}
                AutoLyricsAction::MarkNotFound => {
                    if let Some(entry) = self.metadata_queue.current_mut() {
                        entry.auto_lyrics_status = AutoLyricsStatus::NotFound;
                    }
                }
                AutoLyricsAction::Fetch {
                    title,
                    artist,
                    duration_ms,
                } => {
                    let Some(entry) = self.metadata_queue.current().cloned() else {
                        return;
                    };
                    let isrc = metadata_queue::best_confidence_index(&entry.matches)
                        .and_then(|index| entry.matches.get(index))
                        .and_then(|candidate| candidate.isrc.clone());
                    if let Some(current) = self.metadata_queue.current_mut() {
                        current.auto_lyrics_status = AutoLyricsStatus::Loading;
                    }
                    state::spawn_metadata_lyrics(
                        self.db_path.clone(),
                        entry.file.path,
                        title,
                        artist,
                        duration_ms,
                        isrc,
                        MetadataLyricsKind::AutoInitial,
                        self.tx.clone(),
                    );
                }
            }
        }
        self.metadata_maybe_auto_write(cx);
        cx.notify();
    }

    /// Rellena los huecos libres del pool de prefetch en segundo plano.
    ///
    /// El prefetch es independiente del avance de la cola: no espera a que la
    /// canción actual se escriba, tenga letras o termine su auto-write. Cada
    /// hueco libre lanza de inmediato la siguiente entrada pendiente y, cuando
    /// un análisis termina, su hueco se rellena en el acto.
    fn metadata_schedule_prefetch(&mut self, cx: &mut Context<Self>) {
        if !self.metadata_queue.is_active() || self.metadata_queue.is_done() {
            return;
        }
        let max_concurrency = self.metadata_settings.prefetch_concurrency.clamp(1, 10) as usize;
        let mut launched = false;
        while self.metadata_prefetch_in_flight.len() < max_concurrency {
            let Some(index) = self.metadata_queue.next_prefetch_index() else {
                break;
            };
            let Some(entry) = self.metadata_queue.entries.get_mut(index) else {
                break;
            };
            entry.status = QueueEntryStatus::Analyzing;
            entry.error = None;
            entry.auto_lyrics_status = AutoLyricsStatus::Idle;
            let path = entry.file.path.clone();
            self.metadata_prefetch_in_flight.insert(path.clone());
            state::spawn_metadata_analyze(
                self.db_path.clone(),
                path,
                None,
                MetadataAnalysisOrigin::Prefetch,
                self.tx.clone(),
            );
            launched = true;
        }
        if launched {
            cx.notify();
        }
    }

    fn metadata_maybe_auto_write(&mut self, cx: &mut Context<Self>) {
        if self.metadata_auto_writing {
            return;
        }
        match self.metadata_queue.auto_write_decision(&self.metadata_settings) {
            AutoWriteDecision::Wait => {}
            AutoWriteDecision::Defer => {
                let Some(entry) = self.metadata_queue.current().cloned() else {
                    return;
                };
                self.metadata_queue
                    .mark_auto_write_attempted(&entry.file.path);
                self.push_log(
                    LogLevel::Info,
                    format!(
                        "Auto-write: sin candidato elegible; '{}' diferido al final para revisión manual.",
                        entry.file.name
                    ),
                );
                self.metadata_queue.defer_current();
                self.metadata_after_queue_advance(cx);
            }
            AutoWriteDecision::Write { candidate_index } => {
                let Some(entry) = self.metadata_queue.current().cloned() else {
                    return;
                };
                self.metadata_queue
                    .mark_auto_write_attempted(&entry.file.path);
                self.metadata_auto_writing = true;
                self.metadata_auto_write_error = None;
                state::spawn_metadata_auto_write_prepare(
                    self.db_path.clone(),
                    entry.file.path,
                    entry.matches,
                    candidate_index,
                    self.tx.clone(),
                );
                cx.notify();
            }
        }
    }

    fn metadata_auto_write_defer_current(&mut self, path: &Path, reason: String, cx: &mut Context<Self>) {
        self.metadata_auto_writing = false;
        let is_current = self
            .metadata_queue
            .current()
            .map(|entry| entry.file.path == path)
            .unwrap_or(false);
        self.push_log(LogLevel::Info, reason);
        if is_current {
            self.metadata_queue.defer_current();
            self.metadata_after_queue_advance(cx);
        } else {
            cx.notify();
        }
    }

    /// El auto-write terminó (o falló): marca completada y avanza a la siguiente.
    fn metadata_handle_write_success(&mut self, path: &Path, cx: &mut Context<Self>) {
        let is_current = self
            .metadata_queue
            .current()
            .map(|entry| entry.file.path == path)
            .unwrap_or(false);
        if is_current {
            self.metadata_queue.finish_current(QueueEntryStatus::Completed);
            self.metadata_after_queue_advance(cx);
        } else {
            if let Some(entry) = self.metadata_queue.entry_mut_by_path(path) {
                entry.status = QueueEntryStatus::Completed;
                entry.error = None;
            }
            cx.notify();
        }
    }

    pub(crate) fn metadata_sync_form_inputs(&mut self, cx: &mut Context<Self>) {
        let fields = self
            .metadata_queue
            .current()
            .and_then(|entry| entry.fields.clone())
            .unwrap_or_default();
        self.metadata_clear_cover = fields.clear_cover;
        set_input(&self.metadata_form_title, fields.title, cx);
        set_input(&self.metadata_form_artist, fields.artist, cx);
        set_input(&self.metadata_form_album, fields.album, cx);
        set_input(&self.metadata_form_album_artist, fields.album_artist, cx);
        set_input(&self.metadata_form_genre, fields.genre, cx);
        set_input(&self.metadata_form_year, fields.year, cx);
        set_input(&self.metadata_form_track, fields.track, cx);
        set_input(&self.metadata_form_disc, fields.disc, cx);
        set_input(&self.metadata_form_cover_url, fields.cover_url, cx);
        self.metadata_form_lyrics
            .update(cx, |input, cx| input.set_value(fields.lyrics, cx));
    }

    pub(crate) fn metadata_clear_form(&mut self, cx: &mut Context<Self>) {
        self.metadata_clear_cover = false;
        set_input(&self.metadata_form_title, String::new(), cx);
        set_input(&self.metadata_form_artist, String::new(), cx);
        set_input(&self.metadata_form_album, String::new(), cx);
        set_input(&self.metadata_form_album_artist, String::new(), cx);
        set_input(&self.metadata_form_genre, String::new(), cx);
        set_input(&self.metadata_form_year, String::new(), cx);
        set_input(&self.metadata_form_track, String::new(), cx);
        set_input(&self.metadata_form_disc, String::new(), cx);
        set_input(&self.metadata_form_cover_url, String::new(), cx);
        self.metadata_form_lyrics
            .update(cx, |input, cx| input.set_value(String::new(), cx));
        set_input(&self.metadata_spotify_input, String::new(), cx);
    }

    fn metadata_pull_form_fields(&self, cx: &Context<Self>) -> MetadataFields {
        MetadataFields {
            title: self.metadata_form_title.read(cx).value(),
            artist: self.metadata_form_artist.read(cx).value(),
            album: self.metadata_form_album.read(cx).value(),
            album_artist: self.metadata_form_album_artist.read(cx).value(),
            genre: self.metadata_form_genre.read(cx).value(),
            year: self.metadata_form_year.read(cx).value(),
            track: self.metadata_form_track.read(cx).value(),
            disc: self.metadata_form_disc.read(cx).value(),
            lyrics: self.metadata_form_lyrics.read(cx).value(),
            cover_url: self.metadata_form_cover_url.read(cx).value().trim().to_string(),
            clear_cover: self.metadata_clear_cover,
        }
    }

    // --- Acciones del formulario / entrada actual ---

    pub(crate) fn start_metadata_prepare_edit(
        &mut self,
        candidate_index: usize,
        cx: &mut Context<Self>,
    ) {
        let Some(entry) = self.metadata_queue.current().cloned() else {
            return;
        };
        if candidate_index >= entry.matches.len() {
            return;
        }
        // Igual que YTDL: la selección se refleja de inmediato.
        if let Some(current) = self.metadata_queue.current_mut() {
            current.selected_index = Some(candidate_index as i32);
            current.manual_edit = false;
            current.lyrics_cleared = false;
            current.error = None;
        }
        self.metadata_prepare_loading = true;
        self.metadata_write_error = None;
        state::spawn_metadata_prepare_edit(
            self.db_path.clone(),
            entry.file.path,
            entry.matches,
            candidate_index,
            true,
            self.tx.clone(),
        );
        cx.notify();
    }

    pub(crate) fn metadata_direct_write(&mut self, candidate_index: usize, cx: &mut Context<Self>) {
        if self.metadata_direct_writing.is_some() {
            return;
        }
        let Some(entry) = self.metadata_queue.current().cloned() else {
            return;
        };
        if candidate_index >= entry.matches.len() {
            return;
        }
        self.metadata_direct_writing = Some(candidate_index);
        state::spawn_metadata_direct_write(
            self.db_path.clone(),
            entry.file.path,
            entry.matches,
            candidate_index,
            self.tx.clone(),
        );
        cx.notify();
    }

    pub(crate) fn start_metadata_write_current(&mut self, cx: &mut Context<Self>) {
        if self.metadata_write_loading {
            return;
        }
        let Some(entry) = self.metadata_queue.current().cloned() else {
            return;
        };
        let fields = self.metadata_pull_form_fields(cx);
        if let Some(current) = self.metadata_queue.current_mut() {
            current.fields = Some(fields.clone());
        }
        let metadata = match fields.to_final_metadata(entry.lyrics_cleared) {
            Ok(metadata) => metadata,
            Err(error) => {
                self.metadata_write_error = Some(error);
                cx.notify();
                return;
            }
        };
        self.metadata_write_error = None;
        self.metadata_write_loading = true;
        state::spawn_metadata_write(
            self.db_path.clone(),
            entry.file.path,
            metadata,
            MetadataWriteKind::Form,
            self.tx.clone(),
        );
        cx.notify();
    }

    pub(crate) fn metadata_select_none(&mut self, cx: &mut Context<Self>) {
        let Some(entry) = self.metadata_queue.current().cloned() else {
            return;
        };
        let saved = entry.saved_fields.clone();
        let path = entry.file.path.clone();
        if let Some(current) = self.metadata_queue.current_mut() {
            current.selected_index = Some(-1);
            current.manual_edit = true;
            current.lyrics_cleared = false;
            current.lyrics = None;
            current.lyrics_provider = None;
            current.error = None;
            current.saved_fields = None;
            current.fields = saved;
        }
        // Lee tags locales (y letra existente) en segundo plano.
        state::spawn_metadata_read_local(path, self.tx.clone());
        self.metadata_sync_form_inputs(cx);
        cx.notify();
    }

    pub(crate) fn metadata_remove_file_lyrics(&mut self, cx: &mut Context<Self>) {
        self.metadata_form_lyrics
            .update(cx, |input, cx| input.set_value(String::new(), cx));
        let fields = self.metadata_pull_form_fields(cx);
        if let Some(entry) = self.metadata_queue.current_mut() {
            entry.fields = Some(fields);
            entry.file_lyrics = None;
            entry.lyrics_cleared = true;
        }
        cx.notify();
    }

    pub(crate) fn metadata_rescan_current(&mut self, cx: &mut Context<Self>) {
        if self.metadata_queue.current().is_none() {
            return;
        }
        let fields = self.metadata_pull_form_fields(cx);
        let overrides = AnalyzeOverrides {
            title: Some(fields.title.clone()),
            artist: Some(fields.artist.clone()),
            album: Some(fields.album.clone()),
        };
        if let Some(current) = self.metadata_queue.current_mut() {
            current.begin_rescan(fields);
        }
        self.metadata_prepare_loading = false;
        self.metadata_write_error = None;
        self.metadata_expanded_candidate = None;
        self.metadata_clear_form(cx);
        self.start_metadata_analyze_with_overrides(overrides, cx);
        cx.notify();
    }

    pub(crate) fn metadata_refetch_lyrics(&mut self, cx: &mut Context<Self>) {
        if self.metadata_lyrics_loading {
            return;
        }
        let Some(entry) = self.metadata_queue.current().cloned() else {
            return;
        };
        let fields = self.metadata_pull_form_fields(cx);
        if let Some(current) = self.metadata_queue.current_mut() {
            current.fields = Some(fields.clone());
        }
        self.metadata_lyrics_loading = true;
        state::spawn_metadata_lyrics(
            self.db_path.clone(),
            entry.file.path,
            fields.title,
            fields.artist,
            0,
            None,
            MetadataLyricsKind::Refetch,
            self.tx.clone(),
        );
        cx.notify();
    }

    pub(crate) fn metadata_enrich_deezer(&mut self, cx: &mut Context<Self>) {
        if self.metadata_deezer_loading {
            return;
        }
        let Some(entry) = self.metadata_queue.current().cloned() else {
            return;
        };
        let selected = entry.selected_candidate();
        let Some(candidate_index) = selected else {
            return;
        };
        let fields = self.metadata_pull_form_fields(cx);
        if let Some(current) = self.metadata_queue.current_mut() {
            current.fields = Some(fields);
        }
        self.metadata_deezer_loading = true;
        state::spawn_metadata_deezer(
            self.db_path.clone(),
            entry.file.path,
            entry.matches,
            candidate_index,
            self.tx.clone(),
        );
        cx.notify();
    }

    pub(crate) fn metadata_spotify_lookup(&mut self, cx: &mut Context<Self>) {
        if self.metadata_spotify_loading {
            return;
        }
        let query = self.metadata_spotify_input.read(cx).value().trim().to_string();
        if query.is_empty() {
            return;
        }
        let Some(entry) = self.metadata_queue.current().cloned() else {
            return;
        };
        self.metadata_spotify_loading = true;
        state::spawn_metadata_spotify(
            self.db_path.clone(),
            entry.file.path,
            query,
            self.tx.clone(),
        );
        cx.notify();
    }

    pub(crate) fn metadata_set_cover_url(&mut self, url: String, cx: &mut Context<Self>) {
        self.metadata_clear_cover = false;
        set_input(&self.metadata_form_cover_url, url, cx);
        let fields = self.metadata_pull_form_fields(cx);
        if let Some(current) = self.metadata_queue.current_mut() {
            current.fields = Some(fields);
        }
        cx.notify();
    }

    pub(crate) fn metadata_copy_cover_url(&mut self, cx: &mut Context<Self>) {
        let url = self.metadata_form_cover_url.read(cx).value().trim().to_string();
        if !url.is_empty() {
            cx.write_to_clipboard(gpui::ClipboardItem::new_string(url));
            self.push_log(
                LogLevel::Info,
                "URL de portada copiada al portapapeles".to_string(),
            );
        }
        cx.notify();
    }

    pub(crate) fn metadata_clear_cover_url(&mut self, cx: &mut Context<Self>) {
        set_input(&self.metadata_form_cover_url, String::new(), cx);
        self.metadata_clear_cover = true;
        let fields = self.metadata_pull_form_fields(cx);
        if let Some(current) = self.metadata_queue.current_mut() {
            current.fields = Some(fields);
        }
        cx.notify();
    }

    pub(crate) fn metadata_toggle_clear_cover(&mut self, cx: &mut Context<Self>) {
        self.metadata_clear_cover = !self.metadata_clear_cover;
        let fields = self.metadata_pull_form_fields(cx);
        if let Some(current) = self.metadata_queue.current_mut() {
            current.fields = Some(fields);
        }
        cx.notify();
    }

    pub(crate) fn metadata_stack_controls_from_candidates(
        &mut self,
        candidate_index: usize,
        cx: &mut Context<Self>,
    ) {
        self.metadata_expanded_candidate = if self.metadata_expanded_candidate == Some(candidate_index)
        {
            None
        } else {
            Some(candidate_index)
        };
        cx.notify();
    }

    pub(crate) fn metadata_skip_current(&mut self, cx: &mut Context<Self>) {
        let Some(_) = self.metadata_queue.current() else {
            return;
        };
        self.metadata_queue.finish_current(QueueEntryStatus::Skipped);
        self.metadata_after_queue_advance(cx);
    }

    /// «Cancelar»: descarta la edición actual (sin escribir nada, el mtime no
    /// se toca) y vuelve a la lista de archivos. Las canciones ya escritas
    /// conservan sus tags en disco; las faltantes dejan de procesarse.
    pub(crate) fn metadata_cancel_current(&mut self, cx: &mut Context<Self>) {
        self.metadata_back_to_files(cx);
    }

    pub(crate) fn metadata_go_back(&mut self, cx: &mut Context<Self>) {
        let Some(_) = self.metadata_queue.go_back() else {
            return;
        };
        self.metadata_after_queue_advance(cx);
    }

    /// «Volver a archivos» / `handleBack`: limpia la cola y la selección.
    pub(crate) fn metadata_back_to_files(&mut self, cx: &mut Context<Self>) {
        self.metadata_prefetch_in_flight.clear();
        self.metadata_queue.reset();
        metadata_queue::clear_selection(
            &mut self.metadata_selected,
            &mut self.metadata_ordered_selection,
        );
        self.metadata_display_order = None;
        self.metadata_auto_writing = false;
        self.metadata_auto_write_error = None;
        self.metadata_write_error = None;
        self.metadata_prepare_loading = false;
        self.metadata_direct_writing = None;
        self.metadata_write_loading = false;
        self.metadata_expanded_candidate = None;
        self.metadata_clear_form(cx);
        cx.notify();
    }

    pub(crate) fn metadata_pause_auto_write(&mut self, cx: &mut Context<Self>) {
        self.metadata_queue.auto_write_paused = !self.metadata_queue.auto_write_paused;
        if !self.metadata_queue.auto_write_paused {
            self.metadata_run_current_effects(cx);
        }
        cx.notify();
    }

    // -----------------------------------------------------------------------
    // Manejo de mensajes de fondo (llamado desde `SoniqApp::handle_message`)
    // -----------------------------------------------------------------------

    pub(crate) fn metadata_handle_analyzed(
        &mut self,
        path: PathBuf,
        origin: MetadataAnalysisOrigin,
        result: Result<soniq_metadata::AnalysisResult, String>,
        cx: &mut Context<Self>,
    ) {
        if origin == MetadataAnalysisOrigin::Prefetch
            && !self.metadata_prefetch_in_flight.contains(&path)
        {
            // Respuesta tardía de una cola cancelada/reiniciada: no tocar la
            // cola actual ni un `in_flight` de otra ruta.
            return;
        }
        let is_current = self
            .metadata_queue
            .current()
            .map(|entry| entry.file.path == path)
            .unwrap_or(false);
        let mut entry_name: Option<String> = None;
        let mut outcome: Option<(LogLevel, String)> = None;
        if let Some(entry) = self.metadata_queue.entry_mut_by_path(&path) {
            entry_name = Some(entry.file.name.clone());
            match result {
                Ok(analysis) => {
                    let candidate_count = analysis.matches.len();
                    entry.apply_analysis(&analysis);
                    if candidate_count == 0 {
                        outcome = Some((LogLevel::Warning, "sin candidatos".to_string()));
                    } else {
                        outcome = Some((
                            LogLevel::Info,
                            format!(
                                "{} candidato{}",
                                candidate_count,
                                if candidate_count == 1 { "" } else { "s" }
                            ),
                        ));
                    }
                }
                Err(error) => {
                    entry.status = QueueEntryStatus::Error;
                    entry.error = Some(error.clone());
                    outcome = Some((LogLevel::Error, format!("error: {error}")));
                }
            }
        }
        if origin == MetadataAnalysisOrigin::Prefetch {
            self.metadata_prefetch_in_flight.remove(&path);
        }
        if is_current {
            self.metadata_sync_form_inputs(cx);
        }
        if self.metadata_queue.is_active() && !self.metadata_queue.is_done() {
            if is_current {
                self.metadata_run_current_effects(cx);
            }
            self.metadata_schedule_prefetch(cx);
        }
        if let (Some(name), Some(outcome)) = (entry_name, outcome) {
            self.metadata_log_provider_search(&name, outcome);
        }
        cx.notify();
    }

    /// Añade a `Logs` una línea con el avance de la búsqueda en proveedores y
    /// el resultado de la canción que acaba de terminar.
    fn metadata_log_provider_search(&mut self, name: &str, outcome: (LogLevel, String)) {
        if !self.metadata_queue.is_active() {
            return;
        }
        let (base_level, detail) = outcome;
        if let Some(progress) = self.metadata_queue.provider_search_progress() {
            self.push_log(
                base_level,
                format!(
                    "{} · {} en curso · '{}': {}",
                    progress.label(),
                    progress.in_flight,
                    name,
                    detail
                ),
            );
        } else {
            let total = self.metadata_queue.len();
            let progress = ProviderSearchProgress {
                completed: total,
                total,
                in_flight: 0,
            };
            let level = if base_level == LogLevel::Info {
                LogLevel::Success
            } else {
                base_level
            };
            self.push_log(
                level,
                format!(
                    "{} · búsqueda completada · '{}': {}",
                    progress.label(),
                    name,
                    detail
                ),
            );
        }
    }

    pub(crate) fn metadata_handle_lyrics(
        &mut self,
        path: PathBuf,
        kind: MetadataLyricsKind,
        result: Result<Option<(String, String)>, String>,
        cx: &mut Context<Self>,
    ) {
        let is_current = self
            .metadata_queue
            .current()
            .map(|entry| entry.file.path == path)
            .unwrap_or(false);
        match kind {
            MetadataLyricsKind::AutoInitial => {
                if let Some(entry) = self.metadata_queue.entry_mut_by_path(&path) {
                    match result {
                        Ok(Some((lyrics, provider))) => {
                            entry.prepared_lyrics = Some(lyrics);
                            entry.prepared_lyrics_provider = Some(provider);
                            entry.auto_lyrics_status = AutoLyricsStatus::Found;
                        }
                        Ok(None) | Err(_) => {
                            entry.auto_lyrics_status = AutoLyricsStatus::NotFound;
                        }
                    }
                }
                if is_current {
                    self.metadata_run_current_effects(cx);
                }
            }
            MetadataLyricsKind::Refetch => {
                self.metadata_lyrics_loading = false;
                match result {
                    Ok(found) => {
                        let lyrics = found.as_ref().map(|(lyrics, _)| lyrics.clone());
                        let provider = found.map(|(_, provider)| provider);
                        if let Some(entry) = self.metadata_queue.entry_mut_by_path(&path) {
                            entry.lyrics = lyrics.clone();
                            entry.lyrics_provider = provider;
                            entry.lyrics_cleared = false;
                            if let Some(fields) = entry.fields.as_mut() {
                                fields.lyrics = lyrics.unwrap_or_default();
                            }
                        }
                        if is_current {
                            self.metadata_sync_form_inputs(cx);
                        }
                    }
                    Err(_) => {}
                }
            }
            // C6 (Y9): `ModalRefetch` lo consume `handle_message` (modal de
            // revisión); este handler nunca debe recibirlo.
            MetadataLyricsKind::ModalRefetch => {}
        }
        if kind == MetadataLyricsKind::AutoInitial
            && self.metadata_queue.is_active()
            && !self.metadata_queue.is_done()
        {
            self.metadata_schedule_prefetch(cx);
        }
        cx.notify();
    }

    pub(crate) fn metadata_handle_edit_prepared(
        &mut self,
        path: PathBuf,
        candidate_index: usize,
        result: Result<state::MetadataEditData, String>,
        cx: &mut Context<Self>,
    ) {
        let is_current = self
            .metadata_queue
            .current()
            .map(|entry| entry.file.path == path)
            .unwrap_or(false);
        self.metadata_prepare_loading = false;
        match result {
            Ok(edit_data) => {
                if let Some(entry) = self.metadata_queue.entry_mut_by_path(&path) {
                    entry.apply_prepared_edit(
                        candidate_index,
                        &edit_data.prepare,
                        edit_data.file_lyrics,
                    );
                }
            }
            Err(error) => {
                // Fallback (paridad YTDL): selección simple sin merge ni letras.
                let candidate = self
                    .metadata_queue
                    .entry_by_path(&path)
                    .and_then(|entry| entry.matches.get(candidate_index).cloned());
                if let Some(candidate) = candidate {
                    if let Some(entry) = self.metadata_queue.entry_mut_by_path(&path) {
                        entry.apply_prepared_fallback(candidate_index, &candidate);
                    }
                } else {
                    self.push_log(
                        LogLevel::Warning,
                        format!("No se pudo preparar candidato: {error}"),
                    );
                }
            }
        }
        if is_current {
            self.metadata_sync_form_inputs(cx);
        }
        cx.notify();
    }

    pub(crate) fn metadata_handle_write_done(
        &mut self,
        path: PathBuf,
        kind: MetadataWriteKind,
        result: Result<String, String>,
        cx: &mut Context<Self>,
    ) {
        match kind {
            MetadataWriteKind::Auto => {
                self.metadata_auto_writing = false;
                match result {
                    Ok(message) => {
                        self.push_log(LogLevel::Success, message);
                        self.metadata_handle_write_success(&path, cx);
                    }
                    Err(error) => {
                        self.metadata_auto_write_error = Some(error.clone());
                        self.push_log(LogLevel::Error, format!("Auto-write falló: {error}"));
                    }
                }
            }
            MetadataWriteKind::Direct => {
                self.metadata_direct_writing = None;
                match result {
                    Ok(message) => {
                        self.push_log(LogLevel::Success, message);
                        self.metadata_handle_write_success(&path, cx);
                    }
                    Err(error) => {
                        // YTDL ignora silenciosamente los errores de escritura directa.
                        self.push_log(LogLevel::Warning, format!("Escritura directa falló: {error}"));
                    }
                }
            }
            MetadataWriteKind::Form => {
                self.metadata_write_loading = false;
                match result {
                    Ok(message) => {
                        self.push_log(LogLevel::Success, message);
                        self.metadata_write_error = None;
                        self.metadata_handle_write_success(&path, cx);
                    }
                    Err(error) => {
                        self.metadata_write_error = Some(error.clone());
                        self.push_log(LogLevel::Error, format!("No se pudo escribir: {error}"));
                    }
                }
            }
        }
        cx.notify();
    }

    pub(crate) fn metadata_handle_auto_write_prepared(
        &mut self,
        path: PathBuf,
        candidate_index: usize,
        result: Result<soniq_metadata::PrepareResult, String>,
        cx: &mut Context<Self>,
    ) {
        match result {
            Ok(prepare) => {
                let merged = &prepare.matched;
                let complete = merged.has_cover()
                    && !merged.title.trim().is_empty()
                    && !merged.artist.trim().is_empty()
                    && !merged.album.trim().is_empty();
                if !complete {
                    let reason = format!(
                        "Auto-write: campos clave incompletos tras el merge; '{}' diferido al final.",
                        path.display()
                    );
                    self.metadata_auto_write_defer_current(&path, reason, cx);
                    return;
                }
                let entry = self.metadata_queue.entry_by_path(&path).cloned();
                let mut metadata = soniq_metadata::FinalMetadata::from_prepare(&prepare);
                let prepared_lyrics = entry
                    .as_ref()
                    .and_then(|entry| entry.prepared_lyrics.clone())
                    .filter(|text| !text.trim().is_empty());
                metadata.lyrics = prepared_lyrics.or(metadata.lyrics);
                let _ = candidate_index;
                state::spawn_metadata_write(
                    self.db_path.clone(),
                    path,
                    metadata,
                    MetadataWriteKind::Auto,
                    self.tx.clone(),
                );
            }
            Err(error) => {
                self.metadata_auto_writing = false;
                self.metadata_auto_write_error =
                    Some(format!("Auto-write falló, revisa manualmente: {error}"));
                self.push_log(LogLevel::Error, format!("Auto-write falló: {error}"));
            }
        }
        cx.notify();
    }

    pub(crate) fn metadata_handle_deezer(
        &mut self,
        path: PathBuf,
        candidate_index: usize,
        result: Result<(MatchCandidate, Option<String>), String>,
        cx: &mut Context<Self>,
    ) {
        self.metadata_deezer_loading = false;
        let is_current = self
            .metadata_queue
            .current()
            .map(|entry| entry.file.path == path)
            .unwrap_or(false);
        match result {
            Ok((enriched, warning)) => {
                if let Some(warning) = warning {
                    self.push_log(LogLevel::Warning, format!("Deezer: {warning}"));
                } else if let Some(entry) = self.metadata_queue.entry_mut_by_path(&path) {
                    entry.apply_deezer_details(candidate_index, &enriched);
                }
            }
            Err(error) => {
                self.push_log(LogLevel::Error, format!("Deezer: {error}"));
            }
        }
        if is_current {
            self.metadata_sync_form_inputs(cx);
        }
        cx.notify();
    }

    pub(crate) fn metadata_handle_spotify(
        &mut self,
        path: PathBuf,
        result: Result<MatchCandidate, String>,
        cx: &mut Context<Self>,
    ) {
        self.metadata_spotify_loading = false;
        let is_current = self
            .metadata_queue
            .current()
            .map(|entry| entry.file.path == path)
            .unwrap_or(false);
        match result {
            Ok(candidate) => {
                if let Some(entry) = self.metadata_queue.entry_mut_by_path(&path) {
                    entry.apply_spotify_candidate(candidate);
                }
                set_input(&self.metadata_spotify_input, String::new(), cx);
                if is_current {
                    self.metadata_sync_form_inputs(cx);
                }
            }
            Err(error) => {
                self.push_log(LogLevel::Error, format!("Spotify: {error}"));
            }
        }
        cx.notify();
    }

    pub(crate) fn metadata_handle_local_read(
        &mut self,
        path: PathBuf,
        result: Result<soniq_metadata::LocalMetadata, String>,
        cx: &mut Context<Self>,
    ) {
        if let Some(entry) = self.metadata_queue.entry_mut_by_path(&path) {
            match result {
                Ok(local) => {
                    let lyrics = if local.tags.lyrics.trim().is_empty() {
                        None
                    } else {
                        Some(local.tags.lyrics.clone())
                    };
                    if entry.manual_edit && entry.fields.is_none() {
                        entry.apply_manual_fields(MetadataFields::from_local(&local), lyrics);
                    } else {
                        entry.file_lyrics = lyrics;
                    }
                    // La portada embebida se muestra en el panel multimedia
                    // mientras el formulario no tenga una URL explícita.
                    entry.file_cover = local.cover.clone();
                }
                Err(_) => {
                    if entry.manual_edit && entry.fields.is_none() {
                        entry.apply_manual_fields(fallback_fields_for_path(&path), None);
                    }
                }
            }
        }
        let is_current = self
            .metadata_queue
            .current()
            .map(|entry| entry.file.path == path)
            .unwrap_or(false);
        if is_current {
            self.metadata_sync_form_inputs(cx);
        }
        cx.notify();
    }

    pub(crate) fn metadata_handle_order_applied(
        &mut self,
        result: Result<soniq_metadata::ApplyOrderResult, String>,
        cx: &mut Context<Self>,
    ) {
        self.metadata_order_applying = None;
        match result {
            Ok(order_result) => {
                let mut updated = 0usize;
                for stamped in &order_result.stamped {
                    for file in self.metadata_files.iter_mut() {
                        if file.path == stamped.path {
                            file.mtime_ms = stamped.mtime_ms;
                            updated += 1;
                        }
                    }
                    for entry in self.metadata_queue.entries.iter_mut() {
                        if entry.file.path == stamped.path {
                            entry.file.mtime_ms = stamped.mtime_ms;
                        }
                    }
                }
                self.push_log(
                    LogLevel::Success,
                    format!(
                        "Orden mtime aplicado a {}/{} pista(s) ({} actualizadas).",
                        order_result.applied, order_result.requested, updated
                    ),
                );
                if !order_result.errors.is_empty() {
                    self.push_log(
                        LogLevel::Warning,
                        format!(
                            "Errores al estampar {} archivo(s): {}",
                            order_result.errors.len(),
                            order_result.errors.join("; ")
                        ),
                    );
                }
            }
            Err(error) => {
                self.push_log(LogLevel::Error, error);
            }
        }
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

        // Seguridad en render: si la cola sigue activa pero no hay entrada
        // actual (p. ej. se saltó la última canción), se vuelve a la lista de
        // archivos en vez de quedar atrapado en "No hay entradas en la cola".
        if self.metadata_queue.is_active()
            && !self.metadata_queue.is_done()
            && self.metadata_queue.current().is_none()
        {
            self.metadata_back_to_files(cx);
        }

        let step = if self.metadata_queue.is_active() {
            if self.metadata_queue.is_done() {
                MetadataStep::Done
            } else {
                MetadataStep::Processing
            }
        } else {
            MetadataStep::Scan
        };

        // Sección superior scrolleable: tarjeta de carpeta, errores de
        // escaneo y estado vacío. La tarjeta de ARCHIVOS va fuera (hijo
        // directo acotado) para que su pie quede siempre visible abajo.
        let mut top = div()
            .id("metadata-top")
            .flex()
            .flex_col()
            .gap(px(12.0))
            .w_full()
            .flex_shrink_0()
            .overflow_y_scroll()
            .px(px(24.0))
            .pb(px(12.0));

        // Tarjeta de ARCHIVOS: hijo directo del root (acotado a la altura
        // disponible), con la lista scrolleable dentro y el pie fijo abajo.
        let mut list_card: Option<Div> = None;

        match step {
            MetadataStep::Scan => {
                // "Expandir lista" oculta la tarjeta de carpeta (M3U, recientes,
                // escaneo) para que la lista de archivos ocupe toda la pantalla.
                // Solo cuando HAY archivos: sin archivos la tarjeta debe verse
                // siempre, o el usuario queda sin forma de volver a escanear.
                if !self.metadata_expanded || self.metadata_files.is_empty() {
                    top = top.child(self.render_metadata_folder_card(cx));
                }
                if let Some(error) = &self.metadata_scan_error {
                    top = top.child(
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
                                    .child(error.clone()),
                            ),
                    );
                }
                if self.metadata_scan_loading {
                    top = top.child(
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
                                    .child("Escaneando carpeta…"),
                            ),
                    );
                } else if self.metadata_files.is_empty() {
                    top = top.child(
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
                                    .text_size(theme::ts(13.5))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(theme::text())
                                    .child("Escanea una carpeta de audio"),
                            )
                            .child(hint(
                                "Soporta .mp3, .m4a, .flac, .ogg, .wav, .wma y .aac. Luego elige candidatos y escribe tags.",
                            )),
                    );
                } else {
                    list_card = Some(self.render_metadata_list(cx));
                }
            }
            MetadataStep::Processing => {
                // La tarjeta de procesamiento es hijo directo del root (como la
                // de archivos) para que su pie de botones quede fijo abajo y
                // solo el contenido interno (candidatos/formulario) scrollee.
                list_card = Some(self.render_metadata_processing(cx));
            }
            MetadataStep::Done => {
                top = top.child(self.render_metadata_done(cx));
            }
        }

        // La sección superior se expande solo cuando no hay tarjeta de lista
        // (si la hay, la tarjeta ocupa el espacio restante con su pie fijo).
        // Con tarjeta de lista se limita su alto para garantizar espacio a la
        // lista y a su pie fijo; el excedente scrollea dentro de `top`.
        let top = if list_card.is_some() {
            top.flex_shrink_0().max_h(px(300.0))
        } else {
            top.flex_1()
        };

        let mut root = div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h(px(0.0))
            .w_full()
            .child(header)
            .child(top);
        if let Some(card) = list_card {
            // El envoltorio de la tarjeta debe ser una columna flex acotada
            // (`flex_1` + `min_h(0)`) para que la tarjeta interior, también
            // `flex_1`, ocupe el espacio restante y su pie quede fijo abajo.
            root = root.child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_h(px(0.0))
                    .w_full()
                    .px(px(24.0))
                    .pb(px(24.0))
                    .child(card),
            );
        }
        root.into_any_element()
    }

    fn render_metadata_folder_card(&mut self, cx: &mut Context<Self>) -> Div {
        let busy = self.metadata_scan_loading;
        let recent_folders = self.metadata_recent_folders.clone();
        let m3u_loaded = self.metadata_m3u_name.is_some() || !self.metadata_m3u_entries.is_empty();
        let m3u_summary = if m3u_loaded {
            let names = self.metadata_m3u_names().unwrap_or_default();
            let matched = metadata_queue::m3u_matched_count(&self.metadata_files, &names);
            format!(
                "M3U: {} ({} entradas · {} coincidencias)",
                self.metadata_m3u_name
                    .clone()
                    .unwrap_or_else(|| "cargado".to_string()),
                self.metadata_m3u_entries.len(),
                matched
            )
        } else {
            String::new()
        };

        let mut recent_row = div()
            .flex()
            .flex_row()
            .flex_wrap()
            .items_center()
            .gap(px(6.0));
        let has_recent = !recent_folders.is_empty();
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
                            .id(SharedString::from(format!("metadata-recent-folder-{index}")))
                            .cursor_pointer()
                            .text_size(theme::ts(10.0))
                            .text_color(theme::text_secondary())
                            .hover(|style| style.text_color(theme::text()))
                            .child(folder.clone())
                            .on_click(cx.listener(
                                move |this: &mut Self, _: &ClickEvent, _window, cx| {
                                    this.apply_metadata_recent_folder(
                                        folder_for_click.clone(),
                                        cx,
                                    );
                                },
                            )),
                    )
                    .child(icon_button(
                        format!("metadata-recent-folder-remove-{index}"),
                        icons::CLOSE,
                        false,
                        false,
                        cx.listener(move |this: &mut Self, _: &ClickEvent, _window, cx| {
                            this.remove_metadata_recent_folder(&folder_for_remove, cx);
                        }),
                    )),
            );
        }

        let mut card = div()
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
                        if busy { "Escaneando…" } else { "Escanear carpeta" },
                        Some(icons::SEARCH),
                        ButtonKind::Primary,
                        busy || self.metadata_folder_input.read(cx).value().trim().is_empty(),
                        cx.listener(|this: &mut Self, _: &ClickEvent, _window, cx| {
                            this.start_metadata_scan(cx);
                        }),
                    )),
            );
        if has_recent {
            card = card
                .child(section_label("CARPETAS RECIENTES"))
                .child(recent_row);
        }
        card = card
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
                            .min_w(px(180.0))
                            .child(self.metadata_m3u_input.clone()),
                    )
                    .child(button(
                        "metadata-load-m3u",
                        "Cargar M3U",
                        Some(icons::MUSIC),
                        ButtonKind::Secondary,
                        busy,
                        cx.listener(|this: &mut Self, _: &ClickEvent, _window, cx| {
                            this.metadata_load_m3u(cx);
                        }),
                    )),
            );
        if m3u_loaded {
            card = card.child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(6.0))
                    .p(px(8.0))
                    .rounded(px(theme::CONTROL_RADIUS))
                    .bg(theme::elevated())
                    .border_1()
                    .border_color(theme::border())
                    .child(svg_icon(icons::MUSIC, 13.0, theme::accent()))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.0))
                            .text_size(theme::ts(11.0))
                            .text_color(theme::text_secondary())
                            .truncate()
                            .child(m3u_summary),
                    )
                    .child(button(
                        "metadata-clear-m3u",
                        "Limpiar",
                        Some(icons::CLOSE),
                        ButtonKind::Ghost,
                        false,
                        cx.listener(|this: &mut Self, _: &ClickEvent, _window, cx| {
                            this.metadata_clear_m3u(cx);
                        }),
                    )),
            );
        }
        card
    }

    fn render_metadata_list(&mut self, cx: &mut Context<Self>) -> Div {
        let total = self.metadata_files.len();
        let ordered = self.metadata_ordered_indices();
        let page_size = (self.metadata_page_size.max(1)) as usize;
        let total_pages = if ordered.is_empty() {
            1
        } else {
            ordered.len().div_ceil(page_size)
        };
        let current_page = self.metadata_page.min(total_pages.saturating_sub(1));
        let start = current_page.saturating_mul(page_size);
        let end = (start + page_size).min(ordered.len());
        let visible: Vec<usize> = ordered[start..end].to_vec();
        let positions = metadata_queue::selection_positions(&self.metadata_ordered_selection);
        let some_selected = !self.metadata_selected.is_empty();
        let all_page_selected = !visible.is_empty()
            && visible
                .iter()
                .all(|index| self.metadata_selected.contains(index));
        let all_files_selected = !ordered.is_empty()
            && ordered.iter().all(|index| self.metadata_selected.contains(index));
        let ordered_len = ordered.len();
        let expanded = self.metadata_expanded;
        let reorder_enabled = self.metadata_reorder_enabled;
        let has_m3u = !self.metadata_m3u_entries.is_empty();
        let order_applying = self.metadata_order_applying;
        let applying_selection = order_applying == Some("selection");
        let applying_m3u = order_applying == Some("m3u");
        let selected_count = self.metadata_selected.len();
        let ordered_selection_count = self.metadata_ordered_selection.len();
        let query_value = self.metadata_query_input.read(cx).value().trim().to_string();

        // Cabecera compacta: expandir/contraer + reorden + resumen.
        let header_row = div()
            .w_full()
            .flex()
            .flex_row()
            .flex_wrap()
            .items_center()
            .justify_between()
            .gap(px(8.0))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(8.0))
                    .child(button(
                        "metadata-back-files",
                        "Atrás",
                        None,
                        ButtonKind::Ghost,
                        false,
                        cx.listener(|this: &mut Self, _: &ClickEvent, _window, cx| {
                            this.metadata_back_to_files(cx);
                        }),
                    ))
                    .child(
                        div()
                            .text_size(theme::ts(11.0))
                            .text_color(theme::text_secondary())
                            .truncate()
                            .child(format!(
                                "{total} archivo(s) en {}",
                                if self.metadata_scan_path.is_empty() {
                                    "la carpeta".to_string()
                                } else {
                                    self.metadata_scan_path.clone()
                                }
                            )),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(6.0))
                    .child(button(
                        "metadata-toggle-expanded",
                        if expanded {
                            "Contraer lista"
                        } else {
                            "Expandir lista"
                        },
                        None,
                        ButtonKind::Secondary,
                        false,
                        cx.listener(|this: &mut Self, _: &ClickEvent, _window, cx| {
                            this.metadata_toggle_expanded(cx);
                        }),
                    ))
                    .child(button(
                        "metadata-toggle-reorder",
                        if reorder_enabled {
                            "Reordenar: activado"
                        } else {
                            "Reordenar: desactivado"
                        },
                        None,
                        ButtonKind::Secondary,
                        false,
                        cx.listener(|this: &mut Self, _: &ClickEvent, _window, cx| {
                            this.metadata_toggle_reorder(cx);
                        }),
                    )),
            );

        let mut list = div()
            .w_full()
            .flex()
            .flex_col()
            .gap(px(8.0))
            // La lista es la parte flexible de la tarjeta: ocupa el espacio
            // restante para que el contenedor de filas (flex_1) scrollee y el
            // pie quede fijo abajo, en modo normal y expandido.
            .flex_1()
            .min_h(px(0.0))
            .child(header_row);

        // Búsqueda, orden y selección: siempre visibles, también con la lista
        // expandida (el usuario quiere conservar estos controles al expandir).
        {
            // Búsqueda local por nombre.
            let mut search_row = div()
                .w_full()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(8.0))
                .child(svg_icon(icons::SEARCH, 14.0, theme::text_disabled()))
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.0))
                        .child(self.metadata_query_input.clone()),
                );
            if !query_value.is_empty() {
                search_row = search_row.child(button(
                    "metadata-clear-query",
                    "Limpiar",
                    Some(icons::CLOSE),
                    ButtonKind::Ghost,
                    false,
                    cx.listener(|this: &mut Self, _: &ClickEvent, _window, cx| {
                        this.metadata_query_input
                            .update(cx, |input, cx| input.set_value(String::new(), cx));
                        this.metadata_query.clear();
                        this.metadata_page = 0;
                        this.metadata_display_order = None;
                        cx.notify();
                    }),
                ));
            }
            list = list.child(search_row);

            // Barra de orden con flechas y botón explícito asc/desc.
            let sort_button = |label: &'static str, sort_by: FileSortBy, active: bool| {
                let dir_suffix = if active {
                    match self.metadata_sort_dir {
                        SortDir::Asc => " ▲",
                        SortDir::Desc => " ▼",
                    }
                } else {
                    ""
                };
                button(
                    format!("metadata-sort-{sort_by:?}"),
                    format!("{label}{dir_suffix}"),
                    None,
                    if active {
                        ButtonKind::Tonal
                    } else {
                        ButtonKind::Ghost
                    },
                    false,
                    cx.listener(move |this: &mut Self, _: &ClickEvent, _window, cx| {
                        this.metadata_set_sort(sort_by, cx);
                    }),
                )
            };
            let mut sort_row = div()
                .flex()
                .flex_row()
                .flex_wrap()
                .items_center()
                .gap(px(6.0))
                .child(section_label("ORDENAR"))
                .child(sort_button(
                    "Nombre",
                    FileSortBy::Name,
                    self.metadata_sort_by == FileSortBy::Name,
                ))
                .child(sort_button(
                    "Fecha agregada",
                    FileSortBy::Added,
                    self.metadata_sort_by == FileSortBy::Added,
                ))
                .child(sort_button(
                    "Fecha modificada",
                    FileSortBy::Modified,
                    self.metadata_sort_by == FileSortBy::Modified,
                ))
                .child(sort_button(
                    "Tamaño",
                    FileSortBy::Size,
                    self.metadata_sort_by == FileSortBy::Size,
                ));
            sort_row = sort_row.child(sort_button(
                "M3U",
                FileSortBy::M3u,
                self.metadata_sort_by == FileSortBy::M3u,
            ));
            list = list.child(sort_row);

            // Seleccionar página / todo filtrado / limpiar.
            let mut selection_row = div()
                .flex()
                .flex_row()
                .flex_wrap()
                .items_center()
                .gap(px(8.0))
                .child(button(
                    "metadata-select-page",
                    if all_page_selected {
                        "Deseleccionar página"
                    } else {
                        "Seleccionar página"
                    },
                    None,
                    ButtonKind::Ghost,
                    visible.is_empty(),
                    {
                        let page_indices = visible.clone();
                        cx.listener(move |this: &mut Self, _: &ClickEvent, _window, cx| {
                            this.metadata_select_page(&page_indices, cx);
                        })
                    },
                ));
            if ordered_len > page_size {
                let all_indices = ordered.clone();
                selection_row = selection_row.child(button(
                    "metadata-select-all",
                    format!(
                        "{} ({})",
                        if all_files_selected {
                            "Deseleccionar todo"
                        } else {
                            "Seleccionar todo"
                        },
                        ordered_len
                    ),
                    None,
                    ButtonKind::Ghost,
                    false,
                    cx.listener(move |this: &mut Self, _: &ClickEvent, _window, cx| {
                        this.metadata_select_page(&all_indices, cx);
                    }),
                ));
            }
            if some_selected {
                selection_row = selection_row.child(button(
                    "metadata-clear-selection",
                    "Limpiar selección",
                    None,
                    ButtonKind::Ghost,
                    false,
                    cx.listener(|this: &mut Self, _: &ClickEvent, _window, cx| {
                        this.metadata_deselect_all(cx);
                    }),
                ));
            }
            if some_selected {
                selection_row = selection_row.child(
                    div()
                        .text_size(theme::ts(10.5))
                        .text_color(theme::text_secondary())
                        .child(format!("{selected_count} seleccionado(s)")),
                );
            }
            list = list.child(selection_row);
        }

        // Filas.
        let mut rows: Vec<AnyElement> = Vec::with_capacity(visible.len());
        for &file_index in &visible {
            let Some(file) = self.metadata_files.get(file_index) else {
                continue;
            };
            let selected = self.metadata_selected.contains(&file_index);
            let position = positions.get(&file_index).copied();
            let is_drop_target = reorder_enabled
                && self.metadata_reorder_over == Some(
                    self.metadata_visible_position(file_index).unwrap_or(usize::MAX),
                );
            rows.push(
                div()
                    .id(SharedString::from(format!("metadata-file-{file_index}")))
                    .w_full()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(10.0))
                    .p(if expanded { px(12.0) } else { px(9.0) })
                    .rounded(px(theme::CONTROL_RADIUS))
                    .border_1()
                    .border_color(if is_drop_target {
                        theme::accent()
                    } else if selected {
                        theme::accent().opacity(0.55)
                    } else {
                        theme::border()
                    })
                    .bg(if is_drop_target {
                        theme::accent().opacity(0.12)
                    } else if selected {
                        theme::accent_soft()
                    } else {
                        theme::surface()
                    })
                    .cursor_pointer()
                    .hover(|style| style.border_color(theme::accent().opacity(0.35)))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this: &mut Self, event: &MouseDownEvent, _window, cx| {
                            this.metadata_begin_drag_select(
                                file_index,
                                Some(f32::from(event.position.y)),
                                cx,
                            );
                        }),
                    )
                    .on_mouse_move(cx.listener(
                        move |this: &mut Self, event: &MouseMoveEvent, _window, cx| {
                            this.metadata_drag_mouse_y = Some(f32::from(event.position.y));
                            this.metadata_drag_over(file_index, cx);
                            this.metadata_autoscroll_from_cursor(cx);
                        },
                    ))
                    .on_mouse_up(
                        MouseButton::Left,
                        cx.listener(|this: &mut Self, _: &MouseUpEvent, _window, cx| {
                            this.metadata_end_drag(cx);
                        }),
                    )
                    .on_mouse_up_out(
                        MouseButton::Left,
                        cx.listener(|this: &mut Self, _: &MouseUpEvent, _window, cx| {
                            this.metadata_end_drag(cx);
                        }),
                    )
                    .when_some(position, |el, position| {
                        el.child(
                            div()
                                .flex_shrink_0()
                                .size(px(20.0))
                                .flex()
                                .items_center()
                                .justify_center()
                                .rounded(px(10.0))
                                .bg(theme::accent())
                                .text_size(theme::ts(10.0))
                                .font_weight(FontWeight::BOLD)
                                .text_color(theme::bg())
                                .child(format!("#{position}")),
                        )
                    })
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
                            .bg(if selected { theme::accent() } else { theme::bg() })
                            .flex()
                            .items_center()
                            .justify_center()
                            .when(selected, |el| {
                                el.child(svg_icon(icons::CHECK, 11.0, theme::bg()))
                            }),
                    )
                    .child(thumbnail(
                        file_cover_hint(&self.metadata_queue, &file.path).as_deref(),
                        32.0,
                    ))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.0))
                            .text_size(theme::ts(12.0))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme::text())
                            .truncate()
                            .child(file.name.clone()),
                    )
                    .child(
                        div()
                            .flex_shrink_0()
                            .text_size(theme::ts(10.5))
                            .text_color(theme::text_secondary())
                            .whitespace_nowrap()
                            .child(format_file_size(file.size_bytes)),
                    )
                    .child(
                        div()
                            .flex_shrink_0()
                            .text_size(theme::ts(10.5))
                            .text_color(theme::text_secondary())
                            .whitespace_nowrap()
                            .child(format_list_date(file.mtime_ms)),
                    )
                    .into_any_element(),
            );
        }

        if visible.is_empty() && !self.metadata_files.is_empty() {
            list = list.child(hint(format!(
                "No hay archivos que coincidan con la búsqueda «{}».",
                query_value
            )));
        } else {
            // Contenedor scrolleable de las filas: ocupa el espacio restante
            // (`flex_1` + `min_h(0)`) y scrollea por su cuenta; así el pie
            // queda fijo abajo. También rastrea la posición Y del cursor para
            // el auto-scroll continuo al arrastrar cerca de los bordes.
            let rows_container = div()
                .id("metadata-file-rows")
                .flex()
                .flex_col()
                .gap(px(4.0))
                .children(rows)
                .flex_1()
                .min_h(px(0.0))
                .overflow_y_scroll()
                .track_scroll(&self.metadata_list_scroll)
                .on_mouse_move(cx.listener(
                    |this: &mut Self, event: &MouseMoveEvent, _window, cx| {
                        this.metadata_drag_mouse_y = Some(f32::from(event.position.y));
                        this.metadata_autoscroll_from_cursor(cx);
                    },
                ));
            list = list.child(rows_container);
        }

        // Pie fijo: resumen + paginación + acciones. Se mantiene siempre visible
        // (no desaparece bajo la lista: la lista se recorta y solo el pie queda
        // al final). El scroll de la lista se limita a su propio área.
        let mut footer = div()
            .w_full()
            .flex()
            .flex_col()
            .gap(px(8.0))
            .pt(px(2.0))
            .child(
                div()
                    .w_full()
                    .flex()
                    .flex_row()
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .gap(px(8.0))
                    .child(
                        div()
                            .text_size(theme::ts(10.5))
                            .text_color(theme::text_disabled())
                            .child(if ordered.is_empty() {
                                format!("0 de {total}")
                            } else {
                                format!("Mostrando {}–{} de {}", start + 1, end, ordered.len())
                            }),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(8.0))
                            .when(total_pages > 1, |el| {
                                el.child(button(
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
                                        .text_size(theme::ts(10.5))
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
                                ))
                            })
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
                            )),
                    ),
            );

        // Barra de acciones: procesar selección + aplicar orden (selección / M3U).
        let mut actions = div()
            .w_full()
            .flex()
            .flex_row()
            .flex_wrap()
            .items_center()
            .gap(px(8.0))
            .child(button(
                "metadata-start-queue",
                if some_selected {
                    format!("Procesar {selected_count} archivo(s)")
                } else {
                    "Selecciona archivos para procesar".to_string()
                },
                Some(icons::PLAY),
                ButtonKind::Primary,
                !some_selected,
                cx.listener(|this: &mut Self, _: &ClickEvent, _window, cx| {
                    this.metadata_start_queue(cx);
                }),
            ))
            .child(button(
                "metadata-apply-order",
                if applying_selection {
                    "Aplicando…".to_string()
                } else {
                    format!("Aplicar orden ({ordered_selection_count})")
                },
                Some(icons::SYNC),
                ButtonKind::Secondary,
                ordered_selection_count == 0 || order_applying.is_some(),
                cx.listener(|this: &mut Self, _: &ClickEvent, _window, cx| {
                    this.metadata_apply_order_selection(cx);
                }),
            ));
        if has_m3u {
            actions = actions.child(button(
                "metadata-apply-m3u",
                if applying_m3u {
                    "Aplicando M3U…".to_string()
                } else {
                    "Aplicar orden M3U".to_string()
                },
                Some(icons::SYNC),
                ButtonKind::Secondary,
                self.metadata_files.is_empty() || order_applying.is_some(),
                cx.listener(|this: &mut Self, _: &ClickEvent, _window, cx| {
                    this.metadata_apply_m3u_order(cx);
                }),
            ));
        }
        if order_applying.is_some() {
            actions = actions.child(
                div()
                    .text_size(theme::ts(10.5))
                    .text_color(theme::text_secondary())
                    .child("Aplicando orden mtime…"),
            );
        }
        footer = footer.child(actions);

        // Tarjeta: cabecera + herramientas, lista scrolleable y pie fijo.
        // La tarjeta es una columna flex acotada a la altura disponible: la
        // lista (`list`) es la parte flexible (`flex_1` + `min_h(0)`), de modo
        // que el pie (resumen + paginación + acciones) queda SIEMPRE visible
        // abajo sin importar cuántas filas haya.
        let card = div()
            .w_full()
            .flex()
            .flex_col()
            .gap(px(8.0))
            .p(px(14.0))
            .rounded(px(theme::CONTAINER_RADIUS))
            .bg(theme::surface())
            .border_1()
            .border_color(theme::border())
            .flex_1()
            .min_h(px(0.0))
            .child(section_label(&format!("ARCHIVOS ({total})")))
            .child(list)
            .child(footer);
        card.into()
    }

    fn render_metadata_done(&mut self, cx: &mut Context<Self>) -> Div {
        let completed = self.metadata_queue.completed_count();
        let total = self.metadata_queue.len();
        div()
            .w_full()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap(px(10.0))
            .py(px(64.0))
            .child(svg_icon(icons::CHECK, 32.0, theme::positive()))
            .child(
                div()
                    .text_size(theme::ts(14.0))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(theme::text())
                    .child("Todo procesado"),
            )
            .child(hint(format!(
                "{completed} de {total} archivo(s) completados u omitidos."
            )))
            .child(button(
                "metadata-back-to-files",
                "Volver a archivos",
                Some(icons::FOLDER),
                ButtonKind::Secondary,
                false,
                cx.listener(|this: &mut Self, _: &ClickEvent, _window, cx| {
                    this.metadata_back_to_files(cx);
                }),
            ))
    }

    fn render_metadata_processing(&mut self, cx: &mut Context<Self>) -> Div {
        let total = self.metadata_queue.len();
        let index = self.metadata_queue.current_index;
        let current = self.metadata_queue.current().cloned();
        let auto_write_enabled = self.metadata_settings.auto_write_enabled;
        let auto_write_paused = self.metadata_queue.auto_write_paused;
        let threshold = self.metadata_settings.auto_write_threshold;
        let auto_writing = self.metadata_auto_writing;
        let auto_write_error = self.metadata_auto_write_error.clone();

        let mut card = div()
            .w_full()
            .flex()
            .flex_col()
            .gap(px(12.0))
            .flex_1()
            .min_h(px(0.0));

        let Some(entry) = current else {
            return card.child(hint("No hay entradas en la cola."));
        };

        // Cabecera con progreso y volver a archivos.
        let progress = if total > 0 {
            ((index + 1) as f32 / total as f32 * 100.0).clamp(0.0, 100.0)
        } else {
            0.0
        };
        let editing = entry.selected_index.is_some();

        // --- Cabecera de la canción (tarjeta propia) ---
        let mut header = div()
            .w_full()
            .flex()
            .flex_col()
            .gap(px(10.0))
            .p(px(14.0))
            .rounded(px(theme::CONTAINER_RADIUS))
            .bg(theme::surface())
            .border_1()
            .border_color(theme::border())
            .flex_shrink_0();
        // Cabecera limpia: contador + estado, nombre del archivo y acciones.
        // La única línea visual es la barra de progreso real.


        let song_title = div()
            .flex()
            .flex_col()
            .gap(px(4.0))
            .flex_1()
            .min_w(px(260.0))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(8.0))
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .h(px(24.0))
                            .px(px(9.0))
                            .rounded(px(999.0))
                            .bg(theme::elevated())
                            .border_1()
                            .border_color(theme::border())
                            .text_size(theme::ts(10.5))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme::text_secondary())
                            .whitespace_nowrap()
                            .child(format!("Canción {} de {}", index + 1, total)),
                    )
                    .child(badge(entry.status.label(), status_tone(entry.status))),
            )
            .child(
                div()
                    .text_size(theme::ts(14.5))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme::text())
                    .truncate()
                    .child(entry.file.name.clone()),
            );

        let right_actions = div()
            .flex()
            .flex_row()
            .flex_wrap()
            .items_center()
            .gap(px(8.0))
            .flex_shrink_0()
            .child(button(
                "metadata-pause-auto-write",
                if auto_write_paused {
                    "Reanudar auto-write"
                } else {
                    "Pausar auto-write"
                },
                Some(if auto_write_paused {
                    icons::PLAY
                } else {
                    icons::PAUSE
                }),
                if auto_write_paused {
                    ButtonKind::Primary
                } else {
                    ButtonKind::Secondary
                },
                false,
                cx.listener(|this: &mut Self, _: &ClickEvent, _window, cx| {
                    this.metadata_pause_auto_write(cx);
                }),
            ))
            .child(button(
                "metadata-cancel-current",
                "Cancelar",
                Some(icons::CLOSE),
                ButtonKind::Ghost,
                false,
                cx.listener(|this: &mut Self, _: &ClickEvent, _window, cx| {
                    this.metadata_cancel_current(cx);
                }),
            ))
            .child(button(
                "metadata-back-to-files-top",
                "Volver a archivos",
                None,
                ButtonKind::Ghost,
                false,
                cx.listener(|this: &mut Self, _: &ClickEvent, _window, cx| {
                    this.metadata_back_to_files(cx);
                }),
            ));

        header = header.child(
            div()
                .flex()
                .flex_row()
                .items_start()
                .justify_between()
                .gap(px(12.0))
                .flex_wrap()
                .child(song_title)
                .child(right_actions),
        );

        let progress_bar = div()
            .w_full()
            .h(px(3.0))
            .rounded(px(2.0))
            .bg(theme::elevated())
            .child(
                div()
                    .h_full()
                    .w(gpui::relative(progress / 100.0))
                    .rounded(px(2.0))
                    .bg(theme::accent()),
            );
        header = header.child(progress_bar);

        let mut info_row = div()
            .w_full()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(8.0))
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.0))
                    .text_size(theme::ts(10.5))
                    .text_color(theme::text_secondary())
                    .whitespace_normal()
                    .child(if auto_write_paused {
                        "Auto-write pausado — los candidatos sobre el umbral esperan tu revisión."
                            .to_string()
                    } else if auto_write_enabled {
                        format!(
                            "Auto-write activo — mejor candidato > {}% con portada, título, artista y álbum.",
                            threshold
                        )
                    } else {
                        "Auto-write desactivado en Ajustes — elige candidato manualmente."
                            .to_string()
                    }),
            );
        if auto_writing {
            info_row = info_row.child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(6.0))
                    .flex_shrink_0()
                    .child(svg_icon(icons::SYNC, 13.0, theme::accent()))
                    .child(
                        div()
                            .text_size(theme::ts(11.0))
                            .text_color(theme::accent())
                            .child("Escribiendo…"),
                    ),
            );
        }
        header = header.child(info_row);
        if let Some(error) = auto_write_error {
            header = header.child(
                div()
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
                            .text_size(theme::ts(11.0))
                            .text_color(theme::warning())
                            .whitespace_normal()
                            .child(error),
                    ),
            );
        }
        card = card.child(header);

        // Aviso de letras a ancho completo y error de escritura en edición.
        if editing {
            if let Some(banner) = self.render_metadata_lyrics_banner(&entry, cx) {
                card = card.child(banner);
            }
            if let Some(error) = self.metadata_write_error.clone() {
                card = card.child(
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
                        .flex_shrink_0()
                        .child(svg_icon(icons::ALERT, 13.0, theme::error()))
                        .child(
                            div()
                                .text_size(theme::ts(11.0))
                                .text_color(theme::error())
                                .whitespace_normal()
                                .child(error),
                        ),
                );
            }
        }

        let analyzing = entry.status == QueueEntryStatus::Analyzing && entry.matches.is_empty();
        let no_matches = entry.matches.is_empty() && entry.selected_index.is_none();

        if editing {
            // Dos columnas que llenan el alto disponible: multimedia a la
            // izquierda y editor a la derecha (con las letras scrolleando
            // dentro de su panel).
            card = card.child(self.render_metadata_form(&entry, cx));
        } else {
            // Lista de candidatos / estados de carga en una tarjeta propia.
            let mut list_card = div()
                .w_full()
                .flex()
                .flex_col()
                .gap(px(10.0))
                .p(px(14.0))
                .flex_1()
                .min_h(px(0.0))
                .rounded(px(theme::CONTAINER_RADIUS))
                .bg(theme::surface())
                .border_1()
                .border_color(theme::border());
            let mut body = div()
                .id("metadata-processing-body")
                .w_full()
                .flex()
                .flex_col()
                .gap(px(10.0))
                .flex_1()
                .min_h(px(0.0))
                .overflow_y_scroll();
            if analyzing {
                body = body.child(
                    div()
                        .w_full()
                        .flex()
                        .flex_col()
                        .items_center()
                        .gap(px(8.0))
                        .py(px(32.0))
                        .child(svg_icon(icons::SYNC, 22.0, theme::accent()))
                        .child(
                            div()
                                .text_size(theme::ts(12.0))
                                .text_color(theme::text_secondary())
                                .child("Buscando candidatos en Deezer y Spotify…"),
                        ),
                );
            } else if no_matches {
                body = body.child(
                    div()
                        .w_full()
                        .flex()
                        .flex_col()
                        .items_center()
                        .gap(px(6.0))
                        .py(px(24.0))
                        .child(svg_icon(icons::MUSIC, 22.0, theme::text_disabled()))
                        .child(
                            div()
                                .text_size(theme::ts(12.0))
                                .text_color(theme::text_secondary())
                                .child("No se encontraron candidatos"),
                        )
                        .when_some(entry.error.clone(), |el, error| el.child(hint(error))),
                );
                body = body.child(self.render_select_none_and_spotify(cx, true));
            } else {
                body = body.child(self.render_metadata_candidates(&entry, cx));
                body = body.child(self.render_select_none_and_spotify(cx, false));
            }
            list_card = list_card.child(body);
            card = card.child(list_card);
        }

        // Barra de acciones flotante y centrada en la parte inferior.
        let footer = self.render_processing_footer_buttons(&entry, cx, editing);
        card = card.child(footer);
        card
    }

    fn render_select_none_and_spotify(&mut self, cx: &mut Context<Self>, no_matches: bool) -> Div {
        let spotify_value = self.metadata_spotify_input.read(cx).value().trim().to_string();
        let spotify_loading = self.metadata_spotify_loading;
        let mut row = div()
            .w_full()
            .flex()
            .flex_row()
            .flex_wrap()
            .items_center()
            .gap(px(8.0))
            .child(
                div()
                    .flex_1()
                    .min_w(px(220.0))
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(6.0))
                    .child(svg_icon(icons::SEARCH, 13.0, theme::text_disabled()))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.0))
                            .child(self.metadata_spotify_input.clone()),
                    )
                    .child(button(
                        "metadata-spotify",
                        if spotify_loading {
                            "Buscando…"
                        } else {
                            "Buscar Spotify"
                        },
                        None,
                        ButtonKind::Secondary,
                        spotify_value.is_empty() || spotify_loading,
                        cx.listener(|this: &mut Self, _: &ClickEvent, _window, cx| {
                            this.metadata_spotify_lookup(cx);
                        }),
                    )),
            );
        row = row.child(button(
            "metadata-select-none",
            "Ninguno – editar manualmente",
            None,
            ButtonKind::Secondary,
            !no_matches && self.metadata_prepare_loading,
            cx.listener(|this: &mut Self, _: &ClickEvent, _window, cx| {
                this.metadata_select_none(cx);
            }),
        ));
        row
    }

    fn render_processing_footer_buttons(
        &mut self,
        _entry: &MetadataQueueEntry,
        cx: &mut Context<Self>,
        editing_form: bool,
    ) -> Div {
        let can_go_back = self.metadata_queue.current_index > 0;
        let is_last = self.metadata_queue.current_index + 1 >= self.metadata_queue.len();
        let writing = self.metadata_write_loading;
        let busy = writing || self.metadata_direct_writing.is_some();
        let mut row = div()
            .w_full()
            .flex()
            .flex_row()
            .flex_wrap()
            .items_center()
            .justify_center()
            .gap(px(8.0))
            .p(px(8.0))
            .rounded(px(theme::CONTAINER_RADIUS))
            .bg(theme::elevated())
            .border_1()
            .border_color(theme::border())
            .flex_shrink_0();
        if can_go_back {
            row = row.child(button(
                "metadata-go-back",
                "Anterior",
                None,
                ButtonKind::Ghost,
                busy,
                cx.listener(|this: &mut Self, _: &ClickEvent, _window, cx| {
                    this.metadata_go_back(cx);
                }),
            ));
        }
        if editing_form {
            row = row.child(button(
                "metadata-write-and-next",
                if writing {
                    "Escribiendo…".to_string()
                } else if is_last {
                    "Escribir metadatos".to_string()
                } else {
                    "Escribir y siguiente".to_string()
                },
                Some(icons::APPROVE),
                ButtonKind::Primary,
                busy,
                cx.listener(|this: &mut Self, _: &ClickEvent, _window, cx| {
                    this.start_metadata_write_current(cx);
                }),
            ));
        }
        row = row.child(button(
            "metadata-skip",
            "Saltar",
            None,
            ButtonKind::Ghost,
            busy,
            cx.listener(|this: &mut Self, _: &ClickEvent, _window, cx| {
                this.metadata_skip_current(cx);
            }),
        ));
        row
    }

    fn render_metadata_candidates(
        &mut self,
        entry: &MetadataQueueEntry,
        cx: &mut Context<Self>,
    ) -> Div {
        let mut card = div()
            .w_full()
            .flex()
            .flex_col()
            .gap(px(8.0))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(8.0))
                    .child(section_label("SELECCIONA UN CANDIDATO"))
                    .when(self.metadata_prepare_loading, |el| {
                        el.child(
                            div()
                                .text_size(theme::ts(10.5))
                                .text_color(theme::accent())
                                .child("Preparando edición…"),
                        )
                    }),
            );
        if entry.matches.is_empty() {
            card = card.child(hint(
                "No se encontraron candidatos. Usa «Ninguno – editar manualmente» o busca por ID/URL de Spotify.",
            ));
            return card;
        }
        let best = metadata_queue::best_candidate_index(&entry.matches, entry.selected_index);
        let expanded_index = self.metadata_expanded_candidate;
        let busy = self.metadata_prepare_loading || self.metadata_direct_writing.is_some();
        let mut rows: Vec<AnyElement> = Vec::with_capacity(entry.matches.len());
        for (index, candidate) in entry.matches.iter().enumerate() {
            let is_best = best == Some(index);
            let is_expanded = expanded_index == Some(index);
            let is_direct_writing = self.metadata_direct_writing == Some(index);
            let score_pct = candidate.confidence_or_zero() * 100.0;
            let provider = provider_label(candidate.source.as_str());
            let cover = candidate.cover_url.as_deref();
            let mut meta = div()
                .flex()
                .flex_row()
                .flex_wrap()
                .items_center()
                .gap(px(6.0))
                .child(badge(provider, Tone::Neutral))
                .child(
                    div()
                        .text_size(theme::ts(11.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(if is_best {
                            theme::positive()
                        } else {
                            theme::text_secondary()
                        })
                        .child(format!("{:.0}%", score_pct)),
                );
            if is_best {
                meta = meta.child(badge("Mejor", Tone::Success));
                match entry.auto_lyrics_status {
                    AutoLyricsStatus::Loading => {
                        meta = meta.child(badge("Letras: buscando…", Tone::Warning));
                    }
                    AutoLyricsStatus::Found => {
                        let label = entry
                            .prepared_lyrics_provider
                            .clone()
                            .map(|provider| format!("Letras: {provider}"))
                            .unwrap_or_else(|| "Letras: listas".to_string());
                        meta = meta.child(badge(label, Tone::Success));
                    }
                    AutoLyricsStatus::NotFound => {
                        meta = meta.child(badge("Sin letras", Tone::Neutral));
                    }
                    AutoLyricsStatus::Idle => {}
                }
            }
            if candidate.duration_ms > 0 {
                meta = meta.child(
                    div()
                        .text_size(theme::ts(10.5))
                        .text_color(theme::text_secondary())
                        .child(crate::format_minutes_seconds(candidate.duration_ms)),
                );
            }
            meta = meta.child(div().flex_1());
            meta = meta.child(button(
                format!("metadata-candidate-expand-{index}"),
                if is_expanded { "Ocultar" } else { "Detalles" },
                Some(if is_expanded {
                    icons::CHEVRON_UP
                } else {
                    icons::CHEVRON_DOWN
                }),
                ButtonKind::Ghost,
                false,
                cx.listener(move |this: &mut Self, _: &ClickEvent, _window, cx| {
                    this.metadata_stack_controls_from_candidates(index, cx);
                }),
            ));

            let mut details_text = format!("{} — {}", candidate.artist, candidate.title);
            if !candidate.album.is_empty() {
                details_text.push_str(&format!(" · {}", candidate.album));
            }
            if let Some(year) = candidate.year {
                details_text.push_str(&format!(" · {year}"));
            }
            let mut row = div()
                .id(SharedString::from(format!("metadata-candidate-{index}")))
                .w_full()
                .flex()
                .flex_col()
                .gap(px(6.0))
                .p(px(10.0))
                .rounded(px(theme::CONTROL_RADIUS))
                .bg(if is_best {
                    theme::positive().opacity(0.08)
                } else {
                    theme::bg()
                })
                .border_1()
                .border_color(if is_best {
                    theme::positive().opacity(0.45)
                } else {
                    theme::border()
                })
                .child(meta)
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(8.0))
                        .child(thumbnail(cover, 44.0))
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.0))
                                .text_size(theme::ts(11.5))
                                .text_color(theme::text())
                                .whitespace_normal()
                                .child(details_text),
                        )
                        .when_some(
                            cover.and_then(crate::download_ui::cover_resolution),
                            |row, resolution| {
                                row.child(
                                    div()
                                        .flex_shrink_0()
                                        .text_size(theme::ts(10.0))
                                        .text_color(theme::text_secondary())
                                        .child(format!("{resolution} px")),
                                )
                            },
                        ),
                );
            if is_expanded {
                let mut detail_rows: Vec<(&str, String)> = Vec::new();
                if let Some(value) = candidate.album_artist.as_ref().filter(|v| !v.trim().is_empty()) {
                    detail_rows.push(("Álbum artista", value.clone()));
                }
                if let Some(value) = candidate.genre.as_ref().filter(|v| !v.trim().is_empty()) {
                    detail_rows.push(("Género", value.clone()));
                }
                if let Some(value) = candidate.track_number {
                    detail_rows.push(("Track", value.to_string()));
                }
                if let Some(value) = candidate.disc_number {
                    detail_rows.push(("Disc", value.to_string()));
                }
                if let Some(value) = candidate.isrc.as_ref().filter(|v| !v.trim().is_empty()) {
                    detail_rows.push(("ISRC", value.clone()));
                }
                if let Some(value) = candidate.composer.as_ref().filter(|v| !v.trim().is_empty()) {
                    detail_rows.push(("Compositor", value.clone()));
                }
                if let Some(value) = candidate.source_id.as_ref().filter(|v| !v.trim().is_empty()) {
                    detail_rows.push(("ID", value.clone()));
                }
                if let Some(value) = candidate.cover_url.as_ref().filter(|v| !v.trim().is_empty()) {
                    detail_rows.push(("Portada", value.clone()));
                }
                if !detail_rows.is_empty() {
                    let mut grid = div()
                        .flex()
                        .flex_row()
                        .flex_wrap()
                        .gap(px(10.0));
                    for (label, value) in detail_rows {
                        grid = grid.child(
                            div()
                                .flex()
                                .flex_col()
                                .gap(px(1.0))
                                .child(inspector_label(label))
                                .child(
                                    div()
                                        .text_size(theme::ts(10.5))
                                        .text_color(theme::text_secondary())
                                        .whitespace_normal()
                                        .child(value),
                                ),
                        );
                    }
                    row = row.child(grid);
                }
            }
            let mut buttons = div().flex().flex_row().items_center().gap(px(6.0));
            buttons = buttons.child(button(
                format!("metadata-write-{index}"),
                if is_direct_writing {
                    "Escribiendo…"
                } else {
                    "Escribir"
                },
                Some(icons::APPROVE),
                ButtonKind::Secondary,
                busy,
                cx.listener(move |this: &mut Self, _: &ClickEvent, _window, cx| {
                    this.metadata_direct_write(index, cx);
                }),
            ));
            buttons = buttons.child(button(
                format!("metadata-edit-{index}"),
                "Editar",
                None,
                ButtonKind::Primary,
                busy,
                cx.listener(move |this: &mut Self, _: &ClickEvent, _window, cx| {
                    this.start_metadata_prepare_edit(index, cx);
                }),
            ));
            row = row.child(buttons);
            rows.push(row.into_any_element());
        }
        card.child(div().flex().flex_col().gap(px(6.0)).children(rows))
    }

    /// Aviso de letras de la pista (cargando / encontradas / no encontradas),
    /// a ancho completo sobre las columnas del editor.
    fn render_metadata_lyrics_banner(
        &mut self,
        entry: &MetadataQueueEntry,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        let lyrics_found = entry.lyrics_found();
        let busy = self.metadata_write_loading || self.metadata_direct_writing.is_some();
        let refetch_disabled = busy || self.metadata_lyrics_loading;
        match entry.auto_lyrics_status {
            AutoLyricsStatus::Loading => Some(
                div()
                    .w_full()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(6.0))
                    .p(px(10.0))
                    .rounded(px(theme::CONTROL_RADIUS))
                    .bg(theme::elevated())
                    .border_1()
                    .border_color(theme::border())
                    .flex_shrink_0()
                    .child(svg_icon(icons::SYNC, 14.0, theme::accent()))
                    .child(
                        div()
                            .text_size(theme::ts(11.0))
                            .text_color(theme::text_secondary())
                            .child("Buscando letras sincronizadas…"),
                    ),
            ),
            AutoLyricsStatus::Found => Some(
                div()
                    .w_full()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(6.0))
                    .p(px(10.0))
                    .rounded(px(theme::CONTROL_RADIUS))
                    .bg(theme::positive().opacity(0.10))
                    .border_1()
                    .border_color(theme::positive().opacity(0.30))
                    .flex_shrink_0()
                    .child(svg_icon(icons::CHECK, 14.0, theme::positive()))
                    .child(
                        div()
                            .text_size(theme::ts(11.0))
                            .text_color(theme::positive())
                            .child("Letras encontradas y cargadas"),
                    )
                    .when_some(
                        entry
                            .prepared_lyrics_provider
                            .clone()
                            .or_else(|| entry.lyrics_provider.clone()),
                        |el, provider| el.child(badge(provider, Tone::Success)),
                    ),
            ),
            AutoLyricsStatus::NotFound => Some(
                div()
                    .w_full()
                    .flex()
                    .flex_row()
                    .flex_wrap()
                    .items_center()
                    .gap(px(8.0))
                    .p(px(10.0))
                    .rounded(px(theme::CONTROL_RADIUS))
                    .bg(theme::warning().opacity(0.10))
                    .border_1()
                    .border_color(theme::warning().opacity(0.30))
                    .flex_shrink_0()
                    .child(svg_icon(icons::ALERT, 14.0, theme::warning()))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(180.0))
                            .text_size(theme::ts(11.0))
                            .text_color(theme::warning())
                            .whitespace_normal()
                            .child(if lyrics_found {
                                "Letras encontradas manualmente"
                            } else {
                                "No se encontraron letras para esta pista"
                            }),
                    )
                    .when(entry.selected_candidate().is_some(), |el| {
                        el.child(button(
                            "metadata-lyrics-banner",
                            if self.metadata_lyrics_loading {
                                "Buscando letras…"
                            } else {
                                "Re-consultar letras"
                            },
                            Some(icons::MUSIC),
                            ButtonKind::Ghost,
                            refetch_disabled,
                            cx.listener(|this: &mut Self, _: &ClickEvent, _window, cx| {
                                this.metadata_refetch_lyrics(cx);
                            }),
                        ))
                    }),
            ),
            AutoLyricsStatus::Idle => None,
        }
    }

    fn render_metadata_form(
        &mut self,
        entry: &MetadataQueueEntry,
        cx: &mut Context<Self>,
    ) -> Div {
        let baseline = entry.fields.clone().unwrap_or_default();
        let current = self.metadata_pull_form_fields(cx);
        let trimmed = |value: &str| value.trim().to_string();
        let field_modified = |now: &str, base: &str| now.trim() != base.trim();

        let completed = [
            &current.title,
            &current.artist,
            &current.album,
            &current.album_artist,
            &current.genre,
            &current.year,
            &current.track,
            &current.disc,
        ]
        .into_iter()
        .filter(|value| !trimmed(value).is_empty())
        .count();

        let cover_value = self.metadata_form_cover_url.read(cx).value().trim().to_string();
        let clear_cover = self.metadata_clear_cover;
        let cover_modified = cover_value != baseline.cover_url.trim();
        let lyrics_modified = current.lyrics != baseline.lyrics;
        // En edición manual el archivo puede traer portada embebida; se muestra
        // mientras no haya una URL explícita en el formulario.
        let file_cover = if cover_value.is_empty() && !clear_cover {
            entry.file_cover.as_ref()
        } else {
            None
        };

        // -----------------------------------------------------------------
        // Columna izquierda: Multimedia & Portadas
        // -----------------------------------------------------------------
        let mut cover_section = div()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap(px(10.0))
            .flex_1()
            .min_h(theme::sz(190.0));

        if !cover_value.is_empty() && !clear_cover {
            cover_section = cover_section.child(cover_preview(
                Some(cover_value.as_str()),
                200.0 * theme::ui_scale(),
            ));
        } else if let Some(cover) = file_cover {
            cover_section = cover_section.child(embedded_cover_preview(cover, 200.0));
        } else {
            cover_section = cover_section.child(cover_preview(
                None,
                200.0 * theme::ui_scale(),
            ));
        }

        let ext = entry
            .file
            .path
            .extension()
            .and_then(|value| value.to_str())
            .map(|value| value.to_uppercase())
            .unwrap_or_default();
        let mut info_parts: Vec<String> = Vec::new();
        if !cover_value.is_empty() && !clear_cover {
            if let Some(resolution) = crate::download_ui::cover_resolution(&cover_value) {
                info_parts.push(format!("{resolution} px"));
            }
        }
        let embedded = file_cover.map(|cover| {
            format!("{} × {} px", cover.width, cover.height)
        });
        if let Some(dimension) = embedded {
            info_parts.push(dimension);
        }
        if !ext.is_empty() {
            info_parts.push(ext);
        }
        let caption = if clear_cover {
            "Portada: se quitará al escribir".to_string()
        } else if cover_value.is_empty() {
            if file_cover.is_some() {
                "Portada embebida del archivo".to_string()
            } else {
                "Sin portada".to_string()
            }
        } else if info_parts.is_empty() {
            "Portada actual".to_string()
        } else {
            info_parts.join(" · ")
        };
        let caption_color = if clear_cover {
            theme::warning()
        } else {
            theme::text_secondary()
        };
        cover_section = cover_section.child(
            div()
                .text_size(theme::ts(10.5))
                .text_color(caption_color)
                .child(caption),
        );

        let mut url_row = div()
            .w_full()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(6.0))
            .child(svg_icon(
                icons::LINK,
                14.0,
                if cover_modified {
                    theme::accent()
                } else {
                    theme::text_disabled()
                },
            ))
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.0))
                    .child(self.metadata_form_cover_url.clone()),
            )
            .child(button(
                "metadata-copy-cover-url",
                "Copiar",
                Some(icons::COPY),
                ButtonKind::Ghost,
                cover_value.is_empty(),
                cx.listener(|this: &mut Self, _: &ClickEvent, _window, cx| {
                    this.metadata_copy_cover_url(cx);
                }),
            ))
            .child(button(
                "metadata-toggle-clear-cover",
                if clear_cover {
                    "Portada: quitar ✓"
                } else {
                    "Quitar portada"
                },
                Some(icons::TRASH),
                if clear_cover {
                    ButtonKind::Tonal
                } else {
                    ButtonKind::Secondary
                },
                false,
                cx.listener(|this: &mut Self, _: &ClickEvent, _window, cx| {
                    this.metadata_toggle_clear_cover(cx);
                }),
            ));
        if !cover_value.is_empty() || clear_cover {
            url_row = url_row.child(button(
                "metadata-clear-cover-url",
                "Limpiar URL",
                Some(icons::CLOSE),
                ButtonKind::Ghost,
                false,
                cx.listener(|this: &mut Self, _: &ClickEvent, _window, cx| {
                    this.metadata_clear_cover_url(cx);
                }),
            ));
        }
        let url_section = div()
            .w_full()
            .flex()
            .flex_col()
            .gap(px(6.0))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(6.0))
                    .child(inspector_label("Portada (URL)"))
                    .when(cover_modified, |el| el.child(edited_tag())),
            )
            .child(url_row);

        // Portadas alternativas (candidatos con portada distinta a la actual).
        let alternatives: Vec<(&MatchCandidate, String)> = entry
            .matches
            .iter()
            .filter(|candidate| {
                candidate
                    .cover_url
                    .as_deref()
                    .map(|url| {
                        !url.trim().is_empty() && url.trim() != cover_value.as_str()
                    })
                    .unwrap_or(false)
            })
            .map(|candidate| (candidate, provider_label(candidate.source.as_str())))
            .collect();
        let mut alternatives_section: Option<Div> = None;
        if !alternatives.is_empty() {
            let alt_total = alternatives.len();
            let mut alt_row = div()
                .flex()
                .flex_row()
                .flex_wrap()
                .items_center()
                .gap(px(6.0));
            for (index, (candidate, provider)) in alternatives.into_iter().enumerate() {
                let Some(url) = candidate.cover_url.clone() else {
                    continue;
                };
                let url_for_click = url.clone();
                let active = url.trim() == cover_value.as_str();
                alt_row = alt_row.child(
                    div()
                        .id(SharedString::from(format!("metadata-cover-alt-{index}")))
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(8.0))
                        .w(theme::sz(156.0))
                        .p(px(6.0))
                        .rounded(px(theme::CONTROL_RADIUS))
                        .border_1()
                        .border_color(if active {
                            theme::accent()
                        } else {
                            theme::border()
                        })
                        .bg(theme::bg())
                        .cursor_pointer()
                        .hover(|style| style.border_color(theme::accent().opacity(0.5)))
                        .child(cover_preview(Some(url.as_str()), 44.0 * theme::ui_scale()))
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .gap(px(2.0))
                                .flex_1()
                                .min_w(px(0.0))
                                .child(
                                    div()
                                        .text_size(theme::ts(10.5))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(theme::text())
                                        .truncate()
                                        .child(provider),
                                )
                                .when_some(
                                    crate::download_ui::cover_resolution(&url),
                                    |column, resolution| {
                                        column.child(
                                            div()
                                                .text_size(theme::ts(9.5))
                                                .text_color(theme::text_secondary())
                                                .child(format!("{resolution} px")),
                                        )
                                    },
                                ),
                        )
                        .on_click(cx.listener(
                            move |this: &mut Self, _: &ClickEvent, _window, cx| {
                                this.metadata_set_cover_url(url_for_click.clone(), cx);
                            },
                        )),
                );
            }
            alternatives_section = Some(
                div()
                    .w_full()
                    .flex()
                    .flex_col()
                    .gap(px(6.0))
                    .child(inspector_label(format!(
                        "Portadas alternativas ({alt_total})"
                    )))
                    .child(alt_row),
            );
        }

        // Acciones de la tarjeta izquierda (re-escaneo, letras, Deezer y quit).
        let busy = self.metadata_write_loading
            || self.metadata_direct_writing.is_some()
            || self.metadata_prepare_loading;
        let file_lyrics = entry
            .file_lyrics
            .clone()
            .filter(|text| !text.trim().is_empty());
        let mut left_actions = div()
            .w_full()
            .flex()
            .flex_row()
            .flex_wrap()
            .items_center()
            .gap(px(6.0))
            .child(button(
                "metadata-rescan",
                if self.metadata_prepare_loading {
                    "Re-escaneando…"
                } else {
                    "Re-escanear"
                },
                Some(icons::SYNC),
                ButtonKind::Secondary,
                self.metadata_write_loading
                    || self.metadata_direct_writing.is_some()
                    || self.metadata_prepare_loading,
                cx.listener(|this: &mut Self, _: &ClickEvent, _window, cx| {
                    this.metadata_rescan_current(cx);
                }),
            ));
        if entry.selected_candidate().is_some() {
            left_actions = left_actions.child(button(
                "metadata-lyrics",
                if self.metadata_lyrics_loading {
                    "Buscando letras…"
                } else {
                    "Re-consultar letras"
                },
                Some(icons::MUSIC),
                ButtonKind::Secondary,
                busy || self.metadata_lyrics_loading,
                cx.listener(|this: &mut Self, _: &ClickEvent, _window, cx| {
                    this.metadata_refetch_lyrics(cx);
                }),
            ));
            left_actions = left_actions.child(button(
                "metadata-deezer",
                if self.metadata_deezer_loading {
                    "Consultando Deezer…"
                } else {
                    "Detalles Deezer"
                },
                Some(icons::DATABASE),
                ButtonKind::Secondary,
                busy || self.metadata_deezer_loading,
                cx.listener(|this: &mut Self, _: &ClickEvent, _window, cx| {
                    this.metadata_enrich_deezer(cx);
                }),
            ));
        }
        if file_lyrics.is_some() {
            left_actions = left_actions.child(button(
                "metadata-remove-file-lyrics",
                "Quitar letras",
                Some(icons::TRASH),
                ButtonKind::DangerGhost,
                self.metadata_write_loading,
                cx.listener(|this: &mut Self, _: &ClickEvent, _window, cx| {
                    this.metadata_remove_file_lyrics(cx);
                }),
            ));
        }

        let mut left_scroll = div()
            .id("metadata-multimedia-scroll")
            .w_full()
            .flex()
            .flex_col()
            .gap(px(12.0))
            .flex_1()
            .min_h(theme::sz(220.0))
            .overflow_y_scroll();
        left_scroll = left_scroll.child(cover_section).child(url_section);
        if let Some(alts) = alternatives_section {
            left_scroll = left_scroll.child(alts);
        }
        let left_card = div()
            .flex()
            .flex_col()
            .gap(px(10.0))
            .p(px(14.0))
            .rounded(px(theme::CONTAINER_RADIUS))
            .bg(theme::surface())
            .border_1()
            .border_color(theme::border())
            .w(gpui::relative(0.38))
            .min_w(px(310.0))
            .max_w(px(540.0))
            .flex_shrink_0()
            .min_h(theme::sz(300.0))
            .child(metadata_card_title(
                icons::MUSIC,
                "Multimedia & Portadas",
            ))
            .child(left_scroll)
            .child(divider())
            .child(left_actions);

        // -----------------------------------------------------------------
        // Columna derecha: Editor de Metadatos
        // -----------------------------------------------------------------
        let title_value = self.metadata_form_title.read(cx).value();
        let artist_value = self.metadata_form_artist.read(cx).value();
        let album_value = self.metadata_form_album.read(cx).value();
        let album_artist_value = self.metadata_form_album_artist.read(cx).value();
        let genre_value = self.metadata_form_genre.read(cx).value();
        let year_value = self.metadata_form_year.read(cx).value();
        let track_value = self.metadata_form_track.read(cx).value();
        let disc_value = self.metadata_form_disc.read(cx).value();

        let field = |icon: &'static [u8],
                     label: &'static str,
                     input: gpui::Entity<crate::input::TextInput>,
                     now: &str,
                     base: &str| {
            metadata_field(icon, label, input, field_modified(now, base))
        };

        let completed_text = if completed == 8 {
            "8 campos completados".to_string()
        } else {
            format!("{completed} de 8 campos completados")
        };

        let editor_header = div()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(10.0))
            .child(
                div()
                    .size(px(30.0))
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(px(theme::CONTROL_RADIUS))
                    .bg(theme::elevated())
                    .border_1()
                    .border_color(theme::border())
                    .child(svg_icon(icons::PENCIL, 14.0, theme::text_secondary())),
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
                            .text_size(theme::ts(12.5))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme::text())
                            .child("Editor de Metadatos"),
                    )
                    .child(
                        div()
                            .text_size(theme::ts(10.5))
                            .text_color(theme::text_secondary())
                            .child(format!("Editar metadatos · {completed_text}")),
                    ),
            )
            .when(entry.manual_edit, |el| {
                el.child(badge("Edición manual", Tone::Neutral))
            });

        let fields_section = div()
            .w_full()
            .flex()
            .flex_col()
            .gap(px(8.0))
            .child(
                div()
                    .w_full()
                    .flex()
                    .flex_row()
                    .gap(px(8.0))
                    .child(field(
                        icons::PENCIL,
                        "Título",
                        self.metadata_form_title.clone(),
                        &title_value,
                        &baseline.title,
                    ))
                    .child(field(
                        icons::USER,
                        "Artista",
                        self.metadata_form_artist.clone(),
                        &artist_value,
                        &baseline.artist,
                    )),
            )
            .child(
                div()
                    .w_full()
                    .flex()
                    .flex_row()
                    .gap(px(8.0))
                    .child(field(
                        icons::DISC,
                        "Álbum",
                        self.metadata_form_album.clone(),
                        &album_value,
                        &baseline.album,
                    ))
                    .child(field(
                        icons::USER,
                        "Álbum artista",
                        self.metadata_form_album_artist.clone(),
                        &album_artist_value,
                        &baseline.album_artist,
                    )),
            )
            .child(
                div()
                    .w_full()
                    .flex()
                    .flex_row()
                    .gap(px(8.0))
                    .child(field(
                        icons::TAG,
                        "Género",
                        self.metadata_form_genre.clone(),
                        &genre_value,
                        &baseline.genre,
                    ))
                    .child(field(
                        icons::CALENDAR,
                        "Año",
                        self.metadata_form_year.clone(),
                        &year_value,
                        &baseline.year,
                    ))
                    .child(field(
                        icons::HASH,
                        "Track",
                        self.metadata_form_track.clone(),
                        &track_value,
                        &baseline.track,
                    ))
                    .child(field(
                        icons::DISC,
                        "Disc",
                        self.metadata_form_disc.clone(),
                        &disc_value,
                        &baseline.disc,
                    )),
            );

        let mut editor_card = div()
            .flex()
            .flex_col()
            .gap(px(12.0))
            .p(px(14.0))
            .rounded(px(theme::CONTAINER_RADIUS))
            .bg(theme::surface())
            .border_1()
            .border_color(theme::border())
            .flex_1()
            .min_w(px(0.0))
            .min_h(theme::sz(300.0))
            .child(editor_header)
            .child(fields_section);

        // Letras existentes en el archivo (solo lectura, compacto).
        if let Some(file_lyrics) = file_lyrics {
            editor_card = editor_card.child(
                div()
                    .w_full()
                    .flex()
                    .flex_col()
                    .gap(px(4.0))
                    .child(inspector_label("Letras existentes en el archivo"))
                    .child(
                        div()
                            .w_full()
                            .id("metadata-file-lyrics-preview")
                            .max_h(px(70.0))
                            .overflow_y_scroll()
                            .p(px(8.0))
                            .rounded(px(theme::CONTROL_RADIUS))
                            .bg(theme::bg())
                            .border_1()
                            .border_color(theme::border())
                            .text_size(theme::ts(10.0))
                            .text_color(theme::text_secondary())
                            .whitespace_normal()
                            .child(file_lyrics),
                    ),
            );
        }

        let lyrics_header = div()
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .gap(px(8.0))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(5.0))
                    .child(svg_icon(
                        icons::FILE,
                        11.0,
                        if lyrics_modified {
                            theme::accent()
                        } else {
                            theme::text_disabled()
                        },
                    ))
                    .child(
                        div()
                            .text_size(theme::ts(9.5))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(if lyrics_modified {
                                theme::accent()
                            } else {
                                theme::text_disabled()
                            })
                            .child(if entry.file_lyrics.is_some() {
                                "REEMPLAZAR LETRAS (LRC)"
                            } else {
                                "LETRAS (LRC)"
                            }),
                    )
                    .when(lyrics_modified, |el| el.child(edited_tag())),
            )
            .when(entry.lyrics_cleared, |el| {
                el.child(badge("Se quitarán al escribir", Tone::Warning))
            });

        editor_card = editor_card.child(
            div()
                .flex()
                .flex_col()
                .gap(px(6.0))
                .flex_1()
                .min_h(px(0.0))
                .child(lyrics_header)
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .flex_1()
                        .min_h(px(0.0))
                        .child(self.metadata_form_lyrics.clone()),
                ),
        );

        div()
            .w_full()
            .flex()
            .flex_row()
            .gap(px(12.0))
            .flex_1()
            .min_h(px(0.0))
            .child(left_card)
            .child(editor_card)
    }
}

// -------------------------------------------------------------------------
// Render: navegador de carpetas de Metadata
// -------------------------------------------------------------------------

impl SoniqApp {
    pub(crate) fn render_metadata_folder_browser(
        &mut self,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if !self.metadata_folder_browser_open {
            return None;
        }
        let path = self.metadata_folder_browser_path.clone();
        let parent = self.metadata_folder_browser_parent.clone();
        let folders: Vec<FolderItem> = self.metadata_folder_browser_folders.clone();
        let error = self.metadata_folder_browser_error.clone();
        let can_select = !path.trim().is_empty() && error.is_none();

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
                            .child("Elegir carpeta de audio"),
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
            .child(icon_button(
                "metadata-folder-browser-close",
                icons::CLOSE,
                false,
                false,
                cx.listener(|this: &mut SoniqApp, _: &ClickEvent, _window, cx| {
                    this.close_metadata_folder_browser(cx);
                }),
            ));

        let mut body = div()
            .flex()
            .flex_col()
            .gap(px(8.0))
            .flex_1()
            .min_h(px(0.0))
            .p(px(16.0));
        if parent.is_some() {
            body = body.child(button(
                "metadata-folder-browser-up",
                "Subir un nivel",
                Some(icons::FOLDER),
                ButtonKind::Ghost,
                false,
                cx.listener(|this: &mut SoniqApp, _: &ClickEvent, _window, cx| {
                    this.metadata_folder_browser_up(cx);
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
            .id("metadata-folder-browser-list")
            .flex()
            .flex_col()
            .gap(px(4.0))
            .max_h(px(300.0))
            .overflow_y_scroll();
        if folders.is_empty() {
            list = list.child(hint("No hay subcarpetas en esta ubicación."));
        } else {
            for (index, folder) in folders.into_iter().enumerate() {
                let folder_name = folder.name.clone();
                let folder_path = folder.path.clone();
                list = list.child(
                    div()
                        .id(SharedString::from(format!("metadata-folder-browser-item-{index}")))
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
                                this.browse_metadata_folder_to(&folder_path, cx);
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
                "metadata-folder-browser-cancel",
                "Cancelar",
                None,
                ButtonKind::Ghost,
                false,
                cx.listener(|this: &mut SoniqApp, _: &ClickEvent, _window, cx| {
                    this.close_metadata_folder_browser(cx);
                }),
            ))
            .child(div().flex_1())
            .child(button(
                "metadata-folder-browser-select",
                "Seleccionar esta carpeta",
                Some(icons::APPROVE),
                ButtonKind::Primary,
                !can_select,
                cx.listener(|this: &mut SoniqApp, _: &ClickEvent, _window, cx| {
                    this.metadata_folder_browser_select(cx);
                }),
            ));

        let card = div()
            .id("metadata-folder-browser-card")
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
                    this.close_metadata_folder_browser(cx);
                },
            ))
            .child(header)
            .child(body)
            .child(footer);

        Some(
            div()
                .id("metadata-folder-browser-backdrop")
                .absolute()
                .top(px(0.0))
                .left(px(0.0))
                .size_full()
                .flex()
                .items_center()
                .justify_center()
                .p(px(24.0))
                .bg(theme::bg().opacity(0.72))
                .child(card)
                .into_any_element(),
        )
    }
}

// -------------------------------------------------------------------------
// Utilidades locales
// -------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MetadataStep {
    Scan,
    Processing,
    Done,
}

impl MetadataStep {}

fn set_input(
    input: &gpui::Entity<crate::input::TextInput>,
    value: String,
    cx: &mut Context<SoniqApp>,
) {
    input.update(cx, |input, cx| input.set_value(value, cx));
}

fn scan_files(folder: &Path) -> Result<Vec<AudioFileEntry>, String> {
    soniq_metadata::scan_folder(folder)
        .map_err(|error| format!("no se pudo escanear la carpeta: {error}"))
}

fn save_page_size(db_path: &Path, settings: &MetadataSettings) -> Result<(), String> {
    let mut db =
        Database::open(db_path).map_err(|error| format!("no se pudo abrir la base: {error}"))?;
    soniq_storage::save_metadata_settings(&mut db, settings)
        .map_err(|error| format!("no se pudo guardar el ajuste: {error}"))
}

fn status_tone(status: QueueEntryStatus) -> Tone {
    match status {
        QueueEntryStatus::Completed | QueueEntryStatus::Ready => Tone::Success,
        QueueEntryStatus::Skipped | QueueEntryStatus::Pending | QueueEntryStatus::Analyzing => {
            Tone::Neutral
        }
        QueueEntryStatus::Error => Tone::Error,
        QueueEntryStatus::Deferred => Tone::Warning,
    }
}

fn file_cover_hint(queue: &crate::metadata_queue::MetadataQueue, path: &Path) -> Option<String> {
    let entry = queue.entry_by_path(path)?;
    let fields_cover = entry
        .fields
        .as_ref()
        .map(|fields| fields.cover_url.trim().to_string())
        .filter(|url| !url.is_empty());
    if let Some(url) = fields_cover {
        return Some(url);
    }
    entry
        .matches
        .iter()
        .find_map(|candidate| candidate.cover_url.clone())
        .filter(|url| !url.trim().is_empty())
}

pub(crate) fn format_file_size(bytes: u64) -> String {
    if bytes < 1024 {
        format!("{bytes} B")
    } else if bytes < 1024 * 1024 {
        format!("{:.1} KB", bytes as f64 / 1024.0)
    } else {
        format!("{:.1} MB", bytes as f64 / (1024.0 * 1024.0))
    }
}

/// Fecha local `dd/mm/aaaa` a partir de `mtime_ms` (UTC).

/// Portada redondeada sin recorte: conserva la proporción original
/// (`ObjectFit::Contain`) dentro de un marco con esquinas curvas.
fn cover_preview(url: Option<&str>, size: f32) -> Div {
    div()
        .size(px(size))
        .flex_shrink_0()
        .rounded(px(10.0))
        .overflow_hidden()
        .bg(theme::elevated())
        .border_1()
        .border_color(theme::border())
        .flex()
        .items_center()
        .justify_center()
        .when_some(
            url.map(str::trim).filter(|value| !value.is_empty()),
            |frame, url| {
                frame.child(
                    img(SharedString::from(url.to_string()))
                        .w_full()
                        .h_full()
                        .object_fit(ObjectFit::Contain),
                )
            },
        )
}

/// Portada embebida de un archivo (bytes + data URL), sin recorte y con
/// esquinas curvas, igual que [`cover_preview`]. Se decodifica el mime como
/// imagen real (misma ruta que Inspect y el modal de revisión), porque GPUI
/// no renderiza data URLs.
fn embedded_cover_preview(cover: &soniq_metadata::EmbeddedCover, size: f32) -> Div {
    let format = ImageFormat::from_mime_type(&cover.mime).unwrap_or(ImageFormat::Png);
    let image = Image::from_bytes(format, cover.data.clone());
    div()
        .size(px(size))
        .flex_shrink_0()
        .rounded(px(10.0))
        .overflow_hidden()
        .bg(theme::elevated())
        .border_1()
        .border_color(theme::border())
        .flex()
        .items_center()
        .justify_center()
        .child(
            img(ImageSource::Image(std::sync::Arc::new(image)))
                .w_full()
                .h_full()
                .object_fit(ObjectFit::Contain),
        )
}

fn metadata_card_title(icon: &'static [u8], title: &'static str) -> Div {
    div()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(7.0))
        .child(svg_icon(icon, 14.0, theme::text_secondary()))
        .child(
            div()
                .text_size(theme::ts(12.0))
                .font_weight(FontWeight::MEDIUM)
                .text_color(theme::text())
                .child(title),
        )
}

fn metadata_field(
    icon: &'static [u8],
    label: &'static str,
    input: gpui::Entity<crate::input::TextInput>,
    modified: bool,
) -> Div {
    let label_color = if modified {
        theme::accent()
    } else {
        theme::text_disabled()
    };
    div()
        .flex()
        .flex_col()
        .gap(px(5.0))
        .flex_1()
        .min_w(px(0.0))
        .child(
            div()
                .w_full()
                .h(theme::sz(13.0))
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(6.0))
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(5.0))
                        .min_w(px(0.0))
                        .child(svg_icon(icon, 11.0, label_color))
                        .child(
                            div()
                                .text_size(theme::ts(9.5))
                                .line_height(theme::lh(12.0))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(label_color)
                                .truncate()
                                .child(label.to_uppercase()),
                        ),
                )
                .when(modified, |el| el.child(edited_tag())),
        )
        .child(input)
}

fn edited_tag() -> Div {
    div()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(4.0))
        .flex_shrink_0()
        .child(div().size(px(5.0)).rounded(px(999.0)).bg(theme::accent()))
        .child(
            div()
                .text_size(theme::ts(8.5))
                .font_weight(FontWeight::MEDIUM)
                .text_color(theme::accent())
                .child("Editado"),
        )
}

pub(crate) fn format_list_date(mtime_ms: i64) -> String {
    if mtime_ms <= 0 {
        return "—".to_string();
    }
    let days = mtime_ms.div_euclid(86_400_000);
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

fn fallback_fields_for_path(path: &Path) -> MetadataFields {
    let stem = path
        .file_stem()
        .map(|stem| stem.to_string_lossy().into_owned())
        .unwrap_or_default();
    MetadataFields {
        title: stem,
        ..MetadataFields::default()
    }
}

/// Etiqueta legible de proveedor.
fn provider_label(provider: &str) -> String {
    match provider {
        "Apple" => "Apple Music".to_string(),
        "Spotify" => "Spotify".to_string(),
        "Deezer" => "Deezer".to_string(),
        "YTMusic" => "YouTube Music".to_string(),
        other => other.to_string(),
    }
}

/// Convierte una ruta en un `String` para el mensaje.
fn path_for_message(folder: String) -> String {
    folder
}

/// Estado resultante de cargar un `.m3u` en la vista Metadata: entradas
/// parseadas, nombre del archivo y el orden de lista que se aplica
/// (M3U ascendente, página a cero). Lógica pura testeable sin GPUI.
fn m3u_load_state(
    entries: Vec<M3uEntry>,
    name: Option<String>,
) -> (FileSortBy, SortDir, usize, Option<Vec<usize>>, Vec<M3uEntry>, Option<String>) {
    (
        FileSortBy::M3u,
        SortDir::Asc,
        0,
        None,
        entries,
        name,
    )
}

/// Estado resultante de limpiar el `.m3u` cargado: se vacían las entradas y,
/// si el orden activo era M3U, se vuelve al orden por defecto (Modified desc).
fn m3u_clear_state(
    sort_by: FileSortBy,
    sort_dir: SortDir,
) -> (FileSortBy, SortDir, usize, Option<Vec<usize>>, Vec<M3uEntry>, Option<String>) {
    let (sort_by, sort_dir) = if sort_by == FileSortBy::M3u {
        (FileSortBy::Modified, SortDir::Desc)
    } else {
        (sort_by, sort_dir)
    };
    (sort_by, sort_dir, 0, None, Vec::new(), None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cargar_m3u_ordena_asc_y_resetea_pagina() {
        let entries = soniq_m3u::parse_str(
            "#EXTM3U\n#EXTINF:120,Primera\nmusic/a.mp3\n#EXTINF:130,Segunda\nb.mp3\n",
            Path::new("C:/music"),
        );
        let (sort_by, sort_dir, page, display_order, loaded, name) =
            m3u_load_state(entries, Some("playlist.m3u".to_string()));
        assert_eq!(loaded.len(), 2);
        assert_eq!(name.as_deref(), Some("playlist.m3u"));
        assert_eq!(sort_by, FileSortBy::M3u);
        assert_eq!(sort_dir, SortDir::Asc);
        assert_eq!(page, 0);
        assert_eq!(display_order, None);
    }

    #[test]
    fn limpiar_m3u_restaura_orden_por_defecto() {
        let (sort_by, sort_dir, page, display_order, cleared, name) =
            m3u_clear_state(FileSortBy::M3u, SortDir::Asc);
        assert!(cleared.is_empty());
        assert!(name.is_none());
        assert_eq!(sort_by, FileSortBy::Modified);
        assert_eq!(sort_dir, SortDir::Desc);
        assert_eq!(page, 0);
        assert_eq!(display_order, None);
        // Si el orden activo no era M3U, se conserva.
        let (sort_by, sort_dir, _, _, _, _) = m3u_clear_state(FileSortBy::Size, SortDir::Asc);
        assert_eq!(sort_by, FileSortBy::Size);
        assert_eq!(sort_dir, SortDir::Asc);
    }

    #[test]
    fn autoscroll_next_offset_respeta_franjas_y_limites() {
        // Sin contenido scrolleable no hay paso.
        assert_eq!(
            autoscroll_next_offset(0.0, 0.0, 100.0, 300.0, 110.0, 56.0, 12.0),
            None
        );
        // Franja superior: el offset sube hacia 0 (en pasos de `step`).
        assert_eq!(
            autoscroll_next_offset(-100.0, 400.0, 100.0, 300.0, 120.0, 56.0, 12.0),
            Some(-88.0)
        );
        // En el borde superior exacto se incluye la franja.
        assert_eq!(
            autoscroll_next_offset(-100.0, 400.0, 100.0, 300.0, 156.0, 56.0, 12.0),
            Some(-88.0)
        );
        // Ya en el tope superior: no se mueve.
        assert_eq!(
            autoscroll_next_offset(0.0, 400.0, 100.0, 300.0, 110.0, 56.0, 12.0),
            None
        );
        // Franja inferior: el offset baja (negativo) en pasos de `step`.
        assert_eq!(
            autoscroll_next_offset(-100.0, 400.0, 100.0, 300.0, 290.0, 56.0, 12.0),
            Some(-112.0)
        );
        // En el borde inferior exacto se incluye la franja.
        assert_eq!(
            autoscroll_next_offset(-100.0, 400.0, 100.0, 300.0, 244.0, 56.0, 12.0),
            Some(-112.0)
        );
        // Clamp al máximo scroll y no-op una vez alcanzado.
        assert_eq!(
            autoscroll_next_offset(-395.0, 400.0, 100.0, 300.0, 290.0, 56.0, 12.0),
            Some(-400.0)
        );
        assert_eq!(
            autoscroll_next_offset(-400.0, 400.0, 100.0, 300.0, 290.0, 56.0, 12.0),
            None
        );
        // Zona central: sin desplazamiento.
        assert_eq!(
            autoscroll_next_offset(-100.0, 400.0, 100.0, 300.0, 200.0, 56.0, 12.0),
            None
        );
    }
}
