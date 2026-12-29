"""Formato y carga de addons. Lo comparten el backend, el proxy y el ejecutor de pruebas.

Un addon es una carpeta con `addon.json` y `main.py`:

    FIELDS = [...]                       # formulario (opcional)
    ORDER = 50                           # menor = antes que los demás addons
    ACTIONS = [{"id", "label"}]          # menú del historial (opcional)
    def on_request(flow, cfg): ...       # todos los hooks son opcionales, y pueden
    def on_response(flow, cfg): ...      # ser `async def`
    def on_send(request, cfg): ...       # lo que envían Repeater, Intruder…
    def on_action(action, request, cfg): ...

`on_send` y `on_action` pueden pedir un argumento más, `bw`, para hablar con Blackwire
(ver utils/addon_runner.py y services/addon_send.py).

Un `.py` suelto con `EXTENSION_META` y `register()` también vale.
"""

import hashlib
import importlib.util
import inspect
import json
import logging
import re
import sys
from pathlib import Path
from typing import Any, Callable, Dict, List, NamedTuple, Optional

HOOKS = ("on_load", "on_request", "on_response", "on_websocket_message", "on_send")
ADDON_ID = re.compile(r"[a-z][a-z0-9_]{1,63}")
MANIFEST = "addon.json"
MAIN = "main.py"
RECORD = ".installed.json"  # lo escribe el catálogo al instalar

# Copias que las versiones anteriores dejaban en la carpeta del usuario. Estas tres son
# ahora parte de la herramienta; una copia modificada por el usuario sí se carga.
_RETIRED = {
    "65ab0eee1c79bd09aef4493367d80a162e4d90983f20c7eeaf7394b0d4d90fc7",
    "bcafc60f90423472310ca936c66f13994f666879652e48275cb11de8969d1f92",
    "01bf5f426ddeb238b6b273f5da8ae6d5083a46d000ab8a5db004773f57cf6b90",
    "3824bb4ff884543ff010a3d2cd06c8a497c9e903dbb24972f665ddeda49cd4a7",
    "36e753ec15fda64b167c2b8b241abba2c0c55acf3b5a7d744f139055f839ad3e",
    "dca144f0841f668b4f9757dd1ac64bd9959e90132eb20bc07c68ad4a7a51943b",
    "f318cc05cd61e2a330664b4a71c8b76682c1bf2cc2abb0c6d0a5e6d2b647639e",
}
# Estas dos siguen cargando hasta que se instala su versión del catálogo.
REPLACEABLE = {
    "64d0be5f9dfb5f861b2098d42d4f46e11b3992f3239cc8c04bf27229eb5bb78f",
    "190e895f3cca48ad0ad566c33cf02b422d19332ffbb4c4e1bb79030b9b1b78e6",
}
_RETIRED_NAMES = {"match_replace.py", "sensitive_discoverer.py", "webhook_site.py"}


def sha256(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


class Source(NamedTuple):
    """Un addon en disco. `folder` es None en un `.py` suelto."""
    id: str
    main: Path
    folder: Optional[Path]

    def files(self) -> List[Path]:
        if not self.folder:
            return [self.main]
        return sorted(p for p in self.folder.rglob("*")
                      if p.is_file() and "__pycache__" not in p.parts and p.name != RECORD)

    def signature(self) -> tuple:
        """Cambia cuando cambia cualquiera de sus archivos."""
        out = []
        for path in self.files():
            try:
                stat = path.stat()
            except OSError:
                continue  # borrado mientras se listaba
            out.append((str(path), stat.st_mtime_ns, stat.st_size))
        return tuple(out)


def discover(root: Path) -> List[Source]:
    """Addons de la carpeta, por id. Una carpeta gana a un `.py` del mismo nombre."""
    found: Dict[str, Source] = {}
    if not root.is_dir():
        return []
    for path in sorted(root.iterdir()):
        if path.name.startswith(("_", ".")):
            continue
        if path.suffix == ".py" and path.is_file():
            if path.name in _RETIRED_NAMES and sha256(path.read_bytes()) in _RETIRED:
                continue
            found.setdefault(path.stem, Source(path.stem, path, None))
        elif path.is_dir() and (path / MANIFEST).is_file():
            found[path.name] = Source(path.name, path / MAIN, path)
    return [found[k] for k in sorted(found)]


def module_name(source: Source) -> str:
    return f"blackwire_addon_{source.id}"


def load(source: Source, on_print: Optional[Callable[[str], None]] = None):
    """Ejecuta el addon desde cero. `on_print` recibe lo que imprima su `main.py`."""
    name = module_name(source)
    for old in [m for m in sys.modules if m == name or m.startswith(name + ".")]:
        del sys.modules[old]
    importlib.invalidate_caches()
    # Como paquete, para que pueda usar `from . import otro`.
    where = [str(source.folder)] if source.folder else None
    spec = importlib.util.spec_from_file_location(
        name, source.main, submodule_search_locations=where)
    module = importlib.util.module_from_spec(spec)
    if on_print:
        def _print(*args, sep=" ", end="\n", file=None, flush=False):
            if file is None:
                on_print(sep.join(map(str, args)))
            else:
                print(*args, sep=sep, end=end, file=file, flush=flush)
        module.print = _print
    sys.modules[name] = module
    logging.getLogger(name).setLevel(logging.INFO)
    try:
        # Se compila aquí: el .pyc en caché confunde dos cambios en el mismo segundo.
        code = compile(source.main.read_bytes(), str(source.main), "exec")
        exec(code, module.__dict__)
    except BaseException:
        sys.modules.pop(name, None)
        raise
    return module


def metadata(source: Source, module: Any = None) -> dict:
    """Lo que la app muestra. Sin `module` (no se pudo cargar), solo lo del manifiesto."""
    meta: dict = {
        "name": source.id, "title": source.id.replace("_", " ").title(),
        "description": "", "version": "", "author": "", "ui_schema": None,
        "default_config": {}, "actions": [], "order": 50,
    }
    declared = dict(getattr(module, "EXTENSION_META", None) or {})
    meta.update({k: v for k, v in declared.items() if k in meta})
    if source.folder:
        manifest = json.loads((source.folder / MANIFEST).read_text(encoding="utf-8"))
        meta["title"] = str(manifest.get("name") or meta["title"])
        for key in ("description", "version", "author"):
            meta[key] = str(manifest.get(key) or "")
        meta["name"] = source.id
    fields = getattr(module, "FIELDS", None)
    if fields is not None:
        meta["ui_schema"] = {"fields": fields}
    order = getattr(module, "ORDER", None)
    if isinstance(order, int):
        meta["order"] = order
    actions = getattr(module, "ACTIONS", None)
    if actions is not None:
        meta["actions"] = actions
    if not callable(getattr(module, "on_action", None)):
        meta["actions"] = []
    # Un campo que falte no debe romper el menú de la app.
    meta["actions"] = [{"scope": "request", "long": False, **a} for a in meta["actions"]
                       if isinstance(a, dict) and a.get("id") and a.get("label")]
    return meta


class _Functions:
    """Presenta las funciones sueltas de un módulo como un objeto con hooks."""

    def __init__(self, module):
        for hook in HOOKS:
            fn = getattr(module, hook, None)
            if callable(fn):
                setattr(self, hook, self._adapt(hook, fn))

    @staticmethod
    def _adapt(hook: str, fn):
        if hook == "on_load":
            return lambda cfg, _full: fn(cfg)
        if hook == "on_send":
            return fn
        return lambda flow, cfg, _full: fn(flow, cfg)


def instances(source: Source, module, meta: dict) -> list:
    """Objetos cuyos hooks llama el proxy, cada uno con su `name` y sus metadatos."""
    register = getattr(module, "register", None)
    # Con argumentos es una función propia del addon que se llama igual.
    if callable(register) and not wants_bw(register, 0):
        made = module.register()
        made = made if isinstance(made, list) else [made]
    elif hasattr(module, "Extension"):
        made = [module.Extension()]
    elif source.folder or any(callable(getattr(module, h, None)) for h in HOOKS):
        made = [_Functions(module)]
    else:
        raise ValueError("it has no hooks: define on_request(flow, cfg) or register()")
    out = []
    for ext in made:
        if not ext:
            continue
        own = getattr(ext, "name", "")
        if source.folder or not own:
            ext.name = own = meta["name"]
        if own != meta["name"]:
            raise ValueError(f"the class name '{own}' is not EXTENSION_META['name'] "
                             f"'{meta['name']}'")
        ext._blackwire_meta = meta
        out.append(ext)
    return out


def wants_bw(fn, others: int) -> bool:
    """Si la función acepta `bw` después de sus `others` argumentos."""
    try:
        return len(inspect.signature(fn).parameters) > others
    except (TypeError, ValueError):
        return False


async def call(fn, *args):
    """Llama a un hook, sea normal o `async def`."""
    result = fn(*args)
    return await result if inspect.isawaitable(result) else result


class LogHandler(logging.Handler):
    """Lleva a `emit_line(id, nivel, texto)` lo que un addon registra con `logging`."""

    def __init__(self, emit_line: Callable[[str, str, str], None]):
        super().__init__(logging.INFO)
        self.emit_line = emit_line

    def filter(self, record) -> bool:
        return record.name.startswith("blackwire_addon_")

    def emit(self, record) -> None:
        addon = record.name.removeprefix("blackwire_addon_").split(".")[0]
        text = record.getMessage()
        if record.exc_info:
            text += "\n" + logging.Formatter().formatException(record.exc_info)
        self.emit_line(addon, record.levelname, text)
