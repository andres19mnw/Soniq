-- Etapa 9 rediseñada: índices de revisión/aprobación y membresía real del .m3u.
-- Las columnas nuevas se añaden desde `Database::apply_stage9_migration` con
-- comprobación de `PRAGMA table_info` para mantener la migración idempotente.
-- Columnas añadidas:
--   playlists.youtube_url
--   playlist_tracks.in_m3u, m3u_position, review_state, approved_at
--   tracks.cover_width, cover_height, lyrics_provider, metadata_provider

CREATE INDEX IF NOT EXISTS idx_playlist_tracks_m3u
    ON playlist_tracks(playlist_id, in_m3u, m3u_position);

CREATE INDEX IF NOT EXISTS idx_playlist_tracks_review
    ON playlist_tracks(playlist_id, review_state);
