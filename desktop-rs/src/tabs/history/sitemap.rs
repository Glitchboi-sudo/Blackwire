//! Site Map: árbol host → rutas construido en el cliente con las filas del
//! historial (equivale a `sitemap.py` + la pestaña Site Map de `history.py`).

use std::collections::{BTreeMap, BTreeSet, HashSet};

use crate::ctx::AppCtx;
use crate::models::RequestSummary;
use crate::rawhttp::split_url;
use crate::widgets::{Axis, method_label, split, status_badge};

use super::{RowAction, fmt_time, row_menu};

const OTHER_ROOT: &str = "(other)";

#[derive(Debug, Default)]
struct SiteNode {
    label: String,
    children: BTreeMap<String, SiteNode>,
    req_idxs: Vec<usize>,
    count: usize,
    methods: BTreeSet<String>,
}

enum TreeAction {
    Toggle(String),
    Select(Vec<String>),
}

#[derive(Default)]
struct Filters {
    method: String,
    status: String,
    ext: String,
    text: String,
}

impl Filters {
    fn matches(&self, r: &RequestSummary) -> bool {
        let status = || r.response_status.unwrap_or(0).to_string();
        (self.method.is_empty() || r.method == self.method)
            && (self.status.is_empty() || status().starts_with(&self.status))
            && (self.ext.is_empty()
                || url_extension(&r.url).is_some_and(|e| e == self.ext.to_lowercase()))
            && (self.text.is_empty()
                || r.url.to_lowercase().contains(&self.text.to_lowercase()))
    }
}

/// Lo que el usuario hizo en el panel; lo resuelve History.
pub enum Event {
    Select(i64),
    Action(i64, RowAction),
}

pub struct SiteMap {
    tree: BTreeMap<String, SiteNode>,
    /// Revisión de las filas con las que se construyó `tree`.
    revision: Option<u64>,
    selected: Option<Vec<String>>,
    expanded: HashSet<String>,
    tree_filter: String,
    by_count: bool,
    filters: Filters,
    tree_frac: f32,
}

impl SiteMap {
    pub fn new() -> Self {
        Self {
            tree: BTreeMap::new(),
            revision: None,
            selected: None,
            expanded: HashSet::new(),
            tree_filter: String::new(),
            by_count: false,
            filters: Filters::default(),
            tree_frac: 0.45,
        }
    }

    /// `revision` cambia cuando cambian las filas; `current` es el request
    /// abierto en los visores.
    pub fn show(
        &mut self,
        ui: &mut egui::Ui,
        ctx: &AppCtx,
        rows: &[RequestSummary],
        revision: u64,
        current: Option<i64>,
    ) -> Option<Event> {
        if self.revision != Some(revision) {
            self.revision = Some(revision);
            self.tree = build_site_tree(rows);
        }
        let mut event = None;
        let mut frac = self.tree_frac;
        split(ui, "sitemap", Axis::Horizontal, &mut frac, 0.45, 180.0, |left, right| {
            if self.tree_ui(left) {
                // Como en el original: abrir el request más reciente del nodo.
                let newest = self.node_rows(rows).iter().map(|r| r.id).max();
                event = newest.map(Event::Select);
            }
            if let Some(e) = self.node_ui(right, ctx, rows, current) {
                event = Some(e);
            }
        });
        self.tree_frac = frac;
        event
    }

    fn node_rows<'a>(&self, rows: &'a [RequestSummary]) -> Vec<&'a RequestSummary> {
        let mut idxs = Vec::new();
        if let Some(node) =
            self.selected.as_ref().and_then(|p| find_node(&self.tree, p))
        {
            collect_node_reqs(node, &mut idxs);
        }
        idxs.sort_unstable();
        idxs.iter().filter_map(|i| rows.get(*i)).collect()
    }

    /// Árbol. Devuelve true si cambió el nodo seleccionado.
    fn tree_ui(&mut self, ui: &mut egui::Ui) -> bool {
        ui.horizontal_wrapped(|ui| {
            ui.label("Filtrar árbol:");
            ui.add(
                egui::TextEdit::singleline(&mut self.tree_filter)
                    .hint_text("host o ruta…")
                    .desired_width(140.0),
            );
            ui.weak(format!("{} hosts", self.tree.len()));
            ui.toggle_value(&mut self.by_count, "Por #")
                .on_hover_text("Ordenar por número de requests en vez de por nombre");
            if ui.button("Contraer todo").clicked() {
                self.expanded.clear();
            }
        });
        ui.separator();
        let mut action = None;
        egui::ScrollArea::both().auto_shrink([false, false]).show(ui, |ui| {
            if self.tree.is_empty() {
                ui.weak("Aún no hay mapa del sitio.");
                ui.small("Navega con el proxy activo y aparecerán los hosts y rutas.");
                return;
            }
            let view = TreeView {
                expanded: &self.expanded,
                selected: self.selected.as_deref().map(<[String]>::concat),
                needle: self.tree_filter.trim().to_lowercase(),
                by_count: self.by_count,
            };
            view.level(ui, &self.tree, 0, &mut Vec::new(), &mut action);
        });
        match action {
            Some(TreeAction::Toggle(key)) => {
                if !self.expanded.remove(&key) {
                    self.expanded.insert(key);
                }
                false
            }
            Some(TreeAction::Select(path)) => {
                self.selected = Some(path);
                true
            }
            None => false,
        }
    }

    fn node_ui(
        &mut self,
        ui: &mut egui::Ui,
        ctx: &AppCtx,
        rows: &[RequestSummary],
        current: Option<i64>,
    ) -> Option<Event> {
        ui.strong("Estadísticas del nodo");
        if self.selected.is_none() {
            ui.weak("Selecciona un nodo para ver estadísticas");
            return None;
        }
        let node_rows = self.node_rows(rows);
        let stats = compute_stats(&node_rows);
        egui::Grid::new("sitemap_stats").num_columns(2).show(ui, |ui| {
            for (label, value) in [
                ("Total", node_rows.len().to_string()),
                ("Métodos", top(&stats.methods)),
                ("Status", top(&stats.codes)),
                ("Extensiones", top(&stats.extensions)),
            ] {
                ui.weak(label);
                ui.add(egui::Label::new(value).truncate());
                ui.end_row();
            }
        });
        ui.separator();
        self.filters_ui(ui);
        let filtered: Vec<&RequestSummary> =
            node_rows.into_iter().filter(|r| self.filters.matches(r)).collect();
        ui.horizontal(|ui| {
            ui.weak(format!("{} requests", filtered.len()));
            for (label, ext) in [("Exportar JSON", "json"), ("Exportar CSV", "csv")] {
                let button = egui::Button::new(label);
                if ui.add_enabled(!filtered.is_empty(), button).clicked() {
                    export(ctx, ext, &filtered);
                }
            }
        });
        ui.separator();

        let mut event = None;
        ui.style_mut().interaction.selectable_labels = false;
        let row_h = ui.spacing().interact_size.y;
        egui::ScrollArea::vertical().auto_shrink([false, false]).show_rows(
            ui,
            row_h,
            filtered.len(),
            |ui, range| {
                for r in &filtered[range] {
                    let resp = request_row(ui, r, row_h, current == Some(r.id));
                    if resp.clicked() {
                        event = Some(Event::Select(r.id));
                    }
                    resp.context_menu(|ui| {
                        if let Some(a) = row_menu(ui, ctx, r) {
                            event = Some(Event::Action(r.id, a));
                        }
                    });
                }
            },
        );
        event
    }

    fn filters_ui(&mut self, ui: &mut egui::Ui) {
        ui.horizontal_wrapped(|ui| {
            let f = &mut self.filters;
            let method = if f.method.is_empty() { "Método" } else { &f.method };
            egui::ComboBox::from_id_salt("sm_method")
                .selected_text(method.to_string())
                .width(80.0)
                .show_ui(ui, |ui| {
                    ui.selectable_value(&mut f.method, String::new(), "Todos");
                    for m in ["GET", "POST", "PUT", "DELETE", "PATCH", "OPTIONS", "HEAD"] {
                        ui.selectable_value(&mut f.method, m.to_string(), m);
                    }
                });
            let status = match f.status.as_str() {
                "" => "Status".to_string(),
                s => format!("{s}xx"),
            };
            egui::ComboBox::from_id_salt("sm_status")
                .selected_text(status)
                .width(70.0)
                .show_ui(ui, |ui| {
                    ui.selectable_value(&mut f.status, String::new(), "Todos");
                    for s in ["2", "3", "4", "5"] {
                        ui.selectable_value(&mut f.status, s.into(), format!("{s}xx"));
                    }
                });
            ui.add(
                egui::TextEdit::singleline(&mut f.ext).hint_text("ext").desired_width(45.0),
            );
            ui.add(
                egui::TextEdit::singleline(&mut f.text)
                    .hint_text("buscar…")
                    .desired_width(120.0),
            );
        });
    }
}

/// Fila clicable en todo su ancho.
fn request_row(
    ui: &mut egui::Ui,
    r: &RequestSummary,
    height: f32,
    selected: bool,
) -> egui::Response {
    let size = egui::vec2(ui.available_width(), height);
    let (rect, resp) = ui.allocate_exact_size(size, egui::Sense::click());
    if selected || resp.hovered() {
        let v = ui.visuals();
        let fill = if selected { v.selection.bg_fill } else { v.faint_bg_color };
        ui.painter().rect_filled(rect, 2.0, fill);
    }
    let layout = egui::Layout::left_to_right(egui::Align::Center);
    let mut row = ui.new_child(egui::UiBuilder::new().max_rect(rect).layout(layout));
    method_label(&mut row, &r.method);
    status_badge(&mut row, r.response_status);
    row.weak(fmt_time(&r.timestamp));
    row.add(egui::Label::new(egui::RichText::new(&r.url).monospace()).truncate());
    resp
}

fn export(ctx: &AppCtx, ext: &str, rows: &[&RequestSummary]) {
    let content = if ext == "json" { to_json(rows) } else { to_csv(rows) };
    let Some(path) = rfd::FileDialog::new()
        .set_title("Exportar nodo")
        .set_file_name(format!("sitemap_node.{ext}"))
        .add_filter(ext, &[ext])
        .save_file()
    else {
        return;
    };
    ctx.notify(match std::fs::write(&path, content) {
        Ok(()) => format!("Exportado a {}", path.display()),
        Err(e) => format!("Error al exportar: {e}"),
    });
}

struct TreeView<'a> {
    expanded: &'a HashSet<String>,
    selected: Option<String>,
    needle: String,
    by_count: bool,
}

impl TreeView<'_> {
    fn level(
        &self,
        ui: &mut egui::Ui,
        nodes: &BTreeMap<String, SiteNode>,
        depth: usize,
        path: &mut Vec<String>,
        action: &mut Option<TreeAction>,
    ) {
        let mut items: Vec<_> = nodes.iter().collect();
        if self.by_count {
            items.sort_by(|a, b| b.1.count.cmp(&a.1.count));
        }
        for (key, node) in items {
            if !visible(node, &self.needle) {
                continue;
            }
            path.push(key.clone());
            self.node(ui, node, depth, path, action);
            path.pop();
        }
    }

    fn node(
        &self,
        ui: &mut egui::Ui,
        node: &SiteNode,
        depth: usize,
        path: &mut Vec<String>,
        action: &mut Option<TreeAction>,
    ) {
        let full = path.concat();
        let has_children = !node.children.is_empty();
        // Con filtro activo se despliega solo para enseñar lo que coincide.
        let open = self.expanded.contains(&full) || !self.needle.is_empty();
        ui.horizontal(|ui| {
            ui.add_space(depth as f32 * 14.0);
            let arrow = match (has_children, open) {
                (false, _) => "·",
                (true, true) => "▼",
                (true, false) => "▶",
            };
            let toggle = ui.add(egui::Label::new(arrow).sense(egui::Sense::click()));
            let name = ui
                .selectable_label(self.selected.as_ref() == Some(&full), &node.label);
            if has_children && (toggle.clicked() || name.double_clicked()) {
                *action = Some(TreeAction::Toggle(full.clone()));
            } else if name.clicked() {
                *action = Some(TreeAction::Select(path.clone()));
            }
            ui.weak(node.count.to_string());
            for m in &node.methods {
                ui.small(egui::RichText::new(m).color(crate::theme::method_color(m)));
            }
        });
        if open {
            self.level(ui, &node.children, depth + 1, path, action);
        }
    }
}

/// Un nodo se ve si él o algún descendiente contiene el texto.
fn visible(node: &SiteNode, needle: &str) -> bool {
    needle.is_empty()
        || node.label.to_lowercase().contains(needle)
        || node.children.values().any(|c| visible(c, needle))
}

/// `(origen, ruta sin query)`, sin normalizar; `None` si no es una URL absoluta.
fn url_origin_path(raw: &str) -> Option<(String, String)> {
    let (scheme, _) = raw.split_once("://")?;
    let (netloc, path) = split_url(raw);
    if scheme.is_empty() || netloc.is_empty() {
        return None;
    }
    let path = path.split('?').next().unwrap_or_default().to_string();
    Some((format!("{scheme}://{netloc}"), path))
}

fn url_extension(raw: &str) -> Option<String> {
    let (_, path) = url_origin_path(raw)?;
    let (_, ext) = path.rsplit('/').next()?.rsplit_once('.')?;
    (!ext.is_empty()).then(|| ext.to_lowercase())
}

fn build_site_tree(reqs: &[RequestSummary]) -> BTreeMap<String, SiteNode> {
    let mut tree: BTreeMap<String, SiteNode> = BTreeMap::new();
    for (i, r) in reqs.iter().enumerate() {
        let (origin, path) =
            url_origin_path(&r.url).unwrap_or_else(|| (OTHER_ROOT.into(), String::new()));
        let mut node = tree.entry(origin.clone()).or_default();
        node.label = origin;
        node.count += 1;
        node.methods.insert(r.method.clone());
        for seg in path.split('/').filter(|s| !s.is_empty()) {
            let key = format!("/{seg}");
            node = node.children.entry(key.clone()).or_default();
            node.label = key;
            node.count += 1;
            node.methods.insert(r.method.clone());
        }
        node.req_idxs.push(i);
    }
    tree
}

fn collect_node_reqs(node: &SiteNode, out: &mut Vec<usize>) {
    out.extend_from_slice(&node.req_idxs);
    for child in node.children.values() {
        collect_node_reqs(child, out);
    }
}

fn find_node<'a>(
    tree: &'a BTreeMap<String, SiteNode>,
    path: &[String],
) -> Option<&'a SiteNode> {
    let (first, rest) = path.split_first()?;
    rest.iter().try_fold(tree.get(first)?, |node, key| node.children.get(key))
}

type Counts = Vec<(String, usize)>;

struct SiteStats {
    methods: Counts,
    codes: Counts,
    extensions: Counts,
}

/// Conteo de mayor a menor.
fn count(values: impl Iterator<Item = String>) -> Counts {
    let mut map: BTreeMap<String, usize> = BTreeMap::new();
    for v in values {
        *map.entry(v).or_default() += 1;
    }
    let mut out: Counts = map.into_iter().collect();
    out.sort_by(|a, b| b.1.cmp(&a.1));
    out
}

fn compute_stats(rows: &[&RequestSummary]) -> SiteStats {
    let code = |r: &&RequestSummary| r.response_status.filter(|s| *s != 0);
    SiteStats {
        methods: count(rows.iter().map(|r| r.method.clone())),
        codes: count(rows.iter().filter_map(code).map(|s| s.to_string())),
        extensions: count(
            rows.iter()
                .map(|r| url_extension(&r.url).unwrap_or_else(|| "(none)".into())),
        ),
    }
}

fn top(counts: &Counts) -> String {
    if counts.is_empty() {
        return "—".into();
    }
    let items: Vec<String> =
        counts.iter().take(5).map(|(k, n)| format!("{k}: {n}")).collect();
    items.join(", ")
}

fn to_json(rows: &[&RequestSummary]) -> String {
    let rows: Vec<_> = rows
        .iter()
        .map(|r| {
            serde_json::json!({
                "id": r.id,
                "method": r.method,
                "response_status": r.response_status,
                "url": r.url,
            })
        })
        .collect();
    serde_json::to_string_pretty(&rows).unwrap_or_default()
}

fn to_csv(rows: &[&RequestSummary]) -> String {
    let cell = |v: &str| {
        if v.contains(['"', ',', '\n', '\r']) {
            format!("\"{}\"", v.replace('"', "\"\""))
        } else {
            v.to_string()
        }
    };
    let mut out = String::from("id,method,response_status,url\r\n");
    for r in rows {
        let status = r.response_status.map(|s| s.to_string()).unwrap_or_default();
        out.push_str(&format!(
            "{},{},{status},{}\r\n",
            r.id,
            cell(&r.method),
            cell(&r.url)
        ));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn req(method: &str, url: &str, status: Option<i64>) -> RequestSummary {
        RequestSummary {
            method: method.into(),
            url: url.into(),
            response_status: status,
            ..Default::default()
        }
    }

    fn tree_and(reqs: &[RequestSummary]) -> BTreeMap<String, SiteNode> {
        build_site_tree(reqs)
    }

    #[test]
    fn tree_groups_by_host_and_path() {
        let reqs = vec![
            req("GET", "https://example.com/", Some(200)),
            req("GET", "https://example.com/api/users", Some(200)),
            req("POST", "https://example.com/api/users", Some(201)),
            req("GET", "https://other.com/x/y/z", Some(404)),
        ];
        let tree = tree_and(&reqs);
        assert_eq!(tree.len(), 2);
        let host = &tree["https://example.com"];
        assert_eq!(host.label, "https://example.com");
        assert_eq!(host.count, 3);
        assert_eq!(host.req_idxs.len(), 1);
        let api = &host.children["/api"];
        assert_eq!(api.count, 2);
        assert!(api.methods.contains("GET") && api.methods.contains("POST"));
        let users = &api.children["/users"];
        assert_eq!(users.req_idxs.len(), 2);
        let other = &tree["https://other.com"];
        assert_eq!(other.children["/x"].children["/y"].children["/z"].count, 1);
    }

    #[test]
    fn tree_handles_unparseable_urls() {
        let reqs = vec![req("CONNECT", "not a url", None)];
        let tree = tree_and(&reqs);
        let host = &tree["(other)"];
        assert_eq!(host.label, "(other)");
        let mut idxs = Vec::new();
        collect_node_reqs(host, &mut idxs);
        assert_eq!(idxs, vec![0]);
    }

    #[test]
    fn collect_node_reqs_is_recursive() {
        let reqs = vec![
            req("GET", "https://a.com/", Some(200)),
            req("GET", "https://a.com/a/b", Some(200)),
            req("GET", "https://a.com/a/c", Some(200)),
        ];
        let tree = tree_and(&reqs);
        let mut idxs = Vec::new();
        collect_node_reqs(&tree["https://a.com"].children["/a"], &mut idxs);
        assert_eq!(idxs.len(), 2);
        let mut all = Vec::new();
        collect_node_reqs(&tree["https://a.com"], &mut all);
        assert_eq!(all.len(), 3);
    }

    #[test]
    fn extension_extraction() {
        assert_eq!(url_extension("https://x.com/a/app.JS").as_deref(), Some("js"));
        assert_eq!(url_extension("https://x.com/a/b/"), None);
        assert_eq!(url_extension("https://x.com/a.b/c"), None);
        assert_eq!(url_extension("notaurl"), None);
    }

    #[test]
    fn filters_work() {
        let r = [
            req("GET", "https://x.com/a.js", Some(200)),
            req("POST", "https://x.com/login", Some(404)),
            req("GET", "https://x.com/img.png", Some(500)),
        ];
        let f = Filters { method: "GET".into(), ..Default::default() };
        assert!(f.matches(&r[0]) && !f.matches(&r[1]));
        let f = Filters { status: "4".into(), ..Default::default() };
        assert!(f.matches(&r[1]) && !f.matches(&r[0]));
        let f = Filters { ext: "JS".into(), ..Default::default() };
        assert!(f.matches(&r[0]) && !f.matches(&r[2]));
        let f = Filters { text: "LOGIN".into(), ..Default::default() };
        assert!(f.matches(&r[1]) && !f.matches(&r[0]));
        let f = Filters::default();
        assert!(f.matches(&req("X", "bad url", None)));
    }

    #[test]
    fn traversal_segments_are_kept() {
        let tree = build_site_tree(&[req("GET", "https://a.com/x/../%2e%2e/y", None)]);
        let x = &tree["https://a.com"].children["/x"];
        assert!(x.children["/.."].children["/%2e%2e"].children.contains_key("/y"));
    }

    #[test]
    fn tree_filter_matches_descendants() {
        let tree = build_site_tree(&[req("GET", "https://a.com/api/Users", None)]);
        let host = &tree["https://a.com"];
        assert!(visible(host, "users") && visible(host, "a.com"));
        assert!(!visible(host, "admin"));
    }

    #[test]
    fn stats_use_exact_codes_and_none_extension() {
        let rows = [
            req("GET", "https://x.com/a.js", Some(200)),
            req("GET", "https://x.com/b", Some(204)),
            req("POST", "https://x.com/c.js?v=1.2", Some(200)),
        ];
        let s = compute_stats(&rows.iter().collect::<Vec<_>>());
        assert_eq!(top(&s.methods), "GET: 2, POST: 1");
        assert_eq!(top(&s.codes), "200: 2, 204: 1");
        assert_eq!(top(&s.extensions), "js: 2, (none): 1");
    }

    #[test]
    fn exports_match_the_original_format() {
        let mut r = req("GET", "https://x.com/a\"b,c", None);
        r.id = 7;
        assert_eq!(
            to_csv(&[&r]),
            "id,method,response_status,url\r\n7,GET,,\"https://x.com/a\"\"b,c\"\r\n"
        );
        let v: serde_json::Value = serde_json::from_str(&to_json(&[&r])).unwrap();
        assert_eq!(v[0]["id"], 7);
        assert!(v[0]["response_status"].is_null());
    }
}
