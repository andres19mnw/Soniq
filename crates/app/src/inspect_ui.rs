//! Vista GPUI de Inspect (Etapa Y7): visor de tags y portada embebida solo
//! lectura, sin red ni escrituras. Reutiliza la lógica de orden/paginación de
//! `metadata_queue` y la lectura local de `soniq-metadata`.

use std::path::{Path, PathBuf};
use std::time::Duration;

use gpui::{
    div, img, prelude::*, px, AnyElement, ClickEvent, Context, Div, FontWeight, Image,
    ImageFormat, ImageSource, InteractiveElement, IntoElement, MouseButton, MouseDownEvent,
    MouseMoveEvent, MouseUpEvent, ObjectFit, ParentElement, SharedString, Styled,
};
use soniq_metadata::{scan_folder, AudioFileEntry};

use crate::downloads::{self, FolderItem};
use crate::metadata_queue::{self, FileSortBy, SortDir};
use crate::metadata_ui::{
    autoscroll_next_offset, format_file_size, format_list_date, AUTOSCROLL_DRAG_THRESHOLD,
    AUTOSCROLL_EDGE, AUTOSCROLL_STEP, AUTOSCROLL_TICK_MS,
};
use crate::state::{self, BackgroundMessage, LogLevel};
use crate::{
    badge, button, format_minutes_seconds, hint, icon_button, section_label, svg_icon,
    ButtonKind, SoniqApp,
};
use crate::{download_ui, icons, theme};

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
        self.inspect_scan_path = folder.clone();
        self.inspect_files.clear();
        self.inspect_page = 0;
        self.inspect_selected_index = None;
        self.inspect_local = None;
        // Igual que Metadata: un escaneo nuevo reinicia selección, orden manual
        // y estado de arrastre.
        self.inspect_selected.clear();
        self.inspect_ordered_selection.clear();
        self.inspect_display_order = None;
        self.inspect_drag_active = false;
        self.inspect_drag_last = None;
        self.inspect_drag_mouse_y = None;
        self.inspect_drag_origin_y = None;
        self.inspect_autoscroll_generation = self.inspect_autoscroll_generation.wrapping_add(1);
        self.inspect_reorder_from = None;
        self.inspect_reorder_over = None;
        cx.notify();

        let tx = self.tx.clone();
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
        self.remember_inspect_folder(&path);
        self.close_inspect_folder_browser(cx);
    }

    fn remember_inspect_folder(&mut self, path: &str) {
        // Comparte historial con Metadata para acceder rápido a las mismas rutas.
        let _ = downloads::add_recent(
            &self.db_path,
            downloads::HISTORY_FOLDER_METADATA,
            path,
            downloads::HISTORY_LIMIT_FOLDER,
        );
        self.inspect_recent_folders =
            downloads::list_recent(&self.db_path, downloads::HISTORY_FOLDER_METADATA)
                .unwrap_or_default();
    }

    pub(crate) fn apply_inspect_recent_folder(&mut self, path: String, cx: &mut Context<Self>) {
        self.inspect_folder_input
            .update(cx, |input, cx| input.set_value(path, cx));
        self.start_inspect_scan(cx);
    }

    pub(crate) fn remove_inspect_recent_folder(&mut self, path: &str, cx: &mut Context<Self>) {
        let _ = downloads::remove_recent(&self.db_path, downloads::HISTORY_FOLDER_METADATA, path);
        self.inspect_recent_folders =
            downloads::list_recent(&self.db_path, downloads::HISTORY_FOLDER_METADATA)
                .unwrap_or_default();
        cx.notify();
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

    pub(crate) fn inspect_set_sort(&mut self, sort_by: FileSortBy, cx: &mut Context<Self>) {
        if self.inspect_sort_by == sort_by {
            self.inspect_sort_dir = self.inspect_sort_dir.flipped();
        } else {
            self.inspect_sort_by = sort_by;
            self.inspect_sort_dir = SortDir::Asc;
        }
        self.inspect_page = 0;
        self.inspect_display_order = None;
        cx.notify();
    }

    /// Inicia la pantalla de revisión a pantalla completa con las canciones
    /// seleccionadas (misma precedencia que la cola de Metadata: selección
    /// ordenada > selección > todos). Solo lectura: no toca disco ni `mtime`.
    pub(crate) fn inspect_start_review(&mut self, cx: &mut Context<Self>) {
        let indices = metadata_queue::queue_start_indices(
            None,
            &self.inspect_selected,
            &self.inspect_ordered_selection,
            self.inspect_files.len(),
        );
        if indices.is_empty() {
            return;
        }
        self.inspect_review_order = indices;
        self.inspect_review_pos = 0;
        self.inspect_reviewing = true;
        self.inspect_load_review_current();
        cx.notify();
    }

    /// Índice de archivo de la posición actual de la revisión.
    fn inspect_review_current_index(&self) -> Option<usize> {
        self.inspect_review_order
            .get(self.inspect_review_pos)
            .copied()
            .filter(|index| *index < self.inspect_files.len())
    }

    /// Carga en segundo plano los tags y la portada de la canción actual de la
    /// revisión, limpiando el estado de lectura anterior.
    fn inspect_load_review_current(&mut self) {
        self.inspect_local = None;
        self.inspect_local_error = None;
        let Some(file_index) = self.inspect_review_current_index() else {
            self.inspect_selected_index = None;
            self.inspect_local_loading = false;
            return;
        };
        self.inspect_selected_index = Some(file_index);
        self.inspect_local_loading = true;
        let path = self.inspect_files[file_index].path.clone();
        state::spawn_inspect_read_local(path, self.tx.clone());
    }

    /// Vuelve a la canción anterior del recorrido de revisión.
    pub(crate) fn inspect_review_prev(&mut self, cx: &mut Context<Self>) {
        if self.inspect_review_pos > 0 {
            self.inspect_review_pos -= 1;
            self.inspect_load_review_current();
        }
        cx.notify();
    }

    /// Avanza a la siguiente canción del recorrido de revisión.
    pub(crate) fn inspect_review_next(&mut self, cx: &mut Context<Self>) {
        if self.inspect_review_pos + 1 < self.inspect_review_order.len() {
            self.inspect_review_pos += 1;
            self.inspect_load_review_current();
        }
        cx.notify();
    }

    /// «Volver a archivos»: sale de la revisión conservando la selección y el
    /// orden, igual que «Atrás» en la cola de Metadata.
    pub(crate) fn inspect_review_back(&mut self, cx: &mut Context<Self>) {
        self.inspect_reviewing = false;
        self.inspect_selected_index = None;
        self.inspect_local = None;
        self.inspect_local_error = None;
        self.inspect_local_loading = false;
        cx.notify();
    }

    /// Reintenta la lectura local de la canción actual de la revisión tras un
    /// error.
    pub(crate) fn inspect_retry_local_read(&mut self, cx: &mut Context<Self>) {
        self.inspect_load_review_current();
        cx.notify();
    }

    /// Índice de `inspect_files` en el orden visible actual; `None` si el
    /// archivo no pasa el filtro de búsqueda.
    fn inspect_visible_position(&self, file_index: usize) -> Option<usize> {
        self.inspect_ordered_indices()
            .iter()
            .position(|index| *index == file_index)
    }

    /// Posición (índice dentro de la página) de la fila `file_index` en el
    /// orden visible actual; `None` si no está en la página.
    fn inspect_visible_row_position(&self, file_index: usize) -> Option<usize> {
        let ordered = self.inspect_ordered_indices();
        let page_size = self.inspect_page_size.max(1) as usize;
        let total_pages = if ordered.is_empty() {
            1
        } else {
            ordered.len().div_ceil(page_size)
        };
        let current_page = self.inspect_page.min(total_pages.saturating_sub(1));
        metadata_queue::visible_page_indices(&ordered, current_page, page_size)
            .iter()
            .position(|index| *index == file_index)
    }

    /// Arrastre de selección igual que Metadata: al pulsar una fila se alterna
    /// su selección (conservando el orden `#1, #2, …`) y se inicia el arrastre
    /// con auto-scroll continuo.
    pub(crate) fn inspect_begin_drag_select(
        &mut self,
        index: usize,
        mouse_y: Option<f32>,
        cx: &mut Context<Self>,
    ) {
        if self.inspect_reorder_enabled {
            if let Some(position) = self.inspect_visible_position(index) {
                self.inspect_reorder_from = Some(position);
            }
        }
        let now_selected = metadata_queue::toggle_selection(
            &mut self.inspect_selected,
            &mut self.inspect_ordered_selection,
            index,
        );
        self.inspect_drag_active = true;
        self.inspect_drag_selecting = now_selected;
        self.inspect_drag_last = Some(index);
        self.inspect_drag_mouse_y = mouse_y;
        self.inspect_drag_origin_y = mouse_y;
        self.inspect_start_autoscroll_loop(cx);
        cx.notify();
    }

    /// Fila (índice de archivo) que queda bajo `mouse_y` con el offset vertical
    /// `offset_y` aplicado. `bounds_for_item` devuelve coordenadas de layout
    /// (sin scroll), así que se suma el offset para pasar a pantalla.
    fn inspect_row_under_cursor(&self, mouse_y: f32, offset_y: f32) -> Option<usize> {
        let ordered = self.inspect_ordered_indices();
        let page_size = self.inspect_page_size.max(1) as usize;
        let total_pages = if ordered.is_empty() {
            1
        } else {
            ordered.len().div_ceil(page_size)
        };
        let current_page = self.inspect_page.min(total_pages.saturating_sub(1));
        let visible = metadata_queue::visible_page_indices(&ordered, current_page, page_size);
        if visible.is_empty() {
            return None;
        }
        let mut bands = Vec::with_capacity(visible.len());
        for position in 0..visible.len() {
            let Some(row) = self.inspect_list_scroll.bounds_for_item(position) else {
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
    fn inspect_autoscroll_tick(&mut self, cx: &mut Context<Self>) {
        if !self.inspect_drag_active {
            return;
        }
        let Some(mouse_y) = self.inspect_drag_mouse_y else {
            return;
        };
        let Some(origin_y) = self.inspect_drag_origin_y else {
            return;
        };
        if (mouse_y - origin_y).abs() < AUTOSCROLL_DRAG_THRESHOLD {
            return;
        }
        let viewport = self.inspect_list_scroll.bounds();
        let offset = self.inspect_list_scroll.offset();
        let max = self.inspect_list_scroll.max_offset();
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
            self.inspect_list_scroll
                .set_offset(gpui::Point::new(offset.x, gpui::Pixels::from(new_y)));
            scrolled = true;
        }
        let effective_offset_y = new_y.unwrap_or_else(|| f32::from(offset.y));
        if let Some(file_index) = self.inspect_row_under_cursor(mouse_y, effective_offset_y) {
            self.inspect_drag_over(file_index, cx);
        }
        if scrolled {
            cx.notify();
        }
    }

    /// Bucle de auto-scroll continuo mientras dure el arrastre: aunque el
    /// ratón quede quieto en el borde, cada tick desplaza el scroll un paso y
    /// actualiza la selección. La generación invalida bucles anteriores si se
    /// inicia otro arrastre.
    fn inspect_start_autoscroll_loop(&mut self, cx: &mut Context<Self>) {
        self.inspect_autoscroll_generation = self.inspect_autoscroll_generation.wrapping_add(1);
        let generation = self.inspect_autoscroll_generation;
        cx.spawn(async move |this, cx| loop {
            cx.background_executor()
                .timer(Duration::from_millis(AUTOSCROLL_TICK_MS))
                .await;
            let keep_going = this.update(cx, |app, cx| {
                if app.inspect_autoscroll_generation != generation || !app.inspect_drag_active {
                    return false;
                }
                app.inspect_autoscroll_tick(cx);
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
    fn inspect_autoscroll_from_cursor(&mut self, cx: &mut Context<Self>) {
        self.inspect_autoscroll_tick(cx);
    }

    /// Extiende el arrastre: en modo reordenar mueve la fila bajo el cursor;
    /// en modo selección suma/quita la fila según el estado inicial del arrastre.
    pub(crate) fn inspect_drag_over(&mut self, index: usize, cx: &mut Context<Self>) {
        if let Some(from) = self.inspect_reorder_from {
            if let Some(to) = self.inspect_visible_position(index) {
                if to != from {
                    let base = metadata_queue::filtered_sorted_indices(
                        &self.inspect_files,
                        &self.inspect_query,
                        self.inspect_sort_by,
                        self.inspect_sort_dir,
                        self.inspect_m3u_names().as_deref(),
                    );
                    let new_order = metadata_queue::reorder_display_order(
                        &base,
                        self.inspect_display_order.as_deref(),
                        from,
                        to,
                    );
                    self.inspect_display_order = Some(new_order);
                    self.inspect_reorder_from = Some(to);
                    self.inspect_reorder_over = Some(to);
                    // En modo reordenar, mantener visible la fila arrastrada.
                    self.inspect_auto_scroll_to_visible(index);
                    cx.notify();
                }
            }
            return;
        }
        if !self.inspect_drag_active {
            return;
        }
        let Some(last) = self.inspect_drag_last else {
            return;
        };
        if last == index {
            return;
        }
        let already = self.inspect_selected.contains(&index);
        let wants_select = self.inspect_drag_selecting;
        if (wants_select && !already) || (!wants_select && already) {
            metadata_queue::toggle_selection(
                &mut self.inspect_selected,
                &mut self.inspect_ordered_selection,
                index,
            );
        }
        self.inspect_drag_last = Some(index);
        cx.notify();
    }

    pub(crate) fn inspect_end_drag(&mut self, cx: &mut Context<Self>) {
        if self.inspect_drag_active
            || self.inspect_reorder_from.is_some()
            || self.inspect_reorder_over.is_some()
        {
            self.inspect_drag_active = false;
            self.inspect_drag_last = None;
            self.inspect_drag_mouse_y = None;
            self.inspect_drag_origin_y = None;
            self.inspect_autoscroll_generation =
                self.inspect_autoscroll_generation.wrapping_add(1);
            self.inspect_reorder_from = None;
            self.inspect_reorder_over = None;
            cx.notify();
        }
    }

    /// Auto-scroll de la lista al reordenar: si la fila con `file_index` está
    /// fuera de la ventana visible, se mueve el scroll lo mínimo necesario
    /// (arriba/abajo) para dejarla a la vista.
    fn inspect_auto_scroll_to_visible(&mut self, file_index: usize) {
        let margin = px(8.0);
        let Some(position) = self.inspect_visible_row_position(file_index) else {
            return;
        };
        let Some(row) = self.inspect_list_scroll.bounds_for_item(position) else {
            return;
        };
        let viewport = self.inspect_list_scroll.bounds();
        let offset = self.inspect_list_scroll.offset();
        let max = self.inspect_list_scroll.max_offset();
        let top = viewport.top() + margin;
        let bottom = viewport.bottom() - margin;
        // `bounds_for_item` está en coordenadas de layout (sin scroll): sumar
        // el offset actual lo lleva a coordenadas de pantalla.
        let row_top = row.top() + offset.y;
        let row_bottom = row.bottom() + offset.y;
        if row_top < top {
            let target_y = (offset.y + (top - row_top)).min(px(0.0));
            self.inspect_list_scroll
                .set_offset(gpui::Point::new(offset.x, target_y));
        } else if row_bottom > bottom {
            let target_y = (offset.y - (row_bottom - bottom)).max(-max.height);
            self.inspect_list_scroll
                .set_offset(gpui::Point::new(offset.x, target_y));
        }
    }

    /// Selecciona o deselecciona todos los archivos visibles de la página.
    pub(crate) fn inspect_toggle_page_selection(&mut self, visible: &[usize], cx: &mut Context<Self>) {
        metadata_queue::toggle_selection_set(
            &mut self.inspect_selected,
            &mut self.inspect_ordered_selection,
            visible,
        );
        cx.notify();
    }

    /// Vacía la selección y el orden de selección.
    pub(crate) fn inspect_deselect_all(&mut self, cx: &mut Context<Self>) {
        metadata_queue::clear_selection(
            &mut self.inspect_selected,
            &mut self.inspect_ordered_selection,
        );
        cx.notify();
    }

    pub(crate) fn inspect_toggle_reorder(&mut self, cx: &mut Context<Self>) {
        self.inspect_reorder_enabled = !self.inspect_reorder_enabled;
        self.inspect_reorder_from = None;
        self.inspect_reorder_over = None;
        cx.notify();
    }

    pub(crate) fn inspect_toggle_expanded(&mut self, cx: &mut Context<Self>) {
        self.inspect_expanded = !self.inspect_expanded;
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
        self.inspect_display_order = None;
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
        let ordered = self.inspect_ordered_indices();
        let page_size = (self.inspect_page_size.max(1)) as usize;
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
                let count = entries.len();
                let name = path_buf
                    .file_name()
                    .map(|name| name.to_string_lossy().into_owned());
                self.inspect_m3u_entries = entries;
                self.inspect_m3u_name = name;
                self.inspect_scan_error = None;
                // Igual que Metadata: al cargar un M3U se ordena por M3U asc.
                self.inspect_sort_by = FileSortBy::M3u;
                self.inspect_sort_dir = SortDir::Asc;
                self.inspect_page = 0;
                self.inspect_display_order = None;
                self.push_log(
                    LogLevel::Info,
                    format!(
                        ".m3u cargado: {} entrada(s). Usa «Aplicar orden M3U» para ordenar la lista.",
                        count
                    ),
                );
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
        self.inspect_m3u_name = None;
        self.inspect_scan_error = None;
        // Si el orden activo era M3U, se vuelve al orden por defecto
        // (modificado desc), igual que en Metadata.
        if self.inspect_sort_by == FileSortBy::M3u {
            self.inspect_sort_by = FileSortBy::Modified;
            self.inspect_sort_dir = SortDir::Desc;
        }
        self.inspect_page = 0;
        self.inspect_display_order = None;
        cx.notify();
    }

    /// Aplica el orden del `.m3u` cargado a la lista en memoria (solo display:
    /// no se toca disco ni `mtime`, Inspect es solo lectura). Las pistas de la
    /// playlist quedan primero en orden M3U y las no listadas al final, igual
    /// que la base de `m3u_paths_in_order` en Metadata.
    pub(crate) fn inspect_apply_m3u_order(&mut self, cx: &mut Context<Self>) {
        if self.inspect_files.is_empty() {
            self.push_log(LogLevel::Warning, "Escanea una carpeta primero.".to_string());
            cx.notify();
            return;
        }
        if self.inspect_m3u_entries.is_empty() {
            self.push_log(
                LogLevel::Warning,
                "Carga primero un archivo .m3u.".to_string(),
            );
            cx.notify();
            return;
        }
        let names = metadata_queue::m3u_entry_names(&self.inspect_m3u_entries);
        let ordered_paths = metadata_queue::m3u_paths_in_order(&self.inspect_files, &names);
        if ordered_paths.is_empty() {
            cx.notify();
            return;
        }
        let order: Vec<usize> = ordered_paths
            .iter()
            .filter_map(|path| self.inspect_files.iter().position(|f| &f.path == path))
            .collect();
        self.inspect_display_order = Some(order);
        self.inspect_page = 0;
        let matched = metadata_queue::m3u_matched_count(&self.inspect_files, &names);
        self.push_log(
            LogLevel::Success,
            format!(
                "Orden M3U aplicado en memoria ({} coincidencias).",
                matched
            ),
        );
        cx.notify();
    }

    /// Aplica el orden de la selección a la lista en memoria (sin tocar disco
    /// ni `mtime`): Inspect es solo lectura. Los seleccionados quedan primero
    /// en su orden de selección (`#1, #2, …`) y el resto al final.
    pub(crate) fn inspect_apply_order_selection(&mut self, cx: &mut Context<Self>) {
        let indices: Vec<usize> = self
            .inspect_ordered_selection
            .iter()
            .filter(|index| self.inspect_selected.contains(index))
            .filter(|index| self.inspect_files.get(**index).is_some())
            .copied()
            .collect();
        if indices.is_empty() {
            self.push_log(
                LogLevel::Warning,
                "Selecciona archivos para aplicar el orden.".to_string(),
            );
            cx.notify();
            return;
        }
        let count = indices.len();
        self.inspect_display_order = Some(indices);
        self.inspect_page = 0;
        self.push_log(
            LogLevel::Info,
            format!("Orden aplicado en memoria ({count} archivo(s))."),
        );
        cx.notify();
    }

    // -----------------------------------------------------------------------
    // Render: Inspect
    // -----------------------------------------------------------------------

    pub(crate) fn render_inspect(&mut self, cx: &mut Context<Self>) -> AnyElement {
        // Seguridad en render: si la revisión quedó sin orden válido (p. ej.
        // por un escaneo nuevo), se vuelve a la lista de archivos.
        if self.inspect_reviewing
            && (self.inspect_review_order.is_empty()
                || self.inspect_review_pos >= self.inspect_review_order.len())
        {
            self.inspect_reviewing = false;
        }

        // En revisión, la cabecera es la propia pantalla «Inspect Metadata»:
        // título único (sin doble encabezado), chip ámbar «Solo lectura»,
        // contador «Canción X de Y» y badge verde «Listo» (decorativo).
        let header = if self.inspect_reviewing {
            let total = self.inspect_review_order.len();
            let pos = self.inspect_review_pos.min(total.saturating_sub(1));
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
                                .text_size(theme::ts(23.0))
                                .line_height(theme::lh(28.0))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(theme::text())
                                .child("Inspect Metadata"),
                        )
                        .child(
                            div()
                                .text_size(theme::ts(11.5))
                                .line_height(theme::lh(16.0))
                                .text_color(theme::text_secondary())
                                .child("Revisa y edita los metadatos de tu archivo."),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(8.0))
                        .flex_shrink_0()
                        .child(inspect_readonly_chip())
                        .child(
                            div()
                                .text_size(theme::ts(12.0))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(theme::text())
                                .whitespace_nowrap()
                                .child(format!("Canción {} de {}", pos + 1, total)),
                        )
                        .child(badge("Listo", crate::state::Tone::Success)),
                )
                .into_any_element()
        } else {
            self.view_header(
                "Inspect",
                "Escanea una carpeta e inspecciona las etiquetas y la portada de cada canción. Solo lectura: sin red, sin escrituras."
                    .to_string(),
                cx,
            )
            .into_any_element()
        };

        // Sección superior scrolleable: tarjeta de carpeta, errores de
        // escaneo y estado vacío. La tarjeta de ARCHIVOS va fuera (hijo
        // directo acotado) para que su pie quede siempre visible abajo, igual
        // que en Metadata.
        let mut top = div()
            .id("inspect-top")
            .flex()
            .flex_col()
            .gap(px(12.0))
            .w_full()
            .flex_shrink_0()
            .overflow_y_scroll()
            .px(px(24.0))
            .pb(px(12.0));

        // "Expandir lista" oculta la tarjeta de carpeta (M3U, recientes,
        // escaneo) para que la lista ocupe toda la pantalla. Solo cuando HAY
        // archivos: sin archivos la tarjeta debe verse siempre, o el usuario
        // queda sin forma de volver a escanear. En revisión se oculta igual
        // que en el paso de procesamiento de Metadata.
        if (!self.inspect_reviewing && !self.inspect_expanded) || self.inspect_files.is_empty() {
            top = top.child(self.render_inspect_folder_card(cx));
        }
        if let Some(error) = &self.inspect_scan_error {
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
        if self.inspect_scan_loading {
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
        } else if self.inspect_files.is_empty() {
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
                        "Soporta .mp3, .m4a, .flac, .ogg, .wav, .wma y .aac. Selecciona un archivo para inspeccionar rápido sus tags y portada.",
                    )),
            );
        }

        // La sección superior se expande solo cuando no hay tarjeta inferior
        // (si la hay, la tarjeta ocupa el espacio restante con su pie fijo).
        // La tarjeta inferior es la lista de archivos o la revisión a pantalla
        // completa, igual que el paso de procesamiento de Metadata.
        let has_files = !self.inspect_files.is_empty();
        let bottom_card: Option<Div> = if self.inspect_reviewing && has_files {
            Some(self.render_inspect_review(cx))
        } else if has_files {
            Some(self.render_inspect_list(cx))
        } else {
            None
        };
        let top = if bottom_card.is_some() {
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
        if let Some(card) = bottom_card {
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

    /// Tarjeta de carpeta: entrada + Examinar + escaneo, carpetas recientes y
    /// .M3U opcional con resumen. Idéntica a la de Metadata, solo cambia el
    /// estado (`inspect_*`) y es solo lectura.
    fn render_inspect_folder_card(&mut self, cx: &mut Context<Self>) -> Div {
        let busy = self.inspect_scan_loading;
        let recent_folders = self.inspect_recent_folders.clone();
        let m3u_loaded = self.inspect_m3u_name.is_some() || !self.inspect_m3u_entries.is_empty();
        let m3u_summary = if m3u_loaded {
            let names = self.inspect_m3u_names().unwrap_or_default();
            let matched = metadata_queue::m3u_matched_count(&self.inspect_files, &names);
            format!(
                "M3U: {} ({} entradas · {} coincidencias)",
                self.inspect_m3u_name
                    .clone()
                    .unwrap_or_else(|| "cargado".to_string()),
                self.inspect_m3u_entries.len(),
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
                            .id(SharedString::from(format!("inspect-recent-folder-{index}")))
                            .cursor_pointer()
                            .text_size(theme::ts(10.0))
                            .text_color(theme::text_secondary())
                            .hover(|style| style.text_color(theme::text()))
                            .child(folder.clone())
                            .on_click(cx.listener(
                                move |this: &mut Self, _: &ClickEvent, _window, cx| {
                                    this.apply_inspect_recent_folder(
                                        folder_for_click.clone(),
                                        cx,
                                    );
                                },
                            )),
                    )
                    .child(icon_button(
                        format!("inspect-recent-folder-remove-{index}"),
                        icons::CLOSE,
                        false,
                        false,
                        cx.listener(move |this: &mut Self, _: &ClickEvent, _window, cx| {
                            this.remove_inspect_recent_folder(&folder_for_remove, cx);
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
                        if busy { "Escaneando…" } else { "Escanear carpeta" },
                        Some(icons::SEARCH),
                        ButtonKind::Primary,
                        busy || self.inspect_folder_input.read(cx).value().trim().is_empty(),
                        cx.listener(|this: &mut Self, _: &ClickEvent, _window, cx| {
                            this.start_inspect_scan(cx);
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
                            .child(self.inspect_m3u_input.clone()),
                    )
                    .child(button(
                        "inspect-load-m3u",
                        "Cargar M3U",
                        Some(icons::MUSIC),
                        ButtonKind::Secondary,
                        busy,
                        cx.listener(|this: &mut Self, _: &ClickEvent, _window, cx| {
                            this.inspect_load_m3u(cx);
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
                        "inspect-clear-m3u",
                        "Limpiar",
                        Some(icons::CLOSE),
                        ButtonKind::Ghost,
                        false,
                        cx.listener(|this: &mut Self, _: &ClickEvent, _window, cx| {
                            this.inspect_clear_m3u(cx);
                        }),
                    )),
            );
        }
        card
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

    /// Índices de `inspect_files` filtrados y ordenados (orden visible), con el
    /// orden manual/arrastre superpuesto igual que en Metadata.
    fn inspect_ordered_indices(&self) -> Vec<usize> {
        let base = metadata_queue::filtered_sorted_indices(
            &self.inspect_files,
            &self.inspect_query,
            self.inspect_sort_by,
            self.inspect_sort_dir,
            self.inspect_m3u_names().as_deref(),
        );
        metadata_queue::apply_manual_order(&base, self.inspect_display_order.as_deref())
    }

    fn render_inspect_list(&mut self, cx: &mut Context<Self>) -> Div {
        let total = self.inspect_files.len();
        let ordered = self.inspect_ordered_indices();
        let page_size = (self.inspect_page_size.max(1)) as usize;
        let total_pages = if ordered.is_empty() {
            1
        } else {
            ordered.len().div_ceil(page_size)
        };
        let current_page = self.inspect_page.min(total_pages.saturating_sub(1));
        let start = current_page.saturating_mul(page_size);
        let end = (start + page_size).min(ordered.len());
        let visible: Vec<usize> = ordered[start..end].to_vec();
        let positions = metadata_queue::selection_positions(&self.inspect_ordered_selection);
        let some_selected = !self.inspect_selected.is_empty();
        let all_page_selected = !visible.is_empty()
            && visible
                .iter()
                .all(|index| self.inspect_selected.contains(index));
        let all_files_selected = !ordered.is_empty()
            && ordered
                .iter()
                .all(|index| self.inspect_selected.contains(index));
        let ordered_len = ordered.len();
        let expanded = self.inspect_expanded;
        let reorder_enabled = self.inspect_reorder_enabled;
        let has_m3u = !self.inspect_m3u_entries.is_empty();
        let selected_count = self.inspect_selected.len();
        let ordered_selection_count = self.inspect_ordered_selection.len();
        let query_value = self.inspect_query_input.read(cx).value().trim().to_string();

        // Cabecera compacta: resumen + expandir/contraer + reorden.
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
                    .child(
                        div()
                            .text_size(theme::ts(11.0))
                            .text_color(theme::text_secondary())
                            .truncate()
                            .child(format!(
                                "{total} archivo(s) en {}",
                                if self.inspect_scan_path.is_empty() {
                                    "la carpeta".to_string()
                                } else {
                                    self.inspect_scan_path.clone()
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
                        "inspect-toggle-expanded",
                        if expanded {
                            "Contraer lista"
                        } else {
                            "Expandir lista"
                        },
                        None,
                        ButtonKind::Secondary,
                        false,
                        cx.listener(|this: &mut Self, _: &ClickEvent, _window, cx| {
                            this.inspect_toggle_expanded(cx);
                        }),
                    ))
                    .child(button(
                        "inspect-toggle-reorder",
                        if reorder_enabled {
                            "Reordenar: activado"
                        } else {
                            "Reordenar: desactivado"
                        },
                        None,
                        ButtonKind::Secondary,
                        false,
                        cx.listener(|this: &mut Self, _: &ClickEvent, _window, cx| {
                            this.inspect_toggle_reorder(cx);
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
        // expandida, igual que en Metadata.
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
                        .child(self.inspect_query_input.clone()),
                );
            if !query_value.is_empty() {
                search_row = search_row.child(button(
                    "inspect-clear-query",
                    "Limpiar",
                    Some(icons::CLOSE),
                    ButtonKind::Ghost,
                    false,
                    cx.listener(|this: &mut Self, _: &ClickEvent, _window, cx| {
                        this.inspect_query_input
                            .update(cx, |input, cx| input.set_value(String::new(), cx));
                        this.inspect_query.clear();
                        this.inspect_page = 0;
                        this.inspect_display_order = None;
                        cx.notify();
                    }),
                ));
            }
            list = list.child(search_row);

            // Barra de orden con flechas y botón explícito asc/desc.
            let sort_button = |label: &'static str, sort_by: FileSortBy, active: bool| {
                let dir_suffix = if active {
                    match self.inspect_sort_dir {
                        SortDir::Asc => " ▲",
                        SortDir::Desc => " ▼",
                    }
                } else {
                    ""
                };
                button(
                    format!("inspect-sort-{sort_by:?}"),
                    format!("{label}{dir_suffix}"),
                    None,
                    if active {
                        ButtonKind::Tonal
                    } else {
                        ButtonKind::Ghost
                    },
                    false,
                    cx.listener(move |this: &mut Self, _: &ClickEvent, _window, cx| {
                        this.inspect_set_sort(sort_by, cx);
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
                    self.inspect_sort_by == FileSortBy::Name,
                ))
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
                .child(sort_button(
                    "Tamaño",
                    FileSortBy::Size,
                    self.inspect_sort_by == FileSortBy::Size,
                ));
            sort_row = sort_row.child(sort_button(
                "M3U",
                FileSortBy::M3u,
                self.inspect_sort_by == FileSortBy::M3u,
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
                    "inspect-select-page",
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
                            this.inspect_toggle_page_selection(&page_indices, cx);
                        })
                    },
                ));
            if ordered_len > page_size {
                let all_indices = ordered.clone();
                selection_row = selection_row.child(button(
                    "inspect-select-all",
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
                        this.inspect_toggle_page_selection(&all_indices, cx);
                    }),
                ));
            }
            if some_selected {
                selection_row = selection_row.child(button(
                    "inspect-clear-selection",
                    "Limpiar selección",
                    None,
                    ButtonKind::Ghost,
                    false,
                    cx.listener(|this: &mut Self, _: &ClickEvent, _window, cx| {
                        this.inspect_deselect_all(cx);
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

        // Filas: idénticas a Metadata (badge de posición, checkbox, miniatura,
        // nombre, tamaño y fecha) con selección por arrastre y auto-scroll.
        // Pulsar una fila además la selecciona para inspeccionar sus etiquetas
        // al instante (lo gestiona `inspect_begin_drag_select`).
        let mut rows: Vec<AnyElement> = Vec::with_capacity(visible.len());
        for &file_index in &visible {
            let Some(file) = self.inspect_files.get(file_index) else {
                continue;
            };
            let selected = self.inspect_selected.contains(&file_index);
            let position = positions.get(&file_index).copied();
            let is_drop_target = reorder_enabled
                && self.inspect_reorder_over
                    == Some(self.inspect_visible_position(file_index).unwrap_or(usize::MAX));
            rows.push(
                div()
                    .id(SharedString::from(format!("inspect-file-{file_index}")))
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
                            this.inspect_begin_drag_select(
                                file_index,
                                Some(f32::from(event.position.y)),
                                cx,
                            );
                        }),
                    )
                    .on_mouse_move(cx.listener(
                        move |this: &mut Self, event: &MouseMoveEvent, _window, cx| {
                            this.inspect_drag_mouse_y = Some(f32::from(event.position.y));
                            this.inspect_drag_over(file_index, cx);
                            this.inspect_autoscroll_from_cursor(cx);
                        },
                    ))
                    .on_mouse_up(
                        MouseButton::Left,
                        cx.listener(|this: &mut Self, _: &MouseUpEvent, _window, cx| {
                            this.inspect_end_drag(cx);
                        }),
                    )
                    .on_mouse_up_out(
                        MouseButton::Left,
                        cx.listener(|this: &mut Self, _: &MouseUpEvent, _window, cx| {
                            this.inspect_end_drag(cx);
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
                    .child(inspect_row_thumbnail(file))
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

        if visible.is_empty() && !self.inspect_files.is_empty() {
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
                .id("inspect-file-rows")
                .flex()
                .flex_col()
                .gap(px(4.0))
                .children(rows)
                .flex_1()
                .min_h(px(0.0))
                .overflow_y_scroll()
                .track_scroll(&self.inspect_list_scroll)
                .on_mouse_move(cx.listener(
                    |this: &mut Self, event: &MouseMoveEvent, _window, cx| {
                        this.inspect_drag_mouse_y = Some(f32::from(event.position.y));
                        this.inspect_autoscroll_from_cursor(cx);
                    },
                ));
            list = list.child(rows_container);
        }

        // Pie fijo: resumen + paginación + acciones (solo en memoria). Se
        // mantiene siempre visible, igual que en Metadata.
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
                                        .text_size(theme::ts(10.5))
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
                                ))
                            })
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
                            )),
                    ),
            );

        // Barra de acciones: inspección a pantalla completa (equivalente al
        // «Procesar» de Metadata, pero solo lectura) + aplicar orden solo en
        // memoria (Inspect no escribe).
        let mut actions = div()
            .w_full()
            .flex()
            .flex_row()
            .flex_wrap()
            .items_center()
            .gap(px(8.0))
            .child(button(
                "inspect-start-review",
                if some_selected {
                    format!("Inspeccionar {selected_count} canción(es)")
                } else {
                    "Selecciona canciones para inspeccionar".to_string()
                },
                Some(icons::INSPECTOR),
                ButtonKind::Primary,
                !some_selected,
                cx.listener(|this: &mut Self, _: &ClickEvent, _window, cx| {
                    this.inspect_start_review(cx);
                }),
            ))
            .child(button(
                "inspect-apply-order",
                format!("Aplicar orden ({ordered_selection_count})"),
                Some(icons::SYNC),
                ButtonKind::Secondary,
                ordered_selection_count == 0,
                cx.listener(|this: &mut Self, _: &ClickEvent, _window, cx| {
                    this.inspect_apply_order_selection(cx);
                }),
            ));
        if has_m3u {
            actions = actions.child(button(
                "inspect-apply-m3u",
                "Aplicar orden M3U",
                Some(icons::SYNC),
                ButtonKind::Secondary,
                self.inspect_files.is_empty(),
                cx.listener(|this: &mut Self, _: &ClickEvent, _window, cx| {
                    this.inspect_apply_m3u_order(cx);
                }),
            ));
        }
        actions = actions.child(
            div()
                .text_size(theme::ts(10.5))
                .text_color(theme::text_disabled())
                .child("Solo lectura: el orden y la selección quedan en memoria; no se escribe en disco."),
        );
        footer = footer.child(actions);

        // Tarjeta: cabecera + herramientas, lista scrolleable y pie fijo, con
        // la misma estructura que la tarjeta de ARCHIVOS de Metadata.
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

    /// Pantalla de revisión de una canción: tarjeta de archivo con barra de
    /// progreso, grilla de tres tarjetas (portada, metadatos, letras) y pie
    /// fijo de solo lectura con navegación. La cabecera la provee `render_inspect`.
    fn render_inspect_review(&mut self, cx: &mut Context<Self>) -> Div {
        let total = self.inspect_review_order.len();
        let pos = self.inspect_review_pos.min(total.saturating_sub(1));
        let file = self
            .inspect_review_current_index()
            .and_then(|index| self.inspect_files.get(index).cloned());

        let mut card = div()
            .w_full()
            .flex()
            .flex_col()
            .gap(px(14.0))
            .flex_1()
            .min_h(px(0.0));

        let Some(file) = file else {
            return card.child(hint("No hay canciones que inspeccionar."));
        };

        // Tarjeta de archivo: nombre del archivo y barra de progreso del avance
        // de la revisión (mismo mecanismo que antes, en tarjeta propia).
        let progress = if total > 0 {
            ((pos + 1) as f32 / total as f32 * 100.0).clamp(0.0, 100.0)
        } else {
            0.0
        };
        let file_card = div()
            .w_full()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(10.0))
            .p(px(14.0))
            .rounded(px(theme::CONTAINER_RADIUS))
            .bg(theme::surface())
            .border_1()
            .border_color(theme::border())
            .flex_shrink_0()
            .child(svg_icon(icons::MUSIC, 15.0, theme::accent()))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(6.0))
                    .flex_1()
                    .min_w(px(0.0))
                    .child(
                        div()
                            .text_size(theme::ts(12.0))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme::text())
                            .truncate()
                            .child(file.name.clone()),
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
                                    .w(gpui::relative(progress / 100.0))
                                    .rounded(px(2.0))
                                    .bg(theme::accent()),
                            ),
                    ),
            );
        card = card.child(file_card);

        // Cuerpo: columna scrolleable con la grilla de tres tarjetas, o estado
        // de error/carga mientras se lee el archivo.
        let local = self.inspect_local.clone();

        let body = match &local {
            Some(local) => {
                let tags = &local.tags;
                // La grilla ocupa todo el alto disponible: las tres tarjetas
                // se estiran a la misma altura y reparten su contenido, en vez
                // de quedar compactas arriba con un hueco muerto debajo.
                let grid = div()
                    .flex()
                    .flex_row()
                    .gap(px(12.0))
                    .w_full()
                    .flex_1()
                    .min_h(theme::sz(420.0));

                // Tarjeta 1: portada embebida + dimensiones/tamaño. Ocupa más
                // ancho que la tarjeta de letras para dar protagonismo a la
                // portada; metadatos se queda con el resto.
                let mut cover_card = div()
                    .flex()
                    .flex_col()
                    .gap(px(10.0))
                    .w(gpui::relative(0.32))
                    .min_w(px(240.0))
                    .max_w(px(560.0))
                    .flex_shrink_0()
                    .p(px(14.0))
                    .rounded(px(theme::CONTAINER_RADIUS))
                    .bg(theme::surface())
                    .border_1()
                    .border_color(theme::border())
                    .child(inspect_card_title(icons::MUSIC, "Embedded cover"));
                let embedded_label = local.cover.as_ref().map(|cover| {
                    let dimension = format!("{} × {} px", cover.width, cover.height);
                    let details = format!(
                        "{} · {}",
                        cover
                            .format
                            .as_deref()
                            .unwrap_or("?")
                            .to_uppercase(),
                        format_file_size(cover.size_bytes as u64)
                    );
                    (dimension, details)
                });
                let has_cover = local.cover.is_some();
                // Marco de la portada: caja del tamaño exacto de la imagen
                // escalada. Se calcula con el viewport (ancho de la tarjeta y
                // alto disponible) y la relación de aspecto real de la portada:
                // se ve completa, sin recortes ni barras, y deja sitio a la
                // ficha técnica de debajo sea cual sea la escala de fuente.
                let viewport_w = f32::from(self.viewport_size.width).max(1.0);
                let viewport_h = f32::from(self.viewport_size.height).max(1.0);
                let content_w = (viewport_w - 48.0).max(0.0);
                let card_w = (content_w * 0.32).clamp(240.0, 560.0);
                let inner_w = (card_w - 28.0).max(80.0);
                let max_h = (viewport_h * 0.42).clamp(140.0, 460.0);
                let aspect = local
                    .cover
                    .as_ref()
                    .map(|cover| {
                        if cover.height == 0 {
                            1.0
                        } else {
                            cover.width as f32 / cover.height as f32
                        }
                    })
                    .unwrap_or(1.0)
                    .clamp(0.25, 4.0);
                let box_w = inner_w.min(max_h * aspect);
                let box_h = (box_w / aspect).min(max_h);
                let cover_frame = div()
                    .w_full()
                    .flex_shrink_0()
                    .flex()
                    .justify_center()
                    .when_some(local.cover.as_ref(), |row, cover| {
                        let format =
                            ImageFormat::from_mime_type(&cover.mime).unwrap_or(ImageFormat::Png);
                        let image = Image::from_bytes(format, cover.data.clone());
                        row.child(
                            div()
                                .w(px(box_w))
                                .h(px(box_h))
                                .flex_shrink_0()
                                .rounded(px(10.0))
                                .bg(theme::elevated())
                                .border_1()
                                .border_color(theme::border())
                                .overflow_hidden()
                                .child(
                                    img(ImageSource::Image(std::sync::Arc::new(image)))
                                        .w_full()
                                        .h_full()
                                        .rounded(px(10.0))
                                        .object_fit(ObjectFit::Contain),
                                ),
                        )
                    })
                    .when(!has_cover, |row| {
                        row.child(
                            div()
                                .w_full()
                                .h(theme::sz(180.0))
                                .rounded(px(10.0))
                                .bg(theme::bg())
                                .flex()
                                .items_center()
                                .justify_center()
                                .child(svg_icon(icons::MUSIC, 32.0, theme::text_disabled())),
                        )
                    });
                cover_card = cover_card.child(cover_frame)
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(2.0))
                            .when_some(
                                embedded_label,
                                |column, (dimension, details)| {
                                    column
                                        .child(
                                            div()
                                                .text_size(theme::ts(11.5))
                                                .font_weight(FontWeight::MEDIUM)
                                                .text_color(theme::text())
                                                .child(dimension),
                                        )
                                        .child(
                                            div()
                                                .text_size(theme::ts(10.0))
                                                .text_color(theme::text_secondary())
                                                .child(details),
                                        )
                                },
                            )
                            .when(!has_cover, |column| {
                                column.child(
                                    div()
                                        .text_size(theme::ts(10.5))
                                        .text_color(theme::text_disabled())
                                        .child("Sin portada embebida"),
                                )
                            }),
                    );

                // Pie de la tarjeta de portada: ficha técnica del archivo. Sirve
                // para que la columna izquierda aproveche el alto completo en
                // ventanas grandes en vez de dejar un hueco muerto.
                let folder_label = file
                    .path
                    .parent()
                    .map(|parent| parent.display().to_string())
                    .unwrap_or_else(|| "–".to_string());
                cover_card = cover_card
                    .child(div().flex_1().min_h(px(0.0)))
                    .child(
                        div()
                            .w_full()
                            .flex()
                            .flex_col()
                            .gap(px(6.0))
                            .pt(px(10.0))
                            .border_t_1()
                            .border_color(theme::border())
                            .child(inspect_detail_row("ARCHIVO", &file.name))
                            .child(inspect_detail_row("CARPETA", &folder_label))
                            .child(inspect_detail_row(
                                "TAMAÑO",
                                &format_file_size(file.size_bytes),
                            ))
                            .child(inspect_detail_row(
                                "MODIFICADO",
                                &format_list_date(file.mtime_ms),
                            )),
                    );

                // Tarjeta 2: metadatos del archivo, en cajas de campo (título y
                // artista a ancho completo; el resto, pares de dos columnas).
                let mut metadata_card = div()
                    .flex()
                    .flex_col()
                    .gap(px(8.0))
                    .flex_1()
                    .min_w(px(0.0))
                    .p(px(14.0))
                    .rounded(px(theme::CONTAINER_RADIUS))
                    .bg(theme::surface())
                    .border_1()
                    .border_color(theme::border())
                    .child(inspect_card_title(icons::FILE, "Metadatos del archivo"))
                    .child(inspect_field_box(
                        icons::MUSIC,
                        "TÍTULO",
                        &inspect_field_value(&tags.title),
                    ))
                    .child(inspect_field_box(
                        icons::MUSIC,
                        "ARTISTA",
                        &inspect_field_value(&tags.artist),
                    ))
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .gap(px(8.0))
                            .flex_1()
                            .min_h(px(0.0))
                            .child(inspect_field_box(
                                icons::MUSIC,
                                "ÁLBUM",
                                &inspect_field_value(&tags.album),
                            ))
                            .child(inspect_field_box(
                                icons::MUSIC,
                                "ÁLBUM ARTISTA",
                                &inspect_field_value(&tags.album_artist),
                            )),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .gap(px(8.0))
                            .flex_1()
                            .min_h(px(0.0))
                            .child(inspect_field_box(
                                icons::MUSIC,
                                "GÉNERO",
                                &inspect_field_value(&tags.genre),
                            ))
                            .child(inspect_field_box(
                                icons::MUSIC,
                                "AÑO",
                                &inspect_field_value(
                                    &tags.year.map(|v| v.to_string()).unwrap_or_default(),
                                ),
                            )),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .gap(px(8.0))
                            .flex_1()
                            .min_h(px(0.0))
                            .child(inspect_field_box(
                                icons::MUSIC,
                                "TRACK",
                                &inspect_field_value(
                                    &tags.track_number.map(|v| v.to_string()).unwrap_or_default(),
                                ),
                            ))
                            .child(inspect_field_box(
                                icons::MUSIC,
                                "DISC",
                                &inspect_field_value(
                                    &tags.disc_number.map(|v| v.to_string()).unwrap_or_default(),
                                ),
                            )),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .gap(px(8.0))
                            .flex_1()
                            .min_h(px(0.0))
                            .child(inspect_field_box(
                                icons::MUSIC,
                                "DURACIÓN",
                                &duration_of(local.duration_ms),
                            ))
                            .child(inspect_field_box(
                                icons::MUSIC,
                                "ISRC",
                                &inspect_field_value(&tags.isrc),
                            )),
                    );
                if !tags.composer.is_empty() {
                    metadata_card = metadata_card.child(inspect_field_box(
                        icons::MUSIC,
                        "COMPOSITOR",
                        &inspect_field_value(&tags.composer),
                    ));
                }

                // Tarjeta 3: letras del archivo en bloque monoespaciado.
                let lyrics_content = if tags.lyrics.is_empty() {
                    div()
                        .flex()
                        .flex_col()
                        .items_center()
                        .justify_center()
                        .gap(px(6.0))
                        .flex_1()
                        .min_h(px(0.0))
                        .py(px(24.0))
                        .child(svg_icon(icons::MUSIC, 22.0, theme::text_disabled()))
                        .child(
                            div()
                                .text_size(theme::ts(10.5))
                                .text_color(theme::text_disabled())
                                .child("Sin letras"),
                        )
                } else {
                    div()
                        .text_size(theme::ts(10.5))
                        .line_height(theme::lh(17.0))
                        .font_family("Consolas")
                        .text_color(theme::text())
                        .whitespace_normal()
                        .child(tags.lyrics.clone())
                };
                let lyrics_card = div()
                    .flex()
                    .flex_col()
                    .gap(px(10.0))
                    .w(gpui::relative(0.22))
                    .min_w(px(190.0))
                    .flex_shrink_0()
                    .p(px(14.0))
                    .rounded(px(theme::CONTAINER_RADIUS))
                    .bg(theme::surface())
                    .border_1()
                    .border_color(theme::border())
                    .child(inspect_card_title(icons::FILE, "Letras LRC"))
                    .child(
                        // El bloque crece con la tarjeta: el texto LRC scrollea
                        // dentro en vez de desbordar la tarjeta.
                        div()
                            .id("inspect-review-lyrics")
                            .w_full()
                            .flex_1()
                            .min_h(px(0.0))
                            .p(px(12.0))
                            .rounded(px(theme::CONTROL_RADIUS))
                            .bg(theme::bg())
                            .border_1()
                            .border_color(theme::border())
                            .overflow_y_scroll()
                            .child(lyrics_content),
                    );

                grid.child(cover_card).child(metadata_card).child(lyrics_card)
                    .into_any_element()
            }
            None => {
                if let Some(error) = &self.inspect_local_error {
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
                                .flex_1()
                                .min_w(px(0.0))
                                .text_size(theme::ts(11.5))
                                .text_color(theme::error())
                                .whitespace_normal()
                                .child(format!("No se pudo leer el archivo: {error}")),
                        )
                        .child(button(
                            "inspect-retry-read",
                            "Reintentar",
                            Some(icons::SYNC),
                            ButtonKind::Secondary,
                            self.inspect_local_loading,
                            cx.listener(|this: &mut Self, _: &ClickEvent, _window, cx| {
                                this.inspect_retry_local_read(cx);
                            }),
                        ))
                        .into_any_element()
                } else {
                    div()
                        .flex()
                        .flex_col()
                        .items_center()
                        .gap(px(8.0))
                        .p(px(24.0))
                        .rounded(px(theme::CONTAINER_RADIUS))
                        .bg(theme::surface())
                        .border_1()
                        .border_color(theme::border())
                        .child(svg_icon(icons::INSPECTOR, 24.0, theme::text_disabled()))
                        .child(
                            div()
                                .text_size(theme::ts(12.0))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(theme::text_secondary())
                                .child("Leyendo etiquetas…"),
                        )
                        .into_any_element()
                }
            }
        };
        let body = div()
            .id("inspect-review-body")
            .flex()
            .flex_col()
            .gap(px(12.0))
            .flex_1()
            .min_h(px(0.0))
            .overflow_y_scroll()
            .child(body);
        card = card.child(body);

        // Pie fijo: nota de solo lectura + navigation prev/next, y un ghost
        // para volver a la lista de archivos.
        let footer = div()
            .w_full()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(10.0))
            .p(px(10.0))
            .rounded(px(theme::CONTAINER_RADIUS))
            .bg(theme::surface())
            .border_1()
            .border_color(theme::border())
            .flex_shrink_0()
            .child(svg_icon(icons::INFO, 15.0, theme::text_secondary()))
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.0))
                    .text_size(theme::ts(10.5))
                    .text_color(theme::text_secondary())
                    .whitespace_normal()
                    .child(
                        "Vista de solo lectura. «Siguiente» avanza a la siguiente canción sin escribir en disco ni cambiar su fecha de modificación.",
                    ),
            )
            .child(
                button(
                    "inspect-review-back",
                    "Volver a archivos",
                    None,
                    ButtonKind::Ghost,
                    false,
                    cx.listener(|this: &mut Self, _: &ClickEvent, _window, cx| {
                        this.inspect_review_back(cx);
                    }),
                ),
            )
            .child(button(
                "inspect-review-prev",
                "Anterior",
                None,
                ButtonKind::Secondary,
                pos == 0,
                cx.listener(|this: &mut SoniqApp, _: &ClickEvent, _window, cx| {
                    this.inspect_review_prev(cx);
                }),
            ))
            .child(button(
                "inspect-review-next",
                "Siguiente",
                None,
                ButtonKind::Primary,
                pos + 1 >= total,
                cx.listener(|this: &mut SoniqApp, _: &ClickEvent, _window, cx| {
                    this.inspect_review_next(cx);
                }),
            ));
        card = card.child(footer);
        card
    }
}

/// Miniatura de la fila: Inspect no guarda portadas por archivo en caché,
/// solo la del seleccionado (`inspect_local`); el resto usa placeholder.
fn inspect_row_thumbnail(file: &AudioFileEntry) -> AnyElement {
    let _ = file;
    download_ui::thumbnail(None::<&str>, 32.0)
}

/// Chip ámbar «Solo lectura» de la cabecera de revisión (referencia de diseño:
/// pill con icono de candado y fondo tintado, sin efectos neón).
fn inspect_readonly_chip() -> Div {
    div()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(5.0))
        .h(px(24.0))
        .px(px(9.0))
        .rounded(px(999.0))
        .bg(theme::warning().opacity(0.12))
        .border_1()
        .border_color(theme::warning().opacity(0.25))
        .text_size(theme::ts(10.5))
        .font_weight(FontWeight::MEDIUM)
        .text_color(theme::warning())
        .whitespace_nowrap()
        .flex_shrink_0()
        .child(svg_icon(icons::WARNING, 12.0, theme::warning()))
        .child("Solo lectura")
}

/// Título de tarjeta de la revisión: icono pequeño + texto de 12 px medio.
fn inspect_card_title(icon: &'static [u8], title: &'static str) -> Div {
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

/// Caja de campo de solo lectura: etiqueta mayúscula con icono y valor, sobre
/// superficie elevada con borde de 1 px (radio `CONTROL_RADIUS`).
fn inspect_field_box(icon: &'static [u8], label: &'static str, value: &str) -> Div {
    div()
        .flex()
        .flex_col()
        .gap(px(4.0))
        .flex_1()
        .min_w(px(0.0))
        .p(px(10.0))
        .rounded(px(theme::CONTROL_RADIUS))
        .bg(theme::elevated())
        .border_1()
        .border_color(theme::border())
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(5.0))
                .child(svg_icon(icon, 11.0, theme::text_disabled()))
                .child(
                    div()
                        .text_size(theme::ts(9.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme::text_disabled())
                        .child(label),
                ),
        )
        .child(
            // El valor fluye a varias líneas (`whitespace_normal`); NO usar
            // `.truncate()` aquí: en GPUI 0.2.2 `truncate()` redefine el
            // `white_space` a `nowrap` + elipsis y colapsa el texto a "…"
            // cuando el ancho disponible se estrecha (T6 del plan general).
            div()
                .text_size(theme::ts(11.0))
                .line_height(theme::lh(16.0))
                .text_color(theme::text())
                .whitespace_normal()
                .child(value.to_string()),
        )
}

/// Fila compacta de la ficha del archivo: etiqueta corta + valor truncado.
fn inspect_detail_row(label: &'static str, value: &str) -> Div {
    div()
        .w_full()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(8.0))
        .child(
            div()
                .w(px(76.0))
                .flex_shrink_0()
                .text_size(theme::ts(9.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(theme::text_disabled())
                .child(label),
        )
        .child(
            div()
                .flex_1()
                .min_w(px(0.0))
                .text_size(theme::ts(10.0))
                .text_color(theme::text_secondary())
                .truncate()
                .child(value.to_string()),
        )
}

/// Valor de un campo de metadatos; `–` si está vacío (mismo fallback que antes).
fn inspect_field_value(value: &str) -> String {
    if value.is_empty() {
        "–".to_string()
    } else {
        value.to_string()
    }
}

/// Duración en `m:ss`; `0` significa no disponible.
fn duration_of(duration_ms: i64) -> String {
    if duration_ms > 0 {
        format_minutes_seconds(duration_ms)
    } else {
        "–".to_string()
    }
}

/// Convierte una ruta en un `String`Owned para el mensaje.
fn path_for_message(folder: String) -> String {
    folder
}

// -------------------------------------------------------------------------
// Render: navegador de carpetas de Inspect
// -------------------------------------------------------------------------

impl SoniqApp {
    pub(crate) fn render_inspect_folder_browser(
        &mut self,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if !self.inspect_folder_browser_open {
            return None;
        }
        let path = self.inspect_folder_browser_path.clone();
        let parent = self.inspect_folder_browser_parent.clone();
        let folders: Vec<FolderItem> = self.inspect_folder_browser_folders.clone();
        let error = self.inspect_folder_browser_error.clone();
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
                "inspect-folder-browser-close",
                icons::CLOSE,
                false,
                false,
                cx.listener(|this: &mut SoniqApp, _: &ClickEvent, _window, cx| {
                    this.close_inspect_folder_browser(cx);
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
                "inspect-folder-browser-up",
                "Subir un nivel",
                Some(icons::FOLDER),
                ButtonKind::Ghost,
                false,
                cx.listener(|this: &mut SoniqApp, _: &ClickEvent, _window, cx| {
                    this.inspect_folder_browser_up(cx);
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
            .id("inspect-folder-browser-list")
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
                        .id(SharedString::from(format!("inspect-folder-browser-item-{index}")))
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
                                this.browse_inspect_folder_to(&folder_path, cx);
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
                "inspect-folder-browser-cancel",
                "Cancelar",
                None,
                ButtonKind::Ghost,
                false,
                cx.listener(|this: &mut SoniqApp, _: &ClickEvent, _window, cx| {
                    this.close_inspect_folder_browser(cx);
                }),
            ))
            .child(div().flex_1())
            .child(button(
                "inspect-folder-browser-select",
                "Seleccionar esta carpeta",
                Some(icons::APPROVE),
                ButtonKind::Primary,
                !can_select,
                cx.listener(|this: &mut SoniqApp, _: &ClickEvent, _window, cx| {
                    this.inspect_folder_browser_select(cx);
                }),
            ));

        let card = div()
            .id("inspect-folder-browser-card")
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
                    this.close_inspect_folder_browser(cx);
                },
            ))
            .child(header)
            .child(body)
            .child(footer);

        Some(
            div()
                .id("inspect-folder-browser-backdrop")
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
