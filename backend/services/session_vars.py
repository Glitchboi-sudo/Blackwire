#!/usr/bin/env python3
"""
Variables de sesión: las reglas de Session extraen valores del tráfico y las
herramientas (Repeater, Intruder, Collections, macros) los usan como `{{nombre}}`.

Los valores viven en memoria, separados por proyecto.
"""

import logging
import re
from typing import Any, Dict, List, Optional

import aiosqlite

from config import get_project_db

logger = logging.getLogger('blackwire')

# Límite de texto por mensaje: la regex corre en el hilo del servidor.
MAX_TEXT = 2 * 1024 * 1024

_values: Dict[str, Dict[str, str]] = {}
_rules: Dict[str, List[dict]] = {}


def invalidate(project: Optional[str] = None) -> None:
    """Olvida las reglas cargadas (tras editarlas o importar un proyecto)."""
    if project is None:
        _rules.clear()
    else:
        _rules.pop(project, None)


def forget(project: str) -> None:
    """Olvida todo lo del proyecto (al borrarlo)."""
    _rules.pop(project, None)
    _values.pop(project, None)


def values(project: Optional[str]) -> Dict[str, str]:
    return dict(_values.get(project or "", {}))


async def _load_rules(project: str) -> List[dict]:
    if project not in _rules:
        async with aiosqlite.connect(get_project_db(project)) as db:
            cursor = await db.execute(
                "SELECT when_stage, target, header_name, regex_pattern, extract_group,"
                " variable_name, name FROM session_rules WHERE enabled = 1 ORDER BY id")
            keys = ("when", "target", "header", "regex", "group", "variable", "name")
            _rules[project] = [dict(zip(keys, r)) for r in await cursor.fetchall()]
    return _rules[project]


def _text(target: str, header: str, url: str, headers: Any, body: Any) -> str:
    pairs = headers.items() if isinstance(headers, dict) else (headers or [])
    if target == "url":
        return url
    if target == "headers":
        return "\n".join(f"{k}: {v}" for k, v in pairs)
    if target == "header":
        wanted = (header or "").strip().lower()
        return "\n".join(str(v) for k, v in pairs if str(k).lower() == wanted)
    return str(body or "")


def extract(rules: List[dict], data: dict) -> Dict[str, str]:
    """Valores que las reglas encuentran en un intercambio request/response."""
    found: Dict[str, str] = {}
    sides = {
        "request": (data.get("headers"), data.get("body")),
        "response": (data.get("response_headers"), data.get("response_body")),
    }
    for rule in rules:
        for side, (headers, body) in sides.items():
            if rule["when"] not in (side, "both"):
                continue
            text = _text(rule["target"], rule["header"], data.get("url", ""),
                         headers, body)[:MAX_TEXT]
            try:
                match = re.search(rule["regex"], text)
                value = match.group(rule["group"]) if match else None
            except (re.error, IndexError) as e:
                logger.warning("Session rule %r: %s", rule["name"], e)
                break
            if value is not None:
                found[rule["variable"]] = value
    return found


async def learn(project: str, data: dict) -> None:
    """Aplica las reglas del proyecto. Un fallo nunca afecta a la captura."""
    try:
        found = extract(await _load_rules(project), data)
    except Exception as e:
        logger.warning("Session rules failed: %s", e)
        return
    if found:
        _values.setdefault(project, {}).update(found)


def substitute(value: Any, variables: Dict[str, Any]) -> Any:
    """Reemplaza `{{nombre}}` en textos, headers (dict) y pares (lista).

    Solo nombres conocidos: `{{7*7}}` y demás payloads pasan intactos."""
    if isinstance(value, str):
        for name, val in variables.items():
            value = value.replace("{{" + name + "}}", str(val))
        return value
    if isinstance(value, dict):
        return {substitute(k, variables): substitute(v, variables)
                for k, v in value.items()}
    if isinstance(value, list):
        return [substitute(v, variables) for v in value]
    return value
