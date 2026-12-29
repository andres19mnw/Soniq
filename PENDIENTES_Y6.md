# Pendientes — Etapa Y6 (Vista Metadata)

> Estado al 2026-12-29: **etapa completada** (compila, pruebas en verde, release OK) y **aprobada por el usuario**.
> Repo: `C:\Users\ANDRES\Documents\Dev\utilsmusic\soniq`, rama `main` en `993e355` (+ commits Y4/Y5).
> **No commitear `soniq.db`** (sin trackear).

## Objetivo de Y6

Corregir la Vista Metadata según `STAGES_YTDL_PARITY_RUST.md` (líneas 239–282) y los bugs reportados:

- "en metadata no me deja cargar el m3u"
- "en el orden no hay botón para cambiar entre ascendente y descendente"

Regla de cierre: al terminar, detenerse, sugerir un commit de una línea (`fix: ...`) y esperar aprobación antes de commitear o avanzar a Y7.

## Archivos modificados (sin commitear)

- `crates/app/src/metadata_ui.rs` — reescritura completa (~2000+ líneas)
- `crates/app/src/metadata_queue.rs` — `clear_cover`, helpers de selección/orden, `apply_prepared_fallback`, `apply_spotify_candidate`, `apply_deezer_details`, tests
- `crates/app/src/state.rs` — nuevos `BackgroundMessage` (`MetadataAutoWritePrepared`, `MetadataLocalRead`), `run_metadata_deezer_async` devuelve `(enriched, warning)`, `spawn_metadata_analyze` con `prefetch_lyrics: bool`, nuevos spawners
- `crates/app/src/input.rs` — acciones `Up`/`Down`/`Newline`, widget multilínea `TextArea`
- `crates/app/src/lib.rs` — campos nuevos de `SoniqApp`, init, observer del buscador, handlers de mensajes, montaje de modal de carpetas, armado de campos de formulario

## Decisiones de diseño ya tomadas (NO romper)

- `busy` de carga M3U = `metadata_scan_loading` a secas; el escaneo **no** auto-inicia la cola de procesamiento (solo "Procesar" la inicia, paridad con Python).
- Scan: setea archivos, limpia cola/selección/formulario; orden por defecto Modified desc; toggle explícito Asc/Desc + flechas en el sort activo; clic en sort activo invierte, en otro pone asc; cargar M3U pone orden M3U asc; cambios de sort/filtro/pageSize resetean `page = 0` y `display_order = None`.
- Selección: `HashSet<usize> selected` + `Vec<usize> ordered_selection` indexados por índice de `metadata_files`; toggle agrega al final / quita conservando orden; toggle de grupo por página/filtrados; deseleccionar todo solo limpia selección; badges `#1…#N`; precedencia al iniciar cola: selección explícita > `ordered ∩ selected` > `selected` > todos; limpia `ordered_selection`; la cola conserva el orden seleccionado.
- Carga M3U: parseo síncrono con `soniq_m3u::parse_file` a `metadata_m3u_entries` + nombre; sin reconstruir cola/archivos; aplicar orden M3U usa `m3u_paths_in_order` tal cual (en Rust `apply_order` da **la primera ruta como más nueva**, equivalente a que Python invierta las rutas M3U).
- Aplicar orden por selección: se pasan las rutas de la selección **en reversa** (el último seleccionado queda más nuevo en Rust; paridad con Python), `interval_ms = 2000` fijo; `MetadataOrderApplied` refresca `metadata_files` y `entry.file.mtime_ms` desde `stamped`.
- `MetadataSettings.files_per_page` se persiste desde el control de tamaño de página de Metadata; controles de paginación solo visibles si `totalPages > 1`.
- Auto-analizar pendiente/error actual al iniciar/avanzar cola; auto-letras solo si la mejor confianza es `> 0.80` (`auto_lyrics_action`); estados Found/NotFound/Loading.
- Prefetch de los siguientes N tras `prefetch_delay_ms` (timer con `cx.spawn` + contador de generación), análisis secuenciales con `prefetch_lyrics = settings.prefetch_lyrics`; letras pre-obtenidas se guardan en `prepared_lyrics`/`prepared_lyrics_provider`, nunca se insertan solas hasta Prepared/Write.
- Auto-write solo si habilitado, no pausado, listo, no manual, no seleccionado, letras no en carga inicial, no intentado antes; umbral `confidence * 100 > configurado`; si ninguno elegible se difiere al final; se marca intentado, `prepare_for_write(include_lyrics=false)`, merge de portada/título/artista/álbum si faltan o se difiere; escritura con `prepared_lyrics` o letras preparadas; éxito avanza/completa; error queda visible sin reintento; toggle pausa + ON/OFF.
- Deezer: un warning no es fatal (se conserva candidato + log; solo los merges que no son warning tocan campos).
- Spotify: búsqueda por ID/URL explícito, antepone candidato, selecciona índice 0 y llena formulario.
- Write directo del candidato: escribe sin formulario (errores solo en log, éxito avanza); Edit llena formulario vía datos preparados con fallback de match simple si falla; "Ninguno – editar manualmente" restaura `saved_fields` o tags locales/bibliotecas; rescan envía overrides `{title, artist, album}` y guarda `_savedFields`; refetch de letras usa título/artista del formulario; flag de portada a borrar llega a `FinalMetadata.clear_cover`; quitar letras del archivo marca `lyrics_cleared`.
- Pantalla final: "Todo procesado" + botón "Volver a archivos".
- Explorador de carpetas de Metadata se renderiza desde `metadata_ui`; recientes usan `HISTORY_FOLDER_METADATA = "folder.metadata"`; no hay crate de diálogo nativo disponible.

---

## 1. Corregir errores de compilación actuales (11)

`cargo check --workspace` falla con 11 errores en `soniq-app (lib)`:

- [x] **`state.rs:3590` E0428** — `spawn_metadata_read_local` definida dos veces:
  - Línea 3460: nueva, envía `BackgroundMessage::MetadataLocalRead` (usada por `metadata_ui.rs:975`).
  - Línea 3590: existente, envía `BackgroundMessage::InspectRead` (usada por `inspect_ui.rs:137`).
  - Arreglo: renombrar una de las dos (p. ej. la de Inspect a `spawn_inspect_read_local` o la nueva a `spawn_metadata_local_read`) y actualizar el llamador.
- [x] **`input.rs:924` E0425** — en `TextArea::copy`, el parámetro es `_cx` pero el cuerpo usa `cx`. Renombrar a `cx`.
- [x] **`metadata_ui.rs:917` E0425** — falta `state::spawn_metadata_direct_write(...)`. Implementar en `state.rs` (ver tarea 2) o adaptar la llamada.
- [x] **`metadata_ui.rs:1525` E0599** — `local.tags.lyrics.clone().filter(...)`: `lyrics` parece ser `String`, no `Option<String>`. Usar `!local.tags.lyrics.trim().is_empty()` o revisar tipo real en `crates/metadata/src/local.rs`.
- [x] **`metadata_ui.rs:2292` E0308** — `thumbnail(...)` espera `Option<&str>` y `file_cover_hint(...)` devuelve `Option<String>`. Cambiar `thumbnail` a `Option<&str>`/`impl` o ajustar el hint (p. ej. `file_cover_hint(...).as_deref()`).
- [x] **`metadata_ui.rs:2326` E0308** — `hint(...)` en `lib.rs:6159` espera `&'static str` y se le pasa `format!(...)` (`String`). Hacer `hint` genérico (`impl Into<SharedString>` / `Into<String>`) o convertir el texto en `SharedString`/`Text` con helper de la UI.
- [x] **`metadata_ui.rs:2503` E0308** — mismo problema con `hint(format!(...))`.
- [x] **`metadata_ui.rs:2756` E0308** — mismo problema con `hint(error)` donde `error: String`.
- [x] **`state.rs:3287` E0308** — `run_metadata_lyrics_async` espera `Option<String>` para ISRC y se pasa `isrc.as_deref()` (`Option<&str>`). Pasar `isrc.clone()` o cambiar la firma.
- [x] **`metadata_ui.rs:1837` E0382** — `recent_folders` se movió en `into_iter()` en la línea ~1748 y se vuelve a usar en `if !recent_folders.is_empty()`. Guardar `let has_recent = !recent_folders.is_empty();` antes o iterar por referencia.
- [x] **`metadata_ui.rs:3426` E0716** — `inspector_label(&format!(...))` requiere `'static` por el temporal. Revisar firma de `inspector_label` y aceptar `impl Into<SharedString>` o usar `SharedString::from(format!(...))`.

## 2. Completar wiring que falta

- [x] **Implementar `spawn_metadata_direct_write` en `state.rs`**: escritura directa de candidato sin formulario. Debe construir `FinalMetadata` desde el candidato/preparado, invocar `write_metadata_with_http` o `spawn_metadata_write`, y reportar resultado con `BackgroundMessage::MetadataWriteDone { path, kind: ..., result }` para que `metadata_handle_write_done` lo procese (éxito avanza, error queda visible + log). Revisar cómo `metadata_ui.rs` espera el `BackgroundMessage` (`kind`).
- [x] **Reconciliar firmas y llamadores en `state.rs` / `lib.rs`**:
  - `MetadataEditData` (campos `prepare`, `file_lyrics`) y su construcción.
  - `MetadataDeezerEnriched` ahora `(enriched, warning)`: confirmar que `metadata_handle_deezer` lo consume.
  - `spawn_metadata_analyze` con `prefetch_lyrics: bool`: buscar todos los llamadores (`rg "spawn_metadata_analyze"`).
  - Eliminar funciones viejas de scan/apply-order-from-M3U que quedaron sin uso (warning) si ya no se usan.
  - Revisar los warnings de `lib.rs` (variables sin usar en handlers, `cx` sin usar en listeners de Ajustes) y limpiar.
- [x] **Verificar `metadata_queue.rs` vs UI**: confirmar que existen y compilan todas las APIs usadas por `metadata_ui.rs`: `reset`, `is_done`, `completed_count`, `len`, `current`, `current_mut`, `defer_current`, `go_back`, `finish_current`, `prefetch_pending_indices`, `auto_write_decision`, `auto_lyrics_action`, `mark_auto_write_attempted`, `best_confidence_index` (tipo `Option<usize>` vs `Option<i32>`), `entry_by_path`, `entry_mut_by_path`, `MetadataQueueEntry::apply_prepared_edit`, `apply_prepared_fallback`, `apply_spotify_candidate`, `apply_deezer_details`, `begin_rescan`, `lyrics_found`, `selected_candidate`, `status.label()`, `file_cover_hint`, etc.
- [x] **Exportar/usar `TextArea`**: `lib.rs` referencia `input::TextArea`; confirmar que `input::TextArea` es público y compila contra la API real de GPUI (revisar `ShapedLine::shape_line`, `closest_index_for_x`, `fill`, `size`, `scroll`, `div().child(Entity<TextArea>)`). Valorar `pub use input::TextArea;`.
- [x] **Persistencia de settings**: confirmar que `save_settings` guarda `metadata_settings` completo (incluido `files_per_page`, `prefetch_delay_ms`, `prefetch_count`, `prefetch_lyrics`, `auto_write_threshold`, `auto_write_enabled`) y que al guardar desde Metadata se sincronizan `metadata_page_size` y `metadata_page_size_input` (compartido con la tarjeta de Ajustes). Revisar `lib.rs` ~2254/2276/2368/3832.
- [x] **Modal de carpetas de Metadata**: verificar `render_metadata_folder_browser(cx)` (montado en `render()`), navegación, selección de carpeta, estado de error y persistencia de recientes con `downloads::list_recent(&db_path, downloads::HISTORY_FOLDER_METADATA)`.
- [x] **Escape**: el manejador de Escape debe cerrar también el modal de carpetas de Metadata (además de modales existentes) y no romper la edición de campos.
- [x] **Observer del buscador**: verificar que `metadata_query_input` actualiza `metadata_query`, resetea `page` y `display_order`, y no entra en bucle cuando el valor se setea programáticamente.

## 3. Verificación y pruebas

- [x] `cargo check --workspace` sin errores (y sin warnings nuevos en archivos tocados).
- [x] `cargo test --workspace` en verde; contemplar que a veces devuelve exit code 1 aunque pasen las pruebas: verificar salida filtrada. Nota: faltan features `tokio/net` en el workspace; para tests HTTP usar `std::net::TcpListener`.
- [x] Tests en `metadata_queue.rs` para: `clear_cover`, precedencia/orden de selección, reorder, `apply_prepared_fallback`, `apply_spotify_candidate`, `apply_deezer_details` (algunos ya añadidos; confirmar que compilan y pasan).
- [x] Añadir/ajustar tests de UI/lógica si aplica para carga M3U y sort asc/desc.
- [ ] Prueba manual de los bugs reportados (pendiente: requiere interacción con la ventana; verificar estáticamente la lógica y el smoke test de la app):
  1. En Metadata, cargar un `.m3u` (no debe quedar bloqueado por `busy`; no debe auto-iniciar la cola; aplicar orden M3U debe ordenar correctamente).
  2. En el orden de archivos, el botón/flecha alterna ascendente/descendente y se refleja en la lista.
- [ ] Prueba manual rápida del flujo completo: escanear carpeta → seleccionar varios en orden (badges `#1…#N`) → procesar → aplicar orden → editar candidato / Ninguno / Spotify / Deezer / letras / portada → auto-write ON/OFF/pausa → pantalla "Todo procesado" y "Volver a archivos".

> Nota de cierre: la lógica de carga M3U y el toggle Asc/Desc quedó cubierta por tests (`metadata_ui::tests`, `metadata_queue::tests`) y el escaneo/orden se verifica por estática. Se hizo smoke test del binario release (ventana "Soniq" abre y responde). Las pruebas interactivas quedan para el usuario.

## 4. Cierre de etapa

- [x] Reportar resultado en español y sugerir commit de una línea, p. ej. `fix: corrige vista Metadata, carga M3U y orden`.
- [x] **Aprobación del usuario recibida** (2026-12-29): «Muy bien, quedó pendiente algo en Y6 por revisar? Si sí, solo actualiza el md». Pendientes de código: ninguno; solo quedan las pruebas interactivas de la sección 3 a cargo del usuario.
- [x] No commitear `soniq.db`.

## Comandos útiles

```powershell
cargo check --workspace
cargo test --workspace
cargo build --release -p soniq-app
$env:SONIQ_DB = "C:\Users\ANDRES\AppData\Local\Programs\Warp\soniq.db"
.\target\release\soniq-app.exe
```

## Referencias

- `STAGES_YTDL_PARITY_RUST.md` (Y6, líneas 239–282)
- `HALLAZGOS_REVISION.md`
- `crates/app/src/metadata_ui.rs`, `metadata_queue.rs`, `state.rs`, `input.rs`, `lib.rs`
- `crates/metadata/src/{pipeline.rs, order.rs, writer.rs, local.rs}`
- `crates/storage/src/settings.rs` (`MetadataSettings`)
- `..\ytm-downloader\frontend\src\features\metadata\{FileList.tsx,MetadataForm.tsx,MetadataPage.tsx,hooks.ts,CoverPicker.tsx}`
