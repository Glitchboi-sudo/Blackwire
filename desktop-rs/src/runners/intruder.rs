//! Runner del Intruder: posiciones `§...§`, generadores de payloads,
//! combinaciones por tipo de ataque y ejecución concurrente contra
//! POST /api/repeater/send-raw.
//!
//! Payloads y combinaciones se calculan por índice, sin materializar las
//! listas: un ataque de un millón de requests no ocupa memoria al lanzarse.

use std::sync::{Arc, mpsc};
use std::time::Duration;

use serde::Serialize;
use serde_json::{Map, Value, json};
use tokio::sync::watch;
use tokio::task::JoinSet;

use super::grep::{Analysis, Grep, GrepConfig, patterns};
use crate::api::ApiClient;
use crate::models::SendRawResponse;
use crate::rawhttp;

pub const BRUTEFORCE_CAP: usize = 500_000;
pub const MATRIX_CAP: usize = 1_000_000;
pub const MAX_BRUTEFORCE_LEN: usize = 8;
pub const MAX_PAD: usize = 32;

// --- Posiciones ---

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Section {
    Url,
    Headers,
    Body,
}

impl Section {
    pub fn label(self) -> &'static str {
        match self {
            Section::Url => "url",
            Section::Headers => "headers",
            Section::Body => "body",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Position {
    pub idx: usize,
    pub name: String,
    pub section: Section,
}

/// Extrae las posiciones `§...§` de url, headers y body (en ese orden).
pub fn parse_positions(url: &str, headers: &str, body: &str) -> Vec<Position> {
    let mut positions = Vec::new();
    for (text, section) in
        [(url, Section::Url), (headers, Section::Headers), (body, Section::Body)]
    {
        let mut rest = text;
        while let Some((_, after)) = rest.split_once('§') {
            let Some((inner, tail)) = after.split_once('§') else { break };
            let idx = positions.len();
            let name = if inner.is_empty() {
                format!("pos{}", idx + 1)
            } else {
                inner.to_string()
            };
            positions.push(Position { idx, name, section });
            rest = tail;
        }
    }
    positions
}

/// Quita los markers `§...§` dejando el contenido original (Clear §).
pub fn clear_markers(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find('§') {
        out.push_str(&rest[..start]);
        let after = &rest[start + '§'.len_utf8()..];
        match after.find('§') {
            Some(end) => {
                out.push_str(&after[..end]);
                rest = &after[end + '§'.len_utf8()..];
            }
            None => {
                out.push_str(&rest[start..]);
                return out;
            }
        }
    }
    out.push_str(rest);
    out
}

// --- Tipos de ataque ---

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AttackType {
    /// Cada posición se prueba una a la vez; el resto queda vacío.
    Targeted,
    /// El mismo payload en todas las posiciones.
    Broadcast,
    /// Zip de las listas de payloads (pitchfork).
    Parallel,
    /// Producto cartesiano de todas las listas (cluster bomb).
    Matrix,
}

impl AttackType {
    pub const ALL: [AttackType; 4] = [
        AttackType::Targeted,
        AttackType::Broadcast,
        AttackType::Parallel,
        AttackType::Matrix,
    ];

    pub fn id(self) -> &'static str {
        match self {
            AttackType::Targeted => "targeted",
            AttackType::Broadcast => "broadcast",
            AttackType::Parallel => "parallel",
            AttackType::Matrix => "matrix",
        }
    }

    pub fn from_id(s: &str) -> Self {
        match s {
            "broadcast" => AttackType::Broadcast,
            "parallel" => AttackType::Parallel,
            "matrix" => AttackType::Matrix,
            _ => AttackType::Targeted,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            AttackType::Targeted => "Targeted (sniper)",
            AttackType::Broadcast => "Broadcast (battering ram)",
            AttackType::Parallel => "Parallel (pitchfork)",
            AttackType::Matrix => "Matrix (cluster bomb)",
        }
    }

    pub fn description(self) -> &'static str {
        match self {
            AttackType::Targeted => "Prueba una posición a la vez con su lista",
            AttackType::Broadcast => "El mismo payload en todas las posiciones",
            AttackType::Parallel => "Recorre las listas en paralelo (zip)",
            AttackType::Matrix => "Prueba cada combinación de todas las listas",
        }
    }
}

// --- Generadores de payloads ---

/// Config plana de un payload set; las claves JSON son las de los ataques
/// guardados (`type`, `items`, `from`, `to`, `step`, `padLen`, `charset`…).
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct PayloadConfig {
    #[serde(rename = "type")]
    pub kind: String,
    pub items: String,
    pub from: i64,
    pub to: i64,
    pub step: i64,
    #[serde(rename = "padLen")]
    pub pad_len: usize,
    pub charset: String,
    #[serde(rename = "minLen")]
    pub min_len: usize,
    #[serde(rename = "maxLen")]
    pub max_len: usize,
    #[serde(rename = "urlEncode")]
    pub url_encode: bool,
    pub base64: bool,
    pub prefix: String,
    pub suffix: String,
}

impl Default for PayloadConfig {
    fn default() -> Self {
        Self {
            kind: "list".into(),
            items: String::new(),
            from: 0,
            to: 99,
            step: 1,
            pad_len: 0,
            charset: "abcdefghijklmnopqrstuvwxyz".into(),
            min_len: 1,
            max_len: 3,
            url_encode: false,
            base64: false,
            prefix: String::new(),
            suffix: String::new(),
        }
    }
}

/// Entero tolerante: acepta números, decimales y texto numérico.
fn int(v: &Value) -> Option<i64> {
    v.as_i64()
        .or_else(|| v.as_f64().map(|f| f as i64))
        .or_else(|| v.as_str()?.trim().parse().ok())
}

/// Texto de un valor cualquiera (`null` es vacío).
fn text(v: &Value) -> String {
    match v {
        Value::Null => String::new(),
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

impl PayloadConfig {
    /// Lee una config guardada; lo que falte o no valga toma su valor inicial.
    pub fn from_json(v: &Value) -> Self {
        let d = Self::default();
        let string = |key: &str, default: String| {
            v[key].as_str().map_or(default, str::to_string)
        };
        let len = |key: &str, default: usize, max: usize| {
            int(&v[key]).map_or(default, |n| n.clamp(0, max as i64) as usize)
        };
        Self {
            kind: string("type", d.kind),
            items: string("items", d.items),
            from: int(&v["from"]).unwrap_or(d.from),
            to: int(&v["to"]).unwrap_or(d.to),
            step: int(&v["step"]).unwrap_or(d.step).max(1),
            pad_len: len("padLen", d.pad_len, MAX_PAD),
            charset: string("charset", d.charset),
            min_len: len("minLen", d.min_len, MAX_BRUTEFORCE_LEN).max(1),
            max_len: len("maxLen", d.max_len, MAX_BRUTEFORCE_LEN).max(1),
            url_encode: v["urlEncode"].as_bool().unwrap_or(false),
            base64: v["base64"].as_bool().unwrap_or(false),
            prefix: string("prefix", d.prefix),
            suffix: string("suffix", d.suffix),
        }
    }

    fn lines(&self) -> impl Iterator<Item = &str> {
        self.items.lines().filter(|l| !l.is_empty())
    }

    /// Cantidad de payloads que generará, sin crearlos.
    pub fn count(&self) -> usize {
        match self.kind.as_str() {
            "numbers" => numbers_count(self.from, self.to, self.step),
            "bruteforce" => {
                bruteforce_count(self.charset_chars().len(), self.min_len, self.max_len)
            }
            _ => self.lines().count(),
        }
    }

    fn charset_chars(&self) -> Vec<char> {
        if self.charset.is_empty() { vec!['a'] } else { self.charset.chars().collect() }
    }

    /// Aplica prefijo, sufijo, url-encode y base64, en ese orden.
    pub fn process(&self, value: &str) -> String {
        let mut v = format!("{}{value}{}", self.prefix, self.suffix);
        if self.url_encode {
            v = url_encode_component(&v);
        }
        if self.base64 {
            use base64::Engine as _;
            v = base64::engine::general_purpose::STANDARD.encode(v);
        }
        v
    }
}

fn numbers_count(from: i64, to: i64, step: i64) -> usize {
    if to < from {
        return 0;
    }
    let n = (to as i128 - from as i128) / step.max(1) as i128 + 1;
    usize::try_from(n).unwrap_or(usize::MAX)
}

fn bruteforce_count(charset_len: usize, min: usize, max: usize) -> usize {
    (min.max(1)..=max.min(MAX_BRUTEFORCE_LEN))
        .map(|len| charset_len.saturating_pow(len as u32))
        .fold(0, usize::saturating_add)
        .min(BRUTEFORCE_CAP)
}

/// Palabra número `i`: por longitud y, dentro de ella, en el orden del charset.
fn bruteforce_nth(chars: &[char], min: usize, mut i: usize) -> String {
    let mut len = min.max(1);
    loop {
        let block = chars.len().saturating_pow(len as u32);
        if i < block {
            break;
        }
        i -= block;
        len += 1;
    }
    let mut word = vec![chars[0]; len];
    for slot in word.iter_mut().rev() {
        *slot = chars[i % chars.len()];
        i /= chars.len();
    }
    word.into_iter().collect()
}

/// Lista de payloads de una posición, con acceso por índice.
pub struct PayloadSet {
    cfg: PayloadConfig,
    /// Principio y fin de cada línea de `cfg.items`.
    lines: Vec<(usize, usize)>,
    chars: Vec<char>,
    len: usize,
}

impl PayloadSet {
    pub fn new(cfg: PayloadConfig) -> Self {
        let len = cfg.count();
        let lines = match cfg.kind.as_str() {
            "numbers" | "bruteforce" => Vec::new(),
            _ => {
                let base = cfg.items.as_ptr() as usize;
                let span = |l: &str| {
                    let start = l.as_ptr() as usize - base;
                    (start, start + l.len())
                };
                cfg.lines().map(span).collect()
            }
        };
        let chars = cfg.charset_chars();
        Self { cfg, lines, chars, len }
    }

    /// Payload `i` ya procesado; `i` debe ser menor que la cantidad.
    fn get(&self, i: usize) -> String {
        let raw = match self.cfg.kind.as_str() {
            "numbers" => {
                let n =
                    self.cfg.from as i128 + i as i128 * self.cfg.step.max(1) as i128;
                let digits = n.to_string();
                let pad = self.cfg.pad_len.min(MAX_PAD).saturating_sub(digits.len());
                format!("{}{digits}", "0".repeat(pad))
            }
            "bruteforce" => bruteforce_nth(&self.chars, self.cfg.min_len, i),
            _ => {
                let (start, end) = self.lines[i];
                self.cfg.items[start..end].to_string()
            }
        };
        self.cfg.process(&raw)
    }
}

/// Equivalente a `encodeURIComponent` de JS: deja sin escapar
/// `A-Za-z0-9 - _ . ! ~ * ' ( )` y percent-encodea el resto en UTF-8.
pub fn url_encode_component(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || b"-_.!~*'()".contains(&b) {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

// --- Combinaciones ---

/// Un request concreto: payload por posición (`None` = posición no atacada,
/// el marker se reemplaza por vacío) y etiqueta para la tabla de resultados.
#[derive(Debug, Clone, PartialEq)]
pub struct Combination {
    pub payloads: Vec<Option<String>>,
    pub label: String,
}

/// Total de requests del ataque según la cantidad de payloads por posición.
pub fn compute_total(attack_type: AttackType, counts: &[usize]) -> usize {
    match attack_type {
        AttackType::Targeted => counts.iter().fold(0, |a, n| a.saturating_add(*n)),
        AttackType::Broadcast => counts.first().copied().unwrap_or(0),
        AttackType::Parallel => counts.iter().copied().min().unwrap_or(0),
        AttackType::Matrix if counts.is_empty() || counts.contains(&0) => 0,
        AttackType::Matrix => {
            counts.iter().fold(1, |a: usize, n| a.saturating_mul(*n)).min(MATRIX_CAP)
        }
    }
}

/// Combinaciones de un ataque, calculadas de una en una.
pub struct AttackPlan {
    kind: AttackType,
    sets: Vec<PayloadSet>,
    total: usize,
}

impl AttackPlan {
    /// `sets` lleva una lista por posición.
    pub fn new(kind: AttackType, sets: Vec<PayloadSet>) -> Self {
        let counts: Vec<usize> = sets.iter().map(|s| s.len).collect();
        Self { kind, sets, total: compute_total(kind, &counts) }
    }

    /// Combinación `i`; `i` debe ser menor que el total.
    fn get(&self, mut i: usize) -> Combination {
        let all = |values: Vec<String>| Combination {
            label: values.join(" | "),
            payloads: values.into_iter().map(Some).collect(),
        };
        match self.kind {
            AttackType::Broadcast => {
                let label = self.sets[0].get(i);
                let payloads = vec![Some(label.clone()); self.sets.len()];
                Combination { payloads, label }
            }
            AttackType::Parallel => all(self.sets.iter().map(|s| s.get(i)).collect()),
            AttackType::Matrix => {
                // Índice en base mixta: la última posición es la que más varía.
                let mut values = vec![String::new(); self.sets.len()];
                for (value, set) in values.iter_mut().zip(&self.sets).rev() {
                    *value = set.get(i % set.len);
                    i /= set.len;
                }
                all(values)
            }
            AttackType::Targeted => {
                let mut at = 0;
                while i >= self.sets[at].len {
                    i -= self.sets[at].len;
                    at += 1;
                }
                let label = self.sets[at].get(i);
                let mut payloads = vec![None; self.sets.len()];
                payloads[at] = Some(label.clone());
                Combination { payloads, label }
            }
        }
    }
}

// --- Construcción de la request ---

#[derive(Debug, Clone, Serialize, Default, PartialEq)]
pub struct BuiltRequest {
    pub method: String,
    pub url: String,
    pub headers: Value,
    pub body: Option<String>,
}

impl BuiltRequest {
    fn from_json(v: &Value) -> Self {
        Self {
            method: text(&v["method"]),
            url: text(&v["url"]),
            headers: v["headers"].clone(),
            body: Some(text(&v["body"])).filter(|b| !b.is_empty()),
        }
    }
}

/// Reemplaza los markers `§...§` en orden con los payloads de la combinación;
/// las posiciones no atacadas (`None`) quedan vacías.
fn replace_markers<'a>(
    text: &str,
    payloads: &mut impl Iterator<Item = &'a Option<String>>,
) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some((before, after)) = rest.split_once('§') {
        let Some((_, tail)) = after.split_once('§') else { break };
        out.push_str(before);
        if let Some(Some(value)) = payloads.next() {
            out.push_str(value);
        }
        rest = tail;
    }
    out.push_str(rest);
    out
}

/// Sustituye los markers y parsea headers a objeto, con Content-Length
/// automático según el body resultante.
pub fn build_request(
    combo: &Combination,
    method: &str,
    url: &str,
    headers: &str,
    body: &str,
) -> BuiltRequest {
    let mut payloads = combo.payloads.iter();
    let url = replace_markers(url, &mut payloads);
    let headers = replace_markers(headers, &mut payloads);
    let body = replace_markers(body, &mut payloads);

    let mut map: Map<String, Value> = rawhttp::lines_to_headers(&headers);
    let key = map.keys().find(|k| k.eq_ignore_ascii_case("content-length")).cloned();
    if !body.is_empty() {
        let key = key.unwrap_or_else(|| "Content-Length".into());
        map.insert(key, Value::from(body.len().to_string()));
    } else if let Some(key) = key {
        // `remove` movería el último header a este hueco.
        map.shift_remove(&key);
    }
    BuiltRequest {
        method: method.to_string(),
        url,
        headers: Value::Object(map),
        body: Some(body).filter(|b| !b.is_empty()),
    }
}

// --- Runner ---

#[derive(Debug, Clone, PartialEq)]
pub struct PoolConfig {
    pub concurrency: usize,
    pub delay_ms: u64,
    pub random_delay: bool,
    pub delay_min_ms: u64,
    pub delay_max_ms: u64,
    pub timeout_secs: u64,
    pub max_retries: u32,
    pub follow_redirects: bool,
    /// Guardar cada request en el historial.
    pub record: bool,
}

impl Default for PoolConfig {
    fn default() -> Self {
        Self {
            concurrency: 10,
            delay_ms: 0,
            random_delay: false,
            delay_min_ms: 100,
            delay_max_ms: 500,
            timeout_secs: 30,
            max_retries: 0,
            follow_redirects: true,
            record: true,
        }
    }
}

impl PoolConfig {
    pub fn clamped_concurrency(&self) -> usize {
        self.concurrency.clamp(1, 50)
    }

    fn batch_delay(&self) -> Duration {
        let ms = if self.random_delay {
            rand_range(self.delay_min_ms, self.delay_max_ms)
        } else {
            self.delay_ms
        };
        Duration::from_millis(ms)
    }

    /// Estimación grosera: ~150 ms amortizados por request + delay por lote.
    pub fn estimate(&self, total: usize) -> Duration {
        let conc = self.clamped_concurrency();
        let delay = if self.random_delay {
            self.delay_min_ms.midpoint(self.delay_max_ms)
        } else {
            self.delay_ms
        };
        let gaps = total.div_ceil(conc).saturating_sub(1) as f64;
        let ms = total as f64 / conc as f64 * 150.0 + gaps * delay as f64;
        Duration::try_from_secs_f64(ms / 1000.0).unwrap_or(Duration::MAX)
    }
}

/// PRNG mínimo (no hay crate rand en el proyecto): xorshift64 sembrado con
/// el reloj; suficiente para jitter de delay.
fn rand_range(min: u64, max: u64) -> u64 {
    if max <= min {
        return min;
    }
    let mut x = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0x9E37_79B9_7F4A_7C15)
        | 1;
    x ^= x << 13;
    x ^= x >> 7;
    x ^= x << 17;
    min + x % (max - min + 1)
}

/// Resultado de un request del ataque. El JSON es el que se guarda en
/// `results` de /api/intruder/attacks.
#[derive(Debug, Clone, Serialize, Default)]
pub struct IntruderResult {
    pub num: usize,
    pub payload: String,
    pub status: i64,
    pub length: i64,
    pub time: i64,
    pub error: String,
    pub request: BuiltRequest,
    pub response: SendRawResponse,
}

impl IntruderResult {
    /// Lee una fila guardada, aunque le falten campos o tengan otra forma (la
    /// respuesta puede ser un texto). `None` si no es un objeto.
    pub fn from_json(v: &Value, fallback_num: usize) -> Option<Self> {
        v.as_object()?;
        let response = match &v["response"] {
            Value::String(s) => {
                SendRawResponse { body: Some(s.clone()), ..Default::default() }
            }
            other => serde_json::from_value(other.clone()).unwrap_or_default(),
        };
        let num = int(&v["num"]).and_then(|n| usize::try_from(n).ok());
        Some(Self {
            num: num.unwrap_or(fallback_num),
            payload: text(&v["payload"]),
            status: int(&v["status"]).unwrap_or(0),
            length: int(&v["length"]).unwrap_or(0),
            time: int(&v["time"]).unwrap_or(0),
            error: text(&v["error"]),
            request: BuiltRequest::from_json(&v["request"]),
            response,
        })
    }
}

/// Plantilla y opciones de un ataque.
#[derive(Clone)]
pub struct Attack {
    pub kind: AttackType,
    pub method: String,
    pub url: String,
    pub headers: String,
    pub body: String,
    /// Una config por posición; las que falten son listas vacías.
    pub payloads: Vec<PayloadConfig>,
    pub pool: PoolConfig,
    pub grep: GrepConfig,
}

impl Attack {
    fn plan(&self) -> AttackPlan {
        let n = parse_positions(&self.url, &self.headers, &self.body).len();
        let set =
            |i| PayloadSet::new(self.payloads.get(i).cloned().unwrap_or_default());
        AttackPlan::new(self.kind, (0..n).map(set).collect())
    }
}

/// Se paró el ataque: por orden explícita o porque ya nadie lo controla.
fn cancelled(cancel: &watch::Receiver<bool>) -> bool {
    *cancel.borrow() || cancel.has_changed().is_err()
}

/// Ejecuta el ataque y envía cada resultado por `results`; al terminar suelta
/// el canal. Se detiene cuando `cancel` pasa a `true` o se suelta su emisor.
/// Con delay, espera a que termine cada lote antes de dormir.
pub async fn run_attack(
    api: ApiClient,
    attack: Attack,
    mut cancel: watch::Receiver<bool>,
    results: mpsc::Sender<(IntruderResult, Analysis)>,
) {
    let plan = attack.plan();
    let grep = Arc::new(Grep::new(&attack.grep));
    let attack = Arc::new(attack);
    let conc = attack.pool.clamped_concurrency();
    let mut running: JoinSet<()> = JoinSet::new();

    for i in 0..plan.total {
        let delay = attack.pool.batch_delay();
        if i > 0 && i % conc == 0 && !delay.is_zero() {
            while running.join_next().await.is_some() {}
            tokio::select! {
                _ = tokio::time::sleep(delay) => {}
                _ = cancel.wait_for(|stop| *stop) => break,
            }
        }
        while running.len() >= conc {
            running.join_next().await;
        }
        if cancelled(&cancel) {
            break;
        }
        let (api, attack) = (api.clone(), attack.clone());
        let (cancel, results, grep) = (cancel.clone(), results.clone(), grep.clone());
        let combo = plan.get(i);
        running.spawn(async move {
            let r = send_one(&api, &attack, i + 1, combo, &cancel).await;
            let analysis = grep.analyze(&r.payload, r.length, &r.response);
            let _ = results.send((r, analysis));
        });
    }
    while running.join_next().await.is_some() {}
}

async fn send_one(
    api: &ApiClient,
    attack: &Attack,
    num: usize,
    combo: Combination,
    cancel: &watch::Receiver<bool>,
) -> IntruderResult {
    let Attack { method, url, headers, body, pool, .. } = attack;
    let request = build_request(&combo, method, url, headers, body);
    let payload = json!({
        "method": request.method,
        "url": request.url,
        "headers": request.headers,
        "body": request.body,
        "follow_redirects": pool.follow_redirects,
        "source": "intruder",
        "record": pool.record,
    });
    let timeout = Duration::from_secs(pool.timeout_secs.max(1));
    let mut attempt = 0;
    let response = loop {
        let send = api.post::<SendRawResponse>("/api/repeater/send-raw", &payload);
        let error = match tokio::time::timeout(timeout, send).await {
            Ok(Ok(response)) => break response,
            Ok(Err(e)) => e.to_string(),
            Err(_) => format!("timeout ({}s)", pool.timeout_secs),
        };
        if attempt >= pool.max_retries || cancelled(cancel) {
            break SendRawResponse { error: Some(error), ..Default::default() };
        }
        attempt += 1;
    };
    IntruderResult {
        num,
        payload: combo.label,
        status: response.status_code.unwrap_or(0),
        length: response.size.unwrap_or(0),
        time: response.elapsed.map_or(0, |e| (e * 1000.0).round() as i64),
        error: response.error.clone().unwrap_or_default(),
        request,
        response,
    }
}

// --- Exportación ---

const EXPORT_COLUMNS: [&str; 6] =
    ["num", "payload", "status", "length", "time", "error"];

fn csv_field(v: &str) -> String {
    if v.contains(['"', ',', '\n', '\r']) {
        format!("\"{}\"", v.replace('"', "\"\""))
    } else {
        v.to_string()
    }
}

/// Columnas del análisis para exportar, alineadas con los resultados.
pub struct Extra<'a> {
    pub config: &'a GrepConfig,
    pub analysis: &'a [Analysis],
    pub anomalies: &'a [Option<String>],
}

impl Extra<'_> {
    fn titles(&self) -> Vec<String> {
        let matches = patterns(&self.config.matches);
        let extracts = patterns(&self.config.extracts);
        std::iter::once("anomaly".to_string())
            .chain(matches.iter().map(|p| format!("match: {p}")))
            .chain(extracts.iter().map(|p| format!("extract: {p}")))
            .collect()
    }

    fn values(&self, i: usize) -> Vec<Value> {
        let anomaly = self.anomalies.get(i).cloned().flatten();
        let mut out = vec![Value::from(anomaly.unwrap_or_default())];
        if let Some(a) = self.analysis.get(i) {
            out.extend(a.matches.iter().map(|m| Value::from(*m)));
            out.extend(a.extracts.iter().map(|e| Value::from(e.as_str())));
        }
        out
    }
}

/// Resultados en CSV (RFC 4180), con cabecera.
pub fn export_csv(results: &[Arc<IntruderResult>], extra: &Extra) -> String {
    let mut titles: Vec<String> = EXPORT_COLUMNS.map(String::from).to_vec();
    titles.extend(extra.titles().iter().map(|t| csv_field(t)));
    let mut out = format!("{}\r\n", titles.join(","));
    for (i, r) in results.iter().enumerate() {
        let (payload, error) = (csv_field(&r.payload), csv_field(&r.error));
        let (num, status, length, time) = (r.num, r.status, r.length, r.time);
        out.push_str(&format!("{num},{payload},{status},{length},{time},{error}"));
        for value in extra.values(i) {
            out.push(',');
            out.push_str(&csv_field(&text(&value)));
        }
        out.push_str("\r\n");
    }
    out
}

/// Resultados como lista JSON, sin request ni response.
pub fn export_json(results: &[Arc<IntruderResult>], extra: &Extra) -> String {
    let titles = extra.titles();
    let rows: Vec<Value> = results
        .iter()
        .enumerate()
        .map(|(i, r)| {
            let mut row = json!({
                "num": r.num, "payload": r.payload, "status": r.status,
                "length": r.length, "time": r.time, "error": r.error,
            });
            for (title, value) in titles.iter().zip(extra.values(i)) {
                row[title] = value;
            }
            row
        })
        .collect();
    serde_json::to_string_pretty(&rows).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read as _, Write as _};
    use std::time::Instant;

    fn list(items: &str) -> PayloadConfig {
        PayloadConfig { items: items.into(), ..Default::default() }
    }

    fn numbers(from: i64, to: i64, step: i64, pad_len: usize) -> PayloadConfig {
        PayloadConfig { kind: "numbers".into(), from, to, step, pad_len, ..list("") }
    }

    fn brute(charset: &str, min_len: usize, max_len: usize) -> PayloadConfig {
        let charset = charset.into();
        PayloadConfig {
            kind: "bruteforce".into(),
            charset,
            min_len,
            max_len,
            ..list("")
        }
    }

    /// Todos los payloads; comprueba de paso que `count` coincide.
    fn generate(cfg: PayloadConfig) -> Vec<String> {
        let count = cfg.count();
        let set = PayloadSet::new(cfg);
        assert_eq!(set.len, count);
        (0..set.len).map(|i| set.get(i)).collect()
    }

    fn combos(kind: AttackType, sets: &[&str]) -> Vec<Combination> {
        let sets = sets.iter().map(|s| PayloadSet::new(list(s))).collect();
        let plan = AttackPlan::new(kind, sets);
        (0..plan.total).map(|i| plan.get(i)).collect()
    }

    #[test]
    fn positions_across_sections() {
        let pos = parse_positions("http://x/§id§?a=1", "A: Bearer §tok§", "{\"u\":§§}");
        let got: Vec<_> =
            pos.iter().map(|p| (p.idx, p.name.as_str(), p.section)).collect();
        assert_eq!(
            got,
            [
                (0, "id", Section::Url),
                (1, "tok", Section::Headers),
                (2, "pos3", Section::Body)
            ]
        );
        assert!(parse_positions("abc§def", "", "").is_empty());
    }

    #[test]
    fn clear_markers_keeps_content() {
        assert_eq!(clear_markers("a §x§ b §§ c"), "a x b  c");
        assert_eq!(clear_markers("suelto §x"), "suelto §x");
    }

    #[test]
    fn numbers_generation_and_padding() {
        assert_eq!(generate(numbers(0, 10, 5, 0)), ["0", "5", "10"]);
        assert_eq!(generate(numbers(1, 3, 1, 3)), ["001", "002", "003"]);
        assert!(generate(numbers(10, 0, 1, 0)).is_empty());
        assert_eq!(generate(numbers(0, 2, 0, 0)), ["0", "1", "2"]);
        // Rango enorme: ni desborda ni se genera entero.
        assert_eq!(numbers(i64::MIN, i64::MAX, 1, 0).count(), usize::MAX);
    }

    #[test]
    fn bruteforce_order_caps_and_empty_charset() {
        assert_eq!(generate(brute("ab", 1, 2)), ["a", "b", "aa", "ab", "ba", "bb"]);
        assert_eq!(generate(brute("", 1, 3)), ["a", "aa", "aaa"]);
        assert_eq!(brute("0123456789", 8, 8).count(), BRUTEFORCE_CAP);
        assert_eq!(brute("ab", 1, 99).count(), (1..=8).map(|l| 1 << l).sum::<usize>());
        assert_eq!(brute("ab", 3, 2).count(), 0);
    }

    #[test]
    fn payload_processing_order() {
        let affix = PayloadConfig {
            prefix: "pre-".into(),
            suffix: "-suf".into(),
            url_encode: true,
            ..list("a b\n\nc")
        };
        assert_eq!(generate(affix), ["pre-a%20b-suf", "pre-c-suf"]);
        assert_eq!(generate(PayloadConfig { base64: true, ..list("hi") }), ["aGk="]);
    }

    #[test]
    fn combinations_per_attack_type() {
        let some = |v: &str| Some(v.to_string());
        let targeted = combos(AttackType::Targeted, &["a\nb", "", "1"]);
        assert_eq!(targeted.len(), 3);
        assert_eq!(targeted[1].payloads, [some("b"), None, None]);
        assert_eq!(targeted[2].payloads, [None, None, some("1")]);

        let broadcast = combos(AttackType::Broadcast, &["a\nb", "1\n2\n3"]);
        assert_eq!(broadcast.len(), 2);
        assert_eq!(broadcast[1].payloads, [some("b"), some("b")]);

        let parallel = combos(AttackType::Parallel, &["a\nb", "1\n2\n3"]);
        assert_eq!(parallel.len(), 2);
        assert_eq!(parallel[1].label, "b | 2");

        let matrix = combos(AttackType::Matrix, &["a\nb", "1\n2"]);
        let labels: Vec<_> = matrix.iter().map(|c| c.label.as_str()).collect();
        assert_eq!(labels, ["a | 1", "a | 2", "b | 1", "b | 2"]);
        assert!(combos(AttackType::Matrix, &["a", ""]).is_empty());
        assert!(combos(AttackType::Targeted, &[]).is_empty());
    }

    #[test]
    fn huge_matrix_is_lazy_capped_and_complete() {
        let set = || PayloadSet::new(brute("abcdefghijklmnopqrstuvwxyz", 1, 4));
        let plan = AttackPlan::new(AttackType::Matrix, vec![set(), set(), set()]);
        assert_eq!(plan.total, MATRIX_CAP);
        let last = plan.get(MATRIX_CAP - 1);
        assert!(last.payloads.iter().all(Option::is_some));
        assert_eq!(compute_total(AttackType::Matrix, &[usize::MAX, 3]), MATRIX_CAP);
        let sum = compute_total(AttackType::Targeted, &[usize::MAX, 3]);
        assert_eq!(sum, usize::MAX);
    }

    #[test]
    fn build_request_replaces_and_keeps_header_order() {
        let combo =
            Combination { payloads: vec![Some("42".into()), None], label: "42".into() };
        let headers = "Zeta: 1\nContent-Length: 9\nAlfa: §t§\nBeta: 2";
        let req = build_request(&combo, "FOO", "http://x/§id§", headers, "hóla");
        assert_eq!((req.method.as_str(), req.url.as_str()), ("FOO", "http://x/42"));
        assert_eq!(
            req.headers.to_string(),
            r#"{"Zeta":"1","Content-Length":"5","Alfa":"","Beta":"2"}"#
        );
        let req = build_request(&combo, "GET", "http://x/", headers, "");
        assert_eq!(req.headers.to_string(), r#"{"Zeta":"1","Alfa":"42","Beta":"2"}"#);
        assert!(req.body.is_none());
    }

    #[test]
    fn url_encode_matches_encode_uri_component() {
        assert_eq!(url_encode_component("a b+&=á"), "a%20b%2B%26%3D%C3%A1");
        assert_eq!(url_encode_component("!'()*~"), "!'()*~");
    }

    #[test]
    fn payload_config_reads_partial_and_null_fields() {
        let cfg = PayloadConfig::from_json(&json!({
            "type": "numbers", "from": "1", "to": 9, "step": null, "padLen": 999,
            "items": null, "urlEncode": true,
        }));
        assert_eq!((cfg.from, cfg.to, cfg.step), (1, 9, 1));
        assert_eq!((cfg.pad_len, cfg.url_encode), (MAX_PAD, true));
        let back = serde_json::to_value(&cfg).unwrap();
        assert_eq!((&back["type"], &back["maxLen"]), (&json!("numbers"), &json!(3)));
        assert_eq!(PayloadConfig::from_json(&back), cfg);
    }

    #[test]
    fn saved_results_tolerate_other_shapes() {
        let row = json!({"payload": 7, "status": "404", "request": null,
            "response": "crudo", "error": null, "time": 1.5});
        let r = IntruderResult::from_json(&row, 3).unwrap();
        assert_eq!((r.num, r.payload.as_str(), r.status, r.time), (3, "7", 404, 1));
        assert_eq!(r.response.body.as_deref(), Some("crudo"));
        assert!(IntruderResult::from_json(&json!("x"), 1).is_none());
    }

    #[test]
    fn exports_results() {
        let rows = [Arc::new(IntruderResult {
            num: 1,
            payload: "a\",b".into(),
            status: 200,
            ..Default::default()
        })];
        let extra = Extra {
            config: &GrepConfig { matches: "x,y".into(), extracts: "id".into() },
            analysis: &[Analysis {
                matches: vec![true],
                extracts: vec!["7".into()],
                net_length: 0,
            }],
            anomalies: &[Some("estado 200".into())],
        };
        assert_eq!(
            export_csv(&rows, &extra),
            "num,payload,status,length,time,error,anomaly,\"match: x,y\",extract: id\r\n\
             1,\"a\"\",b\",200,0,0,,estado 200,true,7\r\n"
        );
        let v: Value = serde_json::from_str(&export_json(&rows, &extra)).unwrap();
        assert_eq!((&v[0]["match: x,y"], &v[0]["extract: id"]), (&json!(true), &json!("7")));
        assert_eq!(v[0]["payload"], "a\",b");
        assert!(v[0].get("request").is_none());
    }

    #[test]
    fn estimate_counts_batches() {
        let pool = PoolConfig { concurrency: 10, delay_ms: 1000, ..Default::default() };
        assert_eq!(pool.estimate(20), Duration::from_millis(1300));
    }

    /// Backend falso que responde 200 a cada conexión.
    fn fake_backend() -> String {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { return };
                let _ = stream.read(&mut [0; 4096]);
                let body = r#"{"status_code": 204, "size": 3, "elapsed": 0.0021}"#;
                let _ = write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nConnection: close\r\n\
                     Content-Length: {}\r\n\r\n{body}",
                    body.len()
                );
            }
        });
        url
    }

    fn attack(delay_ms: u64) -> Attack {
        Attack {
            kind: AttackType::Targeted,
            method: "GET".into(),
            url: "http://t/§x§".into(),
            headers: String::new(),
            body: String::new(),
            payloads: vec![list("a\nb\nc\nd")],
            pool: PoolConfig { concurrency: 2, delay_ms, ..Default::default() },
            grep: GrepConfig::default(),
        }
    }

    fn block_on<T>(f: impl Future<Output = T>) -> T {
        let mut rt = tokio::runtime::Builder::new_current_thread();
        rt.enable_all().build().unwrap().block_on(f)
    }

    #[test]
    fn runs_every_request() {
        let (_cancel, stop) = watch::channel(false);
        let (tx, rx) = mpsc::channel();
        block_on(run_attack(ApiClient::new(fake_backend()), attack(0), stop, tx));
        let mut rows: Vec<_> = rx.iter().map(|(r, _)| r).collect();
        rows.sort_by_key(|r| r.num);
        let payloads: Vec<_> = rows.iter().map(|r| r.payload.as_str()).collect();
        assert_eq!(payloads, ["a", "b", "c", "d"]);
        assert_eq!((rows[0].status, rows[0].length, rows[0].time), (204, 3, 2));
    }

    /// Detener (o soltar el control) interrumpe el delay entre lotes.
    #[test]
    fn stop_interrupts_the_delay() {
        for explicit in [true, false] {
            let (cancel, stop) = watch::channel(false);
            let (tx, rx) = mpsc::channel();
            let start = Instant::now();
            block_on(async {
                let api = ApiClient::new(fake_backend());
                let run = run_attack(api, attack(60_000), stop, tx);
                let stopper = async {
                    tokio::time::sleep(Duration::from_millis(300)).await;
                    if explicit {
                        let _ = cancel.send(true);
                        tokio::time::sleep(Duration::from_millis(50)).await;
                    }
                    drop(cancel);
                };
                tokio::join!(run, stopper);
            });
            assert!(start.elapsed() < Duration::from_secs(10));
            assert_eq!(rx.iter().count(), 2);
        }
    }
}
