//! Lanzar Chromium/Chrome pre-configurado contra el proxy de Blackwire y
//! confiando en su CA (paridad con `browser.py` de PySide6).

use std::path::{Path, PathBuf};
use std::process::Command;

const BROWSER_CANDIDATES: &[&str] = &[
    "chromium",
    "chromium-browser",
    "google-chrome",
    "google-chrome-stable",
    "chrome",
    "brave",
    "brave-browser",
    "microsoft-edge",
    "microsoft-edge-stable",
    // Fuera del PATH en macOS y Windows.
    "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
    "/Applications/Chromium.app/Contents/MacOS/Chromium",
    "/Applications/Microsoft Edge.app/Contents/MacOS/Microsoft Edge",
    "C:/Program Files/Google/Chrome/Application/chrome.exe",
    "C:/Program Files (x86)/Google/Chrome/Application/chrome.exe",
    "C:/Program Files (x86)/Microsoft/Edge/Application/msedge.exe",
];

pub fn resolve_ca_path() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    let home = PathBuf::from(home);
    for cand in [
        home.join(".mitmproxy").join("mitmproxy-ca-cert.pem"),
        home.join("Blackwire").join("certs").join("mitmproxy-ca-cert.pem"),
    ] {
        if cand.exists() {
            return Some(cand);
        }
    }
    None
}

fn which(name: &str) -> Option<PathBuf> {
    if name.contains('/') {
        let p = PathBuf::from(name);
        return p.exists().then_some(p);
    }
    let path = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path) {
        let cand = dir.join(name);
        if cand.is_file() {
            return Some(cand);
        }
    }
    None
}

pub fn find_browser() -> Option<String> {
    BROWSER_CANDIDATES
        .iter()
        .find(|n| which(n).is_some())
        .map(|n| n.to_string())
}

/// SHA-256 (base64) del SubjectPublicKeyInfo del CA (pin de Chromium).
fn compute_spki(ca: &Path) -> Option<String> {
    let out = Command::new("sh")
        .arg("-c")
        .arg(format!(
            "openssl x509 -in \"{}\" -pubkey -noout | openssl pkey -pubin -outform der 2>/dev/null | openssl dgst -sha256 -binary | base64",
            ca.display()
        ))
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let s = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if s.is_empty() { None } else { Some(s) }
}

/// Dirección del proxy vista desde aquí, y si está en este equipo. El proxy corre junto
/// al backend: si escucha en todas las interfaces, se llega por la dirección de este.
fn proxy_host(listen: &str, base_url: &str) -> (String, bool) {
    let url = url::Url::parse(base_url).ok();
    let backend = url.as_ref().and_then(url::Url::host_str).unwrap_or("127.0.0.1");
    let local = matches!(backend, "127.0.0.1" | "localhost" | "[::1]");
    let host = match listen {
        "" | "0.0.0.0" | "::" | "0.0.0.0/0" if local => "127.0.0.1",
        "" | "0.0.0.0" | "::" | "0.0.0.0/0" => backend,
        other => other,
    };
    (host.to_string(), local)
}

/// URL del proxy de este backend, para programas de este equipo.
pub fn proxy_url(listen: &str, port: u16) -> String {
    format!("http://{}:{port}", proxy_host(listen, crate::api::base_url()).0)
}

/// Con el mismo perfil, Chromium reutiliza la ventana abierta y también su proxy: cada
/// backend remoto lleva el suyo.
fn profile_name(host: &str, port: &str, local: bool) -> String {
    if local {
        return "chromium-profile".into();
    }
    let safe = |c: char| if c.is_ascii_alphanumeric() || c == '.' { c } else { '_' };
    format!("chromium-profile-{}-{port}", host.chars().map(safe).collect::<String>())
}

/// Lanza Chromium (u otro) apuntando al proxy host:port con su perfil dedicado.
pub fn launch_chromium(host: &str, port: &str) -> (bool, String) {
    let Some(binary) = find_browser() else {
        return (
            false,
            "No se encontró Chromium/Chrome. Instalá chromium o google-chrome.".into(),
        );
    };
    let (connect_host, local) = proxy_host(host, crate::api::base_url());
    let profile = std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
        .join(".cache/blackwire")
        .join(profile_name(&connect_host, port, local));
    let _ = std::fs::create_dir_all(&profile);

    let mut args: Vec<String> = vec![
        format!("--proxy-server=http://{connect_host}:{port}"),
        "--proxy-bypass-list=<-loopback>".into(),
        format!("--user-data-dir={}", profile.display()),
        "--no-first-run".into(),
        "--no-default-browser-check".into(),
        // Sin la barra de «marca de línea de comandos no admitida» por las del CA.
        "--test-type".into(),
    ];
    let mut trust = "sin pin de CA (se ignoran TODOS los errores de cert)";
    // El CA de este equipo no es el de un backend remoto.
    if let Some(ca) = resolve_ca_path().filter(|_| local) {
        if let Some(spki) = compute_spki(&ca) {
            args.push(format!("--ignore-certificate-errors-spki-list={spki}"));
            trust = "confiando en el CA de Blackwire";
        } else {
            args.push("--ignore-certificate-errors".into());
        }
    } else {
        args.push("--ignore-certificate-errors".into());
    }

    match Command::new(&binary).args(&args).spawn() {
        Ok(_) => (true, format!("Navegador abierto en {connect_host}:{port} ({trust})")),
        Err(e) => (false, format!("No se pudo lanzar el navegador: {e}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// El navegador no puede acabar en el proxy de otro backend.
    #[test]
    fn browser_uses_the_proxy_of_its_backend() {
        let at = |listen, base| proxy_host(listen, base);
        let here = "http://127.0.0.1:5000";
        assert_eq!(at("0.0.0.0", here), ("127.0.0.1".into(), true));
        assert_eq!(at("", "http://localhost:5000"), ("127.0.0.1".into(), true));
        assert_eq!(at("", "http://10.0.0.4:5000"), ("10.0.0.4".into(), false));
        assert_eq!(at("10.0.0.9", "http://10.0.0.4:5000"), ("10.0.0.9".into(), false));
        assert_eq!(profile_name("127.0.0.1", "8080", true), "chromium-profile");
        assert_eq!(profile_name("[::2]", "81", false), "chromium-profile-___2_-81");
    }
}
