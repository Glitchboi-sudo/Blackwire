//! Puente async↔egui: un thread con runtime tokio ejecuta las tareas de red;
//! la UI envía `UiCommand` y recibe `UiEvent` por canales.
//!
//! Patrón para llamadas API puntuales (ver [`fetch`]): cada tab crea su propio
//! canal de resultados y despacha un `UiCommand::Run` con un closure async.
//! Los broadcasts (WS, SSE, sidecar) van por `UiEvent`.

use std::sync::mpsc as std_mpsc;

use futures_util::future::BoxFuture;
use serde::de::DeserializeOwned;
use tokio::sync::mpsc as tokio_mpsc;

use crate::api::{ApiClient, ApiError};
use crate::models::{LogEntry, ProxyStatus, WsMessage};
use crate::realtime;

/// Trabajo async ad-hoc: recibe el ApiClient y un sink para repaints.
pub type Job = Box<dyn FnOnce(ApiClient, EventSink) -> BoxFuture<'static, ()> + Send>;

/// Comandos de la UI hacia el mundo async.
pub enum UiCommand {
    Run(Job),
    ShutdownBackend,
}

/// Eventos del mundo async hacia la UI (solo broadcasts y ciclo de vida).
#[derive(Debug)]
pub enum UiEvent {
    BackendReady,
    ProxyStatus(Result<ProxyStatus, String>),
    WsConnected(bool),
    Ws(WsMessage),
    ConsoleLog(LogEntry),
    /// Líneas de stdout/stderr del proceso sidecar.
    SidecarLog(String),
    SidecarExited(Option<i32>),
    /// El backend no se pudo lanzar.
    BackendFailed(String),
    /// Conexión del stream de logs: abierto (el backend reenvía su buffer) o no.
    SseConnected(bool),
    /// Error de una llamada cuyo resultado nadie espera (se muestra como toast).
    Error(String),
    /// Marca para forzar un repaint tras completar un `fetch`.
    Repaint,
}

#[derive(Clone)]
pub struct EventSink {
    tx: std_mpsc::Sender<UiEvent>,
    ctx: egui::Context,
}

impl EventSink {
    pub fn new(tx: std_mpsc::Sender<UiEvent>, ctx: egui::Context) -> Self {
        Self { tx, ctx }
    }

    pub fn send(&self, event: UiEvent) {
        let _ = self.tx.send(event);
        self.ctx.request_repaint();
    }
}

pub type UiTx = tokio_mpsc::UnboundedSender<UiCommand>;

/// Despacha una llamada HTTP async y entrega el resultado al canal del tab.
/// El tab drena su canal en su `ui()`. Si nadie escucha ya (llamadas de
/// "disparar y olvidar" con `channel().0`), los errores van a un toast en vez
/// de perderse.
pub fn fetch<T, F>(cmd: &UiTx, tx: std_mpsc::Sender<Result<T, String>>, req: F)
where
    T: DeserializeOwned + Send + 'static,
    F: FnOnce(ApiClient) -> BoxFuture<'static, Result<T, ApiError>> + Send + 'static,
{
    let _ = cmd.send(UiCommand::Run(Box::new(move |api, sink| {
        Box::pin(async move {
            let res = req(api).await.map_err(|e| e.to_string());
            match tx.send(res) {
                Err(std_mpsc::SendError(Err(e))) => sink.send(UiEvent::Error(e)),
                _ => sink.send(UiEvent::Repaint),
            }
        })
    })));
}

pub struct Bridge {
    pub cmd_tx: UiTx,
    pub event_rx: std_mpsc::Receiver<UiEvent>,
}

impl Bridge {
    /// Crea el thread con el runtime tokio y arranca las tareas permanentes
    /// (WS, SSE, poll de estado) contra `base_url`. Devuelve el bridge y el
    /// `EventSink` (clonable, p.ej. para el sidecar).
    pub fn new(ctx: egui::Context, base_url: &str) -> (Self, EventSink) {
        let (cmd_tx, mut cmd_rx) = tokio_mpsc::unbounded_channel::<UiCommand>();
        let (event_tx, event_rx) = std_mpsc::channel::<UiEvent>();
        let sink = EventSink::new(event_tx, ctx);
        let sink_out = sink.clone();
        let base = base_url.to_string();

        std::thread::Builder::new()
            .name("blackwire-async".into())
            .spawn(move || {
                let rt = tokio::runtime::Builder::new_multi_thread()
                    .worker_threads(2)
                    .enable_all()
                    .build()
                    .expect("tokio runtime");
                rt.block_on(async move {
                    let api = ApiClient::new(base);
                    realtime::spawn_ws_task(api.clone(), sink.clone());
                    realtime::spawn_sse_task(api.clone(), sink.clone());
                    realtime::spawn_status_poll(api.clone(), sink.clone());

                    while let Some(cmd) = cmd_rx.recv().await {
                        match cmd {
                            UiCommand::Run(job) => {
                                let api = api.clone();
                                let sink = sink.clone();
                                tokio::spawn(async move {
                                    job(api, sink).await;
                                });
                            }
                            UiCommand::ShutdownBackend => {
                                let api = api.clone();
                                tokio::spawn(async move {
                                    let _ = api
                                        .post_empty::<serde_json::Value>("/api/shutdown")
                                        .await;
                                });
                            }
                        }
                    }
                });
            })
            .expect("spawn async thread");

        (Self { cmd_tx, event_rx }, sink_out)
    }
}
