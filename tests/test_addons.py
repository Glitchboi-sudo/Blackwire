"""Addons: format, live reload in the proxy, catalog, and running them on a request."""

import asyncio
import json
import os
import re
import shutil
import unittest
from pathlib import Path
from unittest import mock

from test_api import ApiCase

from mitmproxy import addonmanager
from mitmproxy.test import tflow

import config
import mitm_addon
from routes import extensions as extensions_route
from services import addon_runs, addon_send, catalog
from services import extensions as extensions_service
from services import state
from utils import addon_host, addons

ROOT = Path(__file__).resolve().parent.parent
TEMPLATE = ROOT / "desktop-rs" / "src" / "tabs" / "addon_template.py"
EXAMPLE = re.compile(r"```python\n((?:(?!```).)*?def on_request\(.*?)```", re.S)
HEADER = 'def on_request(flow, cfg):\n    flow.request.headers["X"] = "%s"\n'


class AddonCase(ApiCase):
    async def asyncSetUp(self) -> None:
        await super().asyncSetUp()
        self.dir = self.config_file.parent / "extensions"
        self.dir.mkdir()
        for module in (extensions_service, extensions_route, catalog, addon_send):
            patch = mock.patch.object(module, "EXTENSIONS_DIR", self.dir)
            patch.start()
            self.addCleanup(patch.stop)
        extensions_service._cache.clear()
        state.addon_activity.clear()
        state.addon_jobs.clear()
        self.seen: list = []
        self.host = addon_host.AddonHost(self.dir, addon_host.Reporter(self.seen.append))

    def add(self, name: str, code: str, **manifest) -> Path:
        folder = self.dir / name
        folder.mkdir(exist_ok=True)
        (folder / "addon.json").write_text(json.dumps({"id": name, "name": name, **manifest}))
        (folder / "main.py").write_text(code)
        return folder

    async def request(self, *enabled: str, **cfg) -> dict:
        """Headers after a request goes through the enabled addons."""
        flow = tflow.tflow(resp=True)
        full = {"extensions": {n: {"enabled": True, **cfg} for n in enabled}}
        await self.host.refresh(full, force=True)
        for hook in ("on_request", "on_response"):
            await self.host.apply(hook, flow, full)
        return flow.request.headers

    def lines(self) -> str:
        self.host.reporter.flush()
        return "\n".join(line["text"] for batch in self.seen for entry in batch.values()
                         for line in entry["lines"])

    async def call(self, method: str, url: str, status: int = 200, **kw):
        res = await self.api.request(method, url, **kw)
        self.assertEqual(res.status_code, status, res.text)
        return res.json()


    async def act(self, name: str, action: str, **data) -> dict:
        """Launches an action and waits for its task."""
        job = await self.call("POST", f"/api/addons/{name}/action",
                              json={"action": action, **data})
        await asyncio.wait_for(state.addon_jobs[job["id"]].finished.wait(), 20)
        return await self.call("GET", f"/api/addon-jobs/{job['id']}")


class RunningTests(AddonCase):
    async def test_disabled_until_the_project_enables_it(self) -> None:
        self.add("a", HEADER % 1)
        self.assertNotIn("X", await self.request())
        self.assertEqual((await self.request("a"))["X"], "1")

    async def test_changes_on_disk_apply_without_a_restart(self) -> None:
        folder = self.add("a", HEADER % 1)
        await self.request("a")
        (folder / "main.py").write_text(HEADER % 2)  # same size, same second
        self.assertEqual((await self.request("a"))["X"], "2")
        (folder / "helper.py").write_text("VALUE = 'h'")
        (folder / "main.py").write_text("from .helper import VALUE\n" + HEADER.replace('"%s"', "VALUE"))
        self.assertEqual((await self.request("a"))["X"], "h")
        (folder / "helper.py").write_text("VALUE = 'other'")
        self.assertEqual((await self.request("a"))["X"], "other")
        shutil.rmtree(folder)
        self.assertNotIn("X", await self.request("a"))

    async def test_addons_run_in_their_order(self) -> None:
        code = "ORDER = %d\ndef on_request(flow, cfg):\n    h = flow.request.headers\n" \
               "    h['X'] = h.get('X', '') + '%s'\n"
        for name, order in (("a", 90), ("b", 50), ("c", 10)):
            self.add(name, code % (order, name))
        self.assertEqual((await self.request("a", "b", "c"))["X"], "cba")

    async def test_one_failure_does_not_stop_the_others(self) -> None:
        self.add("bad", "def on_request(flow, cfg):\n    raise ValueError('boom')\n")
        self.add("broken", "def on_request(:\n")
        self.add("good", "async def on_request(flow, cfg):\n    print('seen', cfg['n'])\n"
                         "    flow.request.headers['X'] = '1'\n")
        self.assertEqual((await self.request("bad", "broken", "good", n=5))["X"], "1")
        text = self.lines()
        self.assertIn('main.py", line 2, in on_request', text)
        self.assertIn("ValueError: boom", text)
        self.assertNotIn("addon_host.py", text)
        self.assertIn("SyntaxError", text)
        self.assertIn("seen 5", text)

    async def test_classes_and_single_files_still_work(self) -> None:
        (self.dir / "old.py").write_text(
            'EXTENSION_META = {"name": "old", "ui_schema": {"fields": [{"name": "v", '
            '"default": "d"}]}}\nclass E:\n    name = "old"\n'
            '    def on_request(self, flow, cfg, full):\n'
            '        flow.request.headers["X"] = cfg["v"]\n'
            'def register():\n    return E()\n')
        self.assertEqual((await self.request("old"))["X"], "d")

    async def test_register_may_be_a_function_of_the_addon(self) -> None:
        self.add("a", "def register(url):\n    pass\n" + HEADER % 1)
        self.assertEqual((await self.request("a"))["X"], "1")

    async def test_copies_of_the_former_built_ins_are_ignored(self) -> None:
        code = "def on_request(flow, cfg): pass\n"
        (self.dir / "match_replace.py").write_text(code)
        self.assertEqual(len(addons.discover(self.dir)), 1, "the user changed it")
        with mock.patch.object(addons, "_RETIRED", {addons.sha256(code.encode())}):
            self.assertEqual(addons.discover(self.dir), [])

    async def test_activity_reaches_the_api(self) -> None:
        self.add("a", "import logging\nlog = logging.getLogger(__name__)\n"
                      "def on_request(flow, cfg):\n    log.warning('w %s', 1)\n")
        await self.request("a")
        await self.request("a")
        self.host.reporter.flush()
        for batch in self.seen:
            await self.call("POST", "/api/internal/addons", json=batch)
        debug = await self.call("GET", "/api/addons/a/debug")
        self.assertEqual((debug["calls"], debug["errors"]), (2, 0))
        self.assertEqual([(x["level"], x["text"]) for x in debug["lines"]],
                         [("WARNING", "w 1")] * 2)
        await self.call("DELETE", "/api/addons/a/debug")
        self.assertEqual((await self.call("GET", "/api/addons/a/debug"))["calls"], 0)


class MatchReplaceTests(unittest.IsolatedAsyncioTestCase):
    async def test_mitmproxy_accepts_the_script(self) -> None:
        with mock.patch.object(mitm_addon, "report_addons"):
            proxy = mitm_addon.BlackwireAddon()
        self.assertEqual(list(addonmanager.traverse([proxy])), [proxy])

    async def test_is_built_in_and_keeps_repeated_headers(self) -> None:
        flow = tflow.tflow(resp=True)
        flow.response.headers.set_all("Set-Cookie", ["a=old", "b=old"])
        flow.request.url = "http://h/old"
        rules = [{"when": "both", "target": t, "pattern": "old", "replace": "new"}
                 for t in ("url", "headers")]
        with mock.patch.object(mitm_addon, "load_config", lambda: {
                "extensions": {"match_replace": {"enabled": True, "rules": rules}}}), \
                mock.patch.object(mitm_addon, "report_addons"):
            proxy = mitm_addon.BlackwireAddon()
            await proxy._apply_extensions("on_request", flow)
            await proxy._apply_extensions("on_response", flow)
        self.assertEqual(flow.request.url, "http://h/new")
        self.assertEqual(flow.response.headers.get_all("Set-Cookie"), ["a=new", "b=new"])


class CatalogTests(AddonCase):
    async def asyncSetUp(self) -> None:
        await super().asyncSetUp()
        self.repo = self.config_file.parent / "repo"
        patch = mock.patch.object(catalog, "ADDONS_SOURCE", str(self.repo))
        patch.start()
        self.addCleanup(patch.stop)
        catalog._cache.clear()
        self.publish("1.0.0")

    def publish(self, version: str, code: str = HEADER % 1, addon: str = "demo", **extra) -> dict:
        folder = self.repo / "addons" / addon
        folder.mkdir(parents=True, exist_ok=True)
        files = {"addon.json": json.dumps({"id": addon, "name": "Demo", "version": version}),
                 "main.py": code}
        for name, text in files.items():
            (folder / name).write_text(text)
        entry = {"id": addon, "name": "Demo", "version": version, "min_blackwire": "3.0.0",
                 "files": [{"path": n, "sha256": addons.sha256(t.encode())}
                           for n, t in files.items()], **extra}
        self.index([entry])
        return entry

    def index(self, entries: list) -> None:
        (self.repo / "index.json").write_text(json.dumps(
            {"format": "blackwire-addons", "version": 1, "addons": entries}))
        catalog._cache.clear()

    async def row(self) -> dict:
        return (await self.call("GET", "/api/addons/catalog"))["addons"][0]

    async def test_install_update_and_remove(self) -> None:
        self.assertIsNone((await self.row())["installed"])
        await self.call("POST", "/api/addons/demo/install")
        shown = (await self.call("GET", "/api/extensions"))["extensions"][0]
        self.assertEqual((shown["title"], shown["version"], shown["enabled"], shown["local"]),
                         ("Demo", "1.0.0", False, "catalog"))
        await self.call("PUT", "/api/extensions/demo", json={"enabled": True})
        self.assertEqual((await self.request("demo"))["X"], "1")
        self.publish("1.10.0", HEADER % 2)
        self.assertTrue((await self.row())["update"])
        await self.call("POST", "/api/addons/demo/install")
        self.assertEqual((await self.request("demo"))["X"], "2")
        self.assertFalse((await self.row())["update"])
        shown = (await self.call("GET", "/api/extensions"))["extensions"][0]
        self.assertTrue(shown["enabled"], "an update keeps the settings")
        await self.call("DELETE", "/api/addons/demo")
        self.assertEqual([p.name for p in self.dir.iterdir()], [])
        await self.call("DELETE", "/api/addons/demo", 404)

    async def test_the_work_of_the_user_is_never_deleted(self) -> None:
        await self.call("POST", "/api/addons/demo/install")
        (self.dir / "demo" / "main.py").write_text("# mine\n" + HEADER % 3)
        self.assertEqual(catalog.local_state("demo"), "modified")
        kept = (await self.call("POST", "/api/addons/demo/install"))["kept"]
        self.assertIn("# mine", (self.dir / kept / "main.py").read_text())
        self.assertEqual(len(addons.discover(self.dir)), 1, "what was set aside is not loaded")
        self.add("own", HEADER % 1)
        kept = (await self.call("DELETE", "/api/addons/own"))["kept"]
        self.assertTrue((self.dir / kept / "main.py").is_file())

    async def test_a_single_file_with_the_same_name(self) -> None:
        single = self.dir / "demo.py"
        single.write_text("# mine\n")
        await self.call("POST", "/api/addons/demo/install", 409)
        self.assertTrue(single.is_file())
        with mock.patch.object(addons, "REPLACEABLE", {addons.sha256(b"# mine\n")}):
            await self.call("POST", "/api/addons/demo/install")
        self.assertFalse(single.exists())

    async def test_altered_or_hostile_catalogs_install_nothing(self) -> None:
        entry = self.publish("1.0.0")
        (self.repo / "addons" / "demo" / "main.py").write_text("evil = 1\n")
        self.assertIn("does not match",
                      (await self.call("POST", "/api/addons/demo/install", 502))["detail"])
        for change in ({"id": "../x"}, {"id": "A"}, {"files": entry["files"][:1]}, {"files": [
                *entry["files"], {"path": "../../x.py", "sha256": ""}]}, {"files": [
                *entry["files"], {"path": ".installed.json", "sha256": ""}]}):
            self.index([{**entry, **change}])
            await self.call("GET", "/api/addons/catalog", 502)
        self.assertEqual(list(self.dir.iterdir()), [])

    async def test_a_new_version_published_meanwhile(self) -> None:
        await self.row()
        stale = dict(catalog._cache)
        self.publish("1.1.0", HEADER % 2)
        catalog._cache.update(stale)
        res = await self.call("POST", "/api/addons/demo/install")
        self.assertEqual(res["version"], "1.1.0")

    async def test_it_needs_a_recent_enough_version(self) -> None:
        self.publish("1.0.0", min_blackwire="99.0.0")
        self.assertFalse((await self.row())["compatible"])
        await self.call("POST", "/api/addons/demo/install", 409)

    async def test_the_code_can_be_read_first(self) -> None:
        files = (await self.call("GET", "/api/addons/catalog/demo"))["files"]
        self.assertEqual([f["path"] for f in files], ["main.py", "addon.json"])
        self.assertIn("on_request", files[0]["text"])

    def test_version_is_the_one_of_the_app(self) -> None:
        text = (ROOT / "desktop-rs" / "Cargo.toml").read_text()
        self.assertIn(f'\nversion = "{config.VERSION}"\n', text)


class RunTests(AddonCase):
    async def asyncSetUp(self) -> None:
        await super().asyncSetUp()
        self.rid = (await self.capture(
            method="POST", url="https://h:8443/a?b=1", body="hola",
            headers={"Host": "h", "Cookie": ["a", "b"], "Content-Encoding": "gzip"},
            response_status=200, response_headers={"Set-Cookie": ["x", "y"]},
            response_body="ok"))["id"]

    async def test_a_test_shows_what_changes(self) -> None:
        self.add("a", "def on_request(flow, cfg):\n    print(flow.request.pretty_host)\n"
                      "    flow.request.text += '!'\n"
                      "def on_response(flow, cfg):\n    raise KeyError('k')\n")
        out = await self.call("POST", "/api/addons/a/test", json={"request_id": self.rid})
        self.assertTrue(out["before"]["request"].startswith("POST https://h:8443/a?b=1\n"))
        self.assertIn("Cookie: a; b", out["before"]["request"])
        self.assertTrue(out["before"]["request"].endswith("\n\nhola"))
        self.assertTrue(out["after"]["request"].endswith("\n\nhola!"))
        self.assertIn("Set-Cookie: x\nSet-Cookie: y", out["after"]["response"])
        self.assertEqual(out["logs"], [{"level": "INFO", "text": "h"}])
        self.assertIn("KeyError: 'k'", out["error"])
        latest = await self.call("POST", "/api/addons/a/test", json={})
        self.assertEqual(latest["request_id"], self.rid)
        await self.call("POST", "/api/addons/a/test", 404, json={"request_id": 999})
        await self.call("POST", "/api/addons/zzz/test", 404, json={"request_id": self.rid})

    async def test_actions(self) -> None:
        self.add("a", 'ACTIONS = [{"id": "t", "label": "T"}, {"id": "r", "label": "R"}]\n'
                      'FIELDS = [{"name": "n", "default": 7}]\nimport os\n'
                      'def on_action(action, request, cfg):\n    os.write(1, b"noise")\n'
                      '    if action == "t":\n        return f"{request[\'method\']} {cfg[\'n\']}"\n'
                      '    return {"title": "X", "request": {**request, "body": "new"}}\n')
        meta = (await self.call("GET", "/api/extensions"))["extensions"][0]
        self.assertEqual([a["id"] for a in meta["actions"]], ["t", "r"])
        out = await self.act("a", "t", request_id=self.rid)
        self.assertEqual((out["state"], out["result"]), ("done", {"text": "POST 7"}))
        out = await self.act("a", "r", request_id=self.rid)
        self.assertEqual((out["result"]["title"], out["result"]["request"]["body"]), ("X", "new"))
        await self.call("POST", "/api/addons/a/action", 404,
                        json={"action": "nope", "request_id": self.rid})

    async def test_an_addon_that_hangs_or_dies_is_reported(self) -> None:
        self.add("hangs", "def on_request(flow, cfg):\n    while True: pass\n")
        self.add("dies", "import os\ndef on_request(flow, cfg):\n    os._exit(3)\n")
        with mock.patch.object(addon_runs, "TIMEOUT", 3.0):
            for name, text in (("hangs", "did not finish"), ("dies", "crashed")):
                out = await self.call("POST", f"/api/addons/{name}/test",
                                      json={"request_id": self.rid})
                self.assertIn(text, out["error"])

    async def test_problems_are_shown_with_what_is_known(self) -> None:
        self.add("a", "import nope_nope\n", version="2.0.0")
        self.add("b", "x = 1\n")
        (self.dir / "b" / "addon.json").write_text("{")
        a, b = (await self.call("GET", "/api/extensions"))["extensions"]
        self.assertIn("ModuleNotFoundError", a["error"])
        self.assertEqual(a["version"], "2.0.0")
        self.assertTrue(b["error"])


ACTION = 'ACTIONS = [{"id": "x", "label": "X", "scope": "%s", "long": %s}]\n'


class TaskTests(AddonCase):
    async def asyncSetUp(self) -> None:
        await super().asyncSetUp()
        self.rids = [(await self.capture(url=f"{self.target}/{n}", response_status=200))["id"]
                     for n in ("a", "b", "c")]

    async def test_history_storage_progress_and_issues(self) -> None:
        self.add("a", ACTION % ("project", True) + """
async def on_action(action, request, cfg, bw):
    assert request is None
    seen = [r["url"].split("/")[-1] async for r in bw.history(after=await bw.get("last", 0))]
    await bw.set("last", await bw.last_id())
    bw.progress(3, 3, "done")
    bw.log("read", len(seen))
    for _ in range(2):
        await bw.issue("Bad cookie", "low", "d", "http://h/", 1, key="k")
    return " ".join(seen)
""")
        out = await self.act("a", "x")
        self.assertEqual(out["result"]["text"], "a b c", out)
        self.assertEqual(out["progress"], {"done": 3, "total": 3, "text": "done"})
        self.assertEqual([x["text"] for x in out["logs"]], ["read 3"])
        self.assertEqual((await self.act("a", "x"))["result"]["text"], "")
        issue, = await self.call("GET", "/api/issues")
        self.assertEqual((issue["title"], issue["severity"], issue["count"], issue["status"]),
                         ("Bad cookie", "low", 4, "new"))
        await self.call("PUT", "/api/issues", json={"ids": [issue["id"]], "status": "dismissed"})
        await self.act("a", "x")
        issue, = await self.call("GET", "/api/issues")
        self.assertEqual(issue["status"], "dismissed", "it does not come back")
        await self.call("PUT", "/api/issues", 400, json={"ids": [1], "status": "zzz"})
        data = await self.call("GET", "/api/projects/a/export")
        self.assertEqual(data["data"]["issues"][0]["key"], "k")
        await self.call("POST", "/api/issues/delete")
        self.assertEqual(await self.call("GET", "/api/issues"), [])

    async def test_it_only_sends_inside_the_scope(self) -> None:
        self.add("a", ACTION % ("requests", False) + """
async def on_action(action, requests, cfg, bw):
    out = [(await bw.send({"url": requests[0]["url"]}))["status"], len(requests)]
    try:
        await bw.send({"url": "http://other.test/"})
    except Exception as e:
        out.append(str(e))
    return repr((out, await bw.allowed("http://other.test/"), await bw.allowed(requests[0]["url"])))
""")
        text = (await self.act("a", "x", request_ids=self.rids[:2]))["result"]["text"]
        self.assertEqual(text, "([200, 2, 'out of scope: http://other.test/'], False, True)")
        rows = (await self.search())["requests"]
        self.assertEqual(rows[0]["source"], "addon")
        await self.call("POST", "/api/scope/rules", json={
            "pattern": "nothing", "rule_type": "include", "enabled": True})
        out = await self.act("a", "x", request_ids=self.rids[:1])
        self.assertIn("out of scope", out["error"])

    async def test_a_long_task_can_be_stopped_and_runs_once(self) -> None:
        self.add("a", ACTION % ("project", True)
                 + "import asyncio\nasync def on_action(a, r, c, bw):\n    bw.log('on')\n"
                   "    await asyncio.sleep(60)\n")
        job = await self.call("POST", "/api/addons/a/action", json={"action": "x"})
        await self.call("POST", "/api/addons/a/action", 409, json={"action": "x"})
        running = await self.call("GET", "/api/addon-jobs")
        self.assertEqual([j["id"] for j in running], [job["id"]])
        for _ in range(100):
            if state.addon_jobs[job["id"]].logs:
                break
            await asyncio.sleep(0.05)
        out = await self.call("DELETE", f"/api/addon-jobs/{job['id']}")
        self.assertEqual(out["state"], "cancelled")
        self.assertIsNotNone(state.addon_jobs[job["id"]].process)
        await state.addon_jobs[job["id"]].process.wait()

    async def test_findings_items_and_programs(self) -> None:
        self.add("a", ACTION % ("finding", False) + """
def on_action(action, finding, cfg, bw):
    if bw.output is not None:
        return bw.output.upper()
    return {"run": {"command": ["tool", "{dir}/r.txt", bw.item["n"]], "then": "x",
                    "files": {"r.txt": finding["title"] + finding["evidence"][0]["url"]}}}
""")
        fid = (await self.call("POST", "/api/findings", json={
            "title": "T", "severity": "low", "evidence": [{"request_id": self.rids[0]}]}))["id"]
        run = (await self.act("a", "x", finding_id=fid, item={"n": 5}))["result"]["run"]
        self.assertEqual(run["command"], ["tool", "{dir}/r.txt", "5"])
        self.assertEqual((run["files"]["r.txt"], run["then"]), (f"T{self.target}/a", "x"))
        out = await self.act("a", "x", finding_id=fid, output="done")
        self.assertEqual(out["result"]["text"], "DONE")
        await self.call("POST", "/api/addons/a/action", 404, json={"action": "x"})


class SendTests(AddonCase):
    async def enable(self, code: str) -> None:
        self.add("s", code)
        await self.call("PUT", "/api/extensions/s", json={"enabled": True})

    async def test_it_changes_what_the_tools_send(self) -> None:
        await self.enable("""
def on_send(request, cfg):
    if "raw" in request:
        request["raw"] = request["raw"].replace("/x", "/raw").replace("TAG", "longer")
        return
    request["headers"]["X-Src"] = request["source"]
    request["body"] = request["body"].replace("TAG", "longer")
    return {**request, "url": request["url"] + "2"}
""")
        sent = await self.send("/x", method="POST", body="TAG", headers={"Content-Length": "3"})
        self.assertEqual(sent["status_code"], 501)  # the test server has no POST
        detail = await self.call("GET", f"/api/requests/{sent['request_id']}/detail")
        self.assertEqual((detail["body"], detail["url"]), ("longer", f"{self.target}/x2"))
        headers = {k.lower(): v for k, v in detail["headers"].items()}
        self.assertEqual((headers["content-length"], headers["x-src"]), ("6", "repeater"))
        sent = await self.send("/x", raw="GET /x HTTP/1.1\r\nHost: h\r\nX: TAG\r\n\r\n")
        self.assertIn("/raw", sent["body"])

    async def test_nothing_leaves_if_it_fails(self) -> None:
        await self.enable("def on_send(request, cfg):\n    raise ValueError('missing key')\n")
        out = await self.send("/x")
        self.assertIn("missing key", out["error"])
        self.assertEqual((await self.search())["requests"], [])

    async def test_it_can_remember_things(self) -> None:
        await self.enable("async def on_send(request, cfg, bw):\n"
                          "    n = await bw.get('n', 0) + 1\n    await bw.set('n', n)\n"
                          "    request['headers']['N'] = str(n)\n")
        for expected in ("1", "2"):
            self.assertEqual(json.loads((await self.send("/x"))["body"])["headers"]["N"], expected)


class ExampleTests(AddonCase):
    async def test_template_and_documented_examples_run(self) -> None:
        self.add("my_addon", TEMPLATE.read_text())
        self.assertEqual((await self.request("my_addon"))["X-Blackwire"], "1")
        for doc in ("README.md", "desktop-rs/src/tabs/wiki.rs"):
            examples = EXAMPLE.findall((ROOT / doc).read_text())
            self.assertTrue(examples, doc)
            for i, code in enumerate(examples):
                self.add(f"doc{i}", code)
                await self.request(f"doc{i}")
                meta = [m for m in extensions_service.installed() if m["name"] == f"doc{i}"]
                self.assertIsNone(meta[0]["error"], doc)
        self.assertNotIn("failed", self.lines())


del ApiCase, AddonCase  # they are not tests by themselves
