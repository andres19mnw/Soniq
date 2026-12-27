//! Cliente HTTP de la aplicación para que GPUI pueda cargar imágenes remotas
//! (`img("https://...")`) usando `reqwest` sobre un runtime tokio dedicado.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use gpui::http_client::anyhow;
use gpui::http_client::http::{HeaderMap, HeaderName, HeaderValue as HttpHeaderValue};
use gpui::http_client::{
    AsyncBody, HttpClient, Inner, Request, Response, Result as HttpResult, Url,
};

/// Cliente `HttpClient` compatible con GPUI respaldado por `reqwest`.
pub struct ReqwestHttpClient {
    runtime: Arc<tokio::runtime::Runtime>,
    client: reqwest::Client,
    user_agent: HttpHeaderValue,
}

impl ReqwestHttpClient {
    pub fn new() -> Self {
        let runtime = Arc::new(
            tokio::runtime::Builder::new_multi_thread()
                .worker_threads(2)
                .enable_all()
                .thread_name("soniq-http")
                .build()
                .expect("no se pudo iniciar el runtime HTTP"),
        );
        let client = {
            let _guard = runtime.enter();
            reqwest::Client::builder()
                .timeout(Duration::from_secs(20))
                .redirect(reqwest::redirect::Policy::limited(10))
                .user_agent("Soniq/0.1")
                .build()
                .unwrap_or_else(|_| reqwest::Client::new())
        };
        Self {
            runtime,
            client,
            user_agent: HttpHeaderValue::from_static("Soniq/0.1"),
        }
    }
}

impl Default for ReqwestHttpClient {
    fn default() -> Self {
        Self::new()
    }
}

impl HttpClient for ReqwestHttpClient {
    fn type_name(&self) -> &'static str {
        "reqwest"
    }

    fn user_agent(&self) -> Option<&HttpHeaderValue> {
        Some(&self.user_agent)
    }

    fn proxy(&self) -> Option<&Url> {
        None
    }

    fn send(
        &self,
        req: Request<AsyncBody>,
    ) -> Pin<Box<dyn Future<Output = HttpResult<Response<AsyncBody>>> + Send + 'static>> {
        let client = self.client.clone();
        let runtime = Arc::clone(&self.runtime);
        let join = runtime.spawn(async move {
            let (parts, body) = req.into_parts();
            let body_bytes = match body.0 {
                Inner::Empty => Vec::new(),
                Inner::Bytes(mut cursor) => {
                    use std::io::Read;
                    let mut bytes = Vec::new();
                    cursor
                        .read_to_end(&mut bytes)
                        .map_err(|error| anyhow!(error))?;
                    bytes
                }
                Inner::AsyncReader(_) => {
                    return Err(anyhow!("cuerpo de solicitud streaming no soportado"));
                }
            };

            let method = reqwest::Method::from_bytes(parts.method.as_str().as_bytes())
                .map_err(|error| anyhow!(error))?;
            let mut builder = client.request(method, parts.uri.to_string());
            for (name, value) in parts.headers.iter() {
                let header_name = reqwest::header::HeaderName::from_bytes(name.as_str().as_bytes());
                let header_value = reqwest::header::HeaderValue::from_bytes(value.as_bytes());
                if let (Ok(name), Ok(value)) = (header_name, header_value) {
                    builder = builder.header(name, value);
                }
            }
            if !body_bytes.is_empty() {
                builder = builder.body(body_bytes);
            }

            let response = builder.send().await.map_err(|error| anyhow!(error))?;
            let status = response.status().as_u16();
            let mut headers = HeaderMap::new();
            for (name, value) in response.headers() {
                let header_name = HeaderName::from_bytes(name.as_str().as_bytes());
                let header_value = HttpHeaderValue::from_bytes(value.as_bytes());
                if let (Ok(name), Ok(value)) = (header_name, header_value) {
                    headers.insert(name, value);
                }
            }
            let bytes = response.bytes().await.map_err(|error| anyhow!(error))?;
            let mut out = Response::builder()
                .status(status)
                .body(AsyncBody::from_bytes(bytes))
                .map_err(|error| anyhow!(error))?;
            *out.headers_mut() = headers;
            Ok(out)
        });

        Box::pin(async move {
            join.await
                .map_err(|error| anyhow!("tarea HTTP cancelada: {error}"))?
        })
    }
}
