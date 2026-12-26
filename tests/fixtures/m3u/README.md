# Fixtures M3U / M3U8

Contrato heredado de `playlist-manager/m3u.py` (solo lectura) congelado para la paridad en Rust.

## Formato extendido

```text
#EXTM3U
#EXTINF:<duracion_ms>,<titulo>
<ruta_relativa_con_barras_o_absoluta>
```

### Lectura (referencia Python)

1. Abre el archivo con `encoding="utf-8"` (no `utf-8-sig`).
2. Aplica `strip()` a cada línea e ignora líneas vacías.
3. `#EXTINF:` deja un `#EXTINF` pendiente:
   - Cuerpo = todo lo que sigue a `#EXTINF:`.
   - Si contiene coma: se parte en la **primera** coma; `duracion_ms = float(parte_izquierda)` y se convierte a segundos (`/ 1000`). `ValueError` o duración vacía → `None`. El título es todo lo que sigue a la primera coma (puede contener más comas).
   - Si no contiene coma: duración `None` y título = cuerpo completo.
4. Cualquier otra línea que empiece por `#` se ignora (`#EXTM3U`, comentarios, directivas). **No** consume el `#EXTINF` pendiente.
5. Una línea de ruta consume el `#EXTINF` pendiente y lo reinicia:
   - Ruta absoluta: se conserva.
   - Ruta relativa: `normpath(join(dirname(m3u_absoluto), linea))`.
6. No hay deduplicación, validación de sintaxis, escape de comas/saltos de línea ni tratamiento especial de BOM.

### Escritura (referencia Python)

1. Escribe `#EXTM3U\n`.
2. Por canción:
   - `duracion_ms = int(duracion_seg * 1000)` (trunca hacia cero).
   - `titulo = cancion["titulo"]` (solo título, sin `Artista - `).
   - Ruta relativa al directorio del `.m3u` con `os.path.relpath` y reemplazo de `os.sep` por `/`.
   - Escribe `#EXTINF:{duracion_ms},{titulo}\n` y `{ruta_rel}\n`.
3. No escapa comas ni saltos de línea. Si la ruta está en otra unidad de Windows, `os.path.relpath` lanza `ValueError` (sin manejo visible).

> En Rust la escritura debe ser **atómica** (temporal + rename), UTF-8 y con `preserve_mtime` cuando aplique, según `REQUIREMENTS_RUST.md`.

### Roundtrip y metadatos

- El `.m3u` es la fuente del orden; el parser no reordena.
- Al leer con audio legible, los tags de `mutagen` suelen sobrescribir título/artista/álbum/duración por encima del fallback `#EXTINF`.
- Un hit de `metadata_cache.json` también puede sobrescribir título/duración del `#EXTINF`.
- Si el audio no existe o no se puede leer, se conservan los datos base y el `#EXTINF` como fallback (`existe=false`).
- Duplicados: el parser no deduplica; las operaciones de alto nivel deduplican por ruta normalizada absoluta y `detectar_repetidas` compara por nombre base.

## Fixtures

| Archivo | Propósito |
|---|---|
| `basic.m3u` | 4 pistas, `#EXTM3U`, `#EXTINF` en ms, rutas relativas con `/`, coma dentro de un directorio. |
| `basic.m3u8` | UTF-8 con acentos, CJK y emoji. |
| `no_header.m3u` | Sin `#EXTM3U`; el parser debe seguir leyendo. |
| `no_extinf.m3u8` | Solo rutas; título y duración `None`. |
| `extinf_variants.m3u` | Duración 0, vacía y no numérica; título con comas; `#EXTINF` sin coma; título vacío; comentario ignorado; línea en blanco; espacios finales. |
| `relative_paths.m3u` | `./`, `../`, anidamiento, espacios y Unicode. |
| `duplicate_basenames.m3u` | Mismo nombre base en carpetas distintas y ruta exacta repetida. |
| `broken_paths.m3u` | Rutas inexistentes relativas, absolutas (anonimizadas) y Unicode. |
| `unicode_titles.m3u8` | Acentos, CJK, emoji, apóstrofo, comillas/ampersand y RTL. |
| `comma_titles.m3u` | El título se parte en la primera coma. |
| `empty.m3u` | Solo `#EXTM3U`. |
| `bom.m3u8` | BOM UTF-8 al inicio: Python lo **no** elimina; la primera línea se interpreta como ruta. |
| `crlf.m3u` | Fin de línea CRLF; `strip()` elimina `\r`. |
| `mixed_absolute_relative.m3u` | Mezcla de rutas absolutas y relativas; la clasificación depende del SO. |

## `expected_parse.json`

Oráculo generado desde `entradas_m3u` en Windows 11 / Python 3.12. Para cada archivo contiene:

- `path_line`: línea literal de ruta tal como aparece en el fixture.
- `is_absolute`: resultado de `os.path.isabs(path_line)` **en Windows**.
- `resolved_relative`: ruta resuelta relativa al directorio del fixture, con `/`.
- `title`: título `#EXTINF` (puede ser `null` o `""`).
- `duration_seconds`: duración convertida a segundos (`null` si no aplica).

> `is_absolute` y la resolución pueden diferir en POSIX para `C:/...` y `/home/...`. Los tests Rust deben validar la clasificación esperada por plataforma o normalizar antes de comparar.
