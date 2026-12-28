#!/usr/bin/env python3
"""
Envío HTTP de las herramientas (Repeater, Intruder, Collections, macros, MCP).

Un solo camino para todas: sustituye las variables de sesión, envía y deja el
intercambio en el historial con su origen.
"""

import logging
import ssl
import time
from functools import lru_cache
from typing import Any, Optional, Tuple

import httpx

from services import capture, session_vars, state
from utils.scope import match_scope

logger = logging.getLogger('blackwire')

SOURCES = {"repeater", "intruder", "collection", "macro", "mcp"}


@lru_cache(maxsize=1)
def _tls() -> ssl.SSLContext:
    """Contexto sin verificación, compartido: crearlo es lo más caro del envío."""
    return httpx.create_ssl_context(verify=False)


async def send(method: str, url: str, headers: Any = None, body: Optional[str] = None,
               follow: bool = False, source: str = "repeater", record: bool = True,
               cookies: Optional[httpx.Cookies] = None) -> Tuple[httpx.Response, float]:
    """Envía la petición y devuelve la respuesta y los segundos que tardó.

    `cookies` se usa y se actualiza: encadena los pasos de una macro. Los fallos de
    red también quedan en el historial."""
    project = state.get_current_project()
    variables = session_vars.values(project)
    if variables:
        method, url, headers, body = (
            session_vars.substitute(v, variables) for v in (method, url, headers, body))
    if not project:
        record = False
    async with httpx.AsyncClient(verify=_tls(), timeout=30, max_redirects=30,
                                 cookies=cookies, follow_redirects=follow) as client:
        start = time.perf_counter()
        try:
            resp = await client.request(method, url, headers=headers or {},
                                        content=body.encode() if body else None)
        except Exception as e:
            if record:
                await _record(project, source, {
                    "method": method, "url": url, "headers": headers, "body": body,
                    "response_body": f"[Send error: {e}]"})
            raise
        elapsed = time.perf_counter() - start
        if cookies is not None:
            cookies.update(client.cookies)
    if record:
        # Cada salto de un redirect es un intercambio propio.
        for hop in (*resp.history, resp):
            await _record(project, source, hop)
    return resp, elapsed


async def _exchange(resp: httpx.Response) -> dict:
    """Lo que de verdad se envió (con las cabeceras que añade httpx) y se recibió."""
    def pairs(headers: httpx.Headers) -> list:
        return [(k.decode("latin-1"), v.decode("latin-1")) for k, v in headers.raw]

    request = resp.request
    await request.aread()  # la de un redirect llega sin leer
    return {
        "method": request.method, "url": str(request.url),
        "headers": pairs(request.headers),
        "body": request.content.decode("utf-8", "replace") or None,
        "response_status": resp.status_code, "response_headers": pairs(resp.headers),
        "response_body": resp.text, "response_size": len(resp.content),
        "duration_ms": round(resp.elapsed.total_seconds() * 1000),
    }


async def _record(project: str, source: str, data: Any) -> None:
    """Un fallo al guardar no puede ocultar la respuesta al usuario."""
    try:
        if isinstance(data, httpx.Response):
            data = await _exchange(data)
        source = source if source in SOURCES else "repeater"
        in_scope = match_scope(data["url"], state.scope_rules)
        await capture.store(project, data, in_scope, source)
    except Exception as e:
        logger.error("Could not record %s request: %s", source, e)
