"""Avisos que encuentran los addons, sin repetir, hasta que el usuario los revisa."""

from datetime import datetime
from typing import Any, List, Optional

import aiosqlite

from config import get_project_db
from services import state
from services.findings import SEVERITIES

STATUSES = ("new", "reported", "dismissed")
COLUMNS = ("id", "addon", "key", "title", "severity", "detail", "url", "request_id",
           "count", "status", "created_at", "updated_at")


async def add(project: str, addon: str, data: dict) -> int:
    """Guarda un aviso. Uno repetido (misma `key`) suma y conserva lo que decidiste."""
    title = str(data.get("title") or "")[:300]
    severity = data.get("severity") if data.get("severity") in SEVERITIES else "info"
    url = str(data.get("url") or "")[:4000]
    key = str(data.get("key") or f"{title}|{url}")[:1000]
    rid = data.get("request_id") if isinstance(data.get("request_id"), int) else None
    now = datetime.now().isoformat()
    async with aiosqlite.connect(get_project_db(project), timeout=30) as db:
        cursor = await db.execute(
            "INSERT INTO issues (addon, key, title, severity, detail, url, request_id,"
            " created_at, updated_at) VALUES (?,?,?,?,?,?,?,?,?)"
            " ON CONFLICT (addon, key) DO UPDATE SET count = count + 1,"
            " updated_at = excluded.updated_at, detail = excluded.detail"
            " RETURNING id, count",
            (addon, key, title, severity, str(data.get("detail") or "")[:20000], url,
             rid, now, now))
        issue, count = await cursor.fetchone()
        await db.commit()
    if count == 1:
        await state.broadcast({"type": "issue_new", "data": {"id": issue}})
    return issue


async def listing(project: str) -> List[dict]:
    async with aiosqlite.connect(get_project_db(project)) as db:
        cursor = await db.execute(f"SELECT {', '.join(COLUMNS)} FROM issues ORDER BY id")
        rows = [dict(zip(COLUMNS, r)) for r in await cursor.fetchall()]
    rank = {s: i for i, s in enumerate(SEVERITIES)}
    return sorted(rows, key=lambda r: rank[r["severity"]])


async def set_status(project: str, ids: List[Any], status: str) -> None:
    async with aiosqlite.connect(get_project_db(project), timeout=30) as db:
        await db.executemany("UPDATE issues SET status = ? WHERE id = ?",
                             [(status, i) for i in ids])
        await db.commit()


async def delete(project: str, ids: Optional[List[Any]]) -> None:
    """Sin `ids`, todos. Los addons podrán volver a avisar de lo mismo."""
    async with aiosqlite.connect(get_project_db(project), timeout=30) as db:
        if ids is None:
            await db.execute("DELETE FROM issues")
        else:
            await db.executemany("DELETE FROM issues WHERE id = ?", [(i,) for i in ids])
        await db.commit()
