#!/usr/bin/env python3
"""
Importa APIs como colecciones: OpenAPI 3 / Swagger 2 (JSON o YAML), Postman 2.x e
introspección GraphQL.

Lo que el documento no define queda como `{{variable}}`, que se rellena con las
variables de sesión. Los archivos no son de fiar: referencias, anidamiento y número de
peticiones están acotados.
"""

import base64
import json
import re
from typing import Any, Dict, List, NamedTuple, Tuple
from urllib.parse import quote, urlencode, urljoin

from utils.headers import to_dict, to_pairs

MAX_CHARS = 20 * 1024 * 1024
MAX_ITEMS = 2000
MAX_DEPTH = 6
MAX_FIELDS = 60
METHODS = ("get", "post", "put", "patch", "delete", "head", "options", "trace")
BASE = "{{baseUrl}}"

INTROSPECTION = """query IntrospectionQuery { __schema {
  queryType { name } mutationType { name }
  types { kind name
    fields(includeDeprecated: true) { name
      args { name type { ...T } } type { ...T } }
    inputFields { name type { ...T } }
    enumValues { name } } } }
fragment T on __Type { kind name ofType { kind name ofType { kind name
  ofType { kind name ofType { kind name } } } } }"""


class Imported(NamedTuple):
    format: str
    name: str
    items: List[dict]
    truncated: bool


def placeholders(items: List[dict]) -> List[str]:
    """Nombres de `{{variable}}` usados, en orden de aparición."""
    found: Dict[str, None] = {}
    for item in items:
        text = "\n".join((item["url"], item["body"] or "", *(
            f"{k}: {v}" for k, v in to_pairs(item["headers"]))))
        found.update(dict.fromkeys(re.findall(r"\{\{\s*([^{}\s]+)\s*\}\}", text)))
    return list(found)


def _parse(content: str) -> dict:
    if len(content) > MAX_CHARS:
        raise ValueError("the file is too large")
    try:
        doc = json.loads(content)
    except ValueError:
        from ruamel.yaml import YAML
        try:
            doc = YAML(typ="safe", pure=True).load(content)
        except Exception as e:
            raise ValueError(f"not valid JSON or YAML: {str(e).splitlines()[0]}") from e
    except RecursionError:
        raise ValueError("the file is nested too deeply") from None
    if not isinstance(doc, dict):
        raise ValueError("not an API description")
    return doc


def load(content: str, base_url: str = "", headers: Any = None) -> Imported:
    """Interpreta `content`; ValueError si no es un formato conocido."""
    doc = _parse(content)
    base_url = base_url.strip()
    try:
        schema = (_dict(doc.get("data")) or doc).get("__schema")
        if isinstance(schema, dict):
            kind, name, items = "GraphQL", "GraphQL", _graphql(schema, base_url, headers)
        elif "openapi" in doc or "swagger" in doc:
            kind = "OpenAPI" if "openapi" in doc else "Swagger"
            name = str(_dict(doc.get("info")).get("title") or kind)
            items = _OpenApi(doc, base_url).items()
        elif isinstance(doc.get("item"), list):
            kind, name = "Postman", str(_dict(doc.get("info")).get("name") or "Postman")
            items = _postman(doc, base_url)
        else:
            raise ValueError("unknown format: use OpenAPI, Postman or GraphQL introspection")
    except (AttributeError, KeyError, TypeError, IndexError, RecursionError) as e:
        raise ValueError(f"malformed document ({type(e).__name__}: {e})") from e
    if not items:
        raise ValueError("the document has no requests")
    return Imported(kind, name, items[:MAX_ITEMS], len(items) > MAX_ITEMS)


def _dict(value: Any) -> dict:
    return value if isinstance(value, dict) else {}


def _list(value: Any) -> list:
    return value if isinstance(value, list) else []


def _item(name: str, method: str, url: str, headers: List[Tuple[str, str]],
          body: Any = None) -> dict:
    return {"name": name[:200], "method": method.upper(), "url": url,
            "headers": to_dict(headers), "body": body or None}


def _text(value: Any) -> str:
    if isinstance(value, bool):
        return str(value).lower()
    return value if isinstance(value, str) else json.dumps(value, default=str)


def _query(pairs: List[Tuple[str, str]]) -> str:
    """Query codificada, con los `{{…}}` intactos."""
    return urlencode(pairs, safe="{}", quote_via=quote)


# --- OpenAPI / Swagger ---

class _OpenApi:
    def __init__(self, doc: dict, base_url: str) -> None:
        self.doc = doc
        self.v2 = "swagger" in doc
        self.base = self._base(base_url).rstrip("/")

    def _base(self, given: str) -> str:
        if self.v2:
            path = str(self.doc.get("basePath") or "")
            if given:
                return given.rstrip("/") + path
            host = self.doc.get("host")
            schemes = _list(self.doc.get("schemes")) or ["https"]
            scheme = "https" if "https" in schemes else schemes[0]
            return f"{scheme}://{host}{path}" if host else BASE + path
        server = _dict(next(iter(_list(self.doc.get("servers"))), {}))
        url = str(server.get("url") or "")
        for name, var in _dict(server.get("variables")).items():
            url = url.replace("{" + name + "}", str(_dict(var).get("default", "")))
        if "://" in url:
            # `given` cambia el servidor, no la ruta base que declara el documento.
            path = "/" + url.split("://", 1)[1].partition("/")[2]
            return given.rstrip("/") + path if given else url
        if given:
            return urljoin(given.rstrip("/") + "/", url.lstrip("/"))
        return f"{BASE}/{url.lstrip('/')}"

    def ref(self, node: Any) -> dict:
        """Sigue `$ref` locales; las externas no se descargan."""
        for _ in range(20):
            target = _dict(node).get("$ref")
            if not isinstance(target, str):
                return _dict(node)
            node = self.doc if target.startswith("#/") else {}
            for key in target[2:].split("/"):
                node = _dict(node).get(key.replace("~1", "/").replace("~0", "~"))
        return {}

    def items(self) -> List[dict]:
        out = []
        for path, node in _dict(self.doc.get("paths")).items():
            node = self.ref(node)
            for method in METHODS:
                if isinstance(node.get(method), dict):
                    out.append(self._operation(str(path), method, node))
                if len(out) > MAX_ITEMS:
                    return out
        return out

    def _operation(self, path: str, method: str, node: dict) -> dict:
        op = node[method]
        params = {}
        for raw in (*_list(node.get("parameters")), *_list(op.get("parameters"))):
            p = self.ref(raw)
            if p.get("name"):
                params[p.get("in"), str(p["name"])] = p
        query, headers, cookies, form, body = [], [], [], [], None
        for (where, name), p in params.items():
            if where == "body":
                body = json.dumps(self.example(p.get("schema")), indent=2, default=str)
                headers.append(("Content-Type", "application/json"))
                continue
            value = self._value(p, name)
            if where == "path":
                path = path.replace("{" + name + "}", value)
            elif where == "query":
                query.append((name, value))
            elif where == "header":
                headers.append((name, value))
            elif where == "cookie":
                cookies.append(f"{name}={value}")
            elif where == "formData":
                form.append((name, value))
        # Lo que no se declaró como parámetro sigue siendo una variable.
        path = re.sub(r"(?<!\{)\{([^{}]+)\}(?!\})", r"{{\1}}", path)
        if form:
            headers.append(("Content-Type", "application/x-www-form-urlencoded"))
            body = _query(form)
        content = _dict(self.ref(op.get("requestBody")).get("content"))
        if content:
            kind, body = self._body(content)
            headers.append(("Content-Type", kind))
        for where, name, value in self._security(op):
            if where == "query":
                query.append((name, value))
            elif where == "cookie":
                cookies.append(f"{name}={value}")
            else:
                headers.append((name, value))
        if cookies:
            headers.append(("Cookie", "; ".join(cookies)))
        url = self.base + (path if path.startswith("/") else f"/{path}")
        if query:
            url += "?" + _query(query)
        name = op.get("summary") or op.get("operationId") or f"{method.upper()} {path}"
        return _item(str(name), method, url, headers, body)

    def _value(self, p: dict, name: str) -> str:
        """Ejemplo declarado del parámetro o `{{nombre}}`."""
        schema = self.ref(p.get("schema"))
        examples = [self.ref(e).get("value") for e in _dict(p.get("examples")).values()]
        for value in (p.get("example"), *examples, schema.get("example"),
                      p.get("default"), schema.get("default"),
                      *(_list(p.get("enum")) or _list(schema.get("enum")))[:1]):
            if value is not None:
                return _text(value)
        return "{{" + name + "}}"

    def _body(self, content: dict) -> Tuple[str, str]:
        kind = next((k for k in content if "json" in k), next(iter(content)))
        media = _dict(content[kind])
        examples = [self.ref(e).get("value") for e in _dict(media.get("examples")).values()]
        value = next((v for v in (media.get("example"), *examples) if v is not None), None)
        if value is None:
            value = self.example(media.get("schema"))
        if "json" in kind:
            return kind, json.dumps(value, indent=2, ensure_ascii=False, default=str)
        if isinstance(value, dict) and "form" in kind:
            pairs = [(k, _text(v)) for k, v in value.items()]
            if "multipart" not in kind:
                return kind, _query(pairs)
            return _multipart(pairs)
        return kind, _text(value)

    def _security(self, op: dict) -> List[Tuple[str, str, str]]:
        rules = op["security"] if "security" in op else self.doc.get("security")
        schemes = _dict(self.doc.get("securityDefinitions") if self.v2
                        else _dict(self.doc.get("components")).get("securitySchemes"))
        out = []
        for name in _dict(next(iter(_list(rules)), {})):
            s = self.ref(schemes.get(name))
            if s.get("type") == "apiKey":
                out.append((s.get("in"), str(s.get("name")), "{{" + name + "}}"))
            elif s.get("type") == "basic" or str(s.get("scheme")).lower() == "basic":
                out.append(("header", "Authorization", "Basic {{basicAuth}}"))
            elif s:
                out.append(("header", "Authorization", "Bearer {{token}}"))
        return out

    def example(self, schema: Any, depth: int = 0) -> Any:
        """Valor de ejemplo para un esquema."""
        s = self.ref(schema)
        for key in ("example", "default", "const"):
            if s.get(key) is not None:
                return s[key]
        for key in ("examples", "enum"):
            if _list(s.get(key)):
                return s[key][0]
        if depth >= MAX_DEPTH:
            return None
        for key in ("oneOf", "anyOf"):
            if _list(s.get(key)):
                return self.example(s[key][0], depth + 1)
        kind = s.get("type")
        if isinstance(kind, list):
            kind = next((k for k in kind if k != "null"), None)
        parts = _list(s.get("allOf"))
        if parts or kind == "object" or "properties" in s:
            out = {}
            for part in parts:
                value = self.example(part, depth + 1)
                out.update(value if isinstance(value, dict) else {})
            for name, prop in list(_dict(s.get("properties")).items())[:MAX_FIELDS]:
                if not self.ref(prop).get("readOnly"):
                    out[name] = self.example(prop, depth + 1)
            return out
        if kind == "array":
            return [self.example(s.get("items"), depth + 1)]
        if kind in ("integer", "number"):
            return s.get("minimum", 1)
        if kind == "boolean":
            return True
        return {"date": "2024-01-01", "date-time": "2024-01-01T00:00:00Z",
                "email": "user@example.com", "uri": "https://example.com",
                "uuid": "00000000-0000-4000-8000-000000000000",
                }.get(str(s.get("format")), "string")


def _multipart(pairs: List[Tuple[str, str]]) -> Tuple[str, str]:
    mark = "blackwire-boundary"
    body = "".join(f'--{mark}\r\nContent-Disposition: form-data; name="{k}"\r\n\r\n{v}\r\n'
                   for k, v in pairs)
    return f"multipart/form-data; boundary={mark}", f"{body}--{mark}--\r\n"


# --- Postman ---

def _postman(doc: dict, base_url: str) -> List[dict]:
    variables = {str(v.get("key")): _text(v.get("value"))
                 for v in map(_dict, _list(doc.get("variable")))
                 if v.get("key") and v.get("value") not in (None, "")}
    if base_url:
        for name in ("baseUrl", "base_url", "url", "host"):
            if name in variables or name in ("baseUrl", "base_url"):
                variables[name] = base_url.rstrip("/")

    def fill(text: Any) -> str:
        text = _text(text) if text is not None else ""
        return re.sub(r"\{\{\s*([^{}\s]+)\s*\}\}",
                      lambda m: variables.get(m[1], "{{" + m[1] + "}}"), text)

    out: List[dict] = []

    def walk(nodes: list, folder: str, auth: Any, depth: int) -> None:
        for node in map(_dict, nodes):
            if len(out) > MAX_ITEMS or depth > 20:
                return
            name = f"{folder}{node.get('name') or ''}"
            own = node.get("auth") or auth
            if isinstance(node.get("item"), list):
                walk(node["item"], f"{name} / ", own, depth + 1)
            elif node.get("request"):
                request = node["request"]
                if isinstance(request, str):
                    request = {"url": request}
                out.append(_postman_item(name, request, request.get("auth") or own, fill))

    walk(doc["item"], "", doc.get("auth"), 0)
    return out


def _postman_item(name: str, request: dict, auth: Any, fill: Any) -> dict:
    def active(rows: Any) -> list:
        return [r for r in map(_dict, _list(rows)) if not r.get("disabled") and r.get("key")]

    url = request.get("url")
    if isinstance(url, dict):
        path_vars = {str(v["key"]): fill(v.get("value")) or "{{" + str(v["key"]) + "}}"
                     for v in active(url.get("variable"))}
        url = url.get("raw") or ""
        url = re.sub(r"(?<=/):([\w-]+)", lambda m: path_vars.get(m[1], m[0]), url)
    url = fill(url)
    if "://" not in url and not url.startswith("{{"):
        url = f"https://{url}"
    raw_headers = request.get("header")
    if isinstance(raw_headers, str):
        headers = [(k.strip(), fill(v.strip())) for k, sep, v in
                   (line.partition(":") for line in raw_headers.splitlines()) if sep]
    else:
        headers = [(fill(h["key"]), fill(h.get("value"))) for h in active(raw_headers)]

    def default(name: str, value: str) -> None:
        if not any(k.lower() == name.lower() for k, _ in headers):
            headers.append((name, value))

    body, spec = None, _dict(request.get("body"))
    mode = spec.get("mode")
    if mode == "raw":
        body = fill(spec.get("raw"))
        language = _dict(_dict(spec.get("options")).get("raw")).get("language")
        if language == "json" or body.lstrip()[:1] in ("{", "["):
            default("Content-Type", "application/json")
    elif mode in ("urlencoded", "formdata"):
        pairs = [(fill(p["key"]), fill(p.get("value"))) for p in active(spec.get(mode))]
        kind, body = (("application/x-www-form-urlencoded", _query(pairs))
                      if mode == "urlencoded" else _multipart(pairs))
        headers = [h for h in headers if h[0].lower() != "content-type"]
        headers.append(("Content-Type", kind))
    elif mode == "graphql":
        graphql = _dict(spec.get("graphql"))
        try:
            values = json.loads(fill(graphql.get("variables")) or "{}")
        except ValueError:
            values = {}
        body = json.dumps({"query": fill(graphql.get("query")), "variables": values})
        default("Content-Type", "application/json")

    auth = _dict(auth)
    kind = auth.get("type")
    data = auth.get(kind) if kind else None
    data = data if isinstance(data, dict) else {
        r.get("key"): r.get("value") for r in map(_dict, _list(data))}
    if kind == "bearer":
        default("Authorization", f"Bearer {fill(data.get('token')) or '{{token}}'}")
    elif kind == "oauth2":
        default("Authorization", f"Bearer {fill(data.get('accessToken')) or '{{token}}'}")
    elif kind == "basic":
        pair = f"{fill(data.get('username'))}:{fill(data.get('password'))}"
        value = "{{basicAuth}}" if "{{" in pair or pair == ":" else (
            base64.b64encode(pair.encode()).decode())
        default("Authorization", f"Basic {value}")
    elif kind == "apikey" and data.get("key"):
        key, value = fill(data["key"]), fill(data.get("value")) or "{{apiKey}}"
        if data.get("in") == "query":
            url += ("&" if "?" in url else "?") + _query([(key, value)])
        else:
            default(key, value)
    return _item(name, _text(request.get("method") or "GET"), url, headers, body)


# --- GraphQL ---

def _graphql(schema: dict, url: str, headers: Any) -> List[dict]:
    types = {t.get("name"): t for t in map(_dict, _list(schema.get("types")))}
    base = [h for h in to_pairs(headers) if h[0].lower() != "content-type"]
    base.append(("Content-Type", "application/json"))
    out = []
    for root, verb in (("queryType", "query"), ("mutationType", "mutation")):
        owner = types.get(_dict(schema.get(root)).get("name"), {})
        for field in map(_dict, _list(owner.get("fields"))):
            if len(out) > MAX_ITEMS:
                return out
            args = [a for a in map(_dict, _list(field.get("args"))) if a.get("name")]
            declared = ", ".join(f"${a['name']}: {_type_name(a.get('type'))}" for a in args)
            passed = ", ".join(f"{a['name']}: ${a['name']}" for a in args)
            name = str(field.get("name"))
            query = (f"{verb} {name}{f'({declared})' if args else ''} {{\n  {name}"
                     f"{f'({passed})' if args else ''}"
                     f"{_selection(types, field.get('type'), 1)}\n}}")
            values = {a["name"]: _graphql_value(types, a.get("type"), 0) for a in args}
            body = json.dumps({"operationName": name, "query": query, "variables": values},
                              indent=2, ensure_ascii=False)
            out.append(_item(f"{verb} {name}", "POST", url or BASE, base, body))
    return out


def _type_name(node: Any) -> str:
    node = _dict(node)
    if node.get("kind") == "NON_NULL":
        return f"{_type_name(node.get('ofType'))}!"
    if node.get("kind") == "LIST":
        return f"[{_type_name(node.get('ofType'))}]"
    return str(node.get("name") or "String")


def _bare(node: Any) -> dict:
    node = _dict(node)
    while isinstance(node.get("ofType"), dict):
        node = node["ofType"]
    return node


def _selection(types: dict, node: Any, depth: int) -> str:
    """Campos escalares, y dos niveles de objetos sin argumentos."""
    target = types.get(_bare(node).get("name"), {})
    if target.get("kind") not in ("OBJECT", "INTERFACE", "UNION"):
        return ""
    pad = "  " * (depth + 1)
    lines = []
    for field in map(_dict, _list(target.get("fields"))[:MAX_FIELDS]):
        if _list(field.get("args")):
            continue
        kind = types.get(_bare(field.get("type")).get("name"), {}).get("kind")
        if kind in ("SCALAR", "ENUM"):
            lines.append(f"{pad}{field.get('name')}")
        elif kind in ("OBJECT", "INTERFACE") and depth < 3:
            inner = _selection(types, field.get("type"), depth + 1)
            lines.append(f"{pad}{field.get('name')}{inner}")
    lines = lines or [f"{pad}__typename"]
    return " {\n" + "\n".join(lines) + "\n" + "  " * depth + "}"


def _graphql_value(types: dict, node: Any, depth: int) -> Any:
    node = _dict(node)
    if node.get("kind") == "NON_NULL":
        return _graphql_value(types, node.get("ofType"), depth)
    if node.get("kind") == "LIST":
        return [_graphql_value(types, node.get("ofType"), depth)]
    target = types.get(node.get("name"), {})
    if target.get("kind") == "ENUM":
        return next((v.get("name") for v in map(_dict, _list(target.get("enumValues")))), None)
    if target.get("kind") == "INPUT_OBJECT":
        if depth >= 4:
            return None
        return {f["name"]: _graphql_value(types, f.get("type"), depth + 1)
                for f in map(_dict, _list(target.get("inputFields"))[:MAX_FIELDS])}
    return {"Int": 1, "Float": 1.0, "Boolean": True, "ID": "1"}.get(node.get("name"), "string")
