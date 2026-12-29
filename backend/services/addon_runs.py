"""Pruebas y acciones de los addons sobre requests del historial.

Cada ejecución va en un proceso aparte y con límite de tiempo (utils/addon_runner.py).
"""

import asyncio
import json
import sys
from typing import Any

from fastapi import HTTPException

from config import BACKEND_DIR
from db import get_db
from services import state
from utils.addons import Source
from utils.extension_config import effective_config

TIMEOUT = 20.0
MAX_OUTPUT = 20 * 1024 * 1024


async def _request(rid: Any) -> dict:
    """El request `rid`, o el último si no se indica."""
    where = "id = ?1" if rid else "?1 IS NULL"
    async with await get_db() as db:
        cursor = await db.execute(
            "SELECT id, method, url, headers, body, response_status, response_headers,"
            f" response_body FROM requests WHERE ({where}) AND request_type != 'websocket'"
            " ORDER BY id DESC LIMIT 1", (rid or None,))
        row = await cursor.fetchone()
    if not row:
        raise HTTPException(status_code=404, detail=f"Request {rid} not found" if rid
                            else "The history is empty")
    return {"id": row[0], "method": row[1], "url": row[2],
            "headers": json.loads(row[3] or "{}"), "body": row[4] or "",
            "response_status": row[5], "response_headers": json.loads(row[6] or "{}"),
            "response_body": row[7] or ""}


async def _run(source: Source, meta: dict, action: str, rid: Any) -> dict:
    job = {"id": source.id, "main": str(source.main),
           "folder": str(source.folder) if source.folder else None, "action": action,
           "config": effective_config(meta, state.extensions_config.get(meta["name"])),
           "request": await _request(rid)}
    process = await asyncio.create_subprocess_exec(
        sys.executable, "-B", str(BACKEND_DIR / "utils" / "addon_runner.py"),
        cwd=BACKEND_DIR, stdin=asyncio.subprocess.PIPE, stdout=asyncio.subprocess.PIPE,
        stderr=asyncio.subprocess.PIPE)
    try:
        out, err = await asyncio.wait_for(
            process.communicate(json.dumps(job).encode()), TIMEOUT)
    except asyncio.TimeoutError:
        process.kill()
        await process.wait()
        return _failed(f"it did not finish in {TIMEOUT:.0f} s")
    if len(out) > MAX_OUTPUT:
        return _failed("the result is too large")
    try:
        return json.loads(out)
    except ValueError:
        return _failed(err.decode("utf-8", "replace")[-4000:].strip() or "it crashed")


def _failed(error: str) -> dict:
    return {"logs": [], "timings": {}, "error": error}


async def test(source: Source, meta: dict, rid: Any) -> dict:
    return await _run(source, meta, "", rid)


async def action(source: Source, meta: dict, name: str, rid: Any) -> dict:
    return await _run(source, meta, name, rid)
