"""Configuración efectiva de una extensión: sus valores por defecto más lo guardado.

La usan el backend (lo que muestra la app) y el addon del proxy (lo que recibe la
extensión): así ambos ven siempre lo mismo.
"""


def effective_config(meta: dict, stored: dict | None) -> dict:
    """Mezcla los `default` del formulario, `default_config` y lo guardado.

    Sin nada guardado, la extensión está deshabilitada.
    """
    config: dict = {"enabled": False}
    fields = (meta.get("ui_schema") or {}).get("fields") or []
    for field in fields:
        if "name" in field and "default" in field:
            config[field["name"]] = field["default"]
    config.update(meta.get("default_config") or {})
    config.update(stored or {})
    return config
