"""Router de los avisos de los addons (página Issues)."""

from fastapi import APIRouter, Body, HTTPException

from services import issues, state

router = APIRouter()


def _project() -> str:
    project = state.get_current_project()
    if not project:
        raise HTTPException(status_code=400, detail="Select a project first")
    return project


@router.get("/api/issues")
async def list_issues():
    return await issues.listing(_project())


@router.put("/api/issues")
async def update_issues(data: dict = Body(...)):
    """`{"ids": [...], "status": "new" | "reported" | "dismissed"}`"""
    if data.get("status") not in issues.STATUSES:
        raise HTTPException(status_code=400,
                            detail=f"status must be one of: {', '.join(issues.STATUSES)}")
    await issues.set_status(_project(), data.get("ids") or [], data["status"])
    return {"status": "updated"}


@router.post("/api/issues/delete")
async def delete_issues(data: dict = Body(default={})):
    await issues.delete(_project(), data.get("ids"))
    return {"status": "deleted"}
