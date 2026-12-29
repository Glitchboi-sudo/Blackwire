#!/usr/bin/env python3
"""
Envío HTTP de las herramientas (Repeater, Intruder, Collections, macros, MCP…).

Un solo camino para todas: sustituye las variables de sesión, envía, renueva la
sesión si ha caducado y deja el intercambio en el historial con su origen.
"""

import logging
import ssl
import time
from functools import lru_cache
from typing import Any, List, NamedTuple, Optional, Tuple
from urllib.parse import quote

import httpx

from services import addon_send, capture, relogin, session_vars, state
from services.rawhttp import RawExchange, exchange
from utils.headers import to_pairs
from utils.scope import match_scope

logger = logging.getLogger('blackwire')

SOURCES = {"repeater", "intruder", "collection", "macro", "mcp", "authz", "addon"}

# Lo que httpx dejaría sin codificar en una ruta, más `%`: ya viene codificado.
_SAFE = "%/?#[]@!$&'()*+,;=:~-._|^\\"


class Sent(NamedTuple):
    response: httpx.Response
    elapsed: float
    request_id: Optional[int]


@lru_cache(maxsize=1)
def _tls() -> ssl.SSLContext:
    """Contexto sin verificación, compartido: crearlo es lo más caro del envío."""
    return httpx.create_ssl_context(verify=False)


def literal_target(url: str) -> Optional[bytes]:
    """Ruta tal como se escribió si lleva `/../` o `/./`, que httpx resolvería."""
    host, slash, tail = url.split("://", 1)[-1].split("#", 1)[0].partition("/")
    path = slash + tail if "?" not in host else ""
    if not {".", ".."} & set(path.split("?", 1)[0].split("/")):
        return None
    return quote(path, safe=_SAFE).encode()


def _resized(headers: Any, before: Any, after: Any) -> List[Tuple[str, str]]:
    """Ajusta el Content-Length que era correcto antes de sustituir variables."""
    old, new = (str(len((b or "").encode())) for b in (before, after))
    return [(k, new if k.lower() == "content-length" and v == old else v)
            for k, v in to_pairs(headers)]


async def send(method: str, url: str, headers: Any = None, body: Optional[str] = None,
               follow: bool = False, source: str = "repeater", record: bool = True,
               cookies: Optional[httpx.Cookies] = None,
               project: Optional[str] = None) -> Sent:
    """Envía la petición y devuelve la respuesta, los segundos y su id en el historial.

    `cookies` se usa y se actualiza: encadena los pasos de una macro. Los fallos de
    red también quedan en el historial."""
    project = project or state.get_current_project()
    template = (method, url, headers, body)

    async def attempt() -> Sent:
        values = await session_vars.values(project)
        m, u, h, b = (session_vars.substitute(v, values) for v in template)
        h = _resized(h, body, b)
        changed = await addon_send.apply(
            {"method": m, "url": u, "headers": h, "body": b, "source": source})
        if changed:
            h = _resized(changed["headers"], b, changed["body"])
            m, u, b = changed["method"], changed["url"], changed["body"]
        return await _send(project, m, u, h, b, follow, source, record, cookies)

    return await relogin.renewing(project, source, template, attempt)


async def _send(project: Optional[str], method: str, url: str, headers: list,
                body: Optional[str], follow: bool, source: str, record: bool,
                cookies: Optional[httpx.Cookies]) -> Sent:
    record = record and bool(project)
    target = literal_target(url)
    first: List[httpx.Request] = []

    async def keep_target(request: httpx.Request) -> None:
        # httpx copia las extensiones a cada redirect: la ruta literal es solo del
        # primer salto.
        if first:
            request.extensions = {k: v for k, v in request.extensions.items()
                                  if k != "target"}
        first.append(request)

    async with httpx.AsyncClient(verify=_tls(), timeout=30, max_redirects=30,
                                 cookies=cookies, follow_redirects=follow,
                                 event_hooks={"request": [keep_target]}) as client:
        start = time.perf_counter()
        try:
            resp = await client.request(
                method, url, headers=headers, content=body.encode() if body else None,
                extensions={"target": target} if target else None)
        except Exception as e:
            if record:
                await _record(project, source, {
                    "method": method, "url": url, "headers": headers, "body": body,
                    "response_body": f"[Send error: {e}]"})
            raise
        elapsed = time.perf_counter() - start
        if cookies is not None:
            cookies.update(client.cookies)
    rid = None
    if record:
        # Cada salto de un redirect es un intercambio propio.
        for i, hop in enumerate((*resp.history, resp)):
            literal = url if target and i == 0 else None
            rid = await _record(project, source, hop, literal)
    return Sent(resp, elapsed, rid)


async def send_raw(url: str, raw: str, source: str = "repeater",
                   record: bool = True) -> Tuple[RawExchange, Optional[int]]:
    """Envía `raw` byte a byte al host de `url`, sin corregir nada."""
    project = state.get_current_project()

    async def attempt() -> Tuple[RawExchange, Optional[int]]:
        values = await session_vars.values(project)
        text = session_vars.substitute(raw, values)
        if text != raw:
            text = _resized_raw(raw, text)
        changed = await addon_send.apply({"raw": text, "url": url, "source": source})
        if changed:
            text = _resized_raw(text, changed["raw"])
        try:
            result = await exchange(url, text.encode("utf-8", "surrogateescape"))
        except Exception as e:
            if record and project:
                await _record(project, source, {
                    **RawExchange.request_parts(url, text),
                    "response_body": f"[Send error: {e}]"})
            raise
        rid = None
        if record and project:
            rid = await _record(project, source, {
                **RawExchange.request_parts(url, text),
                "response_status": result.status, "response_headers": result.headers,
                "response_body": result.text, "response_size": result.size,
                "duration_ms": round(result.elapsed * 1000)})
        return result, rid

    return await relogin.renewing(project, source, (url, raw), attempt)


def _resized_raw(before: str, after: str) -> str:
    """Como `_resized`, sobre el texto completo."""
    (_, _, old), (head, gap, new) = (t.partition("\r\n\r\n") for t in (before, after))
    lines = head.split("\r\n")
    for i, line in enumerate(lines[1:], 1):
        name, _, value = line.partition(":")
        if name.lower() == "content-length" and value.strip() == str(len(old.encode())):
            lines[i] = f"{name}: {len(new.encode())}"
    return "\r\n".join(lines) + gap + new


async def _exchange(resp: httpx.Response, url: Optional[str]) -> dict:
    """Lo que de verdad se envió (con las cabeceras que añade httpx) y se recibió."""
    def pairs(headers: httpx.Headers) -> list:
        return [(k.decode("latin-1"), v.decode("latin-1")) for k, v in headers.raw]

    request = resp.request
    await request.aread()  # la de un redirect llega sin leer
    return {
        "method": request.method, "url": url or str(request.url),
        "headers": pairs(request.headers),
        "body": request.content.decode("utf-8", "replace") or None,
        "response_status": resp.status_code, "response_headers": pairs(resp.headers),
        "response_body": resp.text, "response_size": len(resp.content),
        "duration_ms": round(resp.elapsed.total_seconds() * 1000),
    }


async def _record(project: str, source: str, data: Any,
                  url: Optional[str] = None) -> Optional[int]:
    """Un fallo al guardar no puede ocultar la respuesta al usuario."""
    try:
        if isinstance(data, httpx.Response):
            data = await _exchange(data, url)
        source = source if source in SOURCES else "repeater"
        in_scope = match_scope(data["url"], state.scope_rules)
        return await capture.store(project, data, in_scope, source)
    except Exception as e:
        logger.error("Could not record %s request: %s", source, e)
        return None
