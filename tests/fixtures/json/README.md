# Snapshots JSON de estado local

Referencias **anonimizadas** de los archivos que hoy escribe `playlist-manager` (solo lectura). No son configuración real: sirven para validar el importador y la escritura compatible.

## `config.reference.json`

```json
{
  "carpetas_vinculadas": { "<playlist_abs>": "<carpeta>" },
  "playlists_registradas": ["<playlist_abs>", "..."],
  "seleccionadas": ["<playlist_abs>", "..."]
}
```

- `carpetas_vinculadas`: mapa ruta absoluta de playlist → carpeta vinculada. El valor puede ser `""`.
- `playlists_registradas`: rutas absolutas; al cargar, Python solo conserva las que existen (`os.path.isfile`).
- `seleccionadas`: subconjunto de rutas; si está vacío y hay playlists, la UI selecciona todas.
- Escritura Python: relee el JSON, reemplaza solo la clave modificada y escribe UTF-8 `indent=2` con `ensure_ascii=False`. No es atómica; en Rust debe ser atómica.

## `recientes.reference.json`

- Lista JSON de rutas absolutas, **máximo 10**, la más reciente primero.
- Al cargar, se descartan las rutas que no existen; archivo ausente o JSON inválido → `[]`.
- Al registrar: `abspath`, eliminar duplicado previo, insertar al inicio, recortar a 10 y escribir UTF-8 `indent=2`.

## `metadata_cache.reference.json`

```json
{
  "<ruta_abs>": {
    "mtime": 1735689600.123456,
    "size": 9876543,
    "datos": {
      "titulo": "Midnight City",
      "artista": "M83",
      "album": "Hurry Up, We're Dreaming",
      "duracion_seg": 244.0,
      "duracion": "04:04"
    }
  }
}
```

- `mtime`: segundos Unix como `float` (con fracción). Para SQLite se convierte a `mtime_ns`.
- `size`: bytes.
- `datos.duracion_seg`: segundos como `float`; se convierte a `duration_ms` para SQLite.
- `datos.duracion`: `MM:SS` truncando a entero; `0`/ausente → `"00:00"`; los minutos pueden superar 59 (ver `61:01`).
- Una entrada solo es válida si `mtime` y `size` coinciden con el archivo actual.
- La caché se carga una vez por sesión, se vuelca como máximo cada 2 s y en `atexit`; errores de E/S se ignoran.
- **Caveat de paridad:** en un hit de caché, `info.update(datos_cache)` puede sobrescribir `titulo`/`duracion` provenientes del `#EXTINF`. La implementación Rust debe reproducir o documentar este comportamiento.

## Anonimización y normalización

- Rutas de ejemplo: `C:\Users\Example\...`. Nunca se usan rutas reales de la máquina.
- Los JSON usan separadores nativos de Windows (`\`), tal como los escribe Python. El importador Rust debe aceptar también `/` y normalizar antes de comparar.
- Codificación: UTF-8 sin BOM, `ensure_ascii=False`.
- Los snapshots no implican que la configuración Rust deba vivir junto a la app; la ruta de datos se decide en la Etapa 1.

## Mapeo sugerido a SQLite (Etapa 1)

| Origen | Destino |
|---|---|
| `config.playlists_registradas` | `playlists` (`m3u_path`, `source_key` estable) |
| `config.carpetas_vinculadas` | `playlists.linked_folder` |
| `recientes` (orden) | `recent_playlists` (`m3u_path`, `last_opened_at` sintético/descendente) |
| `metadata_cache.*.mtime` | `metadata_cache.mtime_ns` (segundos → nanosegundos) |
| `metadata_cache.*.size` | `metadata_cache.size_bytes` |
| `metadata_cache.*.datos.duracion_seg` | `metadata_cache.duration_ms` (segundos → ms) |
| `metadata_cache.*.datos.titulo/artista/album` | `metadata_cache.title/artist/album` |

`updated_at` no existe en el snapshot; puede usar el instante de importación.
