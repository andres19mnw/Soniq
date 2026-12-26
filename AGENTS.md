# AGENTS.md — Soniq

Aplicación nativa en Rust (CLI + GUI de escritorio, referencia Sonora/GPUI) ubicada en `utilsmusic/Soniq/`, para gestión de playlists `.m3u`/`.m3u8`, descarga incremental desde YouTube, metadatos y caché local en SQLite.

## Reglas críticas (no violar)
- **Ubicación:** todo el código, migraciones, documentación y pruebas viven exclusivamente dentro de `utilsmusic/Soniq/`. No modificar los repositorios Python existentes (`ytm-downloader/`, `playlist-manager/`, `m4a-mp3/`, `bats/`).
- **Lógica 100 % nativa en Rust:** no reutilizar ni ejecutar los módulos Python viejos para lógica de negocio. Portar a Rust nativo el matcher, parser/escritor M3U, caché, tags, `mtime`, snapshots, concurrencia y clientes HTTP (Apple iTunes, Deezer, BetterLyrics). Solo se invocan como procesos externos silenciosos (`CREATE_NO_WINDOW` en Windows): `yt-dlp`, `ffmpeg` y el puente aislado `uv`/`venv` de `spotifyscraper`.
- **Cierre de etapa y commits:** al terminar cada etapa definida en `STAGES_RUST.md`, detente, **sugiere un nombre de commit de una línea** (`tipo: descripción`) y **espera mi aprobación** antes de ejecutar el commit o avanzar a la siguiente etapa.
  - Usa Commits Convencionales sin scope:
    - `feat:` para funcionalidad nueva.
    - `fix:` para corrección de errores.
    - `docs:` para cambios de documentación.
    - `refactor:` para cambios drásticos de funcionamiento sin alterar el comportamiento externo.
- **Nunca borrar por desaparición en YouTube:** archivos locales y entradas ya aprobadas en `.m3u` se conservan; solo se reportan como `missing`/`failed`.
- **Respetar snapshots aprobados:** tras aprobar una corrida, no reordenar entradas bloqueadas; aplicar orden o `mtime` secuencial (`interval_ms`, default 2000 ms) solo al delta nuevo pendiente de aprobación.
- **Sin servidores ni ventanas negras:** sin backend HTTP local ni terminales visibles. Todo proceso externo usa `CREATE_NO_WINDOW` en Windows.
- **Spotify desacoplado:** usar el puente aislado en `uv`/`venv` bajo el contrato común `MatchCandidate`; un fallo de proveedor nunca tumba el pipeline (log + `[]`).
- **Escritura atómica y UTF-8:** `.m3u`/`.m3u8` con `#EXTM3U`, `#EXTINF:<ms>,<titulo>`, rutas relativas con `/` y `preserve_mtime` por defecto en escrituras.
- **Fuera de alcance en v1:** `m4a-mp3` y `bats/` no forman parte del núcleo inicial.

## Estructura del workspace
- `crates/core`: modelos (`MatchCandidate`, `FileInfo`), matcher nativo, normalización de artistas, errores.
- `crates/storage`: SQLite (WAL), migraciones (`migrations/001_init.sql`), manifiesto `videoId`, snapshots, caché.
- `crates/m3u`: lectura/escritura atómica de `.m3u`/`.m3u8`, duplicados y rutas rotas.
- `crates/tags`: lectura/escritura nativa de tags (`lofty`), portadas (`image`) y `preserve_mtime`.
- `crates/providers`: clientes HTTP nativos (Apple iTunes, Deezer, BetterLyrics) y runner `uv`/`venv` para Spotify.
- `crates/downloader`: runners silenciosos (`CREATE_NO_WINDOW`) de `yt-dlp` y `ffmpeg`.
- `crates/sync`: diff incremental, `--dry-run`, lock de orden, estampado `mtime` del delta y reporte de caídas.
- `crates/cli`: comandos `sync`, `dry-run`, `approve`, `import`, `update-deps`.
- `crates/app`: interfaz nativa de escritorio (modo oscuro minimalista, referencia Sonora/GPUI).

## Comandos base
```bash
cargo check --workspace
cargo test --workspace
```