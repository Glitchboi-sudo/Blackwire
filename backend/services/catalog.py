"""Catálogo de addons: leer el índice, instalar, actualizar y desinstalar.

El índice (`index.json`) lleva el sha256 de cada archivo: lo que se instala es
exactamente lo que se publicó. No dice nada de si el código es de fiar.
"""

import asyncio
import json
import re
import secrets
import shutil
import time
from datetime import datetime
from pathlib import Path
from typing import Dict, List, Optional, Tuple

import httpx
from fastapi import HTTPException

from config import ADDONS_SOURCE, EXTENSIONS_DIR, VERSION
from utils import addons

FORMAT = "blackwire-addons"
CACHE_SECONDS = 600
MAX_FILE = 1024 * 1024
MAX_FILES = 40
_GITHUB = re.compile(r"https://github\.com/([\w.-]+)/([\w.-]+?)(?:\.git)?/?")
_FILE = re.compile(r"(?:[A-Za-z0-9_][\w-]*/)*[A-Za-z0-9_][\w-]*(?:\.\w+)+")
_TEXT = ("id", "name", "version", "description", "author", "license", "min_blackwire")

_cache: dict = {}
_lock = asyncio.Lock()


class _Mismatch(Exception):
    """Un archivo no es el que dice el índice."""


class _Failure(HTTPException):
    def __init__(self, detail: str, status: int = 502):
        super().__init__(status_code=status, detail=detail)


async def _base() -> str:
    """Dónde leer los archivos. En GitHub se fija un commit: así el índice y los
    archivos son siempre de la misma versión."""
    repo = _GITHUB.fullmatch(ADDONS_SOURCE)
    if not repo:
        return ADDONS_SOURCE.rstrip("/")
    raw = f"https://raw.githubusercontent.com/{repo[1]}/{repo[2]}"
    try:
        async with httpx.AsyncClient(timeout=10) as client:
            res = await client.get(
                f"https://api.github.com/repos/{repo[1]}/{repo[2]}/commits/HEAD",
                headers={"Accept": "application/vnd.github.sha"})
        if re.fullmatch(r"[0-9a-f]{40}", res.text):
            return f"{raw}/{res.text}"
    except httpx.HTTPError:
        pass
    return f"{raw}/HEAD"  # límite de la API de GitHub


async def _read(base: str, path: str) -> bytes:
    if not base.startswith(("http://", "https://")):
        try:
            data = (Path(base) / path).read_bytes()
        except OSError as e:
            raise _Failure(f"{path}: {e.strerror}")
    else:
        try:
            async with httpx.AsyncClient(timeout=20, follow_redirects=True) as client:
                res = await client.get(f"{base}/{path}")
        except httpx.HTTPError as e:
            raise _Failure(f"catalog not reachable: {type(e).__name__}")
        if res.status_code != 200:
            raise _Failure(f"catalog: HTTP {res.status_code} for {path}")
        data = res.content
    if len(data) > MAX_FILE * 4:
        raise _Failure(f"{path} is too large")
    return data


def _version(text: str) -> tuple:
    return tuple(int(n) for n in re.findall(r"\d+", text or "")[:3])


def _entry(raw: dict) -> dict:
    """Entrada del índice comprobada: de aquí salen rutas de disco."""
    entry = {k: str(raw.get(k) or "") for k in _TEXT}
    entry["tags"] = [str(t) for t in raw.get("tags") or []]
    entry["hooks"] = [str(h) for h in raw.get("hooks") or []]
    files = [{"path": str(f["path"]), "sha256": str(f["sha256"])} for f in raw["files"]]
    paths = [f["path"] for f in files]
    if (not addons.ADDON_ID.fullmatch(entry["id"]) or len(files) > MAX_FILES
            or not all(_FILE.fullmatch(p) for p in paths)
            or not {addons.MANIFEST, addons.MAIN} <= set(paths)):
        raise ValueError(f"invalid entry: {entry['id'][:64]}")
    entry["files"] = files
    return entry


async def _index(refresh: bool = False) -> dict:
    async with _lock:
        age = time.monotonic() - _cache.get("at", float("-inf"))
        if refresh or age > CACHE_SECONDS:
            base = await _base()
            try:
                data = json.loads(await _read(base, "index.json"))
                if data["format"] != FORMAT or data["version"] != 1:
                    raise ValueError("unknown format")
                entries = {e["id"]: e for e in map(_entry, data["addons"])}
            except (ValueError, KeyError, TypeError, AttributeError) as e:
                raise _Failure(f"the catalog index is not valid: {e}")
            _cache.update(at=time.monotonic(), base=base, entries=entries)
        return _cache


async def _find(addon: str) -> dict:
    entry = (await _index())["entries"].get(addon)
    if not entry:
        raise _Failure("Addon not in the catalog", 404)
    return entry


# --- Lo instalado ---

def _record(folder: Path) -> Optional[dict]:
    try:
        return json.loads((folder / addons.RECORD).read_text(encoding="utf-8"))
    except (OSError, ValueError):
        return None


def _hashes(folder: Path) -> Dict[str, str]:
    source = addons.Source(folder.name, folder / addons.MAIN, folder)
    return {p.relative_to(folder).as_posix(): addons.sha256(p.read_bytes())
            for p in source.files()}


def local_state(addon: str) -> str:
    """`catalog` (tal como se instaló), `modified` o `own` (hecho por el usuario)."""
    folder = EXTENSIONS_DIR / addon
    record = _record(folder) if folder.is_dir() else None
    if not record:
        return "own"
    return "catalog" if _hashes(folder) == record.get("files") else "modified"


async def listing(refresh: bool = False) -> dict:
    """El catálogo y, de cada addon, qué hay instalado."""
    index = await _index(refresh)
    rows = []
    for entry in index["entries"].values():
        folder = EXTENSIONS_DIR / entry["id"]
        record = _record(folder) if folder.is_dir() else None
        have = (record or {}).get("version")
        rows.append({
            **{k: v for k, v in entry.items() if k != "files"},
            "installed": have, "present": folder.is_dir(),
            "update": bool(have) and _version(entry["version"]) > _version(have),
            "compatible": _version(entry["min_blackwire"]) <= _version(VERSION),
        })
    return {"source": ADDONS_SOURCE, "addons": sorted(rows, key=lambda r: r["name"].lower())}


async def _download(entry: dict) -> Dict[str, bytes]:
    base = _cache["base"]

    async def one(file: dict) -> bytes:
        data = await _read(base, f"addons/{entry['id']}/{file['path']}")
        if len(data) > MAX_FILE:
            raise _Failure(f"{file['path']} is too large")
        if addons.sha256(data) != file["sha256"]:
            raise _Mismatch(file["path"])
        return data

    data = await asyncio.gather(*(one(f) for f in entry["files"]))
    return {f["path"]: d for f, d in zip(entry["files"], data)}


async def _fetch(addon: str) -> Tuple[dict, Dict[str, bytes]]:
    """La entrada de un addon y sus archivos, comprobados."""
    entry = await _find(addon)
    try:
        return entry, await _download(entry)
    except _Mismatch:
        pass
    # Puede haberse publicado otra versión después de leer el índice.
    await _index(refresh=True)
    entry = await _find(addon)
    try:
        return entry, await _download(entry)
    except _Mismatch as e:
        raise _Failure(f"{e} does not match the catalog: nothing was installed")


async def code(addon: str) -> List[dict]:
    _, files = await _fetch(addon)
    main_first = sorted(files, key=lambda p: (p != addons.MAIN, p))
    return [{"path": p, "text": files[p].decode("utf-8", "replace")} for p in main_first]


def _set_aside(path: Path) -> Path:
    """Aparta algo que escribió el usuario. Lo que empieza por punto no se carga."""
    trash = EXTENSIONS_DIR / ".trash"
    trash.mkdir(exist_ok=True)
    target = trash / f"{path.name}-{datetime.now():%Y%m%d-%H%M%S}-{secrets.token_hex(2)}"
    path.rename(target)
    return target


def _delete(folder: Path) -> None:
    # Primero se esconde: el proxy no debe ver una carpeta a medio borrar.
    hidden = folder.with_name(f".old-{folder.name}-{secrets.token_hex(4)}")
    folder.rename(hidden)
    shutil.rmtree(hidden, ignore_errors=True)


def _remove(addon: str) -> Optional[Path]:
    """Quita lo instalado; devuelve dónde quedó si tenía cambios del usuario."""
    folder = EXTENSIONS_DIR / addon
    if folder.is_dir():
        if local_state(addon) == "catalog":
            _delete(folder)
            return None
        return _set_aside(folder)
    return None


async def install(addon: str) -> dict:
    entry = await _find(addon)
    if _version(entry["min_blackwire"]) > _version(VERSION):
        raise _Failure(f"it needs Blackwire {entry['min_blackwire']}", 409)
    single = EXTENSIONS_DIR / f"{addon}.py"
    legacy = single.is_file()
    if legacy and addons.sha256(single.read_bytes()) not in addons.REPLACEABLE:
        raise _Failure(f"you already have your own {single.name}: rename it first", 409)
    entry, files = await _fetch(addon)

    EXTENSIONS_DIR.mkdir(parents=True, exist_ok=True)
    staging = EXTENSIONS_DIR / f".new-{addon}-{secrets.token_hex(4)}"
    try:
        for path, data in files.items():
            target = staging / path
            target.parent.mkdir(parents=True, exist_ok=True)
            target.write_bytes(data)
        (staging / addons.RECORD).write_text(json.dumps({
            "version": entry["version"], "source": ADDONS_SOURCE,
            "installed_at": datetime.now().isoformat(),
            "files": {f["path"]: f["sha256"] for f in entry["files"]}}, indent=2))
    except OSError as e:
        shutil.rmtree(staging, ignore_errors=True)
        raise _Failure(f"could not write to the extensions folder: {e.strerror}", 500)
    kept = _remove(addon)
    staging.rename(EXTENSIONS_DIR / addon)
    if legacy:
        _set_aside(single)
    return {"status": "installed", "version": entry["version"],
            "kept": str(kept.relative_to(EXTENSIONS_DIR)) if kept else None}


def uninstall(addon: str) -> dict:
    """La configuración de cada proyecto se conserva por si se vuelve a instalar."""
    if not re.fullmatch(r"[\w-]{1,64}", addon):
        raise _Failure("Addon not installed", 404)
    single = EXTENSIONS_DIR / f"{addon}.py"
    if (EXTENSIONS_DIR / addon).is_dir():
        kept = _remove(addon)
    elif single.is_file():
        kept = _set_aside(single)
    else:
        raise _Failure("Addon not installed", 404)
    return {"status": "removed",
            "kept": str(kept.relative_to(EXTENSIONS_DIR)) if kept else None}
