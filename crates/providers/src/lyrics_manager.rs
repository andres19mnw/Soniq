//! Gestor de letras: consulta BetterLyrics y LRCLIB en paralelo y elige la
//! mejor letra sincronizada. Si ningún proveedor aporta LRC válido devuelve
//! estado `missing`.

use std::time::Duration;

use tracing::warn;

use crate::lyrics::{
    is_synced_lyrics_result, missing_lyrics_result, BetterLyricsClient, LrclibClient, LyricsResult,
};

/// Tiempo máximo por proveedor antes de descartarlo.
pub const LYRICS_PROVIDER_TIMEOUT: Duration = Duration::from_secs(5);

/// Gestor nativo de letras concurrente (BetterLyrics + LRCLIB).
pub struct LyricsManager {
    betterlyrics: Option<BetterLyricsClient>,
    lrclib: Option<LrclibClient>,
    timeout: Duration,
}

impl LyricsManager {
    /// Construye un gestor con los clientes indicados (cualquiera puede faltar).
    pub fn new(betterlyrics: Option<BetterLyricsClient>, lrclib: Option<LrclibClient>) -> Self {
        Self {
            betterlyrics,
            lrclib,
            timeout: LYRICS_PROVIDER_TIMEOUT,
        }
    }

    /// Gestor sin proveedores (siempre `missing`).
    pub fn none() -> Self {
        Self::new(None, None)
    }

    /// Ajusta el timeout por proveedor.
    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    /// Consulta ambos proveedores en paralelo y devuelve la mejor letra
    /// sincronizada o un resultado `missing`.
    pub async fn search(
        &mut self,
        title: &str,
        artist: &str,
        duration_seconds: Option<f64>,
        isrc: Option<&str>,
    ) -> LyricsResult {
        let timeout = self.timeout;
        let betterlyrics = &mut self.betterlyrics;
        let lrclib = &mut self.lrclib;

        let betterlyrics_future = async {
            let client = betterlyrics.as_mut()?;
            match tokio::time::timeout(
                timeout,
                client.search_with_options(title, artist, duration_seconds),
            )
            .await
            {
                Ok(Ok(result)) => Some(result),
                Ok(Err(error)) => {
                    warn!("BetterLyrics falló: {error}");
                    None
                }
                Err(_) => {
                    warn!(
                        "BetterLyrics agotó el timeout de {} ms",
                        timeout.as_millis()
                    );
                    None
                }
            }
        };
        let lrclib_future = async {
            let client = lrclib.as_mut()?;
            match tokio::time::timeout(
                timeout,
                client.search(title, artist, duration_seconds, isrc),
            )
            .await
            {
                Ok(Ok(result)) => Some(result),
                Ok(Err(error)) => {
                    warn!("LRCLIB falló: {error}");
                    None
                }
                Err(_) => {
                    warn!("LRCLIB agotó el timeout de {} ms", timeout.as_millis());
                    None
                }
            }
        };

        let (betterlyrics_result, lrclib_result) = tokio::join!(betterlyrics_future, lrclib_future);
        let mut results = Vec::new();
        if let Some(result) = betterlyrics_result {
            results.push(result);
        }
        if let Some(result) = lrclib_result {
            results.push(result);
        }

        match pick_best_synced(&results, title, artist, duration_seconds) {
            Some(best) => best,
            None => missing_lyrics_result(),
        }
    }
}

impl Default for LyricsManager {
    fn default() -> Self {
        Self::new(
            Some(BetterLyricsClient::default()),
            Some(LrclibClient::default()),
        )
    }
}

fn tokenize(text: &str) -> Vec<String> {
    text.to_lowercase()
        .split(|c: char| !c.is_alphanumeric())
        .filter(|token| !token.is_empty())
        .map(str::to_string)
        .collect()
}

/// Puntuación de una letra (0.0–1.0) replicando el gestor de YTDL.
pub fn score_lyrics_result(
    result: &LyricsResult,
    title: &str,
    artist: &str,
    duration_seconds: Option<f64>,
) -> f64 {
    let text = result.lyrics.to_lowercase();
    let mut score = 0.0;

    let artist_tokens = tokenize(artist);
    let title_tokens = tokenize(title);
    let total_tokens = artist_tokens.len() + title_tokens.len();
    if total_tokens > 0 {
        let mut hits = 0usize;
        for token in artist_tokens.iter().chain(title_tokens.iter()) {
            if token.chars().count() > 2 && text.contains(token.as_str()) {
                hits += 1;
            }
        }
        score += 0.4 * (hits as f64 / total_tokens as f64).min(1.0);
    }

    score += 0.4 * result.sync_type.quality_score();

    if let Some(duration) = duration_seconds.filter(|value| value.is_finite() && *value > 0.0) {
        if result.duration_seconds > 0.0 {
            let diff = (duration - result.duration_seconds).abs();
            if diff <= 2.0 {
                score += 0.2;
            } else if diff <= 5.0 {
                score += 0.1;
            }
        } else {
            score += 0.05;
        }
    }

    score
}

/// Filtra resultados sincronizados válidos y elige el de mayor puntuación.
///
/// Solo se aceptan `LyricsStatus::Synced`, `SyncType` sincronizado, texto no
/// vacío y con marcas LRC. Las letras planas siempre se descartan.
pub fn pick_best_synced(
    results: &[LyricsResult],
    title: &str,
    artist: &str,
    duration_seconds: Option<f64>,
) -> Option<LyricsResult> {
    let mut eligible: Vec<&LyricsResult> = results
        .iter()
        .filter(|result| is_synced_lyrics_result(result))
        .collect();
    eligible.sort_by(|a, b| {
        score_lyrics_result(b, title, artist, duration_seconds).total_cmp(&score_lyrics_result(
            a,
            title,
            artist,
            duration_seconds,
        ))
    });
    eligible.into_iter().next().cloned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::http_client::{HttpClient, RateLimitedClient};
    use crate::lyrics::{BetterLyricsClient, LrclibClient, SyncType};
    use soniq_core::LyricsStatus;
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::sync::Arc;
    use std::time::Instant;

    /// Servidor HTTP local mínimo para probar el camino paralelo/timeout del
    /// gestor sin tocar la red real.
    fn spawn_json_server<F>(connections: usize, handler: F) -> (String, std::thread::JoinHandle<()>)
    where
        F: Fn(&str) -> (String, u64) + Send + Sync + 'static,
    {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let handler = Arc::new(handler);
        let server = std::thread::spawn(move || {
            let mut workers = Vec::new();
            for _ in 0..connections {
                let Ok((mut stream, _)) = listener.accept() else {
                    break;
                };
                let handler = Arc::clone(&handler);
                workers.push(std::thread::spawn(move || {
                    let mut buffer = [0u8; 8192];
                    let Ok(read) = stream.read(&mut buffer) else {
                        return;
                    };
                    let request = String::from_utf8_lossy(&buffer[..read]);
                    let path = request
                        .lines()
                        .next()
                        .and_then(|line| line.split_whitespace().nth(1))
                        .unwrap_or("/")
                        .to_string();
                    let (body, delay_ms) = handler(&path);
                    if delay_ms > 0 {
                        std::thread::sleep(Duration::from_millis(delay_ms));
                    }
                    let response = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        body.len(),
                        body
                    );
                    let _ = stream.write_all(response.as_bytes());
                    let _ = stream.flush();
                }));
            }
            for worker in workers {
                let _ = worker.join();
            }
        });
        (format!("http://{addr}"), server)
    }

    fn test_manager(
        better_delay_ms: Option<u64>,
        lrclib_delay_ms: Option<u64>,
        timeout: Duration,
    ) -> (LyricsManager, std::thread::JoinHandle<()>) {
        let (base, server) = spawn_json_server(2, move |path| {
            if path.starts_with("/better") {
                (
                    r#"{"ttml":"<tt xmlns:itunes=\"http://music.apple.com/lyric-ttml-internal\" itunes:timing=\"word\"><body><div><p begin=\"00:01.000\"><span>Hola</span></p><p begin=\"00:02.000\">Mundo</p></div></body></tt>"}"#.to_string(),
                    better_delay_ms.unwrap_or(0),
                )
            } else {
                (
                    r#"[{"id":1,"trackName":"Canción","artistName":"Artista","duration":200.0,"syncedLyrics":"[00:01.00] Hola\n[00:02.00] Mundo"}]"#.to_string(),
                    lrclib_delay_ms.unwrap_or(0),
                )
            }
        });
        let http_better = HttpClient::with_timeout(Duration::from_secs(5));
        let better = BetterLyricsClient::new(RateLimitedClient::new(
            "betterlyrics-test",
            http_better,
            Duration::from_millis(1),
        ))
        .with_base_url(format!("{base}/better"));
        let http_lrclib = HttpClient::with_timeout(Duration::from_secs(5));
        let lrclib = LrclibClient::new(RateLimitedClient::new(
            "lrclib-test",
            http_lrclib,
            Duration::from_millis(1),
        ))
        .with_base_url(format!("{base}/lrclib"));
        (
            LyricsManager::new(Some(better), Some(lrclib)).with_timeout(timeout),
            server,
        )
    }

    fn result(provider: &str, lyrics: &str, sync_type: SyncType, duration: f64) -> LyricsResult {
        let status = if sync_type == SyncType::Plain {
            LyricsStatus::Plain
        } else if sync_type == SyncType::None {
            LyricsStatus::Missing
        } else {
            LyricsStatus::Synced
        };
        LyricsResult {
            provider: provider.to_string(),
            lyrics: lyrics.to_string(),
            sync_type,
            status,
            duration_seconds: duration,
        }
    }

    #[test]
    fn scoring_prefers_content_and_duration() {
        let matching = result(
            "lrclib",
            "[00:00] coldplay fix you lyrics",
            SyncType::Line,
            210.0,
        );
        let unrelated = result("lrclib", "[00:00] other words", SyncType::Line, 300.0);
        let high = score_lyrics_result(&matching, "Fix You", "Coldplay", Some(211.0));
        let low = score_lyrics_result(&unrelated, "Fix You", "Coldplay", Some(211.0));
        assert!(high > low);
        assert!(high <= 1.0);
        assert!(high >= 0.0);
    }

    #[test]
    fn sync_quality_ranks_syllable_over_word_over_line() {
        let syllable = result("betterlyrics", "[00:00] x", SyncType::Syllable, 0.0);
        let word = result("betterlyrics", "[00:00] x", SyncType::Word, 0.0);
        let line = result("lrclib", "[00:00] x", SyncType::Line, 0.0);
        let s = score_lyrics_result(&syllable, "", "", None);
        let w = score_lyrics_result(&word, "", "", None);
        let l = score_lyrics_result(&line, "", "", None);
        assert!(s > w && w > l);
    }

    #[test]
    fn plain_lyrics_are_rejected_even_if_only_result() {
        let plain = result("lrclib", "texto sin tiempos", SyncType::Plain, 0.0);
        assert!(pick_best_synced(&[plain.clone()], "Title", "Artist", None).is_none());
        let missing = pick_best_synced(&[], "Title", "Artist", None);
        assert!(missing.is_none());
    }

    #[test]
    fn mixed_results_pick_synced() {
        let synced = result("lrclib", "[00:01.00] Title", SyncType::Line, 0.0);
        let plain = result("betterlyrics", "Title", SyncType::Plain, 0.0);
        let picked = pick_best_synced(&[plain, synced.clone()], "Title", "Artist", None)
            .expect("sincronizada");
        assert_eq!(picked.provider, "lrclib");
        assert_eq!(picked.sync_type, SyncType::Line);
    }

    #[test]
    fn synced_result_without_lrc_timestamps_is_rejected() {
        let mut bogus = result("lrclib", "sin marcas", SyncType::Line, 0.0);
        bogus.status = LyricsStatus::Synced;
        assert!(!is_synced_lyrics_result(&bogus));
        assert!(pick_best_synced(&[bogus], "T", "A", None).is_none());
    }

    #[tokio::test]
    async fn manager_without_providers_returns_missing() {
        let mut manager = LyricsManager::none();
        let result = manager.search("Title", "Artist", None, None).await;
        assert_eq!(result.status, LyricsStatus::Missing);
        assert!(pick_best_synced(std::slice::from_ref(&result), "T", "A", None).is_none());
    }

    #[tokio::test]
    async fn manager_queries_providers_in_parallel_and_prefers_higher_sync() {
        let (mut manager, server) = test_manager(Some(150), Some(150), Duration::from_secs(2));
        let started = Instant::now();
        let result = manager
            .search("Canción", "Artista", Some(200.0), Some("US123"))
            .await;
        let elapsed = started.elapsed();
        server.join().unwrap();

        assert_eq!(result.provider, "betterlyrics");
        assert_eq!(result.status, LyricsStatus::Synced);
        assert_eq!(result.sync_type, SyncType::Word);
        assert!(result.lyrics.contains("[00:01.000] Hola"));
        assert!(
            elapsed < Duration::from_millis(280),
            "los proveedores deben correr en paralelo; tardó {elapsed:?}"
        );
    }

    #[tokio::test]
    async fn manager_times_out_slow_provider_and_uses_other() {
        let (mut manager, server) =
            test_manager(Some(500), Some(0), Duration::from_millis(150));
        let started = Instant::now();
        let result = manager.search("Canción", "Artista", Some(200.0), Some("US123")).await;
        let elapsed = started.elapsed();
        server.join().unwrap();

        assert_eq!(result.provider, "lrclib");
        assert_eq!(result.status, LyricsStatus::Synced);
        assert!(result.lyrics.contains("[00:01.00] Hola"));
        assert!(
            elapsed < Duration::from_millis(350),
            "el timeout por proveedor debe descartar al lento; tardó {elapsed:?}"
        );
    }
}
