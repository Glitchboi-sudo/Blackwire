#!/usr/bin/env python3
"""
Hallazgos: exportación a Markdown y JSON.

El JSON es un formato estable (`blackwire-findings`, versión 1) pensado para que
cualquier generador de reportes lo consuma. Ambos ocultan las credenciales salvo que
se pida lo contrario.
"""

import json
import re
from datetime import datetime
from typing import Any, List, Optional

from utils.headers import to_pairs

SEVERITIES = ("critical", "high", "medium", "low", "info")
STATUSES = ("open", "confirmed", "fixed", "accepted", "false_positive")
FIELDS = ("title", "severity", "status", "target", "cvss", "cwe", "description",
          "steps", "impact", "remediation")
EVIDENCE = ("id", "request_id", "note", "method", "url", "headers", "body",
            "response_status", "response_headers", "response_body", "created_at")

HIDDEN = "[REDACTED]"
MAX_BODY = 4000

_SECRET_HEADERS = re.compile(
    r"^(authorization|proxy-authorization|cookie|set-cookie|.*(token|secret|api-?key|"
    r"session|password).*)$", re.I)
_NAME = (r"[\w.\-]*(?:passw(?:or)?d|passwd|pwd|secret|token|api_?key|apikey|"
         r"session_?id|authorization)[\w.\-]*")
_JSON_SECRET = re.compile(rf'("{_NAME}"\s*:\s*)("(?:[^"\\]|\\.)*"|-?\d+)', re.I)
_FORM_SECRET = re.compile(rf"((?:^|[?&\s;]){_NAME}=)[^&\s;\"'<>]+", re.I)
_JWT = re.compile(r"\beyJ[\w-]{5,}\.[\w-]{5,}\.[\w-]*")


def redact(text: Optional[str]) -> Optional[str]:
    """Oculta valores de campos con nombre de credencial y tokens JWT."""
    if not text:
        return text
    text = _JSON_SECRET.sub(rf'\1"{HIDDEN}"', text)
    text = _FORM_SECRET.sub(rf"\1{HIDDEN}", text)
    return _JWT.sub(HIDDEN, text)


def _redact_headers(headers: Any) -> list:
    return [(k, HIDDEN if _SECRET_HEADERS.match(k) else redact(v))
            for k, v in to_pairs(headers)]


def redacted(finding: dict) -> dict:
    """Copia sin credenciales, también en los textos que escribió el usuario."""
    out = {k: redact(v) if isinstance(v, str) else v for k, v in finding.items()}
    out["evidence"] = [{
        **e, "note": redact(e["note"]), "url": redact(e["url"]),
        "headers": _redact_headers(e["headers"]), "body": redact(e["body"]),
        "response_headers": _redact_headers(e["response_headers"]),
        "response_body": redact(e["response_body"]),
    } for e in finding["evidence"]]
    return out


def to_json(findings: List[dict], project: str, hide: bool) -> str:
    def headers(pairs: Any) -> list:
        return [{"name": k, "value": v} for k, v in to_pairs(pairs)]

    rows = []
    for f in findings:
        evidence = [{
            "note": e["note"],
            "request": {"method": e["method"], "url": e["url"],
                        "headers": headers(e["headers"]), "body": e["body"]},
            "response": None if e["response_status"] is None else {
                "status": e["response_status"], "headers": headers(e["response_headers"]),
                "body": e["response_body"]},
            "captured_at": e["created_at"],
        } for e in f["evidence"]]
        rows.append({**{k: f[k] for k in FIELDS}, "id": f["id"],
                     "created_at": f["created_at"], "updated_at": f["updated_at"],
                     "evidence": evidence})
    return json.dumps({
        "format": "blackwire-findings", "version": 1, "project": project,
        "exported_at": datetime.now().isoformat(), "redacted": hide, "findings": rows,
    }, indent=2, ensure_ascii=False)


def _fence(text: str, language: str = "http") -> str:
    """Bloque de código que el propio contenido no puede cerrar."""
    longest = max((len(run) for run in re.findall(r"`+", text)), default=0)
    mark = "`" * max(3, longest + 1)
    return f"{mark}{language}\n{text}\n{mark}"


def _line(text: Any) -> str:
    return " ".join(str(text or "").split())


def _message(start: str, headers: Any, body: Optional[str]) -> str:
    lines = [start, *(f"{k}: {v}" for k, v in to_pairs(headers))]
    body = body or ""
    if len(body) > MAX_BODY:
        body = f"{body[:MAX_BODY]}\n[… {len(body) - MAX_BODY} more characters]"
    return "\n".join(lines) + (f"\n\n{body}" if body else "")


def to_markdown(findings: List[dict], project: str, hide: bool) -> str:
    out = [f"# Findings: {_line(project)}", "",
           f"Exported {datetime.now():%Y-%m-%d %H:%M}. "
           + ("Known credential fields are redacted; review before sharing."
              if hide else "**Contains live credentials.**"), "",
           "| # | Severity | Finding | Status |", "|---|---|---|---|"]
    for n, f in enumerate(findings, 1):
        title = _line(f["title"]).replace("|", "\\|")
        out.append(f"| {n} | {f['severity'].title()} | {title} | {_label(f['status'])} |")
    for n, f in enumerate(findings, 1):
        out += ["", f"## {n}. {_line(f['title'])}", "",
                f"- **Severity:** {f['severity'].title()}",
                f"- **Status:** {_label(f['status'])}"]
        out += [f"- **{name}:** {_line(f[key])}" for name, key in
                (("Target", "target"), ("CVSS", "cvss"), ("CWE", "cwe")) if f[key]]
        for name, key in (("Description", "description"), ("Steps to reproduce", "steps"),
                          ("Impact", "impact"), ("Remediation", "remediation")):
            if f[key]:
                out += ["", f"### {name}", "", f[key].strip()]
        total = len(f["evidence"])
        for i, e in enumerate(f["evidence"], 1):
            step = f": step {i} of {total}" if total > 1 else ""
            out += ["", f"### Evidence{step}", ""]
            if e["note"]:
                out += [e["note"].strip(), ""]
            out += [_fence(_message(f"{e['method']} {e['url']}", e["headers"], e["body"]))]
            if e["response_status"] is not None:
                out += ["", _fence(_message(f"HTTP {e['response_status']}",
                                            e["response_headers"], e["response_body"]))]
    return "\n".join(out) + "\n"


def _label(status: str) -> str:
    return status.replace("_", " ").capitalize()

