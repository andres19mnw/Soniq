//! Cliente HTTP base con rate limiting por proveedor.

use std::time::Duration;

use reqwest::Client;
use tracing::{debug, warn};

use crate::error::{ProviderError, ProviderResult};
use crate::rate_limiter::RateLimiter;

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
            warn!("GET {url} → HTTP {status}");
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
            warn!("GET {url} → HTTP {status}");
            return Err(ProviderError::unavailable("http", format!("HTTP {status}")));
        }
        Ok(bytes.to_vec())
    }

    /// Devuelve el timeout configurado.
    pub fn timeout(&self) -> Duration {
        self.timeout
    }
}

/// Wrapper que combina un `HttpClient` con un `RateLimiter` para un proveedor
/// concreto.
#[derive(Debug)]
pub struct RateLimitedClient {
    _name: String,
    http: HttpClient,
    limiter: RateLimiter,
}

impl RateLimitedClient {
    /// Crea un cliente con límite de tasa para un proveedor.
    pub fn new(name: impl Into<String>, http: HttpClient, min_interval: Duration) -> Self {
        Self {
            _name: name.into(),
            http,
            limiter: RateLimiter::new(min_interval),
        }
    }

    /// Ejecuta una `GET` respetando el rate limit. En caso de error registra
    /// el fallo y devuelve `ProviderError`.
    pub async fn get(&mut self, url: &str) -> ProviderResult<reqwest::Response> {
        self.limiter.acquire().await;
        let result = self.http.get(url).await;
        match &result {
            Ok(_) => self.limiter.record_success(),
            Err(_) => self.limiter.record_failure(),
        }
        result
    }

    /// Ejecuta una `GET` y devuelve el cuerpo como texto, respetando el rate
    /// limit.
    pub async fn get_text(&mut self, url: &str) -> ProviderResult<String> {
        self.limiter.acquire().await;
        let result = self.http.get_text(url).await;
        match &result {
            Ok(_) => self.limiter.record_success(),
            Err(_) => self.limiter.record_failure(),
        }
        result
    }

    /// Devuelve los fallos consecutivos actuales del limitador.
    pub fn consecutive_failures(&self) -> u32 {
        self.limiter.consecutive_failures()
    }
}
