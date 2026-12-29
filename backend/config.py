#!/usr/bin/env python3
"""
Blackwire - Configuración central.

Paths, constantes y validadores puros (sin estado mutable ni dependencias del
resto de la app). Todos los módulos importan de aquí, por lo que NO debe importar
nada de `state`, `db`, routers ni servicios para evitar ciclos.
"""

import os
import re
from pathlib import Path

# --- Paths base ---
BASE_DIR = Path(__file__).parent.parent
# En contenedor se usan volúmenes Docker; en dev, paths locales.
_data_dir = Path(os.getenv("BLACKWIRE_DATA", str(BASE_DIR / "projects")))
_writable_dir = _data_dir.parent

PROJECTS_DIR = _data_dir
CURRENT_PROJECT_FILE = _writable_dir / ".current_project"
EXTENSIONS_DIR = Path(__file__).parent / "extensions"
# Igual que en desktop-rs/Cargo.toml: los addons declaran la versión mínima.
VERSION = "3.0.0"
# Repositorio de GitHub, otra URL con el mismo contenido, o una carpeta local.
ADDONS_SOURCE = os.getenv("BLACKWIRE_ADDONS_SOURCE", "").strip() \
    or "https://github.com/Glitchboi-sudo/Blackwire-Addons"
PROXY_CONFIG_PATH = _writable_dir / ".proxy_config.json"
# Dir escribible para todo el estado de runtime (config del proxy, archivos
# .action_*.json, etc.). Derivado de BLACKWIRE_DATA, así un install de solo-lectura
# (p.ej. AUR en /usr/share) escribe en el dir del usuario y el addon lee lo mismo.
RUNTIME_DIR = _writable_dir

# NOTA: la UI web fue retirada (EOL). Ya no hay constantes FRONTEND_*/APP_JSX/etc.;
# la única interfaz es la app de escritorio nativa (desktop-rs/) que consume el REST.

# Directorio del backend (resuelto) — usado para los archivos .action_*.json
# que mitm_addon.py lee en su loop de polling.
BACKEND_DIR = Path(__file__).parent.resolve()

# --- Acceso a la API ---
# Lo fija la app de escritorio; vacío en desarrollo (ver services/guard.py).
API_TOKEN = os.getenv("BLACKWIRE_TOKEN", "").strip()

# --- Webhook.site ---
WEBHOOKSITE_BASE = "https://webhook.site"
WEBHOOKSITE_API_BASE = "https://webhook.site"

# --- Seguridad del proxy ---
# IDs de request/response: solo alfanumérico (los genera hashlib.md5).
_SAFE_ID_RE = re.compile(r'^[a-zA-Z0-9_-]{1,64}$')
ALLOWED_PROXY_MODES = {"regular", "upstream", "socks5", "transparent"}
# Flags de mitmproxy que permitirían cargar scripts externos o escribir archivos.
BLOCKED_MITM_FLAGS = {"--scripts", "-s", "--save-stream-file", "--save-stream-filter",
                      "--allow-hosts", "--ignore-hosts", "--ssl-insecure"}


def get_project_path(name: str) -> Path:
    return PROJECTS_DIR / name


def get_project_db(name: str) -> Path:
    return get_project_path(name) / "blackwire.db"


def validate_id(rid: str) -> bool:
    """True solo si rid es un ID alfanumérico seguro (sin separadores ni especiales)."""
    return bool(_SAFE_ID_RE.fullmatch(rid))


def action_file(rid: str) -> Path:
    """Path del archivo de acción, verificando que queda dentro de RUNTIME_DIR."""
    if not validate_id(rid):
        raise ValueError(f"Unsafe request_id: {rid!r}")
    base = RUNTIME_DIR.resolve()
    path = (base / f".action_{rid}.json").resolve()
    if path.parent != base:
        raise ValueError(f"Path traversal detected in request_id: {rid!r}")
    return path


def action_resp_file(rid: str) -> Path:
    """Path del archivo de acción de respuesta, verificando que queda dentro de RUNTIME_DIR."""
    if not validate_id(rid):
        raise ValueError(f"Unsafe response_id: {rid!r}")
    base = RUNTIME_DIR.resolve()
    path = (base / f".action_resp_{rid}.json").resolve()
    if path.parent != base:
        raise ValueError(f"Path traversal detected in response_id: {rid!r}")
    return path
