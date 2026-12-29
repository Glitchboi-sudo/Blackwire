//! Programas de este equipo que pide ejecutar un addon (sqlmap, nuclei…).
//!
//! El comando es una lista de argumentos, sin shell: nada de lo que venga en un request
//! se interpreta. Siempre se muestra entero antes de ejecutarlo.

use std::io::Read;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{Receiver, TryRecvError, channel};
use std::sync::{Arc, Mutex};

use serde_json::Value;

use crate::ctx::AppCtx;

use super::actions::{text_area, text_tools};

const MAX_OUTPUT: usize = 5 * 1024 * 1024;

pub struct Plan {
    title: String,
    /// `{dir}` es la carpeta temporal donde se escriben `files`, y `{proxy}`, el proxy
    /// de esta app: con otra dirección, el tráfico podría acabar en otro Blackwire.
    command: Vec<String>,
    files: Vec<(String, String)>,
    /// Devolver la salida al addon cuando termine.
    import: bool,
    uses_proxy: bool,
}

/// Un argumento como se escribiría en una terminal: solo para enseñarlo.
fn quoted(arg: &str) -> String {
    let plain = |c: char| c.is_ascii_alphanumeric() || "-_./:=@%+,{}".contains(c);
    if !arg.is_empty() && arg.chars().all(plain) {
        arg.into()
    } else {
        format!("'{}'", arg.replace('\'', r"'\''"))
    }
}

impl Plan {
    pub fn parse(title: String, run: &Value) -> Self {
        let text = |v: &Value| v.as_str().unwrap_or_default().to_string();
        // Un nombre con ruta escribiría fuera de la carpeta temporal.
        let safe = |name: &str| {
            !name.starts_with('.') && !name.contains(['/', '\\']) && !name.is_empty()
        };
        Self {
            title,
            command: run["command"].as_array().into_iter().flatten().map(text).collect(),
            files: run["files"]
                .as_object()
                .into_iter()
                .flatten()
                .filter(|(name, _)| safe(name))
                .map(|(name, body)| (name.clone(), text(body)))
                .collect(),
            import: run["then"].as_str().is_some_and(|t| !t.is_empty()),
            uses_proxy: false,
        }
    }

    pub fn set_proxy(&mut self, proxy: &str) {
        for arg in self.command.iter_mut().filter(|a| a.contains("{proxy}")) {
            *arg = arg.replace("{proxy}", proxy);
            self.uses_proxy = true;
        }
    }

    fn line(&self) -> String {
        self.command.iter().map(|a| quoted(a)).collect::<Vec<_>>().join(" ")
    }

    /// Pregunta si se ejecuta; `None` mientras no se responda.
    pub fn confirm(&self, ctx: &egui::Context, proxy_running: bool) -> Option<bool> {
        let mut answer = None;
        let modal = egui::Modal::new(egui::Id::new("addon_program")).show(ctx, |ui| {
            ui.set_width(620.0);
            ui.heading("Ejecutar en este equipo");
            ui.label(&self.title);
            ui.add_space(6.0);
            let area = egui::ScrollArea::vertical().max_height(220.0);
            area.show(ui, |ui| {
                let command = egui::RichText::new(self.line()).monospace();
                ui.add(egui::Label::new(command).wrap().selectable(true));
            });
            ui.add_space(6.0);
            for (name, body) in &self.files {
                ui.weak(format!("Con el archivo {name} ({} bytes)", body.len()));
            }
            if self.uses_proxy && !proxy_running {
                let orange = crate::theme::current().orange;
                ui.colored_label(orange, "El proxy está detenido: no podrá conectarse.");
            }
            ui.weak("Se ejecuta con tu usuario. Revisa el comando antes de aceptar.");
            ui.horizontal(|ui| {
                if ui.button("Ejecutar").clicked() {
                    answer = Some(true);
                }
                if ui.button("Cancelar").clicked() {
                    answer = Some(false);
                }
            });
        });
        answer.or_else(|| modal.should_close().then_some(false))
    }

    fn spawn(&self) -> Result<(Child, tempfile::TempDir), String> {
        let dir = tempfile::Builder::new()
            .prefix("blackwire-addon-")
            .tempdir()
            .map_err(|e| e.to_string())?;
        for (name, body) in &self.files {
            std::fs::write(dir.path().join(name), body).map_err(|e| e.to_string())?;
        }
        let place = dir.path().to_string_lossy().into_owned();
        let mut args = self.command.iter().map(|a| a.replace("{dir}", &place));
        let program = args.next().filter(|p| !p.is_empty()).ok_or("comando vacío")?;
        let child = Command::new(&program)
            .args(args)
            .current_dir(dir.path())
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| match e.kind() {
                std::io::ErrorKind::NotFound => {
                    format!("«{program}» no está instalado o no está en el PATH")
                }
                _ => format!("No se pudo ejecutar {program}: {e}"),
            })?;
        Ok((child, dir))
    }
}

pub enum Event {
    Ended { output: String, ok: bool },
}

pub struct Program {
    id: u64,
    title: String,
    import: bool,
    /// Lo que se ve: el comando, su salida y sus errores.
    text: String,
    /// Solo la salida normal, para el addon.
    output: Vec<u8>,
    rx: Option<Receiver<(bool, Vec<u8>)>>,
    child: Option<Arc<Mutex<Child>>>,
    /// Se borra al cerrar la ventana.
    _dir: Option<tempfile::TempDir>,
    stopped: bool,
}

impl Program {
    pub fn start(id: u64, plan: Plan) -> Self {
        let mut out = Self {
            id,
            title: plan.title.clone(),
            import: plan.import,
            text: format!("$ {}\n\n", plan.line()),
            output: Vec::new(),
            rx: None,
            child: None,
            _dir: None,
            stopped: false,
        };
        match plan.spawn() {
            Ok((mut child, dir)) => {
                let (tx, rx) = channel();
                let pipes: [(bool, Option<Box<dyn Read + Send>>); 2] = [
                    (true, child.stdout.take().map(|p| Box::new(p) as _)),
                    (false, child.stderr.take().map(|p| Box::new(p) as _)),
                ];
                for (normal, pipe) in pipes {
                    let (tx, Some(mut pipe)) = (tx.clone(), pipe) else { continue };
                    std::thread::spawn(move || {
                        let mut buffer = [0u8; 8192];
                        while let Ok(n @ 1..) = pipe.read(&mut buffer) {
                            if tx.send((normal, buffer[..n].to_vec())).is_err() {
                                break;
                            }
                        }
                    });
                }
                out.rx = Some(rx);
                out.child = Some(Arc::new(Mutex::new(child)));
                out._dir = Some(dir);
            }
            Err(e) => out.text.push_str(&e),
        }
        out
    }

    pub fn wants_import(&self) -> bool {
        self.import && !self.stopped
    }

    fn running(&self) -> bool {
        self.rx.is_some()
    }

    /// Recoge la salida; avisa una sola vez cuando termina.
    pub fn poll(&mut self) -> Option<Event> {
        let rx = self.rx.as_ref()?;
        loop {
            match rx.try_recv() {
                Ok((normal, bytes)) => {
                    if self.text.len() < MAX_OUTPUT {
                        self.text.push_str(&clean(&String::from_utf8_lossy(&bytes)));
                    }
                    if normal && self.output.len() < MAX_OUTPUT {
                        self.output.extend(bytes);
                    }
                }
                Err(TryRecvError::Empty) => return None,
                Err(TryRecvError::Disconnected) => break,
            }
        }
        // Se cerraron las dos salidas: el programa terminó o está a punto.
        self.rx = None;
        let status = self.child.take().and_then(|c| c.lock().ok()?.wait().ok());
        let ok = status.is_some_and(|s| s.success()) && !self.stopped;
        let end = match status.and_then(|s| s.code()) {
            _ if self.stopped => "[detenido]".to_string(),
            Some(0) => "[terminado]".into(),
            Some(code) => format!("[terminó con código {code}]"),
            None => "[terminó]".into(),
        };
        self.text.push_str(&format!("\n{end}\n"));
        Some(Event::Ended { output: String::from_utf8_lossy(&self.output).into_owned(), ok })
    }

    fn stop(&mut self) {
        self.stopped = true;
        if let Some(mut child) = self.child.as_ref().and_then(|c| c.lock().ok()) {
            let _ = child.kill();
        }
    }

    /// Pinta la ventana; `false` si se cerró, lo que también detiene el programa.
    pub fn window(&mut self, egui_ctx: &egui::Context, ctx: &AppCtx) -> bool {
        let mut open = true;
        if self.running() {
            egui_ctx.request_repaint_after(std::time::Duration::from_millis(200));
        }
        egui::Window::new(self.title.as_str())
            .id(egui::Id::new(("addon_program", self.id)))
            .open(&mut open)
            .default_size([760.0, 480.0])
            .default_pos(egui_ctx.content_rect().center() - egui::vec2(760.0, 480.0) / 2.0)
            .show(egui_ctx, |ui| {
                let running = self.running();
                let mut stop = false;
                text_tools(ui, ctx, &self.text, "", |ui| {
                    if running {
                        stop = ui.button("Detener").clicked();
                        ui.spinner();
                    }
                });
                if stop {
                    self.stop();
                }
                egui::ScrollArea::vertical()
                    .stick_to_bottom(true)
                    .auto_shrink([false, false])
                    .show(ui, |ui| text_area(ui, &mut self.text));
            });
        if !open && self.running() {
            self.stop();
        }
        open
    }
}

impl Drop for Program {
    fn drop(&mut self) {
        if self.running() {
            self.stop();
        }
    }
}

/// Sin los códigos de color de la terminal.
fn clean(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        match c {
            '\u{1b}' => {
                if chars.next() == Some('[') {
                    let _ = chars.find(|c| ('@'..='~').contains(c));
                }
            }
            '\r' => {}
            c => out.push(c),
        }
    }
    out
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use serde_json::json;

    fn run(command: Value, files: Value) -> (Program, String, bool) {
        let plan = Plan::parse(
            "t".into(),
            &json!({"command": command, "files": files, "then": "x"}),
        );
        let mut program = Program::start(1, plan);
        for _ in 0..500 {
            if let Some(Event::Ended { output, ok }) = program.poll() {
                return (program, output, ok);
            }
            if !program.running() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        (program, String::new(), false)
    }

    #[test]
    fn arguments_are_never_interpreted() {
        let (program, output, ok) =
            run(json!(["printf", "%s|", "$(id)", "a b; ls", "{dir}"]), json!({}));
        assert!(ok);
        assert!(output.starts_with("$(id)|a b; ls|/"), "{output}");
        assert!(program.text.starts_with("$ printf '%s|' '$(id)' 'a b; ls' {dir}"));
    }

    #[test]
    fn the_proxy_is_the_one_of_this_app() {
        let run = json!({"command": ["tool", "--proxy={proxy}"]});
        let mut plan = Plan::parse(String::new(), &run);
        plan.set_proxy("http://10.0.0.4:8081");
        assert_eq!(plan.line(), "tool --proxy=http://10.0.0.4:8081");
        assert!(plan.uses_proxy);
    }

    #[test]
    fn files_stay_inside_the_temporary_folder() {
        let files = json!({"r.txt": "hola", "../fuera": "x", "/tmp/fuera": "x", ".x": "x"});
        let (program, output, _) = run(json!(["cat", "{dir}/r.txt"]), files.clone());
        assert_eq!(output, "hola");
        let plan = Plan::parse(String::new(), &json!({"files": files}));
        assert_eq!(plan.files.len(), 1);
        let dir = program._dir.as_ref().unwrap().path().to_path_buf();
        drop(program);
        assert!(!dir.exists());
    }

    #[test]
    fn failures_are_explained() {
        let (program, _, ok) = run(json!(["programa-que-no-existe"]), json!({}));
        assert!(!ok && program.text.contains("no está instalado"));
        let (program, output, ok) = run(json!(["sh", "-c", "echo e >&2; exit 3"]), json!({}));
        assert!(!ok && output.is_empty());
        assert!(program.text.contains("e\n") && program.text.contains("código 3"));
        assert_eq!(clean("\u{1b}[1;31mrojo\u{1b}[0m\r\n"), "rojo\n");
    }

    #[test]
    fn it_can_be_stopped() {
        let plan = Plan::parse(String::new(), &json!({"command": ["sleep", "30"]}));
        let mut program = Program::start(1, plan);
        assert!(program.poll().is_none());
        program.stop();
        let start = std::time::Instant::now();
        while program.poll().is_none() && start.elapsed().as_secs() < 5 {
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(!program.running() && program.text.contains("[detenido]"));
    }
}
