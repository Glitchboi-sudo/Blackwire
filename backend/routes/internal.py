#!/usr/bin/env python3
"""
Router interno: endpoints que llama mitm_addon.py para almacenar tráfico
capturado y para registrar requests interceptadas pendientes de decisión.

No expuestos a la UI directamente. Usan el scope y el estado de interceptación.
"""

import hashlib
import logging
from datetime import datetime

from fastapi import APIRouter, Body

from config import get_project_db, validate_id as _validate_id
from services import capture, state
from utils.scope import match_scope

router = APIRouter()

logger = logging.getLogger('blackwire')


@router.post("/api/internal/request")
async def receive_request(data: dict = Body(...)):
    current = state.get_current_project()
    # El proyecto que estaba activo al salir la petición: una respuesta que llega
    # tras cambiar de proyecto no debe acabar en el de otro cliente.
    project = data.get("project") or current
    if not project:
        return {"status": "no_project"}
    if project == current:
        in_scope = match_scope(data["url"], state.scope_rules)
    else:
        if "/" in project or not get_project_db(project).exists():
            return {"status": "no_project"}
        in_scope = bool(data.get("in_scope", True))
    logger.debug('Internal capture: %s %s (in_scope=%s)', data.get('method'), data.get('url'), in_scope)
    rid = await capture.store(project, data, in_scope)
    if rid is None:
        return {"status": "duplicate"}
    return {"status": "received", "id": rid}


@router.post("/api/internal/intercept")
async def receive_intercept(data: dict = Body(...)):
    rid = data.get("request_id", "")
    # Sanitizar: aceptar solo IDs con el patrón seguro; generar uno nuevo si no.
    if not _validate_id(rid):
        rid = hashlib.md5(str(datetime.now()).encode()).hexdigest()[:12]
    logger.debug('Intercept incoming: %s %s', data.get('method'), data.get('url'))
    state.intercepted_requests[rid] = {"id": rid, "method": data["method"], "url": data["url"],
        "headers": data.get("headers", {}), "body": data.get("body"), "timestamp": datetime.now().isoformat()}
    await state.broadcast({"type": "intercept_new", "data": state.intercepted_requests[rid]})
    return {"status": "intercepted", "request_id": rid}


@router.post("/api/internal/intercept_response")
async def receive_intercept_response(data: dict = Body(...)):
    """Response pausada por el addon (Burp-style 'intercept this response').

    El addon manda {request_id(=id de la respuesta), method, url, req_headers,
    req_body, status_code, headers(=resp), body(=resp)} y bloquea esperando la
    acción (forward/drop) escrita en `.action_resp_{id}.json`.
    """
    rid = data.get("request_id", "")
    if not _validate_id(rid):
        rid = hashlib.md5(str(datetime.now()).encode()).hexdigest()[:12]
    logger.debug('Intercept response incoming: %s %s %s',
                 data.get('method'), data.get('url'), data.get('status_code'))
    state.intercepted_responses[rid] = {
        "id": rid, "method": data.get("method", ""), "url": data.get("url", ""),
        "req_headers": data.get("req_headers", {}), "req_body": data.get("req_body"),
        "status_code": data.get("status_code"), "headers": data.get("headers", {}),
        "body": data.get("body"), "timestamp": datetime.now().isoformat(),
    }
    await state.broadcast({"type": "intercept_response_new",
                           "data": state.intercepted_responses[rid]})
    return {"status": "intercepted", "request_id": rid}
