//! Ciclo de vida del backend (equivale a `backend_server.py` +
//! `docker_runtime.py`).
//!
//! - **host**: uvicorn como subproceso (desarrollo). Solo se detiene lo que
//!   arrancamos nosotros.
//! - **docker**: contenedor `blackwire` vía compose (build empaquetado). Al
//!   cerrar se detiene aunque ya estuviera corriendo, salvo que una sesión MCP
//!   viva lo esté usando (`mcp_owns_backend`).
//!
//! `BLACKWIRE_BACKEND_MODE=host|docker` fuerza el modo; en `auto` se usa docker
//! si hay un compose junto al ejecutable.

use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};

const CONTAINER: &str = "blackwire";
/// Una imagen por versión: al actualizar la app se carga la suya, no la anterior.
const IMAGE: &str = concat!("blackwire:", env!("CARGO_PKG_VERSION"));
const IMAGE_TARBALL: &str = "blackwire-image.tar.gz";
const COMPOSE_NAMES: [&str; 2] = ["docker-compose.yml", "docker-compose.runtime.yml"];
const STOP_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Host,
    Docker,
}

pub struct Runtime {
    mode: Mode,
    base_url: String,
    child: Mutex<Option<Child>>,
}

impl Runtime {
    pub fn new(base_url: &str) -> Self {
        let forced = std::env::var("BLACKWIRE_BACKEND_MODE").unwrap_or_default();
        let mode = match forced.trim().to_ascii_lowercase().as_str() {
            "host" => Mode::Host,
            "docker" => Mode::Docker,
            // El contenedor publica siempre el puerto por defecto: con otra URL
            // no es nuestro backend y no hay que tocarlo.
            _ if base_url != crate::api::DEFAULT_BASE_URL => Mode::Host,
            _ if exe_dirs().iter().any(|d| compose_in(d).is_some()) => Mode::Docker,
            _ => Mode::Host,
        };
        Self { mode, base_url: base_url.to_string(), child: Mutex::new(None) }
    }

    /// ¿El contenedor en marcha es de otra versión o usa otro token? Uno que esté
    /// usando una sesión MCP no se toca.
    pub fn outdated(&self) -> bool {
        self.mode == Mode::Docker && !mcp_owns_backend() && container_outdated()
    }

    pub fn mode(&self) -> Mode {
        self.mode
    }

    /// Dónde mirar si el backend no arranca.
    pub fn log_hint(&self) -> String {
        match self.mode {
            Mode::Docker => format!("docker logs {CONTAINER}"),
            Mode::Host => host_log_path().display().to_string(),
        }
    }

    /// Margen razonable hasta avisar de que el backend no responde.
    pub fn ready_timeout(&self) -> Duration {
        Duration::from_secs(if self.mode == Mode::Docker { 60 } else { 30 })
    }

    /// Arranca el backend. Bloquea (docker load puede tardar): llamar desde un
    /// hilo. No espera a que responda.
    pub fn start(&self, log: &dyn Fn(String)) -> Result<()> {
        match self.mode {
            Mode::Docker => docker_start(log),
            Mode::Host => self.host_start(log),
        }
    }

    fn host_start(&self, log: &dyn Fn(String)) -> Result<()> {
        let mut slot = self.child.lock().unwrap_or_else(|e| e.into_inner());
        if slot.as_mut().is_some_and(|c| matches!(c.try_wait(), Ok(None))) {
            return Ok(());
        }
        let mut cmd = host_command(&self.base_url)?;
        let path = host_log_path();
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let out = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
            .with_context(|| path.display().to_string())?;
        cmd.stdin(Stdio::null()).stdout(out.try_clone()?).stderr(out);
        // El addon del proxy hereda ambas: así habla con este backend y no con otro.
        cmd.env("BLACKWIRE_INTERNAL_URL", &self.base_url);
        if let Some(token) = crate::token::for_url(&self.base_url) {
            cmd.env("BLACKWIRE_TOKEN", token);
        }
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            cmd.process_group(0);
        }
        log(format!("$ {cmd:?}"));
        *slot = Some(cmd.spawn().context("no se pudo arrancar el backend")?);
        Ok(())
    }

    /// `Some(código)` si el proceso que arrancamos ya terminó.
    pub fn exited(&self) -> Option<Option<i32>> {
        let mut slot = self.child.lock().unwrap_or_else(|e| e.into_inner());
        let status = slot.as_mut()?.try_wait().ok().flatten()?;
        Some(status.code())
    }

    /// Detiene el backend. En host solo el proceso propio.
    pub fn stop(&self) {
        match self.mode {
            Mode::Docker => docker_stop(),
            Mode::Host => {
                let child =
                    self.child.lock().unwrap_or_else(|e| e.into_inner()).take();
                if let Some(child) = child {
                    terminate(child);
                }
            }
        }
    }
}

// --------------------------------------------------------------------------
// Propiedad del backend: marcador de la sesión MCP (mismo archivo y formato
// que `docker_runtime.py` y `mcp_server/server.py`: solo el PID en texto).
// --------------------------------------------------------------------------

pub fn mcp_lock_path() -> PathBuf {
    home().join(".blackwire").join("mcp-backend.lock")
}

/// ¿Una sesión MCP viva reclamó el backend? Borra marcadores obsoletos.
pub fn mcp_owns_backend() -> bool {
    owned_by_live_pid(&mcp_lock_path())
}

fn owned_by_live_pid(path: &Path) -> bool {
    let Some(pid) = std::fs::read_to_string(path)
        .ok()
        .and_then(|s| s.trim().parse::<i32>().ok())
        .filter(|pid| *pid > 0)
    else {
        return false;
    };
    if pid_alive(pid) {
        return true;
    }
    let _ = std::fs::remove_file(path);
    false
}

#[cfg(unix)]
mod sys {
    unsafe extern "C" {
        fn kill(pid: i32, sig: i32) -> i32;
    }

    /// kill(2) sin crate extra. PID negativo = grupo de procesos.
    pub fn signal(pid: i32, sig: i32) -> std::io::Result<()> {
        // SAFETY: kill no toca memoria del proceso.
        if unsafe { kill(pid, sig) } == 0 {
            Ok(())
        } else {
            Err(std::io::Error::last_os_error())
        }
    }
}

#[cfg(unix)]
fn pid_alive(pid: i32) -> bool {
    match sys::signal(pid, 0) {
        Ok(()) => true,
        // EPERM: existe pero es de otro usuario.
        Err(e) => e.kind() == std::io::ErrorKind::PermissionDenied,
    }
}

#[cfg(not(unix))]
fn pid_alive(pid: i32) -> bool {
    Command::new("tasklist")
        .args(["/NH", "/FI", &format!("PID eq {pid}")])
        .output()
        .is_ok_and(|o| {
            String::from_utf8_lossy(&o.stdout)
                .split_whitespace()
                .any(|w| w == pid.to_string())
        })
}

/// SIGTERM al grupo (uvicorn cierra el proxy en su lifespan) y SIGKILL si no
/// termina: una conexión WS/SSE abierta puede retenerlo.
fn terminate(mut child: Child) {
    #[cfg(unix)]
    let _ = sys::signal(-(child.id() as i32), 15);
    #[cfg(not(unix))]
    let _ = child.kill();
    let deadline = Instant::now() + STOP_TIMEOUT;
    while Instant::now() < deadline {
        if !matches!(child.try_wait(), Ok(None)) {
            return;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    #[cfg(unix)]
    let _ = sys::signal(-(child.id() as i32), 9);
    let _ = child.kill();
    let _ = child.wait();
}

// --------------------------------------------------------------------------
// Modo host
// --------------------------------------------------------------------------

/// Carpeta de extensiones en este equipo. `reported` es la del backend, que en
/// Docker es una ruta del contenedor.
pub fn extensions_dir(reported: &str) -> Option<PathBuf> {
    if let Some(dir) = std::env::var_os("BLACKWIRE_EXTENSIONS_DIR") {
        return Some(PathBuf::from(dir));
    }
    let local = Path::new(reported);
    if local.is_absolute() && local.is_dir() {
        return Some(local.to_path_buf());
    }
    // La que monta `docker_start`; con otra URL el backend no es el nuestro.
    let ours = crate::api::base_url() == crate::api::DEFAULT_BASE_URL;
    let mounted = home().join("Blackwire").join("extensions");
    (ours && mounted.is_dir()).then_some(mounted)
}

/// Abre una carpeta en el explorador de archivos.
pub fn open_folder(dir: &Path) -> std::io::Result<()> {
    let program = if cfg!(windows) {
        "explorer"
    } else if cfg!(target_os = "macos") {
        "open"
    } else {
        "xdg-open"
    };
    let mut child = Command::new(program)
        .arg(dir)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    std::thread::spawn(move || child.wait());
    Ok(())
}

fn home() -> PathBuf {
    directories::BaseDirs::new()
        .map(|d| d.home_dir().to_path_buf())
        .unwrap_or_else(|| PathBuf::from("."))
}

fn data_dir() -> PathBuf {
    directories::ProjectDirs::from("com", "blackwire", "blackwire")
        .map(|p| p.data_dir().to_path_buf())
        .unwrap_or_else(|| home().join(".blackwire"))
}

fn host_log_path() -> PathBuf {
    match backend_dir().and_then(|d| d.parent().map(Path::to_path_buf)) {
        Some(repo) => repo.join(".run").join("server.log"),
        None => data_dir().join("server.log"),
    }
}

/// `backend/` del repo: override explícito o ancestros del cwd / ejecutable.
fn backend_dir() -> Option<PathBuf> {
    if let Some(dir) = std::env::var_os("BLACKWIRE_BACKEND_DIR") {
        return Some(PathBuf::from(dir));
    }
    let mut starts: Vec<PathBuf> = std::env::current_dir().into_iter().collect();
    starts.extend(exe_dirs());
    starts
        .iter()
        .flat_map(|s| s.ancestors())
        .map(|d| d.join("backend"))
        .find(|d| d.join("main.py").exists())
}

fn host_command(base_url: &str) -> Result<Command> {
    let url = url::Url::parse(base_url).context("URL del backend inválida")?;
    let host = url.host_str().unwrap_or("127.0.0.1").to_string();
    if !matches!(host.as_str(), "127.0.0.1" | "localhost" | "[::1]") {
        bail!("el backend remoto {base_url} no responde");
    }
    let port = url.port_or_known_default().unwrap_or(5000).to_string();

    // 1. Comando propio (dev).
    if let Ok(custom) = std::env::var("BLACKWIRE_BACKEND_CMD") {
        let (shell, flag) = if cfg!(windows) { ("cmd", "/C") } else { ("sh", "-c") };
        let mut cmd = Command::new(shell);
        cmd.arg(flag).arg(custom);
        return Ok(cmd);
    }
    // 2. Repo de desarrollo: uvicorn con el venv, como `make start`.
    let dir = backend_dir().filter(|d| d.join("main.py").exists()).context(
        "no se encontró el backend: define BLACKWIRE_BACKEND_DIR o \
         BLACKWIRE_BACKEND_CMD, o ejecuta desde el repo",
    )?;
    let python = std::env::var_os("BLACKWIRE_PY").map(PathBuf::from).unwrap_or_else(|| {
        let rel = if cfg!(windows) { "Scripts/python.exe" } else { "bin/python" };
        let venv = dir.parent().unwrap_or(&dir).join("venv").join(rel);
        if venv.exists() { venv } else { "python3".into() }
    });
    let mut cmd = Command::new(python);
    cmd.args(["-m", "uvicorn", "main:app", "--host", &host, "--port", &port])
        .current_dir(&dir);
    Ok(cmd)
}

/// Emite las líneas nuevas del log del backend mientras `alive()` sea cierto.
pub fn tail_host_log(alive: impl Fn() -> bool, emit: impl Fn(String)) {
    let path = host_log_path();
    let mut pos = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
    let mut pending = String::new();
    loop {
        let running = alive();
        if let Ok(mut f) = std::fs::File::open(&path) {
            let mut buf = Vec::new();
            if f.seek(SeekFrom::Start(pos)).is_ok() && f.read_to_end(&mut buf).is_ok() {
                pos += buf.len() as u64;
                pending.push_str(&String::from_utf8_lossy(&buf));
                while let Some(i) = pending.find('\n') {
                    let line: String = pending.drain(..=i).collect();
                    emit(line.trim_end().to_string());
                }
            }
        }
        if !running {
            return;
        }
        std::thread::sleep(Duration::from_millis(400));
    }
}

// --------------------------------------------------------------------------
// Modo docker
// --------------------------------------------------------------------------

/// Directorios del ejecutable (y `Contents/Resources` en un .app de macOS).
fn exe_dirs() -> Vec<PathBuf> {
    let Some(dir) = std::env::current_exe()
        .and_then(|p| p.canonicalize())
        .ok()
        .and_then(|p| p.parent().map(Path::to_path_buf))
    else {
        return Vec::new();
    };
    let resources = dir.parent().map(|p| p.join("Resources"));
    std::iter::once(dir).chain(resources).collect()
}

fn compose_in(dir: &Path) -> Option<PathBuf> {
    COMPOSE_NAMES.iter().map(|n| dir.join(n)).find(|p| p.exists())
}

/// Compose + tarball: junto al ejecutable, `packaging/` del repo, o el cwd.
fn compose_file() -> Option<PathBuf> {
    let mut dirs = exe_dirs();
    if let Some(repo) = backend_dir().and_then(|d| d.parent().map(Path::to_path_buf)) {
        dirs.push(repo.join("packaging"));
    }
    dirs.extend(std::env::current_dir().ok());
    dirs.iter().find_map(|d| compose_in(d))
}

struct Output {
    ok: bool,
    stdout: String,
    stderr: String,
}

fn docker(args: &[&str]) -> std::io::Result<Output> {
    run(Command::new("docker").args(args))
}

fn run(cmd: &mut Command) -> std::io::Result<Output> {
    let out = cmd.stdin(Stdio::null()).output()?;
    Ok(Output {
        ok: out.status.success(),
        stdout: String::from_utf8_lossy(&out.stdout).trim().to_string(),
        stderr: String::from_utf8_lossy(&out.stderr).trim().chars().take(300).collect(),
    })
}

/// `docker compose` (plugin v2) si existe; si no, `docker-compose` (v1).
fn compose(file: &Path, args: &[&str]) -> std::io::Result<Output> {
    let v2 = docker(&["compose", "version"]).is_ok_and(|o| o.ok);
    let mut cmd = Command::new(if v2 { "docker" } else { "docker-compose" });
    if v2 {
        cmd.arg("compose");
    }
    cmd.arg("-f").arg(file).args(args);
    cmd.env("BLACKWIRE_TAG", env!("CARGO_PKG_VERSION"));
    cmd.env("BLACKWIRE_TOKEN", docker_token());
    if let Some(dir) = file.parent() {
        cmd.current_dir(dir);
    }
    run(&mut cmd)
}

fn docker_token() -> &'static str {
    crate::token::for_url(crate::api::DEFAULT_BASE_URL).unwrap_or_default()
}

fn container_outdated() -> bool {
    let format = "{{.State.Running}}\n{{.Config.Image}}\n{{range .Config.Env}}{{.}}\n{{end}}";
    docker(&["inspect", "-f", format, CONTAINER])
        .is_ok_and(|o| o.ok && differs(&o.stdout, docker_token()))
}

/// `info`: en marcha, imagen y variables del contenedor, una por línea.
fn differs(info: &str, token: &str) -> bool {
    let mut lines = info.lines();
    let running = lines.next() == Some("true");
    let image = lines.next() == Some(IMAGE);
    let env = format!("BLACKWIRE_TOKEN={token}");
    running && !(image && lines.any(|l| l == env))
}

fn docker_start(log: &dyn Fn(String)) -> Result<()> {
    if !docker(&["ps"]).is_ok_and(|o| o.ok) {
        bail!("Docker is not running. Start Docker and try again.");
    }
    // Nombre anclado: `name=blackwire` a secas casa por subcadena.
    let filter = format!("name=^/{CONTAINER}$");
    if docker(&["ps", "-q", "-f", &filter]).is_ok_and(|o| !o.stdout.is_empty()) {
        if mcp_owns_backend() || !container_outdated() {
            return Ok(());
        }
        // Los proyectos están en un volumen: recrearlo no pierde nada.
        log("replacing the backend container of another version".into());
    }
    let file = compose_file()
        .context("docker-compose file not found next to the app (corrupt install?)")?;
    for rel in ["certs", "data/projects", "extensions"] {
        std::fs::create_dir_all(home().join("Blackwire").join(rel))?;
    }
    if !docker(&["images", "-q", IMAGE]).is_ok_and(|o| !o.stdout.is_empty()) {
        let tarball = file.with_file_name(IMAGE_TARBALL);
        if !tarball.exists() {
            bail!("bundled image not found at {}", tarball.display());
        }
        log(format!("docker load -i {}", tarball.display()));
        let out = docker(&["load", "-i", &tarball.to_string_lossy()])?;
        if !out.ok {
            bail!("docker load failed: {}", out.stderr);
        }
    }
    // Un contenedor homónimo detenido bloquearía el nombre.
    let _ = docker(&["rm", "-f", CONTAINER]);
    log("docker compose up -d".into());
    let out = compose(&file, &["up", "-d"])?;
    if !out.ok {
        bail!("docker compose up failed: {}", out.stderr);
    }
    Ok(())
}

fn docker_stop() {
    if let Some(file) = compose_file() {
        let _ = compose(&file, &["down"]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!("bw-rt-{}-{name}", std::process::id()))
    }

    #[test]
    fn live_pid_owns_backend() {
        let path = tmp("live");
        std::fs::write(&path, std::process::id().to_string()).unwrap();
        assert!(owned_by_live_pid(&path));
        assert!(path.exists());
        let _ = std::fs::remove_file(path);
    }

    #[cfg(unix)]
    #[test]
    fn stale_or_invalid_marker_is_not_an_owner() {
        let path = tmp("stale");
        let mut child = Command::new("true").spawn().unwrap();
        let pid = child.id();
        child.wait().unwrap();
        std::fs::write(&path, pid.to_string()).unwrap();
        assert!(!owned_by_live_pid(&path));
        assert!(!path.exists(), "el marcador obsoleto debe borrarse");
        // 0 / negativos apuntarían a grupos de procesos.
        std::fs::write(&path, "-1").unwrap();
        assert!(!owned_by_live_pid(&path));
        let _ = std::fs::remove_file(path);
    }

    #[cfg(unix)]
    #[test]
    fn terminate_stops_the_whole_group() {
        use std::os::unix::process::CommandExt;
        let child =
            Command::new("sh").args(["-c", "sleep 60 & wait"]).process_group(0).spawn();
        let started = Instant::now();
        terminate(child.unwrap());
        assert!(started.elapsed() < STOP_TIMEOUT);
    }

    #[test]
    fn a_container_of_another_version_or_token_is_outdated() {
        let info = |image: &str, token: &str| {
            format!("true\n{image}\nA=1\nBLACKWIRE_TOKEN={token}\n")
        };
        assert!(!differs(&info(IMAGE, "t"), "t"));
        assert!(differs(&info(IMAGE, "other"), "t"));
        assert!(differs(&info("blackwire:2.5.0-old", "t"), "t"));
        assert!(differs(&format!("true\n{IMAGE}\nA=1"), "t"));
        assert!(!differs(&info("x", "t").replace("true", "false"), "t"));
    }

    #[test]
    fn remote_backend_is_never_spawned() {
        assert!(host_command("http://10.0.0.5:5000").is_err());
    }
}
