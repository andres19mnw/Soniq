# Soniq (`utilsmusic/Soniq`)

Aplicación nativa en **Rust** (CLI + GUI de escritorio, referencia Sonora/GPUI) para gestión de playlists `.m3u`/`.m3u8`, descarga incremental desde YouTube, metadatos y caché local en SQLite.

Estado actual: **Etapa Y9 — Integración Soniq: canciones nuevas automáticas, modal completo y pulido** (paridad completa con YouTube Downloader y función extra de detección automática de canciones nuevas).

## Aplicación de escritorio

`crates/app` es la interfaz oficial de Soniq: app nativa con **GPUI** (DirectX 11 en Windows, sin WebView, Chromium ni servidor HTTP local). Modo oscuro minimalista con paleta tipo Zed y nueve vistas: `Buscar`, `Descargas`, `Playlist`, `Playlists`, `Metadata`, `Inspect`, `Importar`, `Logs` y `Ajustes`, además de un `Inspector` colapsable y una barra de estado inferior con la ruta de `soniq.db`.

Las canciones nuevas de una playlist con URL de YouTube se activan manualmente con el botón **“Actualizar ahora”** (fila de playlist o cabecera del detalle); no se ejecutan por intervalo ni al abrir la app.

```powershell
# Desarrollo
cargo run -p soniq-app

# Release (sin consola en Windows)
cargo build --release -p soniq-app
.\target\release\soniq-app.exe
```

Por defecto usa `soniq.db` en el directorio de ejecución; la variable `SONIQ_DB` permite apuntar a otra base. Las rutas de `yt-dlp`, `ffmpeg`, `cookies.txt` y el entorno Spotify se guardan desde `Ajustes`.

## Documentación base

| Archivo | Rol |
|---|---|
| [`AGENTS.md`](AGENTS.md) | Reglas críticas, límites del workspace y estructura de crates. |
| [`REQUIREMENTS_RUST.md`](REQUIREMENTS_RUST.md) | Visión, arquitectura, parámetros exactos heredados y esquema SQLite. |
| [`STAGES_RUST.md`](STAGES_RUST.md) | Plan por etapas y criterios de aceptación (etapas 0–8). |
| [`STAGES_YTDL_PARITY_RUST.md`](STAGES_YTDL_PARITY_RUST.md) | Plan por etapas de paridad con YouTube Downloader (Y1–Y9). |
| [`STAGE9_REDESIGN.md`](STAGE9_REDESIGN.md) | Plan rediseñado de la Etapa 9: UI de playlists + automatización completa (sync, descarga, metadatos, `.m3u`). |
| [`RUST_MIGRATION_CONTEXT.md`](RUST_MIGRATION_CONTEXT.md) | Contexto de paridad heredado (solo consulta). |

## Corpus de paridad (Etapa 0)

Todo vive en [`tests/fixtures/`](tests/fixtures/):

- [`m3u/`](tests/fixtures/m3u/) — muestras `.m3u`/`.m3u8` con `#EXTM3U`, `#EXTINF` en ms, rutas relativas con `/`, casos límite y `expected_parse.json`.
- [`matcher/`](tests/fixtures/matcher/) — `golden_cases.json` con pesos, tolerancia, desempate y umbrales exactos.
- [`json/`](tests/fixtures/json/) — snapshots anonimizados de `config.json`, `recientes.json` y `metadata_cache.json`.
- [`audio/`](tests/fixtures/audio/) — guía de verificación y manifiesto para muestras de audio reales (no se commitean).

## Comandos previstos

```bash
cargo check --workspace
cargo test --workspace
```

> Regla de cierre: al terminar cada etapa se sugiere un commit de una línea y se espera aprobación antes de commitear o avanzar.
