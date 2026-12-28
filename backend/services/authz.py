#!/usr/bin/env python3
"""
Prueba de autorización: repite una petición capturada como otros usuarios y sin
sesión, y compara cada respuesta con la original.
"""

import json
import re
from collections import Counter
from typing import Any, List, Optional

from services import sender
from utils.headers import to_dict, to_pairs

# Cabeceras que identifican al usuario original: ninguna debe llegar en la repetición.
CREDENTIALS = {"authorization", "proxy-authorization", "cookie", "x-api-key", "api-key",
               "x-auth-token", "x-access-token", "x-session-token", "x-csrf-token",
               "x-xsrf-token", "x-amz-security-token"}
FRAMING = {"content-length", "transfer-encoding", "if-none-match", "if-modified-since"}
SAFE_METHODS = {"GET", "HEAD", "OPTIONS"}
DENIED = {401, 403, 407}
SIMILAR = 0.9
MAX_TEXT = 200_000

ANONYMOUS = {"id": 0, "name": "anonymous", "headers": {}}


def headers_for(headers: Any, identity: dict) -> list:
    """Headers originales con las credenciales cambiadas por las de `identity`."""
    own = to_pairs(identity["headers"])
    drop = CREDENTIALS | FRAMING | {k.lower() for k, _ in own}
    return [(k, v) for k, v in to_pairs(headers) if k.lower() not in drop] + own


def similarity(a: Optional[str], b: Optional[str]) -> float:
    """Parecido (0–1) por palabras: barato y ajeno al orden."""
    x, y = (Counter(re.findall(r"\w+", (t or "")[:MAX_TEXT])) for t in (a, b))
    total = sum(x.values()) + sum(y.values())
    return 1.0 if not total else 2 * sum((x & y).values()) / total


def verdict(original: dict, status: int, location: Optional[str], alike: float) -> str:
    """`bypass` (misma respuesta), `blocked` o `review`."""
    if status in DENIED:
        return "blocked"
    before = original["response_status"]
    if 300 <= status < 400 and before < 300:
        login = re.search(r"log-?in|sign-?in|auth|sso", location or "", re.I)
        return "blocked" if login else "review"
    if status == before and alike >= SIMILAR:
        return "bypass"
    return "review"


async def test(original: dict, identities: List[dict], allow_unsafe: bool) -> dict:
    """Repite `original` con cada identidad."""
    status = original["response_status"]
    out = {"request_id": original["id"], "method": original["method"],
           "url": original["url"], "status": status,
           "size": len(original["response_body"] or ""), "results": []}
    if status is None or status >= 400:
        return {**out, "skipped": "the original request did not succeed"}
    if original["method"].upper() not in SAFE_METHODS and not allow_unsafe:
        return {**out, "skipped": "unsafe method"}
    for identity in identities:
        row = {"identity": identity["name"]}
        try:
            sent = await sender.send(
                original["method"], original["url"],
                headers_for(original["headers"], identity), original["body"],
                source="authz")
            resp = sent.response
            alike = similarity(original["response_body"], resp.text)
            row.update(status=resp.status_code, size=len(resp.text),
                       similarity=round(alike, 3), request_id=sent.request_id,
                       verdict=verdict(original, resp.status_code,
                                       resp.headers.get("location"), alike))
        except Exception as e:
            row.update(verdict="error", error=str(e) or type(e).__name__)
        out["results"].append(row)
    return out


def identity_row(r: tuple) -> dict:
    return {"id": r[0], "name": r[1], "headers": json.loads(r[2])}


def clean_headers(headers: Any) -> dict:
    return to_dict([(k.strip(), v.strip()) for k, v in to_pairs(headers) if k.strip()])
