# AGENTS.md — Soniq
Rust nativo: `soniq-cli` + `soniq-app` (GPUI). Playlists `.m3u`/`.m3u8`, descarga incremental YouTube, metadatos, caché SQLite.

## Delegación de exploración (ahorro de contexto)
- Antes de usar `glob`, `grep` o leer más de 1 archivo para explorar el repositorio, delega la investigación al subagente `explore`.
- En cada llamada a `explore`, indica la pregunta o cambio exacto a localizar (nunca pidas "explora todo el proyecto").
- En `Build`, usa `read` únicamente sobre las rutas y rangos de líneas exactos que devuelva `explore`, o cuando el usuario ya te haya dado la ruta.
- Recorta las salidas verbosas de compilación/tests (por ejemplo, últimos 60 renglones) para no llenar la ventana de contexto.

## Reglas
- Skill obligatoria en todo refactor, módulo nuevo y corrección: `.opencode/skills/rust-best-practices/SKILL.md` (cargar una vez por sesión).
- `NO_TRACK_STAGES_RUST.md`: leer solo la tabla de estado y la etapa activa.
- Documentación de trackeo local (planes, pendientes, bitácora): crear siempre con prefijo `NO_TRACK_` (ej. `NO_TRACK_PENDIENTES.md`); el patrón `NO_TRACK_*.md` está en `.gitignore` y git no la rastrea.
- Código, migraciones, docs y tests SOLO en `utilsmusic/Soniq/`. No modificar `ytm-downloader/`, `playlist-manager/`, `m4a-mp3/`, `bats/`. Fuera de v1: `m4a-mp3`, `bats/`.
- Lógica 100% Rust (matcher, M3U, caché, tags, `mtime`, snapshots, concurrencia, HTTP: iTunes/Deezer/BetterLyrics); no reutilizar ni ejecutar Python viejo. Únicos procesos externos: `yt-dlp`, `ffmpeg`, puente `uv`/`venv` de `spotifyscraper`.
- Sin backend HTTP local ni terminales visibles; todo proceso externo con `CREATE_NO_WINDOW` (Windows).
- Dominio, persistencia e I/O pesado separados de las UI (CLI/GPUI).
- Nunca bloquear el render GPUI (procesos, SQLite): workers async + canales.
- Prohibido `.unwrap()`, `.expect()`, `panic!()` en producción. `thiserror` en crates internos; `anyhow` en binarios/fronteras.
- SQLite: escrituras masivas en transacciones; migraciones idempotentes.
- `.m3u`: UTF-8, escritura atómica (tmp + rename), `#EXTM3U`, `#EXTINF:<segundos>,<titulo>`, rutas relativas con `/`, `preserve_mtime` por defecto.
- Desaparición en YouTube: nunca borrar archivos locales ni entradas aprobadas; solo reportar `missing`/`failed`.
- Snapshot aprobado: no reordenar entradas bloqueadas; orden/`mtime` secuencial (`interval_ms`=2000) solo al delta pendiente.
- Umbral de matching: la única fuente de verdad es el valor de Ajustes (comparación estricta `score > umbral`); nunca fijarlo en código. 80 es solo el valor inicial.
- Spotify: puente aislado, contrato `MatchCandidate`; fallo de proveedor → log + `[]`, nunca tumba el pipeline.

## Etapas y commits
Al terminar cada etapa de `NO_TRACK_STAGES_RUST.md`: detenerse, sugerir commit de una línea (`feat|fix|docs|refactor: descripción`, sin scope) y esperar aprobación antes de commit o avanzar.

## Contexto
- Nunca leer: `target/`, `Cargo.lock`, `.sqlite`, `.db`, caché, logs grandes.
- Archivos >250 líneas: `rg` y leer solo el rango. No releer enteros para cambios menores.

## Verificación
| Cuándo | Comando |
|---|---|
| Trabajo: check | `cargo check -p <crate> -q --message-format=short 2>&1 \| head -n 40` |
| Trabajo: test | `cargo test -p <crate> -q <filtro> -- --nocapture 2>&1 \| head -n 50` |
| Cierre de etapa: check | `cargo check --workspace -q --message-format=short 2>&1 \| head -n 60` |
| Cierre de etapa o cambio multi-crate: test | `cargo test --workspace -q 2>&1 \| head -n 60` |

**Obligatorio:** tras cada cambio de código (no solo docs), antes de reportarlo como terminado:
`cargo build --release -p soniq-app -q --message-format=short 2>&1 | tail -n 40`
Si falla, corregir y repetir.

## Tests
- Solo riesgo real (pérdida/corrupción de datos, regresiones): M3U, matcher, SQLite/migraciones, snapshots/orden/`mtime`, ajustes (round-trip/sanitización), prefetch secuencial, lógica pura con muchos bordes.
- No testear constantes, getters, constructores, setters triviales, `Default`, variantes de enum ni duplicados de la implementación.
- UI/GPUI: checklist manual; unit test solo a lógica pura extraíble, reutilizable o con bordes claros.
- Eliminar tests duplicados, triviales o frágiles.

## Crates (`crates/`)
| Crate | Contenido |
|---|---|
| `core` | modelos (`MatchCandidate`, `FileInfo`), matcher, normalización, errores |
| `storage` | SQLite WAL, `migrations/001_init.sql`, manifiesto `videoId`, snapshots, caché |
| `m3u` | lectura/escritura atómica, duplicados, rutas rotas |
| `tags` | `lofty`, portadas (`image`), `preserve_mtime` |
| `providers` | HTTP (iTunes, Deezer, BetterLyrics), runner Spotify |
| `downloader` | runners `yt-dlp`, `ffmpeg` |
| `sync` | diff incremental, `--dry-run`, lock de orden, `mtime` del delta, reporte de caídas |
| `cli` | `sync`, `dry-run`, `approve`, `import`, `update-deps` |
| `app` | UI GPUI, oscura minimalista |