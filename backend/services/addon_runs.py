"""Pruebas y acciones de los addons, cada una en un proceso aparte.

Una acción es una tarea: la app consulta su estado y puede detenerla. El proceso
(utils/addon_runner.py) pide por su salida lo que necesita de Blackwire, y aquí se
decide si se le da: leer el historial, enviar un request, guardar un aviso…
"""

import asyncio
import json
import sys
import time
import uuid
from collections import deque
from typing import Any, Dict, List, Optional
from urllib.parse import urlsplit

import aiosqlite
from fastapi import HTTPException

from config import BACKEND_DIR, get_project_db
from services import capture, issues, sender, settings, state
from services.addon_send import setting
from utils.addons import Source
from utils.extension_config import effective_config
from utils.headers import to_dict
from utils.scope import match_scope

TIMEOUT = 20.0           # de lo que no se declara `long`
MAX_LINE = 64 * 1024 * 1024
MAX_BODY = 5 * 1024 * 1024
MAX_LOGS = 500
MAX_RUNNING = 6
KEPT = 30                # tareas terminadas que se recuerdan

_COLUMNS = ("id", "method", "url", "headers", "body", "response_status",
            "response_headers", "response_body")


def _row(row: tuple) -> dict:
    data = dict(zip(_COLUMNS, row))
    for key in ("headers", "response_headers"):
        data[key] = json.loads(data[key] or "{}")
    for key in ("body", "response_body"):
        data[key] = (data[key] or "")[:MAX_BODY]
    return data


async def _requests(project: str, where: str, params: tuple, limit: int = 1,
                    order: str = "DESC") -> List[dict]:
    async with aiosqlite.connect(get_project_db(project)) as db:
        cursor = await db.execute(
            f"SELECT {', '.join(_COLUMNS)} FROM requests WHERE {where}"
            f" AND request_type != 'websocket' ORDER BY id {order} LIMIT ?",
            (*params, limit))
        return [_row(r) for r in await cursor.fetchall()]


async def _request(project: str, rid: Any) -> dict:
    """El request `rid`, o el último si no se indica."""
    found = await _requests(project, "id = ?" if rid else "1", (rid,) if rid else ())
    if not found:
        raise HTTPException(status_code=404, detail=f"Request {rid} not found" if rid
                            else "The history is empty")
    return found[0]


class Refused(Exception):
    """Algo que el addon pidió y no se le da; le llega como un error normal."""


class Job:
    def __init__(self, project: str, meta: dict, label: str, long: bool):
        self.id = uuid.uuid4().hex[:12]
        self.project, self.addon, self.title = project, meta["name"], meta["title"]
        self.label, self.long = label, long
        self.state = "running"      # running | done | failed | cancelled
        self.logs: deque = deque(maxlen=MAX_LOGS)
        self.progress: Optional[dict] = None
        self.out: dict = {}
        self.host = ""              # del request elegido
        self.process: Optional[asyncio.subprocess.Process] = None
        self.task: Optional[asyncio.Task] = None
        self.finished = asyncio.Event()

    def view(self) -> dict:
        return {"id": self.id, "addon": self.addon, "title": self.title,
                "label": self.label, "state": self.state, "progress": self.progress,
                "logs": list(self.logs), "result": self.out.get("result"),
                "error": self.out.get("error")}

    # --- Lo que un addon puede pedir ---

    def _allowed(self, url: str) -> bool:
        """Sin reglas de scope, solo el host del request elegido."""
        if state.scope_rules:
            return match_scope(url, state.scope_rules)
        return bool(self.host) and urlsplit(url).hostname == self.host

    def _same_project(self) -> None:
        # El scope y las variables son los del proyecto activo.
        if state.get_current_project() != self.project:
            raise Refused("the project changed")

    async def op_allowed(self, url: str) -> bool:
        self._same_project()
        return self._allowed(url)

    async def op_send(self, request: dict, follow: bool = False,
                      record: bool = True) -> dict:
        self._same_project()
        if not self._allowed(str(request.get("url") or "")):
            raise Refused(f"out of scope: {request.get('url')}")
        sent = await sender.send(
            request.get("method") or "GET", request["url"], request.get("headers"),
            request.get("body"), follow=follow, source="addon", record=record)
        resp = sent.response
        return {"status": resp.status_code, "headers": to_dict(resp.headers.multi_items()),
                "body": resp.text[:MAX_BODY], "size": len(resp.content),
                "url": str(resp.url), "ms": round(sent.elapsed * 1000, 1),
                "request_id": sent.request_id}

    async def op_save(self, exchange: dict) -> Optional[int]:
        """Guarda en el historial algo que el addon envió por su cuenta."""
        self._same_project()
        return await capture.store(
            self.project, exchange, match_scope(exchange["url"], state.scope_rules), "addon")

    async def op_history(self, after: int = 0, limit: int = 100, search: str = "",
                         in_scope: bool = True) -> List[dict]:
        where, params = ["id > ?"], [after]
        if in_scope:
            where.append("in_scope = 1")
        if search:
            where.append("(instr(url, ?) OR instr(COALESCE(headers, ''), ?)"
                         " OR instr(COALESCE(body, ''), ?))")
            params += [search] * 3
        return await _requests(self.project, " AND ".join(where), tuple(params),
                               max(1, min(int(limit), 200)), "ASC")

    async def op_last_id(self) -> int:
        async with aiosqlite.connect(get_project_db(self.project)) as db:
            cursor = await db.execute("SELECT COALESCE(MAX(id), 0) FROM requests")
            return (await cursor.fetchone())[0]

    async def op_issue(self, **data) -> int:
        return await issues.add(self.project, self.addon, data)

    async def op_get(self, name: str, default: Any = None) -> Any:
        return await settings.get(self.project, setting(self.addon, name), default)

    async def op_set(self, name: str, value: Any) -> None:
        await settings.put(self.project, setting(self.addon, name), value)

    # --- Proceso ---

    async def run(self, job: dict) -> None:
        self.host = urlsplit((job.get("first") or {}).get("url") or "").hostname or ""
        try:
            limit = None if self.long else TIMEOUT
            await asyncio.wait_for(self._talk(job), limit)
        except asyncio.TimeoutError:
            self.out = {"error": f"it did not finish in {TIMEOUT:.0f} s"}
        except asyncio.CancelledError:
            self.state = "cancelled"
        except Exception as e:
            self.out = {"error": f"{type(e).__name__}: {e}"}
        finally:
            if self.process and self.process.returncode is None:
                self.process.kill()
            if self.state == "running":
                self.state = "failed" if self.out.get("error") else "done"
            self.finished.set()

    async def _talk(self, job: dict) -> None:
        self.process = process = await asyncio.create_subprocess_exec(
            sys.executable, "-B", str(BACKEND_DIR / "utils" / "addon_runner.py"),
            cwd=BACKEND_DIR, limit=MAX_LINE, stdin=asyncio.subprocess.PIPE,
            stdout=asyncio.subprocess.PIPE, stderr=asyncio.subprocess.PIPE)
        errors = asyncio.create_task(process.stderr.read())
        calls: set = set()
        lock = asyncio.Lock()

        async def write(data: dict) -> None:
            async with lock:
                process.stdin.write(json.dumps(data).encode() + b"\n")
                await process.stdin.drain()

        async def answer(call: dict) -> None:
            try:
                operation = getattr(self, f"op_{call['op']}", None)
                if not operation:
                    raise Refused(f"unknown operation: {call['op']}")
                reply = {"value": await operation(**call["args"])}
            except Exception as e:
                reply = {"error": str(e) or type(e).__name__}
            try:
                await write({"id": call["id"], **reply})
            except (ConnectionError, RuntimeError):
                pass  # el proceso ya terminó

        try:
            await write(job)
            while line := await process.stdout.readline():
                message = json.loads(line)
                kind = message.pop("t")
                if kind == "log":
                    self.logs.append({"ts": time.time(), **message})
                elif kind == "progress":
                    self.progress = message
                elif kind == "call":
                    task = asyncio.create_task(answer(message))
                    calls.add(task)
                    task.add_done_callback(calls.discard)
                elif kind == "end":
                    self.out = message
                    return
        finally:
            for task in list(calls):
                task.cancel()
            if process.returncode is None and not self.out:
                process.kill()
        await process.wait()
        text = (await errors).decode("utf-8", "replace")[-4000:].strip()
        self.out = {"error": text or "it crashed"}


def _job(source: Source, meta: dict, **extra) -> dict:
    return {"id": source.id, "main": str(source.main),
            "folder": str(source.folder) if source.folder else None, "action": "",
            "config": effective_config(meta, state.extensions_config.get(meta["name"])),
            **extra}


async def test(source: Source, meta: dict, rid: Any) -> dict:
    """Pasa un request por los hooks del proxy sin enviar nada, y espera el resultado."""
    project = state.get_current_project()
    request = await _request(project, rid)
    job = Job(project, meta, "test", False)
    await job.run(_job(source, meta, request=request))
    out = {"timings": {}, "error": None, **job.out, "request_id": request["id"]}
    return {**out, "logs": [{k: v for k, v in x.items() if k != "ts"} for x in job.logs]}


async def _input(project: str, scope: str, data: dict) -> Any:
    """Lo que recibe la acción según su `scope`."""
    if scope == "project":
        return None
    if scope == "finding":
        from routes.findings import load_finding
        return await load_finding(data.get("finding_id"))
    if scope == "requests":
        ids = data.get("request_ids") or [data.get("request_id")]
        return [await _request(project, rid) for rid in ids[:200]]
    return await _request(project, data.get("request_id"))


async def start(source: Source, meta: dict, data: dict) -> dict:
    """Lanza una acción y devuelve su tarea."""
    project = state.get_current_project()
    name = str(data.get("action") or "")
    declared = next((a for a in meta["actions"] if a["id"] == name), None)
    if not declared:
        raise HTTPException(status_code=404, detail="Action not found")
    jobs: Dict[str, Job] = state.addon_jobs
    running = [j for j in jobs.values() if j.state == "running"]
    if len(running) >= MAX_RUNNING:
        raise HTTPException(status_code=409, detail="Too many addon tasks are running")
    if declared["long"] and any(j.addon == meta["name"] and j.label == name for j in running):
        raise HTTPException(status_code=409, detail="It is already running")
    subject = await _input(project, declared["scope"], data)
    first = subject[0] if isinstance(subject, list) else subject
    if declared["scope"] == "finding":
        first = (first["evidence"] or [None])[0]
    job = Job(project, meta, name, bool(declared["long"]))
    jobs[job.id] = job
    for old in [j.id for j in jobs.values() if j.state != "running"][:-KEPT]:
        del jobs[old]
    job.task = asyncio.create_task(job.run(_job(
        source, meta, action=name, request=subject, first=first,
        item=data.get("item"), output=data.get("output"))))
    return job.view()


def find(job: str) -> Job:
    found = state.addon_jobs.get(job)
    if not found:
        raise HTTPException(status_code=404, detail="Task not found")
    return found


async def cancel(job: str) -> dict:
    found = find(job)
    if found.state == "running" and found.task:
        found.task.cancel()
        await found.finished.wait()
    return found.view()


def stop_all() -> None:
    for job in state.addon_jobs.values():
        if job.process and job.process.returncode is None:
            job.process.kill()
