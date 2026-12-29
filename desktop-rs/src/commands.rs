//! Registro de comandos (equivalente a `commands.py`): id estable, título y
//! atajo por defecto. Alimenta menús, paleta (Ctrl+K) y atajos reconfigurables.

use std::collections::BTreeMap;

use egui::{Event, Key, Modifiers};

pub struct Command {
    pub id: &'static str,
    /// Título fuente en inglés (se traduce con `i18n::t`).
    pub title: &'static str,
    pub shortcut: &'static str,
}

const fn c(id: &'static str, title: &'static str, shortcut: &'static str) -> Command {
    Command { id, title, shortcut }
}

/// Mismo orden, títulos y atajos que `_register_commands` en `main.py`.
pub const COMMANDS: &[Command] = &[
    c("refresh", "Refresh history", "F5"),
    c("go_projects", "Go to Projects", ""),
    c("palette", "Command Palette…", "Ctrl+K"),
    c("focus_filter", "Focus HTTPQL filter", "Ctrl+L"),
    c("toggle_intercept", "Intercept: toggle on/off", "Ctrl+I"),
    c("go_proxy", "Go to Proxy (HTTP history)", "Ctrl+Shift+P"),
    c("go_intercept", "Go to Intercept", "Ctrl+Shift+I"),
    c("go_repeater", "Go to Repeater", "Ctrl+Shift+R"),
    c("go_intruder", "Go to Intruder", ""),
    c("go_collections", "Go to Collections", ""),
    c("go_authz", "Go to Authorization", ""),
    c("go_issues", "Go to Issues", ""),
    c("go_findings", "Go to Findings", "Ctrl+Shift+F"),
    c("go_decoder", "Go to Decoder (Cipher/JWT)", ""),
    c("go_sensitive", "Go to Sensitive", ""),
    c("go_assets", "Go to Asset Profile", ""),
    c("go_websocket", "Go to WebSocket (Proxy)", ""),
    c("go_session", "Go to Session rules", ""),
    c("go_session_macros", "Go to Session Macros", ""),
    c("go_match_replace", "Go to Match & Replace", ""),
    c("go_webhook_site", "Go to Webhook.site", ""),
    c("go_comparer", "Go to Comparer", "Ctrl+Shift+C"),
    c("go_scope", "Go to Scope", "Ctrl+Shift+S"),
    c("go_bypass", "Go to Proxy Bypass", ""),
    c("go_console", "Go to Console (proxy logs)", ""),
    c("open_browser", "Open browser with Blackwire CA", "Ctrl+Shift+B"),
    c("mcp_toggle", "MCP: enable/disable gate", "Ctrl+Shift+M"),
    c("mcp_copy_config", "MCP: copy client config", ""),
    c("mcp_activity", "MCP: show activity", ""),
    c("send_to_collection", "Add request to Collections", ""),
    c("send_to_repeater", "Send to Repeater", "Ctrl+R"),
    c("save_repeater", "Repeater: save tab", "Ctrl+S"),
    c("send_to_intruder", "Send to Intruder", "Ctrl+Shift+J"),
    c("cmp_a", "Comparer: set A = current request", ""),
    c("cmp_b", "Comparer: set B = current response", ""),
    c("next_theme", "Theme: next", "Ctrl+Shift+T"),
    c("save_layout", "Save Proxy layout…", ""),
    c("load_layout", "Load Proxy layout…", ""),
    c("reset_layout", "Reset Proxy layout", ""),
    c("quit", "Quit", "Ctrl+Q"),
];

pub fn find(id: &str) -> Option<&'static Command> {
    COMMANDS.iter().find(|c| c.id == id)
}

/// Atajo efectivo de un comando (el del usuario o el de fábrica).
pub fn shortcut<'a>(custom: &'a BTreeMap<String, String>, cmd: &'a Command) -> &'a str {
    custom.get(cmd.id).map_or(cmd.shortcut, String::as_str)
}

/// `"Ctrl+Shift+P"` -> modificadores + tecla. `None` si no es válido.
pub fn parse(seq: &str) -> Option<(Modifiers, Key)> {
    let mut mods = Modifiers::NONE;
    let mut parts: Vec<&str> = seq.split('+').map(str::trim).collect();
    let key = Key::from_name(parts.pop()?)?;
    for part in parts {
        match part.to_ascii_lowercase().as_str() {
            "ctrl" | "cmd" => mods.ctrl = true,
            "shift" => mods.shift = true,
            "alt" => mods.alt = true,
            _ => return None,
        }
    }
    Some((mods, key))
}

pub fn format(mods: Modifiers, key: Key) -> String {
    let mut out = String::new();
    if mods.ctrl || mods.command {
        out.push_str("Ctrl+");
    }
    if mods.alt {
        out.push_str("Alt+");
    }
    if mods.shift {
        out.push_str("Shift+");
    }
    out + key.name()
}

/// Pulsación de un evento. egui-winit convierte Ctrl+C / Ctrl+X en
/// `Copy` / `Cut` aunque haya Shift, así que se recuperan aquí.
pub fn pressed(ev: &Event, held: Modifiers) -> Option<(Modifiers, Key)> {
    match ev {
        Event::Key { key, pressed: true, repeat: false, modifiers, .. } => {
            Some((*modifiers, *key))
        }
        Event::Copy if held.shift => Some((held, Key::C)),
        Event::Cut if held.shift => Some((held, Key::X)),
        _ => None,
    }
}

/// Recorre los eventos llevando la cuenta de los modificadores de cada momento
/// (los del final del frame ya pueden estar sueltos) y quita aquellos para los
/// que `take` devuelve true. `held` se conserva entre frames.
pub fn take_pressed(
    events: &mut Vec<Event>,
    held: &mut Modifiers,
    mut take: impl FnMut(Modifiers, Key) -> bool,
) {
    events.retain(|ev| {
        if let Event::ModifiersChanged(m) = ev {
            *held = *m;
        }
        !pressed(ev, *held).is_some_and(|(m, k)| take(m, k))
    });
}

/// ¿Puede usarse como atajo global sin estorbar al escribir?
pub fn bindable(mods: Modifiers, key: Key) -> bool {
    let function_key = key.name().len() > 1
        && key.name().starts_with('F')
        && key.name()[1..].chars().all(|c| c.is_ascii_digit());
    let clipboard = !mods.shift && matches!(key, Key::C | Key::X | Key::V | Key::A | Key::Z);
    function_key || ((mods.ctrl || mods.command || mods.alt) && !clipboard)
}

/// Comando cuyo atajo coincide exactamente (modificadores incluidos).
pub fn matching(
    custom: &BTreeMap<String, String>,
    mods: Modifiers,
    key: Key,
) -> Option<&'static Command> {
    let ctrl = mods.ctrl || mods.command;
    COMMANDS.iter().find(|cmd| {
        parse(custom.get(cmd.id).map_or(cmd.shortcut, String::as_str)).is_some_and(
            |(m, k)| {
                k == key && m.ctrl == ctrl && m.shift == mods.shift && m.alt == mods.alt
            },
        )
    })
}

/// ¿`needle` aparece como subsecuencia en `haystack`? (filtro difuso)
pub fn subsequence(needle: &str, haystack: &str) -> bool {
    let mut it = haystack.chars();
    needle.chars().all(|c| it.any(|h| h == c))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_parse_and_are_unique() {
        let mut seen = std::collections::HashSet::new();
        for cmd in COMMANDS {
            assert!(seen.insert(cmd.id), "id repetido {}", cmd.id);
            if !cmd.shortcut.is_empty() {
                let (m, k) = parse(cmd.shortcut).expect(cmd.shortcut);
                assert_eq!(format(m, k), cmd.shortcut);
                assert!(bindable(m, k));
                assert_eq!(matching(&BTreeMap::new(), m, k).unwrap().id, cmd.id);
            }
        }
    }

    #[test]
    fn extra_modifiers_do_not_match() {
        let none = BTreeMap::new();
        let (m, k) = parse("Ctrl+Shift+I").unwrap();
        assert_eq!(matching(&none, m, k).unwrap().id, "go_intercept");
        let (m, k) = parse("Ctrl+Alt+I").unwrap();
        assert!(matching(&none, m, k).is_none());
    }

    #[test]
    fn custom_shortcut_replaces_default() {
        let custom = BTreeMap::from([("refresh".to_string(), "Ctrl+E".to_string())]);
        assert!(matching(&custom, Modifiers::NONE, Key::F5).is_none());
        let (m, k) = parse("Ctrl+E").unwrap();
        assert_eq!(matching(&custom, m, k).unwrap().id, "refresh");
    }

    #[test]
    fn ctrl_shift_c_is_recovered_from_copy() {
        let held = Modifiers { ctrl: true, shift: true, command: true, ..Default::default() };
        let (m, k) = pressed(&Event::Copy, held).unwrap();
        assert_eq!(matching(&BTreeMap::new(), m, k).unwrap().id, "go_comparer");
        assert!(pressed(&Event::Copy, Modifiers::CTRL).is_none());
    }

    #[test]
    fn plain_letters_and_clipboard_are_not_bindable() {
        assert!(!bindable(Modifiers::NONE, Key::A));
        assert!(!bindable(Modifiers::CTRL, Key::V));
        assert!(bindable(Modifiers::NONE, Key::F5));
    }

    #[test]
    fn fuzzy_filter() {
        assert!(subsequence("gorep", "go to repeater"));
        assert!(!subsequence("zz", "go to repeater"));
    }
}
