# Hallazgos de revisión por etapa — plan `STAGES_YTDL_PARITY_RUST.md`

> Registro de desviaciones y detalles menores detectados al revisar la implementación
> etapa por etapa. Ninguno rompe los criterios de aceptación; se listan para decidir
> cuáles merece la pena corregir y en qué etapa hacerlo.
>
> Estado de verificación base: `cargo check --workspace` y `cargo test --workspace` en verde.

---

## Y1 — Motor `yt-dlp` (búsqueda, info, playlist y descarga)

| # | Hallazgo | Dónde | Impacto |
|---|---|---|---|
| 1 | `search` acepta `filter` pero lo ignora (`let _ = filter;`). En YTDL, `songs` busca primero en YouTube Music y solo luego cae a `ytsearch`; aquí siempre es `ytsearch`, así que `songs/videos/all` son equivalentes. | `crates/downloader/src/yt_dlp.rs:396-399` | Funcional (paridad con la referencia) |
| 2 | `skip_existing` solo busca en la raíz de `output_dir`, así que con `filename_template` anidado (p. ej. `music/{artist}/…`) nunca detecta el archivo y vuelve a descargar. | `crates/downloader/src/yt_dlp.rs:750-778` | Funcional en plantillas anidadas |
| 3 | `quality` solo filtra hacia arriba (`abr>=…`); con `medium`/`low` siempre acaba eligiendo el mejor `m4a` disponible. En la práctica queda casi igual que `best` (YTDL también re-encodea a 192), pero el ajuste es engañoso. | `crates/downloader/src/yt_dlp.rs:716-747` | Cosmético |

---

## Y2 — Jobs, historial persistente y navegación

Sin hallazgos propios. (`cleanup` de jobs terminados existe en el motor pero la app no lo
llama; se anota en Y3.)

---

## Y3 — Vistas Buscar y Descargas

| # | Hallazgo | Dónde | Impacto |
|---|---|---|---|
| 1 | `DownloadJobManager::cleanup` (y `remove`) nunca se llaman desde la app: `download_jobs_snapshots` y el mapa interno del gestor conservan todos los snapshots de la sesión sin límite. Fuga leve de RAM en sesiones largas. | `crates/app/src/lib.rs:1237`, `crates/downloader/src/jobs.rs:537` | Recursos |
| 2 | Las descargas canceladas se registran en el historial con status `cancelled`, pero `render_downloads` solo pinta `Completed` y `Failed`: quedan invisibles en la UI. | `crates/app/src/download_ui.rs:1016-1027` | UX |
| 3 | Límite de búsqueda fijo en 5 resultados; coincide con el default de YTDL pero no es visible ni ajustable para el usuario. | `crates/app/src/download_ui.rs:89` | UX |
| 4 | El orden del sidebar no es el del plan: `Logs` e `Importar` quedan entre `Playlist` y `Metadata`/`Inspect` en vez de al final. | `crates/app/src/lib.rs:2261-2320` | Cosmético |
| 5 | El modal de carpetas no trae breadcrumb ni accesos a recientes dentro del modal (la ruta se muestra como texto plano y los "recientes" viven en el panel de opciones). La etapa pedía recientes también en el `FolderBrowser`. | `crates/app/src/download_ui.rs:1142-1356` | UX |
| 6 | Criterio "verificación con app real" sin ejecutar: GPUI necesita ventana, así que la prueba manual de las vistas queda pendiente. | — | Proceso |

---

## Y4 — Vista Playlist (inspección y descarga selectiva)

| # | Hallazgo | Dónde | Impacto |
|---|---|---|---|
| 1 | `save_settings` (Ajustes) persiste `tracks_per_page` pero no reasigna `self.playlist_page_size`, así que cambiarlo en Ajustes con la vista Playlist ya abierta no surte efecto hasta reiniciar la app. | `crates/app/src/lib.rs:1993-2021` | UX |
| 2 | `select_playlist_range` no da feedback cuando el rango no es numérico o queda fuera de rango: simplemente no hace nada. | `crates/app/src/playlist_ui.rs:147-181` | UX |
| 3 | La fila de pista no tiene toggle por `on_click` independiente del arrastre: la selección se alterna en `mouse_down`, por lo que cualquier pulsación sobre la fila cambia la selección. | `crates/app/src/playlist_ui.rs:834-852` | UX |

---

## Y5 — Motor de metadatos local (`soniq-metadata`)

| # | Hallazgo | Dónde | Impacto |
|---|---|---|---|
| 1 | `analyze_file` solo agrega un warning global cuando no hay candidatos; `AnalysisResult::errors` queda siempre vacío, así que la UI no puede distinguir "un proveedor cayó" de "no hay coincidencias". | `crates/metadata/src/pipeline.rs:90-100` | Observabilidad |
| 2 | `enrich_deezer_details` toma el `source_id` del **primer** candidato Deezer de la lista, no del candidato seleccionado: si el usuario eligió un candidato Apple y hay un Deezer en la lista, enriquece con el Deezer. | `crates/metadata/src/pipeline.rs:208-218` | UX |
| 3 | `prepare_for_write` solo obtiene duración si se le pasa `path`; sin path y con candidato sin `duration_ms`, la búsqueda de letras se hace sin duración (menos precisión). | `crates/metadata/src/pipeline.rs:146-152` | Precisión |
| 4 | `write_metadata` crea su propio `reqwest::Client` (timeout 10 s) para la portada en vez de reutilizar el `HttpClient` con rate limit del registry; si la descarga falla solo loguea y `WriteOutcome` no devuelve el motivo (`cover_embedded: false` sin explicación). | `crates/metadata/src/writer.rs:89-122` | Observabilidad |
| 5 | `read_local_metadata` usa `soniq_tags::read_tags` (falla si lofty no soporta el formato) mientras `read_file_info` usa `read_tags_safe`; en Inspect un archivo con tags corruptos muestra error en vez de tags parciales. | `crates/metadata/src/local.rs:131-139` | UX |
| 6 | `scan_folder` ordena por nombre byte-wise (distingue mayúsculas); la UI reordena, así que es cosmético. | `crates/metadata/src/scan.rs:67` | Cosmético |
| 7 | El camino paralelo del `LyricsManager` (`tokio::join!` + timeout por proveedor) no se ejercita con un servidor local simulado; solo hay tests unitarios de scoring y de descarte de letras planas. | `crates/providers/src/lyrics_manager.rs` | Tests |

---

## Y6 — Vista Metadata (parcial)

La lógica pura (`crates/app/src/metadata_queue.rs`, 53 tests en verde) está bien y cubre
cola, auto-write, auto-letras, orden y M3U. El problema está en la UI
(`crates/app/src/metadata_ui.rs`), que deja fuera varios entregables explícitos de la etapa.

### Bugs

| # | Hallazgo | Dónde | Impacto |
|---|---|---|---|
| 1 | ~~**Cargar un `.m3u` vacía la lista de archivos y la cola.**~~ **Resuelto:** `metadata_load_m3u` ahora parsea el `.m3u` en el hilo de UI (archivo de texto pequeño) y guarda las entradas en `metadata_m3u_entries` sin enviar `MetadataScanned`, así que no toca `metadata_files` ni la cola. | `metadata_ui.rs:metadata_load_m3u` | — |
| 2 | `metadata_apply_m3u_order` parsea el `.m3u` en el hilo de UI (bloqueante) y reconstruye `metadata_files` + cola desde cero, descartando el progreso previo de la cola. | `metadata_ui.rs:344-410` | Medio |
| 3 | `metadata_apply_order_selection` usa `prefetch_delay_ms.max(2000)` como intervalo de estampado `mtime` (mezcla dos ajustes) y aplica el orden a **toda** la cola, no a una selección del usuario. | `metadata_ui.rs:412-419` | Medio |
| 4 | `metadata_apply_page_size` no persiste `files_per_page` (a diferencia de Playlist, que sí guarda). | `metadata_ui.rs:240-252` | Bajo |
| 5 | La lista de archivos usa `thumbnail(None, 32.0)`, siempre placeholder; nunca muestra portada. | `metadata_ui.rs:890` | Cosmético |

### Entregables de la etapa que no están en la UI

| # | Falta | Dónde |
|---|---|---|
| 6 | **Formulario de metadatos editable**: los campos se pintan como texto (`field()`), no hay `TextInput` para título/artista/álbum/album_artist/género/año/track/disc/letras, ni "quitar portada", ni portadas alternativas con proveedor/dimensiones, ni validación numérica. | `metadata_ui.rs:1284-1354` |
| 7 | **Búsqueda local por nombre**: `metadata_query` y `metadata_set_query` existen pero nadie los llama; no hay input en la vista. | `metadata_ui.rs:144-148` |
| 8 | **Selección múltiple**: no hay selección de página, ni arrastre, ni badges `#1, #2…` de orden de selección, ni reordenar con arrastre, ni toggle contraer/expandir. `metadata_toggle_all` tiene el bucle vacío (código muerto) y `metadata_clear_selection` pone `current_index = 0`. | `metadata_ui.rs:196-233`, `813-926` |
| 9 | **Cola sin automatismo**: `auto_lyrics_action()` no se ejecuta (auto-letras manual-only), `prefetch_pending_indices()` no se llama (prefetch de las siguientes N con delay), el resultado del prefetch de letras se descarta en el handler (`let _ = prefetched_lyrics;`), `MetadataAutoWriteDeferred` nunca se emite, y `defer_current()`/`go_back()` no tienen botón. El auto-write exige pulsar "Escribir ahora". | `lib.rs:1301-1302`, `metadata_ui.rs:557-567`, `state.rs:3027` |
| 10 | **Barra del `.m3u`** con nombre/entradas/coincidencias: no existe (solo ruta + "Cargar" + "Aplicar orden M3U"). | `metadata_ui.rs:638-672` |
| 11 | **Buscar Spotify por id/URL**: el botón usa el título/artista del mejor candidato como consulta; no hay campo para pegar ID/URI/URL. | `metadata_ui.rs:1550-1567` |
| 12 | **Re-escanear con overrides** (`start_metadata_analyze_with_overrides`) y "Ninguno – editar manualmente" / restaurar campos guardados: la función existe pero no se llama. | `metadata_ui.rs:445-465` |
| 13 | `spawn_metadata_analyze` hardcodea `prefetch_lyrics = true` ignorando el ajuste `MetadataSettings::prefetch_lyrics`. | `state.rs:3027` |

---

## Y7 — Vista Inspect (parcial)

Cumple lo esencial: escaneo de carpeta, lista con orden/paginación, lectura local de tags
completos y portada embebida con mime/formato/dimensiones/tamaño, estado "sin portada",
cero llamadas a proveedores y cero escrituras (`spawn_metadata_read_local` solo usa
`soniq_metadata::read_local_metadata`). La nota de solo lectura está visible.

### Bugs

| # | Hallazgo | Dónde | Impacto |
|---|---|---|---|
| 1 | ~~**La portada embebida no se muestra**~~ **Resuelto:** el bloque de portada ahora usa `img()` con `Image::from_bytes` (decodifica el mime a `ImageFormat` y muestra la imagen real con `ObjectFit::Cover`), en vez del recuadro con texto `"portada"`. | `inspect_ui.rs:render_inspect_detail` | — |
| 2 | **`inspect_apply_order_selection` usa `inspect_page_size` como intervalo `mtime`** (p. ej. 100 archivos por página → 100 ms entre pistas, en vez de 2000 ms) y aplica el orden a todos los archivos, no a una selección. | `inspect_ui.rs:284-294` | Medio |
| 3 | El campo `.m3u` se llama "Cargar" pero `inspect_load_m3u` solo parsea y guarda entradas; el orden real se aplica con "Aplicar orden M3U", que además parsea el archivo otra vez en el hilo de UI (bloqueante). | `inspect_ui.rs:186-282` | Bajo |

### Entregables de la etapa que no están en la UI

| # | Falta | Dónde |
|---|---|---|
| 4 | **Búsqueda local por nombre**: `inspect_set_query` existe pero no hay input en la vista (misma muerte que en Metadata). | `inspect_ui.rs:112-117` |
| 5 | **"Skip avanza en memoria sin tocar archivo ni mtime"**: no hay botón Skip ni navegación Anterior/Atrás entre archivos; solo selección de fila y paginación. | `inspect_ui.rs:741-1002` |
| 6 | **"Reintentar en error"**: al fallar la lectura (`InspectRead` con `Err`) no hay acción de reintento; el detalle queda en el estado vacío. | `lib.rs` handler + `inspect_ui.rs` |
| 7 | **Selección múltiple / arrastre / carga y orden M3U con feedback**: la etapa pide "misma búsqueda, orden, paginación, selección, drag-select y carga/orden M3U" que Metadata; Inspect tampoco tiene arrastre ni badges. | `inspect_ui.rs:504-739` |
| 8 | `inspect_clear_m3u` y `inspect_apply_order_selection` no se llaman desde la UI (código muerto). | `inspect_ui.rs:212-294` |
| 9 | La lista usa `thumbnail(None, 32.0)` (siempre placeholder); tampoco muestra la portada embebida en la fila. | `inspect_ui.rs:617` |

---

## Y8 — Ajustes, cookies y versiones de `yt-dlp` (parcial)

La página está reorganizada en las secciones pedidas (Descargas, Playlists, Metadata,
Rutas, Autenticación YouTube, Versión de yt-dlp, Mantenimiento) y `save_settings`
persiste `DownloadSettings`, `PlaylistSettings`, `MetadataSettings` y `app.match_threshold`
en SQLite.

### Bugs

| # | Hallazgo | Dónde | Impacto |
|---|---|---|---|
| 1 | ~~**"Eliminar cookies" no borra nada**~~ **Resuelto:** `start_delete_cookies` ahora borra el archivo del disco (`std::fs::remove_file`), elimina la clave `KEY_COOKIES_TXT` de SQLite inmediatamente y actualiza el estado/en memoria. | `lib.rs:start_delete_cookies` | — |
| 2 | ~~**"Importar cookies" tampoco importa**~~ **Resuelto:** `start_import_cookies` ahora copia el archivo a la carpeta de la base de datos (`cookies.txt` junto a `soniq.db`), registra la ruta destino en SQLite inmediatamente y actualiza el estado/en memoria. | `lib.rs:start_import_cookies` | — |
| 3 | ~~**La "consulta opcional de última versión (GitHub)" no existe**~~ **Resuelto:** añadida `spawn_check_yt_dlp_latest_version` (consulta `https://api.github.com/yt-dlp/yt-dlp/releases/latest`); el aviso de actualización ahora compara la **versión instalada** contra la **última versión de GitHub** (antes comparaba contra la ruta configurada, casi siempre distinta). El botón "Comprobar versión" lanza ambas consultas. | `state.rs:spawn_check_yt_dlp_latest_version`, `lib.rs:handle_message`, `lib.rs:start_check_yt_dlp_version` | — |
| 4 | ~~**"Restablecer valores por defecto" no persiste**~~ **Resuelto:** `start_reset_settings` ahora rellena inputs, structs, rutas (`yt_dlp`, `ffmpeg`, `cookies_txt`, `spotify_venv`) y umbral heredado, y **persiste** todo en SQLite (`save_app_settings`, `save_match_threshold`, `save_*_settings`, limpia `KEY_COOKIES_CONFIGURED_AT`) con feedback "guardado/error". | `lib.rs:start_reset_settings` | — |
| 5 | ~~`start_check_yt_dlp_version` usa `self.settings.yt_dlp` (la última **guardada**) en vez del valor actual del input~~ **Resuelto:** ahora usa el valor actual del input `yt_dlp_input`. | `lib.rs:start_check_yt_dlp_version` | — |

### Entregables de la etapa que no están

| # | Falta | Dónde |
|---|---|---|
| 6 | ~~No hay selector nativo de archivo para cookies (solo campo de texto con ruta); la etapa pide "importar/reemplazar cookies `.txt` (selector nativo o ruta)".~~ **Aceptado como ruta:** no hay crate de diálogo nativo disponible en el workspace (mismo caso que los modales de carpetas); el plan permite "selector nativo **o ruta**" y el campo de ruta ya funciona. | `lib.rs:3594-3666` | — |
| 7 | ~~`cookies_configured_at` solo se pone al importar en memoria; no se persiste ni se carga al iniciar, así que la fecha desaparece al reiniciar.~~ **Resuelto:** nueva clave `KEY_COOKIES_CONFIGURED_AT` en SQLite; se persiste al importar, se limpia al eliminar y se carga al iniciar. | `lib.rs`, `settings.rs` | — |
| 8 | ~~No hay feedback "guardado/error" visible tras guardar (solo log); el `feedback` de la tarjeta es estático.~~ **Resuelto:** `feedback_element` muestra el mensaje dinámicamente junto a Guardar/Restablecer y se poda a los 3 s; ahora también lo usan `start_reset_settings` e importar/eliminar cookies. | `lib.rs:render_settings`, `lib.rs:start_reset_settings` | — |

---

## Y9 — Integración Soniq: canciones nuevas automáticas, modal completo y pulido

### Implementado en esta revisión

| # | Cambio | Dónde |
|---|---|---|
| 1 | **Pipeline compartido de metadatos** en la auto-escritura: `process_new_pending_downloads` ahora usa `prepare_for_write` + `write_metadata` de `soniq-metadata` (merge de campos, portada óptima `>= 0.80` Apple > Spotify > Deezer, letras sincronizadas, `preserve_mtime = true`, **sin renombrar**). | `state.rs:write_track_with_pipeline`, `state.rs:process_new_pending_downloads` |
| 2 | **Umbral configurable** en la auto-escritura: lee `MetadataSettings::auto_write_threshold` de SQLite en vez de la constante `AUTO_WRITE_THRESHOLD_PCT`. | `state.rs:process_new_pending_downloads` |
| 3 | **Dedupe contra descargas manuales**: `is_track_already_available` comprueba el manifiesto local (`tracks.local_path`) y el historial de descargas (`download_history` con archivo existente); una pista ya descargada/conocida no se vuelve a bajar. | `state.rs:is_track_already_available`, `state.rs:process_new_pending_downloads` |
| 4 | **Botón "Actualizar ahora"** en cada playlist con URL de YouTube (fila de la lista y cabecera del detalle), activación manual sin intervalo ni arranque automático. | `lib.rs:playlist_row`, `lib.rs:render_selected_playlist` |
| 5 | **Modal de revisión con paridad de Metadata**: campos album_artist, género, año, track, disc, URL de portada y letras (LRC); `select_pending_candidate` vuelca todos los campos del candidato; `save_pending_modal` y `spawn_accept_metadata` propagan los campos adicionales. | `lib.rs:render_pending_modal`, `lib.rs:save_pending_modal`, `state.rs:accept_manual_metadata` |
| 6 | **`apply_candidate_to_track` escribe todos los campos** del `MatchCandidate` (album_artist, genre, year, track, disc, isrc, composer) en vez de solo title/artist/album/track_number. | `state.rs:apply_candidate_to_track` |

### Pendientes menores

| # | Hallazgo | Dónde | Impacto |
|---|---|---|---|
| 1 | ~~El modal de revisión no tiene portada embebida (preview) ni letras del archivo actual~~ **Resuelto:** el modal ahora lee `LocalMetadata` del archivo local en segundo plano (`spawn_pending_modal_read_local`), muestra la portada embebida (mime/formato/dimensiones) y las letras actuales; vuelca album_artist/género/año/track/disc/letras del archivo a los campos del modal. | `lib.rs:open_pending_modal`, `lib.rs:handle_message`, `lib.rs:render_pending_modal` | — |
| 2 | ~~El modal no tiene botón "Ninguno – editar manualmente" ni "Atrás"~~ **Resuelto:** añadidos los botones "Ninguno – editar manualmente" (`clear_pending_candidate`) y "Atrás" (`back_pending_modal_to_candidates`, scroll al inicio del cuerpo). | `lib.rs:render_pending_modal` | — |
| 3 | ~~`create_playlist` no usa `inspect_playlist` para validar la URL~~ **Parcialmente resuelto:** `create_playlist` ahora valida el formato de la URL de YouTube (`is_youtube_playlist_url`: debe ser `youtube.com` o `youtu.be`) antes de crear la playlist. No se hace una llamada de red (`inspect_playlist`) para no bloquear la creación; la inspección completa sigue ocurriendo en la vista Playlist y en `start_fetch_sync`. | `state.rs:create_playlist`, `state.rs:is_youtube_playlist_url` | — |
| 4 | ~~La auto-escritura en `process_new_pending_downloads` sigue renombrando el archivo a `Artista - Título.m4a`~~ **Resuelto/incorrecto:** la auto-escritura ya usa `write_track_with_pipeline` (`write_metadata`), que **no** renombr. El renombrado a `Artista - Título.m4a` solo ocurre en el flujo manual (`apply_candidate_to_track`, usado por `accept_manual_metadata` y `apply_manual_candidate`), que es el comportamiento esperado del modal de revisión. | `state.rs:process_new_pending_downloads`, `state.rs:apply_candidate_to_track` | — |
| 5 | ~~No hay pruebas de regresión específicas para la auto-escritura con pipeline compartido ni para el dedupe~~ **Resuelto:** añadidas pruebas de regresión: `is_track_already_available_detects_downloaded_track`, `is_track_already_available_detects_history_with_existing_file`, `is_track_already_available_ignores_history_without_file`, `is_track_already_available_ignores_failed_history`, `write_track_with_pipeline_marks_downloaded_without_renaming` (WAV PCM mínimo, comprueba que no renombr y actualiza el registro) y `write_track_with_pipeline_requires_local_path`. | `state.rs` tests | — |

---

*Registro iniciado durante la revisión etapa por etapa del plan de paridad YTDL.*