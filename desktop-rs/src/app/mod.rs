//! Shell de la app: ciclo de vida del backend, eventos, navegación, barra de
//! estado y despacho de acciones entre tabs (equivale a `main.py`).

mod dialogs;
mod menus;
mod proxy;

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc as std_mpsc;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use futures_util::future::BoxFuture;
use serde_json::{Value, json};

use crate::api::{ApiClient, ApiError, path_segment};
use crate::bridge::{Bridge, EventSink, UiCommand, UiEvent};
use crate::ctx::{AppCtx, TabAction};
use crate::i18n::{t, tf};
use crate::models::{ProjectCurrent, ProjectMeta, ProxyStatus};
use crate::runtime::{Mode, Runtime, mcp_owns_backend, tail_host_log};
use crate::settings::Settings;
use crate::tabs::history::{SendAction, SubTab};
use crate::tabs::{Tab, TabId, Tabs};

use dialogs::Dialog;
use proxy::ProxyControl;

const MAX_LOG_LINES: usize = 1000;
const TOAST_TTL: Duration = Duration::from_secs(4);
const MCP_POLL: Duration = Duration::from_secs(4);
pub const DOCS_URL: &str = "https://github.com/Glitchboi-sudo/Blackwire/wiki";

/// Notificaciones en la esquina inferior derecha; caducan solas.
#[derive(Default)]
struct Toasts(Vec<(String, Instant)>);

impl Toasts {
    fn add(&mut self, msg: String) {
        // Un error repetido (p. ej. sin conexión) no debe tapar la ventana.
        self.0.retain(|(m, _)| *m != msg);
        self.0.push((msg, Instant::now()));
        if self.0.len() > 5 {
            self.0.remove(0);
        }
    }

    fn show(&mut self, ctx: &egui::Context) {
        self.0.retain(|(_, at)| at.elapsed() < TOAST_TTL);
        if self.0.is_empty() {
            return;
        }
        ctx.request_repaint_after(Duration::from_millis(500));
        egui::Area::new(egui::Id::new("toasts"))
            .anchor(egui::Align2::RIGHT_BOTTOM, egui::vec2(-16.0, -40.0))
            .order(egui::Order::Foreground)
            .interactable(false)
            .show(ctx, |ui| {
                ui.set_max_width(460.0);
                for (msg, _) in &self.0 {
                    egui::Frame::popup(ui.style()).show(ui, |ui| ui.label(msg));
                    ui.add_space(4.0);
                }
            });
    }
}

enum BackendState {
    Starting(Instant),
    Ready,
    Failed(String),
    /// Apagado a petición del usuario.
    Stopped,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ProxySub {
    History,
    Intercept,
    WebSocket,
    Console,
}

/// Resultados de las llamadas hechas por la propia shell.
enum AppMsg {
    Projects(Vec<ProjectMeta>),
    Current(ProjectCurrent),
    ProjectSelected,
    Mcp(bool),
    McpToggled(bool),
    McpActivity(Value),
    Interfaces(Value),
    ProxyStarted(Value),
    ProxyStopped,
    Notice(String),
    Error(String),
}

pub struct BlackwireApp {
    bridge: Bridge,
    sink: EventSink,
    runtime: Arc<Runtime>,
    state: BackendState,
    settings: Settings,
    theme_index: usize,

    proxy_status: Option<ProxyStatus>,
    ws_connected: bool,
    ws_was_connected: bool,
    sse_connected: bool,
    logs: Vec<String>,
    /// Último mensaje, a la izquierda de la barra de estado.
    status: String,
    toasts: Toasts,

    projects: Vec<ProjectMeta>,
    current_project: Option<String>,
    project_known: bool,
    projects_dirty: Arc<AtomicBool>,
    history_dirty: Arc<AtomicBool>,
    actions: Arc<Mutex<Vec<TabAction>>>,
    app_tx: std_mpsc::Sender<AppMsg>,
    app_rx: std_mpsc::Receiver<AppMsg>,

    proxy: ProxyControl,
    mcp_enabled: Option<bool>,
    last_mcp_poll: Option<Instant>,
    dialog: Option<Dialog>,
    /// Modificadores pulsados al terminar el frame anterior.
    held: egui::Modifiers,

    active: TabId,
    proxy_sub: ProxySub,
    tabs: Tabs,
}

impl BlackwireApp {
    pub fn new(cc: &eframe::CreationContext<'_>, settings: Settings) -> Self {
        let app = Self::build(&cc.egui_ctx, settings);
        app.launch_backend();
        app
    }

    fn build(ctx: &egui::Context, settings: Settings) -> Self {
        crate::i18n::set_language(&settings.language);
        let theme_index = crate::theme::THEMES
            .iter()
            .position(|t| t.name == settings.theme)
            .unwrap_or(crate::theme::DEFAULT_THEME);
        crate::theme::install_fonts(ctx);

        let base = crate::api::base_url();
        let (bridge, sink) = Bridge::new(ctx.clone(), base);
        let (app_tx, app_rx) = std_mpsc::channel();
        let actions = Arc::default();
        crate::ctx::share_actions(ctx, Arc::clone(&actions));
        let mut app = Self {
            bridge,
            sink,
            runtime: Arc::new(Runtime::new(base)),
            state: BackendState::Starting(Instant::now()),
            theme_index,
            proxy_status: None,
            ws_connected: false,
            ws_was_connected: false,
            sse_connected: false,
            logs: Vec::new(),
            status: format!("Backend: {base}"),
            toasts: Toasts::default(),
            projects: Vec::new(),
            current_project: None,
            project_known: false,
            projects_dirty: Arc::default(),
            history_dirty: Arc::default(),
            actions: actions.clone(),
            app_tx,
            app_rx,
            proxy: ProxyControl::default(),
            mcp_enabled: None,
            last_mcp_poll: None,
            dialog: None,
            held: egui::Modifiers::NONE,
            active: TabId::Projects,
            proxy_sub: ProxySub::History,
            tabs: Tabs::new(),
            settings,
        };
        app.tabs.history.layout = app.settings.layout;
        app.apply_theme(ctx);
        let start = std::env::var("BLACKWIRE_START_TAB")
            .unwrap_or_else(|_| app.settings.last_tool.clone());
        if let Some(id) = TabId::from_key(&start) {
            app.go(id);
        }
        app
    }

    fn apply_theme(&self, ctx: &egui::Context) {
        crate::theme::set_current_index(self.theme_index);
        crate::theme::apply(ctx, crate::theme::current());
        crate::theme::apply_density(ctx, &self.settings.density);
    }

    /// Reutiliza el backend si ya responde; si no, lo arranca. En un hilo
    /// aparte: `docker load` puede tardar minutos.
    fn launch_backend(&self) {
        let runtime = self.runtime.clone();
        let sink = self.sink.clone();
        let spawned =
            std::thread::Builder::new().name("blackwire-backend".into()).spawn(move || {
                if backend_responds() && !runtime.outdated() {
                    return;
                }
                let log = |line: String| sink.send(UiEvent::SidecarLog(line));
                if let Err(e) = runtime.start(&log) {
                    sink.send(UiEvent::BackendFailed(format!("{e:#}")));
                    return;
                }
                if runtime.mode() == Mode::Host {
                    tail_host_log(|| runtime.exited().is_none(), log);
                    let code = runtime.exited().flatten();
                    sink.send(UiEvent::SidecarExited(code));
                }
            });
        if let Err(e) = spawned {
            self.sink.send(UiEvent::BackendFailed(e.to_string()));
        }
    }

    fn ctx(&self) -> AppCtx {
        AppCtx {
            cmd: self.bridge.cmd_tx.clone(),
            proxy: self.proxy_status.clone(),
            ws_connected: self.ws_connected,
            sse_connected: self.sse_connected,
            current_request: self.tabs.history.current_label(),
            current_project: self.current_project.clone(),
            refresh_projects: self.projects_dirty.clone(),
            refresh_history: self.history_dirty.clone(),
            actions: self.actions.clone(),
        }
    }

    /// Llama al backend; el resultado (o el error) vuelve por `app_rx`.
    fn job<T, F>(&self, req: F, map: impl FnOnce(T) -> AppMsg + Send + 'static)
    where
        T: serde::de::DeserializeOwned + Send + 'static,
        F: FnOnce(ApiClient) -> BoxFuture<'static, Result<T, ApiError>>
            + Send
            + 'static,
    {
        self.job_with(req, move |res| Some(res.map_or_else(AppMsg::Error, map)));
    }

    fn job_with<T, F, M>(&self, req: F, map: M)
    where
        T: serde::de::DeserializeOwned + Send + 'static,
        F: FnOnce(ApiClient) -> BoxFuture<'static, Result<T, ApiError>>
            + Send
            + 'static,
        M: FnOnce(Result<T, String>) -> Option<AppMsg> + Send + 'static,
    {
        let tx = self.app_tx.clone();
        let _ = self.bridge.cmd_tx.send(UiCommand::Run(Box::new(move |api, sink| {
            Box::pin(async move {
                if let Some(msg) = map(req(api).await.map_err(|e| e.to_string())) {
                    let _ = tx.send(msg);
                    sink.send(UiEvent::Repaint);
                }
            })
        })));
    }

    fn notify(&mut self, msg: impl Into<String>) {
        let msg = msg.into();
        self.status = msg.replace('\n', " ");
        self.toasts.add(msg);
    }

    fn save_settings(&mut self) {
        if let Err(e) = self.settings.save() {
            self.notify(format!("Error: {e}"));
        }
    }

    fn refresh_projects(&self) {
        self.job(
            |api| Box::pin(async move { api.get("/api/projects").await }),
            AppMsg::Projects,
        );
        self.job(
            |api| Box::pin(async move { api.get("/api/projects/current").await }),
            AppMsg::Current,
        );
    }

    fn select_project(&self, name: String) {
        self.job(
            move |api| {
                Box::pin(async move {
                    let path = format!("/api/projects/{}/select", path_segment(&name));
                    api.post_empty::<Value>(&path).await
                })
            },
            |_| AppMsg::ProjectSelected,
        );
    }

    fn toggle_intercept(&self) {
        // El nuevo estado llega a todos por el evento WS `intercept_status`.
        crate::bridge::fetch(&self.bridge.cmd_tx, std_mpsc::channel().0, |api| {
            Box::pin(async move {
                api.post_empty::<Value>("/api/intercept/toggle").await
            })
        });
    }

    fn toggle_mcp(&mut self) {
        let path = if self.mcp_enabled == Some(true) {
            self.status = t("Disabling MCP…").into();
            "/api/mcp/disable"
        } else {
            self.status = t("Enabling MCP…").into();
            "/api/mcp/enable"
        };
        self.job(
            move |api| Box::pin(async move { api.post_empty(path).await }),
            |v: Value| AppMsg::McpToggled(v["enabled"] == true),
        );
    }

    fn copy_mcp_config(&mut self, ctx: &egui::Context) {
        let text = mcp_client_config();
        ctx.copy_text(text.clone());
        self.notify(t("MCP client config copied to clipboard"));
        self.dialog = Some(Dialog::Text {
            title: t("MCP client config"),
            intro: t(
                "Paste this into your AI client's MCP config, then enable the gate \
                 here. The server is launched by the client (stdio).",
            ),
            text,
        });
    }

    fn show_mcp_activity(&self) {
        self.job(
            |api| {
                Box::pin(async move { api.get("/api/mcp/activity?limit=100").await })
            },
            AppMsg::McpActivity,
        );
    }

    fn quit(&mut self, ctx: &egui::Context) {
        ctx.send_viewport_cmd(egui::ViewportCommand::Close);
    }

    fn push_log(&mut self, line: String) {
        self.logs.push(line);
        if self.logs.len() > MAX_LOG_LINES {
            let excess = self.logs.len() - MAX_LOG_LINES;
            self.logs.drain(..excess);
        }
    }

    fn backend_up(&mut self) {
        if matches!(self.state, BackendState::Starting(_) | BackendState::Failed(_)) {
            self.state = BackendState::Ready;
            self.status = format!("Backend: {}", crate::api::base_url());
            self.refresh_projects();
        }
    }

    fn drain_events(&mut self, egui_ctx: &egui::Context) {
        while let Ok(event) = self.bridge.event_rx.try_recv() {
            self.on_event(event);
        }
        while let Ok(msg) = self.app_rx.try_recv() {
            self.on_msg(msg);
        }
        if self.projects_dirty.swap(false, Ordering::Relaxed) {
            self.refresh_projects();
        }
        if self.history_dirty.swap(false, Ordering::Relaxed) {
            self.tabs.history.request_refresh();
        }
        let due = self.last_mcp_poll.is_none_or(|at| at.elapsed() >= MCP_POLL);
        if matches!(self.state, BackendState::Ready) && due {
            self.last_mcp_poll = Some(Instant::now());
            // Sondeo: sin toast si falla.
            self.job_with(
                |api| Box::pin(async move { api.get("/api/mcp/status").await }),
                |r: Result<Value, String>| {
                    r.ok().map(|v| AppMsg::Mcp(v["enabled"] == true))
                },
            );
        }
        let pending = match self.actions.lock() {
            Ok(mut queue) => std::mem::take(&mut *queue),
            Err(_) => Vec::new(),
        };
        for action in pending {
            self.on_action(action, egui_ctx);
        }
    }

    fn on_event(&mut self, event: UiEvent) {
        match event {
            UiEvent::BackendReady => self.backend_up(),
            UiEvent::ProxyStatus(Ok(status)) => {
                self.proxy_status = Some(status);
                self.backend_up();
            }
            // Sin backend el indicador "live" ya lo dice; no llenar el log.
            UiEvent::ProxyStatus(Err(_)) => {}
            UiEvent::WsConnected(on) => {
                if on && self.ws_was_connected {
                    // Lo que pasó durante el corte no se reenvía.
                    self.tabs.history.request_refresh();
                    self.projects_dirty.store(true, Ordering::Relaxed);
                }
                self.ws_connected = on;
                self.ws_was_connected |= on;
            }
            UiEvent::Ws(msg) => {
                if msg.kind == "intercept_status" {
                    if let Some(p) = &mut self.proxy_status {
                        p.intercept_enabled = msg.data["enabled"] == true;
                    }
                }
                self.tabs.for_each(|tab| tab.on_ws(&msg));
            }
            UiEvent::SseConnected(on) => {
                self.sse_connected = on;
                if on {
                    self.tabs.console.on_console_reset();
                }
            }
            UiEvent::ConsoleLog(entry) => self.tabs.console.on_console_log(&entry),
            UiEvent::SidecarLog(line) => self.push_log(line),
            UiEvent::BackendFailed(e) => {
                self.state = BackendState::Failed(tf(
                    "Could not start the backend:\n{err}",
                    &[("err", &e)],
                ));
            }
            UiEvent::SidecarExited(code) => {
                if !matches!(self.state, BackendState::Stopped) {
                    let code = code.map_or("?".into(), |c| c.to_string());
                    self.state =
                        BackendState::Failed(format!("El backend terminó (código {code})"));
                }
            }
            UiEvent::Error(e) => self.notify(tf("Error: {msg}", &[("msg", &e)])),
            UiEvent::Repaint => {}
        }
    }

    fn on_msg(&mut self, msg: AppMsg) {
        match msg {
            AppMsg::Projects(list) => self.projects = list,
            AppMsg::Current(cur) => self.on_current_project(cur),
            AppMsg::ProjectSelected => self.refresh_projects(),
            AppMsg::Mcp(on) => self.mcp_enabled = Some(on),
            AppMsg::McpToggled(on) => {
                self.mcp_enabled = Some(on);
                self.notify(t(if on { "MCP enabled" } else { "MCP disabled" }));
            }
            AppMsg::McpActivity(v) => {
                self.dialog = Some(Dialog::Text {
                    title: t("MCP activity"),
                    intro: "",
                    text: activity_text(&v),
                });
            }
            AppMsg::Interfaces(v) => self.proxy.set_interfaces(&v),
            AppMsg::ProxyStarted(v) => {
                let status = v["status"].as_str().unwrap_or_default();
                if matches!(status, "started" | "already_running") {
                    self.set_running(true);
                    let port = self.proxy.config.port;
                    self.notify(format!("Proxy escuchando en :{port} ({status})"));
                } else {
                    let err = v["error"].as_str().unwrap_or("desconocido");
                    self.notify(format!("No se pudo arrancar el proxy: {err}"));
                }
            }
            AppMsg::ProxyStopped => {
                self.set_running(false);
                self.notify("Proxy detenido");
            }
            AppMsg::Notice(m) => self.notify(m),
            AppMsg::Error(e) => self.notify(tf("Error: {msg}", &[("msg", &e)])),
        }
    }

    fn set_running(&mut self, on: bool) {
        self.proxy_status.get_or_insert_default().running = on;
    }

    fn on_current_project(&mut self, cur: ProjectCurrent) {
        if !self.project_known || cur.project != self.current_project {
            self.project_known = true;
            self.proxy.config = proxy::ProxyConfig::default();
            self.job(
                |api| Box::pin(async move { api.get("/api/proxy/interfaces").await }),
                AppMsg::Interfaces,
            );
        }
        self.proxy.config.seed(&cur.config);
        self.current_project = cur.project;
        if self.current_project.is_none() && self.active.requires_project() {
            self.active = TabId::Projects;
        }
    }

    fn on_action(&mut self, action: TabAction, egui_ctx: &egui::Context) {
        let target = match &action {
            TabAction::Notify(msg) => return self.notify(msg.clone()),
            TabAction::CopyText { text, notice } => {
                egui_ctx.copy_text(text.clone());
                return self.notify(notice.clone());
            }
            TabAction::OpenUrl(url) => {
                return egui_ctx.open_url(egui::OpenUrl::new_tab(url));
            }
            TabAction::UseCurrentRequest(tab) => {
                let send = match tab {
                    TabId::Macros => SendAction::Macro,
                    TabId::Collections => SendAction::Collection,
                    TabId::Intruder => SendAction::Intruder,
                    _ => SendAction::Repeater,
                };
                return self.send_current(send);
            }
            TabAction::SaveRepeater => {
                return self.tabs.repeater.on_action(&action);
            }
            // Sin cambiar de página: el resultado sale en una ventana.
            TabAction::RunAddon { .. } => {
                return self.tabs.extensions.on_action(&action);
            }
            TabAction::SendToRepeater { .. } => TabId::Repeater,
            TabAction::SendToIntruder { .. } => TabId::Intruder,
            TabAction::SendToCipher(_) | TabAction::SendToJwt(_) => TabId::Cipher,
            TabAction::SetCompareA { .. } | TabAction::SetCompareB { .. } => {
                TabId::Compare
            }
            TabAction::AddToCollection { .. } => TabId::Collections,
            TabAction::AddToMacro { .. } => TabId::Macros,
            TabAction::AddFinding { .. } => TabId::Findings,
            TabAction::TestAuthorization(_) => TabId::Authz,
            TabAction::Project(_) => TabId::Projects,
        };
        if target.requires_project() && self.current_project.is_none() {
            return self.notify(t("No active project"));
        }
        self.tabs.get(target).on_action(&action);
        self.go(target);
    }

    /// Envía el request seleccionado en History a otra herramienta.
    fn send_current(&mut self, action: SendAction) {
        let ctx = self.ctx();
        if !self.tabs.history.send_current(&ctx, action) {
            self.notify(t("Select a request first"));
        }
    }

    /// Navega a una página (o sub-página de Proxy).
    fn go(&mut self, id: TabId) {
        let sub = match id {
            TabId::History => Some(ProxySub::History),
            TabId::Interceptor => Some(ProxySub::Intercept),
            TabId::WebSocket => Some(ProxySub::WebSocket),
            TabId::Console => Some(ProxySub::Console),
            _ => None,
        };
        match sub {
            Some(sub) => {
                self.active = TabId::Proxy;
                self.proxy_sub = sub;
            }
            None => self.active = id,
        }
    }

    fn run_command(&mut self, id: &str, ctx: &egui::Context) {
        let target = match id {
            "go_projects" => TabId::Projects,
            "go_proxy" => TabId::History,
            "go_intercept" => TabId::Interceptor,
            "go_websocket" => TabId::WebSocket,
            "go_console" => TabId::Console,
            "go_repeater" => TabId::Repeater,
            "go_intruder" => TabId::Intruder,
            "go_collections" => TabId::Collections,
            "go_decoder" => TabId::Cipher,
            "go_comparer" => TabId::Compare,
            "go_sensitive" => TabId::Sensitive,
            "go_assets" => TabId::AssetProfile,
            "go_scope" => TabId::Scope,
            "go_bypass" => TabId::Bypass,
            "go_session" => TabId::Session,
            "go_session_macros" => TabId::Macros,
            "go_match_replace" => TabId::MatchReplace,
            "go_webhook_site" => TabId::WebhookSite,
            "go_authz" => TabId::Authz,
            "go_issues" => TabId::Issues,
            "go_findings" => TabId::Findings,
            _ => return self.run_action(id, ctx),
        };
        if target.requires_project() && self.current_project.is_none() {
            self.notify(t("No active project"));
        } else {
            self.go(target);
        }
    }

    fn run_action(&mut self, id: &str, ctx: &egui::Context) {
        match id {
            "palette" => self.dialog = Some(Dialog::palette()),
            "refresh" => self.tabs.history.request_refresh(),
            "focus_filter" => {
                self.run_command("go_proxy", ctx);
                self.tabs.history.focus_filter();
            }
            "toggle_intercept" => self.toggle_intercept(),
            "open_browser" => self.open_browser(),
            "mcp_toggle" => self.toggle_mcp(),
            "mcp_copy_config" => self.copy_mcp_config(ctx),
            "mcp_activity" => self.show_mcp_activity(),
            "send_to_collection" => self.send_current(SendAction::Collection),
            "send_to_repeater" => self.send_current(SendAction::Repeater),
            "send_to_intruder" => self.send_current(SendAction::Intruder),
            "cmp_a" => self.send_current(SendAction::CompareA),
            "cmp_b" => self.send_current(SendAction::CompareB),
            "save_repeater" => self.ctx().send_action(TabAction::SaveRepeater),
            "next_theme" => {
                self.pick_theme((self.theme_index + 1) % crate::theme::THEMES.len(), ctx);
            }
            "save_layout" => self.dialog = Some(Dialog::SaveLayout(String::new())),
            "load_layout" if self.settings.layouts.is_empty() => {
                self.notify(t("No saved layouts"));
            }
            "load_layout" => self.dialog = Some(Dialog::LoadLayout),
            "reset_layout" => {
                self.tabs.history.layout = Default::default();
                self.go(TabId::History);
                self.notify(t("Proxy layout reset"));
            }
            "quit" => self.quit(ctx),
            other => debug_assert!(false, "comando sin implementar: {other}"),
        }
    }

    fn pick_theme(&mut self, index: usize, ctx: &egui::Context) {
        self.theme_index = index;
        let name = crate::theme::THEMES[index].name;
        self.settings.theme = name.into();
        self.apply_theme(ctx);
        self.status = tf("Theme: {name}", &[("name", name)]);
        self.save_settings();
    }

    /// Atajos globales. El evento se consume para que no llegue también al
    /// campo de texto con el foco (Ctrl+K borraría la línea).
    fn handle_shortcuts(&mut self, ctx: &egui::Context) {
        if self.dialog.is_some() {
            self.held = ctx.input(|i| i.modifiers);
            return;
        }
        let mut run = Vec::new();
        ctx.input_mut(|i| {
            let custom = &self.settings.shortcuts;
            crate::commands::take_pressed(&mut i.events, &mut self.held, |m, k| {
                let hit = crate::commands::matching(custom, m, k);
                run.extend(hit.map(|c| c.id));
                hit.is_some()
            });
        });
        for id in run {
            self.run_command(id, ctx);
        }
    }

    fn page_ui(&mut self, ui: &mut egui::Ui) {
        let ctx = self.ctx();
        match self.active {
            TabId::Proxy => {
                ui.horizontal(|ui| {
                    for (sub, label) in [
                        (ProxySub::History, "HTTP history"),
                        (ProxySub::Intercept, "Intercept"),
                        (ProxySub::WebSocket, "WebSocket"),
                        (ProxySub::Console, "Console"),
                    ] {
                        ui.selectable_value(&mut self.proxy_sub, sub, t(label));
                    }
                });
                ui.separator();
                match self.proxy_sub {
                    ProxySub::History => {
                        self.tabs.history.set_sub(SubTab::Http);
                        self.tabs.history.ui(ui, &ctx);
                    }
                    ProxySub::WebSocket => {
                        self.tabs.history.set_sub(SubTab::Ws);
                        self.tabs.history.ui(ui, &ctx);
                    }
                    ProxySub::Intercept => self.tabs.intercept.ui(ui, &ctx),
                    ProxySub::Console => self.tabs.console.ui(ui, &ctx),
                }
            }
            // Páginas que comparten estado con otra.
            TabId::Scope | TabId::Bypass => {
                self.tabs.scope.set_bypass(self.active == TabId::Bypass);
                self.tabs.scope.ui(ui, &ctx);
            }
            TabId::Collections | TabId::Session => {
                self.tabs.collections.set_session_mode(self.active == TabId::Session);
                self.tabs.collections.ui(ui, &ctx);
            }
            id => self.tabs.get(id).ui(ui, &ctx),
        }
        let c = &self.proxy.config;
        let proxy = crate::browser::proxy_url(&c.listen_host, c.port);
        self.tabs.extensions.overlay(ui.ctx(), &ctx, &proxy);
    }

    fn backend_page(&mut self, ui: &mut egui::Ui) {
        let red = crate::theme::current().red;
        let mut start = false;
        ui.vertical_centered(|ui| {
            ui.add_space(40.0);
            match &self.state {
                BackendState::Starting(since) => {
                    ui.spinner();
                    ui.label(t("Starting backend…"));
                    if since.elapsed() > self.runtime.ready_timeout() {
                        let log = self.runtime.log_hint();
                        ui.colored_label(red, tf(
                            "The backend did not respond in time. Check the log:\n{log}",
                            &[("log", &log)],
                        ));
                    }
                    ui.ctx().request_repaint_after(Duration::from_millis(500));
                }
                BackendState::Failed(msg) => {
                    ui.colored_label(red, msg);
                    start = ui.button("Reintentar").clicked();
                }
                BackendState::Stopped => {
                    ui.label(t("Backend shut down"));
                    start = ui.button("Iniciar backend").clicked();
                }
                BackendState::Ready => {}
            }
        });
        ui.add_space(8.0);
        egui::ScrollArea::vertical().stick_to_bottom(true).show(ui, |ui| {
            for line in &self.logs {
                ui.monospace(egui::RichText::new(line).small().weak());
            }
        });
        if start {
            self.state = BackendState::Starting(Instant::now());
            self.launch_backend();
        }
    }

    /// Un frame completo (también lo usa el autotest sin ventana).
    fn frame(&mut self, ui: &mut egui::Ui) {
        let egui_ctx = ui.ctx().clone();
        self.drain_events(&egui_ctx);
        let ready = matches!(self.state, BackendState::Ready);
        if ready {
            self.handle_shortcuts(&egui_ctx);
            let ctx = self.ctx();
            self.tabs.for_each(|tab| tab.tick(&ctx));
        }
        egui::Panel::top("menubar").show(ui, |ui| self.menubar(ui));
        if ready {
            egui::Panel::bottom("statusbar").show(ui, |ui| self.statusbar(ui));
            egui::Panel::left("nav_rail")
                .resizable(true)
                .default_size(crate::nav::RAIL_WIDTH)
                .size_range(140.0..=320.0)
                .show(ui, |ui| {
                    let has_project = self.current_project.is_some();
                    let enabled = |t: TabId| !t.requires_project() || has_project;
                    if let Some(id) = crate::nav::show(ui, self.active, enabled) {
                        self.go(id);
                    }
                });
        }
        egui::CentralPanel::default().show(ui, |ui| {
            if ready { self.page_ui(ui) } else { self.backend_page(ui) }
        });
        self.settings.layout = self.tabs.history.layout;
        self.dialog_ui(&egui_ctx);
        self.toasts.show(&egui_ctx);
    }
}

impl eframe::App for BlackwireApp {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        self.frame(ui);
    }

    fn on_exit(&mut self) {
        let sub = match (self.active, self.proxy_sub) {
            (TabId::Proxy, ProxySub::Intercept) => TabId::Interceptor,
            (TabId::Proxy, ProxySub::WebSocket) => TabId::WebSocket,
            (TabId::Proxy, ProxySub::Console) => TabId::Console,
            (active, _) => active,
        };
        self.settings.last_tool = sub.key().into();
        if let Err(e) = self.settings.save() {
            eprintln!("settings: {e}");
        }
        // Una sesión MCP viva sigue usando el backend: no se lo quitamos.
        if mcp_owns_backend() {
            eprintln!("{}", t("Backend kept running for the MCP session"));
        } else {
            self.runtime.stop();
        }
    }
}

fn backend_responds() -> bool {
    let Ok(rt) = tokio::runtime::Builder::new_current_thread().enable_all().build()
    else {
        return false;
    };
    let api = ApiClient::with_timeout(crate::api::base_url(), Duration::from_secs(3));
    rt.block_on(api.get::<Value>("/api/proxy/status")).is_ok()
}

fn activity_text(v: &Value) -> String {
    let lines: Vec<String> = v["activity"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|e| {
            let mark = if e["ok"] == true { "ok " } else { "ERR" };
            let tool = e["tool"].as_str().unwrap_or("?");
            format!("[{mark}] {tool}: {}", e["summary"].as_str().unwrap_or_default())
        })
        .collect();
    if lines.is_empty() {
        t("No MCP tool calls recorded yet.").into()
    } else {
        lines.join("\n")
    }
}

/// Config del cliente MCP: este mismo binario con `--mcp`.
fn mcp_client_config() -> String {
    let exe = std::env::current_exe()
        .map_or_else(|_| "blackwire-desktop".into(), |p| p.display().to_string());
    let config = json!({ "mcpServers": { "blackwire": {
        "command": exe,
        "args": ["--mcp"],
        "env": { "BLACKWIRE_BASE_URL": crate::api::base_url() },
    }}});
    serde_json::to_string_pretty(&config).unwrap_or_default()
}

/// Prueba de humo sin ventana ni backend: dibuja todas las páginas y diálogos.
pub fn selftest() {
    let ctx = egui::Context::default();
    let mut app = BlackwireApp::build(&ctx, Settings::default());
    let frame = |app: &mut BlackwireApp| {
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(1280.0, 800.0),
            )),
            ..Default::default()
        };
        ctx.run_ui(input, |ui| app.frame(ui)).drop_without_applying_deltas();
    };
    frame(&mut app);
    app.state = BackendState::Ready;
    app.current_project = Some("selftest".into());
    for (lang, _) in crate::i18n::LANGUAGES {
        crate::i18n::set_language(lang);
        for id in TabId::ALL {
            app.go(*id);
            frame(&mut app);
            frame(&mut app);
        }
    }
    for dialog in Dialog::samples() {
        app.dialog = Some(dialog);
        frame(&mut app);
    }
    crate::i18n::set_language("en");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_page_and_dialog_renders() {
        selftest();
    }

    /// Con la ventana al ancho mínimo, la barra de estado no se sale por la
    /// izquierda y el nombre del proyecto se lee entero.
    #[test]
    fn the_statusbar_fits_a_narrow_window() {
        for width in [900.0, 960.0, 1280.0, 1920.0] {
            let ctx = egui::Context::default();
            let mut app = BlackwireApp::build(&ctx, Settings::default());
            app.state = BackendState::Ready;
            app.current_project = Some("cliente_portal_web".into());
            let mut texts = Vec::new();
            for _ in 0..4 {
                let size = egui::vec2(width, 700.0);
                let input = egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, size)),
                    ..Default::default()
                };
                let mut out = ctx.run_ui(input, |ui| app.frame(ui));
                texts.clear();
                for s in std::mem::take(&mut out.shapes) {
                    if let egui::Shape::Text(t) = s.shape {
                        let elided = t.galley.elided;
                        texts.push((t.galley.text().to_string(), t.pos, elided));
                    }
                }
                out.drop_without_applying_deltas();
            }
            let find = |needle: &str| {
                texts.iter().find(|t| t.0.contains(needle)).unwrap_or_else(|| {
                    panic!("falta {needle} a {width}")
                })
            };
            let project = find("cliente_portal_web");
            assert!(project.1.x >= 0.0 && !project.2, "a {width}: {project:?}");
            for label in ["proxy: ", "MCP: ", "live: "] {
                assert!(find(label).1.x >= 0.0, "{label} a {width}");
            }
            // Una fila si cabe; dos si no.
            let same_row = (project.1.y - find("proxy: ").1.y).abs() < 8.0;
            assert_eq!(same_row, width >= 1280.0, "filas a {width}");
        }
    }

    /// Los atajos funcionan aunque un campo de texto tenga el foco, y la tecla
    /// no llega al campo.
    #[test]
    fn shortcuts_work_while_typing() {
        let ctx = egui::Context::default();
        let mut app = BlackwireApp::build(&ctx, Settings::default());
        app.state = BackendState::Ready;
        app.current_project = Some("p".into());
        app.project_known = true;
        // Pulsar y soltar llega en un solo frame, como con teclas rápidas.
        let press = |app: &mut BlackwireApp, mut events: Vec<egui::Event>, m| {
            events.insert(0, egui::Event::ModifiersChanged(m));
            events.push(egui::Event::ModifiersChanged(egui::Modifiers::NONE));
            let input = egui::RawInput { events, ..Default::default() };
            ctx.run_ui(input, |ui| app.frame(ui)).drop_without_applying_deltas();
        };
        let key = |key, modifiers| egui::Event::Key {
            key,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers,
        };
        let ctrl = egui::Modifiers::CTRL | egui::Modifiers::COMMAND;
        press(&mut app, vec![], egui::Modifiers::NONE);
        press(&mut app, vec![key(egui::Key::L, ctrl)], ctrl);
        press(&mut app, vec![], egui::Modifiers::NONE);
        assert!(app.active == TabId::Proxy);
        assert!(ctx.memory(|m| m.focused().is_some()), "Ctrl+L enfoca el filtro");
        press(&mut app, vec![key(egui::Key::K, ctrl)], ctrl);
        assert!(matches!(app.dialog, Some(Dialog::Palette { .. })));
        let type_in = vec![egui::Event::Text("layout".into())];
        press(&mut app, type_in, egui::Modifiers::NONE);
        press(&mut app, vec![], egui::Modifiers::NONE);
        match &app.dialog {
            Some(Dialog::Palette { query, .. }) => assert_eq!(query, "layout"),
            _ => panic!("la paleta debe seguir abierta"),
        }
        app.dialog = None;
        press(&mut app, vec![egui::Event::Copy], ctrl | egui::Modifiers::SHIFT);
        assert!(app.active == TabId::Compare, "Ctrl+Shift+C llega como Copy");
    }

    #[test]
    fn every_command_is_implemented() {
        let ctx = egui::Context::default();
        let mut app = BlackwireApp::build(&ctx, Settings::default());
        app.current_project = Some("p".into());
        for cmd in crate::commands::COMMANDS {
            // Abre un navegador de verdad.
            if cmd.id != "open_browser" {
                app.run_command(cmd.id, &ctx);
            }
        }
    }

    #[test]
    fn activity_lines() {
        assert!(!activity_text(&json!({"activity": []})).is_empty());
        let v = json!({"activity": [
            {"ok": true, "tool": "a", "summary": "x"},
            {"ok": false, "tool": "b"},
        ]});
        assert_eq!(activity_text(&v), "[ok ] a: x\n[ERR] b: ");
    }

    #[test]
    fn client_config_runs_this_binary_as_mcp() {
        let v: Value = serde_json::from_str(&mcp_client_config()).unwrap();
        assert_eq!(v["mcpServers"]["blackwire"]["args"][0], "--mcp");
    }
}
