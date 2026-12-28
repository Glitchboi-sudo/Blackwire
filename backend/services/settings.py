#!/usr/bin/env python3
"""Ajustes sueltos de un proyecto (clave → JSON), guardados en su base de datos."""

import json
from typing import Any, Dict, Optional, Tuple

import aiosqlite

from config import get_project_db


# Se consultan en cada envío: en memoria, como JSON para no compartir objetos.
_cache: Dict[Tuple[str, str], Optional[str]] = {}


def invalidate(project: Optional[str] = None) -> None:
    for entry in [k for k in _cache if project in (None, k[0])]:
        del _cache[entry]


async def get(project: str, key: str, default: Any = None) -> Any:
    entry = (project, key)
    if entry not in _cache:
        _cache[entry] = await _read(project, key)
    return default if _cache[entry] is None else json.loads(_cache[entry])


async def _read(project: str, key: str) -> Optional[str]:
    async with aiosqlite.connect(get_project_db(project)) as db:
        cursor = await db.execute(
            "SELECT value FROM project_settings WHERE key = ?", (key,))
        row = await cursor.fetchone()
    return row[0] if row else None


async def put(project: str, key: str, value: Any) -> None:
    async with aiosqlite.connect(get_project_db(project)) as db:
        await db.execute(
            "INSERT INTO project_settings (key, value) VALUES (?, ?) "
            "ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            (key, json.dumps(value)))
        await db.commit()
    _cache[project, key] = json.dumps(value)
