# Soniq (`utilsmusic/Soniq`)

Aplicación nativa en **Rust** (CLI + GUI de escritorio, referencia Sonora/GPUI) para gestión de playlists `.m3u`/`.m3u8`, descarga incremental desde YouTube, metadatos y caché local en SQLite.

Estado actual: **Etapa 4 — CLI integrada y aplicación de escritorio oficial con GPUI** (núcleo, proveedores, descargas, sincronización y UI nativa).

## Aplicación de escritorio

`crates/app` es la interfaz oficial de Soniq: app nativa con **GPUI** (DirectX 11 en Windows, sin WebView, Chromium ni servidor HTTP local). Modo oscuro minimalista con paleta tipo Zed y cuatro vistas: `Playlists`, `Importar`, `Logs` y `Ajustes`, además de un `Inspector` colapsable y una barra de estado inferior con la ruta de `soniq.db`.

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
| [`STAGES_RUST.md`](STAGES_RUST.md) | Plan por etapas y criterios de aceptación. |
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
