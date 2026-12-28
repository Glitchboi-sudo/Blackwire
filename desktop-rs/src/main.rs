//! Blackwire: GUI nativa. `--mcp` corre el servidor MCP por stdio y
//! `--selftest` una prueba de humo sin ventana.

// Sin ventana de consola en Windows; `--mcp` sigue usando los pipes heredados.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod api;
mod app;
mod bridge;
mod browser;
mod commands;
mod ctx;
mod httpql;
mod i18n;
mod mcp;
mod models;
mod nav;
mod rawhttp;
mod realtime;
mod runners;
mod runtime;
mod settings;
mod tabs;
mod theme;
mod token;
mod widgets;

use std::process::ExitCode;

const USAGE: &str = "Usage: blackwire-desktop [--mcp | --selftest | --version | --help]

  --mcp        MCP server over stdio (for AI clients)
  --selftest   render every screen without a window and exit
  --version    print the version

Environment: BLACKWIRE_BASE_URL, BLACKWIRE_CONFIG_DIR, BLACKWIRE_BACKEND_MODE,
BLACKWIRE_BACKEND_DIR, BLACKWIRE_BACKEND_CMD, BLACKWIRE_START_TAB,
BLACKWIRE_TOKEN";

fn main() -> ExitCode {
    let arg = std::env::args().nth(1);
    if arg.as_deref() == Some("--selftest") {
        api::init_offline();
    }
    let settings = settings::Settings::load();
    let base = api::init_base_url(&settings.base_url);
    let result = match arg.as_deref() {
        None => run_gui(settings).map_err(|e| e.to_string()),
        Some("--mcp") => mcp::run(base).map_err(|e| format!("{e:#}")),
        Some("--selftest") => {
            app::selftest();
            println!("selftest OK");
            Ok(())
        }
        Some("--version" | "-V") => {
            println!("blackwire-desktop {}", env!("CARGO_PKG_VERSION"));
            Ok(())
        }
        Some("--help" | "-h") => {
            println!("{USAGE}");
            Ok(())
        }
        Some(other) => Err(format!("unknown option: {other}\n\n{USAGE}")),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("{e}");
            ExitCode::FAILURE
        }
    }
}

fn run_gui(settings: settings::Settings) -> eframe::Result<()> {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("Blackwire")
            .with_app_id("blackwire")
            .with_inner_size([1280.0, 800.0])
            .with_min_inner_size([900.0, 600.0]),
        ..Default::default()
    };
    eframe::run_native(
        "blackwire",
        options,
        Box::new(|cc| Ok(Box::new(app::BlackwireApp::new(cc, settings)))),
    )
}
