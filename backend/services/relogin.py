#!/usr/bin/env python3
"""
Sesión automática: si una respuesta indica que la sesión caducó, ejecuta la macro de
login y repite la petición con las variables nuevas.

Solo actúa cuando la petición usa alguna variable de sesión: sin ella, repetirla daría
lo mismo. Un login que no sirve no se reintenta durante un rato, para no bloquear la
cuenta con un Intruder en marcha.
"""

import asyncio
import json
import logging
import re
import time
from typing import Any, Awaitable, Callable, Dict, Optional, TypeVar
from weakref import WeakKeyDictionary

import aiosqlite

from config import get_project_db
from services import session_vars, settings, state

logger = logging.getLogger('blackwire')

KEY = "relogin"
DEFAULT = {"enabled": False, "macro_id": None, "statuses": [401], "pattern": ""}
COOLDOWN = 60.0
MAX_TEXT = 1024 * 1024

# Las macros son el login; la prueba de autorización espera precisamente un 401.
EXCLUDED = {"macro", "authz"}

T = TypeVar("T")

_paused: Dict[str, float] = {}
_locks: "WeakKeyDictionary[Any, Dict[str, asyncio.Lock]]" = WeakKeyDictionary()


async def config(project: str) -> dict:
    return {**DEFAULT, **(await settings.get(project, KEY, {}))}


async def configure(project: str, data: dict) -> dict:
    """Guarda la configuración; ValueError si no es válida."""
    new = {**await config(project), **{k: v for k, v in data.items() if k in DEFAULT}}
    try:
        new["statuses"] = sorted({int(s) for s in new["statuses"]})
        re.compile(new["pattern"] or "")
    except (TypeError, ValueError, re.error) as e:
        raise ValueError(f"invalid settings: {e}") from e
    if new["enabled"] and not new["macro_id"]:
        raise ValueError("choose the login macro")
    await settings.put(project, KEY, new)
    _paused.pop(project, None)
    return new


def _expired(cfg: dict, result: Any) -> bool:
    """`result` empieza por la respuesta, normal (httpx) o cruda."""
    resp = result[0]
    status = getattr(resp, "status_code", None) or getattr(resp, "status", None)
    if status in cfg["statuses"]:
        return True
    return bool(cfg["pattern"] and re.search(cfg["pattern"], resp.text[:MAX_TEXT]))


async def renewing(project: Optional[str], source: str, template: Any,
                   attempt: Callable[[], Awaitable[T]]) -> T:
    """Ejecuta `attempt` y, si la sesión caducó, lo repite una vez tras el login."""
    if not project or source in EXCLUDED:
        return await attempt()
    cfg = await config(project)
    if not cfg["enabled"]:
        return await attempt()
    names = await session_vars.used(project, template)
    before = await _snapshot(project, names)
    result = await attempt()
    if not names or not _expired(cfg, result):
        return result
    if not await _renew(project, cfg["macro_id"], names, before):
        return result
    result = await attempt()
    if _expired(cfg, result):
        # Con sesión nueva sigue rechazada: es falta de permiso, no caducidad.
        _pause(project, "the new session is rejected too")
    return result


async def _snapshot(project: str, names: set) -> dict:
    values = await session_vars.values(project)
    return {n: values.get(n) for n in names}


def _pause(project: str, reason: str) -> None:
    _paused[project] = time.monotonic() + COOLDOWN
    logger.warning("Automatic login paused %.0f s for %s: %s", COOLDOWN, project, reason)


async def _renew(project: str, macro_id: int, names: set, before: dict) -> bool:
    """True si hay valores nuevos. Las peticiones simultáneas comparten el login."""
    locks = _locks.setdefault(asyncio.get_running_loop(), {})
    async with locks.setdefault(project, asyncio.Lock()):
        if await _snapshot(project, names) != before:
            return True
        if _paused.get(project, 0) > time.monotonic():
            return False
        results = await run_macro(project, macro_id)
        if results is None:
            _pause(project, "the login macro no longer exists")
        elif await _snapshot(project, names) != before:
            await state.broadcast({"type": "session_renewed", "data": {}})
            return True
        else:
            _pause(project, "the login macro did not change any variable in use")
        return False


async def run_macro(project: str, macro_id: int) -> Optional[list]:
    """Ejecuta los pasos de una macro, que comparten cookies. None si no existe."""
    import httpx

    from services import sender
    async with aiosqlite.connect(get_project_db(project)) as db:
        cursor = await db.execute(
            "SELECT requests FROM session_macros WHERE id = ?", (macro_id,))
        row = await cursor.fetchone()
    if not row:
        return None
    results = []
    cookies = httpx.Cookies()  # el login de un paso vale para los siguientes
    for step in json.loads(row[0]):
        try:
            headers = step.get("headers") or {}
            sent = await sender.send(
                step.get("method", "GET"), step.get("url", ""),
                json.loads(headers) if isinstance(headers, str) else headers,
                step.get("body"), source="macro", cookies=cookies, project=project)
            results.append({"status": "success", "status_code": sent.response.status_code,
                            "headers": dict(sent.response.headers),
                            "body": sent.response.text})
        except Exception as e:
            results.append({"status": "error", "error": str(e)})
    return results
