//! Tab Console: logs del proxy/backend en vivo (SSE), con filtro por nivel
//! mínimo y texto, pausa y limpieza.

use std::collections::{HashSet, VecDeque};
use std::sync::mpsc::{Receiver, channel};

use serde_json::Value;

use crate::ctx::AppCtx;
use crate::models::LogEntry;

use super::Tab;
use super::webhook_site::take;

const MAX_ENTRIES: usize = 20_000;
/// Tamaño del buffer del backend: lo que reenvía al reconectar.
const BACKEND_BUFFER: usize = 1000;
/// El backend suscribe al cliente antes de volcar el buffer, así que las últimas
/// entradas pueden llegar dos veces seguidas.
const OVERLAP: usize = 32;
const LEVELS: &[&str] = &["ALL", "DEBUG", "INFO", "WARNING", "ERROR", "CRITICAL"];

fn level_rank(level: &str) -> u8 {
    LEVELS.iter().position(|l| *l == level).unwrap_or(0) as u8
}

type Signature = (String, String, String, String);

fn signature(e: &LogEntry) -> Signature {
    (e.ts.clone(), e.level.clone(), e.name.clone(), e.msg.clone())
}

fn same(a: &LogEntry, b: &LogEntry) -> bool {
    a.ts == b.ts && a.level == b.level && a.name == b.name && a.msg == b.msg
}

struct Line {
    entry: LogEntry,
    /// `ts [NIVEL] nombre: mensaje`, como lo muestra el original.
    text: String,
}

impl Line {
    fn new(entry: &LogEntry) -> Self {
        let LogEntry { ts, level, name, msg } = entry;
        Self { text: format!("{ts} [{level}] {name}: {msg}"), entry: entry.clone() }
    }

    /// `needle` ya en minúsculas.
    fn passes(&self, level: &str, needle: &str) -> bool {
        level_rank(&self.entry.level) >= level_rank(level)
            && (needle.is_empty() || self.text.to_lowercase().contains(needle))
    }
}

pub struct ConsoleTab {
    entries: VecDeque<Line>,
    /// Número de secuencia de `entries[0]`: no cambia al descartar las viejas.
    first: usize,
    /// Filas visibles: (secuencia, línea dentro del mensaje).
    rows: VecDeque<(usize, usize)>,
    /// Entradas (no filas) que pasan el filtro.
    visible: usize,
    /// Entradas ya vistas que el backend está reenviando tras reconectar.
    replayed: HashSet<Signature>,
    /// Llegadas durante la pausa.
    held: VecDeque<LogEntry>,
    filter: String,
    level: &'static str,
    auto_scroll: bool,
    paused: bool,
    clear_rx: Option<Receiver<Result<Value, String>>>,
}

impl ConsoleTab {
    pub fn new() -> Self {
        Self {
            entries: VecDeque::new(),
            first: 0,
            rows: VecDeque::new(),
            visible: 0,
            replayed: HashSet::new(),
            held: VecDeque::new(),
            filter: String::new(),
            level: "ALL",
            auto_scroll: true,
            paused: false,
            clear_rx: None,
        }
    }

    fn show_entry(&mut self, seq: usize, needle: &str) {
        let line = &self.entries[seq - self.first];
        if line.passes(self.level, needle) {
            self.visible += 1;
            let lines = line.text.lines().count().max(1);
            self.rows.extend((0..lines).map(|n| (seq, n)));
        }
    }

    fn needle(&self) -> String {
        self.filter.trim().to_lowercase()
    }

    fn refilter(&mut self) {
        self.rows.clear();
        self.visible = 0;
        let needle = self.needle();
        for seq in self.first..self.first + self.entries.len() {
            self.show_entry(seq, &needle);
        }
    }

    fn push(&mut self, entry: &LogEntry) {
        if self.entries.iter().rev().take(OVERLAP).any(|l| same(&l.entry, entry)) {
            return;
        }
        if self.entries.len() == MAX_ENTRIES {
            self.drop_oldest();
        }
        self.entries.push_back(Line::new(entry));
        let needle = self.needle();
        self.show_entry(self.first + self.entries.len() - 1, &needle);
    }

    fn drop_oldest(&mut self) {
        self.entries.pop_front();
        if self.rows.front().is_some_and(|r| r.0 == self.first) {
            self.visible -= 1;
        }
        while self.rows.front().is_some_and(|r| r.0 == self.first) {
            self.rows.pop_front();
        }
        self.first += 1;
    }

    fn resume(&mut self) {
        for entry in std::mem::take(&mut self.held) {
            self.push(&entry);
        }
    }

    fn clear(&mut self) {
        self.first += self.entries.len();
        self.entries.clear();
        self.held.clear();
        self.replayed.clear();
        self.refilter();
    }

    fn controls(&mut self, ui: &mut egui::Ui, ctx: &AppCtx) {
        let theme = crate::theme::current();
        let mut changed = false;
        ui.horizontal_wrapped(|ui| {
            if ctx.sse_connected {
                ui.colored_label(theme.green, "● En vivo");
            } else {
                ui.colored_label(theme.txt3, "○ Desconectado");
            }
            ui.separator();
            ui.label("Nivel:");
            egui::ComboBox::from_id_salt("console_level")
                .selected_text(self.level)
                .show_ui(ui, |ui| {
                    for level in LEVELS {
                        changed |= ui
                            .selectable_value(&mut self.level, level, *level)
                            .changed();
                    }
                })
                .response
                .on_hover_text("Nivel mínimo");
            let edit = egui::TextEdit::singleline(&mut self.filter)
                .hint_text("Filtrar texto…")
                .desired_width(260.0);
            changed |= ui.add(edit).changed();
            if !self.filter.is_empty() && ui.small_button("✕").clicked() {
                self.filter.clear();
                changed = true;
            }
            ui.checkbox(&mut self.auto_scroll, "Auto-scroll");
            if ui.checkbox(&mut self.paused, "Pausar").changed() && !self.paused {
                self.resume();
            }
            ui.label(self.visible.to_string()).on_hover_text("Entradas visibles");
            if ui.button("Copiar").on_hover_text("Copiar lo visible").clicked() {
                ui.ctx().copy_text(self.visible_text());
            }
            let clear = egui::Button::new("Limpiar");
            if ui.add_enabled(self.clear_rx.is_none(), clear).clicked() {
                let (tx, rx) = channel();
                self.clear_rx = Some(rx);
                crate::bridge::fetch(&ctx.cmd, tx, |api| {
                    Box::pin(async move { api.delete("/api/console/logs").await })
                });
            }
        });
        if changed {
            self.refilter();
        }
    }

    fn visible_text(&self) -> String {
        let entries = self.rows.iter().filter(|(_, line)| *line == 0);
        let texts =
            entries.map(|(seq, _)| self.entries[seq - self.first].text.as_str());
        texts.collect::<Vec<_>>().join("\n")
    }
}

fn level_color(level: &str) -> egui::Color32 {
    let theme = crate::theme::current();
    match level {
        "ERROR" | "CRITICAL" => theme.red,
        "WARNING" => theme.orange,
        "DEBUG" => theme.txt3,
        _ => theme.txt2,
    }
}

impl Tab for ConsoleTab {
    fn tick(&mut self, ctx: &AppCtx) {
        match take(&mut self.clear_rx) {
            Some(Ok(_)) => self.clear(),
            Some(Err(e)) => ctx.notify(format!("Console: {e}")),
            None => {}
        }
    }

    /// El backend va a reenviar su buffer: se recuerda lo ya mostrado para
    /// añadir solo lo nuevo, sin perder lo que él ya descartó.
    fn on_console_reset(&mut self) {
        let shown = self.entries.iter().rev().take(BACKEND_BUFFER);
        self.replayed = shown.map(|l| signature(&l.entry)).collect();
        self.replayed
            .extend(self.held.iter().rev().take(BACKEND_BUFFER).map(signature));
    }

    fn on_console_log(&mut self, entry: &LogEntry) {
        if !self.replayed.is_empty() {
            if self.replayed.contains(&signature(entry)) {
                return;
            }
            // El buffer va en orden: tras la primera entrada nueva, todo lo es.
            self.replayed.clear();
        }
        if !self.paused {
            self.push(entry);
            return;
        }
        if self.held.len() == MAX_ENTRIES {
            self.held.pop_front();
        }
        self.held.push_back(entry.clone());
    }

    fn ui(&mut self, ui: &mut egui::Ui, ctx: &AppCtx) {
        self.controls(ui, ctx);
        ui.separator();
        let height = ui.text_style_height(&egui::TextStyle::Monospace);
        egui::ScrollArea::both()
            .auto_shrink([false, false])
            .stick_to_bottom(self.auto_scroll)
            .show_rows(ui, height, self.rows.len(), |ui, range| {
                for (seq, n) in self.rows.range(range) {
                    let line = &self.entries[seq - self.first];
                    let text = line.text.lines().nth(*n).unwrap_or_default();
                    let text = egui::RichText::new(text)
                        .monospace()
                        .color(level_color(&line.entry.level));
                    ui.add(egui::Label::new(text).extend());
                }
            });
    }
}

#[cfg(test)]
mod tests {
    use super::super::webhook_site::testing::render;
    use super::*;

    fn log(ts: usize, level: &str, msg: &str) -> LogEntry {
        LogEntry {
            ts: ts.to_string(),
            level: level.into(),
            name: "blackwire".into(),
            msg: msg.into(),
        }
    }

    fn feed(tab: &mut ConsoleTab, range: std::ops::Range<usize>) {
        for i in range {
            tab.on_console_log(&log(i, "INFO", "m"));
        }
    }

    /// Regresión: cada reconexión duplicaba todo el buffer.
    #[test]
    fn replayed_buffer_is_not_duplicated() {
        let mut tab = ConsoleTab::new();
        tab.on_console_reset();
        feed(&mut tab, 0..5);
        tab.on_console_reset();
        feed(&mut tab, 2..8);
        let ts: Vec<&str> = tab.entries.iter().map(|l| l.entry.ts.as_str()).collect();
        assert_eq!(ts, ["0", "1", "2", "3", "4", "5", "6", "7"]);
        // Repetida justo después (carrera entre el buffer y la cola).
        feed(&mut tab, 7..9);
        assert_eq!(tab.visible, 9);
    }

    #[test]
    fn level_is_a_minimum() {
        let mut tab = ConsoleTab::new();
        for (i, l) in
            ["DEBUG", "INFO", "WARNING", "ERROR", "CRITICAL", "RARO"].iter().enumerate()
        {
            tab.on_console_log(&log(i, l, "x"));
        }
        assert_eq!(tab.visible, 6);
        tab.level = "WARNING";
        tab.refilter();
        assert_eq!(tab.visible, 3);
        tab.filter = " [error] BLACK".into();
        tab.refilter();
        assert_eq!(tab.visible_text(), "3 [ERROR] blackwire: x");
    }

    #[test]
    fn pause_holds_and_resume_appends() {
        let mut tab = ConsoleTab::new();
        feed(&mut tab, 0..2);
        tab.paused = true;
        feed(&mut tab, 2..4);
        tab.on_console_reset();
        feed(&mut tab, 0..5);
        assert_eq!(tab.visible, 2);
        tab.paused = false;
        tab.resume();
        assert_eq!(tab.visible, 5);
    }

    #[test]
    fn old_entries_are_dropped_with_their_rows() {
        let mut tab = ConsoleTab::new();
        tab.on_console_log(&log(0, "INFO", "a\nb\nc"));
        assert_eq!((tab.rows.len(), tab.visible), (3, 1));
        assert!(render(&mut tab).contains("0 [INFO] blackwire: a"));
        for i in 1..=MAX_ENTRIES {
            tab.push(&log(i, "INFO", "m"));
        }
        assert_eq!((tab.entries.len(), tab.visible), (MAX_ENTRIES, MAX_ENTRIES));
        assert_eq!(tab.rows.len(), MAX_ENTRIES);
        assert_eq!(tab.rows[0], (1, 0));
    }
}
