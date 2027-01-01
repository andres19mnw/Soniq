//! Pantalla de configuración de una playlist M3U (Etapa 9.3): formulario
//! editable (título, URL de YouTube, carpeta vinculada y `.m3u`), selectores
//! al clic (carpeta con crear/desvincular; `.m3u`/`.m3u8` por carpeta o
//! archivo) y guardado con validación, persistencia en SQLite y aviso de
//! conflicto cuando el `.m3u` cambió en disco (nunca sobrescribir sin
//! confirmar).

use std::fs;
use std::path::Path;

use gpui::{
    div, prelude::*, px, AnyElement, ClickEvent, Context, FontWeight, InteractiveElement,
    IntoElement, ParentElement, SharedString, Styled,
};

use crate::downloads::{self, FolderItem};
use crate::state::{self, Operation};
use crate::{
    button, hint, icon_button, inspector_label, section_label, svg_icon, ButtonKind, PlaylistRoute,
    SoniqApp,
};
use crate::{icons, theme};

/// Resultado de navegar una carpeta en el selector del `.m3u`: subcarpetas +
/// archivos `.m3u`/`.m3u8`.
struct M3uLocation {
    path: String,
    parent: Option<String>,
    folders: Vec<FolderItem>,
    files: Vec<FolderItem>,
}

fn display_path(path: &Path) -> String {
    soniq_storage::normalize_path_display(&path.to_string_lossy())
}

/// Lista unidades (ruta vacía) o el contenido de un directorio filtrando a
/// carpetas y archivos `.m3u`/`.m3u8`. Síncrono como el resto de navegadores
/// de carpetas (sin procesos externos ni HTTP).
fn browse_m3u_location(path: &str) -> Result<M3uLocation, String> {
    let trimmed = path.trim();
    if trimmed.is_empty() {
        let mut folders = Vec::new();
        #[cfg(windows)]
        {
            for letter in b'A'..=b'Z' {
                let drive = format!("{}:\\", letter as char);
                if Path::new(&drive).exists() {
                    folders.push(FolderItem {
                        name: drive.clone(),
                        path: drive,
                    });
                }
            }
        }
        return Ok(M3uLocation {
            path: String::new(),
            parent: None,
            folders,
            files: Vec::new(),
        });
    }

    let target = Path::new(trimmed);
    if !target.is_dir() {
        return Err(format!("No es una carpeta válida: {}", target.display()));
    }
    let path_display = display_path(target);
    let parent = target
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty() && *parent != target)
        .map(display_path);

    let entries = fs::read_dir(target)
        .map_err(|error| format!("no se pudo leer la carpeta {}: {error}", target.display()))?;
    let mut folders = Vec::new();
    let mut files = Vec::new();
    for entry in entries.flatten() {
        let entry_path = entry.path();
        let Some(name) = entry_path.file_name().and_then(|name| name.to_str()) else {
            continue;
        };
        if name.starts_with('.') {
            continue;
        }
        if entry_path.is_dir() {
            folders.push(FolderItem {
                name: name.to_string(),
                path: display_path(&entry_path),
            });
        } else {
            let extension = entry_path
                .extension()
                .and_then(|extension| extension.to_str())
                .unwrap_or_default()
                .to_ascii_lowercase();
            if extension == "m3u" || extension == "m3u8" {
                files.push(FolderItem {
                    name: name.to_string(),
                    path: display_path(&entry_path),
                });
            }
        }
    }
    folders.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
    files.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
    Ok(M3uLocation {
        path: path_display,
        parent,
        folders,
        files,
    })
}

impl SoniqApp {
    // ------------------------------------------------------------------
    // Guardado / reversión del formulario
    // ------------------------------------------------------------------

    /// Valida y guarda la configuración de `playlist_id` en un hilo de fondo.
    /// `force = true` salta el aviso de conflicto del `.m3u` (usuario ya
    /// confirmó en el modal). Nunca reescribe el contenido del `.m3u`.
    pub(crate) fn save_playlist_config(
        &mut self,
        playlist_id: i64,
        force: bool,
        cx: &mut Context<Self>,
    ) {
        if self.busy.is_some() {
            return;
        }
        let request = state::PlaylistConfigRequest {
            title: self.playlist_config_title.read(cx).value(),
            youtube_url: self.playlist_config_url.read(cx).value(),
            linked_folder: self.playlist_config_folder.read(cx).value(),
            m3u_path: self.playlist_config_m3u.read(cx).value(),
        };
        // Validación local rápida (función pura, sin I/O) para dar feedback
        // inmediato antes de lanzar el worker.
        if let Err(error) = state::validate_playlist_config(&request) {
            self.playlist_config_error = Some(error);
            cx.notify();
            return;
        }
        self.playlist_config_error = None;
        self.playlist_config_playlist_id = Some(playlist_id);
        self.busy = Some(Operation::SaveConfig);
        state::spawn_save_playlist_configuration(
            self.db_path.clone(),
            playlist_id,
            request,
            self.playlist_config_baseline.clone(),
            force,
            self.tx.clone(),
        );
        cx.notify();
    }

    /// `Cancelar`: restaura los valores guardados en el formulario.
    pub(crate) fn revert_playlist_config_form(&mut self, cx: &mut Context<Self>) {
        if let Some(playlist_id) = self.playlist_config_playlist_id {
            if let Some(summary) = self
                .playlists
                .iter()
                .find(|summary| summary.record.id == playlist_id)
                .cloned()
            {
                let title = summary.record.title.clone();
                let url = summary.youtube_url.clone();
                let folder = summary.record.linked_folder.clone().unwrap_or_default();
                let m3u_path = summary.record.m3u_path.clone();
                let _ = self
                    .playlist_config_title
                    .update(cx, |input, cx| input.set_value(title, cx));
                let _ = self
                    .playlist_config_url
                    .update(cx, |input, cx| input.set_value(url, cx));
                let _ = self
                    .playlist_config_folder
                    .update(cx, |input, cx| input.set_value(folder, cx));
                let _ = self
                    .playlist_config_m3u
                    .update(cx, |input, cx| input.set_value(m3u_path, cx));
            }
        }
        self.playlist_config_error = None;
        cx.notify();
    }

    /// `Volver`/`Esc`: sale de la configuración hacia el origen (detalle o
    /// lista) sin guardar cambios.
    pub(crate) fn leave_playlist_settings(&mut self, cx: &mut Context<Self>) {
        if self.playlist_config_from_detail {
            self.playlist_route = PlaylistRoute::Detail;
        } else {
            self.playlist_route = PlaylistRoute::List;
        }
        self.playlist_config_playlist_id = None;
        self.playlist_config_error = None;
        self.close_playlist_config_browsers(cx);
        cx.notify();
    }

    /// Cierra los dos selectores (carpeta y `.m3u`) si están abiertos.
    pub(crate) fn close_playlist_config_browsers(&mut self, cx: &mut Context<Self>) {
        if self.playlist_folder_browser_open {
            self.close_playlist_config_folder_browser(cx);
        }
        if self.playlist_m3u_browser_open {
            self.close_playlist_config_m3u_browser(cx);
        }
    }

    // ------------------------------------------------------------------
    // Selector de carpeta vinculada
    // ------------------------------------------------------------------

    pub(crate) fn open_playlist_config_folder_browser(&mut self, cx: &mut Context<Self>) {
        let typed = self.playlist_config_folder.read(cx).value();
        let typed = typed.trim().to_string();
        self.playlist_folder_browser_open = true;
        self.playlist_folder_browser_error = None;
        self.playlist_folder_create_error = None;
        let _ = self
            .playlist_folder_create_name
            .update(cx, |input, cx| input.set_value(String::new(), cx));
        if !typed.is_empty() && Path::new(&typed).is_dir() {
            self.playlist_config_browse_folder_to(&typed, cx);
        } else {
            self.playlist_config_browse_folder_to("", cx);
        }
    }

    pub(crate) fn playlist_config_browse_folder_to(
        &mut self,
        path: &str,
        cx: &mut Context<Self>,
    ) {
        match downloads::browse_folders(path) {
            Ok(result) => {
                self.playlist_folder_browser_path = result.path;
                self.playlist_folder_browser_parent = result.parent;
                self.playlist_folder_browser_folders = result.folders;
                self.playlist_folder_browser_error = None;
            }
            Err(error) => {
                self.playlist_folder_browser_error = Some(error);
                self.playlist_folder_browser_folders.clear();
            }
        }
        cx.notify();
    }

    pub(crate) fn playlist_config_folder_browser_up(&mut self, cx: &mut Context<Self>) {
        if let Some(parent) = self.playlist_folder_browser_parent.clone() {
            self.playlist_config_browse_folder_to(&parent, cx);
        }
    }

    /// Crea la carpeta nombrada dentro de la ruta actual del navegador y
    /// navega hacia ella.
    pub(crate) fn playlist_config_create_folder(&mut self, cx: &mut Context<Self>) {
        let name = self.playlist_folder_create_name.read(cx).value();
        let name = name.trim().to_string();
        if name.is_empty() {
            self.playlist_folder_create_error =
                Some("Escribe un nombre de carpeta.".to_string());
            cx.notify();
            return;
        }
        if name.contains(['\\', '/', ':', '*', '?', '"', '<', '>', '|']) {
            self.playlist_folder_create_error = Some(
                "El nombre no puede contener \\ / : * ? \" < > |".to_string(),
            );
            cx.notify();
            return;
        }
        let base = self.playlist_folder_browser_path.clone();
        if base.trim().is_empty() {
            self.playlist_folder_create_error = Some(
                "Entra en una unidad o carpeta antes de crear una nueva.".to_string(),
            );
            cx.notify();
            return;
        }
        let target = Path::new(&base).join(&name);
        match fs::create_dir(&target) {
            Ok(()) => {
                let _ = self
                    .playlist_folder_create_name
                    .update(cx, |input, cx| input.set_value(String::new(), cx));
                self.playlist_folder_create_error = None;
                let created = display_path(&target);
                self.playlist_config_browse_folder_to(&created, cx);
            }
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                self.playlist_folder_create_error =
                    Some(format!("Ya existe «{name}» en esa carpeta."));
            }
            Err(error) => {
                self.playlist_folder_create_error =
                    Some(format!("No se pudo crear «{name}»: {error}"));
            }
        }
        cx.notify();
    }

    pub(crate) fn playlist_config_folder_browser_select(&mut self, cx: &mut Context<Self>) {
        let path = self.playlist_folder_browser_path.clone();
        if path.trim().is_empty() {
            return;
        }
        let _ = self
            .playlist_config_folder
            .update(cx, |input, cx| input.set_value(path, cx));
        self.playlist_config_error = None;
        self.close_playlist_config_folder_browser(cx);
    }

    /// `Desvincular`: deja el campo de carpeta vacío (la playlist queda solo
    /// con `.m3u`/SQLite; los audios no se tocan).
    pub(crate) fn playlist_config_unlink_folder(&mut self, cx: &mut Context<Self>) {
        let _ = self
            .playlist_config_folder
            .update(cx, |input, cx| input.set_value(String::new(), cx));
        self.playlist_config_error = None;
        cx.notify();
    }

    pub(crate) fn close_playlist_config_folder_browser(&mut self, cx: &mut Context<Self>) {
        self.playlist_folder_browser_open = false;
        self.playlist_folder_browser_error = None;
        self.playlist_folder_create_error = None;
        self.playlist_folder_browser_folders.clear();
        cx.notify();
    }

    // ------------------------------------------------------------------
    // Selector de archivo/ubicación del .m3u
    // ------------------------------------------------------------------

    pub(crate) fn open_playlist_config_m3u_browser(&mut self, cx: &mut Context<Self>) {
        let typed = self.playlist_config_m3u.read(cx).value();
        let typed = typed.trim().to_string();
        self.playlist_m3u_browser_open = true;
        self.playlist_m3u_browser_error = None;
        // Si el valor actual es un archivo existente, empezar en su carpeta;
        // si es una carpeta, navegarla; si no, empezar por las unidades.
        let start = if typed.is_empty() {
            String::new()
        } else {
            let path = Path::new(&typed);
            if path.is_file() {
                path.parent()
                    .map(display_path)
                    .unwrap_or_default()
            } else if path.is_dir() {
                typed.clone()
            } else {
                String::new()
            }
        };
        self.playlist_config_browse_m3u_to(&start, cx);
    }

    pub(crate) fn playlist_config_browse_m3u_to(&mut self, path: &str, cx: &mut Context<Self>) {
        match browse_m3u_location(path) {
            Ok(result) => {
                self.playlist_m3u_browser_path = result.path;
                self.playlist_m3u_browser_parent = result.parent;
                self.playlist_m3u_browser_folders = result.folders;
                self.playlist_m3u_browser_files = result.files;
                self.playlist_m3u_browser_error = None;
            }
            Err(error) => {
                self.playlist_m3u_browser_error = Some(error);
                self.playlist_m3u_browser_folders.clear();
                self.playlist_m3u_browser_files.clear();
            }
        }
        cx.notify();
    }

    pub(crate) fn playlist_config_m3u_browser_up(&mut self, cx: &mut Context<Self>) {
        if let Some(parent) = self.playlist_m3u_browser_parent.clone() {
            self.playlist_config_browse_m3u_to(&parent, cx);
        }
    }

    pub(crate) fn playlist_config_m3u_browser_select_file(
        &mut self,
        path: String,
        cx: &mut Context<Self>,
    ) {
        let _ = self
            .playlist_config_m3u
            .update(cx, |input, cx| input.set_value(path, cx));
        self.playlist_config_error = None;
        self.close_playlist_config_m3u_browser(cx);
    }

    pub(crate) fn close_playlist_config_m3u_browser(&mut self, cx: &mut Context<Self>) {
        self.playlist_m3u_browser_open = false;
        self.playlist_m3u_browser_error = None;
        self.playlist_m3u_browser_folders.clear();
        self.playlist_m3u_browser_files.clear();
        cx.notify();
    }

    // ------------------------------------------------------------------
    // Render: pantalla de configuración
    // ------------------------------------------------------------------

    pub(crate) fn render_playlist_settings_route(
        &mut self,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let busy = self.busy.is_some();
        let error = self.playlist_config_error.clone();
        let playlist_id = self
            .playlist_config_playlist_id
            .or(self.selected_playlist_id);

        let top_bar = div()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(10.0))
            .px(px(24.0))
            .pt(px(16.0))
            .pb(px(10.0))
            .w_full()
            .flex_shrink_0()
            .child(button(
                "playlist-route-back",
                "Volver",
                None,
                ButtonKind::Secondary,
                false,
                cx.listener(|this: &mut Self, _: &ClickEvent, _window, cx| {
                    this.leave_playlist_settings(cx);
                }),
            ))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_baseline()
                    .gap(px(10.0))
                    .flex_1()
                    .min_w(px(0.0))
                    .child(
                        div()
                            .text_size(theme::ts(14.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme::text())
                            .truncate()
                            .child("Configuración de playlist"),
                    )
                    .child(
                        div()
                            .text_size(theme::ts(10.5))
                            .text_color(theme::text_secondary())
                            .child("Esc para volver"),
                    ),
            )
            .into_any_element();

        let body = match playlist_id {
            Some(playlist_id) => {
                let save_id = playlist_id;
                let form = div()
                    .id("playlist-config-form-scroll")
                    .w_full()
                    .flex_1()
                    .min_h(px(0.0))
                    .overflow_y_scroll()
                    .flex()
                    .flex_col()
                    .gap(px(12.0))
                    .p(px(16.0))
                    .child(section_label("CONFIGURACIÓN"))
                    .child(hint(
                        "Se abre desde el engranaje del detalle o desde «Editar» en la lista. Al \
                         guardar se valida, se persiste en SQLite y se recarga la lista/detalle; \
                         el contenido del .m3u nunca se reescribe desde aquí.",
                    ))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(4.0))
                            .child(inspector_label("Título"))
                            .child(self.playlist_config_title.clone()),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(4.0))
                            .child(inspector_label("URL de YouTube (opcional)"))
                            .child(self.playlist_config_url.clone())
                            .child(hint(
                                "Vacía para playlists solo locales. Debe ser una URL de YouTube \
                                 (playlist, canal o usuario).",
                            )),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(4.0))
                            .child(inspector_label("Carpeta vinculada"))
                            .child(self.playlist_config_folder.clone())
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .gap(px(8.0))
                                    .child(button(
                                        "playlist-config-folder-browse",
                                        "Explorar…",
                                        Some(icons::FOLDER),
                                        ButtonKind::Ghost,
                                        busy,
                                        cx.listener(
                                            |this: &mut Self, _: &ClickEvent, _window, cx| {
                                                this.open_playlist_config_folder_browser(cx);
                                            },
                                        ),
                                    ))
                                    .child(button(
                                        "playlist-config-folder-unlink",
                                        "Desvincular",
                                        Some(icons::CLOSE),
                                        ButtonKind::Ghost,
                                        busy,
                                        cx.listener(|this: &mut Self, _: &ClickEvent, _window, cx| {
                                            this.playlist_config_unlink_folder(cx);
                                        }),
                                    )),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(4.0))
                            .child(inspector_label("Archivo .m3u"))
                            .child(self.playlist_config_m3u.clone())
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .gap(px(8.0))
                                    .child(button(
                                        "playlist-config-m3u-browse",
                                        "Explorar…",
                                        Some(icons::FILE),
                                        ButtonKind::Ghost,
                                        busy,
                                        cx.listener(
                                            |this: &mut Self, _: &ClickEvent, _window, cx| {
                                                this.open_playlist_config_m3u_browser(cx);
                                            },
                                        ),
                                    )),
                            ),
                    )
                    .when_some(error, |element, error| {
                        element.child(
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
                        )
                    });

                let footer = div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(8.0))
                    .w_full()
                    .px(px(16.0))
                    .py(px(12.0))
                    .flex_shrink_0()
                    .border_t_1()
                    .border_color(theme::border())
                    .child(button(
                        "playlist-config-save",
                        if busy { "Guardando…" } else { "Guardar" },
                        Some(icons::APPROVE),
                        ButtonKind::Primary,
                        busy,
                        cx.listener(move |this: &mut Self, _: &ClickEvent, _window, cx| {
                            this.save_playlist_config(save_id, false, cx);
                        }),
                    ))
                    .child(button(
                        "playlist-config-cancel",
                        "Cancelar",
                        None,
                        ButtonKind::Ghost,
                        false,
                        cx.listener(|this: &mut Self, _: &ClickEvent, _window, cx| {
                            this.revert_playlist_config_form(cx);
                        }),
                    ))
                    .child(button(
                        "playlist-config-back",
                        "Volver",
                        None,
                        ButtonKind::Secondary,
                        false,
                        cx.listener(|this: &mut Self, _: &ClickEvent, _window, cx| {
                            this.leave_playlist_settings(cx);
                        }),
                    ));

                div()
                    .w_full()
                    .flex_1()
                    .min_h(px(0.0))
                    .flex()
                    .flex_col()
                    .rounded(px(theme::CONTAINER_RADIUS))
                    .bg(theme::surface())
                    .border_1()
                    .border_color(theme::border())
                    .child(form)
                    .child(footer)
                    .into_any_element()
            }
            None => div()
                .flex()
                .flex_1()
                .items_center()
                .justify_center()
                .child(
                    div()
                        .text_size(theme::ts(12.0))
                        .text_color(theme::text_secondary())
                        .child("La playlist ya no existe."),
                )
                .into_any_element(),
        };

        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h(px(0.0))
            .w_full()
            .child(top_bar)
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_h(px(0.0))
                    .w_full()
                    .px(px(24.0))
                    .pb(px(16.0))
                    .child(body),
            )
            .into_any_element()
    }

    // ------------------------------------------------------------------
    // Render: navegador de carpetas (campo carpeta vinculada)
    // ------------------------------------------------------------------

    pub(crate) fn render_playlist_config_folder_browser(
        &mut self,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if !self.playlist_folder_browser_open {
            return None;
        }
        let path = self.playlist_folder_browser_path.clone();
        let parent = self.playlist_folder_browser_parent.clone();
        let folders: Vec<FolderItem> = self.playlist_folder_browser_folders.clone();
        let error = self.playlist_folder_browser_error.clone();
        let create_error = self.playlist_folder_create_error.clone();
        let can_select = !path.trim().is_empty() && error.is_none();

        let close_button = icon_button(
            "playlist-folder-browser-close-x",
            icons::CLOSE,
            false,
            false,
            cx.listener(|this: &mut Self, _: &ClickEvent, _window, cx| {
                this.close_playlist_config_folder_browser(cx);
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
                            .child("Carpeta de descarga"),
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
        if parent.is_some() {
            body = body.child(button(
                "playlist-folder-browser-up",
                "Subir un nivel",
                Some(icons::FOLDER),
                ButtonKind::Ghost,
                false,
                cx.listener(|this: &mut Self, _: &ClickEvent, _window, cx| {
                    this.playlist_config_folder_browser_up(cx);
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
            .id("playlist-folder-browser-list")
            .flex()
            .flex_col()
            .gap(px(4.0))
            .max_h(px(240.0))
            .overflow_y_scroll();
        if folders.is_empty() {
            list = list.child(hint("No hay subcarpetas en esta ubicación."));
        } else {
            for (index, folder) in folders.into_iter().enumerate() {
                let folder_path = folder.path.clone();
                list = list.child(
                    div()
                        .id(SharedString::from(format!("playlist-folder-browser-item-{index}")))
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
                        .child(folder.name)
                        .on_click(cx.listener(move |this: &mut Self, _: &ClickEvent, _window, cx| {
                            this.playlist_config_browse_folder_to(&folder_path, cx);
                        })),
                );
            }
        }
        body = body.child(list);

        // Crear carpeta dentro de la ruta actual.
        let create_row = div()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(8.0))
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.0))
                    .child(self.playlist_folder_create_name.clone()),
            )
            .child(button(
                "playlist-folder-browser-create",
                "Crear carpeta",
                Some(icons::FOLDER),
                ButtonKind::Secondary,
                false,
                cx.listener(|this: &mut Self, _: &ClickEvent, _window, cx| {
                    this.playlist_config_create_folder(cx);
                }),
            ));
        body = body.child(create_row);
        if let Some(create_error) = create_error {
            body = body.child(
                div()
                    .text_size(theme::ts(11.0))
                    .text_color(theme::error())
                    .whitespace_normal()
                    .child(create_error),
            );
        }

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
                "playlist-folder-browser-cancel",
                "Cancelar",
                None,
                ButtonKind::Ghost,
                false,
                cx.listener(|this: &mut Self, _: &ClickEvent, _window, cx| {
                    this.close_playlist_config_folder_browser(cx);
                }),
            ))
            .child(div().flex_1())
            .child(button(
                "playlist-folder-browser-select",
                "Seleccionar esta carpeta",
                Some(icons::APPROVE),
                ButtonKind::Primary,
                !can_select,
                cx.listener(|this: &mut Self, _: &ClickEvent, _window, cx| {
                    this.playlist_config_folder_browser_select(cx);
                }),
            ));

        let card = div()
            .id("playlist-folder-browser-card")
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
                    this.close_playlist_config_folder_browser(cx);
                },
            ))
            .child(header)
            .child(body)
            .child(footer);

        Some(
            div()
                .id("playlist-folder-browser-backdrop")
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

    // ------------------------------------------------------------------
    // Render: selector del .m3u (carpetas + archivos .m3u/.m3u8)
    // ------------------------------------------------------------------

    pub(crate) fn render_playlist_config_m3u_browser(
        &mut self,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if !self.playlist_m3u_browser_open {
            return None;
        }
        let path = self.playlist_m3u_browser_path.clone();
        let parent = self.playlist_m3u_browser_parent.clone();
        let folders: Vec<FolderItem> = self.playlist_m3u_browser_folders.clone();
        let files: Vec<FolderItem> = self.playlist_m3u_browser_files.clone();
        let error = self.playlist_m3u_browser_error.clone();

        let close_button = icon_button(
            "playlist-m3u-browser-close-x",
            icons::CLOSE,
            false,
            false,
            cx.listener(|this: &mut Self, _: &ClickEvent, _window, cx| {
                this.close_playlist_config_m3u_browser(cx);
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
                            .child("Archivo .m3u / .m3u8"),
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
        if parent.is_some() {
            body = body.child(button(
                "playlist-m3u-browser-up",
                "Subir un nivel",
                Some(icons::FOLDER),
                ButtonKind::Ghost,
                false,
                cx.listener(|this: &mut Self, _: &ClickEvent, _window, cx| {
                    this.playlist_config_m3u_browser_up(cx);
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
            .id("playlist-m3u-browser-list")
            .flex()
            .flex_col()
            .gap(px(4.0))
            .max_h(px(300.0))
            .overflow_y_scroll();
        if folders.is_empty() && files.is_empty() {
            list = list.child(hint("No hay subcarpetas ni archivos .m3u/.m3u8 aquí."));
        }
        for (index, folder) in folders.into_iter().enumerate() {
            let folder_path = folder.path.clone();
            list = list.child(
                div()
                    .id(SharedString::from(format!("playlist-m3u-browser-folder-{index}")))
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
                    .child(folder.name)
                    .on_click(cx.listener(move |this: &mut Self, _: &ClickEvent, _window, cx| {
                        this.playlist_config_browse_m3u_to(&folder_path, cx);
                    })),
            );
        }
        for (index, file) in files.into_iter().enumerate() {
            let file_path = file.path.clone();
            list = list.child(
                div()
                    .id(SharedString::from(format!("playlist-m3u-browser-file-{index}")))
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
                    .child(svg_icon(icons::FILE, 15.0, theme::text_secondary()))
                    .child(file.name)
                    .on_click(cx.listener(
                        move |this: &mut Self, _: &ClickEvent, _window, cx| {
                            this.playlist_config_m3u_browser_select_file(file_path.clone(), cx);
                        },
                    )),
            );
        }
        body = body.child(list);
        body = body.child(hint("Clic en un archivo para elegirlo; también puedes escribir la ruta a mano."));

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
                "playlist-m3u-browser-cancel",
                "Cancelar",
                None,
                ButtonKind::Ghost,
                false,
                cx.listener(|this: &mut Self, _: &ClickEvent, _window, cx| {
                    this.close_playlist_config_m3u_browser(cx);
                }),
            ));

        let card = div()
            .id("playlist-m3u-browser-card")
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
                    this.close_playlist_config_m3u_browser(cx);
                },
            ))
            .child(header)
            .child(body)
            .child(footer);

        Some(
            div()
                .id("playlist-m3u-browser-backdrop")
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