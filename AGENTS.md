# AGENTS.md — Soniq

Aplicación nativa en Rust (`soniq-cli` + `soniq-app` en GPUI) ubicada en `utilsmusic/Soniq/`, para gestión de playlists `.m3u`/`.m3u8`, descarga incremental desde YouTube, metadatos y caché SQLite.

## Skill de Buenas Prácticas (Obligatorio)
- **Uso estricto:** Este agente debe operar bajo las directrices de la skill `.opencode/skills/rust-best-practices/SKILL.md` en cada refactor, creación de módulo y corrección.
- **Fronteras claras:** Separar estrictamente lógica de dominio, persistencia e I/O pesado de las interfaces (`soniq-cli` y `soniq-app` en GPUI).
- **Asincronía en UI:** Nunca bloquear el hilo de render de GPUI con procesos externos (`yt-dlp`, python) o consultas SQLite; delegar a workers asíncronos y comunicarse mediante canales.
- **Seguridad de tipos y errores:** Prohibido `.unwrap()`, `.expect()` y `panic!()` en producción. Uso de `thiserror` en crates internos y `anyhow` en binarios/fronteras.
- **Persistencia atómica:** Escrituras y actualizaciones masivas agrupadas en transacciones SQLite, migraciones idempotentes y reescritura atómica de `.m3u` (archivo temporal + rename).

## Reglas críticas (no violar)
- **Ubicación:** todo el código, migraciones, docs y pruebas viven únicamente dentro de `utilsmusic/Soniq/`. No modificar los repos Python existentes (`ytm-downloader/`, `playlist-manager/`, `m4a-mp3/`, `bats/`).
- **Lógica 100 % nativa en Rust:** no reutilizar ni ejecutar módulos Python viejos para lógica de negocio. Portar a Rust matcher, parser/escritor M3U, caché, tags, `mtime`, snapshots, concurrencia y clientes HTTP (Apple iTunes, Deezer, BetterLyrics). Solo se invocan como procesos externos silenciosos (`CREATE_NO_WINDOW` en Windows): `yt-dlp`, `ffmpeg` y el puente aislado `uv`/`venv` de `spotifyscraper`.
- **Cierre de etapa y commits:** al terminar cada etapa definida en `STAGES_RUST.md`, detente, **sugiere un nombre de commit de una línea** (`tipo: descripción`) y **espera aprobación** antes de hacer commit o avanzar.
  - Commits Convencionales sin scope: `feat:`, `fix:`, `docs:`, `refactor:`.
- **Nunca borrar por desaparición en YouTube:** archivos locales y entradas ya aprobadas en `.m3u` se conservan; solo se reportan como `missing`/`failed`.
- **Respetar snapshots aprobados:** tras aprobar una corrida, no reordenar entradas bloqueadas; aplicar orden o `mtime` secuencial (`interval_ms`, default 2000 ms) solo al delta nuevo pendiente.
- **Sin servidores ni ventanas negras:** sin backend HTTP local ni terminales visibles. Todo proceso externo usa `CREATE_NO_WINDOW` en Windows.
- **Spotify desacoplado:** usar puente aislado en `uv`/`venv` bajo el contrato `MatchCandidate`; un fallo de proveedor nunca tumba el pipeline (log + `[]`).
- **Escritura atómica y UTF-8:** `.m3u`/`.m3u8` con `#EXTM3U`, `#EXTINF:<ms>,<titulo>`, rutas relativas con `/` y `preserve_mtime` por defecto.
- **Fuera de alcance en v1:** `m4a-mp3` y `bats/`.

## Eficiencia y control de contexto (Obligatorio)
- **Nunca leer:** `target/`, `Cargo.lock`, `.sqlite`, `.db`, archivos de caché ni logs grandes.
- **Verificación por crate (no `--workspace` salvo cierre de etapa):** los errores de Rust/GPUI inflan el contexto. Usa siempre `-q`, `--message-format=short` y limita la salida:
  - `cargo check -p <crate> -q --message-format=short 2>&1 | head -n 40`
  - `cargo test -p <crate> -q -- --nocapture 2>&1 | head -n 50`
- **Lectura quirúrgica:** no leas archivos de más de 250 líneas completos. Usa búsqueda (`grep`/`rg`) y lee solo el rango de líneas necesario.
- **No repetir lecturas:** si ya inspeccionaste un archivo en la sesión, no vuelvas a leerlo entero para cambios menores.

## Política de pruebas (tests)
- **Solo tests de riesgo real**, no un test por cada helper o cambio. Priorizar lógica pura con riesgo de pérdida/corrupción de datos o regresiones: parser/escritor `.m3u`, matcher, SQLite/migraciones, snapshots/orden/`mtime`, ajustes (round-trip/sanitización), prefetch secuencial y lógica pura con muchos bordes.
- **No añadir** tests que solo verifican constants, getters, constructores, setters triviales, valores `Default`, variantes de enum o que dupliquen la implementación sin aportar una regresión concreta.
- **UI/GPUI:** no unit-testear el pegamento de la UI; usar prueba manual con checklist. Solo extraer y testear lógica pura si es reutilizable o tiene bordes claros.
- **Ejecución económica:** durante el trabajo correr `cargo test -p <crate> -q <filtro>`; la suite completa `cargo test --workspace -q` solo al cerrar etapa o cuando el cambio toque varios crates.
- **Mantener la suite limpia:** si un test deja de aportar (duplica otro, prueba algo trivial o es frágil), eliminarlo en vez de acumular deuda.

## Estructura del workspace
- `crates/core`: modelos (`MatchCandidate`, `FileInfo`), matcher nativo, normalización, errores.
- `crates/storage`: SQLite (WAL), migraciones (`migrations/001_init.sql`), manifiesto `videoId`, snapshots, caché.
- `crates/m3u`: lectura/escritura atómica `.m3u`/`.m3u8`, duplicados y rutas rotas.
- `crates/tags`: lectura/escritura nativa (`lofty`), portadas (`image`) y `preserve_mtime`.
- `crates/providers`: clientes HTTP nativos (Apple iTunes, Deezer, BetterLyrics) y runner `uv`/`venv` para Spotify.
- `crates/downloader`: runners silenciosos (`CREATE_NO_WINDOW`) de `yt-dlp` y `ffmpeg`.
- `crates/sync`: diff incremental, `--dry-run`, lock de orden, estampado `mtime` del delta y reporte de caídas.
- `crates/cli`: comandos `sync`, `dry-run`, `approve`, `import`, `update-deps`.
- `crates/app`: interfaz nativa de escritorio (GPUI, modo oscuro minimalista).

## Comandos base (cierre de etapa)
```bash
cargo check --workspace -q --message-format=short 2>&1 | head -n 60
cargo test --workspace -q 2>&1 | head -n 60