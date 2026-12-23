//! Scanner de datos sensibles sobre el historial de requests.
//!
//! Puerto de `sensitive.py`: patrones, entropía y escaneo en cliente. El detalle
//! de cada request se baja con concurrencia limitada y se escanea fuera del hilo
//! de la UI.

use std::collections::{BTreeSet, HashMap};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, mpsc};

use fancy_regex::{Regex, RegexBuilder};
use futures_util::StreamExt as _;
use futures_util::stream;

use crate::api::ApiClient;
use crate::bridge::{EventSink, UiCommand, UiEvent, UiTx};
use crate::models::{RequestDetail, SearchResponse};
use crate::rawhttp::headers_to_lines;

/// Todo el historial en una sola página: paginar con tráfico entrando repite
/// unas filas y se salta otras.
const PAGE_SIZE: i64 = 100_000_000;
const MATCH_MAX_CHARS: usize = 200;
/// Tope de memoria; al alcanzarlo se avisa.
const MAX_RESULTS: usize = 200_000;
/// Pasos de backtracking antes de abandonar una regex patológica.
const BACKTRACK_LIMIT: usize = 1_000_000;

// --- Modelos de configuración ---

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Section {
    ReqUrl,
    ReqHeaders,
    ReqBody,
    RespHeaders,
    RespBody,
}

impl Section {
    pub const ALL: [Section; 5] = [
        Section::ReqUrl,
        Section::ReqHeaders,
        Section::ReqBody,
        Section::RespHeaders,
        Section::RespBody,
    ];

    pub fn key(self) -> &'static str {
        match self {
            Section::ReqUrl => "reqUrl",
            Section::ReqHeaders => "reqHeaders",
            Section::ReqBody => "reqBody",
            Section::RespHeaders => "respHeaders",
            Section::RespBody => "respBody",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Section::ReqUrl => "URL request",
            Section::ReqHeaders => "Headers request",
            Section::ReqBody => "Body request",
            Section::RespHeaders => "Headers response",
            Section::RespBody => "Body response",
        }
    }
}

#[derive(Debug, Clone)]
pub struct PatternDef {
    pub name: String,
    pub regex: String,
    pub category: String,
    pub sections: Vec<Section>,
    pub enabled: bool,
}

#[derive(Debug, Clone)]
pub struct PatternGroup {
    pub key: &'static str,
    pub label: &'static str,
    pub enabled: bool,
    pub patterns: Vec<PatternDef>,
}

/// Grupo de los patrones que añade el usuario.
pub const CUSTOM: &str = "custom";

const RH_RB: &[Section] = &[Section::RespHeaders, Section::RespBody];
const RB: &[Section] = &[Section::RespBody];
const REQH_RESPH: &[Section] = &[Section::ReqHeaders, Section::RespHeaders];

fn pat(name: &str, regex: &str, category: &str, sections: &[Section]) -> PatternDef {
    PatternDef {
        name: name.into(),
        regex: regex.into(),
        category: category.into(),
        sections: sections.to_vec(),
        enabled: true,
    }
}

const FILE_EXTENSIONS: &[&str] = &[
    ".zip",
    ".tar",
    ".gz",
    ".rar",
    ".7z",
    ".bz2",
    ".xz",
    ".tar.gz",
    ".tgz",
    ".pem",
    ".crt",
    ".cer",
    ".der",
    ".p12",
    ".pfx",
    ".key",
    ".csr",
    ".jks",
    ".keystore",
    ".kdbx",
    ".kdb",
    ".1pif",
    ".cfg",
    ".conf",
    ".config",
    ".ini",
    ".properties",
    ".yaml",
    ".yml",
    ".toml",
    ".xml",
    ".json",
    ".env",
    ".sql",
    ".sqlite",
    ".db",
    ".mdb",
    ".dump",
    ".bak",
    ".bkp",
    ".doc",
    ".docx",
    ".xls",
    ".xlsx",
    ".csv",
    ".pdf",
    ".log",
    ".swp",
    ".swo",
    ".DS_Store",
    ".htaccess",
    ".htpasswd",
    ".npmrc",
    ".pypirc",
    ".git",
    ".svn",
    ".hg",
];

/// Patrones default portados de `SENS_GENERAL` / `SENS_TOKENS` / `SENS_URLS` /
/// `SENS_FILES` del frontend web.
pub fn default_patterns() -> Vec<PatternGroup> {
    let general = vec![
        pat(
            "Generic Token",
            r#"(?:token)[^&|;?,]{0,32}?['"][a-zA-Z0-9_\-+=\/\\]{10,}['"]"#,
            "Credentials",
            RH_RB,
        ),
        pat(
            "Generic Password",
            r#"(?:password|passwd|pwd)[^&|;?,]{0,32}?['"][^'"]{6,}['"]"#,
            "Credentials",
            RH_RB,
        ),
        pat(".env Config", r"\.env", "Configuration", RB),
        pat(
            "Private IPv4",
            r"(?:10\.(?:[0-9]{1,3}\.){2}[0-9]{1,3}|172\.(?:1[6-9]|2[0-9]|3[01])\.(?:[0-9]{1,3}\.)[0-9]{1,3}|192\.168\.[0-9]{1,3}\.[0-9]{1,3})",
            "Network",
            RH_RB,
        ),
        pat(
            "Email Address",
            r"[a-zA-Z0-9._%+-]+@[a-zA-Z0-9.-]{3,128}\.[a-zA-Z]{2,32}",
            "Contact",
            RH_RB,
        ),
        pat(
            "Basic Auth Header",
            r"Basic\s+[A-Za-z0-9+/=]{10,}",
            "Credentials",
            REQH_RESPH,
        ),
        pat(
            "Bearer Token Header",
            r"Bearer\s+[A-Za-z0-9._~+/=-]{10,}",
            "Credentials",
            REQH_RESPH,
        ),
        pat(
            "JDBC Connection String",
            r#"jdbc:[a-z:]+://[^\s"']+"#,
            "Configuration",
            RB,
        ),
        pat(
            "SSH Private Key",
            r"-----BEGIN (?:RSA |DSA |EC |OPENSSH )?PRIVATE KEY-----",
            "Data Security",
            RB,
        ),
    ];

    let mut tokens = vec![
        pat(
            "AWS Access Key ID",
            r"(?:A3T[A-Z0-9]|AKIA|AGPA|AIDA|AROA|AIPA|ANPA|ANVA|ASIA)[A-Z0-9]{16}",
            "AWS",
            RH_RB,
        ),
        pat(
            "AWS Secret Key",
            r#"(?:aws)[^;]{0,32}?['"][0-9a-zA-Z/+=]{40}['"]"#,
            "AWS",
            RH_RB,
        ),
        pat(
            "Amazon MWS Token",
            r"amzn\.mws\.[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}",
            "Amazon",
            RH_RB,
        ),
        pat("Google API Key", r"AIza[0-9A-Za-z\-_]{35}", "Google", RH_RB),
        pat("Google OAuth Token", r"ya29\.[0-9A-Za-z\-_]{32,48}", "Google", RH_RB),
        pat(
            "Google OAuth Client ID",
            r"\.apps\.googleusercontent\.com",
            "Google",
            RH_RB,
        ),
        pat(
            "Google OAuth Client Secret",
            r"GOCSPX-[0-9a-zA-Z\-_]{28}",
            "Google",
            RH_RB,
        ),
        pat("MailGun API Key", r"key-[0-9a-f]{32}", "Email", RH_RB),
        pat(
            "SendGrid API Key",
            r"SG\.[0-9A-Za-z\-_]{22}\.[0-9A-Za-z\-_]{43}",
            "Email",
            RH_RB,
        ),
        pat("NuGet API Key", r"oy2[a-z0-9]{43}", "Package", RH_RB),
        pat(
            "Slack Token",
            r"x(?:ox[psboare]|app)(?:-[a-zA-Z0-9]{1,64}){1,5}",
            "Communication",
            RH_RB,
        ),
        pat("Twilio SID", r"SK[0-9a-zA-Z]{32}", "Communication", RH_RB),
        pat(
            "Square Token",
            r"sq0(?:atp|csp|idp)-[0-9A-Za-z\-_]{22,43}",
            "Payment",
            RH_RB,
        ),
        pat(
            "Stripe Secret Key",
            r"[sr]k_(?:live|test)_[0-9a-zA-Z]{24}",
            "Payment",
            RH_RB,
        ),
        pat("Stripe Webhook Secret", r"whsec_[0-9a-zA-Z]{32}", "Payment", RH_RB),
        pat("GitHub Token", r"gh[pousr]_[A-Za-z0-9]{36}", "Source Control", RH_RB),
        pat(
            "GitHub Fine-grained PAT",
            r"github_pat_[0-9a-zA-Z]{22}_[0-9a-zA-Z]{59}",
            "Source Control",
            RH_RB,
        ),
        pat("OpenAI API Key", r"sk-[a-zA-Z0-9]{40,128}", "AI/ML", RH_RB),
        pat(
            "Heroku API Key",
            r"[0-9a-fA-F]{8}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{12}",
            "Cloud",
            RH_RB,
        ),
        pat(
            "Facebook Access Token",
            r"EAACEdEose0cBA[0-9A-Za-z]+",
            "Communication",
            RH_RB,
        ),
        pat(
            "Twitter Secret",
            r#"(?:twitter)[^;]{0,32}?['"][0-9a-zA-Z]{35,44}['"]"#,
            "Communication",
            RH_RB,
        ),
        pat(
            "Twitch API Token",
            r#"(?:twitch)[^;]{0,32}?['"][0-9a-z]{30}['"]"#,
            "Communication",
            RH_RB,
        ),
        pat("Mailchimp API Key", r"[0-9a-f]{32}-us[0-9]{1,2}", "Email", RH_RB),
        pat(
            "JWT Token",
            r"eyJ[A-Za-z0-9_-]{10,}\.[A-Za-z0-9_-]{10,}\.[A-Za-z0-9_-]{10,}",
            "Credentials",
            &[Section::ReqHeaders, Section::RespHeaders, Section::RespBody],
        ),
    ];
    // Igual que el default web: Heroku arranca deshabilitado.
    if let Some(heroku) = tokens.iter_mut().find(|p| p.name == "Heroku API Key") {
        heroku.enabled = false;
    }

    let urls = vec![
        pat(
            "Slack Webhook",
            r"hooks\.slack\.com/services/T[a-zA-Z0-9_]{8,}/B[a-zA-Z0-9_]{8,}/[a-zA-Z0-9_]{24}",
            "Webhooks",
            RB,
        ),
        pat(
            "Teams Webhook",
            r"outlook\.office(?:365)?\.com/webhook/[a-zA-Z0-9\-@]+",
            "Webhooks",
            RB,
        ),
        pat("Teams Incoming Webhook", r"\.webhook\.office\.com", "Webhooks", RB),
        pat(
            "Firebase DB URL",
            r"\.(?:firebaseio\.com|firebasedatabase\.app)",
            "Cloud",
            RB,
        ),
        pat(
            "AWS S3 Bucket",
            r#"s3(?:\.[a-z0-9-]+)?\.amazonaws\.com(?:/[^\s"'<>]+)?"#,
            "Cloud Storage",
            RB,
        ),
        pat("Azure Blob Storage", r"blob\.core\.windows\.net", "Cloud Storage", RB),
        pat("Google Cloud Storage", r"gs://[a-z\d\-]{3,63}", "Cloud Storage", RB),
        pat(
            "Amazon ARN",
            r"arn:aws(?:-(?:cn|us-gov|iso-[bcd]))?:[a-zA-Z0-9\-]+:[a-z0-9\-]*:[0-9]{0,12}:[a-zA-Z0-9\-_/:.]+",
            "AWS",
            RB,
        ),
        pat(
            "Discord Webhook",
            r"discord(?:app)?\.com/api/webhooks/[0-9]+/[A-Za-z0-9_-]+",
            "Webhooks",
            RB,
        ),
    ];

    let files = FILE_EXTENSIONS
        .iter()
        .map(|ext| PatternDef {
            name: ext.to_string(),
            regex: format!(r"{}(?:\?|$|#)", ext.replace('.', r"\.")),
            category: "Files".into(),
            sections: vec![Section::ReqUrl],
            enabled: true,
        })
        .collect();

    vec![
        PatternGroup {
            key: "general",
            label: "General",
            enabled: true,
            patterns: general,
        },
        PatternGroup {
            key: "tokens",
            label: "Tokens",
            enabled: true,
            patterns: tokens,
        },
        PatternGroup { key: "urls", label: "URLs", enabled: true, patterns: urls },
        PatternGroup { key: "files", label: "Files", enabled: true, patterns: files },
        PatternGroup {
            key: CUSTOM,
            label: "Custom",
            enabled: true,
            patterns: Vec::new(),
        },
    ]
}

/// Entropía de Shannon (bits/símbolo) del string; 0 para vacío o uniforme.
pub fn entropy(s: &str) -> f64 {
    if s.is_empty() {
        return 0.0;
    }
    let mut freq: HashMap<char, usize> = HashMap::new();
    let mut len = 0usize;
    for c in s.chars() {
        *freq.entry(c).or_insert(0) += 1;
        len += 1;
    }
    let len = len as f64;
    freq.values()
        .map(|&n| {
            let p = n as f64 / len;
            -p * p.log2()
        })
        .sum()
}

// --- Escaneo ---

#[derive(Debug, Clone)]
pub struct SensitiveMatch {
    pub category: String,
    pub matched_text: String,
    pub pattern_name: String,
    pub request_id: i64,
    pub method: String,
    pub url: String,
    pub section: Section,
    pub entropy: f64,
}

/// Cómo terminó un escaneo.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct Summary {
    pub cancelled: bool,
    /// Se alcanzó el máximo de resultados.
    pub capped: bool,
    /// Requests cuyo detalle no se pudo leer.
    pub failed: usize,
    /// Patrones abandonados en alguna sección por backtracking excesivo.
    pub aborted: BTreeSet<String>,
}

#[derive(Debug)]
pub enum ScanEvent {
    Matches(Vec<SensitiveMatch>),
    Finished(Summary),
    Error(String),
}

#[derive(Debug, Default)]
pub struct ScanProgress {
    pub scanned: AtomicUsize,
    pub total: AtomicUsize,
}

#[derive(Debug, Clone)]
pub struct ScanConfig {
    pub groups: Vec<PatternGroup>,
    pub batch_size: usize,
    /// Caracteres del body de la response; 0 = sin límite.
    pub max_body_size: usize,
    pub scope_only: bool,
    pub entropy_min: f64,
}

#[derive(Debug)]
pub struct CompiledPattern {
    pub name: String,
    pub category: String,
    pub regex: Regex,
    pub sections: Vec<Section>,
}

/// Compila una regex sin distinguir mayúsculas. Admite lookaround y
/// referencias, como el `re` de Python.
pub fn compile(regex: &str) -> Result<Regex, String> {
    RegexBuilder::new(regex)
        .case_insensitive(true)
        .backtrack_limit(BACKTRACK_LIMIT)
        .build()
        .map_err(|e| e.to_string())
}

fn enabled(groups: &[PatternGroup]) -> impl Iterator<Item = &PatternDef> {
    let patterns = groups.iter().filter(|g| g.enabled).flat_map(|g| &g.patterns);
    patterns.filter(|p| p.enabled)
}

/// Patrones que usaría un escaneo, sin compilarlos.
pub fn enabled_count(groups: &[PatternGroup]) -> usize {
    enabled(groups).count()
}

/// Compila los patrones habilitados; descarta las regex inválidas.
pub fn compile_patterns(groups: &[PatternGroup]) -> Vec<CompiledPattern> {
    enabled(groups)
        .filter_map(|p| {
            Some(CompiledPattern {
                name: p.name.clone(),
                category: p.category.clone(),
                regex: compile(&p.regex).ok()?,
                sections: p.sections.clone(),
            })
        })
        .collect()
}

/// Secciones de una request como texto plano (headers serializados "k: v").
#[derive(Debug, Default, Clone)]
pub struct Sections {
    pub req_url: String,
    pub req_headers: String,
    pub req_body: String,
    pub resp_headers: String,
    pub resp_body: String,
}

impl Sections {
    pub fn get(&self, section: Section) -> &str {
        match section {
            Section::ReqUrl => &self.req_url,
            Section::ReqHeaders => &self.req_headers,
            Section::ReqBody => &self.req_body,
            Section::RespHeaders => &self.resp_headers,
            Section::RespBody => &self.resp_body,
        }
    }

    /// `max_body_size` solo recorta el body de la response, como el original.
    pub fn from_detail(detail: &RequestDetail, max_body_size: usize) -> Self {
        let resp_body = detail.response_body.as_deref().unwrap_or_default();
        let resp_headers = detail.response_headers.as_ref().map(headers_to_lines);
        let limit = if max_body_size == 0 { usize::MAX } else { max_body_size };
        Self {
            req_url: detail.url.clone(),
            req_headers: headers_to_lines(&detail.headers),
            req_body: detail.body.clone().unwrap_or_default(),
            resp_headers: resp_headers.unwrap_or_default(),
            resp_body: truncate_chars(resp_body, limit).to_string(),
        }
    }
}

fn truncate_chars(s: &str, max: usize) -> &str {
    s.char_indices().nth(max).map_or(s, |(i, _)| &s[..i])
}

/// Aplica los patrones a un request. Devuelve los hallazgos con entropía
/// suficiente y los patrones abandonados.
pub fn scan_detail(
    patterns: &[CompiledPattern],
    detail: &RequestDetail,
    max_body_size: usize,
    entropy_min: f64,
) -> (Vec<SensitiveMatch>, BTreeSet<String>) {
    let sections = Sections::from_detail(detail, max_body_size);
    let mut out = Vec::new();
    let mut aborted = BTreeSet::new();
    for pat in patterns {
        for &section in &pat.sections {
            for found in pat.regex.find_iter(sections.get(section)) {
                let Ok(found) = found else {
                    aborted.insert(pat.name.clone());
                    break;
                };
                let matched = found.as_str();
                let entropy = entropy(matched);
                if matched.is_empty() || entropy < entropy_min {
                    continue;
                }
                let shown = truncate_chars(matched, MATCH_MAX_CHARS);
                let dots = if shown.len() < matched.len() { "..." } else { "" };
                out.push(SensitiveMatch {
                    category: pat.category.clone(),
                    matched_text: format!("{shown}{dots}"),
                    pattern_name: pat.name.clone(),
                    request_id: detail.id,
                    method: detail.method.clone(),
                    url: detail.url.clone(),
                    section,
                    entropy,
                });
            }
        }
    }
    (out, aborted)
}

/// Filtrado de la vista: texto libre (patrón, categoría, match, url), umbral de
/// entropía y, con `unique_only`, una fila por (patrón, match). Devuelve índices.
pub fn filter_indices(
    matches: &[SensitiveMatch],
    text: &str,
    unique_only: bool,
    entropy_min: f64,
) -> Vec<usize> {
    let needle = text.to_lowercase();
    let hit = |m: &SensitiveMatch| {
        needle.is_empty()
            || [&m.pattern_name, &m.category, &m.matched_text, &m.url]
                .iter()
                .any(|field| field.to_lowercase().contains(&needle))
    };
    let mut seen = std::collections::HashSet::new();
    let shown = matches.iter().enumerate().filter(|(_, m)| {
        m.entropy >= entropy_min
            && hit(m)
            && (!unique_only
                || seen.insert((m.pattern_name.as_str(), m.matched_text.as_str())))
    });
    shown.map(|(i, _)| i).collect()
}

/// Lanza el escaneo en el runtime del bridge. Devuelve el canal de eventos,
/// el progreso compartido y el flag de cancelación.
pub fn spawn_scan(
    cmd: &UiTx,
    config: ScanConfig,
) -> (mpsc::Receiver<ScanEvent>, Arc<ScanProgress>, Arc<AtomicBool>) {
    let (tx, rx) = mpsc::channel();
    let progress = Arc::new(ScanProgress::default());
    let cancel = Arc::new(AtomicBool::new(false));
    let shared = (progress.clone(), cancel.clone());
    let _ = cmd.send(UiCommand::Run(Box::new(move |api, sink| {
        Box::pin(async move {
            let end =
                match run_scan(api, config, &tx, &shared.0, &shared.1, &sink).await {
                    Ok(summary) => ScanEvent::Finished(summary),
                    Err(e) => ScanEvent::Error(e),
                };
            let _ = tx.send(end);
            sink.send(UiEvent::Repaint);
        })
    })));
    (rx, progress, cancel)
}

async fn run_scan(
    api: ApiClient,
    config: ScanConfig,
    tx: &mpsc::Sender<ScanEvent>,
    progress: &ScanProgress,
    cancel: &AtomicBool,
    sink: &EventSink,
) -> Result<Summary, String> {
    let ScanConfig { groups, batch_size, max_body_size, scope_only, entropy_min } =
        config;
    let compiled = tokio::task::spawn_blocking(move || compile_patterns(&groups)).await;
    let patterns = Arc::new(compiled.map_err(|e| e.to_string())?);
    if patterns.is_empty() {
        return Err("No hay patrones habilitados".into());
    }
    let body = serde_json::json!({
        "page": 1,
        "page_size": PAGE_SIZE,
        "saved_only": false,
        "in_scope_only": scope_only,
    });
    let list: SearchResponse =
        api.post("/api/requests/search", &body).await.map_err(|e| e.to_string())?;
    progress.total.store(list.requests.len(), Ordering::Relaxed);

    // El orden de los resultados sigue al del historial.
    let mut scans = stream::iter(list.requests)
        .map(|request| {
            let (api, patterns) = (api.clone(), patterns.clone());
            async move {
                let path = format!("/api/v2/requests/{}/detail?full=true", request.id);
                let detail: RequestDetail = api.get(&path).await.ok()?;
                // Las regex pueden tardar: fuera de los hilos de red.
                tokio::task::spawn_blocking(move || {
                    scan_detail(&patterns, &detail, max_body_size, entropy_min)
                })
                .await
                .ok()
            }
        })
        .buffered(batch_size.clamp(1, 100));

    let mut summary = Summary::default();
    let mut left = MAX_RESULTS;
    while let Some(result) = scans.next().await {
        if cancel.load(Ordering::Relaxed) {
            summary.cancelled = true;
            break;
        }
        progress.scanned.fetch_add(1, Ordering::Relaxed);
        let Some((mut found, aborted)) = result else {
            summary.failed += 1;
            continue;
        };
        summary.aborted.extend(aborted);
        summary.capped = found.len() > left;
        found.truncate(left);
        left -= found.len();
        if !found.is_empty() {
            // Nadie escucha: el tab cambió de proyecto o empezó otro escaneo.
            if tx.send(ScanEvent::Matches(found)).is_err() {
                break;
            }
            sink.send(UiEvent::Repaint);
        }
        if summary.capped {
            break;
        }
    }
    Ok(summary)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn entropy_empty_is_zero() {
        assert_eq!(entropy(""), 0.0);
    }

    #[test]
    fn entropy_uniform_is_zero() {
        assert_eq!(entropy("aaaaaaaaaaaaaaaa"), 0.0);
    }

    #[test]
    fn entropy_two_symbols_balanced_is_one() {
        let e = entropy("abababababababab");
        assert!((e - 1.0).abs() < 1e-9, "entropía {e}");
    }

    #[test]
    fn entropy_random_beats_repetitive() {
        let low = entropy("abcabcabcabcabcabcabcabc");
        let high = entropy("aZ9xQ2mLpW8vN4rT6yB1cK3d");
        assert!(high > low, "{high} debería superar a {low}");
    }

    #[test]
    fn default_patterns_are_valid_and_never_match_empty() {
        let groups = default_patterns();
        assert_eq!(groups.len(), 5);
        for group in groups.iter().filter(|g| g.key != CUSTOM) {
            assert!(!group.patterns.is_empty(), "grupo {} vacío", group.key);
            for p in &group.patterns {
                let re = compile(&p.regex).unwrap_or_else(|e| {
                    panic!("regex inválida {} ({}): {e}", p.name, group.key)
                });
                assert!(
                    re.find("").unwrap().is_none(),
                    "{} ({}) coincide con texto vacío",
                    p.name,
                    group.key
                );
            }
        }
    }

    #[test]
    fn heroku_disabled_by_default() {
        let groups = default_patterns();
        let tokens = groups.iter().find(|g| g.key == "tokens").unwrap();
        let heroku =
            tokens.patterns.iter().find(|p| p.name == "Heroku API Key").unwrap();
        assert!(!heroku.enabled);
    }

    fn single_group(p: PatternDef) -> Vec<PatternGroup> {
        vec![PatternGroup {
            key: "test",
            label: "Test",
            enabled: true,
            patterns: vec![p],
        }]
    }

    fn response(id: i64, body: &str) -> RequestDetail {
        let response_body = Some(body.to_string());
        RequestDetail { id, method: "GET".into(), response_body, ..Default::default() }
    }

    fn scan(pattern: PatternDef, detail: &RequestDetail) -> Vec<SensitiveMatch> {
        scan_detail(&compile_patterns(&single_group(pattern)), detail, 0, 0.0).0
    }

    #[test]
    fn scan_finds_match_with_category() {
        let pattern = pat("Email", r"[a-z]+@[a-z]+\.[a-z]{2,}", "Contact", RB);
        let found = scan(pattern, &response(42, "contacto: admin@example.com fin"));
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].category, "Contact");
        assert_eq!(found[0].matched_text, "admin@example.com");
        assert_eq!(found[0].request_id, 42);
        assert_eq!(found[0].section, Section::RespBody);
        assert!(found[0].entropy > 0.0);
    }

    #[test]
    fn scan_is_case_insensitive() {
        let pattern = pat("JWT", r"eyj[a-z0-9_\-]{2,}", "Credentials", RB);
        assert_eq!(scan(pattern, &response(1, "token=EYJhbGciOiJIUzI1")).len(), 1);
    }

    /// Regresión: el crate `regex` rechazaba estos patrones custom.
    #[test]
    fn python_syntax_is_supported() {
        let ahead = pat("L", r"(?<=id=)\d+(?!\d|x)", "C", RB);
        assert_eq!(scan(ahead, &response(1, "id=12x id=34;")).len(), 1);
        let back = pat("B", r"(\w)\1", "C", RB);
        assert_eq!(scan(back, &response(1, "abba")).len(), 1);
        // Coincidencias vacías: se ignoran, no invalidan el patrón.
        let empty = pat("E", r"z*", "C", RB);
        assert_eq!(scan(empty, &response(1, "azzb")).len(), 1);
    }

    #[test]
    fn pathological_pattern_is_aborted() {
        let slow = pat("Lento", r"(a+)+(?=b)$", "C", RB);
        let detail = response(1, &"a".repeat(60));
        let patterns = compile_patterns(&single_group(slow));
        let (found, aborted) = scan_detail(&patterns, &detail, 0, 0.0);
        assert!(found.is_empty());
        assert!(aborted.contains("Lento"));
    }

    #[test]
    fn entropy_is_filtered_during_the_scan() {
        let patterns = compile_patterns(&single_group(pat("W", r"\w+", "C", RB)));
        let detail = response(1, "aaaa aZ9xQ2mLpW8vN4rT6y");
        assert_eq!(scan_detail(&patterns, &detail, 0, 3.5).0.len(), 1);
        assert_eq!(scan_detail(&patterns, &detail, 0, 0.0).0.len(), 2);
    }

    #[test]
    fn size_limit_only_cuts_the_response_body() {
        let mut detail = response(1, "áéíóú");
        detail.body = Some("cuerpo".into());
        let s = Sections::from_detail(&detail, 3);
        assert_eq!((s.resp_body.as_str(), s.req_body.as_str()), ("áéí", "cuerpo"));
        assert_eq!(Sections::from_detail(&detail, 0).resp_body, "áéíóú");
    }

    #[test]
    fn scan_skips_disabled_pattern_and_group() {
        let mut disabled_pat = pat("A", r"secret", "C", RB);
        disabled_pat.enabled = false;
        assert!(compile_patterns(&single_group(disabled_pat)).is_empty());

        let mut group = PatternGroup {
            key: "g",
            label: "g",
            enabled: false,
            patterns: vec![pat("A", r"secret", "C", RB)],
        };
        assert!(compile_patterns(std::slice::from_ref(&group)).is_empty());
        group.enabled = true;
        assert_eq!(compile_patterns(&[group]).len(), 1);
    }

    #[test]
    fn scan_truncates_long_matches() {
        let found =
            scan(pat("Long", r"[a-z]{10,}", "C", RB), &response(1, &"a".repeat(500)));
        assert_eq!(found.len(), 1);
        assert!(found[0].matched_text.ends_with("..."));
        assert_eq!(found[0].matched_text.chars().count(), MATCH_MAX_CHARS + 3);
    }

    #[test]
    fn file_extension_pattern_matches_url() {
        let groups = default_patterns();
        let files = groups.iter().find(|g| g.key == "files").unwrap().clone();
        let patterns = compile_patterns(&[files]);
        let env_in = |url: &str| {
            let detail = RequestDetail { url: url.into(), ..Default::default() };
            let (found, _) = scan_detail(&patterns, &detail, 0, 0.0);
            found.iter().any(|m| m.matched_text == ".env")
        };
        assert!(env_in("http://h/app/config.env"));
        assert!(!env_in("http://h/environments"));
    }

    fn m(text: &str, e: f64) -> SensitiveMatch {
        SensitiveMatch {
            category: "C".into(),
            matched_text: text.into(),
            pattern_name: "P".into(),
            request_id: 1,
            method: "GET".into(),
            url: "http://u/".into(),
            section: Section::RespBody,
            entropy: e,
        }
    }

    #[test]
    fn unique_is_per_pattern_and_text() {
        let mut other = m("aaa", 1.0);
        other.pattern_name = "Q".into();
        let ms = vec![m("aaa", 1.0), m("aaa", 2.0), m("bbb", 1.0), other];
        assert_eq!(filter_indices(&ms, "", true, 0.0), vec![0, 2, 3]);
        assert_eq!(filter_indices(&ms, "", false, 0.0), vec![0, 1, 2, 3]);
    }

    #[test]
    fn entropy_threshold_filters_low_entropy() {
        let ms = vec![m("low", 1.2), m("high", 4.4)];
        assert_eq!(filter_indices(&ms, "", false, 3.5), vec![1]);
        assert_eq!(filter_indices(&ms, "", false, 0.0), vec![0, 1]);
    }

    #[test]
    fn text_filter_matches_fields() {
        let mut a = m("secret-token", 3.0);
        a.url = "http://api.internal/login".into();
        let b = m("otro", 3.0);
        let ms = vec![a, b];
        assert_eq!(filter_indices(&ms, "internal", false, 0.0), vec![0]);
        assert_eq!(filter_indices(&ms, "SECRET", false, 0.0), vec![0]);
        assert_eq!(filter_indices(&ms, "nada", false, 0.0), Vec::<usize>::new());
    }
}
