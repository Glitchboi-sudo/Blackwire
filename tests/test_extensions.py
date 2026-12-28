"""The extension system: defaults, errors, and the examples given to users."""

import re
import sys
import tempfile
import time
import unittest
from pathlib import Path
from unittest import mock

ROOT = Path(__file__).resolve().parent.parent
sys.path.insert(0, str(ROOT / "backend"))

from mitmproxy.test import tflow  # noqa: E402

import mitm_addon  # noqa: E402
from routes import extensions as extensions_route  # noqa: E402
from services import state  # noqa: E402
from utils import extensions_loader  # noqa: E402

TEMPLATE = ROOT / "desktop-rs" / "src" / "tabs" / "extension_template.py"
EXAMPLE = re.compile(r"```python\n((?:(?!```).)*?def register\(.*?)```", re.S)


class ExtensionTests(unittest.IsolatedAsyncioTestCase):
    def setUp(self) -> None:
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.dir = Path(tmp.name)
        self.stored: dict = {}
        self.warnings: list = []
        log = mock.Mock(warning=self.warnings.append)
        for target, name, value in (
            (mitm_addon, "EXTENSIONS_DIR", self.dir),
            (mitm_addon, "load_config", lambda: {"extensions": self.stored}),
            (mitm_addon, "_alog", log),
            (extensions_loader, "EXTENSIONS_DIR", self.dir),
            (state, "extensions_config", self.stored),
            (state, "current_project", "demo"),
            (state, "proxy_process", None),
        ):
            patch = mock.patch.object(target, name, value)
            patch.start()
            self.addCleanup(patch.stop)

    def add(self, name: str, code: str) -> None:
        (self.dir / f"{name}.py").write_text(code)

    def request(self):
        """Headers after a request goes through every extension."""
        flow = tflow.tflow()
        mitm_addon.BlackwireAddon()._apply_extensions("on_request", flow)
        return flow.request.headers

    async def listed(self) -> dict:
        res = await extensions_route.get_extensions()
        return {e["name"]: e for e in res["extensions"]}

    async def test_an_extension_without_settings_is_off_as_shown(self) -> None:
        self.add("a", 'class E:\n    name = "a"\n    def on_request(self, flow, cfg, full):\n'
                      '        flow.request.headers["X-A"] = "1"\n'
                      'def register():\n    return E()\n')
        self.assertNotIn("X-A", self.request())
        self.assertFalse((await self.listed())["a"]["enabled"])
        self.stored["a"] = {"enabled": True}
        self.assertEqual(self.request()["X-A"], "1")
        self.assertTrue((await self.listed())["a"]["enabled"])

    async def test_template_works_with_its_defaults(self) -> None:
        self.add("my_extension", TEMPLATE.read_text())
        self.stored["my_extension"] = {"enabled": True}
        self.assertEqual(self.request()["X-Blackwire"], "1")
        meta = (await self.listed())["my_extension"]
        self.assertEqual(meta["config"]["header"], "X-Blackwire")
        self.assertIsNone(meta["error"])
        self.stored["my_extension"]["host"] = "other.test"
        self.assertNotIn("X-Blackwire", self.request())

    async def test_documented_examples_load_and_run(self) -> None:
        docs = [ROOT / "README.md", ROOT / "desktop-rs" / "src" / "tabs" / "wiki.rs"]
        examples = [m for doc in docs for m in EXAMPLE.findall(doc.read_text())]
        self.assertGreaterEqual(len(examples), 2)
        for i, code in enumerate(examples):
            self.add(f"e{i}", code)
        listed = await self.listed()
        for name, meta in listed.items():
            self.assertIsNone(meta["error"], name)
            self.stored[name] = {"enabled": True}
        self.request()
        self.assertEqual(self.warnings, [])

    async def test_problems_are_reported(self) -> None:
        self.add("syntax", "def (")
        self.add("empty", 'EXTENSION_META = {"name": "empty"}')
        self.add("other", 'EXTENSION_META = {"name": "x"}\nclass E:\n    name = "y"\n'
                          'def register():\n    return E()\n')
        listed = await self.listed()
        self.assertIn("SyntaxError", listed["syntax"]["error"])
        self.assertIn("register()", listed["empty"]["error"])
        self.request()
        self.assertTrue(any("other.py" in w for w in self.warnings), self.warnings)

    async def test_a_change_after_starting_the_proxy_needs_a_restart(self) -> None:
        self.add("a", "def register():\n    return None\n")
        self.assertFalse((await self.listed())["a"]["needs_restart"])
        running = mock.Mock(poll=lambda: None)
        with mock.patch.object(state, "proxy_process", running):
            for started, expected in ((time.time() + 60, False), (time.time() - 60, True)):
                with mock.patch.object(state, "proxy_started_at", started):
                    self.assertEqual((await self.listed())["a"]["needs_restart"], expected)


if __name__ == "__main__":
    unittest.main()
