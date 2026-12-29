"""Addons instalados: sus metadatos y su configuración en cada proyecto."""

import logging
import traceback
from typing import Dict, List, Tuple

from fastapi import HTTPException

from config import EXTENSIONS_DIR
from db import get_project_config, save_project_config
from services import state
from services.proxy_control import update_proxy_config
from utils import addons

logger = logging.getLogger('blackwire')

# id -> (firma, metadatos): leerlos ejecuta el código del addon.
_cache: Dict[str, Tuple[tuple, dict]] = {}


async def save_extension_config(project: str, name: str, config: dict):
    state.extensions_config[name] = config
    proj_config = await get_project_config(project)
    if not proj_config:
        raise HTTPException(status_code=404, detail="Project not found")
    proj_config["extensions"] = state.extensions_config
    await save_project_config(project, proj_config)
    await update_proxy_config()


def _describe(source: addons.Source) -> dict:
    """Metadatos de un addon. Lo que impide cargarlo va en `error`."""
    error = None
    try:
        module = addons.load(source, lambda _line: None)
        meta = addons.metadata(source, module)
        addons.instances(source, module, meta)
    except Exception as e:
        logger.warning("Addon %s: %s", source.id, e)
        error = traceback.format_exception_only(e)[-1].strip()
        try:
            meta = addons.metadata(source)
        except (OSError, ValueError):
            meta = addons.metadata(source._replace(folder=None))
    replaceable = (not source.folder
                   and addons.sha256(source.main.read_bytes()) in addons.REPLACEABLE)
    return {**meta, "id": source.id, "error": error, "replaceable": replaceable,
            "kind": "addon" if source.folder else "file"}


def installed() -> List[dict]:
    found = []
    sources = addons.discover(EXTENSIONS_DIR)
    for source in sources:
        signature = source.signature()
        if source.id not in _cache or _cache[source.id][0] != signature:
            _cache[source.id] = (signature, _describe(source))
        found.append(dict(_cache[source.id][1]))
    for gone in _cache.keys() - {s.id for s in sources}:
        del _cache[gone]
    return found


def find(name: str) -> Tuple[addons.Source, dict]:
    """Un addon por su nombre; 404 si no está."""
    for meta in installed():
        if meta["name"] == name:
            sources = {s.id: s for s in addons.discover(EXTENSIONS_DIR)}
            if meta["id"] in sources:
                return sources[meta["id"]], meta
    raise HTTPException(status_code=404, detail="Addon not installed")
