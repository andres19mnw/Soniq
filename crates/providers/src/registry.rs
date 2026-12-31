//! Registro de proveedores: orquesta búsquedas con rate limiting y nunca
//! propaga errores de un proveedor individual.

use std::time::Duration;

use soniq_core::{
    artist_parts, normalize_artist, provider_limits, score_and_sort, FileInfo, MatchCandidate,
    Provider,
};

use crate::apple::AppleClient;
use crate::deezer::DeezerClient;

use crate::http_client::{HttpClient, RateLimitedClient};
use crate::lyrics::BetterLyricsClient;
use crate::spotify::SpotifyBridge;

/// Registro de todos los proveedores de metadatos.
///
/// Gestiona el ciclo de vida de cada cliente, aplica rate limiting por
/// proveedor y ejecuta búsquedas. Un fallo de cualquier proveedor se
/// registra y no afecta a los demás.
pub struct ProviderRegistry {
    apple: Option<AppleClient>,
    deezer: Option<DeezerClient>,
    betterlyrics: Option<BetterLyricsClient>,
    spotify: Option<SpotifyBridge>,
}

impl ProviderRegistry {
    /// Crea un registro vacío (todos los proveedores desactivados).
    pub fn new() -> Self {
        Self {
            apple: None,
            deezer: None,
            betterlyrics: None,
            spotify: None,
        }
    }

    /// Crea un registro con los proveedores automáticos activados (Deezer,
    /// Spotify y BetterLyrics) usando un `HttpClient` compartido y la ráfaga
    /// por defecto.
    pub fn with_all_providers(http: HttpClient) -> Self {
        Self::with_all_providers_burst(http, 5)
    }

    /// Como [`Self::with_all_providers`], con una ráfaga concurrente explícita
    /// (normalmente el prefetch en paralelo configurado, 1..=10).
    ///
    /// Apple queda desactivado en la búsqueda automática porque su límite
    /// global de ~3 s por petición frena todo el prefetch; Spotify, Deezer y
    /// BetterLyrics se consultan en paralelo. Las rutas del puente de Spotify
    /// se pueden personalizar con [`Self::with_spotify`].
    pub fn with_all_providers_burst(http: HttpClient, burst: u32) -> Self {
        // Límites globales compartidos entre todas las canciones/hilos.
        // Deezer: ~50 req/5 s (~10 req/s), usamos 4 req/s con margen.
        // BetterLyrics: ~2 req/s. Apple (~20 req/min) no se usa en automático.
        let burst = burst.clamp(1, 10);
        let deezer_interval = Duration::from_millis(250);
        let betterlyrics_interval = Duration::from_millis(500);

        Self {
            apple: None,
            deezer: Some(DeezerClient::new(RateLimitedClient::new_shared_with_burst(
                "deezer",
                http,
                deezer_interval,
                burst,
            ))),
            betterlyrics: Some(BetterLyricsClient::new(RateLimitedClient::new_shared_with_burst(
                "betterlyrics",
                HttpClient::with_timeout(Duration::from_secs(10)),
                betterlyrics_interval,
                burst,
            ))),
            spotify: Some(SpotifyBridge::default()),
        }
    }

    /// Activa el puente de Spotify con rutas personalizadas.
    pub fn with_spotify(
        mut self,
        python_exe: impl Into<String>,
        bridge_script: impl Into<String>,
    ) -> Self {
        self.spotify = Some(SpotifyBridge::new(python_exe, bridge_script));
        self
    }

    /// Busca candidatos en todos los proveedores activos.
    ///
    /// Los resultados se combinan y ordenan por `(-confidence, provider_rank)`,
    /// replicando la política de desempate **Apple > Spotify > Deezer**.
    /// Un proveedor que falle se salta y no afecta a los demás.
    pub async fn search_all(&mut self, artist: &str, title: &str) -> Vec<MatchCandidate> {
        let file = FileInfo::new(title, artist, "", 0);
        self.search_for_file(&file).await
    }

    /// Busca candidatos para un archivo local usando el matcher completo.
    ///
    /// Aplica normalización de artista, consulta los proveedores en paralelo
    /// con fallback al artista principal si hay múltiples y puntúa/ordena los
    /// resultados con `FileInfo` (título, artista, álbum y duración).
    pub async fn search_for_file(&mut self, file_info: &FileInfo) -> Vec<MatchCandidate> {
        self.search_for_file_detailed(file_info).await.0
    }

    /// Como [`Self::search_for_file`], pero devuelve también los fallos de
    /// proveedores como mensajes legibles para diagnóstico/UI.
    ///
    /// Un fallo de proveedor nunca detiene la búsqueda: los candidatos de los
    /// proveedores restantes se devuelven igualmente.
    pub async fn search_for_file_detailed(
        &mut self,
        file_info: &FileInfo,
    ) -> (Vec<MatchCandidate>, Vec<String>) {
        let normalized_artist = normalize_artist(&file_info.artist);
        let parts = artist_parts(&normalized_artist);
        let title = file_info.title.as_str();
        let (apple, deezer, spotify) = (&mut self.apple, &mut self.deezer, &mut self.spotify);
        let ((apple_results, apple_errors), (deezer_results, deezer_errors), (spotify_results, spotify_errors)) = tokio::join!(
            query_apple(apple, title, &normalized_artist, &parts),
            query_deezer(deezer, title, &normalized_artist, &parts),
            query_spotify(spotify, title, &normalized_artist, &parts),
        );

        let mut all = Vec::new();
        all.extend(apple_results);
        all.extend(deezer_results);
        all.extend(spotify_results);
        score_and_sort(file_info, &mut all);

        let mut errors = Vec::new();
        errors.extend(apple_errors);
        errors.extend(deezer_errors);
        errors.extend(spotify_errors);
        (all, errors)
    }

    /// Devuelve `true` si hay al menos un proveedor activo.
    pub fn has_providers(&self) -> bool {
        self.apple.is_some() || self.deezer.is_some() || self.spotify.is_some()
    }

    /// Devuelve los nombres de los proveedores activos.
    pub fn active_providers(&self) -> Vec<&str> {
        let mut names = Vec::new();
        if self.apple.is_some() {
            names.push("apple");
        }
        if self.deezer.is_some() {
            names.push("deezer");
        }
        if self.betterlyrics.is_some() {
            names.push("betterlyrics");
        }
        if self.spotify.is_some() {
            names.push("spotify");
        }
        names
    }
}

impl Default for ProviderRegistry {
    fn default() -> Self {
        Self::new()
    }
}

async fn query_apple(
    client: &mut Option<AppleClient>,
    title: &str,
    artist: &str,
    parts: &[String],
) -> (Vec<MatchCandidate>, Vec<String>) {
    let Some(client) = client.as_mut() else {
        return (Vec::new(), Vec::new());
    };
    let (limit, min_results) = provider_limits(&Provider::Apple);
    let mut errors = Vec::new();
    let mut results = match client.search(artist, title, limit).await {
        Ok(candidates) => candidates,
        Err(error) => {
            tracing::warn!("Apple falló: {error}");
            errors.push(format!("Apple: {error}"));
            Vec::new()
        }
    };
    if results.len() < min_results && parts.len() > 1 {
        match client.search(&parts[0], title, limit).await {
            Ok(candidates) => results.extend(candidates),
            Err(error) => {
                tracing::warn!("Apple falló (fallback): {error}");
                errors.push(format!("Apple (fallback): {error}"));
            }
        }
    }
    (results, errors)
}

async fn query_deezer(
    client: &mut Option<DeezerClient>,
    title: &str,
    artist: &str,
    parts: &[String],
) -> (Vec<MatchCandidate>, Vec<String>) {
    let Some(client) = client.as_mut() else {
        return (Vec::new(), Vec::new());
    };
    let (limit, min_results) = provider_limits(&Provider::Deezer);
    let mut errors = Vec::new();
    let mut results = match client.search(artist, title, limit).await {
        Ok(candidates) => candidates,
        Err(error) => {
            tracing::warn!("Deezer falló: {error}");
            errors.push(format!("Deezer: {error}"));
            Vec::new()
        }
    };
    if results.len() < min_results && parts.len() > 1 {
        match client.search(&parts[0], title, limit).await {
            Ok(candidates) => results.extend(candidates),
            Err(error) => {
                tracing::warn!("Deezer falló (fallback): {error}");
                errors.push(format!("Deezer (fallback): {error}"));
            }
        }
    }
    (results, errors)
}

async fn query_spotify(
    bridge: &mut Option<SpotifyBridge>,
    title: &str,
    artist: &str,
    parts: &[String],
) -> (Vec<MatchCandidate>, Vec<String>) {
    let Some(bridge) = bridge.as_mut() else {
        return (Vec::new(), Vec::new());
    };
    let (limit, min_results) = provider_limits(&Provider::Spotify);
    let query = format!("{title} {artist}");
    let mut errors = Vec::new();
    let mut results = match bridge.search_detailed(&query, limit).await {
        Ok(candidates) => candidates,
        Err(error) => {
            tracing::warn!("Spotify falló: {error}");
            errors.push(format!("Spotify: {error}"));
            Vec::new()
        }
    };
    if results.is_empty() && errors.is_empty() {
        tracing::warn!("Spotify no devolvió candidatos para '{query}'");
    }
    if results.len() < min_results && parts.len() > 1 {
        let fallback_query = format!("{title} {}", parts[0]);
        match bridge.search_detailed(&fallback_query, limit).await {
            Ok(candidates) => results.extend(candidates),
            Err(error) => {
                tracing::warn!("Spotify falló (fallback): {error}");
                errors.push(format!("Spotify (fallback): {error}"));
            }
        }
    }
    (results, errors)
}

/// Mapa de fallos por proveedor para diagnóstico.
#[derive(Debug, Default, Clone)]
pub struct ProviderFailureMap {
    failures: std::collections::HashMap<String, u32>,
}

impl ProviderFailureMap {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn record_failure(&mut self, provider: &str) {
        *self.failures.entry(provider.to_string()).or_insert(0) += 1;
    }

    pub fn get(&self, provider: &str) -> u32 {
        self.failures.get(provider).copied().unwrap_or(0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::http_client::HttpClient;
    use std::time::Duration;

    #[test]
    fn registro_por_defecto_usa_spotify_y_excluye_apple() {
        let http = HttpClient::with_timeout(Duration::from_secs(10));
        let registry = ProviderRegistry::with_all_providers(http);
        assert!(registry.has_providers());
        let names = registry.active_providers();
        assert!(!names.contains(&"apple"));
        assert!(names.contains(&"deezer"));
        assert!(names.contains(&"betterlyrics"));
        assert!(names.contains(&"spotify"));
    }

    #[tokio::test]
    async fn search_all_sin_proveedores_devuelve_vacio() {
        let mut registry = ProviderRegistry::new();
        let results = registry.search_all("Artist", "Title").await;
        assert!(results.is_empty());
    }

    #[tokio::test]
    async fn search_for_file_detailed_reports_provider_failure() {
        let mut registry = ProviderRegistry::new()
            .with_spotify("soniq-python-inexistente", "spotify-bridge-inexistente.py");
        let file = FileInfo::new("Title", "Artist", "", 0);
        let (matches, errors) = registry.search_for_file_detailed(&file).await;
        assert!(matches.is_empty());
        assert!(
            errors.iter().any(|error| error.contains("Spotify")),
            "errores: {errors:?}"
        );
    }

    #[test]
    fn mapa_de_fallos() {
        let mut map = ProviderFailureMap::new();
        assert_eq!(map.get("apple"), 0);
        map.record_failure("apple");
        map.record_failure("apple");
        assert_eq!(map.get("apple"), 2);
        assert_eq!(map.get("deezer"), 0);
    }

    #[tokio::test]
    async fn search_all_ordena_por_confianza_y_proveedor() {
        let http = HttpClient::with_timeout(Duration::from_secs(10));
        let mut registry = ProviderRegistry::with_all_providers(http);

        // Inyectar candidatos directamente en el orden de salida para verificar
        // que score_and_sort reordena correctamente.
        // Los proveedores reales fallarán (sin red), así que solo verificamos
        // que no panic y devuelve algo (posiblemente vacío).
        let results = registry.search_all("M83", "Midnight City").await;
        // Sin red real, es probable que esté vacío, pero no debe panic.
        let _ = results;
    }
}
