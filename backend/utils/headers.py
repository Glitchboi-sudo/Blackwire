#!/usr/bin/env python3
"""
Cabeceras HTTP. Se guardan como dict nombre -> valor; un nombre repetido (varios
`Set-Cookie`) lleva la lista de sus valores, para mostrarlos y reenviarlos tal cual.
"""

from typing import Any, Dict, List, Optional, Tuple, Union

Headers = Dict[str, Union[str, List[str]]]


def to_pairs(headers: Any) -> List[Tuple[str, str]]:
    """Pares (nombre, valor) en orden, desde un dict o desde otros pares."""
    items = headers.items() if isinstance(headers, dict) else (headers or [])
    return [(str(k), str(v)) for k, value in items
            for v in (value if isinstance(value, (list, tuple)) else [value])]


def to_dict(headers: Any) -> Headers:
    """Dict con listas para los repetidos. `Cookie` se une: HTTP/2 lo trocea."""
    out: Headers = {}
    for name, value in to_pairs(headers):
        if name not in out:
            out[name] = value
        elif name.lower() == "cookie":
            out[name] = f"{out[name]}; {value}"
        else:
            old = out[name]
            out[name] = [*(old if isinstance(old, list) else [old]), value]
    return out


def first(headers: Any, name: str) -> Optional[str]:
    """Primer valor de una cabecera, sin distinguir mayúsculas."""
    wanted = name.lower()
    return next((v for k, v in to_pairs(headers) if k.lower() == wanted), None)
