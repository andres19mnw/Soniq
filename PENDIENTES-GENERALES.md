# Pendientes generales — `soniq-app`

> Archivo sin trackear en git (igual que los `PENDIENTES_Y*.md`).
> Solo se listan objetivos y trabajo por hacer; el estado de verificación manual y commits
> no vive aquí.

## 1. Auto-scroll continuo manteniendo el ratón quieto en el borde

- **Objetivo:** la lista debe desplazarse de forma continua mientras el ratón queda quieto
  en el borde, sin romper la selección por arrastre.
- **Qué haría falta:** un timer que desplace el scroll **sin** forzar un re-render completo
  de las filas (p. ej. mover solo el offset del scroll y notificar sin reconstruir el
  árbol), o extender la selección a la fila bajo el cursor tras cada paso. Ojo: los
  `bounds` del scroll (`bounds_for_item`) se actualizan en el siguiente prepaint, así que
  inmediatamente después de `set_offset` están desfasados un paso.
- **Archivos:** `crates/app/src/metadata_ui.rs` (`metadata_autoscroll_from_cursor`).

## 2. Extensión de selección durante el auto-scroll (cursor quieto)

- **Objetivo:** cuando la lista se desplaza con el cursor quieto, las filas reveladas se
  seleccionan automáticamente, igual que un explorador de archivos.
- Ligado al punto 1.

## 3. Prefetch secuencial en segundo plano (Metadatos + Letras antes de avanzar)

- **Objetivo:**
  - En segundo plano, el worker procesa las canciones de forma **estrictamente secuencial**
    para evitar *rate limits*: resuelve primero los **metadatos**; si el mejor candidato
    supera el **80 %**, verifica/consulta las **letras** (si las tiene las incluye, si no
    continúa igual) y deja la canción lista/auto-escrita.
  - Apenas termina con una canción, avanza de inmediato con la siguiente en el fondo
    mientras el usuario revisa o edita una canción pendiente.
  - Resultado: cuando el usuario termina con la canción actual, la siguiente ya tiene sus
    metadatos, carátula y letras precargadas para respuesta instantánea, manteniendo el
    flujo controlado con concurrencia 1 (y *backoff* si alguna API devuelve `429`/timeout)
    para no chocar con límites de peticiones.
- **Notas de diseño:**
  - El prefetch actual lanza **todos** los análisis pendientes en hilos a la vez
    (`metadata_run_prefetch` con `usize::MAX`); el objetivo pide concurrencia **1**
    estricta: un worker que termine una canción y arranque la siguiente.
  - El *backoff* por `429`/timeout ya existe a nivel de proveedor
    (`RateLimiter` en `soniq-providers`: Apple 3 s, Deezer 500 ms, BetterLyrics 1 s).
    Spotify **no** lleva limiter: SpotiPyScraper no tiene cuota ni billing (scraping
    read-only), así que el rate limit artificial solo frenaría el prefetch sin proteger
    de nada. El limiter de Spotify se añadió y se revirtió a propósito.
  - El umbral de letras (mejor candidato > 80 %) ya existe en `spawn_metadata_analyze`
    (`crates/app/src/state.rs`); reutilizarlo, no duplicar la lógica.
- **Archivos:** `crates/app/src/metadata_ui.rs` (`metadata_schedule_prefetch`,
  `metadata_run_prefetch`), `crates/app/src/state.rs` (`spawn_metadata_analyze`),
  `crates/providers/src/rate_limiter.rs`.

## 4. Verificación sintética de ajustes

- **Objetivo:** comprobar de forma automática que los ajustes se guardan y recargan
  correctamente (round-trip DB), sin depender de la UI.
- **Qué falta:** tests de round-trip para calidad/formato (normalize), retries,
  tracks_per_page, files_per_page, umbral de coincidencia, y los setters de la app
  (`set_*_option` → struct → `save_settings` → recargar).
- **Archivos:** `crates/storage/src/settings.rs`, `crates/app/src/lib.rs`
  (`save_settings`, `start_reset_settings`).