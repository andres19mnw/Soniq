//! Puente aislado de Spotify mediante `uv`/`venv` + `spotifyscraper`.
//!
//! Se invoca como un proceso externo silencioso (`CREATE_NO_WINDOW` en
//! Windows) con timeout de 10 s. La salida de `stdout` debe ser JSON con
//! esquema [`MatchCandidate`]. Si falla o hay timeout, se registra un
//! warning y se devuelve `[]` (nunca tumba el pipeline).

#[cfg(windows)]
use std::os::windows::process::CommandExt;

use std::process::{Command, Stdio};
use std::time::Duration;

use serde::Deserialize;
use tracing::warn;

use crate::error::{ProviderError, ProviderResult};
use soniq_core::{MatchCandidate, Provider};

const CREATE_NO_WINDOW: u32 = 0x08000000;
const SPOTIFY_TIMEOUT_SECS: u64 = 10;

/// Resultado de búsqueda del puente de Spotify.
#[derive(Debug, Deserialize)]
struct SpotifyBridgeOutput {
    candidates: Option<Vec<SpotifyCandidate>>,
}

/// Candidato de Spotify tal como lo devuelve el puente.
#[derive(Debug, Deserialize)]
struct SpotifyCandidate {
    source_id: Option<String>,
    title: Option<String>,
    artist: Option<String>,
    album: Option<String>,
    album_artist: Option<String>,
    year: Option<i64>,
    genre: Option<String>,
    track_number: Option<i64>,
    disc_number: Option<i64>,
    isrc: Option<String>,
    composer: Option<String>,
    duration_ms: Option<i64>,
    cover_url: Option<String>,
    confidence: Option<f64>,
}

/// Puente de Spotify mediante proceso externo aislado.
pub struct SpotifyBridge {
    python_exe: String,
    bridge_script: String,
    timeout_secs: u64,
}

impl SpotifyBridge {
    /// Crea un puente de Spotify.
    ///
    /// `python_exe` es la ruta al `python.exe` del entorno aislado `uv`/`venv`.
    /// `bridge_script` es la ruta al script `spotify_bridge.py` o similar.
    pub fn new(python_exe: impl Into<String>, bridge_script: impl Into<String>) -> Self {
        Self {
            python_exe: python_exe.into(),
            bridge_script: bridge_script.into(),
            timeout_secs: SPOTIFY_TIMEOUT_SECS,
        }
    }

    /// Establece un timeout personalizado (segundos).
    pub fn with_timeout(mut self, timeout_secs: u64) -> Self {
        self.timeout_secs = timeout_secs;
        self
    }

    /// Busca candidatos de Spotify para una consulta.
    ///
    /// Devuelve `[]` si el proceso falla, hace timeout o devuelve JSON
    /// inválido (nunca propaga errores que tumben el pipeline).
    pub async fn search(&mut self, query: &str, limit: usize) -> Vec<MatchCandidate> {
        match self.run_bridge(&[
            "--action",
            "search",
            "--query",
            query,
            "--limit",
            &limit.to_string(),
        ]) {
            Ok(output) => output,
            Err(e) => {
                warn!("Spotify bridge falló: {e}");
                Vec::new()
            }
        }
    }

    /// Obtiene el detalle completo de una pista de Spotify por ID.
    pub async fn get_full_details(&mut self, track_id: &str) -> Option<MatchCandidate> {
        match self
            .run_bridge_with_timeout(&["--action", "track", "--id", track_id])
            .await
        {
            Ok(candidates) => candidates.into_iter().next(),
            Err(e) => {
                warn!("Spotify bridge (detalle) falló: {e}");
                None
            }
        }
    }

    /// Ejecuta el puente como proceso externo y parsea la salida JSON.
    fn run_bridge(&self, args: &[&str]) -> ProviderResult<Vec<MatchCandidate>> {
        let mut cmd = Command::new(&self.python_exe);
        silent_command(&mut cmd);
        cmd.arg(&self.bridge_script).args(args);

        let output = cmd
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .output()
            .map_err(|e| ProviderError::external_process("spotify_bridge", e.to_string()))?;

        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            return Err(ProviderError::external_process(
                "spotify_bridge",
                format!(
                    "código de salida {}: {}",
                    output.status.code().unwrap_or(-1),
                    stderr
                ),
            ));
        }

        let stdout = String::from_utf8_lossy(&output.stdout);
        let parsed: SpotifyBridgeOutput = serde_json::from_str(&stdout).map_err(|e| {
            ProviderError::external_process(
                "spotify_bridge",
                format!("JSON inválido en stdout: {e}"),
            )
        })?;

        let candidates = parsed.candidates.unwrap_or_default();
        Ok(candidates.into_iter().map(Self::map_candidate).collect())
    }

    /// Ejecuta el puente con timeout (wrapper async sobre `run_bridge`).
    ///
    /// Nota: `run_bridge` es síncrono porque `Command::output()` bloquea.
    /// Se ejecuta en `tokio::task::spawn_blocking` para no bloquear el runtime.
    pub async fn run_bridge_with_timeout(
        &self,
        args: &[&str],
    ) -> ProviderResult<Vec<MatchCandidate>> {
        let python_exe = self.python_exe.clone();
        let bridge_script = self.bridge_script.clone();
        let timeout = Duration::from_secs(self.timeout_secs);
        let args_owned: Vec<String> = args.iter().map(|s| s.to_string()).collect();

        tokio::time::timeout(timeout, async move {
            tokio::task::spawn_blocking(move || {
                let args_refs: Vec<&str> = args_owned.iter().map(|s| s.as_str()).collect();
                let mut cmd = Command::new(&python_exe);
                silent_command(&mut cmd);
                cmd.arg(&bridge_script).args(&args_refs);
                cmd.stdout(Stdio::piped()).stderr(Stdio::piped()).output()
            })
            .await
            .map_err(|e| ProviderError::external_process("spotify_bridge", e.to_string()))?
            .map_err(|e| ProviderError::external_process("spotify_bridge", e.to_string()))
        })
        .await
        .map_err(|_| ProviderError::timeout("spotify", self.timeout_secs * 1000))?
        .and_then(|output| {
            if !output.status.success() {
                let stderr = String::from_utf8_lossy(&output.stderr);
                return Err(ProviderError::external_process(
                    "spotify_bridge",
                    format!(
                        "código de salida {}: {}",
                        output.status.code().unwrap_or(-1),
                        stderr
                    ),
                ));
            }
            let stdout = String::from_utf8_lossy(&output.stdout);
            let parsed: SpotifyBridgeOutput = serde_json::from_str(&stdout).map_err(|e| {
                ProviderError::external_process(
                    "spotify_bridge",
                    format!("JSON inválido en stdout: {e}"),
                )
            })?;
            let candidates = parsed.candidates.unwrap_or_default();
            Ok(candidates.into_iter().map(Self::map_candidate).collect())
        })
    }

    /// Mapea un `SpotifyCandidate` a `MatchCandidate`.
    fn map_candidate(c: SpotifyCandidate) -> MatchCandidate {
        MatchCandidate {
            source: Provider::Spotify,
            source_id: c.source_id,
            title: c.title.unwrap_or_default(),
            artist: c.artist.unwrap_or_default(),
            album: c.album.unwrap_or_default(),
            album_artist: c.album_artist,
            year: c.year,
            genre: c.genre,
            track_number: c.track_number,
            disc_number: c.disc_number,
            isrc: c.isrc,
            composer: c.composer,
            duration_ms: c.duration_ms.unwrap_or(0),
            cover_url: c.cover_url,
            confidence: c.confidence,
        }
    }
}

/// Aplica `CREATE_NO_WINDOW` a un `Command` en Windows.
/// En otros sistemas no hace nada.
fn silent_command(cmd: &mut Command) {
    #[cfg(windows)]
    {
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
}

impl Default for SpotifyBridge {
    fn default() -> Self {
        Self::new("python", "spotify_bridge.py")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn map_spotify_candidate_fields() {
        let c = SpotifyCandidate {
            source_id: Some("spotify_track_123".to_string()),
            title: Some("Midnight City".to_string()),
            artist: Some("M83".to_string()),
            album: Some("Hurry Up, We're Dreaming".to_string()),
            album_artist: Some("M83".to_string()),
            year: Some(2011),
            genre: Some("Pop".to_string()),
            track_number: Some(1),
            disc_number: Some(1),
            isrc: Some("US123456789".to_string()),
            composer: None,
            duration_ms: Some(244000),
            cover_url: Some("https://i.scdn.co/image/abc.jpg".to_string()),
            confidence: Some(0.95),
        };
        let candidate = SpotifyBridge::map_candidate(c);

        assert_eq!(candidate.source, Provider::Spotify);
        assert_eq!(candidate.source_id.as_deref(), Some("spotify_track_123"));
        assert_eq!(candidate.title, "Midnight City");
        assert_eq!(candidate.artist, "M83");
        assert_eq!(candidate.album, "Hurry Up, We're Dreaming");
        assert_eq!(candidate.year, Some(2011));
        assert_eq!(candidate.duration_ms, 244000);
        assert_eq!(candidate.confidence, Some(0.95));
        assert!(candidate.cover_url.is_some());
    }

    #[test]
    fn silent_command_no_panic_on_windows() {
        // En CI no-Windows esto solo verifica que no panic.
        let mut cmd = Command::new("python");
        silent_command(&mut cmd);
        // Si llegamos aquí, no hubo panic.
    }

    #[test]
    fn default_bridge_values() {
        let bridge = SpotifyBridge::default();
        assert_eq!(bridge.python_exe, "python");
        assert_eq!(bridge.bridge_script, "spotify_bridge.py");
        assert_eq!(bridge.timeout_secs, SPOTIFY_TIMEOUT_SECS);
    }
}
