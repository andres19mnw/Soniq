# Corpus de paridad — Soniq

Fixtures congelados de la **Etapa 0**. Su objetivo es que la implementación Rust se compare contra el comportamiento heredado sin ejecutar los repositorios Python en runtime.

## Estructura

```text
tests/fixtures/
├── m3u/                 # Parser/escritor .m3u/.m3u8
│   ├── *.m3u, *.m3u8
│   ├── expected_parse.json
│   └── README.md
├── matcher/             # Casos dorados del matcher
│   ├── golden_cases.json
│   └── README.md
├── json/                # Snapshots de estado local
│   ├── config.reference.json
│   ├── recientes.reference.json
│   ├── metadata_cache.reference.json
│   └── README.md
└── audio/               # Guía para muestras reales (no versionadas)
    ├── VERIFICATION.md
    ├── manifest.example.json
    └── .gitignore
```

## Principios

1. **Sin lógica Python en runtime.** Estos archivos son un oráculo congelado. La app Rust no importa ni ejecuta `playlist-manager/` ni `ytm-downloader/`.
2. **Rutas anonimizadas.** Se usa `C:\Users\Example\...`, nunca rutas reales de la máquina.
3. **UTF-8 sin BOM** en los JSON de referencia, salvo el fixture `m3u/bom.m3u8`, que documenta el caso BOM a propósito.
4. **Separadores:** los `.m3u`/`.m3u8` usan `/`; los JSON de estado usan rutas nativas de Windows con `\` (tal como las escribe Python). El importador Rust debe aceptar ambos y normalizar.
5. **No borrar fixtures** para “hacer pasar” tests. Si el comportamiento Rust difiere, se documenta la divergencia y se decide explícitamente.

## Cómo consumirlos en tests Rust

- **M3U:** leer cada archivo de `m3u/` y comparar contra `m3u/expected_parse.json`. Para rutas relativas, resolver contra el directorio del fixture; para absolutas, comparar la clasificación (`is_absolute`) y no la ruta absoluta real.
- **Matcher:** recorrer `matcher/golden_cases.json`; comparar `confidence` con tolerancia de redondeo (`round(score, 4)`) y el orden por `(-confidence, provider_rank)`.
- **JSON:** deserializar los snapshots y verificar que el importador conserva claves, tipos y rutas; comparar tras normalización de separadores.
- **Audio:** seguir `audio/VERIFICATION.md`; los archivos reales se colocan en `audio/real/` (ignorado por Git).

## Congelación

Los valores de `golden_cases.json` y `expected_parse.json` se capturaron una vez desde el oráculo Python heredado (`ytm-downloader/backend/matcher.py` con RapidFuzz 3.14.5 y `playlist-manager/m3u.py`, solo lectura). No se regeneran en CI ni en runtime.
