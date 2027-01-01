//! Pipeline de análisis, preparación de metadatos, letras y acciones extra.

use std::path::Path;

use soniq_core::{
    is_auto_write_eligible_with_threshold, merge_missing_fields, FileInfo, LyricsStatus,
    MatchCandidate, Provider, AUTO_WRITE_THRESHOLD_PCT,
};
use soniq_providers::{
    is_synced_lyrics_result, DeezerClient, LyricsManager, LyricsResult, ProviderRegistry,
    SpotifyBridge,
};

use crate::local::read_file_info;
use crate::writer::FinalMetadata;
use crate::{MetadataError, Result};

/// Umbral porcentual de auto-escritura por defecto (estricto `>`).
pub const DEFAULT_AUTO_WRITE_THRESHOLD_PCT: f64 = AUTO_WRITE_THRESHOLD_PCT;

/// Overrides de búsqueda para re-escanear usando campos editados.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AnalyzeOverrides {
    pub title: Option<String>,
    pub artist: Option<String>,
    pub album: Option<String>,
}

/// Resultado del análisis de metadatos de un archivo.
#[derive(Debug, Clone, PartialEq)]
pub struct AnalysisResult {
    pub source_file: std::path::PathBuf,
    pub file_info: FileInfo,
    pub matches: Vec<MatchCandidate>,
    pub warnings: Vec<String>,
    pub errors: Vec<String>,
}

/// Resultado de preparar un candidato para escritura directa.
#[derive(Debug, Clone, PartialEq)]
pub struct PrepareResult {
    /// Candidato elegido con campos faltantes fusionados y mejor portada.
    pub matched: MatchCandidate,
    /// Letra sincronizada (LRC) si se encontró.
    pub lyrics: Option<String>,
    pub lyrics_provider: Option<String>,
    pub lyrics_status: LyricsStatus,
    pub warnings: Vec<String>,
    pub errors: Vec<String>,
}

impl PrepareResult {
    /// Metadatos finales listos para `write_metadata`.
    pub fn to_final_metadata(&self) -> FinalMetadata {
        FinalMetadata::from_prepare(self)
    }
}

/// Analiza un archivo local usando los proveedores y el scoring del matcher.
///
/// Los overrides permiten re-escanear con título/artista/álbum editados.
/// Un fallo de proveedor se registra y no tumba el análisis.
pub async fn analyze_file(
    path: impl AsRef<Path>,
    registry: &mut ProviderRegistry,
    overrides: Option<&AnalyzeOverrides>,
) -> AnalysisResult {
    let path = path.as_ref();
    let file_info = read_file_info(path);
    let search_info = match overrides {
        Some(overrides) => FileInfo::new(
            overrides
                .title
                .clone()
                .unwrap_or_else(|| file_info.title.clone()),
            overrides
                .artist
                .clone()
                .unwrap_or_else(|| file_info.artist.clone()),
            overrides
                .album
                .clone()
                .unwrap_or_else(|| file_info.album.clone()),
            file_info.duration_ms,
        ),
        None => file_info.clone(),
    };
    let (matches, errors) = registry.search_for_file_detailed(&search_info).await;
    let mut warnings = Vec::new();
    if matches.is_empty() {
        warnings.push("No se encontraron candidatos de metadatos".to_string());
    }
    AnalysisResult {
        source_file: path.to_path_buf(),
        file_info,
        matches,
        warnings,
        errors,
    }
}

/// Prepara un candidato para escritura directa: fusiona campos faltantes,
/// elige la portada óptima (solo Deezer > Spotify > otros si superan el
/// umbral configurado) y busca una letra sincronizada opcional.
pub async fn prepare_for_write(
    path: Option<&Path>,
    matches: &[MatchCandidate],
    selected_index: usize,
    include_lyrics: bool,
    lyrics_manager: Option<&mut LyricsManager>,
    threshold_pct: f64,
) -> PrepareResult {
    let mut warnings = Vec::new();
    let mut errors = Vec::new();
    if matches.is_empty() || selected_index >= matches.len() {
        errors.push("Selección de candidato inválida".to_string());
        return PrepareResult {
            matched: MatchCandidate::default(),
            lyrics: None,
            lyrics_provider: None,
            lyrics_status: LyricsStatus::Missing,
            warnings,
            errors,
        };
    }

    let selected = &matches[selected_index];
    let others: Vec<MatchCandidate> = matches
        .iter()
        .enumerate()
        .filter(|(index, _)| *index != selected_index)
        .map(|(_, candidate)| candidate.clone())
        .collect();
    let mut merged = merge_missing_fields(selected, &others);

    // Solo la portada usa prioridad Deezer > Spotify > otros (solo si superan
    // el umbral configurado en Ajustes). Los metadatos siguen del mejor
    // candidato por confianza.
    if let Some(best_cover) = pick_cover_candidate_deezer_first(matches, threshold_pct)
        .and_then(|c| c.cover_url.clone())
    {
        merged.cover_url = Some(best_cover);
    }

    let mut lyrics = None;
    let mut lyrics_provider = None;
    let mut lyrics_status = LyricsStatus::Missing;
    if include_lyrics {
        match lyrics_manager {
            Some(manager) => {
                let duration = if merged.duration_ms > 0 {
                    Some(merged.duration_ms as f64 / 1000.0)
                } else {
                    path.map(|path| read_file_info(path).duration_ms)
                        .filter(|duration| *duration > 0)
                        .map(|duration| duration as f64 / 1000.0)
                };
                let result = manager
                    .search(
                        &merged.title,
                        &merged.artist,
                        duration,
                        merged.isrc.as_deref(),
                    )
                    .await;
                if is_synced_lyrics_result(&result) {
                    lyrics = Some(result.lyrics);
                    lyrics_provider = Some(result.provider);
                    lyrics_status = LyricsStatus::Synced;
                } else {
                    warnings.push("Letras sincronizadas no encontradas".to_string());
                }
            }
            None => warnings.push("Gestor de letras no disponible".to_string()),
        }
    }

    PrepareResult {
        matched: merged,
        lyrics,
        lyrics_provider,
        lyrics_status,
        warnings,
        errors,
    }
}

/// Re-consulta solo letras sincronizadas para un título/artista.
pub async fn search_lyrics_only(
    manager: &mut LyricsManager,
    title: &str,
    artist: &str,
    duration_seconds: Option<f64>,
    isrc: Option<&str>,
) -> LyricsResult {
    manager.search(title, artist, duration_seconds, isrc).await
}

/// Completa el candidato seleccionado bajo demanda con detalles de Deezer
/// usando el `source_id` del primer candidato Deezer disponible.
pub async fn enrich_deezer_details(
    matches: &[MatchCandidate],
    selected_index: usize,
    deezer: &mut DeezerClient,
) -> (MatchCandidate, Option<String>) {
    if matches.is_empty() || selected_index >= matches.len() {
        return (
            MatchCandidate::default(),
            Some("Selección de candidato inválida".to_string()),
        );
    }
    let selected = matches[selected_index].clone();
    let Some(source_id) = matches
        .iter()
        .find(|candidate| candidate.source == Provider::Deezer)
        .and_then(|candidate| candidate.source_id.as_deref())
        .filter(|source_id| !source_id.trim().is_empty())
    else {
        return (
            selected,
            Some("No hay candidato de Deezer disponible".to_string()),
        );
    };

    let details = match deezer.get_full_details_by_source_id(source_id).await {
        Ok(Some(details)) => details,
        Ok(None) => {
            return (
                selected,
                Some("Detalles de Deezer no disponibles".to_string()),
            )
        }
        Err(error) => {
            tracing::warn!("Deezer detalles falló: {error}");
            return (
                selected,
                Some("Detalles de Deezer no disponibles".to_string()),
            );
        }
    };

    let mut enriched = selected;
    apply_deezer_details(&mut enriched, &details);
    (enriched, None)
}

fn apply_deezer_details(target: &mut MatchCandidate, details: &MatchCandidate) {
    if details.year.is_some() {
        target.year = details.year;
    }
    if details.track_number.is_some() {
        target.track_number = details.track_number;
    }
    if details.disc_number.is_some() {
        target.disc_number = details.disc_number;
    }
    if details
        .isrc
        .as_deref()
        .is_some_and(|value| !value.is_empty())
    {
        target.isrc = details.isrc.clone();
    }
    if details
        .genre
        .as_deref()
        .is_some_and(|value| !value.is_empty())
    {
        target.genre = details.genre.clone();
    }
    if details
        .composer
        .as_deref()
        .is_some_and(|value| !value.is_empty())
    {
        target.composer = details.composer.clone();
    }
    if target.album.is_empty() && !details.album.is_empty() {
        target.album = details.album.clone();
    }
    if target.album_artist.is_none() {
        target.album_artist = details.album_artist.clone();
    }
    if !target.has_cover() && details.has_cover() {
        target.cover_url = details.cover_url.clone();
    }
    if target.duration_ms == 0 && details.duration_ms > 0 {
        target.duration_ms = details.duration_ms;
    }
}

/// Extrae un ID de pista Spotify desde un ID crudo, URI `spotify:track:...`
/// o URL `https://open.spotify.com/track/<id>?...`.
pub fn spotify_track_id(input: &str) -> Option<String> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Some(rest) = trimmed.strip_prefix("spotify:track:") {
        let id = rest
            .split(['?', '#'])
            .next()
            .unwrap_or("")
            .trim()
            .trim_end_matches('/');
        return (!id.is_empty()).then(|| id.to_string());
    }
    if let Some(index) = trimmed.find("/track/") {
        let rest = &trimmed[index + "/track/".len()..];
        let id = rest
            .split(['?', '#', '/', '&', ' '])
            .next()
            .unwrap_or("")
            .trim();
        if !id.is_empty() {
            return Some(id.to_string());
        }
    }
    if !trimmed.contains('/') && !trimmed.chars().any(char::is_whitespace) {
        return Some(trimmed.to_string());
    }
    None
}

/// Lookup completo de una pista de Spotify por ID/URL a través del puente
/// aislado (`--action track --id`).
pub async fn lookup_spotify_track(
    bridge: &mut SpotifyBridge,
    id_or_url: &str,
) -> Result<MatchCandidate> {
    let Some(track_id) = spotify_track_id(id_or_url) else {
        return Err(MetadataError::Action(format!(
            "ID o URL de Spotify inválido: {id_or_url}"
        )));
    };
    let Some(mut candidate) = bridge.get_full_details(&track_id).await else {
        return Err(MetadataError::Action(format!(
            "No se encontró la pista de Spotify: {track_id}"
        )));
    };
    candidate.confidence = Some(1.0);
    Ok(candidate)
}

/// Decisión de auto-write: umbral configurable (default 80, estricto `>`) y
/// exige portada, título, artista y álbum.
pub fn is_auto_write_eligible(candidate: &MatchCandidate, threshold_pct: f64) -> bool {
    is_auto_write_eligible_with_threshold(candidate, threshold_pct)
}

/// Elige el primer candidato elegible para auto-escritura.
pub fn pick_auto_write(
    candidates: &[MatchCandidate],
    threshold_pct: f64,
) -> Option<&MatchCandidate> {
    candidates
        .iter()
        .find(|candidate| is_auto_write_eligible(candidate, threshold_pct))
}

/// Elige la portada con prioridad **Deezer > Spotify > otros**, solo entre
/// candidatos que superan el umbral configurado en Ajustes y tienen portada.
///
/// Se usa solo para la portada: los metadatos siguen del mejor candidato por
/// confianza (`pick_auto_write` / `pick_auto_write_index`).
pub fn pick_cover_candidate_deezer_first(
    candidates: &[MatchCandidate],
    threshold_pct: f64,
) -> Option<&MatchCandidate> {
    let eligible: Vec<&MatchCandidate> = candidates
        .iter()
        .filter(|c| {
            c.has_cover() && c.confidence_or_zero() * 100.0 > threshold_pct
        })
        .collect();

    for source in [Provider::Deezer, Provider::Spotify] {
        if let Some(c) = eligible.iter().find(|c| c.source == source) {
            return Some(*c);
        }
    }
    eligible.into_iter().next()
}
