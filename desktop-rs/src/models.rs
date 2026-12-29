//! Modelos serde de los payloads del backend (REST, WS, SSE).
//!
//! Convención: todos los campos opcionales/default para tolerar respuestas
//! parciales; los objetos poco especificados (headers, configs) son Value.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Deserialize, Default)]
pub struct ProxyStatus {
    #[serde(default)]
    pub running: bool,
    #[serde(default)]
    pub intercept_enabled: bool,
}

/// Entrada de log de la consola (SSE /api/console/stream y GET /api/console/logs).
#[derive(Debug, Clone, Deserialize, Default)]
pub struct LogEntry {
    #[serde(default)]
    pub ts: String,
    #[serde(default)]
    pub level: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub msg: String,
}

/// Mensaje crudo del WebSocket /ws: {"type": "...", "data": {...}} (algunos
/// mensajes llevan campos extra al nivel raíz en vez de `data`).
#[derive(Debug, Clone)]
pub struct WsMessage {
    pub kind: String,
    pub data: serde_json::Value,
}

impl WsMessage {
    pub fn parse(text: &str) -> Option<Self> {
        let v: serde_json::Value = serde_json::from_str(text).ok()?;
        let kind = v.get("type")?.as_str()?.to_string();
        let data = v.get("data").cloned().unwrap_or(v);
        Some(Self { kind, data })
    }
}

// --- Proyectos ---

#[derive(Debug, Clone, Deserialize, Default)]
pub struct ProjectMeta {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub created_at: String,
    #[serde(default)]
    pub is_current: bool,
}

/// GET /api/projects/current → {project, config}.
#[derive(Debug, Clone, Deserialize, Default)]
pub struct ProjectCurrent {
    pub project: Option<String>,
    #[serde(default)]
    pub config: serde_json::Value,
}

// --- History / requests ---

/// Item de la lista paginada de /api/requests/search.
#[derive(Debug, Clone, Deserialize, Default)]
pub struct RequestSummary {
    #[serde(default)]
    pub id: i64,
    #[serde(default)]
    pub method: String,
    #[serde(default)]
    pub url: String,
    pub response_status: Option<i64>,
    #[serde(default)]
    pub timestamp: String,
    #[serde(default)]
    pub request_type: String,
    #[serde(default)]
    pub saved: bool,
    #[serde(default)]
    pub in_scope: bool,
    /// `proxy` o la herramienta que lo envió.
    #[serde(default)]
    pub source: String,
    pub duration_ms: Option<i64>,
    pub response_size: Option<i64>,
    pub mime: Option<String>,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub notes: String,
}

/// Respuesta paginada de POST /api/requests/search.
#[derive(Debug, Clone, Deserialize, Default)]
pub struct SearchResponse {
    #[serde(default)]
    pub requests: Vec<RequestSummary>,
    #[serde(default)]
    pub total: i64,
    #[serde(default)]
    pub page: i64,
    #[serde(default)]
    pub total_pages: i64,
    /// Último id del historial al buscar, coincida o no con el filtro.
    #[serde(default)]
    pub last_id: i64,
    /// El backend responde 200 con `error` si no puede compilar el filtro.
    pub error: Option<String>,
}

/// GET /api/requests/{id}/detail.
#[derive(Debug, Clone, Deserialize, Default)]
pub struct RequestDetail {
    #[serde(default)]
    pub id: i64,
    #[serde(default)]
    pub method: String,
    #[serde(default)]
    pub url: String,
    #[serde(default)]
    pub headers: serde_json::Value,
    pub body: Option<String>,
    pub response_status: Option<i64>,
    pub response_headers: Option<serde_json::Value>,
    pub response_body: Option<String>,
}

#[derive(Debug, Clone, Deserialize, Default)]
pub struct FilterPreset {
    #[serde(default)]
    pub id: i64,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub query: String,
}

// --- Interceptor ---

#[derive(Debug, Clone, Deserialize, Default)]
pub struct InterceptStatus {
    #[serde(default)]
    pub enabled: bool,
}

// --- Repeater ---

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct RepeaterTabData {
    #[serde(default)]
    pub id: i64,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub method: String,
    #[serde(default)]
    pub url: String,
    #[serde(default)]
    pub headers: serde_json::Value,
    pub body: Option<String>,
    #[serde(default)]
    pub created_at: String,
    pub last_response: Option<serde_json::Value>,
    #[serde(default)]
    pub history: serde_json::Value,
}

/// Respuesta de POST /api/repeater/send-raw.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct SendRawResponse {
    pub status_code: Option<i64>,
    #[serde(default)]
    pub headers: serde_json::Value,
    pub body: Option<String>,
    pub elapsed: Option<f64>,
    pub size: Option<i64>,
    #[serde(default)]
    pub is_redirect: bool,
    pub redirect_url: Option<String>,
    #[serde(default)]
    pub redirect_chain: Vec<serde_json::Value>,
    pub final_url: Option<String>,
    pub error: Option<String>,
    /// Id en el historial, si se guardó.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_id: Option<i64>,
    /// Envío crudo: lo que llegó después de la respuesta.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trailing: Option<String>,
    /// Envío crudo: por qué la respuesta está incompleta.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

// --- Intruder ---

#[derive(Debug, Clone, Deserialize, Default)]
pub struct IntruderAttackMeta {
    #[serde(default)]
    pub id: i64,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub total: i64,
    #[serde(default)]
    pub created_at: String,
}

#[derive(Debug, Clone, Deserialize, Default)]
pub struct IntruderAttack {
    #[serde(default)]
    pub id: i64,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub config: serde_json::Value,
    #[serde(default)]
    pub results: Vec<serde_json::Value>,
    #[serde(default)]
    pub total: i64,
}

// --- Scope / Bypass ---

#[derive(Debug, Clone, Deserialize, Default)]
pub struct ScopeRule {
    /// El backend devuelve ids string (md5 hex).
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub pattern: String,
    #[serde(default)]
    pub rule_type: String,
    #[serde(default)]
    pub enabled: bool,
}

#[derive(Debug, Clone, Deserialize, Default)]
pub struct BypassRule {
    #[serde(default)]
    pub id: i64,
    #[serde(default)]
    pub pattern: String,
    #[serde(default)]
    pub is_regex: bool,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub enabled: bool,
}

// --- Collections / Session ---

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct CollectionItem {
    #[serde(default)]
    pub id: i64,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub position: i64,
    #[serde(default)]
    pub method: String,
    #[serde(default)]
    pub url: String,
    #[serde(default)]
    pub headers: serde_json::Value,
    pub body: Option<String>,
    #[serde(default)]
    pub var_extracts: Vec<serde_json::Value>,
}

#[derive(Debug, Clone, Deserialize, Default)]
pub struct SessionRule {
    #[serde(default)]
    pub id: i64,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub variable: String,
    #[serde(default)]
    pub when: String,
    #[serde(default)]
    pub target: String,
    pub header: Option<String>,
    #[serde(default)]
    pub regex: String,
    #[serde(default)]
    pub group: i64,
    #[serde(default)]
    pub enabled: bool,
}

// --- Chepy ---

/// GET /api/chepy/operations → {operations: {categoria: [op]}}.
#[derive(Debug, Clone, Deserialize, Default)]
pub struct ChepyCatalog {
    #[serde(default)]
    pub operations: serde_json::Map<String, serde_json::Value>,
}

#[derive(Debug, Clone, Deserialize, Default)]
pub struct ChepyBakeResult {
    pub output: Option<String>,
    pub error: Option<String>,
}

// --- WebSocket viewer ---

#[derive(Debug, Clone, Deserialize, Default)]
pub struct WsConnection {
    #[serde(default)]
    pub url: String,
    #[serde(default)]
    pub frame_count: i64,
}

#[derive(Debug, Clone, Deserialize, Default)]
pub struct WsFrame {
    #[serde(default)]
    pub id: i64,
    #[serde(default)]
    pub content: String,
    #[serde(default)]
    pub direction: String,
    #[serde(default)]
    pub timestamp: String,
}

// --- Extensiones ---

#[derive(Debug, Clone, Deserialize, Default)]
pub struct ExtensionMeta {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub enabled: bool,
    pub ui_schema: Option<serde_json::Value>,
    #[serde(default)]
    pub config: serde_json::Value,
    /// Motivo por el que no se puede cargar.
    pub error: Option<String>,
    /// Nombre de su carpeta o archivo.
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub version: String,
    #[serde(default)]
    pub author: String,
    /// `catalog`, `modified` (instalado y cambiado) u `own`.
    #[serde(default)]
    pub local: String,
    /// Copia antigua que el catálogo sustituye.
    #[serde(default)]
    pub replaceable: bool,
    /// `[{id, label}]` para el menú del historial.
    #[serde(default)]
    pub actions: Vec<serde_json::Value>,
}

#[derive(Debug, Clone, Deserialize, Default)]
pub struct ExtensionsResponse {
    #[serde(default)]
    pub extensions: Vec<ExtensionMeta>,
    /// Carpeta de extensiones, vista desde el backend.
    #[serde(default)]
    pub folder: String,
}

/// Entrada de GET /api/addons/catalog.
#[derive(Debug, Clone, Deserialize, Default)]
#[serde(default)]
pub struct CatalogAddon {
    pub id: String,
    pub name: String,
    pub version: String,
    pub description: String,
    pub author: String,
    pub license: String,
    pub min_blackwire: String,
    pub tags: Vec<String>,
    pub hooks: Vec<String>,
    /// Versión instalada desde el catálogo.
    pub installed: Option<String>,
    /// Hay una carpeta con ese nombre, venga de donde venga.
    pub present: bool,
    pub update: bool,
    pub compatible: bool,
}

#[derive(Debug, Clone, Deserialize, Default)]
#[serde(default)]
pub struct CatalogResponse {
    pub source: String,
    pub addons: Vec<CatalogAddon>,
}

// --- Git ---

#[derive(Debug, Clone, Deserialize, Default)]
pub struct GitCommit {
    #[serde(default)]
    pub hash: String,
    #[serde(default)]
    pub message: String,
    #[serde(default)]
    pub date: String,
    #[serde(default)]
    pub author: String,
}
