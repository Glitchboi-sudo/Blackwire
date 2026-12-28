//! Tab Asset Profile: tecnologías por host (estilo Wappalyzer), 100 % en
//! cliente — equivale a `tech_fingerprint.py` y `widgets/asset_profile.py`.
//!
//! Dos fuentes: "Analizar historial" y el tráfico nuevo que llega por WS, que se
//! procesa aunque la tab no esté visible.

use std::cmp::Ordering as Order;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, LazyLock};
use std::time::Duration;

use futures_util::StreamExt as _;
use futures_util::stream;
use regex::{Regex, RegexBuilder};
use serde_json::{Value, json};

use crate::api::{ApiClient, ApiError};
use crate::ctx::AppCtx;
use crate::models::{RequestDetail, SearchResponse, WsMessage};

use super::Tab;
use super::webhook_site::{Sort, directed, sort_header, take};

// ---------------------------------------------------------------------------
// Firmas (copiadas 1:1 de tech_fingerprint.py)
// ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
enum CheckKind {
    Header,
    Cookie,
    Body,
}

#[derive(Clone, Copy)]
struct Check {
    kind: CheckKind,
    key: &'static str,
    regex: &'static str,
    version_group: Option<usize>,
}

const fn hdr(key: &'static str, regex: &'static str, vg: Option<usize>) -> Check {
    Check { kind: CheckKind::Header, key, regex, version_group: vg }
}
const fn ck(key: &'static str) -> Check {
    Check { kind: CheckKind::Cookie, key, regex: "", version_group: None }
}
const fn body(regex: &'static str, vg: Option<usize>) -> Check {
    Check { kind: CheckKind::Body, key: "", regex, version_group: vg }
}

struct Rule {
    name: &'static str,
    category: &'static str,
    checks: &'static [Check],
}

const fn rule(
    name: &'static str,
    category: &'static str,
    checks: &'static [Check],
) -> Rule {
    Rule { name, category, checks }
}

static RULES: &[Rule] = &[
    // -- Servidores web ----------------------------------------------------
    rule("nginx", "Servidor web", &[hdr("Server", r"nginx(?:/([\d.]+))?", Some(1))]),
    rule("Apache", "Servidor web", &[hdr("Server", r"Apache(?:/([\d.]+))?", Some(1))]),
    rule(
        "Microsoft IIS",
        "Servidor web",
        &[hdr("Server", r"Microsoft-IIS(?:/([\d.]+))?", Some(1))],
    ),
    rule("LiteSpeed", "Servidor web", &[hdr("Server", r"LiteSpeed", None)]),
    rule("Caddy", "Servidor web", &[hdr("Server", r"Caddy", None)]),
    rule(
        "openresty",
        "Servidor web",
        &[hdr("Server", r"openresty(?:/([\d.]+))?", Some(1))],
    ),
    rule(
        "Apache Tomcat",
        "Servidor web",
        &[
            hdr("Server", r"(?:Apache-Coyote|Tomcat)(?:/([\d.]+))?", Some(1)),
            ck("JSESSIONID"),
        ],
    ),
    rule(
        "Werkzeug (Flask)",
        "Framework backend",
        &[hdr("Server", r"Werkzeug(?:/([\d.]+))?", Some(1))],
    ),
    rule(
        "Gunicorn",
        "Servidor web",
        &[hdr("Server", r"gunicorn(?:/([\d.]+))?", Some(1))],
    ),
    rule("Kestrel (ASP.NET Core)", "Servidor web", &[hdr("Server", r"Kestrel", None)]),
    // -- Lenguajes / backend ------------------------------------------------
    rule(
        "PHP",
        "Lenguaje/Backend",
        &[hdr("X-Powered-By", r"PHP(?:/([\d.]+))?", Some(1)), ck("PHPSESSID")],
    ),
    rule(
        "ASP.NET",
        "Framework backend",
        &[
            hdr("X-Powered-By", r"ASP\.NET", None),
            hdr("X-AspNet-Version", r"([\d.]+)", Some(1)),
            ck("ASP.NET_SessionId"),
        ],
    ),
    rule("Express", "Framework backend", &[hdr("X-Powered-By", r"Express", None)]),
    rule(
        "Django",
        "Framework backend",
        &[ck("csrftoken"), ck("django_language"), body(r"csrfmiddlewaretoken", None)],
    ),
    rule("Laravel", "Framework backend", &[ck("laravel_session"), ck("XSRF-TOKEN")]),
    rule(
        "Ruby on Rails",
        "Framework backend",
        &[
            hdr("X-Powered-By", r"Phusion Passenger", None),
            ck("_rails_session"),
            body(r"csrf-param.{0,20}authenticity_token", None),
        ],
    ),
    rule(
        "Spring",
        "Framework backend",
        &[ck("JSESSIONID"), hdr("X-Application-Context", r".+", None)],
    ),
    // -- CMS ----------------------------------------------------------------
    rule(
        "WordPress",
        "CMS",
        &[
            ck("wordpress_logged_in"),
            body(r"wp-content|wp-includes", None),
            body(r#"name="generator"\s+content="WordPress\s*([\d.]+)?"#, Some(1)),
        ],
    ),
    rule(
        "WooCommerce",
        "CMS",
        &[ck("woocommerce_cart_hash"), body(r"woocommerce", None)],
    ),
    rule(
        "Drupal",
        "CMS",
        &[
            hdr("X-Generator", r"Drupal\s*([\d.]+)?", Some(1)),
            ck("Drupal.visitor"),
            body(r"Drupal\.settings", None),
        ],
    ),
    rule(
        "Joomla",
        "CMS",
        &[ck("joomla_user_state"), body(r"/media/jui/|Joomla!", None)],
    ),
    rule(
        "Magento",
        "CMS",
        &[
            ck("mage-cache-sessid"),
            body(r"Mage\.Cookies|/static/version\d+/frontend/", None),
        ],
    ),
    rule(
        "Shopify",
        "CMS",
        &[hdr("X-Shopify-Stage", r".+", None), body(r"cdn\.shopify\.com", None)],
    ),
    rule(
        "Ghost",
        "CMS",
        &[
            hdr("X-Ghost-Cache-Status", r".+", None),
            body(r#"name="generator"\s+content="Ghost\s*([\d.]+)?"#, Some(1)),
        ],
    ),
    // -- Frameworks/librerías frontend ---------------------------------------
    rule(
        "React",
        "Framework frontend",
        &[body(r"data-reactroot|__REACT_DEVTOOLS_GLOBAL_HOOK__|react-dom", None)],
    ),
    rule(
        "Next.js",
        "Framework frontend",
        &[body(r"__NEXT_DATA__|/_next/static/", None)],
    ),
    rule(
        "Vue.js",
        "Framework frontend",
        &[body(r"__vue__|data-v-[0-9a-f]{6,}|Vue\.config", None)],
    ),
    rule("Nuxt.js", "Framework frontend", &[body(r"__NUXT__|/_nuxt/", None)]),
    rule(
        "Angular",
        "Framework frontend",
        &[
            body(r#"ng-version="([\d.]+)""#, Some(1)),
            body(r"ng-app|\[ng-version\]", None),
        ],
    ),
    rule("Svelte", "Framework frontend", &[body(r"svelte-[a-z0-9]{6,}", None)]),
    rule(
        "jQuery",
        "Librería JS",
        &[
            body(r"jquery[.-]([\d.]+)(?:\.min)?\.js", Some(1)),
            body(r"jquery\.min\.js|jQuery\.fn\.jquery", None),
        ],
    ),
    rule(
        "Bootstrap",
        "UI Framework",
        &[
            body(r"bootstrap[.-]([\d.]+)(?:\.min)?\.(?:css|js)", Some(1)),
            body(r"bootstrap\.(?:min\.)?(?:css|js)", None),
        ],
    ),
    rule(
        "Tailwind CSS",
        "UI Framework",
        &[body(r"tailwindcss|tailwind\.min\.css", None)],
    ),
    rule(
        "Font Awesome",
        "UI Framework",
        &[body(r"font-awesome|fontawesome[.-](?:min\.)?(?:css|js)", None)],
    ),
    rule("Alpine.js", "Librería JS", &[body(r"alpinejs|x-data=", None)]),
    rule("htmx", "Librería JS", &[body(r"htmx\.(?:min\.)?js|hx-get=|hx-post=", None)]),
    rule(
        "Webpack",
        "Herramientas de build",
        &[body(r"webpackJsonp|__webpack_require__", None)],
    ),
    rule(
        "Vite",
        "Herramientas de build",
        &[body(r"/@vite/client|vite/modulepreload-polyfill", None)],
    ),
    // -- Analytics / marketing -----------------------------------------------
    rule(
        "Google Analytics",
        "Analytics",
        &[body(r"google-analytics\.com/(?:ga|analytics)\.js|gtag\('config'", None)],
    ),
    rule(
        "Google Tag Manager",
        "Analytics",
        &[body(r"googletagmanager\.com/gtm\.js", None)],
    ),
    rule("Hotjar", "Analytics", &[body(r"static\.hotjar\.com", None)]),
    rule("Segment", "Analytics", &[body(r"cdn\.segment\.com/analytics\.js", None)]),
    rule(
        "Facebook Pixel",
        "Analytics",
        &[body(r"connect\.facebook\.net.+fbevents\.js", None)],
    ),
    // -- Seguridad / terceros -------------------------------------------------
    rule("reCAPTCHA", "Seguridad", &[body(r"google\.com/recaptcha", None)]),
    rule("hCaptcha", "Seguridad", &[body(r"hcaptcha\.com", None)]),
    rule(
        "Sentry",
        "Seguridad",
        &[body(r"browser\.sentry-cdn\.com|Sentry\.init", None)],
    ),
    rule("Stripe.js", "Pagos", &[body(r"js\.stripe\.com", None)]),
    // -- CDN / Proxy / Hosting ------------------------------------------------
    rule(
        "Cloudflare",
        "CDN/Proxy",
        &[hdr("CF-Ray", r".+", None), hdr("Server", r"cloudflare", None)],
    ),
    rule(
        "Varnish",
        "CDN/Proxy",
        &[hdr("X-Varnish", r".+", None), hdr("Via", r"varnish", None)],
    ),
    rule(
        "Fastly",
        "CDN/Proxy",
        &[hdr("X-Served-By", r"cache-", None), hdr("X-Fastly-Request-ID", r".+", None)],
    ),
    rule(
        "Akamai",
        "CDN/Proxy",
        &[
            hdr("X-Akamai-Transformed", r".+", None),
            hdr("Server", r"AkamaiGHost", None),
        ],
    ),
    rule(
        "Amazon CloudFront",
        "CDN/Proxy",
        &[hdr("X-Amz-Cf-Id", r".+", None), hdr("Via", r"CloudFront", None)],
    ),
    rule("Amazon S3", "Hosting/PaaS", &[hdr("Server", r"AmazonS3", None)]),
    rule(
        "Vercel",
        "Hosting/PaaS",
        &[hdr("X-Vercel-Id", r".+", None), hdr("Server", r"Vercel", None)],
    ),
    rule(
        "Netlify",
        "Hosting/PaaS",
        &[hdr("X-Nf-Request-Id", r".+", None), hdr("Server", r"Netlify", None)],
    ),
    rule("Heroku", "Hosting/PaaS", &[hdr("Via", r"heroku-router", None)]),
    rule(
        "Firebase Hosting",
        "Hosting/PaaS",
        &[
            hdr("Server", r"Google Frontend", None),
            hdr("X-Firebase-Backend", r".+", None),
        ],
    ),
    rule(
        "Kong Gateway",
        "CDN/Proxy",
        &[hdr("Via", r"kong", None), hdr("X-Kong-Proxy-Latency", r".+", None)],
    ),
    rule(
        "GraphQL",
        "API",
        &[
            body(r#""__typename""#, None),
            hdr("Content-Type", r"application/graphql", None),
        ],
    ),
];

/// Regex de cada check, en el orden de [`RULES`] (`None` en las cookies).
static COMPILED: LazyLock<Vec<Vec<Option<Regex>>>> = LazyLock::new(|| {
    let compile = |check: &Check| match check.kind {
        CheckKind::Cookie => None,
        _ => RegexBuilder::new(check.regex).case_insensitive(true).build().ok(),
    };
    RULES.iter().map(|r| r.checks.iter().map(compile).collect()).collect()
});

#[derive(Clone, Debug, PartialEq)]
struct Finding {
    name: &'static str,
    category: &'static str,
    version: Option<String>,
    evidence: String,
    confidence: &'static str,
}

/// Headers con el nombre en minúsculas.
fn header_map(headers: Option<&Value>) -> HashMap<String, String> {
    let Some(map) = headers.and_then(Value::as_object) else { return HashMap::new() };
    map.iter()
        .map(|(k, v)| {
            let text: Vec<_> = crate::rawhttp::header_values(v).collect();
            (k.to_lowercase(), text.join(", "))
        })
        .collect()
}

fn cookie_names(header: Option<&String>) -> HashSet<&str> {
    let parts = header.map_or("", String::as_str).split([';', ',']);
    parts
        .map(|part| part.split('=').next().unwrap_or_default().trim())
        .filter(|name| !name.is_empty())
        .collect()
}

/// Netloc de la URL (con puerto y credenciales), o la URL si no lo tiene.
fn host_of(url: &str) -> &str {
    let netloc =
        if url.contains("://") { crate::rawhttp::split_url(url).0 } else { "" };
    if netloc.is_empty() { url } else { netloc }
}

/// Un hallazgo por regla como mucho: gana el primer check que coincide.
fn detect_profile(d: &RequestDetail) -> Vec<Finding> {
    let response = header_map(d.response_headers.as_ref());
    let request = header_map(Some(&d.headers));
    let body = d.response_body.as_deref().unwrap_or_default();
    let mut cookies = cookie_names(request.get("cookie"));
    cookies.extend(cookie_names(response.get("set-cookie")));

    let detect = |check: &Check, regex: &Option<Regex>| {
        let (source, haystack, confidence) = match check.kind {
            CheckKind::Cookie => {
                let evidence = format!("cookie: {}", check.key);
                return cookies.contains(check.key).then_some((None, evidence, "Alta"));
            }
            CheckKind::Header => {
                let value = response.get(&check.key.to_lowercase())?;
                (format!("header:{}", check.key), value.as_str(), "Alta")
            }
            CheckKind::Body => ("body:body".to_string(), body, "Media"),
        };
        if haystack.is_empty() {
            return None;
        }
        let caps = regex.as_ref()?.captures(haystack)?;
        let version = check.version_group.and_then(|g| caps.get(g));
        let version = version.map(|m| m.as_str().to_string()).filter(|v| !v.is_empty());
        let snippet: String = caps[0].chars().take(60).collect();
        Some((version, format!("{source} ~ {snippet}"), confidence))
    };
    let finding = |(rule, regexes): (&Rule, &Vec<Option<Regex>>)| {
        let mut checks = rule.checks.iter().zip(regexes);
        let (version, evidence, confidence) = checks.find_map(|(c, r)| detect(c, r))?;
        let Rule { name, category, .. } = *rule;
        Some(Finding { name, category, version, evidence, confidence })
    };
    RULES.iter().zip(COMPILED.iter()).filter_map(finding).collect()
}

// ---------------------------------------------------------------------------
// Análisis en segundo plano
// ---------------------------------------------------------------------------

/// Tecnologías detectadas en un request.
type Found = (String, Vec<Finding>);

/// Baja el detalle de un request y lo analiza fuera de los hilos de red.
async fn analyse(api: ApiClient, id: i64) -> Option<Found> {
    let path = format!("/api/v2/requests/{id}/detail");
    let detail: RequestDetail = api.get(&path).await.ok()?;
    let work = move || (host_of(&detail.url).to_string(), detect_profile(&detail));
    tokio::task::spawn_blocking(work).await.ok()
}

/// Escaneo del historial en curso. Cada uno tiene su propio progreso.
struct Scan {
    done: Arc<AtomicUsize>,
    total: Arc<AtomicUsize>,
    cancel: Arc<AtomicBool>,
    found: Receiver<Found>,
    end: Option<Receiver<Result<Value, String>>>,
}

impl Drop for Scan {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

impl Scan {
    fn start(ctx: &AppCtx, scope_only: bool) -> Self {
        let (found_tx, found) = channel();
        let (end_tx, end) = channel();
        let scan = Self {
            done: Arc::default(),
            total: Arc::default(),
            cancel: Arc::default(),
            found,
            end: Some(end),
        };
        let (done, total) = (scan.done.clone(), scan.total.clone());
        let cancel = scan.cancel.clone();
        crate::bridge::fetch(&ctx.cmd, end_tx, move |api| {
            Box::pin(run_scan(api, scope_only, found_tx, done, total, cancel))
        });
        scan
    }
}

async fn run_scan(
    api: ApiClient,
    scope_only: bool,
    found: Sender<Found>,
    done: Arc<AtomicUsize>,
    total: Arc<AtomicUsize>,
    cancel: Arc<AtomicBool>,
) -> Result<Value, ApiError> {
    let body =
        json!({ "page": 1, "page_size": 100_000_000, "in_scope_only": scope_only });
    let list: SearchResponse = api.post("/api/requests/search", &body).await?;
    let is_http = |kind: &str| matches!(kind, "" | "http");
    let requests = list.requests.iter().filter(|r| is_http(&r.request_type));
    let ids: Vec<i64> = requests.map(|r| r.id).collect();
    total.store(ids.len(), Ordering::Relaxed);
    let mut results =
        stream::iter(ids).map(|id| analyse(api.clone(), id)).buffer_unordered(8);
    while let Some(result) = results.next().await {
        if cancel.load(Ordering::Relaxed) {
            break;
        }
        done.fetch_add(1, Ordering::Relaxed);
        if result.is_some_and(|r| found.send(r).is_err()) {
            break;
        }
    }
    Ok(Value::Null)
}

/// Request nuevo que hay que analizar, según los filtros de la tab.
fn live_id(msg: &WsMessage, scope_only: bool) -> Option<i64> {
    let data = &msg.data;
    let http = data["request_type"].as_str().unwrap_or("http") == "http";
    let in_scope = !scope_only || data["in_scope"] != false;
    if msg.kind == "new_request" && http && in_scope {
        data["id"].as_i64()
    } else {
        None
    }
}

// ---------------------------------------------------------------------------
// Tab
// ---------------------------------------------------------------------------

const COLUMNS: &[&str] = &[
    "Host",
    "Tecnología",
    "Categoría",
    "Versión",
    "Confianza",
    "Evidencia",
    "Vistas",
    "Última vez",
];

struct ProfileRow {
    host: String,
    name: &'static str,
    category: &'static str,
    version: Option<String>,
    confidence: &'static str,
    evidence: String,
    count: u32,
    last_seen: String,
}

impl ProfileRow {
    fn matches(&self, needle: &str) -> bool {
        let fields = [self.host.as_str(), self.name, self.category];
        needle.is_empty() || fields.iter().any(|f| f.to_lowercase().contains(needle))
    }

    fn compare(&self, other: &Self, column: usize) -> Order {
        match column {
            0 => self.host.cmp(&other.host),
            1 => self.name.cmp(other.name),
            2 => self.category.cmp(other.category),
            3 => self.version.cmp(&other.version),
            4 => self.confidence.cmp(other.confidence),
            5 => self.evidence.cmp(&other.evidence),
            6 => self.count.cmp(&other.count),
            _ => self.last_seen.cmp(&other.last_seen),
        }
    }
}

type Key = (String, &'static str);

pub struct AssetProfileTab {
    profiles: BTreeMap<Key, ProfileRow>,
    hosts: usize,
    /// Claves filtradas y ordenadas.
    rows: Vec<Key>,
    dirty: bool,
    sort: Sort,
    filter: String,
    auto: bool,
    scope_only: bool,
    scan: Option<Scan>,
    /// Requests capturados pendientes de analizar.
    live: Vec<i64>,
    live_found: Option<Receiver<Found>>,
    project: Option<String>,
}

impl AssetProfileTab {
    pub fn new() -> Self {
        Self {
            profiles: BTreeMap::new(),
            hosts: 0,
            rows: Vec::new(),
            dirty: false,
            sort: None,
            filter: String::new(),
            auto: true,
            scope_only: true,
            scan: None,
            live: Vec::new(),
            live_found: None,
            project: None,
        }
    }

    fn upsert(&mut self, host: &str, f: Finding) {
        if host.is_empty() {
            return;
        }
        let key = (host.to_string(), f.name);
        let row = self.profiles.entry(key).or_insert_with(|| ProfileRow {
            host: host.to_string(),
            name: f.name,
            category: f.category,
            version: None,
            confidence: f.confidence,
            evidence: String::new(),
            count: 0,
            last_seen: String::new(),
        });
        row.count += 1;
        row.last_seen = chrono::Local::now().format("%H:%M:%S").to_string();
        row.version = f.version.or(row.version.take());
        row.evidence = f.evidence;
        self.dirty = true;
    }

    fn clear(&mut self) {
        self.profiles.clear();
        self.refresh_rows();
    }

    fn refresh_rows(&mut self) {
        self.dirty = false;
        let hosts: HashSet<&str> = self.profiles.keys().map(|k| k.0.as_str()).collect();
        self.hosts = hosts.len();
        let needle = self.filter.trim().to_lowercase();
        let mut rows: Vec<(&Key, &ProfileRow)> =
            self.profiles.iter().filter(|(_, r)| r.matches(&needle)).collect();
        if let Some((column, ascending)) = self.sort {
            rows.sort_by(|a, b| directed(a.1.compare(b.1, column), ascending));
        }
        self.rows = rows.into_iter().map(|(key, _)| key.clone()).collect();
    }

    fn change_project(&mut self, ctx: &AppCtx) {
        let had_project = self.project.is_some();
        self.project = ctx.current_project.clone();
        // El primer proyecto llega después que el tráfico del arranque: solo se
        // descarta lo pendiente al cambiar de uno a otro.
        if had_project {
            self.scan = None;
            self.live.clear();
            self.live_found = None;
            self.clear();
        }
    }

    fn drain_scan(&mut self, ctx: &AppCtx) {
        let Some(scan) = &mut self.scan else { return };
        // Primero el final: lo enviado antes ya está en el otro canal.
        let end = take(&mut scan.end);
        let finished = scan.end.is_none();
        let found: Vec<Found> = scan.found.try_iter().collect();
        self.add(found);
        if finished {
            self.scan = None;
        }
        if let Some(Err(e)) = end {
            ctx.notify(format!("Asset Profile: {e}"));
        }
    }

    fn add(&mut self, found: Vec<Found>) {
        for (host, findings) in found {
            for f in findings {
                self.upsert(&host, f);
            }
        }
    }

    /// Analiza lo capturado, de una tanda en una tanda.
    fn drain_live(&mut self, ctx: &AppCtx) {
        if let Some(rx) = &self.live_found {
            let mut found = Vec::new();
            let ended = loop {
                match rx.try_recv() {
                    Ok(f) => found.push(f),
                    Err(e) => break e == std::sync::mpsc::TryRecvError::Disconnected,
                }
            };
            self.add(found);
            if ended {
                self.live_found = None;
            }
        }
        if self.live.is_empty() || self.live_found.is_some() || self.project.is_none() {
            return;
        }
        let ids = std::mem::take(&mut self.live);
        let (tx, rx) = channel();
        self.live_found = Some(rx);
        crate::bridge::fetch(&ctx.cmd, channel().0, move |api| {
            Box::pin(async move {
                let mut results =
                    stream::iter(ids).map(|id| analyse(api.clone(), id)).buffered(4);
                while let Some(result) = results.next().await {
                    if result.is_some_and(|r| tx.send(r).is_err()) {
                        break;
                    }
                }
                Ok(Value::Null)
            })
        });
    }

    fn controls(&mut self, ui: &mut egui::Ui, ctx: &AppCtx) {
        ui.horizontal_wrapped(|ui| {
            let idle = self.scan.is_none();
            let start = egui::Button::new("Analizar historial");
            if ui.add_enabled(idle && self.project.is_some(), start).clicked() {
                self.scan = Some(Scan::start(ctx, self.scope_only));
            }
            if ui.add_enabled(!idle, egui::Button::new("Detener")).clicked() {
                if let Some(scan) = &self.scan {
                    scan.cancel.store(true, Ordering::Relaxed);
                }
            }
            if ui.button("Limpiar").clicked() {
                self.clear();
            }
            ui.separator();
            ui.checkbox(&mut self.auto, "Auto-detectar tráfico nuevo");
            ui.checkbox(&mut self.scope_only, "Solo scope");
            let filter = egui::TextEdit::singleline(&mut self.filter)
                .hint_text("filtrar host o tecnología…")
                .desired_width(220.0);
            self.dirty |= ui.add(filter).changed();
        });
    }

    fn summary(&self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.label(match self.profiles.len() {
                0 => "0 hosts perfilados".to_string(),
                n => format!("{} hosts · {n} tecnologías detectadas", self.hosts),
            });
            let Some(scan) = &self.scan else { return };
            let done = scan.done.load(Ordering::Relaxed);
            let total = scan.total.load(Ordering::Relaxed);
            let bar = egui::ProgressBar::new(done as f32 / total.max(1) as f32);
            ui.add(bar.text(format!("{done}/{total}")));
            ui.ctx().request_repaint_after(Duration::from_millis(200));
        });
    }

    fn table(&mut self, ui: &mut egui::Ui) {
        use egui_extras::Column as Col;
        ui.style_mut().interaction.selectable_labels = false;
        let mut sort = self.sort;
        let column = |width: f32| Col::initial(width).at_least(45.0).resizable(true);
        egui_extras::TableBuilder::new(ui)
            .id_salt("asset_profile_table")
            .striped(true)
            .cell_layout(egui::Layout::left_to_right(egui::Align::Center))
            .column(column(180.0).clip(true))
            .column(column(140.0).clip(true))
            .column(column(140.0).clip(true))
            .column(column(70.0).clip(true))
            .column(column(80.0).clip(true))
            .column(Col::remainder().at_least(120.0).clip(true))
            .column(Col::initial(65.0))
            .column(Col::initial(90.0))
            .auto_shrink([false, false])
            .min_scrolled_height(0.0)
            .header(20.0, |mut row| sort_header(&mut row, COLUMNS, &mut sort))
            .body(|body| {
                body.rows(20.0, self.rows.len(), |mut row| {
                    let Some(r) = self.profiles.get(&self.rows[row.index()]) else {
                        return;
                    };
                    let mut cell = |text: egui::RichText| {
                        row.col(|ui| {
                            ui.add(egui::Label::new(text).truncate());
                        });
                    };
                    let text = |t: &str| egui::RichText::new(t);
                    cell(text(&r.host).monospace());
                    cell(text(r.name));
                    cell(text(r.category).color(category_color(r.category)));
                    cell(text(r.version.as_deref().unwrap_or("—")).monospace());
                    cell(text(r.confidence));
                    cell(text(&r.evidence).monospace());
                    cell(text(&r.count.to_string()));
                    cell(text(&r.last_seen).monospace());
                });
            });
        if sort != self.sort {
            self.sort = sort;
            self.refresh_rows();
        }
    }
}

impl Tab for AssetProfileTab {
    fn tick(&mut self, ctx: &AppCtx) {
        if ctx.current_project != self.project {
            self.change_project(ctx);
        }
        self.drain_scan(ctx);
        self.drain_live(ctx);
    }

    fn on_ws(&mut self, msg: &WsMessage) {
        if self.auto {
            self.live.extend(live_id(msg, self.scope_only));
        }
    }

    fn ui(&mut self, ui: &mut egui::Ui, ctx: &AppCtx) {
        self.controls(ui, ctx);
        if self.dirty {
            self.refresh_rows();
        }
        self.summary(ui);
        ui.separator();
        if self.profiles.is_empty() {
            ui.weak(
                "Sin perfiles todavía. \"Analizar historial\" recorre las requests \
                 capturadas.",
            );
            return;
        }
        self.table(ui);
    }
}

fn category_color(category: &str) -> egui::Color32 {
    let t = crate::theme::current();
    match category {
        "Servidor web" | "Pagos" => t.orange,
        "Lenguaje/Backend" | "API" => t.accent,
        "Framework backend" => t.purple,
        "Framework frontend" | "Librería JS" | "UI Framework" => t.green,
        "CMS" | "Seguridad" => t.red,
        "CDN/Proxy" | "Hosting/PaaS" => t.cyan,
        _ => t.txt2,
    }
}

#[cfg(test)]
mod tests {
    use super::super::webhook_site::testing::{app, render};
    use super::*;

    fn message(data: Value) -> WsMessage {
        WsMessage { kind: "new_request".into(), data }
    }

    fn finding(version: Option<&str>) -> Finding {
        Finding {
            name: "nginx",
            category: "Servidor web",
            version: version.map(Into::into),
            evidence: "e".into(),
            confidence: "Alta",
        }
    }

    #[test]
    fn every_rule_regex_compiles() {
        for (rule, regexes) in RULES.iter().zip(COMPILED.iter()) {
            for (check, regex) in rule.checks.iter().zip(regexes) {
                let cookie = matches!(check.kind, CheckKind::Cookie);
                assert_eq!(regex.is_none(), cookie, "{}", rule.name);
            }
        }
    }

    #[test]
    fn detects_headers_cookies_and_body() {
        let d = RequestDetail {
            headers: json!({"Cookie": "PHPSESSID=1; a=2"}),
            response_headers: Some(json!({"SERVER": "nginx/1.25.3"})),
            response_body: Some("<script src=/_next/static/x.js>".into()),
            ..Default::default()
        };
        let found = detect_profile(&d);
        let summary: Vec<(&str, Option<&str>, &str)> = found
            .iter()
            .map(|f| (f.name, f.version.as_deref(), f.evidence.as_str()))
            .collect();
        assert_eq!(
            summary,
            [
                ("nginx", Some("1.25.3"), "header:Server ~ nginx/1.25.3"),
                ("PHP", None, "cookie: PHPSESSID"),
                ("Next.js", None, "body:body ~ /_next/static/"),
            ]
        );
    }

    #[test]
    fn host_keeps_the_whole_netloc() {
        assert_eq!(host_of("https://u:p@h:443/a?b"), "u:p@h:443");
        assert_eq!(host_of("sin-esquema/x"), "sin-esquema/x");
    }

    /// Regresión: se perdía lo capturado antes de abrir la tab por primera vez.
    #[test]
    fn live_traffic_survives_the_first_project() {
        let mut tab = AssetProfileTab::new();
        tab.on_ws(&message(json!({"id": 1, "in_scope": true})));
        tab.change_project(&app(Some("a")));
        assert_eq!(tab.live, [1]);
        tab.upsert("h", finding(None));
        tab.change_project(&app(Some("b")));
        assert!(tab.live.is_empty() && tab.profiles.is_empty());
    }

    #[test]
    fn live_filters() {
        let mut tab = AssetProfileTab::new();
        tab.on_ws(&message(json!({"id": 1, "request_type": "websocket"})));
        tab.on_ws(&message(json!({"id": 2, "in_scope": false})));
        assert!(tab.live.is_empty());
        tab.scope_only = false;
        tab.on_ws(&message(json!({"id": 2, "in_scope": false})));
        // Con "Auto" desactivado se descarta, no se encola.
        tab.auto = false;
        tab.on_ws(&message(json!({"id": 3})));
        assert_eq!(tab.live, [2]);
    }

    #[test]
    fn upsert_counts_and_filter_includes_category() {
        let mut tab = AssetProfileTab::new();
        tab.upsert("h", finding(Some("1.0")));
        tab.upsert("h", finding(None));
        tab.filter = "servidor".into();
        tab.refresh_rows();
        assert_eq!((tab.rows.len(), tab.hosts), (1, 1));
        let row = &tab.profiles[&tab.rows[0]];
        assert_eq!((row.count, row.version.as_deref()), (2, Some("1.0")));
        assert!(render(&mut tab).contains("1 hosts · 1 tecnologías detectadas"));
    }
}
