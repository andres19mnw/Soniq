# Pendientes — Etapa Y8 (Ajustes, cookies y versiones de yt-dlp)

> Estado al 2026-12-29: **correcciones aplicadas** (compila, `cargo test --workspace` en verde). Queda la prueba manual y el cierre de etapa.
> **No commitear `soniq.db`.**

## Correcciones aplicadas (esta sesión)

- [x] **1. "Restablecer valores por defecto" persiste** — `start_reset_settings` ahora rellena inputs, structs, rutas (`yt_dlp`, `ffmpeg`, `cookies_txt`, `spotify_venv`) y umbral heredado, y **persiste** todo en SQLite (`save_app_settings`, `save_match_threshold`, `save_*_settings`, limpia `KEY_COOKIES_CONFIGURED_AT`) con feedback "guardado/error" visible.
- [x] **2. `cookies_configured_at` persiste** — nueva clave `KEY_COOKIES_CONFIGURED_AT` en `soniq-storage`; se persiste al importar, se limpia al eliminar y se carga al iniciar (la fecha ya no desaparece al reiniciar).
- [x] **3. Feedback "guardado/error" visible** — `feedback_element` ya se mostraba dinámicamente junto a Guardar/Restablecer y se poda a los 3 s; ahora también lo usan `start_reset_settings`, importar y eliminar cookies.

## Aceptado como está (decisión)

- [x] **4. Selector nativo de archivo para cookies** — no hay crate de diálogo nativo disponible en el workspace (mismo caso que los modales de carpetas de Descargas/Metadata/Inspect). El plan permite "selector nativo **o ruta**" y el campo de ruta ya funciona. Se deja así para no añadir dependencias; si en el futuro se añade un diálogo nativo, se puede cables aquí.

## Pruebas manuales (a cargo del usuario)

- [ ] **5. Prueba manual de Ajustes**: cambiar calidad/formato/embed, guardar → reiniciar la app → confirmar que persiste; restablecer valores por defecto → reiniciar → confirmar que vuelven los defaults y se persisten; importar cookies → reiniciar → confirmar que la fecha "configurado (fecha)" sigue visible; eliminar cookies → confirmar que se borra archivo + SQLite.

## Cierre de etapa

- [ ] Sugerir commit de una línea (p. ej. `fix: persiste restablecer ajustes y fecha de cookies en Y8`) y esperar aprobación antes de commitear o avanzar a Y9.
