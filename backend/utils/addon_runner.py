"""Ejecuta un addon sobre un request guardado, en un proceso aparte.

Lo lanza `services/addon_runs.py`: así un addon que se cuelga o falla no afecta al
backend, y siempre se prueba el código que hay en disco. Lee un trabajo JSON de la
entrada estándar y escribe el resultado JSON en la salida.
"""

import asyncio
import json
import logging
import os
import sys
import time
from pathlib import Path
from urllib.parse import urlsplit

sys.path.insert(0, str(Path(__file__).resolve().parent.parent))

from mitmproxy import connection, http  # noqa: E402

from utils import addons  # noqa: E402
from utils.addon_host import own_traceback  # noqa: E402
from utils.headers import to_dict, to_pairs  # noqa: E402

MAX_LINES = 500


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
    """Lo que devuelve `on_action`: texto, o `{"text"}` / `{"request"}` con `title`."""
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
    else:
        out["text"] = str(value.get("text") or "")
    return out


async def run(job: dict) -> dict:
    out: dict = {"logs": [], "timings": {}, "error": None,
                 "request_id": job["request"]["id"]}

    def line(_addon, level, text):
        if len(out["logs"]) < MAX_LINES:
            out["logs"].append({"level": level, "text": text})

    logging.getLogger().addHandler(addons.LogHandler(line))
    folder = Path(job["folder"]) if job["folder"] else None
    source = addons.Source(job["id"], Path(job["main"]), folder)
    try:
        module = addons.load(source, lambda text: line(None, "INFO", text))
        if job["action"]:
            request = job["request"]
            value = await addons.call(module.on_action, job["action"], request, job["config"])
            out["result"] = _result(value)
        else:
            meta = addons.metadata(source, module)
            for ext in addons.instances(source, module, meta):
                await _test(ext, job, out)
    except Exception:
        out["error"] = own_traceback()
    return out


if __name__ == "__main__":
    # Lo que el addon escriba en la salida no debe mezclarse con el resultado.
    result = os.fdopen(os.dup(1), "w", encoding="utf-8")
    os.dup2(2, 1)
    json.dump(asyncio.run(run(json.load(sys.stdin))), result)
    result.flush()
    os._exit(0)  # sin esperar a hilos que haya dejado el addon
