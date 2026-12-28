//! Preferencias persistentes (equivalente a `settings.py`): tema, densidad,
//! idioma, URL del backend, última herramienta, atajos y layouts con nombre.
//!
//! Archivo JSON legible en el directorio de configuración del usuario
//! (`BLACKWIRE_CONFIG_DIR` lo cambia). La geometría de la ventana la guarda
//! eframe.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// Disposición de la página Proxy: fracciones (0..1) del área disponible.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Layout {
    /// Alto de la tabla del historial respecto al total.
    pub table: f32,
    /// Ancho del visor Request respecto a Request + Response.
    pub request: f32,
}

impl Default for Layout {
    fn default() -> Self {
        Self { table: 0.45, request: 0.5 }
    }
}

impl Layout {
    /// Evita paneles invisibles si el archivo trae valores fuera de rango.
    pub fn sanitized(self) -> Self {
        let fix = |v: f32, d: f32| if v.is_finite() { v.clamp(0.1, 0.9) } else { d };
        let d = Self::default();
        Self { table: fix(self.table, d.table), request: fix(self.request, d.request) }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub theme: String,
    pub density: String,
    pub language: String,
    pub base_url: String,
    pub last_tool: String,
    /// id de comando -> secuencia ("" = sin atajo).
    pub shortcuts: BTreeMap<String, String>,
    pub layout: Layout,
    pub layouts: BTreeMap<String, Layout>,
    #[serde(skip)]
    path: Option<PathBuf>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            theme: "GitHub Dark".into(),
            density: "comfortable".into(),
            language: "en".into(),
            base_url: crate::api::DEFAULT_BASE_URL.into(),
            last_tool: String::new(),
            shortcuts: BTreeMap::new(),
            layout: Layout::default(),
            layouts: BTreeMap::new(),
            path: None,
        }
    }
}

pub fn config_dir() -> Option<PathBuf> {
    if let Some(dir) = std::env::var_os("BLACKWIRE_CONFIG_DIR") {
        return Some(PathBuf::from(dir));
    }
    directories::ProjectDirs::from("com", "blackwire", "blackwire")
        .map(|d| d.config_dir().to_path_buf())
}

fn default_path() -> Option<PathBuf> {
    config_dir().map(|d| d.join("desktop.json"))
}

impl Settings {
    /// Lee las preferencias del usuario; las inválidas vuelven a los defaults.
    pub fn load() -> Self {
        default_path().map(|p| Self::load_from(&p)).unwrap_or_default()
    }

    fn load_from(path: &Path) -> Self {
        let mut out: Self = match std::fs::read_to_string(path) {
            Ok(raw) => serde_json::from_str(&raw).unwrap_or_else(|e| {
                // No machacar un archivo editado a mano con un error de sintaxis.
                eprintln!("settings: {}: {e}", path.display());
                let _ = std::fs::copy(path, path.with_extension("json.bak"));
                Self::default()
            }),
            Err(_) => Self::default(),
        };
        out.layout = out.layout.sanitized();
        out.path = Some(path.to_path_buf());
        out
    }

    /// Guarda de forma atómica (archivo temporal + rename).
    pub fn save(&self) -> std::io::Result<()> {
        let Some(path) = &self.path else { return Ok(()) };
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let tmp = path.with_extension("json.tmp");
        std::fs::write(&tmp, serde_json::to_string_pretty(self)?)?;
        std::fs::rename(&tmp, path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir()
            .join(format!("bw-settings-{}-{name}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        dir.join("desktop.json")
    }

    #[test]
    fn round_trip() {
        let path = tmp("rt");
        let mut s = Settings::load_from(&path);
        s.language = "pt".into();
        s.shortcuts.insert("refresh".into(), "Ctrl+Shift+F5".into());
        s.layouts.insert("ancho".into(), Layout { table: 0.3, request: 0.7 });
        s.save().unwrap();
        assert_eq!(Settings::load_from(&path), s);
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn broken_file_is_backed_up() {
        let path = tmp("bad");
        std::fs::write(&path, "{nope").unwrap();
        let s = Settings::load_from(&path);
        assert_eq!(s.theme, "GitHub Dark");
        let bak = std::fs::read_to_string(path.with_extension("json.bak")).unwrap();
        assert_eq!(bak, "{nope");
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn out_of_range_layout_is_clamped() {
        let l = Layout { table: 5.0, request: f32::NAN }.sanitized();
        assert_eq!(l, Layout { table: 0.9, request: 0.5 });
    }
}
