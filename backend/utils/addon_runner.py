"""Ejecuta un addon sobre requests guardados, en un proceso aparte.

Lo lanza `services/addon_runs.py`: así un addon que se cuelga o falla no afecta al
backend, y siempre se ejecuta el código que hay en disco. Habla con él por líneas JSON:
recibe el trabajo y las respuestas por la entrada, y envía por la salida el registro, el
progreso, lo que pide y el resultado.
"""

import asyncio
import json
import logging
import os
import sys
import threading
import time
from pathlib import Path
from urllib.parse import urlsplit

sys.path.insert(0, str(Path(__file__).resolve().parent.parent))

from mitmproxy import connection, http  # noqa: E402

from utils import addons  # noqa: E402
from utils.addon_host import own_traceback  # noqa: E402
from utils.headers import to_dict, to_pairs  # noqa: E402

_out = None
_out_lock = threading.Lock()


def emit(kind: str, **data) -> None:
    with _out_lock:
        _out.write(json.dumps({"t": kind, **data}) + "\n")
        _out.flush()


class BlackwireError(Exception):
    """Blackwire no hizo lo que se le pidió."""


class Bridge:
    """`bw`: lo que un addon puede pedir a Blackwire desde `on_action`."""

    def __init__(self, job: dict):
        self.item = job.get("item")      # fila elegida, si la acción lleva `each`
        self.output = job.get("output")  # salida del programa, tras un `run`
        self._waiting: dict = {}
        self._next = 0

    async def _call(self, op: str, **args):
        self._next += 1
        call = self._next
        self._waiting[call] = asyncio.get_running_loop().create_future()
        emit("call", id=call, op=op, args=args)
        return await self._waiting[call]

    def _answer(self, reply: dict) -> None:
        waiting = self._waiting.pop(reply["id"], None)
        if not waiting or waiting.done():
            return
        if "error" in reply:
            waiting.set_exception(BlackwireError(reply["error"]))
        else:
            waiting.set_result(reply["value"])

    @staticmethod
    def log(*parts) -> None:
        emit("log", level="INFO", text=" ".join(map(str, parts)))

    @staticmethod
    def progress(done: int = 0, total: int = 0, text: str = "") -> None:
        """`total` 0 = no se sabe cuánto falta."""
        emit("progress", done=done, total=total, text=text)

    async def send(self, request: dict, follow: bool = False, record: bool = True) -> dict:
        """Envía como las demás herramientas. Solo dentro del scope."""
        return await self._call("send", request=request, follow=follow, record=record)

    async def allowed(self, url: str) -> bool:
        """Si se le puede enviar algo a `url`: obligatorio antes de usar sockets propios."""
        return await self._call("allowed", url=url)

    async def save(self, exchange: dict):
        """Guarda en el historial un intercambio enviado por otros medios."""
        return await self._call("save", exchange=exchange)

    async def history(self, after: int = 0, search: str = "", in_scope: bool = True):
        """Recorre los requests con id mayor que `after`, del más antiguo al más nuevo."""
        while True:
            rows = await self._call("history", after=after, search=search,
                                    in_scope=in_scope)
            for row in rows:
                yield row
            if not rows:
                return
            after = rows[-1]["id"]

    async def last_id(self) -> int:
        return await self._call("last_id")

    async def issue(self, title: str, severity: str = "info", detail: str = "",
                    url: str = "", request_id=None, key=None):
        """Avisa en la página Issues. La misma `key` no se repite."""
        return await self._call("issue", title=title, severity=severity, detail=detail,
                                url=url, request_id=request_id, key=key)

    async def get(self, name: str, default=None):
        """Valor guardado por este addon en el proyecto."""
        return await self._call("get", name=name, default=default)

    async def set(self, name: str, value) -> None:
        await self._call("set", name=name, value=value)


def _headers(value) -> http.Headers:
    return http.Headers([(str(k).encode("utf-8", "surrogateescape"),
                          str(v).encode("utf-8", "surrogateescape"))
                         for k, v in to_pairs(value)])


def _message(message, headers, body) -> None:
    """Pone headers y body tal como se guardaron: el body ya está descomprimido."""
    message.headers = _headers(headers)
    message.headers.pop("content-encoding", None)
    message.raw_content = (body or "").encode("utf-8", "surrogateescape")


def build_flow(request: dict) -> http.HTTPFlow:
    url = urlsplit(request["url"])
    port = url.port or (443 if url.scheme == "https" else 80)
    flow = http.HTTPFlow(
        connection.Client(peername=("127.0.0.1", 0), sockname=("127.0.0.1", 0)),
        connection.Server(address=(url.hostname or "", port)))
    flow.request = http.Request.make(request["method"], request["url"])
    _message(flow.request, request["headers"], request["body"])
    if request["response_status"] is not None:
        flow.response = http.Response.make(request["response_status"])
        _message(flow.response, request["response_headers"], request["response_body"])
    return flow


def _text(message, first: str) -> str:
    lines = [first, *(f"{k}: {v}" for k, v in message.headers.items(multi=True))]
    body = message.get_text(strict=False) or ""
    return "\n".join(lines) + (f"\n\n{body}" if body else "")


def _request(flow) -> str:
    return _text(flow.request, f"{flow.request.method} {flow.request.url}")


def _response(flow) -> str:
    return _text(flow.response, f"HTTP {flow.response.status_code}") if flow.response else ""


async def _test(ext, job: dict, out: dict) -> None:
    flow = build_flow(job["request"])
    out["before"] = {"request": _request(flow), "response": _response(flow)}
    for hook in ("on_load", "on_request", "on_response"):
        fn = getattr(ext, hook, None)
        if not fn or (hook == "on_response" and not flow.response):
            continue
        args = () if hook == "on_load" else (flow,)
        start = time.perf_counter()
        await addons.call(fn, *args, job["config"], {})
        out["timings"][hook] = round((time.perf_counter() - start) * 1000, 2)
        out["after"] = {"request": _request(flow), "response": _response(flow)}


def _result(value) -> dict:
    """Lo que devuelve `on_action`: texto, o un diccionario con `title` y uno de `text`,
    `request` (se abre en el Repeater) o `run` (un programa del equipo)."""
    if value is None:
        return {"text": ""}
    if not isinstance(value, dict):
        return {"text": str(value)}
    out = {"title": str(value.get("title") or "")}
    if value.get("request"):
        request = value["request"]
        out["request"] = {"method": str(request.get("method") or "GET"),
                          "url": str(request["url"]),
                          "headers": to_dict(request.get("headers")),
                          "body": str(request.get("body") or "")}
    elif value.get("run"):
        run = value["run"]
        out["run"] = {"command": [str(a) for a in run["command"]],
                      "files": {str(k): str(v) for k, v in (run.get("files") or {}).items()},
                      "then": str(run.get("then") or "")}
    else:
        out["text"] = str(value.get("text") or "")
        out["file"] = str(value.get("file") or "")  # nombre que se propone al guardar
    return out


async def _read_replies(bridge: Bridge) -> None:
    """Respuestas de Blackwire. Si se cierra la entrada, el backend ya no está."""
    loop = asyncio.get_running_loop()

    def read() -> None:
        for line in sys.stdin:
            loop.call_soon_threadsafe(bridge._answer, json.loads(line))
        os._exit(1)

    threading.Thread(target=read, daemon=True).start()


async def run(job: dict) -> dict:
    out: dict = {"timings": {}, "error": None}
    logging.getLogger().addHandler(addons.LogHandler(
        lambda _addon, level, text: emit("log", level=level, text=text)))
    folder = Path(job["folder"]) if job["folder"] else None
    source = addons.Source(job["id"], Path(job["main"]), folder)
    bridge = Bridge(job)
    await _read_replies(bridge)
    try:
        module = addons.load(source, bridge.log)
        if job["action"]:
            args = [job["action"], job["request"], job["config"]]
            if addons.wants_bw(module.on_action, 3):
                args.append(bridge)
            out["result"] = _result(await addons.call(module.on_action, *args))
        else:
            meta = addons.metadata(source, module)
            for ext in addons.instances(source, module, meta):
                await _test(ext, job, out)
    except Exception:
        out["error"] = own_traceback()
    return out


if __name__ == "__main__":
    # Lo que el addon escriba en la salida no debe mezclarse con los mensajes.
    _out = os.fdopen(os.dup(1), "w", encoding="utf-8")
    os.dup2(2, 1)
    emit("end", **asyncio.run(run(json.loads(sys.stdin.readline()))))
    os._exit(0)  # sin esperar a hilos que haya dejado el addon
