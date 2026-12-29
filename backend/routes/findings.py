#!/usr/bin/env python3
"""
Router de hallazgos (con su evidencia) y de la prueba de autorización.

Depende solo de `get_db` (inyectado desde main.py).
"""

import json
from datetime import datetime
from typing import Optional

from fastapi import APIRouter, Body, HTTPException, Response

from services import authz, findings, state
from utils.headers import to_dict

router = APIRouter()

get_db_func = None


def init_findings_routes(get_db):
    global get_db_func
    get_db_func = get_db


def _checked(data: dict) -> dict:
    """Campos editables presentes en `data`, validados."""
    out = {k: str(data[k] or "").strip() for k in findings.FIELDS if k in data}
    for key, allowed in (("severity", findings.SEVERITIES), ("status", findings.STATUSES)):
        if key in out and out[key] not in allowed:
            raise HTTPException(
                status_code=400, detail=f"{key} must be one of: {', '.join(allowed)}")
    if "title" in out and not out["title"]:
        raise HTTPException(status_code=400, detail="title is required")
    return out


async def _exchange(db, rid: int) -> dict:
    cursor = await db.execute(
        "SELECT id, method, url, headers, body, response_status, response_headers,"
        " response_body FROM requests WHERE id = ?", (rid,))
    r = await cursor.fetchone()
    if not r:
        raise HTTPException(status_code=404, detail=f"Request {rid} not found")
    return {"id": r[0], "method": r[1], "url": r[2], "headers": json.loads(r[3] or "{}"),
            "body": r[4], "response_status": r[5],
            "response_headers": json.loads(r[6] or "{}"), "response_body": r[7]}


async def _add_evidence(db, fid: int, data: dict) -> int:
    """Copia, como último paso, un request del historial (`request_id`) o uno dado."""
    rid = data.get("request_id")
    row = await _exchange(db, rid) if rid else data
    if not row.get("method") or not row.get("url"):
        raise HTTPException(status_code=400, detail="evidence needs a request")
    cursor = await db.execute(
        "INSERT INTO finding_evidence (finding_id, request_id, note, method, url, headers,"
        " body, response_status, response_headers, response_body, created_at, position)"
        " VALUES (?,?,?,?,?,?,?,?,?,?,?, (SELECT COALESCE(MAX(position), 0) + 1"
        " FROM finding_evidence WHERE finding_id = ?))",
        (fid, rid, data.get("note") or "", row["method"], row["url"],
         json.dumps(to_dict(row.get("headers"))), row.get("body"),
         row.get("response_status"), json.dumps(to_dict(row.get("response_headers"))),
         row.get("response_body"), datetime.now().isoformat(), fid))
    return cursor.lastrowid


async def _load(db, fid: Optional[int] = None) -> list:
    """Hallazgos completos, del más grave al más leve."""
    columns = ("id", *findings.FIELDS, "created_at", "updated_at")
    where, params = ("WHERE id = ?", (fid,)) if fid else ("", ())
    cursor = await db.execute(
        f"SELECT {', '.join(columns)} FROM findings {where} ORDER BY id", params)
    rows = [{**dict(zip(columns, r)), "evidence": []} for r in await cursor.fetchall()]
    by_id = {r["id"]: r for r in rows}
    where = "WHERE finding_id = ?" if fid else ""
    cursor = await db.execute(
        f"SELECT finding_id, {', '.join(findings.EVIDENCE)} FROM finding_evidence {where}"
        " ORDER BY position, id", params)
    for owner, *values in await cursor.fetchall():
        item = dict(zip(findings.EVIDENCE, values))
        for key in ("headers", "response_headers"):
            item[key] = json.loads(item[key] or "{}")
        if owner in by_id:
            by_id[owner]["evidence"].append(item)
    rank = {s: i for i, s in enumerate(findings.SEVERITIES)}
    return sorted(rows, key=lambda r: rank.get(r["severity"], len(rank)))


async def _touch(db, fid: int) -> None:
    cursor = await db.execute("UPDATE findings SET updated_at = ? WHERE id = ?",
                              (datetime.now().isoformat(), fid))
    if not cursor.rowcount:
        raise HTTPException(status_code=404, detail="Finding not found")


@router.get("/api/findings")
async def list_findings():
    """Listado ligero, sin el contenido de la evidencia."""
    async with await get_db_func() as db:
        columns = ("id", "title", "severity", "status", "target", "updated_at")
        cursor = await db.execute(
            f"SELECT {', '.join(columns)}, (SELECT COUNT(*) FROM finding_evidence e"
            " WHERE e.finding_id = findings.id) FROM findings ORDER BY id")
        rows = [dict(zip((*columns, "evidence_count"), r)) for r in await cursor.fetchall()]
    rank = {s: i for i, s in enumerate(findings.SEVERITIES)}
    return sorted(rows, key=lambda r: rank.get(r["severity"], len(rank)))


@router.get("/api/findings/export")
async def export_findings(format: str = "md", redact: bool = True):
    if format not in ("md", "json"):
        raise HTTPException(status_code=400, detail="format must be md or json")
    async with await get_db_func() as db:
        rows = await _load(db)
    if redact:
        rows = [findings.redacted(r) for r in rows]
    project = state.get_current_project() or ""
    if format == "json":
        return Response(findings.to_json(rows, project, redact), media_type="application/json")
    return Response(findings.to_markdown(rows, project, redact),
                    media_type="text/markdown; charset=utf-8")


@router.get("/api/findings/{fid}")
async def get_finding(fid: int):
    return await load_finding(fid)


async def load_finding(fid: int) -> dict:
    async with await get_db_func() as db:
        rows = await _load(db, fid) if fid else []
    if not rows:
        raise HTTPException(status_code=404, detail="Finding not found")
    return rows[0]


@router.post("/api/findings")
async def create_finding(data: dict = Body(...)):
    """Crea un hallazgo; `evidence` lleva los requests que lo demuestran."""
    fields = _checked({"title": "", **data})
    now = datetime.now().isoformat()
    fields.update(created_at=now, updated_at=now)
    async with await get_db_func() as db:
        cursor = await db.execute(
            f"INSERT INTO findings ({', '.join(fields)})"
            f" VALUES ({', '.join('?' * len(fields))})", list(fields.values()))
        fid = cursor.lastrowid
        for item in data.get("evidence") or []:
            await _add_evidence(db, fid, item)
        await db.commit()
    return {"id": fid}


@router.put("/api/findings/{fid}")
async def update_finding(fid: int, data: dict = Body(...)):
    fields = _checked(data)
    async with await get_db_func() as db:
        await _touch(db, fid)
        if fields:
            await db.execute(
                f"UPDATE findings SET {', '.join(f'{k} = ?' for k in fields)} WHERE id = ?",
                [*fields.values(), fid])
        await db.commit()
    return {"status": "updated"}


@router.delete("/api/findings/{fid}")
async def delete_finding(fid: int):
    async with await get_db_func() as db:
        await db.execute("DELETE FROM finding_evidence WHERE finding_id = ?", (fid,))
        await db.execute("DELETE FROM findings WHERE id = ?", (fid,))
        await db.commit()
    return {"status": "deleted"}


@router.post("/api/findings/{fid}/evidence")
async def add_evidence(fid: int, data: dict = Body(...)):
    """Añade un paso, o varios en orden con `{"evidence": [...]}` (todos o ninguno)."""
    items = data["evidence"] if "evidence" in data else [data]
    if not isinstance(items, list) or not items:
        raise HTTPException(status_code=400, detail="evidence must be a non-empty list")
    async with await get_db_func() as db:
        await _touch(db, fid)
        ids = [await _add_evidence(db, fid, item) for item in items]
        await db.commit()
    return {"id": ids[0], "ids": ids}


# Antes que `/evidence/{eid}`, que si no capturaría "order".
@router.put("/api/findings/{fid}/evidence/order")
async def order_evidence(fid: int, data: dict = Body(...)):
    """Reordena los pasos; `ids` lleva toda la evidencia del hallazgo, una vez cada una."""
    ids = data.get("ids")
    async with await get_db_func() as db:
        await _touch(db, fid)
        cursor = await db.execute(
            "SELECT id FROM finding_evidence WHERE finding_id = ? ORDER BY id", (fid,))
        known = [r[0] for r in await cursor.fetchall()]
        if (not isinstance(ids, list) or not all(isinstance(i, int) for i in ids)
                or sorted(ids) != known):
            raise HTTPException(
                status_code=400, detail="ids must list every evidence of the finding once")
        await db.executemany("UPDATE finding_evidence SET position = ? WHERE id = ?",
                             list(enumerate(ids, 1)))
        await db.commit()
    return {"status": "updated"}


@router.put("/api/findings/{fid}/evidence/{eid}")
async def update_evidence(fid: int, eid: int, data: dict = Body(...)):
    async with await get_db_func() as db:
        await _touch(db, fid)
        await db.execute("UPDATE finding_evidence SET note = ? WHERE id = ? AND finding_id = ?",
                         (data.get("note") or "", eid, fid))
        await db.commit()
    return {"status": "updated"}


@router.delete("/api/findings/{fid}/evidence/{eid}")
async def delete_evidence(fid: int, eid: int):
    async with await get_db_func() as db:
        await _touch(db, fid)
        await db.execute("DELETE FROM finding_evidence WHERE id = ? AND finding_id = ?",
                         (eid, fid))
        await db.commit()
    return {"status": "deleted"}


# --- Prueba de autorización ---

async def _identities(db) -> list:
    cursor = await db.execute("SELECT id, name, headers FROM auth_identities ORDER BY id")
    return [authz.identity_row(r) for r in await cursor.fetchall()]


@router.get("/api/authz/identities")
async def list_identities():
    async with await get_db_func() as db:
        return await _identities(db)


@router.post("/api/authz/identities")
async def save_identity(data: dict = Body(...)):
    """Crea una identidad, o la sustituye si llega `id`."""
    name, headers = (data.get("name") or "").strip(), authz.clean_headers(data.get("headers"))
    if not name or not headers:
        raise HTTPException(status_code=400, detail="name and headers are required")
    async with await get_db_func() as db:
        if data.get("id"):
            await db.execute("UPDATE auth_identities SET name = ?, headers = ? WHERE id = ?",
                             (name, json.dumps(headers), data["id"]))
            fid = data["id"]
        else:
            cursor = await db.execute(
                "INSERT INTO auth_identities (name, headers, created_at) VALUES (?,?,?)",
                (name, json.dumps(headers), datetime.now().isoformat()))
            fid = cursor.lastrowid
        await db.commit()
    return {"id": fid}


@router.delete("/api/authz/identities/{iid}")
async def delete_identity(iid: int):
    async with await get_db_func() as db:
        await db.execute("DELETE FROM auth_identities WHERE id = ?", (iid,))
        await db.commit()
    return {"status": "deleted"}


@router.post("/api/authz/test")
async def test_authorization(data: dict = Body(...)):
    """Repite un request del historial con cada identidad y, salvo que se pida lo
    contrario, sin sesión. Los métodos con efectos exigen `allow_unsafe`."""
    async with await get_db_func() as db:
        original = await _exchange(db, data.get("request_id") or 0)
        identities = await _identities(db)
    if data.get("identities") is not None:
        identities = [i for i in identities if i["id"] in data["identities"]]
    if data.get("anonymous", True):
        identities.append(authz.ANONYMOUS)
    if not identities:
        raise HTTPException(status_code=400, detail="No identities to test")
    return await authz.test(original, identities, bool(data.get("allow_unsafe")))
