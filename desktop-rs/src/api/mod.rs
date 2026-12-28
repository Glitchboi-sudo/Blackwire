//! Cliente HTTP del backend Blackwire (FastAPI en 127.0.0.1:5000).

use std::sync::OnceLock;
use std::time::Duration;

use serde::de::DeserializeOwned;
use thiserror::Error;

pub const DEFAULT_BASE_URL: &str = "http://127.0.0.1:5000";

/// El backend responde rápido, pero Repeater/Collections esperan al servidor
/// remoto (30 s en el backend): el margen debe ser mayor que el suyo.
const DEFAULT_TIMEOUT: Duration = Duration::from_secs(60);

static BASE_URL: OnceLock<String> = OnceLock::new();

/// Codifica un valor (nombre de proyecto…) para usarlo como segmento de ruta.
pub fn path_segment(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for b in value.bytes() {
        if b.is_ascii_alphanumeric() || b"-._~".contains(&b) {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// Aísla el proceso de cualquier backend (`--selftest`).
pub fn init_offline() {
    let _ = BASE_URL.set(OFFLINE_URL.into());
}

/// Fija la URL del backend al arrancar (`BLACKWIRE_BASE_URL` manda sobre los
/// ajustes). Solo cuenta la primera llamada.
pub fn init_base_url(from_settings: &str) -> &'static str {
    BASE_URL.get_or_init(|| {
        let url = std::env::var("BLACKWIRE_BASE_URL")
            .ok()
            .filter(|u| !u.trim().is_empty())
            .unwrap_or_else(|| from_settings.to_string());
        url.trim().trim_end_matches('/').to_string()
    })
}

/// Dirección en la que nunca hay backend (puerto "discard").
///
/// Los tests y `--selftest` la usan siempre: conectarse y desconectarse de un
/// backend real lo apaga (su watchdog para el servidor sin clientes).
pub const OFFLINE_URL: &str = "http://127.0.0.1:9";

pub fn base_url() -> &'static str {
    let default = if cfg!(test) { OFFLINE_URL } else { DEFAULT_BASE_URL };
    BASE_URL.get().map_or(default, String::as_str)
}

#[derive(Debug, Error)]
pub enum ApiError {
    #[error("backend no accesible: {0}")]
    Transport(String),
    /// FastAPI devuelve {"detail": "..."} en HTTPException y varios endpoints
    /// devuelven {"error": "..."} con 200; ambos se mapean aquí.
    #[error("{0}")]
    Server(String),
    #[error("respuesta inválida: {0}")]
    Decode(String),
}

#[derive(Clone)]
pub struct ApiClient {
    http: reqwest::Client,
    base: String,
    timeout: Duration,
}

impl ApiClient {
    pub fn new(base: impl Into<String>) -> Self {
        Self::with_timeout(base, DEFAULT_TIMEOUT)
    }

    /// `timeout` aplica a los helpers (`get`, `post`…), no a [`Self::raw`],
    /// que se usa para el stream SSE y las exportaciones grandes.
    pub fn with_timeout(base: impl Into<String>, timeout: Duration) -> Self {
        let base = base.into().trim_end_matches('/').to_string();
        let mut headers = reqwest::header::HeaderMap::new();
        if let Some(Ok(token)) = crate::token::for_url(&base).map(str::parse) {
            headers.insert(crate::token::HEADER, token);
        }
        let http = reqwest::Client::builder()
            .default_headers(headers)
            .gzip(true)
            .connect_timeout(Duration::from_secs(5))
            // El backend es local: no pasar por HTTP_PROXY del entorno (que
            // podría ser el propio Blackwire).
            .no_proxy()
            .build()
            .expect("reqwest client");
        Self { http, base, timeout }
    }

    pub fn base(&self) -> &str {
        &self.base
    }

    /// Petición de apertura del WebSocket, con el token.
    pub fn ws_request(&self) -> anyhow::Result<tokio_tungstenite::tungstenite::handshake::client::Request> {
        use tokio_tungstenite::tungstenite::client::IntoClientRequest as _;
        let url = format!("{}/ws", self.base.replacen("http", "ws", 1));
        let mut request = url.into_client_request()?;
        if let Some(token) = crate::token::for_url(&self.base) {
            request.headers_mut().insert(crate::token::HEADER, token.parse()?);
        }
        Ok(request)
    }

    pub fn raw(&self) -> &reqwest::Client {
        &self.http
    }

    fn url(&self, path: &str) -> String {
        format!("{}{}", self.base, path)
    }

    async fn decode<T: DeserializeOwned>(resp: reqwest::Response) -> Result<T, ApiError> {
        let status = resp.status();
        let body = resp
            .text()
            .await
            .map_err(|e| ApiError::Transport(e.to_string()))?;
        if !status.is_success() {
            return Err(ApiError::Server(extract_error(&body, status.as_u16())));
        }
        // Algunos endpoints responden 200 con {"error": "..."}.
        if let Ok(v) = serde_json::from_str::<serde_json::Value>(&body) {
            if let Some(err) = v.get("error").and_then(|e| e.as_str()) {
                return Err(ApiError::Server(err.to_string()));
            }
            return serde_json::from_value(v).map_err(|e| ApiError::Decode(e.to_string()));
        }
        serde_json::from_str(&body).map_err(|e| ApiError::Decode(e.to_string()))
    }

    pub async fn get<T: DeserializeOwned>(&self, path: &str) -> Result<T, ApiError> {
        let resp = self
            .http
            .get(self.url(path))
            .timeout(self.timeout)
            .send()
            .await
            .map_err(|e| ApiError::Transport(e.to_string()))?;
        Self::decode(resp).await
    }

    /// GET cuyo resultado es un texto y no JSON (exports).
    pub async fn get_text(&self, path: &str) -> Result<String, ApiError> {
        let request = self.http.get(self.url(path)).timeout(self.timeout);
        let resp =
            request.send().await.map_err(|e| ApiError::Transport(e.to_string()))?;
        let status = resp.status();
        let body = resp.text().await.map_err(|e| ApiError::Transport(e.to_string()))?;
        if status.is_success() {
            Ok(body)
        } else {
            Err(ApiError::Server(extract_error(&body, status.as_u16())))
        }
    }

    pub async fn post<T: DeserializeOwned>(
        &self,
        path: &str,
        body: &impl serde::Serialize,
    ) -> Result<T, ApiError> {
        let resp = self
            .http
            .post(self.url(path))
            .json(body)
            .timeout(self.timeout)
            .send()
            .await
            .map_err(|e| ApiError::Transport(e.to_string()))?;
        Self::decode(resp).await
    }

    /// POST sin body (p.ej. /api/proxy/stop, toggles).
    pub async fn post_empty<T: DeserializeOwned>(&self, path: &str) -> Result<T, ApiError> {
        let resp = self
            .http
            .post(self.url(path))
            .timeout(self.timeout)
            .send()
            .await
            .map_err(|e| ApiError::Transport(e.to_string()))?;
        Self::decode(resp).await
    }

    pub async fn put<T: DeserializeOwned>(
        &self,
        path: &str,
        body: &impl serde::Serialize,
    ) -> Result<T, ApiError> {
        let resp = self
            .http
            .put(self.url(path))
            .json(body)
            .timeout(self.timeout)
            .send()
            .await
            .map_err(|e| ApiError::Transport(e.to_string()))?;
        Self::decode(resp).await
    }

    pub async fn delete<T: DeserializeOwned>(&self, path: &str) -> Result<T, ApiError> {
        let resp = self
            .http
            .delete(self.url(path))
            .timeout(self.timeout)
            .send()
            .await
            .map_err(|e| ApiError::Transport(e.to_string()))?;
        Self::decode(resp).await
    }
}

fn extract_error(body: &str, status: u16) -> String {
    if let Ok(v) = serde_json::from_str::<serde_json::Value>(body) {
        if let Some(d) = v.get("detail") {
            if let Some(s) = d.as_str() {
                return s.to_string();
            }
            return d.to_string();
        }
        if let Some(e) = v.get("error").and_then(|e| e.as_str()) {
            return e.to_string();
        }
    }
    format!("HTTP {status}")
}
