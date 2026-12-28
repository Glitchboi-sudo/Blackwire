"""My Extension: describe aquí qué hace.

Guía: https://github.com/Glitchboi-sudo/Blackwire/wiki/07-Sistema-de-Extensiones
"""

from mitmproxy import http

EXTENSION_META = {
    "name": "my_extension",  # igual que `name` en la clase
    "title": "My Extension",
    "description": "Añade una cabecera a los requests de un host.",
    # Cada campo es un control del formulario y una clave de `cfg`.
    # Tipos: text, password, textarea, number, checkbox, select.
    "ui_schema": {
        "type": "schema-driven",
        "fields": [
            {"name": "host", "label": "Host", "type": "text", "default": "",
             "placeholder": "example.com", "help": "Vacío = todos los hosts"},
            {"name": "header", "label": "Cabecera", "type": "text",
             "default": "X-Blackwire"},
            {"name": "value", "label": "Valor", "type": "text", "default": "1"},
        ],
    },
}


class MyExtension:
    name = "my_extension"

    # Solo se llaman con la extensión activa. Borra los que no uses.
    # No bloquees (time.sleep, peticiones de red): detendrías todo el proxy.

    def on_request(self, flow: http.HTTPFlow, cfg: dict, full_config: dict) -> None:
        if cfg["host"] and cfg["host"] not in flow.request.pretty_host:
            return
        flow.request.headers[cfg["header"]] = cfg["value"]

    def on_response(self, flow: http.HTTPFlow, cfg: dict, full_config: dict) -> None:
        pass


def register() -> MyExtension:
    return MyExtension()
