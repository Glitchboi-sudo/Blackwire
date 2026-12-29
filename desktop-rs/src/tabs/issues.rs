//! Tab Issues: avisos que encuentran los addons, para revisarlos y convertir los buenos
//! en hallazgos. Un aviso repetido no vuelve a aparecer: solo suma.

use std::sync::mpsc::channel;

use egui::RichText;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::api::ApiClient;
use crate::bridge::fetch;
use crate::ctx::{AppCtx, TabAction};
use crate::models::WsMessage;
use crate::rawhttp;
use crate::widgets::{Axis, BodyView, split};

use super::Tab;
use super::collections::{Call, ListTable, Notice, Rx, confirm, show_notice, take, take_done};
use super::findings::severity_text;
use super::projects::data_revision;

const NEW: &str = "new";
const REPORTED: &str = "reported";
const DISMISSED: &str = "dismissed";

#[derive(Debug, Clone, Deserialize, Default)]
#[serde(default)]
struct Issue {
    id: i64,
    addon: String,
    title: String,
    severity: String,
    detail: String,
    url: String,
    request_id: Option<i64>,
    count: i64,
    status: String,
}

impl Issue {
    fn matches(&self, search: &str) -> bool {
        let text = format!("{} {} {} {}", self.title, self.url, self.addon, self.detail);
        let text = text.to_lowercase();
        search.to_lowercase().split_whitespace().all(|word| text.contains(word))
    }
}

pub struct IssuesTab {
    loaded: Option<(Option<String>, u64)>,
    layout: (f32, f32),
    all: Vec<Issue>,
    rows_rx: Option<Rx<Vec<Issue>>>,
    /// Hay avisos nuevos que aún no se han leído.
    stale: bool,
    search: String,
    reviewed: bool,
    table: ListTable,
    selected: Option<i64>,
    /// Request del aviso elegido: id y textos.
    exchange: Option<(i64, String, String)>,
    exchange_rx: Option<(i64, Option<Rx<Value>>)>,
    req_view: BodyView,
    resp_view: BodyView,
    ops: Vec<((), Rx<Value>)>,
    clearing: bool,
    notice: Notice,
}

impl IssuesTab {
    pub fn new() -> Self {
        Self {
            loaded: None,
            layout: (0.5, 0.5),
            all: Vec::new(),
            rows_rx: None,
            stale: false,
            search: String::new(),
            reviewed: false,
            table: ListTable::default(),
            selected: None,
            exchange: None,
            exchange_rx: None,
            req_view: BodyView::new(),
            resp_view: BodyView::new(),
            ops: Vec::new(),
            clearing: false,
            notice: None,
        }
    }

    fn load(&mut self, ctx: &AppCtx) {
        self.stale = false;
        let (tx, rx) = channel();
        self.rows_rx = Some(rx);
        fetch(&ctx.cmd, tx, |api| Box::pin(async move { api.get("/api/issues").await }));
    }

    fn change<F>(&mut self, ctx: &AppCtx, req: F)
    where
        F: FnOnce(ApiClient) -> Call + Send + 'static,
    {
        let (tx, rx) = channel();
        self.ops.push(((), rx));
        fetch(&ctx.cmd, tx, req);
    }

    fn set_status(&mut self, ctx: &AppCtx, ids: Vec<i64>, status: &'static str) {
        for issue in self.all.iter_mut().filter(|i| ids.contains(&i.id)) {
            issue.status = status.into();
        }
        self.change(ctx, move |api| {
            Box::pin(async move {
                api.put("/api/issues", &json!({ "ids": ids, "status": status })).await
            })
        });
    }

    fn drain(&mut self, ctx: &AppCtx) {
        for ((), result) in take_done(&mut self.ops) {
            if let Err(e) = result {
                self.notice = Some((e, true));
            }
            self.stale = true;
        }
        match take(&mut self.rows_rx) {
            Some(Ok(rows)) => self.all = rows,
            Some(Err(e)) => self.notice = Some((e, true)),
            None => {}
        }
        // De uno en uno: con muchos avisos seguidos se lee una vez, no una por aviso.
        if self.stale && self.rows_rx.is_none() && ctx.current_project.is_some() {
            self.load(ctx);
        }
        let Some((id, rx)) = &mut self.exchange_rx else { return };
        let id = *id;
        match take(rx) {
            Some(Ok(v)) => {
                let text = |k: &str| v[k].as_str().unwrap_or_default().to_string();
                let headers = rawhttp::headers_to_lines(&v["headers"]);
                let request = rawhttp::format_request(
                    &text("method"),
                    &text("url"),
                    &headers,
                    &text("body"),
                );
                let headers = rawhttp::headers_to_lines(&v["response_headers"]);
                let response = rawhttp::format_response(
                    v["response_status"].as_i64(),
                    &headers,
                    &text("response_body"),
                );
                self.exchange = Some((id, request, response));
                self.exchange_rx = None;
            }
            Some(Err(_)) => {
                let gone = "Este request ya no está en el historial.".to_string();
                self.exchange = Some((id, gone, String::new()));
                self.exchange_rx = None;
            }
            None if rx.is_none() => self.exchange_rx = None,
            None => {}
        }
    }

    fn visible(&self) -> Vec<Issue> {
        let shown = |i: &&Issue| {
            (self.reviewed || i.status == NEW) && i.matches(&self.search)
        };
        self.all.iter().filter(shown).cloned().collect()
    }

    fn toolbar(&mut self, ui: &mut egui::Ui, ctx: &AppCtx, visible: &[Issue]) {
        ui.horizontal_wrapped(|ui| {
            let edit = egui::TextEdit::singleline(&mut self.search)
                .hint_text("Buscar")
                .desired_width(220.0);
            ui.add(edit);
            ui.checkbox(&mut self.reviewed, "Ver los revisados");
            let new: Vec<i64> =
                visible.iter().filter(|i| i.status == NEW).map(|i| i.id).collect();
            let label = format!("Descartar los {} visibles", new.len());
            if ui.add_enabled(!new.is_empty(), egui::Button::new(label)).clicked() {
                self.set_status(ctx, new, DISMISSED);
            }
            let clear = ui.add_enabled(!self.all.is_empty(), egui::Button::new("Vaciar…"));
            if clear.on_hover_text("Los addons podrán volver a avisar").clicked() {
                self.clearing = true;
            }
            if ui.button("↻").on_hover_text("Recargar").clicked() {
                self.load(ctx);
            }
        });
    }

    fn list(&mut self, ui: &mut egui::Ui, visible: &[Issue]) {
        if visible.is_empty() {
            ui.weak(if self.all.is_empty() {
                "Sin avisos. Los generan los addons, como DeReojo o No404."
            } else {
                "Ningún aviso pendiente coincide."
            });
            return;
        }
        let state = |i: &Issue| match i.status.as_str() {
            REPORTED => "En hallazgos",
            DISMISSED => "Descartado",
            _ => "",
        };
        let rows: Vec<Vec<RichText>> = visible
            .iter()
            .map(|i| {
                vec![
                    severity_text(&i.severity),
                    RichText::new(&i.title),
                    RichText::new(&i.url),
                    RichText::new(&i.addon).weak(),
                    RichText::new(i.count.to_string()).weak(),
                    RichText::new(state(i)).weak(),
                ]
            })
            .collect();
        let columns = [
            ("Severidad", 85.0),
            ("Aviso", 320.0),
            ("URL", 0.0),
            ("Addon", 90.0),
            ("Veces", 50.0),
            ("Estado", 90.0),
        ];
        self.table.selected = visible.iter().position(|i| Some(i.id) == self.selected);
        self.table.show(ui, "issues", &columns, &rows);
        self.selected = self.table.selected.and_then(|i| visible.get(i)).map(|i| i.id);
    }

    fn detail(&mut self, ui: &mut egui::Ui, ctx: &AppCtx, frac: &mut f32) {
        let found = self.all.iter().find(|i| Some(i.id) == self.selected);
        let Some(issue) = found.cloned() else {
            ui.weak("Selecciona un aviso");
            return;
        };
        ui.horizontal_wrapped(|ui| {
            ui.strong(&issue.title);
            if ui.button("Crear hallazgo…").clicked() {
                let evidence = issue.request_id.map(|id| {
                    json!({ "request_id": id, "note": issue.detail, "url": issue.url })
                });
                ctx.send_action(TabAction::AddFinding {
                    title: issue.title.clone(),
                    severity: issue.severity.clone(),
                    target: issue.url.clone(),
                    evidence: evidence.into_iter().collect(),
                });
                self.set_status(ctx, vec![issue.id], REPORTED);
            }
            let (label, status) =
                if issue.status == NEW { ("Descartar", DISMISSED) } else { ("Recuperar", NEW) };
            if ui.button(label).clicked() {
                self.set_status(ctx, vec![issue.id], status);
            }
        });
        if !issue.detail.is_empty() {
            let area = egui::ScrollArea::vertical().id_salt("detail").max_height(110.0);
            area.auto_shrink([false, true]).show(ui, |ui| {
                ui.add(egui::Label::new(&issue.detail).wrap().selectable(true));
            });
        }
        let Some(id) = issue.request_id else { return };
        let have = self.exchange.as_ref().is_some_and(|e| e.0 == id);
        let asked = self.exchange_rx.as_ref().is_some_and(|e| e.0 == id);
        if !have && !asked {
            let (tx, rx) = channel();
            self.exchange_rx = Some((id, Some(rx)));
            fetch(&ctx.cmd, tx, move |api| {
                Box::pin(async move { api.get(&format!("/api/requests/{id}/detail")).await })
            });
        }
        let Some((_, request, response)) = self.exchange.as_ref().filter(|e| e.0 == id)
        else {
            ui.spinner();
            return;
        };
        let (req, resp) = (&mut self.req_view, &mut self.resp_view);
        resp.set_url(&issue.url);
        split(ui, "i_msg", Axis::Horizontal, frac, 0.5, 150.0, |left, right| {
            left.push_id("request", |ui| req.show_message(ui, request));
            right.push_id("response", |ui| resp.show_message(ui, response));
        });
    }
}

impl Tab for IssuesTab {
    fn tick(&mut self, ctx: &AppCtx) {
        let state = (ctx.current_project.clone(), data_revision());
        if self.loaded.as_ref() != Some(&state) {
            let layout = self.layout;
            *self = Self::new();
            self.layout = layout;
            self.loaded = Some(state);
            self.stale = true;
        }
        self.drain(ctx);
    }

    fn on_ws(&mut self, msg: &WsMessage) {
        self.stale |= msg.kind == "issue_new";
    }

    fn ui(&mut self, ui: &mut egui::Ui, ctx: &AppCtx) {
        show_notice(ui, &mut self.notice);
        let visible = self.visible();
        self.toolbar(ui, ctx, &visible);
        let (mut list, mut messages) = self.layout;
        split(ui, "issues", Axis::Vertical, &mut list, 0.5, 120.0, |top, bottom| {
            self.list(top, &visible);
            self.detail(bottom, ctx, &mut messages);
        });
        self.layout = (list, messages);
        if self.clearing {
            let text = "¿Borrar todos los avisos del proyecto? Los hallazgos se conservan.";
            if let Some(yes) = confirm(ui.ctx(), "Vaciar avisos", text, "Vaciar") {
                self.clearing = false;
                if yes {
                    self.selected = None;
                    self.change(ctx, |api| {
                        Box::pin(async move { api.post("/api/issues/delete", &json!({})).await })
                    });
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tabs::collections::render;

    fn issue(id: i64, status: &str, title: &str) -> Issue {
        Issue {
            id,
            title: title.into(),
            status: status.into(),
            severity: "low".into(),
            ..Default::default()
        }
    }

    #[test]
    fn reviewed_issues_are_hidden() {
        let mut tab = IssuesTab::new();
        tab.all = vec![issue(1, NEW, "Cookie"), issue(2, DISMISSED, "CORS"), issue(3, NEW, "CORS")];
        let ids = |tab: &IssuesTab| tab.visible().iter().map(|i| i.id).collect::<Vec<_>>();
        assert_eq!(ids(&tab), [1, 3]);
        tab.search = "cors".into();
        assert_eq!(ids(&tab), [3]);
        tab.reviewed = true;
        assert_eq!(ids(&tab), [2, 3]);
        render(|_, ctx| tab.set_status(ctx, vec![3], REPORTED));
        tab.reviewed = false;
        assert!(ids(&tab).is_empty());
    }

    #[test]
    fn renders_every_state() {
        let mut tab = IssuesTab::new();
        render(|ui, ctx| tab.ui(ui, ctx));
        tab.all = vec![Issue { request_id: Some(4), detail: "d".into(), ..issue(1, NEW, "x") }];
        tab.selected = Some(1);
        render(|ui, ctx| tab.ui(ui, ctx));
        tab.exchange = Some((4, "GET /".into(), "HTTP 200".into()));
        tab.clearing = true;
        render(|ui, ctx| tab.ui(ui, ctx));
    }
}
