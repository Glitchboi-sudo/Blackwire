"""Addons que actúan en lo que envían las herramientas (hook `on_send`).

`on_send(request, cfg)` recibe `method`, `url`, `headers`, `body` y `source`, o `raw` y
`url` en modo crudo. Cambia ese diccionario o devuelve otro. Si falla, no se envía nada:
un request a medio firmar engañaría.
"""

import asyncio
import copy
import logging
from typing import Any, Optional

from config import EXTENSIONS_DIR
from services import settings, state
from utils import addons
from utils.addon_host import AddonHost, Reporter, own_traceback
from utils.headers import to_dict

logger = logging.getLogger('blackwire')

TIMEOUT = 15.0


class AddonError(Exception):
    """Lo que el usuario ve en lugar de la respuesta."""


def _report(data: dict) -> None:
    for name, entry in data.items():
        state.record_addon_activity(name, entry)


_host: Optional[AddonHost] = None


def host() -> AddonHost:
    global _host
    if _host is None or _host.folder != EXTENSIONS_DIR:
        # Sin `on_load`: ya se llama en el proxy, y aquí se ejecutaría otra vez.
        _host = AddonHost(EXTENSIONS_DIR, Reporter(_report), on_load=False)
    return _host


class Bridge:
    """`bw` en `on_send`: solo lo que se puede hacer sin una tarea."""

    def __init__(self, project: str, addon: str):
        self._project, self._addon = project, addon

    async def get(self, name: str, default: Any = None) -> Any:
        return await settings.get(self._project, setting(self._addon, name), default)

    async def set(self, name: str, value: Any) -> None:
        await settings.put(self._project, setting(self._addon, name), value)


def setting(addon: str, name: str) -> str:
    return f"addon:{addon}:{name}"


async def _call(fn, *args) -> Any:
    """En otro hilo si es una función normal: no debe detener el backend."""
    if asyncio.iscoroutinefunction(fn):
        return await fn(*args)
    return await asyncio.to_thread(fn, *args)


async def apply(request: dict) -> Optional[dict]:
    """El request ya cambiado, o None si ningún addon interviene."""
    project = state.get_current_project()
    if not project:
        return None
    full = {"extensions": state.extensions_config, "project": project,
            "scope_rules": state.scope_rules}
    await host().refresh(full)
    active = list(host().enabled("on_send", full))
    if not active:
        return None
    if "headers" in request:
        request["headers"] = to_dict(request["headers"])
    for ext, config in active:
        fn = ext.on_send
        args = [copy.deepcopy(request), config]
        if addons.wants_bw(fn, 2):
            args.append(Bridge(project, ext.name))
        try:
            result = await asyncio.wait_for(_call(fn, *args), TIMEOUT)
        except asyncio.TimeoutError:
            raise AddonError(f"{_title(ext)}: it did not finish in {TIMEOUT:.0f} s")
        except Exception as e:
            host().reporter.line(ext.name, "ERROR", f"on_send failed\n{own_traceback()}")
            raise AddonError(f"{_title(ext)}: {e or type(e).__name__}")
        # Vale tanto cambiar el diccionario recibido como devolver otro.
        changed = result if isinstance(result, dict) else args[0]
        request = {**request, **{k: changed[k] for k in request if k in changed}}
    return request


def _title(ext) -> str:
    return ext._blackwire_meta["title"]
