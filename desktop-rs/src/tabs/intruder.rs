//! Tab Intruder: fuzzing de requests con posiciones `§...§`, generadores de
//! payloads, pool de concurrencia y tabla de resultados en vivo.
//! La ejecución corre en `crate::runners::intruder` (thread async del bridge).

use std::cmp::Ordering;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::{Receiver, TryRecvError, channel};
use std::time::{Duration, Instant};

use egui::RichText;
use egui_extras::{Column, TableBuilder};
use serde_json::{Map, Value, json};
use tokio::sync::watch;

use crate::api::{ApiClient, ApiError};
use crate::bridge::{UiCommand, UiEvent, fetch};
use crate::ctx::{AppCtx, TabAction};
use crate::models::{IntruderAttack, IntruderAttackMeta};
use crate::rawhttp;
use crate::runners::intruder::{
    self as runner, Attack, AttackType, IntruderResult, MAX_BRUTEFORCE_LEN, MAX_PAD,
    PayloadConfig, PoolConfig,
};
use crate::runners::grep::{self, Analysis, Grep, GrepConfig, patterns};
use crate::widgets::{Axis, BodyView, split};

use super::Tab;
use super::collections::{
    Call, Notice, Rx, confirm, method_edit, prompt, show_notice, take, take_done,
};

/// Una lista mayor se resume en vez de editarse: el editor maqueta todo el
/// texto y congelaría la ventana.
const EDITABLE_LIST: usize = 200_000;
/// Posiciones que se aceptan al leer un ataque guardado.
const MAX_POSITIONS: usize = 1000;

#[derive(PartialEq, Eq, Clone, Copy)]
enum SubTab {
    Positions,
    Payloads,
    Grep,
    Pool,
    Results,
}

/// Columnas de la tabla de resultados.
#[derive(Debug, PartialEq, Eq, Clone, Copy)]
enum Col {
    Num,
    Payload,
    Status,
    Length,
    Time,
    Anomaly,
    /// Patrón de coincidencia, por posición.
    Match(usize),
    Extract(usize),
    Error,
}

/// Columnas visibles `(columna, título, ancho)`; ancho 0 = el resto.
fn columns(grep: &GrepConfig) -> Vec<(Col, String, f32)> {
    let mut out = vec![
        (Col::Num, "#".into(), 60.0),
        (Col::Payload, "Payload".into(), 220.0),
        (Col::Status, "Status".into(), 60.0),
        (Col::Length, "Longitud".into(), 80.0),
        (Col::Time, "Tiempo (ms)".into(), 90.0),
        (Col::Anomaly, "Anomalía".into(), 170.0),
    ];
    let extra = |text: &str, col: fn(usize) -> Col, width: f32| -> Vec<_> {
        let names = patterns(text).into_iter().enumerate();
        names.map(|(i, p)| (col(i), p.to_string(), width)).collect()
    };
    out.extend(extra(&grep.matches, Col::Match, 90.0));
    out.extend(extra(&grep.extracts, Col::Extract, 130.0));
    out.push((Col::Error, "Error".into(), 0.0));
    out
}

/// Resultados con su análisis; todo va alineado por índice.
#[derive(Clone, Copy)]
struct Rows<'a> {
    results: &'a [Arc<IntruderResult>],
    analysis: &'a [Analysis],
    anomalies: &'a [Option<String>],
}

impl Rows<'_> {
    fn anomaly(&self, i: usize) -> &str {
        self.anomalies.get(i).and_then(Option::as_deref).unwrap_or_default()
    }

    fn matched(&self, i: usize, n: usize) -> bool {
        self.analysis.get(i).is_some_and(|a| a.matches.get(n) == Some(&true))
    }

    fn extract(&self, i: usize, n: usize) -> &str {
        self.analysis.get(i).and_then(|a| a.extracts.get(n)).map_or("", String::as_str)
    }

    fn compare(&self, i: usize, j: usize, column: Col) -> Ordering {
        let (a, b) = (&self.results[i], &self.results[j]);
        match column {
            Col::Num => a.num.cmp(&b.num),
            Col::Payload => a.payload.cmp(&b.payload),
            Col::Status => a.status.cmp(&b.status),
            Col::Length => a.length.cmp(&b.length),
            Col::Time => a.time.cmp(&b.time),
            Col::Anomaly => self.anomaly(i).cmp(self.anomaly(j)),
            Col::Match(n) => self.matched(i, n).cmp(&self.matched(j, n)),
            Col::Extract(n) => self.extract(i, n).cmp(self.extract(j, n)),
            Col::Error => a.error.cmp(&b.error),
        }
    }

    fn view(&self, filter: &str, only_odd: bool, (column, up): (Col, bool)) -> Vec<usize> {
        let filter = filter.to_lowercase();
        let matches = |i: usize| {
            let r = &self.results[i];
            let has = |text: &str| text.to_lowercase().contains(&filter);
            let extracts = self.analysis.get(i).map(|a| a.extracts.as_slice());
            (!only_odd || !self.anomaly(i).is_empty())
                && (filter.is_empty()
                    || has(&r.payload)
                    || has(&r.status.to_string())
                    || has(&r.error)
                    || extracts.unwrap_or_default().iter().any(|e| has(e)))
        };
        let mut view: Vec<usize> =
            (0..self.results.len()).filter(|&i| matches(i)).collect();
        view.sort_by(|&a, &b| {
            let order = self.compare(a, b, column);
            if up { order } else { order.reverse() }
        });
        view
    }

    fn cell(&self, i: usize, column: Col) -> RichText {
        let theme = crate::theme::current();
        let r = &self.results[i];
        let number = |n: i64| {
            let text = if n > 0 { n.to_string() } else { "-".into() };
            RichText::new(text).monospace()
        };
        match column {
            Col::Num => RichText::new(r.num.to_string()).weak(),
            Col::Payload => RichText::new(&r.payload).monospace(),
            Col::Status => {
                number(r.status).color(crate::theme::status_color(r.status))
            }
            Col::Length => number(r.length),
            Col::Time => number(r.time),
            Col::Anomaly => RichText::new(self.anomaly(i)).color(theme.orange),
            Col::Match(n) => {
                let mark = if self.matched(i, n) { "✔" } else { "" };
                RichText::new(mark).color(theme.green)
            }
            Col::Extract(n) => RichText::new(self.extract(i, n)).monospace(),
            Col::Error => RichText::new(&r.error).color(theme.red),
        }
    }
}

#[derive(Debug, PartialEq, Eq, Clone, Copy)]
enum Editor {
    Url,
    Headers,
    Body,
}

/// Ataque en marcha. Soltarlo lo detiene.
struct Run {
    cancel: watch::Sender<bool>,
    rx: Receiver<(IntruderResult, Analysis)>,
    stopping: bool,
}

/// Ataque guardado, con los resultados ya interpretados.
struct Loaded {
    attack: IntruderAttack,
    results: Vec<Arc<IntruderResult>>,
    grep: GrepConfig,
    analysis: Vec<Analysis>,
}

/// Operación sobre los ataques guardados.
#[derive(Debug, Clone, PartialEq)]
enum Op {
    /// Nombre y revisión del formulario que se guardó.
    Save(String, u64),
    Update,
    Rename,
    Delete(i64),
}

enum Dialog {
    None,
    Rename(i64, String),
    Delete(i64, String),
}

/// Request y response del resultado seleccionado, ya formateados.
struct Detail {
    index: usize,
    request: String,
    response: String,
}

#[derive(Clone, Copy)]
struct Layout {
    sidebar: f32,
    editors: f32,
    table: f32,
    messages: f32,
}

const LAYOUT: Layout =
    Layout { sidebar: 0.2, editors: 0.45, table: 0.55, messages: 0.5 };

pub struct IntruderTab {
    sub_tab: SubTab,
    layout: Layout,
    project: Option<Option<String>>,

    attacks: Vec<IntruderAttackMeta>,
    attacks_rx: Option<Rx<Vec<IntruderAttackMeta>>>,
    sel_attack: Option<i64>,
    load_rx: Option<Receiver<Result<Loaded, String>>>,
    ops: Vec<(Op, Rx<Value>)>,

    /// Cambia cuando el formulario pasa a ser otro ataque.
    revision: u64,
    attack_type: AttackType,
    method: String,
    url: String,
    headers: String,
    body: String,
    /// Última selección en un editor, en caracteres.
    selection: Option<(Editor, usize, usize)>,

    payloads: Vec<PayloadConfig>,
    sel_payload: usize,
    /// Cantidad de payloads de las listas grandes, por posición.
    big_counts: HashMap<usize, usize>,
    wordlist_rx: Option<(usize, Option<Rx<(String, bool)>>)>,
    pool: PoolConfig,
    grep: GrepConfig,

    run: Option<Run>,
    results: Vec<Arc<IntruderResult>>,
    analysis: Vec<Analysis>,
    /// Patrones con los que se calculó `analysis`.
    applied: GrepConfig,
    analysis_rx: Option<Receiver<(GrepConfig, Vec<Analysis>)>>,
    anomalies: Vec<Option<String>>,
    only_odd: bool,
    total: usize,
    started: Option<Instant>,
    /// Duración del último ataque, una vez terminado.
    took: Option<Duration>,

    filter: String,
    sort: (Col, bool),
    /// Índices de `results` visibles, ya filtrados y ordenados.
    view: Vec<usize>,
    /// Cuántos resultados había al calcular la vista.
    view_len: usize,
    view_dirty: bool,
    /// Cuándo se recalculó la vista y cuánto tardó.
    view_built: Option<(Instant, Duration)>,
    selected: Option<usize>,
    detail: Option<Detail>,
    req_view: BodyView,
    resp_view: BodyView,

    dialog: Dialog,
    notice: Notice,
}

impl IntruderTab {
    pub fn new() -> Self {
        Self {
            sub_tab: SubTab::Positions,
            layout: LAYOUT,
            project: None,
            attacks: Vec::new(),
            attacks_rx: None,
            sel_attack: None,
            load_rx: None,
            ops: Vec::new(),
            revision: 0,
            attack_type: AttackType::Targeted,
            method: "GET".into(),
            url: String::new(),
            headers: String::new(),
            body: String::new(),
            selection: None,
            payloads: Vec::new(),
            sel_payload: 0,
            big_counts: HashMap::new(),
            wordlist_rx: None,
            pool: PoolConfig::default(),
            grep: GrepConfig::default(),
            run: None,
            results: Vec::new(),
            analysis: Vec::new(),
            applied: GrepConfig::default(),
            analysis_rx: None,
            anomalies: Vec::new(),
            only_odd: false,
            total: 0,
            started: None,
            took: None,
            filter: String::new(),
            sort: (Col::Num, true),
            view: Vec::new(),
            view_len: 0,
            view_dirty: true,
            view_built: None,
            selected: None,
            detail: None,
            req_view: BodyView::new(),
            resp_view: BodyView::new(),
            dialog: Dialog::None,
            notice: None,
        }
    }

    fn say(&mut self, message: impl Into<String>) {
        self.notice = Some((message.into(), false));
    }

    fn error(&mut self, message: impl Into<String>) {
        self.notice = Some((message.into(), true));
    }

    // --- Ataques guardados ---

    fn refresh_attacks(&mut self, ctx: &AppCtx) {
        let (tx, rx) = channel();
        self.attacks_rx = Some(rx);
        fetch(&ctx.cmd, tx, |api| {
            Box::pin(async move { api.get("/api/intruder/attacks").await })
        });
    }

    fn load_attack(&mut self, ctx: &AppCtx, id: i64) {
        let (tx, rx) = channel();
        self.load_rx = Some(rx);
        // No usa `fetch`: los resultados se interpretan fuera del hilo de la UI.
        let _ = ctx.cmd.send(UiCommand::Run(Box::new(move |api, sink| {
            Box::pin(async move {
                let path = format!("/api/intruder/attacks/{id}");
                let res = api.get::<IntruderAttack>(&path).await;
                let _ = tx.send(res.map(Loaded::from).map_err(|e| e.to_string()));
                sink.send(UiEvent::Repaint);
            })
        })));
    }

    fn change<F>(&mut self, ctx: &AppCtx, op: Op, req: F)
    where
        F: FnOnce(ApiClient) -> Call + Send + 'static,
    {
        let (tx, rx) = channel();
        self.ops.push((op, rx));
        fetch(&ctx.cmd, tx, req);
    }

    fn save_attack(&mut self, ctx: &AppCtx) {
        let time = chrono::Local::now().format("%H:%M:%S").to_string();
        let name = auto_name(&self.method, &self.url, &time);
        let (config, results) = (self.config(), self.results.clone());
        self.change(ctx, Op::Save(name.clone(), self.revision), move |api| {
            Box::pin(async move {
                let body = json!({
                    "name": name,
                    "config": config,
                    "results": results_json(&results),
                    "total": results.len(),
                });
                api.post("/api/intruder/attacks", &body).await
            })
        });
    }

    fn update_attack(&mut self, ctx: &AppCtx, id: i64) {
        let (config, results) = (self.config(), self.results.clone());
        self.change(ctx, Op::Update, move |api| {
            Box::pin(async move {
                let body = json!({
                    "config": config,
                    "results": results_json(&results),
                });
                api.put(&format!("/api/intruder/attacks/{id}"), &body).await
            })
        });
    }

    fn on_op(&mut self, op: Op, res: Result<Value, String>) {
        let value = match res {
            Ok(v) => v,
            Err(e) => return self.error(e),
        };
        match op {
            Op::Save(name, revision) => {
                // Si entretanto se cargó otra cosa, este ya no es el abierto.
                if revision == self.revision {
                    self.sel_attack = value["id"].as_i64();
                }
                self.say(format!("Ataque guardado: {name}"));
            }
            Op::Update => self.say("Ataque actualizado"),
            Op::Rename => self.say("Ataque renombrado"),
            Op::Delete(id) => {
                if self.sel_attack == Some(id) {
                    self.sel_attack = None;
                }
                self.say("Ataque eliminado");
            }
        }
    }

    /// Configuración con las claves que guardan los demás clientes.
    fn config(&self) -> Value {
        let payloads: Map<String, Value> = self
            .payloads
            .iter()
            .enumerate()
            .map(|(i, c)| (i.to_string(), serde_json::to_value(c).unwrap_or_default()))
            .collect();
        json!({
            "method": self.method,
            "url": self.url,
            "headers": self.headers,
            "body": self.body,
            "attackType": self.attack_type.id(),
            "payloads": payloads,
            "concurrency": self.pool.concurrency,
            "delay": self.pool.delay_ms,
            "randomDelay": self.pool.random_delay,
            "delayMin": self.pool.delay_min_ms,
            "delayMax": self.pool.delay_max_ms,
            "timeout": self.pool.timeout_secs,
            "maxRetries": self.pool.max_retries,
            "followRedirects": self.pool.follow_redirects,
            "record": self.pool.record,
            "grep": self.grep,
        })
    }

    fn apply_load(&mut self, loaded: Loaded) {
        let Loaded { attack, results, grep, analysis } = loaded;
        let c = &attack.config;
        let get = |key: &str| c[key].as_str().unwrap_or_default().to_string();
        self.clear_results();
        self.new_form();
        self.sel_attack = Some(attack.id);
        self.method = c["method"].as_str().unwrap_or("GET").to_string();
        self.url = get("url");
        self.headers = get("headers");
        self.body = get("body");
        self.attack_type = AttackType::from_id(&get("attackType"));
        self.payloads = payloads_from_json(&c["payloads"]);
        self.pool = pool_from_json(c);
        let n = results.len();
        self.total = n.max(usize::try_from(attack.total).unwrap_or(0));
        self.results = results;
        self.analysis = analysis;
        self.applied = grep.clone();
        self.grep = grep;
        if n > 0 {
            self.sub_tab = SubTab::Results;
        }
        self.say(format!("Ataque '{}' cargado — {n} resultados", attack.name));
    }

    /// El formulario pasa a ser otro ataque: lo que esté por llegar del
    /// anterior ya no le corresponde.
    fn new_form(&mut self) {
        self.revision += 1;
        self.sel_attack = None;
        self.load_rx = None;
        self.wordlist_rx = None;
        self.selection = None;
        self.big_counts.clear();
        self.sel_payload = 0;
    }

    /// Vacía los resultados y detiene el ataque que los estuviera generando.
    fn clear_results(&mut self) {
        self.run = None;
        self.results.clear();
        self.analysis.clear();
        self.analysis_rx = None;
        self.anomalies.clear();
        self.total = 0;
        self.started = None;
        self.took = None;
        self.view.clear();
        self.view_dirty = true;
        self.selected = None;
        self.detail = None;
    }

    fn reset(&mut self) {
        self.clear_results();
        self.new_form();
        self.method = "GET".into();
        self.url.clear();
        self.headers.clear();
        self.body.clear();
        self.payloads.clear();
        self.grep = GrepConfig::default();
        self.attack_type = AttackType::Targeted;
        self.sub_tab = SubTab::Positions;
    }

    // --- Ejecución ---

    fn positions(&self) -> Vec<runner::Position> {
        runner::parse_positions(&self.url, &self.headers, &self.body)
    }

    /// Payloads de cada posición. Las listas grandes no se pueden editar, así
    /// que se cuentan una sola vez.
    fn counts(&mut self, positions: usize) -> Vec<usize> {
        let (payloads, big) = (&self.payloads, &mut self.big_counts);
        let count = |i: usize| match payloads.get(i) {
            Some(c) if c.items.len() > EDITABLE_LIST && is_list(c) => {
                *big.entry(i).or_insert_with(|| c.count())
            }
            Some(c) => c.count(),
            None => 0,
        };
        (0..positions).map(count).collect()
    }

    fn start(&mut self, ctx: &AppCtx) {
        let positions = self.positions().len();
        if positions == 0 {
            return self.error("No hay posiciones § definidas");
        }
        let counts = self.counts(positions);
        let total = runner::compute_total(self.attack_type, &counts);
        if total == 0 {
            return self.error("No hay combinaciones de payloads para ejecutar");
        }
        self.clear_results();
        self.total = total;
        self.started = Some(Instant::now());
        self.sub_tab = SubTab::Results;

        let attack = Attack {
            kind: self.attack_type,
            method: self.method.clone(),
            url: self.url.clone(),
            headers: self.headers.clone(),
            body: self.body.clone(),
            payloads: self.payloads.iter().take(positions).cloned().collect(),
            pool: self.pool.clone(),
            grep: self.grep.clone(),
        };
        self.applied = self.grep.clone();
        let (cancel, stop) = watch::channel(false);
        let (tx, rx) = channel();
        self.run = Some(Run { cancel, rx, stopping: false });
        let _ = ctx.cmd.send(UiCommand::Run(Box::new(move |api, sink| {
            Box::pin(async move {
                runner::run_attack(api, attack, stop, tx).await;
                sink.send(UiEvent::Repaint);
            })
        })));
        self.say(format!("Ataque iniciado: {total} requests"));
    }

    /// La primera vez espera a los requests en curso; la segunda los abandona.
    fn stop(&mut self) {
        match &mut self.run {
            Some(run) if !run.stopping => {
                run.stopping = true;
                let _ = run.cancel.send(true);
            }
            _ => self.finish(),
        }
    }

    fn finish(&mut self) {
        self.run = None;
        self.took = self.started.map(|t| t.elapsed());
        self.view_dirty = true;
        self.say(format!("Ataque terminado: {} resultados", self.results.len()));
    }

    fn drain_run(&mut self, ctx: &AppCtx) {
        let Some(run) = &self.run else { return };
        loop {
            match run.rx.try_recv() {
                Ok((r, analysis)) => {
                    self.results.push(Arc::new(r));
                    self.analysis.push(analysis);
                }
                Err(TryRecvError::Empty) => return,
                Err(TryRecvError::Disconnected) => break,
            }
        }
        self.finish();
        ctx.notify(format!("Ataque terminado: {} resultados", self.results.len()));
    }

    fn drain(&mut self, ctx: &AppCtx) {
        match take(&mut self.attacks_rx) {
            Some(Ok(list)) => self.attacks = list,
            Some(Err(e)) => self.error(e),
            None => {}
        }
        match take(&mut self.load_rx) {
            Some(Ok(loaded)) => self.apply_load(loaded),
            Some(Err(e)) => self.error(format!("No se pudo cargar el ataque: {e}")),
            None => {}
        }
        let done = take_done(&mut self.ops);
        if !done.is_empty() {
            self.refresh_attacks(ctx);
        }
        for (op, res) in done {
            self.on_op(op, res);
        }
        if let Some((index, rx)) = &mut self.wordlist_rx {
            let index = *index;
            let res = take(rx);
            if rx.is_none() {
                self.wordlist_rx = None;
            }
            match res {
                Some(Ok((text, lossy))) => self.add_words(index, &text, lossy),
                Some(Err(e)) => self.error(e),
                None => {}
            }
        }
        if let Some((applied, analysis)) = take(&mut self.analysis_rx) {
            self.applied = applied;
            self.analysis = analysis;
            self.view_dirty = true;
        }
        self.drain_run(ctx);
    }

    /// Recalcula las columnas de los resultados ya recibidos con los patrones
    /// actuales, fuera del hilo de la UI.
    fn reanalyze(&mut self, ctx: &AppCtx) {
        let (config, results) = (self.grep.clone(), self.results.clone());
        let (tx, rx) = channel();
        self.analysis_rx = Some(rx);
        let _ = ctx.cmd.send(UiCommand::Run(Box::new(move |_, sink| {
            Box::pin(async move {
                let work = move || {
                    let analysis = Grep::new(&config).analyze_all(&results);
                    let _ = tx.send((config, analysis));
                };
                let _ = tokio::task::spawn_blocking(work).await;
                sink.send(UiEvent::Repaint);
            })
        })));
    }

    fn rows(&self) -> Rows<'_> {
        Rows {
            results: &self.results,
            analysis: &self.analysis,
            anomalies: &self.anomalies,
        }
    }

    fn add_words(&mut self, index: usize, text: &str, lossy: bool) {
        let Some(cfg) = self.payloads.get_mut(index) else { return };
        if !cfg.items.is_empty() && !cfg.items.ends_with('\n') {
            cfg.items.push('\n');
        }
        cfg.items.push_str(text);
        self.big_counts.clear();
        if lossy {
            self.error(
                "El archivo no es UTF-8: los bytes no válidos se han sustituido",
            );
        }
    }

    // --- Vista de resultados ---

    /// Recalcula la vista si hace falta. Con el ataque en marcha, sin pasar
    /// del 10 % del tiempo.
    fn refresh_view(&mut self) {
        if !self.view_dirty {
            let recent = self.view_built.is_some_and(|(at, cost)| {
                at.elapsed() < (cost * 10).max(Duration::from_millis(300))
            });
            if recent || self.view_len == self.results.len() {
                return;
            }
        }
        let start = Instant::now();
        let names = patterns(&self.applied.matches);
        self.anomalies = grep::anomalies(&self.results, &self.analysis, &names);
        self.view = self.rows().view(&self.filter, self.only_odd, self.sort);
        self.view_len = self.results.len();
        self.view_dirty = false;
        self.view_built = Some((start, start.elapsed()));
    }

    fn send_to_repeater(&self, ctx: &AppCtx, index: usize) {
        let Some(r) = self.results.get(index) else { return };
        ctx.send_action(TabAction::SendToRepeater {
            method: r.request.method.clone(),
            url: r.request.url.clone(),
            headers_raw: rawhttp::headers_to_lines(&r.request.headers),
            body: r.request.body.clone().unwrap_or_default(),
        });
    }

    fn export(&mut self) {
        if self.results.is_empty() {
            return self.error("No hay resultados que exportar");
        }
        let dialog = rfd::FileDialog::new()
            .set_title("Exportar resultados")
            .add_filter("CSV", &["csv"])
            .add_filter("JSON", &["json"])
            .set_file_name("intruder_results.csv");
        let Some(path) = dialog.save_file() else { return };
        let extra = runner::Extra {
            config: &self.applied,
            analysis: &self.analysis,
            anomalies: &self.anomalies,
        };
        match write_export(&path, &self.results, &extra) {
            Ok(()) => self.say(format!("Resultados exportados a {}", path.display())),
            Err(e) => self.error(format!("No se pudo exportar: {e}")),
        }
    }

    // --- UI: ataques guardados ---

    fn ui_sidebar(&mut self, ui: &mut egui::Ui, ctx: &AppCtx) {
        ui.strong("Ataques guardados");
        let current = self.attacks.iter().find(|a| Some(a.id) == self.sel_attack);
        let current = current.map(|a| (a.id, a.name.clone()));
        ui.horizontal_wrapped(|ui| {
            if ui.button("+ Nuevo").clicked() {
                self.reset();
                self.say("Nuevo ataque");
            }
            let rename =
                ui.add_enabled(current.is_some(), egui::Button::new("Renombrar"));
            let delete =
                ui.add_enabled(current.is_some(), egui::Button::new("Eliminar"));
            if let Some((id, name)) = current {
                if rename.clicked() {
                    self.dialog = Dialog::Rename(id, name);
                } else if delete.clicked() {
                    self.dialog = Dialog::Delete(id, name);
                }
            }
            if ui.button("↻").on_hover_text("Recargar").clicked() {
                self.refresh_attacks(ctx);
            }
            if self.load_rx.is_some() || !self.ops.is_empty() {
                ui.spinner();
            }
        });
        ui.separator();
        let mut load = None;
        egui::ScrollArea::vertical().auto_shrink([false; 2]).show(ui, |ui| {
            for a in &self.attacks {
                let date = a.created_at.get(..10).unwrap_or(&a.created_at);
                let text = format!("{}\n{} resultados · {date}", a.name, a.total);
                if ui.selectable_label(self.sel_attack == Some(a.id), text).clicked() {
                    load = Some(a.id);
                }
            }
            if self.attacks.is_empty() {
                ui.weak("Sin ataques guardados");
            }
        });
        if let Some(id) = load {
            self.load_attack(ctx, id);
        }
    }

    // --- UI: posiciones ---

    fn ui_positions(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            method_edit(ui, &mut self.method);
            let out = egui::TextEdit::singleline(&mut self.url)
                .font(egui::TextStyle::Monospace)
                .hint_text("https://host/path?q=§p§")
                .desired_width(f32::INFINITY)
                .show(ui);
            capture_selection(&out, Editor::Url, &mut self.selection);
        });
        let positions = self.positions();
        ui.horizontal_wrapped(|ui| {
            if ui
                .button("§ Añadir §")
                .on_hover_text("Marca la selección como posición de payload")
                .clicked()
            {
                self.add_marker();
            }
            if ui.button("Limpiar §").clicked() {
                for text in [&mut self.url, &mut self.headers, &mut self.body] {
                    *text = runner::clear_markers(text);
                }
                self.selection = None;
            }
            ui.label("Ataque:");
            egui::ComboBox::from_id_salt("int_attack_type")
                .width(190.0)
                .selected_text(self.attack_type.label())
                .show_ui(ui, |ui| {
                    for t in AttackType::ALL {
                        ui.selectable_value(&mut self.attack_type, t, t.label());
                    }
                })
                .response
                .on_hover_text(self.attack_type.description());
            ui.label(format!("{} posiciones", positions.len()));
        });
        ui.horizontal_wrapped(|ui| {
            for p in positions.iter().take(50) {
                let text =
                    format!("#{}: {} ({})", p.idx + 1, p.name, p.section.label());
                ui.monospace(RichText::new(text).small());
            }
        });
        let mut frac = self.layout.editors;
        let default = LAYOUT.editors;
        split(
            ui,
            "int_edit",
            Axis::Vertical,
            &mut frac,
            default,
            60.0,
            |top, bottom| {
                let hint = "Authorization: Bearer §token§";
                let headers = editor(top, "Headers", hint, &mut self.headers);
                capture_selection(&headers, Editor::Headers, &mut self.selection);
                let hint = r#"{"username":"§user§"}"#;
                let body = editor(bottom, "Body", hint, &mut self.body);
                capture_selection(&body, Editor::Body, &mut self.selection);
            },
        );
        self.layout.editors = frac;
    }

    fn add_marker(&mut self) {
        // Se gasta al usarla: tras insertar, los índices ya no valen.
        let Some((editor, start, end)) = self.selection.take().filter(|s| s.1 < s.2)
        else {
            return self.error("Selecciona texto en URL, headers o body primero");
        };
        let text = match editor {
            Editor::Url => &mut self.url,
            Editor::Headers => &mut self.headers,
            Editor::Body => &mut self.body,
        };
        wrap_with_markers(text, start, end);
    }

    // --- UI: payloads ---

    fn ui_payloads(&mut self, ui: &mut egui::Ui, ctx: &AppCtx) {
        let positions = self.positions();
        if positions.is_empty() {
            ui.weak("Añade marcadores § en la pestaña Posiciones primero");
            return;
        }
        // Las configs sobrantes se conservan: la posición puede volver.
        if self.payloads.len() < positions.len() {
            self.payloads.resize_with(positions.len(), PayloadConfig::default);
        }
        let index = self.sel_payload.min(positions.len() - 1);
        let label = |p: &runner::Position| {
            format!("Posición #{}: §{}§ ({})", p.idx + 1, p.name, p.section.label())
        };
        ui.horizontal(|ui| {
            ui.label("Posición:");
            egui::ComboBox::from_id_salt("int_payload_set")
                .width(300.0)
                .selected_text(label(&positions[index]))
                .show_ui(ui, |ui| {
                    for p in &positions {
                        ui.selectable_value(&mut self.sel_payload, p.idx, label(p));
                    }
                });
        });
        let count = self.counts(positions.len())[index];
        let loading = self.wordlist_rx.is_some();
        let cfg = &mut self.payloads[index];
        let mut list = ListAction::None;
        egui::ScrollArea::vertical().auto_shrink([false; 2]).show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label("Tipo:");
                for (kind, label) in [
                    ("list", "Lista"),
                    ("numbers", "Números"),
                    ("bruteforce", "Fuerza bruta"),
                ] {
                    let on =
                        if kind == "list" { is_list(cfg) } else { cfg.kind == kind };
                    if ui.selectable_label(on, label).clicked() {
                        cfg.kind = kind.into();
                    }
                }
            });
            match cfg.kind.as_str() {
                "numbers" => numbers_form(ui, cfg),
                "bruteforce" => bruteforce_form(ui, cfg),
                _ => list = list_form(ui, cfg, count, loading),
            }
            ui.separator();
            ui.strong("Procesamiento");
            ui.horizontal(|ui| {
                ui.checkbox(&mut cfg.url_encode, "URL-encode");
                ui.checkbox(&mut cfg.base64, "Base64");
            });
            ui.horizontal(|ui| {
                for (label, text) in
                    [("Prefijo:", &mut cfg.prefix), ("Sufijo:", &mut cfg.suffix)]
                {
                    ui.label(label);
                    ui.add(
                        egui::TextEdit::singleline(text)
                            .font(egui::TextStyle::Monospace)
                            .desired_width(160.0),
                    );
                }
            });
            ui.weak(format!("Generará {count} payloads"));
        });
        match list {
            ListAction::None => {}
            ListAction::Clear => {
                self.payloads[index].items.clear();
                self.big_counts.clear();
            }
            ListAction::Load => self.load_wordlist(ctx, index),
        }
    }

    fn load_wordlist(&mut self, ctx: &AppCtx, index: usize) {
        let dialog = rfd::FileDialog::new()
            .add_filter("Todos", &["*"])
            .add_filter("Texto", &["txt", "csv", "lst", "list"]);
        let Some(path) = dialog.pick_file() else { return };
        let (tx, rx) = channel();
        self.wordlist_rx = Some((index, Some(rx)));
        fetch(&ctx.cmd, tx, move |_| {
            Box::pin(async move {
                let read =
                    tokio::task::spawn_blocking(move || read_wordlist(path)).await;
                read.map_err(|e| e.to_string())
                    .and_then(|text| text.map_err(|e| e.to_string()))
                    .map_err(|e| {
                        ApiError::Server(format!("No se pudo leer el archivo: {e}"))
                    })
            })
        });
    }

    // --- UI: análisis ---

    fn ui_grep(&mut self, ui: &mut egui::Ui, ctx: &AppCtx) {
        ui.label(
            "Cada línea añade una columna a los resultados. Son regex sin distinguir \
             mayúsculas, sobre las cabeceras y el body de la respuesta.",
        );
        ui.add_space(6.0);
        let field = |ui: &mut egui::Ui, title: &str, hint: &str, text: &mut String| {
            ui.strong(title);
            ui.add(
                egui::TextEdit::multiline(text)
                    .font(egui::TextStyle::Monospace)
                    .hint_text(hint)
                    .desired_rows(5)
                    .desired_width(f32::INFINITY),
            );
            ui.add_space(6.0);
        };
        let hint = "sql syntax\nroot:x:0:0\nWelcome back";
        field(ui, "Coincidencias (✔ si aparece)", hint, &mut self.grep.matches);
        let hint = "\"role\":\"([^\"]+)\"\n<title>(.*?)</title>";
        let title = "Extraer (primer grupo, o todo lo que coincida)";
        field(ui, title, hint, &mut self.grep.extracts);
        ui.horizontal(|ui| {
            let ready = !self.results.is_empty()
                && self.run.is_none()
                && self.analysis_rx.is_none()
                && self.grep != self.applied;
            let apply = egui::Button::new("Aplicar a los resultados actuales");
            if ui.add_enabled(ready, apply).clicked() {
                self.reanalyze(ctx);
                self.sub_tab = SubTab::Results;
            }
            if self.analysis_rx.is_some() {
                ui.spinner();
            }
        });
        ui.weak(
            "Las anomalías se detectan solas a partir de 5 resultados: comparan estado, \
             longitud (sin el payload reflejado) y tiempo con el resto del ataque.",
        );
    }

    // --- UI: recursos ---

    fn ui_pool(&mut self, ui: &mut egui::Ui) {
        let ms = |ui: &mut egui::Ui, label: &str, value: &mut u64| {
            ui.label(label);
            ui.add(egui::DragValue::new(value).range(0..=60_000));
        };
        let pool = &mut self.pool;
        ui.strong("Ritmo");
        ui.horizontal(|ui| {
            ui.label("Concurrencia:");
            ui.add(egui::Slider::new(&mut pool.concurrency, 1..=50));
        });
        ui.horizontal(|ui| {
            ui.checkbox(&mut pool.random_delay, "Delay aleatorio");
            if pool.random_delay {
                ms(ui, "Mín (ms):", &mut pool.delay_min_ms);
                ms(ui, "Máx (ms):", &mut pool.delay_max_ms);
            } else {
                ms(ui, "Delay entre lotes (ms):", &mut pool.delay_ms);
            }
        });
        ui.separator();
        ui.strong("Conexión");
        ui.horizontal(|ui| {
            ui.label("Timeout por request (s):");
            ui.add(egui::DragValue::new(&mut pool.timeout_secs).range(1..=60))
                .on_hover_text("El backend corta cada request a los 30 s");
            ui.label("Reintentos en error:");
            ui.add(egui::DragValue::new(&mut pool.max_retries).range(0..=10));
        });
        ui.checkbox(&mut pool.follow_redirects, "Seguir redirects");
        ui.checkbox(&mut pool.record, "Guardar en el historial")
            .on_hover_text("Con miles de requests conviene quitarlo: el proyecto crece");
        ui.separator();
        ui.strong("Preview");
        ui.label(self.preview());
    }

    /// Cuántos requests hará el ataque y cuánto tardará, aproximadamente.
    fn preview(&mut self) -> String {
        let positions = self.positions().len();
        if positions == 0 {
            return "No hay posiciones § definidas".into();
        }
        let counts = self.counts(positions);
        let total = runner::compute_total(self.attack_type, &counts);
        let time = short_duration(self.pool.estimate(total));
        let conc = self.pool.clamped_concurrency();
        format!("{total} requests · ~{time} estimado (conc={conc})")
    }

    // --- UI: resultados ---

    fn ui_results(&mut self, ui: &mut egui::Ui, ctx: &AppCtx) {
        self.ui_controls(ui, ctx);
        self.ui_progress(ui);
        self.refresh_view();
        let Layout { mut table, mut messages, .. } = self.layout;
        if self.selected.is_none() {
            self.ui_table(ui, ctx);
        } else {
            let default = LAYOUT.table;
            split(
                ui,
                "int_res",
                Axis::Vertical,
                &mut table,
                default,
                90.0,
                |top, bottom| {
                    self.ui_table(top, ctx);
                    self.ui_detail(bottom, ctx, &mut messages);
                },
            );
        }
        self.layout.table = table;
        self.layout.messages = messages;
        if self.run.is_some() {
            ui.ctx().request_repaint_after(Duration::from_millis(150));
        }
    }

    fn ui_controls(&mut self, ui: &mut egui::Ui, ctx: &AppCtx) {
        let running = self.run.is_some();
        let stopping = self.run.as_ref().is_some_and(|r| r.stopping);
        ui.horizontal_wrapped(|ui| {
            if ui.add_enabled(!running, egui::Button::new("▶ Iniciar ataque")).clicked()
            {
                self.start(ctx);
            }
            let label = if stopping { "■ Abandonar" } else { "■ Detener" };
            let hint = if stopping {
                "No esperar a los requests en curso"
            } else {
                "No lanza más requests y espera a los que están en curso"
            };
            let stop = ui.add_enabled(running, egui::Button::new(label));
            if stop.on_hover_text(hint).clicked() {
                self.stop();
            }
            if ui.add_enabled(!running, egui::Button::new("Limpiar")).clicked() {
                self.clear_results();
            }
            ui.separator();
            if ui.button("Exportar resultados").clicked() {
                self.export();
            }
            if ui
                .button("Guardar ataque")
                .on_hover_text("Guarda el ataque actual (nombre automático)")
                .clicked()
            {
                self.save_attack(ctx);
            }
            if let Some(id) = self.sel_attack {
                if ui
                    .button("Actualizar")
                    .on_hover_text("Sobrescribe el ataque guardado que está abierto")
                    .clicked()
                {
                    self.update_attack(ctx, id);
                }
            }
        });
    }

    fn ui_progress(&mut self, ui: &mut egui::Ui) {
        let done = self.results.len();
        ui.horizontal(|ui| {
            ui.label("Filtro:");
            let filter = egui::TextEdit::singleline(&mut self.filter)
                .hint_text("payload, status, extracto…")
                .desired_width(180.0);
            let mut changed = ui.add(filter).changed();
            let odd = self.anomalies.iter().flatten().count();
            changed |= ui
                .checkbox(&mut self.only_odd, format!("Solo anomalías ({odd})"))
                .on_hover_text(
                    "Estado, longitud o tiempo distintos del resto, o un patrón que \
                     casi nadie cumple",
                )
                .changed();
            self.view_dirty |= changed;
            let elapsed = self.took.or(self.started.map(|t| t.elapsed()));
            if let Some(elapsed) = elapsed {
                let secs = elapsed.as_secs_f64();
                let rate = done as f64 / secs.max(0.001);
                ui.weak(format!("{rate:.1} req/s · {}", short_duration(elapsed)));
            }
            if self.total == 0 {
                let preview = self.preview();
                ui.weak(preview);
                return;
            }
            let bar = egui::ProgressBar::new(done as f32 / self.total as f32)
                .text(format!("{done}/{}", self.total));
            ui.add(bar);
        });
    }

    fn ui_table(&mut self, ui: &mut egui::Ui, ctx: &AppCtx) {
        ui.style_mut().interaction.selectable_labels = false;
        let mut sort = None;
        let mut clicked = None;
        let columns = columns(&self.applied);
        let mut table = TableBuilder::new(ui)
            .id_salt("int_results")
            .striped(true)
            .sense(egui::Sense::click())
            .auto_shrink([false, false])
            .min_scrolled_height(0.0);
        for (_, _, width) in &columns {
            table = table.column(if *width == 0.0 {
                Column::remainder().at_least(80.0).clip(true)
            } else {
                Column::initial(*width).at_least(36.0).resizable(true).clip(true)
            });
        }
        table
            .header(20.0, |mut header| {
                for (col, title, _) in &columns {
                    header.col(|ui| {
                        let arrow = match self.sort {
                            (c, true) if c == *col => " ▲",
                            (c, false) if c == *col => " ▼",
                            _ => "",
                        };
                        let text = RichText::new(format!("{title}{arrow}")).strong();
                        let button = egui::Button::new(text).frame(false).truncate();
                        if ui.add(button).on_hover_text(title).clicked() {
                            sort = Some(*col);
                        }
                    });
                }
            })
            .body(|body| {
                body.rows(18.0, self.view.len(), |mut row| {
                    let index = self.view[row.index()];
                    let Some(r) = self.results.get(index) else { return };
                    row.set_selected(self.selected == Some(index));
                    for (col, ..) in &columns {
                        let cell = self.rows().cell(index, *col);
                        row.col(|ui| {
                            ui.add(egui::Label::new(cell).truncate());
                        });
                    }
                    let resp = row.response();
                    if resp.clicked() || resp.secondary_clicked() {
                        clicked = Some(index);
                    }
                    resp.context_menu(|ui| {
                        if ui.button("Enviar al Repeater").clicked() {
                            self.send_to_repeater(ctx, index);
                            ui.close();
                        }
                        if ui.button("Crear hallazgo…").clicked() {
                            ctx.send_action(finding(r));
                            ui.close();
                        }
                        if ui.button("Copiar payload").clicked() {
                            ctx.send_action(TabAction::CopyText {
                                text: r.payload.clone(),
                                notice: "Payload copiado".into(),
                            });
                            ui.close();
                        }
                    });
                });
            });
        if let Some(column) = sort {
            self.sort = (column, self.sort != (column, true));
            self.view_dirty = true;
        }
        if clicked.is_some() {
            self.selected = clicked;
        }
    }

    fn ui_detail(&mut self, ui: &mut egui::Ui, ctx: &AppCtx, messages: &mut f32) {
        let Some(index) = self.selected else { return };
        if self.detail.as_ref().is_none_or(|d| d.index != index) {
            self.detail = self.results.get(index).map(|r| Detail {
                index,
                request: request_text(r),
                response: response_text(r),
            });
        }
        let Some(num) = self.results.get(index).map(|r| r.num) else { return };
        ui.horizontal(|ui| {
            ui.strong(format!("Resultado #{num}"));
            if ui.button("Enviar al Repeater").clicked() {
                self.send_to_repeater(ctx, index);
            }
            if ui.button("Crear hallazgo…").clicked() {
                if let Some(r) = self.results.get(index) {
                    ctx.send_action(finding(r));
                }
            }
            if ui.button("×").on_hover_text("Cerrar").clicked() {
                self.selected = None;
            }
        });
        let Some(detail) = &self.detail else { return };
        let (req, resp) = (&mut self.req_view, &mut self.resp_view);
        resp.set_url_from(&detail.request);
        let default = LAYOUT.messages;
        split(
            ui,
            "int_msg",
            Axis::Horizontal,
            messages,
            default,
            150.0,
            |left, right| {
                left.push_id("request", |ui| req.show_message(ui, &detail.request));
                right.push_id("response", |ui| resp.show_message(ui, &detail.response));
            },
        );
    }

    fn dialogs(&mut self, egui_ctx: &egui::Context, ctx: &AppCtx) {
        let answer = match &mut self.dialog {
            Dialog::None => return,
            Dialog::Rename(_, name) => {
                prompt(egui_ctx, "Renombrar ataque", "Nuevo nombre:", name)
            }
            Dialog::Delete(_, name) => confirm(
                egui_ctx,
                "Eliminar ataque",
                &format!("¿Eliminar el ataque guardado '{name}'?"),
                "Eliminar",
            ),
        };
        let Some(accepted) = answer else { return };
        let dialog = std::mem::replace(&mut self.dialog, Dialog::None);
        let path = |id: i64| format!("/api/intruder/attacks/{id}");
        match dialog {
            Dialog::Rename(id, name) if accepted => {
                let body = json!({ "name": name.trim() });
                self.change(ctx, Op::Rename, move |api| {
                    Box::pin(async move { api.put(&path(id), &body).await })
                });
            }
            Dialog::Delete(id, _) if accepted => {
                self.change(ctx, Op::Delete(id), move |api| {
                    Box::pin(async move { api.delete(&path(id)).await })
                });
            }
            _ => {}
        }
    }
}

impl From<IntruderAttack> for Loaded {
    fn from(mut attack: IntruderAttack) -> Self {
        let results = std::mem::take(&mut attack.results)
            .iter()
            .enumerate()
            .filter_map(|(i, v)| IntruderResult::from_json(v, i + 1))
            .map(Arc::new)
            .collect::<Vec<_>>();
        let grep: GrepConfig =
            serde_json::from_value(attack.config["grep"].clone()).unwrap_or_default();
        let analysis = Grep::new(&grep).analyze_all(&results);
        Self { attack, results, grep, analysis }
    }
}

fn results_json(results: &[Arc<IntruderResult>]) -> Vec<Value> {
    results.iter().filter_map(|r| serde_json::to_value(&**r).ok()).collect()
}

/// Nombre de un ataque guardado: `MÉTODO host/ruta · HH:MM:SS`.
fn auto_name(method: &str, url: &str, time: &str) -> String {
    let target = url.split_once("://").map_or(url, |(_, rest)| rest);
    let label: String = target.chars().take(46).collect();
    let label = if label.is_empty() { "ataque" } else { &label };
    format!("{method} {label} · {time}")
}

/// Payloads guardados: objeto por posición o lista.
fn payloads_from_json(v: &Value) -> Vec<PayloadConfig> {
    match v {
        Value::Array(list) => list.iter().map(PayloadConfig::from_json).collect(),
        Value::Object(map) => {
            let mut out = Vec::new();
            for (key, cfg) in map {
                let index = key.parse::<usize>().ok().filter(|i| *i < MAX_POSITIONS);
                let Some(index) = index else { continue };
                if out.len() <= index {
                    out.resize_with(index + 1, PayloadConfig::default);
                }
                out[index] = PayloadConfig::from_json(cfg);
            }
            out
        }
        _ => Vec::new(),
    }
}

fn pool_from_json(c: &Value) -> PoolConfig {
    let d = PoolConfig::default();
    let ms = |key: &str, default: u64| c[key].as_u64().unwrap_or(default).min(60_000);
    PoolConfig {
        concurrency: c["concurrency"].as_u64().map_or(d.concurrency, |n| n as usize),
        delay_ms: ms("delay", d.delay_ms),
        random_delay: c["randomDelay"].as_bool().unwrap_or(d.random_delay),
        delay_min_ms: ms("delayMin", d.delay_min_ms),
        delay_max_ms: ms("delayMax", d.delay_max_ms),
        timeout_secs: c["timeout"].as_u64().unwrap_or(d.timeout_secs),
        max_retries: c["maxRetries"]
            .as_u64()
            .map_or(d.max_retries, |n| n.min(10) as u32),
        follow_redirects: c["followRedirects"].as_bool().unwrap_or(d.follow_redirects),
        record: c["record"].as_bool().unwrap_or(d.record),
    }
}

/// Los tipos desconocidos se tratan como lista, igual que al generar.
fn is_list(cfg: &PayloadConfig) -> bool {
    !matches!(cfg.kind.as_str(), "numbers" | "bruteforce")
}

/// Texto del fichero y si hubo que sustituir bytes no válidos.
fn read_wordlist(path: PathBuf) -> std::io::Result<(String, bool)> {
    Ok(match String::from_utf8(std::fs::read(path)?) {
        Ok(text) => (text, false),
        Err(e) => (String::from_utf8_lossy(e.as_bytes()).into_owned(), true),
    })
}

/// CSV, o JSON si la extensión lo pide.
fn write_export(
    path: &Path,
    results: &[Arc<IntruderResult>],
    extra: &runner::Extra,
) -> std::io::Result<()> {
    let json = path.extension().is_some_and(|e| e.eq_ignore_ascii_case("json"));
    let text =
        if json { runner::export_json(results, extra) } else { runner::export_csv(results, extra) };
    std::fs::write(path, text)
}

/// Acción que abre un hallazgo con este resultado como evidencia.
fn finding(r: &IntruderResult) -> TabAction {
    let note = format!("Payload: {}", r.payload);
    TabAction::finding(&r.request.method, &r.request.url, &r.request.headers,
                       r.request.body.as_deref(), &r.response, note)
}

fn request_text(r: &IntruderResult) -> String {
    let headers = rawhttp::headers_to_lines(&r.request.headers);
    let body = r.request.body.as_deref().unwrap_or_default();
    rawhttp::format_request(&r.request.method, &r.request.url, &headers, body)
}

fn response_text(r: &IntruderResult) -> String {
    let body = r.response.body.as_deref().unwrap_or_default();
    if !r.error.is_empty() {
        return format!("Error: {}", r.error);
    }
    if r.response.status_code.is_none() {
        // Guardada como texto por otra versión: se muestra tal cual.
        return body.to_string();
    }
    let headers = rawhttp::headers_to_lines(&r.response.headers);
    rawhttp::format_response(r.response.status_code, &headers, body)
}

fn short_duration(d: Duration) -> String {
    let secs = d.as_secs_f64();
    if secs < 60.0 {
        format!("{secs:.1}s")
    } else if secs < 3600.0 {
        format!("{:.0} min", secs / 60.0)
    } else {
        format!("{:.1} h", secs / 3600.0)
    }
}

/// Lo pedido desde el formulario de lista.
enum ListAction {
    None,
    Load,
    Clear,
}

fn list_form(
    ui: &mut egui::Ui,
    cfg: &mut PayloadConfig,
    count: usize,
    loading: bool,
) -> ListAction {
    let mut action = ListAction::None;
    ui.horizontal(|ui| {
        if ui.add_enabled(!loading, egui::Button::new("Cargar archivo")).clicked() {
            action = ListAction::Load;
        }
        if ui.button("Limpiar").clicked() {
            action = ListAction::Clear;
        }
        if loading {
            ui.spinner();
        }
    });
    if cfg.items.len() > EDITABLE_LIST {
        ui.label(format!("Lista de {count} payloads, demasiado grande para editarla"));
        for line in cfg.items.lines().take(8) {
            ui.add(egui::Label::new(RichText::new(line).monospace().weak()).truncate());
        }
        ui.weak("…");
        return action;
    }
    ui.add(
        egui::TextEdit::multiline(&mut cfg.items)
            .font(egui::TextStyle::Monospace)
            .hint_text("Un payload por línea…")
            .desired_rows(10)
            .desired_width(f32::INFINITY),
    );
    action
}

fn numbers_form(ui: &mut egui::Ui, cfg: &mut PayloadConfig) {
    ui.horizontal_wrapped(|ui| {
        ui.label("Desde:");
        ui.add(egui::DragValue::new(&mut cfg.from));
        ui.label("Hasta:");
        ui.add(egui::DragValue::new(&mut cfg.to));
        ui.label("Paso:");
        ui.add(egui::DragValue::new(&mut cfg.step).range(1..=i64::MAX));
        ui.label("Relleno con ceros (0 = sin):");
        ui.add(egui::DragValue::new(&mut cfg.pad_len).range(0..=MAX_PAD));
    });
}

fn bruteforce_form(ui: &mut egui::Ui, cfg: &mut PayloadConfig) {
    ui.horizontal_wrapped(|ui| {
        ui.label("Charset:");
        ui.add(
            egui::TextEdit::singleline(&mut cfg.charset)
                .font(egui::TextStyle::Monospace)
                .desired_width(240.0),
        );
        ui.label("Longitud mín:");
        ui.add(egui::DragValue::new(&mut cfg.min_len).range(1..=MAX_BRUTEFORCE_LEN));
        ui.label("máx:");
        ui.add(egui::DragValue::new(&mut cfg.max_len).range(1..=MAX_BRUTEFORCE_LEN));
    });
}

type EditOutput = egui::widgets::text_edit::TextEditOutput;

/// Editor multilínea que ocupa toda su zona.
fn editor(ui: &mut egui::Ui, title: &str, hint: &str, text: &mut String) -> EditOutput {
    ui.weak(title);
    egui::ScrollArea::vertical()
        .id_salt(title)
        .auto_shrink([false; 2])
        .show(ui, |ui| {
            let height = ui.available_height();
            egui::TextEdit::multiline(text)
                .font(egui::TextStyle::Monospace)
                .hint_text(hint)
                .desired_width(f32::INFINITY)
                .min_size(egui::vec2(0.0, height))
                .show(ui)
        })
        .inner
}

fn capture_selection(
    out: &EditOutput,
    editor: Editor,
    slot: &mut Option<(Editor, usize, usize)>,
) {
    if !out.response.response.has_focus() {
        return;
    }
    if let Some(range) = out.cursor_range {
        let [a, b] = range.sorted_cursors();
        *slot = Some((editor, a.index.into(), b.index.into()));
    }
}

/// Envuelve en `§...§` un rango de caracteres.
fn wrap_with_markers(s: &mut String, start: usize, end: usize) {
    let byte = |n: usize| s.char_indices().nth(n).map_or(s.len(), |(at, _)| at);
    let (start, end) = (byte(start), byte(end));
    s.insert(end, '§');
    s.insert(start, '§');
}

impl Tab for IntruderTab {
    fn tick(&mut self, ctx: &AppCtx) {
        if self.project.as_ref() != Some(&ctx.current_project) {
            // Lo que llegó antes del primer proyecto (Send to) se conserva.
            if self.project.is_some() {
                self.reset();
                self.ops.clear();
                self.attacks.clear();
                self.notice = None;
            }
            self.project = Some(ctx.current_project.clone());
            if ctx.current_project.is_some() {
                self.refresh_attacks(ctx);
            }
        }
        self.drain(ctx);
    }

    fn on_action(&mut self, action: &TabAction) {
        let TabAction::SendToIntruder { method, url, headers_raw, body } = action
        else {
            return;
        };
        self.new_form();
        self.method = method.clone();
        self.url = url.clone();
        self.headers = headers_raw.clone();
        self.body = body.clone();
        self.sub_tab = SubTab::Positions;
    }

    fn ui(&mut self, ui: &mut egui::Ui, ctx: &AppCtx) {
        let mut sidebar = self.layout.sidebar;
        let default = LAYOUT.sidebar;
        split(
            ui,
            "intruder",
            Axis::Horizontal,
            &mut sidebar,
            default,
            150.0,
            |left, ui| {
                self.ui_sidebar(left, ctx);
                show_notice(ui, &mut self.notice);
                ui.horizontal(|ui| {
                    let results = match self.results.len() {
                        0 => "Resultados".into(),
                        n => format!("Resultados ({n})"),
                    };
                    for (id, label) in [
                        (SubTab::Positions, "Posiciones".to_string()),
                        (SubTab::Payloads, "Payloads".to_string()),
                        (SubTab::Grep, "Análisis".to_string()),
                        (SubTab::Pool, "Recursos".to_string()),
                        (SubTab::Results, results),
                    ] {
                        ui.selectable_value(&mut self.sub_tab, id, label);
                    }
                });
                ui.separator();
                match self.sub_tab {
                    SubTab::Positions => self.ui_positions(ui),
                    SubTab::Payloads => self.ui_payloads(ui, ctx),
                    SubTab::Grep => self.ui_grep(ui, ctx),
                    SubTab::Pool => self.ui_pool(ui),
                    SubTab::Results => self.ui_results(ui, ctx),
                }
            },
        );
        self.layout.sidebar = sidebar;
        self.dialogs(ui.ctx(), ctx);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tabs::collections::render;

    fn result(num: usize, payload: &str, status: i64) -> Arc<IntruderResult> {
        Arc::new(IntruderResult {
            num,
            payload: payload.into(),
            status,
            ..Default::default()
        })
    }

    fn running(tab: &mut IntruderTab) -> watch::Receiver<bool> {
        let (cancel, stop) = watch::channel(false);
        tab.run = Some(Run { cancel, rx: channel().1, stopping: false });
        stop
    }

    fn loaded(config: Value, results: Vec<Value>) -> Loaded {
        let name = "x".into();
        Loaded::from(IntruderAttack {
            id: 9,
            name,
            config,
            results,
            ..Default::default()
        })
    }

    /// Antes el ataque seguía enviando sin forma de pararlo.
    #[test]
    fn loading_an_attack_stops_the_running_one() {
        let mut tab = IntruderTab::new();
        let stop = running(&mut tab);
        tab.apply_load(loaded(json!({"method": "PURGE"}), vec![]));
        assert!(stop.has_changed().is_err(), "el ataque sigue controlado");
        assert!(tab.run.is_none());
        assert_eq!((tab.method.as_str(), tab.sel_attack), ("PURGE", Some(9)));
        // Sin resultados no se salta de pestaña.
        assert!(tab.sub_tab == SubTab::Positions);
    }

    #[test]
    fn stop_waits_first_and_then_abandons() {
        let mut tab = IntruderTab::new();
        let stop = running(&mut tab);
        tab.stop();
        assert!(*stop.borrow() && tab.run.is_some());
        tab.stop();
        assert!(tab.run.is_none());
    }

    #[test]
    fn clearing_results_clears_the_view() {
        let mut tab = IntruderTab::new();
        tab.results = vec![result(1, "a", 200), result(2, "b", 404)];
        tab.refresh_view();
        tab.selected = Some(1);
        tab.clear_results();
        assert!(tab.view.is_empty() && tab.selected.is_none());
    }

    #[test]
    fn view_sorts_and_filters() {
        let rows = [result(2, "b", 404), result(1, "a", 200), result(3, "c", 200)];
        let analysis = ["x", "z", "y"].map(|e| Analysis {
            matches: vec![e == "z"],
            extracts: vec![e.into()],
            net_length: 0,
        });
        let odd = [None, Some("estado 200".into()), None];
        let rows = Rows { results: &rows, analysis: &analysis, anomalies: &odd };
        assert_eq!(rows.view("", false, (Col::Num, true)), [1, 0, 2]);
        assert_eq!(rows.view("", false, (Col::Payload, false)), [2, 0, 1]);
        assert_eq!(rows.view("200", false, (Col::Num, true)), [1, 2]);
        assert_eq!(rows.view("", false, (Col::Extract(0), true)), [0, 2, 1]);
        assert_eq!(rows.view("", false, (Col::Match(0), false))[0], 1);
        assert_eq!(rows.view("y", false, (Col::Num, true)), [2]);
        assert_eq!(rows.view("", true, (Col::Num, true)), [1]);
        // Con el análisis a medias no falla.
        let half = Rows { analysis: &analysis[..1], anomalies: &[], ..rows };
        assert_eq!(half.view("", false, (Col::Extract(4), true)).len(), 3);
    }

    #[test]
    fn a_new_form_forgets_the_saved_attack() {
        let mut tab = IntruderTab::new();
        tab.sel_attack = Some(3);
        let revision = tab.revision;
        tab.on_action(&TabAction::SendToIntruder {
            method: "PROPFIND".into(),
            url: "http://h/%2e%2e/a".into(),
            headers_raw: "A: 1".into(),
            body: String::new(),
        });
        assert_eq!(tab.sel_attack, None);
        assert_eq!((tab.method.as_str(), tab.headers.as_str()), ("PROPFIND", "A: 1"));
        assert_eq!(tab.url, "http://h/%2e%2e/a");
        // La respuesta de un guardado anterior no lo vuelve a seleccionar.
        tab.on_op(Op::Save("n".into(), revision), Ok(json!({"id": 3})));
        assert_eq!(tab.sel_attack, None);
        tab.on_op(Op::Save("n".into(), tab.revision), Ok(json!({"id": 4})));
        assert_eq!(tab.sel_attack, Some(4));
    }

    #[test]
    fn reset_clears_payloads() {
        let mut tab = IntruderTab::new();
        tab.payloads = vec![PayloadConfig { items: "a".into(), ..Default::default() }];
        tab.reset();
        assert!(tab.payloads.is_empty());
    }

    #[test]
    fn markers_need_a_selection_and_use_it_once() {
        let mut tab = IntruderTab::new();
        tab.url = "http://á/id=1".into();
        tab.add_marker();
        assert!(tab.notice.take().is_some_and(|n| n.1));
        tab.selection = Some((Editor::Url, 12, 13));
        tab.add_marker();
        assert_eq!(tab.url, "http://á/id=§1§");
        tab.add_marker();
        assert_eq!(tab.url, "http://á/id=§1§");
    }

    #[test]
    fn config_round_trip() {
        let mut tab = IntruderTab::new();
        tab.method = "PATCH".into();
        tab.url = "http://h/§a§".into();
        tab.payloads =
            vec![PayloadConfig { items: "1\n2".into(), ..Default::default() }];
        tab.pool.concurrency = 7;
        tab.grep.extracts = "te(.)to".into();
        let saved = serde_json::to_string(&tab.config()).unwrap();
        let row = json!({"payload": "1", "status": 200, "response": "texto"});
        let mut other = IntruderTab::new();
        other.apply_load(loaded(serde_json::from_str(&saved).unwrap(), vec![row]));
        assert_eq!(other.config(), tab.config());
        assert_eq!((other.results.len(), other.total), (1, 1));
        assert!(other.sub_tab == SubTab::Results);
        assert_eq!(response_text(&other.results[0]), "texto");
        assert_eq!(other.analysis[0].extracts, ["x"]);
    }

    #[test]
    fn big_lists_are_counted_once() {
        let mut tab = IntruderTab::new();
        let items = "a\n".repeat(EDITABLE_LIST);
        tab.payloads = vec![PayloadConfig { items, ..Default::default() }];
        assert_eq!(tab.counts(2), [EDITABLE_LIST, 0]);
        assert_eq!(tab.big_counts.len(), 1);
        tab.add_words(0, "b\nc", false);
        assert_eq!(tab.counts(1), [EDITABLE_LIST + 2]);
    }

    #[test]
    fn automatic_names() {
        let name = auto_name("GET", "https://h/a?b", "10:00:00");
        assert_eq!(name, "GET h/a?b · 10:00:00");
        assert_eq!(auto_name("GET", "", "1"), "GET ataque · 1");
        assert_eq!(auto_name("GET", &"é".repeat(99), "1").chars().count(), 54);
    }

    #[test]
    fn renders_every_state() {
        let mut tab = IntruderTab::new();
        tab.attacks =
            vec![IntruderAttackMeta::default(), IntruderAttackMeta::default()];
        tab.url = "http://h/§a§/§b§/§c§".into();
        let kind =
            |kind: &str| PayloadConfig { kind: kind.into(), ..Default::default() };
        tab.payloads = vec![kind("list"), kind("numbers"), kind("bruteforce")];
        render(|ui, ctx| tab.ui(ui, ctx));
        tab.sub_tab = SubTab::Payloads;
        for i in 0..3 {
            tab.sel_payload = i;
            render(|ui, ctx| tab.ui(ui, ctx));
        }
        tab.payloads[0].items = "a\n".repeat(EDITABLE_LIST);
        tab.sel_payload = 0;
        render(|ui, ctx| tab.ui(ui, ctx));
        for random in [false, true] {
            tab.sub_tab = SubTab::Pool;
            tab.pool.random_delay = random;
            render(|ui, ctx| tab.ui(ui, ctx));
        }
        tab.sub_tab = SubTab::Grep;
        render(|ui, ctx| tab.ui(ui, ctx));
        tab.sub_tab = SubTab::Results;
        tab.applied = GrepConfig { matches: "a\na".into(), extracts: "a".into() };
        render(|ui, ctx| tab.ui(ui, ctx));
        let _stop = running(&mut tab);
        tab.results = vec![result(1, "a", 200), result(2, "b", 0)];
        tab.total = 5;
        tab.selected = Some(1);
        render(|ui, ctx| tab.ui(ui, ctx));
        for dialog in [Dialog::Rename(1, "x".into()), Dialog::Delete(1, "x".into())] {
            tab.dialog = dialog;
            render(|ui, ctx| tab.ui(ui, ctx));
        }
    }
}
