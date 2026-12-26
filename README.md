# Soniq (`utilsmusic/Soniq`)

Aplicación nativa en **Rust** (CLI + GUI de escritorio, referencia Sonora/GPUI) para gestión de playlists `.m3u`/`.m3u8`, descarga incremental desde YouTube, metadatos y caché local en SQLite.

Estado actual: **Etapa 0 — congelación y corpus de paridad** (documentación base + fixtures, pendiente de aprobación de commit).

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
