"""Match & Replace: reglas de sustitución que el proxy aplica al tráfico.

Regla: {"enabled", "when": request|response|both, "target": url|headers|body,
"pattern", "replace", "regex", "ignore_case", "header": opcional, para headers}
"""

import re
from typing import Optional

NAME = "match_replace"  # clave de su configuración en el proyecto


def apply(flow, config: dict, direction: str) -> None:
    """`direction` es `request` o `response`."""
    if not config.get("enabled"):
        return
    message = getattr(flow, direction)
    if not message:
        return
    for rule in config.get("rules") or []:
        if not rule.get("enabled", True):
            continue
        if rule.get("when", "request") not in ("both", direction):
            continue
        target = rule.get("target", "url")
        if target == "url" and direction == "request":
            _set(flow.request, "url", rule)
        elif target == "headers":
            _headers(message.headers, rule)
        elif target == "body":
            _body(message, rule)


def _replace(text: str, rule: dict) -> str:
    pattern, new = rule.get("pattern", ""), rule.get("replace", "")
    if not pattern:
        return text
    if not rule.get("regex"):
        return text.replace(pattern, new)
    try:
        return re.sub(pattern, new, text, flags=re.I if rule.get("ignore_case") else 0)
    except re.error:
        return text


def _set(owner, attribute: str, rule: dict) -> None:
    old = getattr(owner, attribute)
    new = _replace(old, rule)
    if new != old:
        setattr(owner, attribute, new)


def _headers(headers, rule: dict) -> None:
    only = (rule.get("header") or "").lower()
    names = {}  # sin repetir, con las mayúsculas originales
    for name in headers.keys():
        names.setdefault(name.lower(), name)
    for lower, name in names.items():
        if only and lower != only:
            continue
        # Valor a valor: unir los de `Set-Cookie` rompería las cookies.
        old = headers.get_all(name)
        new = [_replace(value, rule) for value in old]
        if new != old:
            headers.set_all(name, new)


def _body(message, rule: dict) -> None:
    text: Optional[str] = message.get_text(strict=False)
    if text is None:
        return
    new = _replace(text, rule)
    if new != text:
        message.set_text(new)
