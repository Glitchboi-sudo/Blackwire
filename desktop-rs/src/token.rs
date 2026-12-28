//! Token de la API: lo comparten la app, el servidor MCP y el backend.
//!
//! Se genera una vez y se guarda, legible solo por el usuario, junto a los ajustes
//! (`api-token`). `BLACKWIRE_TOKEN` lo sustituye, p. ej. con un backend remoto.

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

pub const HEADER: &str = "X-Blackwire-Token";

static TOKEN: OnceLock<Option<String>> = OnceLock::new();

/// Token para hablar con `base`; `None` si no hay (o en los tests).
pub fn for_url(base: &str) -> Option<&'static str> {
    if cfg!(test) || base == crate::api::OFFLINE_URL {
        return None;
    }
    let from_env = std::env::var("BLACKWIRE_TOKEN").is_ok_and(|t| !t.trim().is_empty());
    // El token local no se manda a otros equipos.
    if !from_env && !is_loopback(base) {
        return None;
    }
    TOKEN.get_or_init(load).as_deref()
}

fn is_loopback(base: &str) -> bool {
    let url = url::Url::parse(base).ok();
    let host = url.as_ref().and_then(url::Url::host_str);
    matches!(host, Some("127.0.0.1" | "localhost" | "[::1]"))
}

fn load() -> Option<String> {
    if let Ok(token) = std::env::var("BLACKWIRE_TOKEN") {
        if !token.trim().is_empty() {
            return Some(token.trim().to_string());
        }
    }
    let path = crate::settings::config_dir()?.join("api-token");
    match load_or_create(&path) {
        Ok(token) => Some(token),
        Err(e) => {
            eprintln!("api-token: {}: {e}", path.display());
            None
        }
    }
}

fn read(path: &Path) -> Option<String> {
    let text = std::fs::read_to_string(path).ok()?;
    Some(text.trim().to_string()).filter(|t| !t.is_empty())
}

/// Lee el token o lo crea. El archivo aparece completo o no aparece: la app y el
/// MCP pueden arrancar a la vez y deben acabar con el mismo.
fn load_or_create(path: &Path) -> std::io::Result<String> {
    if let Some(token) = read(path) {
        return Ok(token);
    }
    let dir: PathBuf = path.parent().map(Path::to_path_buf).unwrap_or_default();
    std::fs::create_dir_all(&dir)?;
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes).map_err(std::io::Error::other)?;
    let token: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
    // `tempfile` lo crea con permisos 0600.
    let mut file = tempfile::NamedTempFile::new_in(&dir)?;
    file.write_all(token.as_bytes())?;
    if path.exists() {
        // Vacío: no hay nada que conservar.
        file.persist(path).map_err(|e| e.error)?;
        return Ok(token);
    }
    match file.persist_noclobber(path) {
        Ok(_) => Ok(token),
        Err(e) => read(path).ok_or(e.error),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn token_is_created_once_and_private() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sub").join("api-token");
        let token = load_or_create(&path).unwrap();
        assert_eq!(token.len(), 64);
        assert_eq!(load_or_create(&path).unwrap(), token);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        std::fs::write(&path, "\n").unwrap();
        assert_eq!(load_or_create(&path).unwrap().len(), 64);
    }

    #[test]
    fn only_loopback_gets_the_local_token() {
        assert!(is_loopback("http://127.0.0.1:5000"));
        assert!(is_loopback("http://localhost:5001"));
        assert!(!is_loopback("http://10.0.0.5:5000"));
        assert!(!is_loopback("http://127.0.0.1.evil.example"));
    }
}
