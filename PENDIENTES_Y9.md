# Pendientes — Etapa Y9 (Integración Soniq: canciones nuevas, modal completo y pulido)

> Revisión del 2026-12-29 contra `STAGES_YTDL_PARITY_RUST.md` (Y9) y el código actual.
> Estado de la revisión: `cargo check --workspace` OK y `cargo test --workspace` en verde.
> **No commitear `soniq.db`** (sin trackear).
>
> Regla para ejecutar: hacer **una sola tarea por sesión** (son autocontenidas para no pasar
> de ~150k de contexto), marcar la casilla al terminar y no avanzar a la siguiente sin
> aprobación. Al cerrar Y9 sugerir commit de una línea y esperar aprobación.
>
> **Estado 2026-12-29: secciones A, B y C completadas y commiteadas** (A1–A6, B1–B4, C1–C8).
> Quedan D1/D2 (docs, hechas), D3 (prueba release, hecha) y D4 (checklist manual, a cargo
> del usuario). Commit de cierre pendiente de aprobación.

## Lo que sí quedó bien

- Botón **“Actualizar ahora”** manual (fila de playlist y cabecera del detalle), sin intervalo
  ni ejecución al abrir la app.
- Diff incremental por `videoId` con snapshot aprobado; al anexar delta no se reordena lo
  bloqueado, y `mtime` secuencial solo del delta (`finalize_new_tracks_con_snapshot_solo_anexa_el_delta`).
- Descarga en orden de YouTube y auto-write con pipeline compartido
  (`prepare_for_write` + `write_metadata`, sin renombrar, respetando umbral).
- `missing`/`failed` no borran archivos ni entradas del `.m3u`; un fallo de descarga no corta
  el resto (reintentos con backoff/jitter).
- Modal de revisión ya tiene campos extra, lectura local de portada/letras y botones
  “Ninguno”/“Atrás”; tests de dedupe/auto-write presentes.
- Documentación: README enlaza el plan; `STAGES_RUST.md` menciona el plan.

## Hallazgos principales (resumen)

1. Un archivo local de un `.m3u` existente/importado puede volver a descargarse porque al
   resolver su `videoId` no se enlaza el `local_path` en `tracks`.
2. El dedupe contra `download_history` omite la descarga pero no adopta el archivo: la pista
   queda `Pending` sin `local_path` y no entra al `.m3u`.
3. La auto-escritura ignora `PlaylistSettings` (calidad, contenedor, embed, reintentos,
   `skip_existing`) y `MetadataSettings` (`auto_write_enabled`, `prefetch_lyrics`).
4. El modal de revisión muestra inputs de portada y letras, pero **no los guarda**; la
   portada embebida es un recuadro “portada” (no la imagen); una lectura local tardía pisa
   ediciones del usuario.
5. `approve_snapshot` del motor/CLI sigue guardando `video_id = None` (el flujo de la app sí
   resuelve; el CLI/sync crate no).
6. Si falla la escritura de metadatos tras descargar, la pista queda `Pending` sin
   `local_path`, el archivo queda huérfano y el próximo sync la vuelve a tratar.
7. Faltan algunos entregables de paridad del modal, docs (`REQUIREMENTS_RUST.md` sin enlace)
   y checklist manual/prueba release.

---

## A. Auto-add, dedupe y snapshot (una tarea por bloque)

- [x] **A1. Enlazar entradas locales del `.m3u` resueltas a `tracks`**
  - **Dónde:** `crates/app/src/state.rs` (`run_fetch_sync`, bloque de `resolve_entries` ~1018–1058).
  - **Problema:** al resolver una entrada local por título/`[videoId]` solo se hace
    `upsert_playlist_track`; si no existe `TrackRecord` con `local_path`, `SyncEngine` la crea
    `Pending` sin ruta y se vuelve a descargar (playlists importadas/existentes).
  - **Qué hacer:** resolver la ruta real de la entrada (relativa al padre del `.m3u` si aplica),
    comprobar que el archivo existe y hacer `upsert_track` con `local_path`, título/artista/
    duración remotos y estado `Downloaded` (o `Pending` con `local_path` si se prefiere revisar,
    pero **nunca** sin `local_path`). Debe hacerse **antes** de `downloaded_tracks_snapshot`
    para que `restore_downloaded_tracks` lo conserve.
  - **Criterio:** test con `.m3u` + archivo local existente y remoto con mismo título: tras
    `run_fetch_sync` no se llama a descarga, hay una sola entrada en `.m3u` y el `TrackRecord`
    tiene `local_path`.

- [x] **A2. Dedupe contra `download_history`: adoptar el archivo existente**
  - **Dónde:** `crates/app/src/state.rs` (`is_track_already_available` ~2286, uso en
    `process_new_pending_downloads` ~2494).
  - **Problema:** si el historial tiene una descarga completada con archivo válido, se hace
    `skipped_existing += 1; continue;` y la pista sigue `Pending` sin `local_path`; nunca entra
    al `.m3u` y se repite en cada sync.
  - **Qué hacer:** cambiar el helper para devolver `Option<PathBuf>` (o `Option<DownloadHistoryEntry>`)
    y, al omitir la descarga, actualizar el `TrackRecord` con ese `local_path`, `file_size`,
    `file_mtime_ns`, estado `Pending`/`Downloaded` (decisión: `Pending` para revisión o
    `Downloaded` si se adopta tal cual) y `last_seen_yt_at`. Dejar que `finalize_new_tracks`
    lo añada al `.m3u` y estampe su `mtime`.
  - **Criterio:** test: historial `Completed` + archivo temporal existente → no se descarga,
    la pista queda con `local_path` y aparece en el `.m3u`; historial con archivo inexistente
    sigue descargando.

- [x] **A3. Verificar existencia de archivos antes de considerarlos disponibles/restaurar**
  - **Dónde:** `crates/app/src/state.rs` (`restore_downloaded_tracks` ~1158 y
    `is_track_already_available` ~2286).
  - **Qué hacer:** en `restore_downloaded_tracks`, no restaurar un snapshot cuyo
    `local_path` ya no exista en disco (`Path::is_file()`); en el dedupe de manifiesto,
    comprobar también que el archivo exista.
  - **Criterio:** test: track con `local_path` a archivo borrado no se restaura como
    descargado (queda pendiente de re-descarga); archivo existente se restaura igual que hoy.

- [x] **A4. `approve_snapshot` del motor/CLI debe resolver `video_id`**
  - **Dónde:** `crates/sync/src/engine.rs` (`approve_snapshot` ~167–219) y/o
    `crates/cli/src/lib.rs` (`run_approve` ~347).
  - **Problema:** el motor crea entradas con `video_id: None` e `is_locked: true`; el snapshot
    no bloquea nada en el siguiente sync. La app tiene su propia resolución en
    `state.rs:run_approve` que sí funciona.
  - **Qué hacer:** centralizar la resolución (ruta → `videoId` por `tracks.local_path` y/o
    título normalizado, reutilizando la lógica de `state.rs` o moviéndola a `soniq-sync`),
    guardar `video_id` y bloquear solo lo resuelto; actualizar CLI para usarla.
  - **Criterio:** test de sync: aprobar snapshot con `.m3u` que contiene una pista conocida y
    volver a sincronizar → `already_approved_count >= 1` y `new_pending_count` no incluye esa
    pista; actualizar `cli_integration.rs` (`sync_then_approve_marks_tracks`) para cubrirlo.

- [x] **A5. Fallo al escribir metadatos tras descargar no debe dejar estado huérfano**
  - **Dónde:** `crates/app/src/state.rs` (`process_new_pending_downloads`, rama `Some(index)`
    ~2598–2617).
  - **Problema:** si `write_track_with_pipeline` devuelve error solo se loguea; la pista sigue
    `Pending` sin `local_path` aunque el archivo ya está descargado.
  - **Qué hacer:** en caso de error, actualizar el registro con `local_path`, tamaño y `mtime`
    del archivo recién descargado y marcarlo `Failed` (`mark_track_failed` o upsert con
    `TrackStatus::Failed` y `last_error`), de modo que “Reintentar fallidas” o el próximo sync
    lo retomen sin re-descargar ciegamente. Registrar el error en Logs.
  - **Criterio:** test unitario con helper que simule fallo de escritura (o revisar rama) y
    verificar que el registro conserva `local_path` y estado `Failed`; la corrida sigue con la
    siguiente pista.

- [x] **A6. Alinear pista bajo umbral con “no escribir ningún tag” de Etapa 6**
  - **Dónde:** `crates/app/src/state.rs` (`process_new_pending_downloads`, rama `None`
    ~2645–2667).
  - **Problema:** hoy escribe tags básicos (`write_tags` con título/artista) aunque Etapa 6 de
    `STAGES_RUST.md` dice “si no supera: no escribir ningún tag”. Decidir una de dos:
    eliminar esa escritura (y conservar nombre `Título [videoId].m4a`), o dejar el
    comportamiento actual y documentar la excepción en `STAGES_RUST.md`.
  - **Criterio:** decisión aplicada y test/nota coherente con la documentación.

---

## B. Opciones configuradas, progreso y reporte

- [x] **B1. Aplicar `PlaylistSettings` en la descarga de nuevas pistas**
  - **Dónde:** `crates/app/src/state.rs` (`process_new_pending_downloads` ~2400–2443 y
    `download_with_retry` ~2188).
  - **Qué hacer:** cargar `load_playlist_settings(db)` y usar `quality`, `container`,
    `embed_thumbnail`, `embed_metadata`, `skip_existing` y `retries` (0–5) en `YtDlpOptions`
    y en el tope de intentos de `download_with_retry` (hoy `container: "m4a"`, embeds `false`,
    `retries: 0`, tope fijo 3).
  - **Criterio:** helper testeable `build_yt_dlp_options(settings, …)` con test de que cambian
    calidad/contenedor/embeds y que `retries = 0` hace un solo intento y `retries = 2` permite
    hasta 3.

- [x] **B2. Respetar `auto_write_enabled` y `prefetch_lyrics` en el auto-add**
  - **Dónde:** `crates/app/src/state.rs` (`process_new_pending_downloads` ~2465).
  - **Qué hacer:** leer el `MetadataSettings` completo: si `auto_write_enabled == false`, no
    buscar/aplicar auto-write y mandar todas las pistas a revisión (`Pending` con `local_path`);
    pasar `include_lyrics = settings.prefetch_lyrics` (o el criterio acordado) a
    `prepare_for_write` en vez del `true` fijo.
  - **Criterio:** test/verificación de que con auto-write apagado no se escriben tags de
    proveedor y la pista queda pendiente con archivo local; con `prefetch_lyrics = false` no se
    consultan letras.

- [x] **B3. Progreso por pista y reporte en Logs/Descargas**
  - **Dónde:** `crates/app/src/state.rs` (`download_with_retry` / `process_new_pending_downloads`),
    `crates/app/src/lib.rs` (logs/estado).
  - **Qué hacer:** emitir eventos de progreso durante cada descarga del sync (porcentaje/
    velocidad/ETA si `YtDlpRunner::download` acepta callback, o al menos inicio/fin por pista
    con contador `x/N`) y registrar en `download_history` el resultado (o documentar que el
    sync solo reporta en Logs si no se quiere poblar Descargas). Verificar que el resumen
    final incluye `missing`/`fallidas`.
  - **Criterio:** durante “Actualizar ahora” los Logs muestran avance por pista y el resultado
    final; no rompe dedupe (si se registra historial, no debe confundir A2).

- [x] **B4. Decidir uso de `inspect_playlist`/jobs en el flujo de playlist**
  - **Dónde:** `crates/app/src/state.rs` (`create_playlist` ~532, `fetch_remote_tracks` ~858,
    `run_fetch_sync`) y `crates/app/src/lib.rs`.
  - **Problema:** Y9 pide usar `inspect_playlist`/jobs/opciones “cuando corresponda”; hoy
    `create_playlist` solo valida formato de URL y el sync usa `yt-dlp --flat-playlist` directo
    fuera de `DownloadJobManager`.
  - **Qué hacer:** si se mantiene el camino directo, documentar la decisión en
    `HALLAZGOS_REVISION.md`/`STAGES_YTDL_PARITY_RUST.md` (pequeño). Si se integra, crear una
    tarea aparte para: validar URL con `inspect_playlist` (asíncrono, no bloquear creación) o
    registrar el sync como job visible en Descargas. **No mezclar ambas cosas en una sesión.**

---

## C. Modal de revisión (paridad con Metadata)

- [x] **C1. Guardar las letras editadas desde el modal**
  - **Dónde:** `crates/app/src/lib.rs` (`save_pending_modal` ~1251, `render_pending_modal`
    ~5074) y `crates/app/src/state.rs` (`accept_manual_metadata` ~2950,
    `spawn_accept_metadata` ~2991, `apply_candidate_to_track` ~1984).
  - **Problema:** `pending_modal_lyrics` no se pasa a ningún guardado; en candidato se ignoran
    las letras editadas y en guardado manual no se escriben.
  - **Qué hacer:** pasar el texto de letras a `spawn_accept_metadata`/`accept_manual_metadata`
    y a la ruta de candidato; construir `FinalMetadata`/`TagUpdate.lyrics` (vacío explícito
    limpia letra) y escribir con `preserve_mtime`. Mantener el renombrado actual del flujo
    manual. Añadir test de la función pura que arma el `FinalMetadata`/`TagUpdate`.
  - **Criterio:** editar letras en el modal y guardar (con o sin candidato) modifica el tag de
    letras del archivo.

- [x] **C2. Guardar URL de portada editada y botón “Quitar portada”**
  - **Dónde:** mismo flujo que C1 + `render_pending_modal`.
  - **Qué hacer:** pasar `pending_modal_cover_url` al guardado, descargar la portada con el
    cliente HTTP existente y escribirla normalizada (reutilizar `soniq-metadata` o
    `write_tags` como hoy); añadir estado `pending_modal_clear_cover` + botón “Quitar portada”
    que llegue a `FinalMetadata.clear_cover`/`TagUpdate.clear_cover`. Si la URL está vacía no
    borrar portada existente salvo “Quitar” explícito.
  - **Criterio:** cambiar URL y guardar embebe nueva portada; “Quitar portada” la elimina sin
    tocar otros tags; tests de la construcción de `TagUpdate`.

- [x] **C3. Mostrar la imagen real de portada en el modal**
  - **Dónde:** `crates/app/src/lib.rs` (`render_pending_modal` ~5076–5101).
  - **Problema:** hoy pinta un recuadro con texto `"portada"`, aunque `LocalMetadata.cover`
    trae bytes/formato/mime.
  - **Qué hacer:** usar `img()` + `Image::from_bytes` decodificando el mime a `ImageFormat`
    igual que la corrección de Inspect (`inspect_ui.rs`), manteniendo mime/dimensiones debajo
    y el placeholder “Sin portada embebida” si no hay.
  - **Criterio:** al abrir una pista con portada embebida se ve la imagen en el modal; sin
    portada se ve el placeholder.

- [x] **C4. No pisar ediciones del usuario al llegar `PendingModalLocalRead`**
  - **Dónde:** `crates/app/src/lib.rs` (`open_pending_modal` ~1083,
    `handle_message::PendingModalLocalRead` ~1640, `select_pending_candidate` ~1138).
  - **Problema:** el handler vuelca album_artist/género/año/track/disc/letras aunque el
    usuario ya haya escrito antes de que termine la lectura en segundo plano.
  - **Qué hacer:** añadir un flag por modal (`pending_modal_local_applied` / generación de
    apertura) y solo volcar campos locales si el usuario no tocó el formulario; o volcar solo
    los inputs cuyo valor siga igual al inicial. Al cambiar de pista/reabrir, resetear.
  - **Criterio:** abrir modal y escribir rápido en un campo extra mientras tarda la lectura
    conserva lo tecleado; al abrir sin tocar sí aparecen tags locales.

- [x] **C5. Validación numérica del formulario del modal**
  - **Dónde:** `crates/app/src/lib.rs` (`save_pending_modal` ~1281–1283).
  - **Problema:** `parse().ok()` convierte texto inválido en `None` silenciosamente.
  - **Qué hacer:** validar año (rango razonable, p. ej. 1–9999 o 1900–2100), track y disc
    (> 0) y mostrar `pending_modal_error` sin cerrar ni guardar si hay error; permitir vacío
    como “sin valor”.
  - **Criterio:** escribir “abc” en año/track/disc muestra error visible y no guarda; vacío
    guarda `None`.

- [x] **C6. Re-escaneo con override de álbum y “Re-consultar letras” en el modal**
  - **Dónde:** `crates/app/src/lib.rs` (`start_modal_rescan` ~1212), `crates/app/src/state.rs`
    (`rescan_metadata` ~2855, `spawn_rescan_metadata` ~3031).
  - **Qué hacer:** pasar también el álbum editado a `spawn_rescan_metadata`/`rescan_metadata`
    y usarlo en `FileInfo::new(title, artist, album, 0)`; añadir botón “Re-consultar letras”
    que use el título/artista actuales y llene `pending_modal_lyrics` con la letra sincronizada
    (o muestre aviso si no hay).
  - **Criterio:** re-escanear con álbum editado altera el scoring/consulta; el botón de letras
    rellena el textarea con LRC o informa “sin letras sincronizadas”.

- [x] **C7. Detalles completos de candidatos y portadas alternativas en el modal**
  - **Dónde:** `crates/app/src/lib.rs` (`render_pending_modal` ~5287–5393).
  - **Qué hacer:** mostrar en cada candidato año/género/album_artist/track/disc/ISRC/composer
    (expandible) y, si hay portada, URL/miniatura/dimensiones; si el framework de imágenes ya
    está disponible, reutilizar `img()`. Opcional: selector de portada alternativa entre
    candidatos para rellenar `pending_modal_cover_url`.
  - **Criterio:** el usuario ve los mismos datos relevantes que en Metadata antes de aplicar;
    compila y no rompe el layout del modal.

- [x] **C8. Restaurar campos guardados al elegir “Ninguno – editar manualmente”**
  - **Dónde:** `crates/app/src/lib.rs` (`clear_pending_candidate` ~1197,
    `select_pending_candidate` ~1138).
  - **Qué hacer:** guardar una copia de los campos/portada/letras al abrir el modal (o antes de
    seleccionar candidato) y restaurarlos al pulsar “Ninguno”; si no hay copia, conservar los
    actuales como hoy.
  - **Criterio:** seleccionar candidato → “Ninguno” devuelve los valores previos del archivo/
    edición, sin perderlos.

---

## D. Documentación, pruebas y cierre

- [x] **D1. Actualizar la lista de vistas en `README.md`**
  - **Dónde:** `README.md:9` (hoy dice “cuatro vistas: Playlists, Importar, Logs y Ajustes”).
  - **Qué hacer:** listar las vistas reales (`Buscar`, `Descargas`, `Playlist`, `Metadata`,
    `Inspect`, `Playlists`, `Importar`, `Logs`, `Ajustes`) y mencionar que las canciones
    nuevas se activan manualmente con “Actualizar ahora”.

- [x] **D2. Enlazar el plan YTDL desde `REQUIREMENTS_RUST.md`**
  - **Dónde:** `REQUIREMENTS_RUST.md` (no menciona `STAGES_YTDL_PARITY_RUST.md`).
  - **Qué hacer:** añadir una nota/tabla de documentación con el enlace al plan de paridad y el
    estado Y9, igual que hacen `README.md` y `STAGES_RUST.md`.

- [x] **D3. Prueba de build release**
  - **Dónde:** raíz del repo.
  - **Qué hacer:** ejecutar `cargo build --release -p soniq-app` y anotar resultado/fecha al
    pie de este archivo. (La revisión actual solo verificó check/test en debug.)

- [ ] **D4. Checklist manual de la app (a cargo del usuario)**
  - Playlists existente/importada: “Actualizar ahora” no re-descarga ni duplica pistas locales
    ya presentes en el `.m3u`.
  - Playlist con URL: “Actualizar ahora” detecta solo canciones nuevas, las descarga en orden
    de YouTube con las opciones de Ajustes, aplica auto-write o las deja pendientes, añade al
    `.m3u` solo el delta y estampa `mtime` solo del delta.
  - Verificar que un fallo de red/cancelación no borra archivos ni entradas aprobadas y se
    reporta como `failed`/`missing` en UI/Logs.
  - Aprobar snapshot en Ajustes/Playlists → segundo “Actualizar ahora” sin cambios no altera
    `.m3u` ni `mtime`; `already_approved` refleja lo bloqueado.
  - Modal de revisión: editar título/artista/álbum/album_artist/género/año/track/disc/portada/
    letras, re-escanear con overrides, ver candidatos, aplicar candidato, “Ninguno”, “Atrás”,
    guardar con/sin candidato y confirmar tags escritos y renombrado/repoint del `.m3u`.
  - Dedupe: descargar una pista manualmente desde Buscar y luego lanzar “Actualizar ahora” en
    una playlist que la incluya → no se vuelve a bajar y queda registrada en el `.m3u`.
  - Smoke test de cada vista: Buscar, Descargas, Playlist, Metadata, Inspect, Playlists,
    Importar, Logs, Ajustes.

## Cierre de etapa

- [x] Ejecutar `cargo check --workspace`, `cargo test --workspace` y build release.
  - `cargo check --workspace`: OK (solo warnings preexistentes de `soniq-providers`/`soniq-downloader`).
  - `cargo test --workspace`: OK (exit 0, 0 fallos; 77 tests en `soniq-app`).
  - `cargo build --release -p soniq-app`: OK (2026-12-29, ~33 s, sin errores).
- [ ] Sugerir commit de una línea (p. ej. `fix: completa integración Y9, dedupe y modal de revisión`)
  y esperar aprobación antes de commitear o avanzar.
