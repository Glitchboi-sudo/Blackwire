"""My Addon: describe aquí qué hace.

Los cambios se aplican al guardar, sin reiniciar el proxy.
Guía: https://github.com/Glitchboi-sudo/Blackwire/wiki/07-Sistema-de-Extensiones
"""

# Cada campo es un control del formulario y una clave de `cfg`.
# Tipos: text, password, textarea, number, checkbox, select, list, note.
FIELDS = [
    {"name": "host", "label": "Host", "type": "text", "default": "",
     "placeholder": "example.com", "help": "Vacío = todos los hosts"},
    {"name": "header", "label": "Cabecera", "type": "text", "default": "X-Blackwire"},
    {"name": "value", "label": "Valor", "type": "text", "default": "1"},
]

# Aparecen con clic derecho en un request del historial.
ACTIONS = [{"id": "resumen", "label": "Resumir request"}]


# Borra las funciones que no uses. `flow` es un mitmproxy.http.HTTPFlow.
# Para esperar o usar la red, `async def`: si bloqueas, detienes todo el proxy.
def on_request(flow, cfg):
    if cfg["host"] and cfg["host"] not in flow.request.pretty_host:
        return
    flow.request.headers[cfg["header"]] = cfg["value"]
    print("Cabecera añadida a", flow.request.pretty_url)  # se ve en Depurar


def on_response(flow, cfg):
    pass


# `request`: id, method, url, headers, body, response_status, response_headers y
# response_body. Devuelve un texto, o {"request": {...}} para abrirlo en el Repeater.
def on_action(action, request, cfg):
    return f"{request['method']} {request['url']} → {request['response_status']}"
