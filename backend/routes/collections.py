#!/usr/bin/env python3
"""
Router de Collections: grupos de requests con extracción de variables y ejecución
secuencial con sustitución de placeholders {{var}}.

Depende solo de `get_db` (inyectado desde main.py).
"""

import json
from datetime import datetime

from fastapi import APIRouter, Body, HTTPException

from schemas import CollectionCreate, CollectionItemCreate, CollectionItemExecute
from services import importers, sender, session_vars, state
from utils.headers import to_dict, to_pairs

router = APIRouter()

get_db_func = None


def init_collections_routes(get_db):
    global get_db_func
    get_db_func = get_db


def resolve_jsonpath(data, path):
    """Resolver de path dot-notation: $.key.subkey.0.field"""
    if not path.startswith('$.'):
        return None
    keys = path[2:].split('.')
    current = data
    for key in keys:
        if isinstance(current, dict):
            current = current.get(key)
        elif isinstance(current, list):
            try:
                current = current[int(key)]
            except (ValueError, IndexError):
                return None
        else:
            return None
        if current is None:
            return None
    return current


def substitute_variables(text, variables):
    """Reemplaza placeholders {{varname}} por sus valores."""
    if not text:
        return text
    for name, value in variables.items():
        text = text.replace('{{' + name + '}}', str(value))
    return text


@router.get("/api/collections")
async def list_collections():
    async with await get_db_func() as db:
        cursor = await db.execute(
            "SELECT id, name, description, created_at FROM collections ORDER BY id DESC")
        rows = await cursor.fetchall()
        result = []
        for r in rows:
            cnt = await db.execute(
                "SELECT COUNT(*) FROM collection_items WHERE collection_id = ?", (r[0],))
            count = (await cnt.fetchone())[0]
            result.append({"id": r[0], "name": r[1], "description": r[2],
                           "created_at": r[3], "item_count": count})
        return result


@router.post("/api/collections")
async def create_collection(data: CollectionCreate):
    async with await get_db_func() as db:
        await db.execute(
            "INSERT INTO collections (name, description, created_at) VALUES (?,?,?)",
            (data.name, data.description, datetime.now().isoformat()))
        await db.commit()
        cursor = await db.execute("SELECT last_insert_rowid()")
        cid = (await cursor.fetchone())[0]
        return {"status": "created", "id": cid}


@router.put("/api/collections/{cid}")
async def update_collection(cid: int, data: dict = Body(...)):
    async with await get_db_func() as db:
        fields, params = [], []
        if "name" in data:
            fields.append("name = ?"); params.append(data["name"])
        if "description" in data:
            fields.append("description = ?"); params.append(data["description"])
        if fields:
            params.append(cid)
            await db.execute(f"UPDATE collections SET {', '.join(fields)} WHERE id = ?", params)
            await db.commit()
        return {"status": "updated"}


@router.delete("/api/collections/{cid}")
async def delete_collection(cid: int):
    async with await get_db_func() as db:
        await db.execute("DELETE FROM collection_items WHERE collection_id = ?", (cid,))
        await db.execute("DELETE FROM collections WHERE id = ?", (cid,))
        await db.commit()
        return {"status": "deleted"}


async def _store_import(name: str, found: importers.Imported) -> dict:
    now = datetime.now().isoformat()
    async with await get_db_func() as db:
        cursor = await db.execute(
            "INSERT INTO collections (name, description, created_at) VALUES (?,?,?)",
            (name or found.name, f"{found.format} import", now))
        cid = cursor.lastrowid
        await db.executemany(
            """INSERT INTO collection_items (collection_id, position, method, url,
               headers, body, var_extracts, created_at, name)
               VALUES (?,?,?,?,?,?,'[]',?,?)""",
            [(cid, n, i["method"], i["url"], json.dumps(i["headers"]), i["body"], now,
              i["name"]) for n, i in enumerate(found.items, 1)])
        await db.commit()
    known = await session_vars.values(state.get_current_project())
    return {"id": cid, "name": name or found.name, "format": found.format,
            "items": len(found.items), "truncated": found.truncated,
            "variables": [v for v in importers.placeholders(found.items)
                          if v not in known]}


@router.post("/api/collections/import")
async def import_collection(data: dict = Body(...)):
    """Crea una colección desde OpenAPI/Swagger, Postman o introspección GraphQL."""
    try:
        found = importers.load(data.get("content") or "", data.get("base_url") or "")
    except ValueError as e:
        raise HTTPException(status_code=400, detail=str(e))
    return await _store_import((data.get("name") or "").strip(), found)


@router.post("/api/collections/import-graphql")
async def import_graphql(data: dict = Body(...)):
    """Pide el esquema a un endpoint GraphQL y crea una colección con él."""
    url = data.get("url") or ""
    headers = [h for h in to_pairs(data.get("headers"))
               if h[0].lower() not in ("content-type", "content-length")]
    try:
        sent = await sender.send(
            "POST", url, [*headers, ("Content-Type", "application/json")],
            json.dumps({"query": importers.INTROSPECTION}), source="collection")
    except Exception as e:
        raise HTTPException(status_code=502, detail=str(e) or type(e).__name__)
    try:
        found = importers.load(sent.response.text, url, headers)
    except ValueError as e:
        status = sent.response.status_code
        raise HTTPException(
            status_code=400, detail=f"No schema in the answer (HTTP {status}): {e}")
    return await _store_import((data.get("name") or "").strip(), found)


@router.get("/api/collections/{cid}/items")
async def get_collection_items(cid: int):
    async with await get_db_func() as db:
        cursor = await db.execute(
            """SELECT id, collection_id, position, method, url, headers, body, var_extracts, created_at, name
               FROM collection_items WHERE collection_id = ? ORDER BY position ASC""", (cid,))
        rows = await cursor.fetchall()
        return [{"id": r[0], "collection_id": r[1], "position": r[2], "method": r[3],
                 "url": r[4], "headers": json.loads(r[5]), "body": r[6],
                 "var_extracts": json.loads(r[7]), "created_at": r[8],
                 "name": r[9] or ""} for r in rows]


@router.post("/api/collections/{cid}/items")
async def add_collection_item(cid: int, data: CollectionItemCreate):
    async with await get_db_func() as db:
        if data.position is None:
            cursor = await db.execute(
                "SELECT COALESCE(MAX(position), 0) + 1 FROM collection_items WHERE collection_id = ?", (cid,))
            data.position = (await cursor.fetchone())[0]
        await db.execute(
            """INSERT INTO collection_items (collection_id, position, method, url, headers, body, var_extracts, created_at, name)
               VALUES (?,?,?,?,?,?,?,?,?)""",
            (cid, data.position, data.method, data.url, json.dumps(data.headers),
             data.body, json.dumps(data.var_extracts), datetime.now().isoformat(), data.name))
        await db.commit()
        return {"status": "created"}


@router.put("/api/collections/{cid}/items/{iid}")
async def update_collection_item(cid: int, iid: int, data: dict = Body(...)):
    async with await get_db_func() as db:
        fields, params = [], []
        for key in ["method", "url", "body", "name"]:
            if key in data:
                fields.append(f"{key} = ?"); params.append(data[key])
        if "headers" in data:
            fields.append("headers = ?"); params.append(json.dumps(data["headers"]))
        if "var_extracts" in data:
            fields.append("var_extracts = ?"); params.append(json.dumps(data["var_extracts"]))
        if "position" in data:
            fields.append("position = ?"); params.append(data["position"])
        if fields:
            params.append(iid)
            await db.execute(f"UPDATE collection_items SET {', '.join(fields)} WHERE id = ?", params)
            await db.commit()
        return {"status": "updated"}


@router.delete("/api/collections/{cid}/items/{iid}")
async def delete_collection_item(cid: int, iid: int):
    async with await get_db_func() as db:
        await db.execute("DELETE FROM collection_items WHERE id = ?", (iid,))
        await db.commit()
        return {"status": "deleted"}


@router.post("/api/collections/{cid}/items/{iid}/execute")
async def execute_collection_item(cid: int, iid: int, data: CollectionItemExecute):
    async with await get_db_func() as db:
        cursor = await db.execute(
            """SELECT method, url, headers, body, var_extracts
               FROM collection_items WHERE id = ? AND collection_id = ?""", (iid, cid))
        row = await cursor.fetchone()
        if not row:
            raise HTTPException(status_code=404, detail="Item not found")

    method = substitute_variables(row[0], data.variables)
    url = substitute_variables(row[1], data.variables)
    headers = json.loads(row[2])
    headers = session_vars.substitute(headers, data.variables)
    body = substitute_variables(row[3], data.variables)
    var_extracts = json.loads(row[4])

    try:
        resp, elapsed, rid = await sender.send(
            method, url, headers, body, source="collection")

        extracted = {}
        resp_body_text = resp.text
        for ve in var_extracts:
            vname = ve.get("name")
            source = ve.get("source", "body")
            path = ve.get("path", "")
            if not vname or not path:
                continue
            if source == "body":
                try:
                    parsed = json.loads(resp_body_text)
                    val = resolve_jsonpath(parsed, path)
                    if val is not None:
                        extracted[vname] = val
                except json.JSONDecodeError:
                    pass
            elif source == "header":
                extracted[vname] = resp.headers.get(path, "")

        return {
            "status_code": resp.status_code,
            "headers": to_dict(resp.headers.multi_items()),
            "request_id": rid,
            "body": resp_body_text,
            "elapsed": elapsed,
            "size": len(resp.content),
            "extracted_variables": extracted
        }
    except Exception as e:
        return {"error": str(e)}
