#!/usr/bin/env python3
"""
Router de addons: instalados, configuración por proyecto, catálogo y depuración.

La configuración de una herramienta propia (Match & Replace, webhook.site) se guarda
en el mismo sitio, por nombre.
"""

from fastapi import APIRouter, Body, HTTPException

from config import EXTENSIONS_DIR
from services import addon_runs, catalog, state
from services.extensions import find, installed, save_extension_config
from utils.extension_config import effective_config

router = APIRouter()


def _project() -> str:
    project = state.get_current_project()
    if not project:
        raise HTTPException(status_code=400, detail="Select a project first")
    return project


@router.get("/api/extensions")
async def get_extensions():
    _project()
    metas = installed()
    for meta in metas:
        config = effective_config(meta, state.extensions_config.get(meta["name"]))
        meta["config"] = config
        meta["enabled"] = config["enabled"]
        meta["local"] = catalog.local_state(meta["id"])
    return {"extensions": metas, "folder": str(EXTENSIONS_DIR)}


@router.get("/api/extensions/{name}")
async def get_extension_config(name: str):
    """Configuración guardada, sin comprobar que exista un addon con ese nombre."""
    _project()
    return {"name": name, "config": state.extensions_config.get(name, {})}


@router.put("/api/extensions/{name}")
async def update_extension_config(name: str, config: dict = Body(...)):
    await save_extension_config(_project(), name, config)
    return {"status": "updated", "name": name, "config": config}


# --- Catálogo ---

@router.get("/api/addons/catalog")
async def get_catalog(refresh: bool = False):
    return await catalog.listing(refresh)


@router.get("/api/addons/catalog/{addon}")
async def get_catalog_code(addon: str):
    """Los archivos tal como se instalarían, para leerlos antes."""
    return {"files": await catalog.code(addon)}


@router.post("/api/addons/{addon}/install")
async def install_addon(addon: str):
    """Instala o actualiza. Una versión con cambios propios se aparta, no se borra."""
    return await catalog.install(addon)


@router.delete("/api/addons/{addon}")
async def uninstall_addon(addon: str):
    return catalog.uninstall(addon)


# --- Depuración ---

@router.get("/api/addons/{name}/debug")
async def get_debug(name: str):
    return state.addon_activity.get(name) or state.new_addon_activity()


@router.delete("/api/addons/{name}/debug")
async def clear_debug(name: str):
    state.addon_activity.pop(name, None)
    return {"status": "cleared"}


@router.post("/api/addons/{name}/test")
async def test_addon(name: str, data: dict = Body(...)):
    """Pasa un request del historial por el addon, sin enviar nada."""
    source, meta = find(name)
    return await addon_runs.test(source, meta, data.get("request_id"))


@router.post("/api/addons/{name}/action")
async def run_action(name: str, data: dict = Body(...)):
    """Lanza una acción sobre `request_id`, `request_ids`, `finding_id` o el proyecto.

    Devuelve la tarea; su resultado se consulta en `/api/addon-jobs/{id}`."""
    _project()
    source, meta = find(name)
    return await addon_runs.start(source, meta, data)


@router.get("/api/addon-jobs")
async def list_jobs():
    """Las que siguen en marcha, para recuperarlas al abrir la app."""
    return [j.view() for j in state.addon_jobs.values() if j.state == "running"]


@router.get("/api/addon-jobs/{job}")
async def get_job(job: str):
    return addon_runs.find(job).view()


@router.delete("/api/addon-jobs/{job}")
async def cancel_job(job: str):
    return await addon_runs.cancel(job)


@router.post("/api/internal/addons")
async def receive_addon_activity(data: dict = Body(...)):
    """Lo que los addons hicieron en el proxy (ver utils/addon_host.py)."""
    for name, entry in data.items():
        state.record_addon_activity(name, entry)
    return {"status": "received"}
