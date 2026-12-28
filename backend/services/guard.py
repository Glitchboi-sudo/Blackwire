#!/usr/bin/env python3
"""
Guardia de acceso a la API.

El historial contiene credenciales vivas, así que no basta con escuchar en local:
una página web abierta en el navegador puede llegar a 127.0.0.1 (CSRF, WebSocket
cruzado, DNS rebinding) y un cliente del proxy puede pedirle http://127.0.0.1:5000.

- Con `BLACKWIRE_TOKEN` (lo fija la app de escritorio) toda petición debe llevarlo
  en la cabecera `X-Blackwire-Token`.
- Sin token (desarrollo) se rechazan las peticiones que vienen de una página web.
- Las páginas que se abren en el navegador usan un ticket temporal ligado a su ruta.
"""

import hmac
import ipaddress
import re
import secrets
import time
from typing import Dict, Tuple
from urllib.parse import parse_qs

from config import API_TOKEN

TOKEN_HEADER = "x-blackwire-token"
TICKET_SECONDS = 600
_TICKET_PATH = re.compile(r"/api/requests/\d+/(render|replay)")
_tickets: Dict[str, Tuple[str, float]] = {}


def issue_ticket(path: str) -> str:
    """URL relativa con un ticket que solo sirve para `path`."""
    if not _TICKET_PATH.fullmatch(path):
        raise ValueError("path not allowed")
    now = time.monotonic()
    for key in [k for k, (_, end) in _tickets.items() if end < now]:
        del _tickets[key]
    ticket = secrets.token_urlsafe(32)
    _tickets[ticket] = (path, now + TICKET_SECONDS)
    return f"{path}?ticket={ticket}"


def _ticket_ok(scope: dict) -> bool:
    query = parse_qs(scope.get("query_string", b"").decode("latin-1"))
    path, end = _tickets.get(query.get("ticket", [""])[0], ("", 0.0))
    return (scope.get("method") == "GET" and path == scope["path"]
            and end >= time.monotonic())


def _local_host(host: str) -> bool:
    """IP literal o localhost: un nombre DNS podría ser un rebinding."""
    if host.startswith("["):
        name = host[1:].split("]")[0]
    else:
        name = host.rsplit(":", 1)[0] if ":" in host else host
    if name.lower() == "localhost":
        return True
    try:
        ipaddress.ip_address(name)
        return True
    except ValueError:
        return False


def rejection(scope: dict, token: str = API_TOKEN) -> int:
    """Código HTTP con el que rechazar la petición; 0 si se admite."""
    headers = {k.decode("latin-1").lower(): v.decode("latin-1")
               for k, v in scope.get("headers", [])}
    if token:
        given = headers.get(TOKEN_HEADER, "")
        if hmac.compare_digest(given.encode(), token.encode()):
            return 0
        # La raíz solo identifica el servicio (healthcheck).
        if scope["type"] == "http" and (scope["path"] == "/" or _ticket_ok(scope)):
            return 0
        return 401
    if "origin" in headers or not _local_host(headers.get("host", "localhost")):
        return 403
    return 0


class ApiGuard:
    """Middleware ASGI puro: también cubre WebSocket."""

    def __init__(self, app):
        self.app = app

    async def __call__(self, scope, receive, send):
        code = rejection(scope) if scope["type"] in ("http", "websocket") else 0
        if not code:
            await self.app(scope, receive, send)
        elif scope["type"] == "websocket":
            await receive()
            await send({"type": "websocket.close", "code": 1008})
        else:
            await send({"type": "http.response.start", "status": code,
                        "headers": [(b"content-type", b"application/json")]})
            await send({"type": "http.response.body",
                        "body": b'{"detail": "Blackwire API: access denied"}'})
