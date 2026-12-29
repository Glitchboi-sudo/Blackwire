//! Contexto compartido que la app pasa a cada tab en `ui()`, y acciones
//! entre tabs (menús contextuales "Send to …", navegación, refrescos).

use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};

use serde_json::{Value, json};

use crate::bridge::UiTx;
use crate::models::{ProxyStatus, SendRawResponse};
use crate::tabs::TabId;
use crate::tabs::extensions::actions::{AddonAction, Subject};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProjectCommand {
    New,
    ExportJson,
    ExportBurp,
    ImportJson,
    ImportBurp,
}

/// Acción que una tab encola y la shell despacha a otra tab.
#[derive(Debug, Clone)]
pub enum TabAction {
    /// Mensaje breve para el usuario (toast).
    Notify(String),
    /// Copia al portapapeles y avisa.
    CopyText { text: String, notice: String },
    /// Abre una página del backend en el navegador del usuario.
    OpenUrl(String),
    /// Pide el request seleccionado en History, sin truncar, para este tab.
    /// La respuesta llega como la acción `SendTo…`/`AddTo…` correspondiente.
    UseCurrentRequest(TabId),
    /// Carga una request en el Repeater (headers como texto raw "k: v").
    SendToRepeater {
        method: String,
        url: String,
        headers_raw: String,
        body: String,
    },
    SendToIntruder {
        method: String,
        url: String,
        headers_raw: String,
        body: String,
    },
    /// Token para el decodificador JWT (Decoder → JWT).
    SendToJwt(String),
    /// Texto de entrada para el tab Cipher.
    SendToCipher(String),
    /// Item para el lado A/B del Compare (request y response raw).
    SetCompareA { label: String, request: String, response: String },
    SetCompareB { label: String, request: String, response: String },
    /// Agrega una request como paso de la macro seleccionada.
    AddToMacro {
        method: String,
        url: String,
        headers_raw: String,
        body: String,
    },
    /// Guarda la pestaña activa del Repeater (Ctrl+S).
    SaveRepeater,
    /// Orden del menú Archivo para la tab Projects.
    Project(ProjectCommand),
    /// Evidencia para un hallazgo nuevo o existente: `{"request_id": n}` del
    /// historial, o el intercambio completo.
    AddFinding { title: String, severity: String, target: String, evidence: Vec<Value> },
    /// Repite un request del historial con las demás identidades.
    TestAuthorization(i64),
    /// Ejecuta la acción de un addon.
    RunAddon { action: AddonAction, subject: Subject },
    /// Deja una request lista para "Añadir request actual" en Collections.
    AddToCollection {
        method: String,
        url: String,
        headers_raw: String,
        body: String,
    },
}

impl TabAction {
    /// Hallazgo a partir de un envío: enlaza el request del historial si se guardó
    /// y, si no, copia lo enviado y lo recibido.
    pub fn finding(
        method: &str,
        url: &str,
        headers: &Value,
        body: Option<&str>,
        response: &SendRawResponse,
        note: String,
    ) -> Self {
        let evidence = match response.request_id {
            Some(id) => json!({ "request_id": id, "note": note }),
            None => json!({
                "note": note, "method": method, "url": url, "headers": headers,
                "body": body, "response_status": response.status_code,
                "response_headers": response.headers, "response_body": response.body,
            }),
        };
        Self::AddFinding {
            title: String::new(),
            severity: "medium".into(),
            target: url.to_string(),
            evidence: vec![evidence],
        }
    }
}

#[derive(Clone)]
pub struct AppCtx {
    pub cmd: UiTx,
    pub proxy: Option<ProxyStatus>,
    pub ws_connected: bool,
    /// Stream de logs (Console) conectado.
    pub sse_connected: bool,
    /// "GET https://…" del request seleccionado en History, si hay alguno.
    pub current_request: Option<String>,
    pub current_project: Option<String>,
    /// Las tabs lo setean cuando cambian proyectos (create/select/delete);
    /// la shell lo drena y refresca su lista.
    pub refresh_projects: Arc<AtomicBool>,
    /// Lo setean las tabs cuando cambian datos que otras muestran (scope,
    /// imports): la shell recarga el historial.
    pub refresh_history: Arc<AtomicBool>,
    /// Cola de acciones entre tabs; la shell la drena cada frame.
    pub actions: Arc<Mutex<Vec<TabAction>>>,
}

impl AppCtx {
    pub fn intercept_enabled(&self) -> bool {
        self.proxy.as_ref().is_some_and(|p| p.intercept_enabled)
    }

    pub fn request_projects_refresh(&self) {
        self.refresh_projects.store(true, std::sync::atomic::Ordering::Relaxed);
    }

    pub fn request_history_refresh(&self) {
        self.refresh_history.store(true, std::sync::atomic::Ordering::Relaxed);
    }

    pub fn notify(&self, message: impl Into<String>) {
        self.send_action(TabAction::Notify(message.into()));
    }

    pub fn send_action(&self, action: TabAction) {
        if let Ok(mut queue) = self.actions.lock() {
            queue.push(action);
        }
    }
}

type ActionQueue = Arc<Mutex<Vec<TabAction>>>;

/// Publica la cola en egui para los widgets que no reciben [`AppCtx`].
pub fn share_actions(egui_ctx: &egui::Context, queue: ActionQueue) {
    egui_ctx.data_mut(|d| d.insert_temp(egui::Id::NULL, queue));
}

/// Encola una acción desde cualquier widget.
pub fn send_from_ui(ui: &egui::Ui, action: TabAction) {
    let queue = ui.data(|d| d.get_temp::<ActionQueue>(egui::Id::NULL));
    if let Some(Ok(mut queue)) = queue.as_ref().map(|q| q.lock()) {
        queue.push(action);
        ui.ctx().request_repaint();
    }
}
