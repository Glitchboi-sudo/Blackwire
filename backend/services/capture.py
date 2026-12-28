#!/usr/bin/env python3
"""
Escritura del historial: todo lo que pasa por el proxy o envían las herramientas
acaba en `requests`, con su origen en la columna `source`.
"""

import asyncio
import hashlib
import json
import uuid
from datetime import datetime
from typing import Any, Dict, List, Optional, Tuple
from weakref import WeakKeyDictionary

import aiosqlite

from config import get_project_db
from services import session_vars, state


_INSERT = """INSERT INTO requests (method,url,headers,body,response_status,
    response_headers,response_body,timestamp,request_type,in_scope,hash,
    source,duration_ms,response_size,mime)
    VALUES (?,?,?,?,?,?,?,?,?,?,?,?,?,?,?)"""


def _headers(value: Any) -> dict:
    """Headers como dict; los nombres repetidos se unen como en HTTP."""
    if isinstance(value, dict):
        return value
    out: dict = {}
    for k, v in value or []:
        sep = "; " if k.lower() == "cookie" else ", "
        out[k] = f"{out[k]}{sep}{v}" if k in out else v
    return out


def _mime(headers: dict) -> Optional[str]:
    for k, v in headers.items():
        if k.lower() == "content-type":
            return str(v).split(";")[0].strip().lower() or None
    return None


class _Queue:
    """Escrituras pendientes de un bucle de eventos."""

    def __init__(self) -> None:
        self.lock = asyncio.Lock()
        self.rows: Dict[str, List[Tuple[tuple, asyncio.Future]]] = {}


_queues: "WeakKeyDictionary[asyncio.AbstractEventLoop, _Queue]" = WeakKeyDictionary()


async def _insert(project: str, row: tuple) -> Optional[int]:
    """Inserta y devuelve el id cuando ya está en disco; None si era un duplicado.

    Las escrituras simultáneas comparten transacción: compitiendo cada una por el
    bloqueo de SQLite, un Intruder con 10 hilos iba doce veces más lento."""
    loop = asyncio.get_running_loop()
    queue = _queues.setdefault(loop, _Queue())
    done: asyncio.Future = loop.create_future()
    queue.rows.setdefault(project, []).append((row, done))
    async with queue.lock:
        if not done.done():
            await _flush(project, queue.rows.pop(project))
    return done.result()


async def _flush(project: str, batch: List[Tuple[tuple, asyncio.Future]]) -> None:
    ids: List[Optional[int]] = []
    try:
        # Espera larga: con la DB ocupada (import, commit…) la captura no se pierde.
        async with aiosqlite.connect(get_project_db(project), timeout=30) as db:
            for row, _ in batch:
                try:
                    ids.append((await db.execute(_INSERT, row)).lastrowid)
                except aiosqlite.IntegrityError:
                    ids.append(None)
            await db.commit()
    except BaseException as e:
        # También si cancelan a quien escribe: los demás no pueden quedarse colgados.
        error = e if isinstance(e, Exception) else RuntimeError("write cancelled")
        for _, done in batch:
            if not done.done():
                done.set_exception(error)
                done.exception()  # quien ya no espere no debe ensuciar el log
        raise
    for (_, done), rid in zip(batch, ids):
        if not done.done():
            done.set_result(rid)


async def store(project: str, data: dict, in_scope: bool,
                source: str = "proxy") -> Optional[int]:
    """Guarda un intercambio y avisa a los clientes. None si ya estaba guardado."""
    # Hash ÚNICO por captura: firma de contenido + nonce. Se guarda TODO, aunque se
    # repita; el nonce es el `capture_id` del addon, así que un reintento de la
    # MISMA captura sí choca y no se guarda dos veces.
    content = hashlib.md5(
        f"{data['method']}{data['url']}{data.get('body','')}".encode()
    ).hexdigest()
    now = datetime.now().isoformat()
    headers = _headers(data.get("headers"))
    resp_headers = _headers(data.get("response_headers"))
    mime = _mime(resp_headers)
    kind = data.get("request_type", "http")
    rid = await _insert(project, (
        data["method"], data["url"], json.dumps(headers), data.get("body"),
        data.get("response_status"), json.dumps(resp_headers) if resp_headers else None,
        data.get("response_body"), now, kind, 1 if in_scope else 0,
        f"{content}-{data.get('capture_id') or uuid.uuid4().hex}",
        source, data.get("duration_ms"), data.get("response_size"), mime))
    if rid is None:
        return None
    # El tráfico ajeno al scope no puede fijar variables de sesión.
    if in_scope or source != "proxy":
        await session_vars.learn(project, data)
    if project == state.get_current_project():
        await state.broadcast({"type": "new_request", "data": {
            "id": rid, "method": data["method"], "url": data["url"],
            "response_status": data.get("response_status"), "request_type": kind,
            "saved": False, "in_scope": in_scope, "timestamp": now, "source": source}})
    return rid
