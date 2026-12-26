# Casos dorados del matcher

`golden_cases.json` congela el comportamiento de `ytm-downloader/backend/matcher.py` (solo lectura) ejecutado con Python 3.12 y RapidFuzz 3.14.5.

## Reglas exactas

- **Fórmula:** `0.4*sim(title) + 0.3*sim(artist) + 0.2*sim(duration) + 0.1*sim(album)`.
- **Similitud de texto:** `fuzz.token_sort_ratio(a.lower(), b.lower()) / 100`. Si alguno está vacío → `0.0`.
- **Similitud de duración:** si falta alguna duración o es `0` → `0.0`; si no, `max(0.0, 1.0 - abs(diff_ms) / 10_000)`.
- **Redondeo:** `round(score, 4)` antes de ordenar y decidir.
- **Orden:** `(-confidence, provider_rank)`, con `apple=0`, `spotify=1`, `deezer=2`, otros `=99`.
- **Recomendado:** el primer candidato tiene `confidence >= 0.9`.
- **Auto-write:** `confidence * 100 > 80` (**estrictamente mayor**) y `title`, `artist`, `album` y `cover_url` no vacíos. Ante empate gana el primero del orden anterior (Apple > Spotify > Deezer).
- **Fusión (`merge_missing_fields`):**
  - Copia el candidato elegido.
  - Ordena los demás por `(provider_rank, -confidence)`.
  - Solo rellena campos vacíos/`None` desde candidatos con `confidence >= 0.550`.
  - Campos rellenables: `album`, `album_artist`, `year`, `genre`, `track_number`, `disc_number`, `isrc`, `composer`, `duration_ms`, `cover_url`.
  - Mejora el artista si otro candidato (con confianza `>= 0.550`) tiene un superconjunto estricto de tokens separados por coma. No hace llamadas de red.
- **Normalización de artista:** se aplica **solo** para consultar proveedores y decidir el fallback. El scoring usa el `FileInfo.artist` original, sin normalizar.

## Estructura de `golden_cases.json`

- `meta`: pesos, tolerancia, umbrales, prioridad de proveedores y fórmula.
- `provider_policy`: límites de consulta y fallback por proveedor.
- `cases[]`: cada caso incluye `file`, `candidates` y `expected`:
  - `components`: similitudes individuales (`title`, `artist`, `duration`, `album`).
  - `confidences`: confianza calculada por candidato, en el orden de entrada.
  - `order`: orden final por `(-confidence, provider_rank)`.
  - `recommended`: resultado de `best_match_is_recommended`.
  - `auto_write_eligible`: si hay al menos un candidato que cumple la regla de auto-write.
  - `auto_write_pick`: candidato elegido o `null`.
- `artist_normalization_cases[]`: entrada y salida esperada de `_normalize_artist`.
- `merge_cases[]`: candidato elegido, otros candidatos y campos esperados tras la fusión.

## Casos incluidos

| Caso | Confianza | Recomendado | Auto-write |
|---|---:|---|---|
| `exact_match` | 1.0 | sí | sí |
| `case_and_token_order` | 0.98 | sí | sí |
| `duration_boundary_10000` | 0.8 | no | no |
| `duration_above_boundary_10001` | 0.8 | no | no |
| `duration_half_tolerance_5000` | 0.9 | sí | sí |
| `auto_write_above_80_not_recommended` | 0.85 | no | sí |
| `missing_candidate_duration` | 0.8 | no | no |
| `missing_album_both` | 0.8 | no | no |
| `tie_break_provider_priority` | 1.0 / 1.0 / 1.0 | sí | sí (Apple) |
| `partial_album_match` | 0.951 | sí | sí |
| `unicode_accents` | 0.94 | sí | sí |
| `unrelated_low_confidence` | 0.2597 | no | no |
| `just_below_recommended` | 0.88 | no | sí |
| `auto_write_requires_cover` | 1.0 | sí | no (sin portada) |
| `auto_write_requires_album` | 0.9 | sí | no (álbum vacío) |

## Paridad de texto en Rust

`token_sort_ratio` de RapidFuzz no tiene un equivalente exacto garantizado en crates Rust. Opciones:

1. Implementar una versión compatible (minúsculas, tokenizar por no alfanuméricos, ordenar tokens y calcular distancia normalizada) y calibrarla contra estos casos.
2. Usar un crate de similitud y documentar la divergencia esperada.

Los tests deben comparar con tolerancia (`±0.0001`) y, si el algoritmo difiere, marcar explícitamente los casos afectados en lugar de relajar el corpus.
