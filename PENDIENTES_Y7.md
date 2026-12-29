# Pendientes — Etapa Y7 (Vista Inspect, solo lectura)

> Estado al 2026-12-29: **correcciones aplicadas** (compila, `cargo test --workspace` y release en verde). Queda la prueba manual interactiva y el cierre de etapa.
> **No commitear `soniq.db`.**

## Correcciones aplicadas (esta sesión)

- [x] **1. Modal de carpetas de Inspect montado** — nuevo `render_inspect_folder_browser` en `inspect_ui.rs` (misma plantilla que Metadata: unidades, subir nivel, error, selección, cancelar, cierre con Escape y clic fuera) y montaje en `render()` de `lib.rs`.
- [x] **2. `inspect_apply_order_selection` ya no estampa `mtime`** — ahora reordena **solo en memoria** según `inspect_ordered_selection` (los no seleccionados quedan después); se eliminó la llamada a `spawn_metadata_apply_order` y el uso de `inspect_page_size` como intervalo. Cumple "cero escrituras".
- [x] **3. Skip / Anterior entre archivos** — botones en la cabecera del detalle; `inspect_skip_file`/`inspect_prev_file` recorren la lista ordenada (`inspect_ordered_indices`) sin tocar archivo ni `mtime`.
- [x] **4. Reintentar en error de lectura** — `inspect_local_error` + `inspect_local_loading`; el handler `InspectRead` separa error de lectura del error de escaneo y el detalle muestra "Reintentar (<error>)".
- [x] **5. Búsqueda local con input** — `inspect_query_input` con observer (filtra sin botón) y botón "Limpiar".
- [x] **6. `inspect_clear_m3u` conectado** — botón "Limpiar" junto a "Cargar" cuando hay `.m3u` cargado.
- [x] **7. `spawn_metadata_scan_inspect`** — se dejó sin llamar (la app escanea en hilo propio); pendiente de borrar si se confirma muerto (ver abajo).
- [x] **8. Selección múltiple + drag-select + badges** — `inspect_selected`/`inspect_ordered_selection`, "Seleccionar página"/"Quitar página"/"Limpiar selección", arrastre con `on_mouse_down`/`on_mouse_move`/`on_mouse_up` y badges `#1…#N`.
- [x] **9. Botón "Aplicar orden (selección)"** — reordena en memoria por la selección.
- [x] **10. Carpetas recientes** — `remember_inspect_folder`/`apply_inspect_recent_folder`/`remove_inspect_recent_folder` con `HISTORY_FOLDER_INSPECT`; fila de recientes en la cabecera.
- [x] **11. Test de `mtime` no cambia** — `read_local_metadata_does_not_modify_file_or_mtime` en `crates/metadata/tests/engine.rs` (verifica mtime y tamaño antes/después de la lectura).

## Pendientes menores (opcional)

- [ ] **12. Miniatura de fila siempre placeholder** — `inspect_row_thumbnail` usa `thumbnail(None, 32.0)` porque Inspect no cachea portadas por archivo; solo la del seleccionado se ve (en el detalle). Mejora: cachear `inspect_local` por índice para pintarla también en la fila.
- [ ] **13. `inspect_apply_m3u_order` parsea el `.m3u` en el hilo de UI** — igual que el hallazgo Y6-2; podría usar `inspect_m3u_entries` ya cargado. Bajo impacto (archivo de texto pequeño).
- [ ] **14. `spawn_metadata_scan_inspect` (`state.rs:3550`)** — código muerto; borrarlo si no se usa.
- [ ] **15. `inspect_page_size` no persiste** — no se guarda en `MetadataSettings.files_per_page` ni clave propia (Metadata sí persiste desde Y6).

## Pruebas manuales (a cargo del usuario)

- [ ] **16. Prueba manual de la vista**: escanear carpeta → buscar por nombre → seleccionar varios (badges) → aplicar orden → Skip/Anterior → ver tags/portada (mime, dimensiones, tamaño) → "Sin portada" → reintentar en error → confirmar que ningún archivo se modifica ni se contacta red.

## Cierre de etapa

- [ ] Sugerir commit de una línea (p. ej. `fix: completa la vista Inspect con navegador de carpetas, skip, reintentos y selección`) y esperar aprobación antes de commitear o avanzar a Y8.
