"""Puente aislado de Spotify para Soniq (contrato `MatchCandidate`).

Se invoca desde Rust (``soniq-providers::SpotifyBridge``) como proceso
externo silencioso con la ruta al ``python.exe`` del entorno ``uv``/``venv``
aislado. Lee argumentos de CLI e imprime JSON por ``stdout``:

    {"candidates": [ {MatchCandidate}, ... ]}

Acciones:
    --action search --query "título artista" --limit N
    --action track  --id ID_O_URL

Solo usa datos públicos de Spotify (sin API key ni credenciales) a través de
``spotify_scraper``. Ningún error se propaga: cualquier fallo se registra en
``stderr`` y el proceso sale con código 1 (Rust lo convierte en warning y
``[]``, sin tumbar el pipeline).

Compatible con ``spotify_scraper`` >= 3.x (paquete ``spotify_scraper``,
clase ``SpotifyClient``).
"""

from __future__ import annotations

import argparse
import sys
from typing import Any


def _import_client():
    """Importa el cliente síncrono de ``spotify_scraper`` (>= 3.x)."""
    try:
        from spotify_scraper import SpotifyClient
    except Exception as exc:  # noqa: BLE001 - el puente nunca debe lanzar
        print(f"spotifyscraper no disponible: {exc}", file=sys.stderr)
        raise SystemExit(1)
    return SpotifyClient


def _extract_year(value: Any) -> int | None:
    """Año desde ``release_date`` (``datetime`` o cadena ISO 8601)."""
    if value is None:
        return None
    if hasattr(value, "year"):
        try:
            return int(value.year)
        except (TypeError, ValueError, AttributeError):
            return None
    if isinstance(value, str):
        try:
            return int(value.split("-")[0])
        except (ValueError, IndexError):
            return None
    return None


def _best_image(track: Any) -> str | None:
    """Mejor imagen de la pista por área (``width`` * ``height``)."""
    images = getattr(track, "images", None) or ()
    if not images:
        return None
    best = max(
        images,
        key=lambda image: (getattr(image, "width", 0) or 0)
        * (getattr(image, "height", 0) or 0),
    )
    url = getattr(best, "url", None)
    return url if url else str(best)


def _artists(track: Any) -> str:
    """Artistas unidos con ``", "`` (contrato heredado del oráculo Python)."""
    artists = getattr(track, "artists", None) or ()
    return ", ".join(
        artist.name for artist in artists if getattr(artist, "name", None)
    )


def _album_name(track: Any) -> str:
    album = getattr(track, "album", None)
    return album.name if album else ""


def _album_artist(artists: str) -> str | None:
    return artists.split(", ")[0] if artists else None


def _candidate(track: Any) -> dict[str, Any]:
    """Mapea un ``spotify_scraper.models.track.Track`` a ``MatchCandidate``."""
    artists = _artists(track)
    return {
        "source_id": track.id,
        "title": track.name,
        "artist": artists,
        "album": _album_name(track),
        "album_artist": _album_artist(artists),
        "year": _extract_year(getattr(track, "release_date", None)),
        "duration_ms": track.duration_ms or 0,
        "cover_url": _best_image(track),
        "track_number": getattr(track, "track_number", None),
    }


def _enrich(client: Any, candidate: dict[str, Any]) -> dict[str, Any]:
    """Rellena ``track_number``/``year`` con ``get_track`` si faltan."""
    if candidate["track_number"] is not None and candidate["year"] is not None:
        return candidate
    track_id = candidate["source_id"]
    try:
        full = client.get_track(track_id)
    except Exception as exc:  # noqa: BLE001 - el enriquecimiento nunca tumba
        print(f"get_track falló para {track_id}: {exc}", file=sys.stderr)
        return candidate
    if candidate["track_number"] is None:
        number = getattr(full, "track_number", None)
        if number is not None:
            candidate["track_number"] = number
    if candidate["year"] is None:
        year = _extract_year(getattr(full, "release_date", None))
        if year is not None:
            candidate["year"] = year
    return candidate


def _search(client: Any, query: str, limit: int) -> list[dict[str, Any]]:
    """Busca pistas y enriquece los candidatos en una sola llamada por lote."""
    results = client.search(query, types=("track",), limit=limit)
    tracks = list(results.tracks)
    candidates = [_candidate(track) for track in tracks]
    missing = [
        index
        for index, candidate in enumerate(candidates)
        if candidate["track_number"] is None or candidate["year"] is None
    ]
    if not missing:
        return candidates

    ids = [tracks[index].id for index in missing]
    if hasattr(client, "get_tracks"):
        try:
            by_id: dict[str, Any] = {}
            for item in client.get_tracks(ids):
                if getattr(item, "ok", False):
                    full = getattr(item, "result", None)
                    if full is not None:
                        by_id[full.id] = full
            for index in missing:
                full = by_id.get(tracks[index].id)
                if full is not None:
                    candidates[index] = _candidate(full)
                    continue
                candidates[index] = _enrich(client, candidates[index])
            return candidates
        except Exception as exc:  # noqa: BLE001 - el enriquecimiento nunca tumba
            print(f"get_tracks falló: {exc}", file=sys.stderr)

    for index in missing:
        candidates[index] = _enrich(client, candidates[index])
    return candidates


def _track(client: Any, id_or_url: str) -> dict[str, Any] | None:
    """Detalle completo de una pista por ID o URL de Spotify."""
    track = client.get_track(id_or_url)
    if track is None:
        return None
    return _candidate(track)


def main() -> int:
    parser = argparse.ArgumentParser(description="Puente Spotify de Soniq")
    parser.add_argument("--action", required=True, choices=("search", "track"))
    parser.add_argument("--query", default="")
    parser.add_argument("--id", default="")
    parser.add_argument("--limit", type=int, default=2)
    args = parser.parse_args()

    import json

    SpotifyClient = _import_client()
    client = SpotifyClient(timeout=10.0)
    try:
        if args.action == "search":
            query = args.query.strip()
            if not query:
                raise SystemExit("búsqueda vacía")
            candidates = _search(client, query, args.limit)
        else:
            candidate = _track(client, args.id.strip())
            candidates = [candidate] if candidate else []
    except SystemExit:
        raise
    except Exception as exc:  # noqa: BLE001 - nunca propaga al pipeline
        print(f"spotify_bridge falló: {exc}", file=sys.stderr)
        return 1
    finally:
        try:
            client.close()
        except Exception:  # noqa: BLE001
            pass

    sys.stdout.write(json.dumps({"candidates": candidates}))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
