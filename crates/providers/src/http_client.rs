//! Cliente HTTP base con rate limiting por proveedor.

use std::time::Duration;

use reqwest::header::HeaderMap;
use reqwest::{Client, StatusCode};
use tracing::{debug, warn};

use crate::error::{ProviderError, ProviderResult};
use crate::rate_limiter::{shared_limiter, shared_limiter_with_burst, SharedRateLimiter};

/// Cliente HTTP base con timeout y rate limiting integrado.
#[derive(Debug, Clone)]
pub struct HttpClient {
    client: Client,
    timeout: Duration,
}

impl HttpClient {
    /// Crea un cliente HTTP con el timeout dado (por defecto 10 s).
    pub fn with_timeout(timeout: Duration) -> Self {
        Self::build(timeout, None)
    }

    /// Crea un cliente HTTP con timeout y cabecera `User-Agent` por defecto.
    pub fn with_user_agent(timeout: Duration, user_agent: impl Into<String>) -> Self {
        Self::build(timeout, Some(user_agent.into()))
    }

    fn build(timeout: Duration, user_agent: Option<String>) -> Self {
        let mut builder = Client::builder().timeout(timeout);
        if let Some(value) = user_agent {
            let mut headers = reqwest::header::HeaderMap::new();
            if let Ok(header) = reqwest::header::HeaderValue::from_str(&value) {
                headers.insert(reqwest::header::USER_AGENT, header);
            }
            builder = builder.default_headers(headers);
        }
        let client = builder
            .build()
            .expect("reqwest::Client siempre se construye con timeout válido");
        Self { client, timeout }
    }

    /// Realiza una `GET` a la URL dada.
    pub async fn get(&self, url: &str) -> ProviderResult<reqwest::Response> {
        debug!("GET {url}");
        let response = self
            .client
            .get(url)
            .send()
            .await
            .map_err(|source| ProviderError::http("http", source))?;
        Ok(response)
    }

    /// Realiza una `GET` y devuelve el cuerpo como texto.
    pub async fn get_text(&self, url: &str) -> ProviderResult<String> {
        let response = self.get(url).await?;
        let status = response.status();
        let text = response
            .text()
            .await
            .map_err(|source| ProviderError::http("http", source))?;
        if !status.is_success() {
            warn!("GET {url} -> HTTP {status}");
            return Err(ProviderError::unavailable("http", format!("HTTP {status}")));
        }
        Ok(text)
    }

    /// Realiza una `GET` y devuelve el cuerpo como bytes.
    pub async fn get_bytes(&self, url: &str) -> ProviderResult<Vec<u8>> {
        let response = self.get(url).await?;
        let status = response.status();
        let bytes = response
            .bytes()
            .await
            .map_err(|source| ProviderError::http("http", source))?;
        if !status.is_success() {
            warn!("GET {url} -> HTTP {status}");
            return Err(ProviderError::unavailable("http", format!("HTTP {status}")));
        }
        Ok(bytes.to_vec())
    }

    /// Devuelve el timeout configurado.
    pub fn timeout(&self) -> Duration {
        self.timeout
    }
}

/// Extrae `Retry-After` (segundos) de las cabeceras de una respuesta.
fn parse_retry_after(headers: &HeaderMap) -> Option<Duration> {
    let value = headers.get(reqwest::header::RETRY_AFTER)?.to_str().ok()?;
    let trimmed = value.trim();
    if let Ok(seconds) = trimmed.parse::<u64>() {
        return Some(Duration::from_secs(seconds));
    }
    trimmed
        .parse::<f64>()
        .ok()
        .filter(|seconds| seconds.is_finite() && *seconds >= 0.0)
        .map(Duration::from_secs_f64)
}

fn is_throttling_status(status: StatusCode) -> bool {
    matches!(
        status,
        StatusCode::TOO_MANY_REQUESTS | StatusCode::SERVICE_UNAVAILABLE
    )
}

/// Wrapper que combina un `HttpClient` con un `RateLimiter` para un proveedor
/// concreto.
#[derive(Debug)]
pub struct RateLimitedClient {
    _name: String,
    http: HttpClient,
    limiter: SharedRateLimiter,
}

impl RateLimitedClient {
    /// Crea un cliente con un limitador propio (aislado para tests).
    pub fn new(name: impl Into<String>, http: HttpClient, min_interval: Duration) -> Self {
        Self {
            _name: name.into(),
            http,
            limiter: SharedRateLimiter::new(min_interval),
        }
    }

    /// Crea un cliente unido al limitador global del proveedor, de modo que
    /// todas las canciones e hilos comparten intervalo, backoff y `Retry-After`.
    pub fn new_shared(
        provider: &'static str,
        http: HttpClient,
        min_interval: Duration,
    ) -> Self {
        Self {
            _name: provider.to_string(),
            http,
            limiter: shared_limiter(provider, min_interval),
        }
    }

    /// Como [`Self::new_shared`], pero fija la ráfaga concurrente del
    /// proveedor (p. ej. el prefetch en paralelo configurado).
    pub fn new_shared_with_burst(
        provider: &'static str,
        http: HttpClient,
        min_interval: Duration,
        burst: u32,
    ) -> Self {
        Self {
            _name: provider.to_string(),
            http,
            limiter: shared_limiter_with_burst(provider, min_interval, burst),
        }
    }

    fn record_response_status(&mut self, url: &str, status: StatusCode, retry_after: Option<Duration>) {
        if status.is_success() {
            if let Some(wait) = retry_after {
                self.limiter.record_retry_after(wait);
            }
            self.limiter.record_success();
            return;
        }
        if let Some(wait) = retry_after {
            self.limiter.record_retry_after(wait);
        } else if is_throttling_status(status) {
            self.limiter.record_retry_after(Duration::from_secs(3));
        }
        self.limiter.record_failure();
        warn!("GET {url} -> HTTP {status}");
    }

    /// Ejecuta una `GET` respetando el rate limit. En caso de error registra
    /// el fallo y devuelve `ProviderError`.
    pub async fn get(&mut self, url: &str) -> ProviderResult<reqwest::Response> {
        self.limiter.acquire().await;
        let response = match self.http.get(url).await {
            Ok(response) => response,
            Err(error) => {
                self.limiter.record_failure();
                return Err(error);
            }
        };
        let status = response.status();
        let retry_after = parse_retry_after(response.headers());
        self.record_response_status(url, status, retry_after);
        Ok(response)
    }

    /// Ejecuta una `GET` y devuelve el cuerpo como texto, respetando el rate
    /// limit y procesando `Retry-After` si el proveedor lo envía.
    pub async fn get_text(&mut self, url: &str) -> ProviderResult<String> {
        self.limiter.acquire().await;
        let response = match self.http.get(url).await {
            Ok(response) => response,
            Err(error) => {
                self.limiter.record_failure();
                return Err(error);
            }
        };
        let status = response.status();
        let retry_after = parse_retry_after(response.headers());
        let text = match response.text().await {
            Ok(text) => text,
            Err(source) => {
                self.limiter.record_failure();
                return Err(ProviderError::http("http", source));
            }
        };
        self.record_response_status(url, status, retry_after);
        if !status.is_success() {
            return Err(ProviderError::unavailable("http", format!("HTTP {status}")));
        }
        Ok(text)
    }

    /// Devuelve los fallos consecutivos actuales del limitador.
    pub fn consecutive_failures(&self) -> u32 {
        self.limiter.consecutive_failures()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use reqwest::header::HeaderValue;

    #[test]
    fn parse_retry_after_acepta_segundos_y_descarta_invalidos() {
        let mut headers = HeaderMap::new();
        headers.insert(reqwest::header::RETRY_AFTER, HeaderValue::from_static("2"));
        assert_eq!(parse_retry_after(&headers), Some(Duration::from_secs(2)));

        headers.insert(
            reqwest::header::RETRY_AFTER,
            HeaderValue::from_static("1.5"),
        );
        assert_eq!(parse_retry_after(&headers), Some(Duration::from_millis(1500)));

        headers.insert(
            reqwest::header::RETRY_AFTER,
            HeaderValue::from_static("invalid"),
        );
        assert_eq!(parse_retry_after(&headers), None);
    }
}
