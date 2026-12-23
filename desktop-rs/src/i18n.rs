//! Internacionalización ligera (en / es / pt), espejo de `i18n.py`.
//!
//! Idioma fuente = **inglés**: `t("English source")` devuelve la traducción
//! del idioma activo, o la propia cadena si no hay entrada. Los catálogos
//! viven en `i18n/{es,pt}.json`. A diferencia de PySide6 el cambio es
//! inmediato (egui repinta todo cada frame), sin reiniciar la app.

use std::collections::HashMap;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicUsize, Ordering};

/// Idiomas ofrecidos: (código, etiqueta nativa).
pub const LANGUAGES: &[(&str, &str)] =
    &[("en", "English"), ("es", "Español"), ("pt", "Português")];

static CURRENT: AtomicUsize = AtomicUsize::new(0);

type Catalog = HashMap<String, String>;

fn catalogs() -> &'static [Catalog; 3] {
    static CATALOGS: OnceLock<[Catalog; 3]> = OnceLock::new();
    CATALOGS.get_or_init(|| {
        let load = |raw: &str| serde_json::from_str(raw).unwrap_or_default();
        [
            Catalog::new(),
            load(include_str!("../i18n/es.json")),
            load(include_str!("../i18n/pt.json")),
        ]
    })
}

/// Fija el idioma activo (ignora códigos desconocidos).
pub fn set_language(code: &str) {
    if let Some(i) = LANGUAGES.iter().position(|(c, _)| *c == code) {
        CURRENT.store(i, Ordering::Relaxed);
    }
}

/// Traduce `source` (inglés) al idioma activo.
pub fn t(source: &'static str) -> &'static str {
    translate(CURRENT.load(Ordering::Relaxed), source)
}

fn translate(lang: usize, source: &'static str) -> &'static str {
    catalogs()[lang].get(source).map_or(source, String::as_str)
}

/// Como [`t`], sustituyendo marcadores `{nombre}`.
pub fn tf(source: &'static str, args: &[(&str, &str)]) -> String {
    let mut out = t(source).to_string();
    for (key, value) in args {
        out = out.replace(&format!("{{{key}}}"), value);
    }
    out
}

/// Etiqueta de menú: traduce y quita los aceleradores de Qt (`&File`, `&&`).
pub fn menu(source: &'static str) -> String {
    t(source).replace("&&", "\0").replace('&', "").replace('\0', "&")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn catalogs_cover_the_same_keys() {
        let [_, es, pt] = catalogs();
        assert!(es.len() > 150);
        for key in es.keys() {
            assert!(pt.contains_key(key), "falta en pt: {key}");
        }
        assert_eq!(es.len(), pt.len());
    }

    #[test]
    fn placeholders_survive_translation() {
        let re = regex::Regex::new(r"\{\w+\}").unwrap();
        for cat in catalogs() {
            for (src, dst) in cat {
                for m in re.find_iter(src) {
                    assert!(dst.contains(m.as_str()), "{src} -> {dst}");
                }
            }
        }
    }

    #[test]
    fn unknown_string_falls_back_to_source() {
        assert_eq!(translate(1, "no such string"), "no such string");
        assert_eq!(translate(1, "Projects"), "Proyectos");
    }
}
