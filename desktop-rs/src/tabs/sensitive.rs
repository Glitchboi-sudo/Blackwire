//! Tab Sensitive: escanea el historial en busca de datos sensibles (tokens,
//! claves, credenciales) con patrones configurables.

use std::cmp::Ordering as Order;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

use egui::text::{LayoutJob, TextFormat};
use egui::{Color32, FontId, RichText};

use crate::bridge;
use crate::ctx::AppCtx;
use crate::models::RequestDetail;
use crate::rawhttp;
use crate::runners::sensitive::{
    CUSTOM, PatternDef, PatternGroup, ScanConfig, ScanEvent, ScanProgress, Section,
    Sections, SensitiveMatch, Summary, compile, default_patterns, enabled_count,
    filter_indices, spawn_scan,
};
use crate::widgets::{Axis, BodyView, method_label, split};

use super::Tab;
use super::webhook_site::{Sort, directed, sort_header, take};

const COLUMNS: &[&str] =
    &["Patrón", "Categoría", "Coincidencia", "Sección", "Método", "URL", "Entropía"];
/// Con el escaneo en marcha la tabla se rehace como mucho cada tanto.
const REFRESH: Duration = Duration::from_millis(250);
/// Texto que se muestra alrededor de la coincidencia (bytes).
const CONTEXT: usize = 120;

#[derive(PartialEq, Eq, Clone, Copy)]
enum SubTab {
    Logger,
    Options,
}

fn category_color(category: &str) -> Color32 {
    let t = crate::theme::current();
    match category {
        "AWS" | "Amazon" | "Configuration" => t.orange,
        "Google" | "Email" => t.accent,
        "Payment" | "AI/ML" => t.green,
        "Credentials" | "Data Security" => t.red,
        "Communication" | "Source Control" => t.purple,
        "Cloud" | "Webhooks" | "Cloud Storage" => t.cyan,
        "Files" => t.txt3,
        _ => t.txt2,
    }
}

fn compare(a: &SensitiveMatch, b: &SensitiveMatch, column: usize) -> Order {
    match column {
        0 => a.pattern_name.cmp(&b.pattern_name),
        1 => a.category.cmp(&b.category),
        2 => a.matched_text.cmp(&b.matched_text),
        3 => a.section.key().cmp(b.section.key()),
        4 => a.method.cmp(&b.method),
        5 => a.url.cmp(&b.url),
        _ => a.entropy.total_cmp(&b.entropy),
    }
}

/// Fragmento alrededor de la coincidencia: (antes, coincidencia, después).
fn excerpt<'a>(
    text: &'a str,
    m: &SensitiveMatch,
) -> Option<(&'a str, &'a str, &'a str)> {
    let needle = m.matched_text.strip_suffix("...").unwrap_or(&m.matched_text);
    let start = text.find(needle).filter(|_| !needle.is_empty())?;
    let end = start + needle.len();
    let from = text.floor_char_boundary(start.saturating_sub(CONTEXT));
    let to = text.ceil_char_boundary((end + CONTEXT).min(text.len()));
    Some((&text[from..start], &text[start..end], &text[end..to]))
}

/// Coincidencia resaltada en su contexto, en una sola línea.
fn excerpt_job(text: &str, m: &SensitiveMatch) -> Option<LayoutJob> {
    let theme = crate::theme::current();
    let normal = TextFormat::simple(FontId::monospace(12.0), theme.txt3);
    let mark = TextFormat {
        background: theme.orange.gamma_multiply(0.35),
        color: theme.txt,
        ..normal.clone()
    };
    let (before, found, after) = excerpt(text, m)?;
    let mut job = LayoutJob::default();
    for (part, format) in [(before, &normal), (found, &mark), (after, &normal)] {
        job.append(&part.replace(['\r', '\n'], " "), 0.0, format.clone());
    }
    Some(job)
}

/// Request/response del hallazgo ya formateados.
struct Detail {
    request: String,
    response: String,
    excerpt: Option<LayoutJob>,
}

impl Detail {
    fn new(d: &RequestDetail, m: &SensitiveMatch) -> Self {
        let sections = Sections::from_detail(d, 0);
        let body = d.body.as_deref().unwrap_or_default();
        let headers = &sections.req_headers;
        Self {
            request: rawhttp::format_request(&d.method, &d.url, headers, body),
            response: rawhttp::format_response(
                d.response_status,
                &sections.resp_headers,
                &sections.resp_body,
            ),
            excerpt: excerpt_job(sections.get(m.section), m),
        }
    }
}

fn status_text(found: usize, s: &Summary) -> String {
    let state = if s.capped {
        "Escaneo incompleto: demasiados resultados"
    } else if s.cancelled {
        "Escaneo detenido"
    } else {
        "Escaneo completo"
    };
    let mut out = format!("{state} · {found} hallazgos");
    if s.failed > 0 {
        out.push_str(&format!(" · {} requests no se pudieron leer", s.failed));
    }
    if !s.aborted.is_empty() {
        let names = s.aborted.iter().map(String::as_str).collect::<Vec<_>>().join(", ");
        out.push_str(&format!(" · regex demasiado costosas: {names}"));
    }
    out
}

/// Formulario "Agregar patrón".
struct NewPattern {
    group: usize,
    name: String,
    regex: String,
    category: String,
    sections: [bool; 5],
    error: Option<String>,
}

impl NewPattern {
    fn new(group: usize) -> Self {
        Self {
            group,
            name: String::new(),
            regex: String::new(),
            category: String::new(),
            sections: [true; 5],
            error: None,
        }
    }

    fn build(&self) -> Result<PatternDef, String> {
        let (name, regex) = (self.name.trim(), self.regex.trim());
        if name.is_empty() || regex.is_empty() {
            return Err("Completa nombre y regex.".into());
        }
        compile(regex).map_err(|e| format!("regex inválida: {e}"))?;
        let picked = Section::ALL.iter().zip(self.sections).filter(|(_, on)| *on);
        let sections: Vec<Section> = picked.map(|(s, _)| *s).collect();
        if sections.is_empty() {
            return Err("Elige al menos una sección.".into());
        }
        let category = match self.category.trim() {
            "" => "Custom",
            c => c,
        };
        Ok(PatternDef {
            name: name.into(),
            regex: regex.into(),
            category: category.into(),
            sections,
            enabled: true,
        })
    }
}

pub struct SensitiveTab {
    sub_tab: SubTab,

    results: Vec<SensitiveMatch>,
    /// Índices de `results` filtrados y ordenados.
    rows: Vec<usize>,
    dirty: bool,
    refreshed: Instant,
    sort: Sort,
    scan_rx: Option<mpsc::Receiver<ScanEvent>>,
    progress: Arc<ScanProgress>,
    cancel: Arc<AtomicBool>,
    status: Option<String>,
    filter_text: String,
    unique_only: bool,
    entropy_min: f64,

    selected: Option<usize>,
    detail_rx: Option<mpsc::Receiver<Result<RequestDetail, String>>>,
    detail: Option<Detail>,
    detail_error: Option<String>,
    req_view: BodyView,
    resp_view: BodyView,

    groups: Vec<PatternGroup>,
    batch_size: usize,
    max_body_size: usize,
    scope_only: bool,
    adding: Option<NewPattern>,

    project: Option<String>,
    table_frac: f32,
    views_frac: f32,
}

impl SensitiveTab {
    pub fn new() -> Self {
        Self {
            sub_tab: SubTab::Logger,
            results: Vec::new(),
            rows: Vec::new(),
            dirty: false,
            refreshed: Instant::now(),
            sort: None,
            scan_rx: None,
            progress: Arc::default(),
            cancel: Arc::default(),
            status: None,
            filter_text: String::new(),
            unique_only: false,
            entropy_min: 3.5,
            selected: None,
            detail_rx: None,
            detail: None,
            detail_error: None,
            req_view: BodyView::new(),
            resp_view: BodyView::new(),
            groups: default_patterns(),
            batch_size: 8,
            max_body_size: 1024,
            scope_only: true,
            adding: None,
            project: None,
            table_frac: 0.46,
            views_frac: 0.5,
        }
    }

    fn scanning(&self) -> bool {
        self.scan_rx.is_some()
    }

    fn clear_results(&mut self) {
        self.results.clear();
        self.rows.clear();
        self.selected = None;
        self.detail = None;
        self.detail_rx = None;
        self.detail_error = None;
        self.status = None;
    }

    fn start_scan(&mut self, ctx: &AppCtx) {
        self.cancel.store(true, Ordering::Relaxed);
        self.clear_results();
        let config = ScanConfig {
            groups: self.groups.clone(),
            batch_size: self.batch_size,
            max_body_size: self.max_body_size,
            scope_only: self.scope_only,
            entropy_min: self.entropy_min,
        };
        let (rx, progress, cancel) = spawn_scan(&ctx.cmd, config);
        self.scan_rx = Some(rx);
        self.progress = progress;
        self.cancel = cancel;
    }

    fn drain_scan(&mut self) {
        let Some(rx) = &self.scan_rx else { return };
        let end = loop {
            match rx.try_recv() {
                Ok(ScanEvent::Matches(found)) => {
                    self.results.extend(found);
                    self.dirty = true;
                }
                Ok(ScanEvent::Finished(s)) => {
                    break status_text(self.results.len(), &s);
                }
                Ok(ScanEvent::Error(e)) => break format!("Error: {e}"),
                Err(mpsc::TryRecvError::Empty) => return,
                Err(mpsc::TryRecvError::Disconnected) => {
                    break "El escaneo se interrumpió".to_string();
                }
            }
        };
        self.scan_rx = None;
        self.status = Some(end);
    }

    fn drain_detail(&mut self) {
        let Some(result) = take(&mut self.detail_rx) else { return };
        let Some(m) = self.selected.and_then(|i| self.results.get(i)) else { return };
        match result {
            Ok(detail) => self.detail = Some(Detail::new(&detail, m)),
            Err(e) => self.detail_error = Some(e),
        }
    }

    fn select(&mut self, ctx: &AppCtx, index: usize) {
        self.selected = Some(index);
        self.detail = None;
        self.detail_error = None;
        let id = self.results[index].request_id;
        let (tx, rx) = mpsc::channel();
        self.detail_rx = Some(rx);
        bridge::fetch(&ctx.cmd, tx, move |api| {
            let path = format!("/api/v2/requests/{id}/detail?full=true");
            Box::pin(async move { api.get(&path).await })
        });
    }

    fn refresh_rows(&mut self) {
        self.dirty = false;
        self.refreshed = Instant::now();
        let text = self.filter_text.trim();
        self.rows =
            filter_indices(&self.results, text, self.unique_only, self.entropy_min);
        if let Some((column, ascending)) = self.sort {
            let results = &self.results;
            self.rows.sort_by(|&a, &b| {
                directed(compare(&results[a], &results[b], column), ascending)
            });
        }
    }

    fn controls(&mut self, ui: &mut egui::Ui, ctx: &AppCtx) {
        let scanning = self.scanning();
        ui.horizontal_wrapped(|ui| {
            if ui.add_enabled(!scanning, egui::Button::new("▶ Escanear")).clicked() {
                self.start_scan(ctx);
            }
            if ui.add_enabled(scanning, egui::Button::new("■ Detener")).clicked() {
                self.cancel.store(true, Ordering::Relaxed);
            }
            if ui.add_enabled(!scanning, egui::Button::new("Limpiar")).clicked() {
                self.clear_results();
            }
            ui.separator();
            ui.label("Entropía mín:");
            let entropy =
                egui::DragValue::new(&mut self.entropy_min).range(0.0..=8.0).speed(0.1);
            self.dirty |= ui
                .add(entropy.fixed_decimals(1))
                .on_hover_text(
                    "Bajarla después de un escaneo requiere volver a escanear",
                )
                .changed();
            ui.label("Máx tamaño:");
            ui.add(egui::DragValue::new(&mut self.max_body_size).range(0..=1_000_000))
                .on_hover_text("Caracteres del body de la response; 0 = sin límite");
            ui.checkbox(&mut self.scope_only, "Solo scope");
            let filter = egui::TextEdit::singleline(&mut self.filter_text)
                .hint_text("filtrar…")
                .desired_width(200.0);
            self.dirty |= ui.add(filter).changed();
        });
        ui.horizontal_wrapped(|ui| {
            ui.label("Grupos:");
            for group in &mut self.groups {
                if group.key != CUSTOM || !group.patterns.is_empty() {
                    ui.checkbox(&mut group.enabled, group.label);
                }
            }
            ui.separator();
            self.dirty |= ui
                .checkbox(&mut self.unique_only, "Unique")
                .on_hover_text("Omite coincidencias duplicadas (patrón + valor)")
                .changed();
            if ui.button("Patrón custom…").clicked() {
                let group = self.groups.iter().position(|g| g.key == CUSTOM);
                self.adding = group.map(NewPattern::new);
            }
            let custom = self.groups.iter().find(|g| g.key == CUSTOM);
            let custom = custom.map_or(0, |g| g.patterns.len());
            if custom > 0 {
                ui.label(format!("{custom} custom"));
            }
        });
    }

    fn progress_ui(&self, ui: &mut egui::Ui) {
        if self.scanning() {
            let done = self.progress.scanned.load(Ordering::Relaxed);
            let total = self.progress.total.load(Ordering::Relaxed);
            let text = format!("{done}/{total}  ·  {} hallazgos", self.results.len());
            let frac = done as f32 / total.max(1) as f32;
            ui.add(egui::ProgressBar::new(frac).text(text));
        } else if let Some(status) = &self.status {
            ui.weak(status);
        }
        if self.rows.len() != self.results.len() {
            ui.weak(format!("{} / {} mostrados", self.rows.len(), self.results.len()));
        }
    }

    fn ui_logger(&mut self, ui: &mut egui::Ui, ctx: &AppCtx) {
        self.controls(ui, ctx);
        self.progress_ui(ui);
        if self.dirty {
            let wait = REFRESH.saturating_sub(self.refreshed.elapsed());
            if !self.scanning() || wait.is_zero() {
                self.refresh_rows();
            } else {
                ui.ctx().request_repaint_after(wait);
            }
        }
        let (mut table, mut views) = (self.table_frac, self.views_frac);
        split(ui, "detail", Axis::Vertical, &mut table, 0.46, 90.0, |top, bottom| {
            self.table(top, ctx);
            self.detail_ui(bottom, &mut views);
        });
        (self.table_frac, self.views_frac) = (table, views);
    }

    fn table(&mut self, ui: &mut egui::Ui, ctx: &AppCtx) {
        if self.rows.is_empty() {
            ui.vertical_centered(|ui| {
                ui.add_space(20.0);
                if !self.results.is_empty() {
                    ui.weak("Ningún resultado coincide con el filtro");
                } else if !self.scanning() {
                    ui.weak("Busca datos sensibles en el tráfico capturado");
                    ui.small("Todo el análisis es local.");
                }
            });
            return;
        }
        use egui_extras::Column as Col;
        ui.style_mut().interaction.selectable_labels = false;
        let mut sort = self.sort;
        let mut clicked = None;
        let column = |width: f32| Col::initial(width).at_least(45.0).resizable(true);
        egui_extras::TableBuilder::new(ui)
            .id_salt("sensitive_table")
            .striped(true)
            .sense(egui::Sense::click())
            .cell_layout(egui::Layout::left_to_right(egui::Align::Center))
            .column(column(150.0).clip(true))
            .column(column(110.0).clip(true))
            .column(column(240.0).clip(true))
            .column(column(90.0).clip(true))
            .column(column(65.0))
            .column(Col::remainder().at_least(120.0).clip(true))
            .column(Col::exact(75.0))
            .auto_shrink([false, false])
            .min_scrolled_height(0.0)
            .header(20.0, |mut row| sort_header(&mut row, COLUMNS, &mut sort))
            .body(|body| {
                body.rows(18.0, self.rows.len(), |mut row| {
                    let index = self.rows[row.index()];
                    let m = &self.results[index];
                    row.set_selected(self.selected == Some(index));
                    let mut cell = |text: RichText| {
                        row.col(|ui| {
                            ui.add(egui::Label::new(text).truncate());
                        });
                    };
                    cell(RichText::new(&m.pattern_name));
                    cell(RichText::new(&m.category).color(category_color(&m.category)));
                    cell(RichText::new(&m.matched_text).monospace());
                    cell(RichText::new(m.section.key()));
                    row.col(|ui| method_label(ui, &m.method));
                    row.col(|ui| {
                        ui.add(egui::Label::new(RichText::new(&m.url)).truncate());
                    });
                    row.col(|ui| {
                        ui.label(format!("{:.2}", m.entropy));
                    });
                    if row.response().clicked() {
                        clicked = Some(index);
                    }
                });
            });
        if sort != self.sort {
            self.sort = sort;
            self.refresh_rows();
        }
        if let Some(index) = clicked {
            self.select(ctx, index);
        }
    }

    fn detail_ui(&mut self, ui: &mut egui::Ui, frac: &mut f32) {
        let Some(m) = self.selected.and_then(|i| self.results.get(i)) else {
            ui.strong("Request / Response del hallazgo");
            ui.weak("Selecciona un hallazgo para ver el request");
            return;
        };
        ui.horizontal(|ui| {
            ui.strong(format!(
                "Request #{} — {} en {}",
                m.request_id,
                m.pattern_name,
                m.section.label()
            ));
            ui.weak(format!("entropía {:.2}", m.entropy));
        });
        if let Some(e) = &self.detail_error {
            ui.colored_label(crate::theme::current().red, e);
        }
        let Some(detail) = &self.detail else {
            if self.detail_rx.is_some() {
                ui.spinner();
            }
            return;
        };
        if let Some(job) = &detail.excerpt {
            ui.label(job.clone());
        }
        split(ui, "views", Axis::Horizontal, frac, 0.5, 160.0, |left, right| {
            left.strong("Request");
            self.req_view.show_message(left, &detail.request);
            right.strong("Response");
            self.resp_view.set_url_from(&detail.request);
            self.resp_view.show_message(right, &detail.response);
        });
    }

    fn ui_options(&mut self, ui: &mut egui::Ui) {
        let mut add = None;
        egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label("Requests en paralelo:");
                ui.add(egui::Slider::new(&mut self.batch_size, 1..=20));
            });
            for (i, group) in self.groups.iter_mut().enumerate() {
                ui.push_id(i, |ui| {
                    egui::Frame::group(ui.style()).show(ui, |ui| {
                        if group_ui(ui, group) {
                            add = Some(i);
                        }
                    });
                });
            }
        });
        if let Some(group) = add {
            self.adding = Some(NewPattern::new(group));
        }
    }

    fn add_window(&mut self, ui: &egui::Ui) {
        let Some(form) = &mut self.adding else { return };
        let group = &mut self.groups[form.group];
        let mut open = true;
        let mut accept = false;
        egui::Window::new(format!("Agregar patrón — {}", group.label))
            .id(egui::Id::new("sensitive_add"))
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .show(ui.ctx(), |ui| {
                egui::Grid::new("sensitive_add_grid").num_columns(2).show(ui, |ui| {
                    for (label, value) in [
                        ("Nombre:", &mut form.name),
                        ("Regex:", &mut form.regex),
                        ("Categoría:", &mut form.category),
                    ] {
                        ui.label(label);
                        ui.add(egui::TextEdit::singleline(value).desired_width(320.0));
                        ui.end_row();
                    }
                });
                ui.horizontal(|ui| {
                    for (section, on) in Section::ALL.iter().zip(&mut form.sections) {
                        ui.checkbox(on, section.label());
                    }
                });
                if let Some(e) = &form.error {
                    ui.colored_label(crate::theme::current().red, e);
                }
                accept = ui.button("Agregar").clicked();
            });
        if accept {
            match form.build() {
                Ok(pattern) => {
                    group.patterns.push(pattern);
                    open = false;
                }
                Err(e) => form.error = Some(e),
            }
        }
        if !open {
            self.adding = None;
        }
    }
}

/// Lista editable de patrones; devuelve `true` si se pidió agregar uno.
fn group_ui(ui: &mut egui::Ui, group: &mut PatternGroup) -> bool {
    let mut add = false;
    ui.horizontal(|ui| {
        let on = group.patterns.iter().filter(|p| p.enabled).count();
        ui.checkbox(&mut group.enabled, "");
        ui.strong(format!("{} ({on}/{})", group.label, group.patterns.len()));
        for (label, enabled) in [("Todos", true), ("Ninguno", false)] {
            if ui.button(label).clicked() {
                group.patterns.iter_mut().for_each(|p| p.enabled = enabled);
            }
        }
        add = ui.button("+ Agregar").clicked();
        if ui.button("Restablecer").clicked() {
            if let Some(d) = default_patterns().into_iter().find(|d| d.key == group.key)
            {
                *group = d;
            }
        }
    });
    let mut remove = None;
    for (i, p) in group.patterns.iter_mut().enumerate() {
        ui.horizontal(|ui| {
            if ui.small_button("✕").on_hover_text("Eliminar").clicked() {
                remove = Some(i);
            }
            ui.checkbox(&mut p.enabled, &p.name);
            let sections: Vec<&str> = p.sections.iter().map(|s| s.key()).collect();
            ui.label(RichText::new(sections.join(", ")).small().weak());
            let regex = RichText::new(&p.regex).monospace().small().weak();
            ui.add(egui::Label::new(regex).truncate());
        });
    }
    if let Some(i) = remove {
        group.patterns.remove(i);
    }
    add
}

impl Tab for SensitiveTab {
    fn tick(&mut self, ctx: &AppCtx) {
        if ctx.current_project != self.project {
            // Los hallazgos apuntan a ids del proyecto anterior.
            self.project = ctx.current_project.clone();
            self.cancel.store(true, Ordering::Relaxed);
            self.scan_rx = None;
            self.clear_results();
        }
        self.drain_scan();
        self.drain_detail();
    }

    fn ui(&mut self, ui: &mut egui::Ui, ctx: &AppCtx) {
        if self.scanning() {
            ui.ctx().request_repaint_after(REFRESH);
        }
        ui.horizontal(|ui| {
            ui.selectable_value(&mut self.sub_tab, SubTab::Logger, "Resultados");
            ui.selectable_value(&mut self.sub_tab, SubTab::Options, "Patrones");
            ui.separator();
            ui.weak(format!("{} patrones activos", enabled_count(&self.groups)));
        });
        ui.separator();
        match self.sub_tab {
            SubTab::Logger => self.ui_logger(ui, ctx),
            SubTab::Options => self.ui_options(ui),
        }
        self.add_window(ui);
    }
}

#[cfg(test)]
mod tests {
    use super::super::webhook_site::testing::render;
    use super::*;

    fn finding(pattern: &str, text: &str, entropy: f64) -> SensitiveMatch {
        SensitiveMatch {
            category: "C".into(),
            matched_text: text.into(),
            pattern_name: pattern.into(),
            request_id: 1,
            method: "GET".into(),
            url: "u".into(),
            section: Section::RespBody,
            entropy,
        }
    }

    /// Regresión: si el escaneo moría, la tab quedaba "escaneando" para siempre.
    #[test]
    fn a_dead_scan_ends() {
        let mut tab = SensitiveTab::new();
        let (tx, rx) = mpsc::channel();
        tab.scan_rx = Some(rx);
        tx.send(ScanEvent::Matches(vec![finding("P", "x", 4.0)])).unwrap();
        tab.drain_scan();
        assert!(tab.scanning() && tab.results.len() == 1);
        drop(tx);
        tab.drain_scan();
        assert!(!tab.scanning() && tab.status.is_some());
    }

    #[test]
    fn entropy_sorts_as_a_number() {
        let mut tab = SensitiveTab::new();
        tab.entropy_min = 0.0;
        tab.results = vec![finding("a", "x", 10.0), finding("b", "y", 9.5)];
        tab.sort = Some((6, true));
        tab.refresh_rows();
        assert_eq!(tab.rows, [1, 0]);
        tab.sort = Some((0, true));
        tab.refresh_rows();
        assert_eq!(tab.rows, [0, 1]);
    }

    #[test]
    fn renders_results_detail_and_options() {
        let mut tab = SensitiveTab::new();
        tab.results = vec![finding("Token", "SECRETO", 4.0)];
        tab.dirty = true;
        tab.selected = Some(0);
        let detail = RequestDetail {
            method: "GET".into(),
            url: "http://h/".into(),
            response_status: Some(200),
            response_body: Some("a SECRETO b".into()),
            ..Default::default()
        };
        tab.detail = Some(Detail::new(&detail, &tab.results[0]));
        let text = render(&mut tab);
        for expected in ["Token", "HTTP 200", "GET http://h/", "4.00"] {
            assert!(text.contains(expected), "{expected}:\n{text}");
        }
        tab.sub_tab = SubTab::Options;
        tab.adding = Some(NewPattern::new(4));
        assert!(render(&mut tab).contains("Agregar patrón — Custom"));
    }

    #[test]
    fn excerpt_handles_multibyte_and_truncated_matches() {
        let text = format!("{}SECRETO{}", "ñ".repeat(200), "é".repeat(200));
        let (before, found, after) =
            excerpt(&text, &finding("p", "SECRE...", 1.0)).unwrap();
        assert_eq!(found, "SECRE");
        assert!(before.ends_with('ñ') && after.starts_with("TO"));
        assert!(before.len() <= CONTEXT + 1);
        assert!(excerpt("nada", &finding("p", "x", 1.0)).is_none());
    }

    #[test]
    fn custom_pattern_scans_every_section_by_default() {
        let mut form = NewPattern::new(0);
        assert!(form.build().is_err());
        (form.name, form.regex) = ("n".into(), "(?!x)a*".into());
        let p = form.build().unwrap();
        assert_eq!(p.sections, Section::ALL);
        assert_eq!(p.category, "Custom");
        form.regex = "(".into();
        assert!(form.build().unwrap_err().starts_with("regex inválida"));
    }

    #[test]
    fn status_mentions_an_incomplete_scan() {
        let s = Summary { capped: true, failed: 2, ..Default::default() };
        let text = status_text(5, &s);
        assert!(text.contains("incompleto") && text.contains("2 requests"));
        assert_eq!(
            status_text(0, &Summary::default()),
            "Escaneo completo · 0 hallazgos"
        );
    }
}
