"""Ejecuta los addons dentro del proxy: carga en caliente, tiempos, errores y registro."""

import logging
import threading
import time
import traceback
from pathlib import Path
from typing import Callable, Dict

from utils import addons
from utils.extension_config import effective_config

RELOAD_EVERY = 0.5    # segundos entre revisiones de la carpeta
REPORT_EVERY = 0.5
MAX_LINES = 200       # por addon y envío
MAX_TEXT = 8000


class Reporter:
    """Agrupa lo que pasa en los addons y lo envía al backend desde otro hilo."""

    def __init__(self, send: Callable[[dict], None]):
        self._send = send
        self._lock = threading.Lock()
        self._data: Dict[str, dict] = {}
        self._wake = threading.Event()
        threading.Thread(target=self._run, daemon=True).start()

    def _entry(self, addon: str) -> dict:
        return self._data.setdefault(
            addon, {"calls": 0, "errors": 0, "total_ms": 0.0, "max_ms": 0.0, "lines": []})

    def line(self, addon: str, level: str, text: str) -> None:
        with self._lock:
            entry = self._entry(addon)
            entry["errors"] += level == "ERROR"
            if len(entry["lines"]) < MAX_LINES:
                entry["lines"].append(
                    {"ts": time.time(), "level": level, "text": text[:MAX_TEXT]})
        self._wake.set()

    def call(self, addon: str, ms: float) -> None:
        with self._lock:
            entry = self._entry(addon)
            entry["calls"] += 1
            entry["total_ms"] += ms
            entry["max_ms"] = max(entry["max_ms"], ms)
        self._wake.set()

    def flush(self) -> None:
        with self._lock:
            data, self._data = self._data, {}
        if data:
            self._send(data)

    def _run(self) -> None:
        while True:
            self._wake.wait()
            self._wake.clear()
            self.flush()
            time.sleep(REPORT_EVERY)


class AddonHost:
    def __init__(self, folder: Path, reporter: Reporter, on_load: bool = True):
        self.folder = folder
        self.on_load = on_load
        self.reporter = reporter
        self._loaded: Dict[str, tuple] = {}  # id -> (firma, objetos)
        self._checked = 0.0
        logger = logging.getLogger()
        for old in [h for h in logger.handlers if isinstance(h, addons.LogHandler)]:
            logger.removeHandler(old)
        logger.addHandler(addons.LogHandler(reporter.line))

    @property
    def names(self) -> set:
        return {ext.name for _, group in self._loaded.values() for ext in group}

    def enabled(self, hook: str, full: dict):
        """(objeto, configuración) de los activos que tienen ese hook."""
        everyone = [ext for _, group in self._loaded.values() for ext in group]
        for ext in sorted(everyone, key=lambda e: e._blackwire_meta["order"]):
            config = self._config(ext, full)
            if config["enabled"] and getattr(ext, hook, None):
                yield ext, config

    async def refresh(self, full: dict, force: bool = False) -> None:
        """Carga lo nuevo, recarga lo que cambió en disco y olvida lo borrado."""
        now = time.monotonic()
        if not force and now - self._checked < RELOAD_EVERY:
            return
        self._checked = now
        sources = {s.id: s for s in addons.discover(self.folder)}
        for gone in self._loaded.keys() - sources.keys():
            del self._loaded[gone]
        for source in sources.values():
            signature = source.signature()
            if source.id in self._loaded and self._loaded[source.id][0] == signature:
                continue
            again = source.id in self._loaded
            self._loaded[source.id] = (signature, [])
            try:
                module = addons.load(
                    source, lambda text, i=source.id: self.reporter.line(i, "INFO", text))
                meta = addons.metadata(source, module)
                group = addons.instances(source, module, meta)
                self._loaded[source.id] = (signature, group)
                if again:
                    self.reporter.line(source.id, "INFO", "Reloaded")
            except Exception:
                self._failed(source.id, "load")
                continue
            for ext in group if self.on_load else ():
                await self._run(ext, "on_load", full, self._config(ext, full), full)

    @staticmethod
    def _config(ext, full: dict) -> dict:
        stored = (full.get("extensions") or {}).get(ext.name)
        return effective_config(ext._blackwire_meta, stored)

    async def apply(self, hook: str, flow, full: dict) -> None:
        for ext, config in self.enabled(hook, full):
            await self._run(ext, hook, full, flow, config, full)

    async def _run(self, ext, hook: str, full: dict, *args) -> None:
        fn = getattr(ext, hook, None)
        if not fn:
            return
        start = time.perf_counter()
        try:
            await addons.call(fn, *args)
        except Exception:
            self._failed(ext.name, hook)
        if hook != "on_load":
            self.reporter.call(ext.name, (time.perf_counter() - start) * 1000)

    def _failed(self, addon: str, where: str) -> None:
        self.reporter.line(addon, "ERROR", f"{where} failed\n{own_traceback()}")


def own_traceback() -> str:
    """Traza de la excepción actual, desde el archivo del addon."""
    text = traceback.format_exc()
    lines = text.splitlines()
    here = str(Path(__file__).parent)
    # Los primeros marcos son de Blackwire: no ayudan a quien escribe el addon.
    for i, line in enumerate(lines):
        if line.startswith('  File "') and not line.startswith(f'  File "{here}'):
            return "\n".join([lines[0], *lines[i:]])
    return text.strip()
