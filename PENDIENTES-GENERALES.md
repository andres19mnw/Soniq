# Pendientes generales — UI de `soniq-app`

> Folleto de cabos sueltos de la ronda de pulido de UI (GPUI) tras probar la app en vivo.
> Fecha: 2026-12-29. Archivo sin trackear en git (igual que los `PENDIENTES_Y*.md`).
>
> Contexto: los cambios de UI de esta ronda están **sin commitear** en el árbol de trabajo
> (`crates/app/src/{download_ui,icons,lib,metadata_ui,playlist_ui,state}.rs`). El release
> `target/release/soniq-app.exe` quedó compilado con ellos.

## Hecho en esta ronda (queda pendiente de commit)

- **Miniaturas** desbordadas corregidas: `thumbnail` en `download_ui.rs` envuelve el `img`
  en un div con `size` + `overflow_hidden` + `flex_shrink_0`.
- **Menú lateral** reordenado y renombrado: "Playlist M3U" primero; "Playlist downloader";
  "Importar" y "Logs" al final. Encabezados de vista coherentes.
- **Icono propio de Importar** (`icons.rs`), antes idéntico al SVG de `DOWNLOAD`.
- **Vista Metadata**: botón asc/desc eliminado (la dirección se invierte al pulsar el mismo
  filtro); pie fijo abajo; filas scrolleables en su propio contenedor; "Expandir lista" oculta
  la tarjeta de carpeta.
- **Inspector solo en Playlist M3U**: el panel derecho y su botón de cabecera solo se
  renderizan con `view == View::Playlists`; en el resto de vistas el área principal ocupa
  todo el ancho.
- **"Expandir lista" no oculta controles**: búsqueda, orden y selección quedan siempre
  visibles (se quitó el `if !expanded` que los envolvía).
- **Auto-scroll al arrastrar** (parcial, ver pendientes): se dispara desde los
  `on_mouse_move` de las filas y del contenedor (sin timer en background, que rompía la
  selección por arrastre).

## Pendientes

### 1. Auto-scroll continuo manteniendo el ratón quieto en el borde
- **Estado actual:** el auto-scroll solo avanza cuando el ratón se **mueve** cerca del borde
  (franja de 56 px, paso de 28 px). Si se deja el ratón completamente quieto en el borde, la
  lista hace un paso y se detiene.
- **Por qué no es un timer:** el primer intento usaba `cx.spawn` con un `loop` de 16 ms, pero
  ese task en background interfería con la entrega de eventos de ratón y **rompía la selección
  por arrastre** (los `on_mouse_move` de las filas dejaban de extender la selección).
- **Qué haría falta:** un timer que desplace el scroll **sin** forzar un re-render completo de
  las filas (p. ej. mover solo el offset del scroll y notificar sin reconstruir el árbol), o
  extender la selección a la fila bajo el cursor tras cada paso. Ojo: los `bounds` del scroll
  (`bounds_for_item`) se actualizan en el siguiente prepaint, así que immediately after
  `set_offset` están desfasados un paso.
- **Archivos:** `crates/app/src/metadata_ui.rs` (`metadata_autoscroll_from_cursor`).

### 2. Extensión de selección durante el auto-scroll (cursor quieto)
- Cuando la lista se desplaza con el cursor quieto, las filas reveladas no se seleccionan
  automáticamente (no llega un `on_mouse_move` nuevo). En la práctica el usuario mueve el
  ratón y `metadata_drag_over` extiende la selección, pero no es idéntico a un explorador.
- Ligado al punto 1.

### 3. Verificar en vivo (checklist manual, a cargo del usuario)
- [ ] Pie fijo en modo normal **y** expandido (resumen, paginación, "Procesar / Aplicar
      orden / Aplicar orden M3U" siempre visibles sin scrollear entre las filas).
- [ ] Scroll de la lista funciona en ambos modos (antes se congelaba al expandir).
- [ ] "Expandir lista" oculta solo la tarjeta de carpeta y deja búsqueda/orden/selección.
- [ ] Inspector solo aparece en Playlist M3U.
- [ ] Selección por arrastre extiende la selección sobre las filas (regresión corregida).
- [ ] Auto-scroll al acercarse a los bordes (al menos moviendo el ratón).

### 4. Commit de los cambios de UI pendientes
- Los cambios de esta ronda están sin commitear. Sugerencia de commit de una línea:
  - `fix: pie fijo, scroll, inspector solo en Playlist M3U y auto-scroll en la app`
- **Separar** el feature de icono/logo de la app (que ya estaba en el árbol de trabajo y no
  es de esta ronda): `AGENTS.md`, `Cargo.lock`, `crates/app/Cargo.toml`, `crates/app/assets/`,
  `crates/app/build.rs`, `crates/app/src/logo_data.rs`. Preguntar antes de mezclarlos.
- **No commitear** `soniq.db` ni los `PENDIENTES*.md` (sin trackear).

## Notas de verificación

- `cargo check -p soniq-app` limpio (solo warnings preexistentes de `soniq-providers` y
  `soniq-downloader`).
- `cargo test -p soniq-app --lib`: 77/77 en verde.
- El exe release se bloquea si Soniq está abierta ("Acceso denegado os error 5"); cerrar la
  app antes de `cargo build --release -p soniq-app` (~4 s incremental).
- `track_scroll` en `Div` requiere `.id(...)`; `bounds_for_item(ix)` indexa por hijo directo
  del contenedor scrolleable (posición de página), no por `file_index`.