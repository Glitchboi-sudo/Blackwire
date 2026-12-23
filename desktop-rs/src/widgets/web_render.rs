//! Vista **Render**: la página tal como la dibuja un navegador, como imagen.
//!
//! Chromium (headless, perfil temporal, con su sandbox) la dibuja y la app solo
//! recibe un PNG. El HTML interceptado es hostil, así que:
//!
//! - JavaScript está desactivado por tres vías (Blink, CDP y CSP añadida).
//! - Chromium no tiene red: proxy muerto y DNS anulado. Cada petición pasa por
//!   aquí; solo se sirve el documento capturado y el resto se rechaza.
//! - Las hojas de estilo, imágenes y fuentes externas solo se piden si el
//!   usuario lo pulsa para esa página. Las descarga la app, sin cookies.

use std::collections::HashSet;
use std::process::Stdio;
use std::sync::mpsc::{Receiver, TryRecvError, channel};
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use base64::Engine;
use base64::engine::general_purpose::STANDARD as B64;
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::sync::{mpsc, oneshot};
use tokio_tungstenite::tungstenite::{Message, protocol::WebSocketConfig};

/// Origen de las páginas cuya URL no se conoce (`.invalid` nunca resuelve).
const NO_URL: &str = "https://preview.invalid/";
const WIDTH: u32 = 1280;
const VIEWPORT_HEIGHT: u32 = 800;
const MAX_HEIGHT: u32 = 8000;
const TOTAL_TIMEOUT: Duration = Duration::from_secs(40);
const LOAD_OFFLINE: Duration = Duration::from_secs(5);
const LOAD_EXTERNAL: Duration = Duration::from_secs(15);
const FETCH_TIMEOUT: Duration = Duration::from_secs(8);
const MAX_RESOURCE: usize = 10 * 1024 * 1024;
const MAX_RESOURCES: usize = 200;
/// Se suma a la CSP propia de la página: el navegador aplica las dos.
const LOCKDOWN_CSP: &str = "script-src 'none'; object-src 'none'; frame-src 'none'; \
     worker-src 'none'; connect-src 'none'; form-action 'none'; manifest-src 'none'";
const USER_AGENT: &str = "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 \
     (KHTML, like Gecko) Chrome/140.0.0.0 Safari/537.36";

#[derive(Clone, PartialEq, Eq, Hash)]
pub struct Page {
    pub url: String,
    pub html: String,
    /// CSP de la respuesta: también decide qué estilos se aplican.
    pub csp: Vec<String>,
}

impl Page {
    /// Página de un mensaje HTTP; `None` si el body no es HTML.
    pub fn new(head: &str, body: &str, url: Option<&str>) -> Option<Self> {
        let header = |name: &'static str| {
            head.lines().skip(1).filter_map(move |l| {
                let (k, v) = l.split_once(':')?;
                k.trim().eq_ignore_ascii_case(name).then(|| v.trim().to_string())
            })
        };
        let declared = header("content-type").next().map(|t| t.to_ascii_lowercase());
        let html = match declared {
            Some(t) => t.contains("html"),
            None => looks_like_html(body),
        };
        if !html || body.trim().is_empty() {
            return None;
        }
        let url = url
            .and_then(|u| url::Url::parse(u).ok())
            .filter(|u| matches!(u.scheme(), "http" | "https") && u.host().is_some())
            .map_or_else(|| NO_URL.to_string(), Into::into);
        Some(Self {
            url,
            html: body.to_string(),
            csp: header("content-security-policy").collect(),
        })
    }
}

fn looks_like_html(body: &str) -> bool {
    let start: String =
        body.trim_start().chars().take(2048).collect::<String>().to_ascii_lowercase();
    start.starts_with('<')
        && ["<!doctype html", "<html", "<head", "<body", "<div", "<p", "<h1", "<table"]
            .iter()
            .any(|t| start.contains(t))
}

struct Job {
    rx: Receiver<Result<egui::ColorImage, String>>,
    /// Al soltarlo se cancela el dibujo y se cierra Chromium.
    _cancel: oneshot::Sender<()>,
}

#[derive(Default)]
pub struct WebRender {
    page: Option<Page>,
    external: bool,
    actual_size: bool,
    job: Option<Job>,
    texture: Option<egui::TextureHandle>,
    /// La página no pinta nada (p. ej. solo carga scripts).
    blank: bool,
    error: Option<String>,
}

impl WebRender {
    /// Dibuja la página. Devuelve `false` si no se pudo, o salió vacía, y
    /// toca la vista simple.
    pub fn show(&mut self, ui: &mut egui::Ui, page: &Page) -> bool {
        if self.page.as_ref() != Some(page) {
            self.page = Some(page.clone());
            // El permiso para usar la red es de una página, no de las siguientes.
            self.external = false;
            self.start(ui.ctx());
        }
        self.poll(ui.ctx());
        ui.horizontal_wrapped(|ui| {
            let load = egui::Button::new("Cargar CSS e imágenes externas");
            let ready = !self.external && page.url != NO_URL;
            if ui
                .add_enabled(ready, load)
                .on_hover_text(
                    "Pide a sus servidores las hojas de estilo, imágenes y fuentes de \
                     esta página, directamente desde tu equipo y sin cookies. \
                     Nunca carga scripts.",
                )
                .clicked()
            {
                self.external = true;
                self.start(ui.ctx());
            }
            ui.checkbox(&mut self.actual_size, "100 %")
                .on_hover_text("Tamaño real en vez de ajustar al panel");
            if self.job.is_some() {
                ui.spinner();
            }
            ui.weak(if self.external { "Sin JavaScript" } else { "Sin JavaScript ni red" });
        });
        if let Some(e) = &self.error {
            ui.colored_label(crate::theme::current().orange, format!("Vista simple: {e}"));
            return false;
        }
        let Some(texture) = &self.texture else { return true };
        if self.blank {
            ui.label(
                "Esta página no dibuja nada por sí sola: su contenido lo pone \
                 JavaScript o un iframe, que aquí están bloqueados. El HTML completo \
                 está en Pretty y Raw; si contiene texto, se muestra debajo.",
            );
            return false;
        }
        let scroll = if self.actual_size {
            egui::ScrollArea::both()
        } else {
            egui::ScrollArea::vertical()
        };
        scroll.id_salt("web_render").auto_shrink([false, false]).show(ui, |ui| {
            let mut size = texture.size_vec2();
            if !self.actual_size {
                size *= (ui.available_width() / size.x).min(1.0);
            }
            ui.image((texture.id(), size));
        });
        true
    }

    fn start(&mut self, ctx: &egui::Context) {
        self.texture = None;
        self.error = None;
        self.job = None;
        let Some(page) = self.page.clone() else { return };
        let external = self.external;
        let max_side = ctx.input(|i| i.max_texture_side) as u32;
        let (tx, rx) = channel();
        let (cancel, cancelled) = oneshot::channel::<()>();
        let ctx = ctx.clone();
        let spawned = std::thread::Builder::new().name("render".into()).spawn(move || {
            let result = run(page, external, max_side, cancelled);
            if let Some(result) = result {
                let _ = tx.send(result.map_err(|e| format!("{e:#}")));
                ctx.request_repaint();
            }
        });
        match spawned {
            Ok(_) => self.job = Some(Job { rx, _cancel: cancel }),
            Err(e) => self.error = Some(e.to_string()),
        }
    }

    fn poll(&mut self, ctx: &egui::Context) {
        let Some(job) = &self.job else { return };
        match job.rx.try_recv() {
            Err(TryRecvError::Empty) => return,
            Ok(Ok(image)) => {
                self.blank = is_blank(&image);
                let options = egui::TextureOptions::LINEAR;
                self.texture = Some(ctx.load_texture("web_render", image, options));
            }
            Ok(Err(e)) => self.error = Some(e),
            Err(TryRecvError::Disconnected) => {
                self.error = Some("el dibujo se interrumpió".into());
            }
        }
        self.job = None;
    }
}

fn is_blank(image: &egui::ColorImage) -> bool {
    image.pixels.windows(2).all(|p| p[0] == p[1])
}

/// Ejecuta el dibujo en este hilo; `None` si se canceló.
fn run(
    page: Page,
    external: bool,
    max_side: u32,
    cancelled: oneshot::Receiver<()>,
) -> Option<Result<egui::ColorImage>> {
    let rt = match tokio::runtime::Builder::new_current_thread().enable_all().build() {
        Ok(rt) => rt,
        Err(e) => return Some(Err(e.into())),
    };
    rt.block_on(async {
        tokio::select! {
            _ = cancelled => None,
            r = tokio::time::timeout(TOTAL_TIMEOUT, draw(&page, external, max_side)) => {
                Some(r.unwrap_or_else(|_| Err(anyhow!("Chromium tardó demasiado"))))
            }
        }
    })
}

async fn draw(page: &Page, external: bool, max_side: u32) -> Result<egui::ColorImage> {
    let browser = crate::browser::find_browser()
        .context("instala Chromium o Chrome para verla como en un navegador")?;
    let profile = tempfile::Builder::new().prefix("blackwire-render-").tempdir()?;
    let mut child = tokio::process::Command::new(browser)
        .args([
            "--headless",
            "--remote-debugging-port=0",
            "--no-first-run",
            "--no-default-browser-check",
            "--disable-extensions",
            "--disable-sync",
            "--disable-background-networking",
            "--disable-component-update",
            "--disable-default-apps",
            "--disable-gpu",
            "--hide-scrollbars",
            "--mute-audio",
            "--blink-settings=scriptEnabled=false",
            "--host-resolver-rules=MAP * ~NOTFOUND",
            "--proxy-server=http://127.0.0.1:9",
            "--proxy-bypass-list=<-loopback>",
        ])
        .arg(format!("--user-data-dir={}", profile.path().display()))
        .arg("about:blank")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .context("no se pudo abrir Chromium")?;
    let png = async {
        let mut lines = BufReader::new(child.stderr.take().context("stderr")?).lines();
        let endpoint = loop {
            let line = lines.next_line().await?.context("Chromium se cerró al abrir")?;
            if let Some(url) = line.strip_prefix("DevTools listening on ") {
                break url.trim().to_string();
            }
        };
        // Seguir leyendo: con la tubería llena, Chromium se bloquearía.
        tokio::spawn(async move { while let Ok(Some(_)) = lines.next_line().await {} });
        capture(&endpoint, page, external, max_side).await
    }
    .await;
    // Cerrar antes de que `profile` borre su carpeta.
    let _ = child.kill().await;
    let image = image::load_from_memory_with_format(&png?, image::ImageFormat::Png)?
        .to_rgba8();
    let size = [image.width() as usize, image.height() as usize];
    Ok(egui::ColorImage::from_rgba_unmultiplied(size, image.as_raw()))
}

type Socket = tokio_tungstenite::WebSocketStream<
    tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
>;

/// Conexión CDP que atiende las peticiones interceptadas mientras espera.
struct Cdp<'a> {
    ws: Socket,
    next_id: u64,
    session: Option<String>,
    page: &'a Page,
    served: bool,
    loaded: bool,
    client: Option<reqwest::Client>,
    seen: usize,
    done_tx: mpsc::UnboundedSender<(String, Option<Resource>)>,
    done_rx: mpsc::UnboundedReceiver<(String, Option<Resource>)>,
    pending: HashSet<String>,
}

struct Resource {
    content_type: String,
    body: Vec<u8>,
}

async fn capture(
    endpoint: &str,
    page: &Page,
    external: bool,
    max_side: u32,
) -> Result<Vec<u8>> {
    // Una captura larga no cabe en el límite de trama por defecto.
    let config =
        WebSocketConfig::default().max_frame_size(None).max_message_size(None);
    let (ws, _) =
        tokio_tungstenite::connect_async_with_config(endpoint, Some(config), false)
            .await?;
    let (done_tx, done_rx) = mpsc::unbounded_channel();
    let mut cdp = Cdp {
        ws,
        next_id: 0,
        session: None,
        page,
        served: false,
        loaded: false,
        client: if external { Some(client(&page.url)?) } else { None },
        seen: 0,
        done_tx,
        done_rx,
        pending: HashSet::new(),
    };
    cdp.call("Browser.setDownloadBehavior", json!({ "behavior": "deny" })).await?;
    let target = cdp.call("Target.createTarget", json!({ "url": "about:blank" })).await?;
    let attach = json!({ "targetId": target["targetId"], "flatten": true });
    let session = cdp.call("Target.attachToTarget", attach).await?;
    cdp.session = session["sessionId"].as_str().map(Into::into);
    // Todo esto tiene que estar activo antes de cargar nada.
    cdp.call("Emulation.setScriptExecutionDisabled", json!({ "value": true })).await?;
    cdp.call("Fetch.enable", json!({ "patterns": [{ "urlPattern": "*" }] })).await?;
    cdp.call("Page.enable", json!({})).await?;
    let metrics = json!({
        "width": WIDTH, "height": VIEWPORT_HEIGHT,
        "deviceScaleFactor": 1, "mobile": false,
    });
    cdp.call("Emulation.setDeviceMetricsOverride", metrics).await?;
    let nav = cdp.call("Page.navigate", json!({ "url": page.url })).await?;
    if let Some(e) = nav["errorText"].as_str().filter(|e| !e.is_empty()) {
        bail!("Chromium no pudo abrir la página: {e}");
    }
    // Si un recurso no llega, se dibuja lo que haya.
    let limit = if external { LOAD_EXTERNAL } else { LOAD_OFFLINE };
    if let Ok(r) = tokio::time::timeout(limit, cdp.wait_load()).await {
        r?;
    }
    let layout = cdp.call("Page.getLayoutMetrics", json!({})).await?;
    let content = layout["cssContentSize"]["height"].as_f64().unwrap_or(0.0) as u32;
    let height = content.clamp(VIEWPORT_HEIGHT, MAX_HEIGHT.min(max_side.max(1024)));
    let shot = json!({
        "format": "png",
        "captureBeyondViewport": true,
        "clip": { "x": 0, "y": 0, "width": WIDTH, "height": height, "scale": 1 },
    });
    let shot = cdp.call("Page.captureScreenshot", shot).await?;
    Ok(B64.decode(shot["data"].as_str().context("captura vacía")?)?)
}

impl Cdp<'_> {
    async fn send(&mut self, method: &str, params: Value) -> Result<u64> {
        self.next_id += 1;
        let mut msg = json!({ "id": self.next_id, "method": method, "params": params });
        if let Some(s) = &self.session {
            msg["sessionId"] = json!(s);
        }
        self.ws.send(Message::text(msg.to_string())).await?;
        Ok(self.next_id)
    }

    async fn call(&mut self, method: &str, params: Value) -> Result<Value> {
        let id = self.send(method, params).await?;
        loop {
            let Some(mut msg) = self.step().await? else { continue };
            if msg["id"].as_u64() != Some(id) {
                continue;
            }
            if let Some(e) = msg["error"]["message"].as_str() {
                bail!("{method}: {e}");
            }
            return Ok(msg["result"].take());
        }
    }

    async fn wait_load(&mut self) -> Result<()> {
        while !self.loaded || !self.pending.is_empty() {
            self.step().await?;
        }
        Ok(())
    }

    /// Procesa un evento; devuelve el mensaje de Chromium si lo hubo.
    async fn step(&mut self) -> Result<Option<Value>> {
        tokio::select! {
            Some((id, resource)) = self.done_rx.recv() => {
                self.pending.remove(&id);
                match resource {
                    Some(r) => {
                        let headers = vec![
                            ("Content-Type", r.content_type),
                            // Las fuentes se piden con CORS.
                            ("Access-Control-Allow-Origin", "*".into()),
                        ];
                        self.fulfill(&id, headers, &r.body).await?;
                    }
                    None => self.block(&id).await?,
                }
                Ok(None)
            }
            msg = self.ws.next() => {
                let text = match msg.context("Chromium se cerró")?? {
                    Message::Text(t) => t,
                    Message::Close(_) => bail!("Chromium se cerró"),
                    _ => return Ok(None),
                };
                let msg: Value = serde_json::from_str(&text)?;
                match msg["method"].as_str() {
                    Some("Fetch.requestPaused") => self.request(&msg["params"]).await?,
                    Some("Page.loadEventFired") => self.loaded = self.served,
                    _ => {}
                }
                Ok(Some(msg))
            }
        }
    }

    async fn request(&mut self, p: &Value) -> Result<()> {
        let id = p["requestId"].as_str().unwrap_or_default().to_string();
        let kind = p["resourceType"].as_str().unwrap_or_default();
        // Solo el primer documento; después serían iframes o redirecciones.
        if kind == "Document" && !self.served {
            self.served = true;
            let mut headers = vec![
                ("Content-Type", "text/html; charset=utf-8".to_string()),
                ("Content-Security-Policy", LOCKDOWN_CSP.to_string()),
            ];
            let own = self.page.csp.iter().cloned();
            headers.extend(own.map(|v| ("Content-Security-Policy", v)));
            return self.fulfill(&id, headers, self.page.html.as_bytes()).await;
        }
        let url = url::Url::parse(p["request"]["url"].as_str().unwrap_or_default()).ok();
        let client = self.client.clone().filter(|_| {
            p["request"]["method"] == "GET"
                && matches!(kind, "Stylesheet" | "Image" | "Font")
                && self.seen < MAX_RESOURCES
        });
        match (client, url) {
            (Some(client), Some(url)) if allowed(&url, &self.page.url) => {
                self.seen += 1;
                self.pending.insert(id.clone());
                let tx = self.done_tx.clone();
                tokio::spawn(async move {
                    let _ = tx.send((id, download(&client, url).await));
                });
                Ok(())
            }
            _ => self.block(&id).await,
        }
    }

    async fn fulfill(
        &mut self,
        id: &str,
        headers: Vec<(&str, String)>,
        body: &[u8],
    ) -> Result<()> {
        let headers: Vec<Value> =
            headers.into_iter().map(|(n, v)| json!({ "name": n, "value": v })).collect();
        let params = json!({
            "requestId": id,
            "responseCode": 200,
            "responseHeaders": headers,
            "body": B64.encode(body),
        });
        self.send("Fetch.fulfillRequest", params).await.map(drop)
    }

    async fn block(&mut self, id: &str) -> Result<()> {
        // "Aborted" deja la página actual en pantalla si era una navegación.
        let params = json!({ "requestId": id, "errorReason": "Aborted" });
        self.send("Fetch.failRequest", params).await.map(drop)
    }
}

/// Una página ajena no puede hacer que la app pida nada a servicios locales.
fn allowed(url: &url::Url, page: &str) -> bool {
    if !matches!(url.scheme(), "http" | "https") {
        return false;
    }
    let local = match url.host() {
        None => return false,
        Some(url::Host::Domain(d)) => d == "localhost" || d.ends_with(".localhost"),
        Some(url::Host::Ipv4(ip)) => ip.is_loopback() || ip.is_unspecified(),
        Some(url::Host::Ipv6(ip)) => {
            ip.is_loopback()
                || ip.is_unspecified()
                || ip.to_ipv4_mapped().is_some_and(|v4| v4.is_loopback())
        }
    };
    let same_origin =
        url::Url::parse(page).is_ok_and(|p| p.origin() == url.origin());
    !local || same_origin
}

fn client(page: &str) -> Result<reqwest::Client> {
    let page = page.to_string();
    let redirect = reqwest::redirect::Policy::custom(move |attempt| {
        if attempt.previous().len() > 5 || !allowed(attempt.url(), &page) {
            attempt.stop()
        } else {
            attempt.follow()
        }
    });
    Ok(reqwest::Client::builder()
        .user_agent(USER_AGENT)
        .timeout(FETCH_TIMEOUT)
        .redirect(redirect)
        // Los objetivos de un pentest suelen tener certificados propios, y aquí
        // no se envía nada sensible.
        .danger_accept_invalid_certs(true)
        .build()?)
}

async fn download(client: &reqwest::Client, url: url::Url) -> Option<Resource> {
    let response = client.get(url).send().await.ok()?;
    if !response.status().is_success() {
        return None;
    }
    let content_type = response
        .headers()
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("application/octet-stream")
        .to_string();
    let mut body = Vec::new();
    let mut stream = response.bytes_stream();
    while let Some(chunk) = stream.next().await {
        body.extend_from_slice(&chunk.ok()?);
        if body.len() > MAX_RESOURCE {
            return None;
        }
    }
    Some(Resource { content_type, body })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn draw_now(page: &Page, external: bool) -> Option<egui::ColorImage> {
        crate::browser::find_browser()?;
        let (_keep, cancelled) = oneshot::channel();
        Some(run(page.clone(), external, 8192, cancelled).unwrap().unwrap())
    }

    /// Servidor local que apunta las rutas pedidas y sirve CSS rojo.
    fn server() -> (u16, std::sync::Arc<std::sync::Mutex<Vec<String>>>) {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let hits = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let log = hits.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut s) = stream else { continue };
                let mut buf = [0u8; 4096];
                let n = s.read(&mut buf).unwrap_or(0);
                let text = String::from_utf8_lossy(&buf[..n]).to_string();
                let path = text.split_whitespace().nth(1).unwrap_or("?").to_string();
                log.lock().unwrap().push(path);
                let css = "body{background:#ff0000 !important}";
                let _ = write!(
                    s,
                    "HTTP/1.1 200 OK\r\nContent-Type: text/css\r\nContent-Length: {}\r\n\
                     Connection: close\r\n\r\n{css}",
                    css.len()
                );
            }
        });
        (port, hits)
    }

    const HOSTILE: &str = r#"<!doctype html><html><head>
        <link rel=stylesheet href="/estilo.css"><link rel=preconnect href="/pre">
        <link rel=prefetch href="/prefetch"><meta http-equiv=refresh content="0;url=/meta">
        <style>body{margin:0;background:#00ff00}</style>
        <script src="/script.js"></script>
        <script>document.documentElement.style.background='#00f';
            document.addEventListener('DOMContentLoaded',()=>{document.body.style.background='#00f'})
        </script></head>
        <body onload="document.body.style.background='#00f'">
        <img src="/x.png" onerror="document.body.style.background='#00f'">
        <svg onload="document.body.style.background='#00f'"></svg>
        <iframe src="/marco"></iframe>
        <iframe srcdoc="<script>top.document.body.style.background='#00f'</script>"></iframe>
        <iframe src="javascript:parent.document.body.style.background='#00f'"></iframe>
        <object data="/objeto"></object><embed src="/embed">
        <video src="/video" autoplay></video>
        <form action="/form" id=f><input autofocus
            onfocus="document.body.style.background='#00f'"></form>
        </body></html>"#;

    fn page(port: u16) -> Page {
        let url = format!("http://127.0.0.1:{port}/pagina");
        Page::new("HTTP 200\nContent-Type: text/html", HOSTILE, Some(&url)).unwrap()
    }

    #[test]
    fn hostile_page_is_drawn_without_scripts_or_network() {
        let (port, hits) = server();
        let Some(image) = draw_now(&page(port), false) else { return };
        assert_eq!(image.size, [WIDTH as usize, VIEWPORT_HEIGHT as usize]);
        let corner = image.pixels[image.pixels.len() - 1];
        assert_eq!(corner, egui::Color32::from_rgb(0, 255, 0), "CSS sí, scripts no");
        assert_eq!(*hits.lock().unwrap(), Vec::<String>::new());
    }

    #[test]
    fn external_mode_only_fetches_passive_resources() {
        let (port, hits) = server();
        let Some(image) = draw_now(&page(port), true) else { return };
        let corner = image.pixels[image.pixels.len() - 1];
        assert_eq!(corner, egui::Color32::from_rgb(255, 0, 0), "aplica el CSS externo");
        let mut hits = hits.lock().unwrap().clone();
        hits.sort();
        hits.dedup();
        assert_eq!(hits, ["/estilo.css", "/x.png"]);
    }

    #[test]
    fn a_page_that_only_loads_scripts_is_reported_as_blank() {
        let head = "HTTP 200\nContent-Type: text/html";
        let page = |body| Page::new(head, body, None).unwrap();
        let empty = page("<html><head><script src=a.js></script></head><body></body>");
        let Some(image) = draw_now(&empty, false) else { return };
        assert!(is_blank(&image));
        assert!(!is_blank(&draw_now(&page("<p>hola</p>"), false).unwrap()));
    }

    #[test]
    fn local_services_are_off_limits_for_foreign_pages() {
        let ok = |u: &str, p: &str| allowed(&url::Url::parse(u).unwrap(), p);
        assert!(ok("https://cdn.example/a.css", "https://example.com/"));
        for u in ["http://127.0.0.1:5000/api", "http://localhost/", "http://[::1]/"] {
            assert!(!ok(u, "https://example.com/"), "{u}");
        }
        assert!(ok("http://127.0.0.1:8000/a.css", "http://127.0.0.1:8000/x"));
        assert!(!ok("http://127.0.0.1:5000/api", "http://127.0.0.1:8000/x"));
        assert!(!ok("file:///etc/passwd", "https://example.com/"));
    }

    #[test]
    fn only_html_becomes_a_page() {
        let json = "HTTP 200\nContent-Type: application/json";
        assert!(Page::new(json, "<html></html>", None).is_none());
        assert!(Page::new("", "{\"a\": 1}", None).is_none());
        let head = "HTTP 200\nContent-Type: text/html\nContent-Security-Policy: a";
        let p = Page::new(head, "<p>x", Some("javascript:alert(1)")).unwrap();
        assert_eq!((p.url.as_str(), p.csp.len()), (NO_URL, 1));
    }
}
