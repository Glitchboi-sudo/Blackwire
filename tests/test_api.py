"""Regression tests for the API: access control, projects, history and session.

Each class runs on its own data directory and never opens a network port except a
local echo server.
"""

import asyncio
import json
import sys
import tempfile
import threading
import unittest
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from unittest import mock

sys.path.insert(0, str(Path(__file__).resolve().parent.parent / "backend"))

import httpx  # noqa: E402

import config  # noqa: E402
import db  # noqa: E402
import main  # noqa: E402
from routes import export_import, internal, projects, scope, search  # noqa: E402
from services import (capture, guard, proxy_control, relogin,  # noqa: E402
                      session_vars, settings, state)


class Target(BaseHTTPRequestHandler):
    """Echoes what it receives; /login sets a cookie, /jump redirects."""

    def do_GET(self) -> None:
        self.send_response(302 if self.path == "/jump" else 200)
        if self.path == "/jump":
            self.send_header("Location", "/end")
        if self.path == "/login":
            self.send_header("Set-Cookie", "sid=abc; Path=/")
        body = json.dumps({"path": self.path, "token": "tok-1",
                           "headers": dict(self.headers)}).encode()
        self.send_header("Content-Type", "application/json; charset=utf-8")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def log_message(self, *_args) -> None:
        pass


class ApiCase(unittest.IsolatedAsyncioTestCase):
    async def asyncSetUp(self) -> None:
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        root = Path(tmp.name)
        self.config_file = root / "proxy.json"
        path = lambda name: root / "projects" / name  # noqa: E731
        database = lambda name: path(name) / "blackwire.db"  # noqa: E731
        patches = [(proxy_control, "PROXY_CONFIG_PATH", self.config_file),
                   (state, "CURRENT_PROJECT_FILE", root / "current"),
                   (state, "current_project", None), (state, "scope_rules", []),
                   (state, "extensions_config", {}),
                   (state, "intercept_enabled", False)]
        for module in (config, db, projects, export_import):
            patches.append((module, "get_project_path", path))
        for module in (config, db, export_import, internal, scope, search, capture,
                       session_vars, settings, relogin):
            patches.append((module, "get_project_db", database))
        for target, name, value in patches:
            patch = mock.patch.object(target, name, value)
            patch.start()
            self.addCleanup(patch.stop)
        for module in (projects, export_import):
            git = mock.patch.object(module, "GitManager")
            git.start().return_value.init_repo = mock.AsyncMock()
            self.addCleanup(git.stop)
        for cache in (session_vars._rules, session_vars._values, session_vars._loaded,
                      settings._cache, relogin._paused):
            cache.clear()
        self.api = httpx.AsyncClient(
            transport=httpx.ASGITransport(app=main.app), base_url="http://127.0.0.1")
        self.addAsyncCleanup(self.api.aclose)
        for name in ("a", "b"):
            await self.api.post("/api/projects", json={"name": name})
        await self.api.post("/api/projects/a/select")
        server = ThreadingHTTPServer(("127.0.0.1", 0), Target)
        threading.Thread(target=server.serve_forever, args=(0.02,), daemon=True).start()
        self.addCleanup(server.server_close)
        self.addCleanup(server.shutdown)
        self.target = f"http://127.0.0.1:{server.server_port}"

    async def capture(self, **extra) -> dict:
        data = {"method": "GET", "url": "https://h/x", "headers": {}, **extra}
        return (await self.api.post("/api/internal/request", json=data)).json()

    async def search(self, **extra) -> dict:
        body = {"page": 1, "page_size": 100, **extra}
        return (await self.api.post("/api/requests/search", json=body)).json()

    async def send(self, path: str, **extra) -> dict:
        body = {"method": "GET", "url": self.target + path, "headers": {}, **extra}
        return (await self.api.post("/api/repeater/send-raw", json=body)).json()


class GuardTests(ApiCase):
    async def test_web_pages_are_rejected_without_a_token(self) -> None:
        for headers in ({"Origin": "https://evil.example"}, {"Origin": "null"},
                        {"Host": "rebind.evil.example:5000"}):
            res = await self.api.get("/api/requests", headers=headers)
            self.assertEqual(res.status_code, 403, headers)
            self.assertNotIn("access-control-allow-origin", res.headers)
        for host in ("localhost:5000", "127.0.0.1:5000", "[::1]:5000", "10.0.0.4"):
            res = await self.api.get("/api/requests", headers={"Host": host})
            self.assertEqual(res.status_code, 200, host)

    def test_token_is_required_everywhere_but_the_root(self) -> None:
        def code(path: str, kind: str = "http", **headers) -> int:
            pairs = [(k.replace("_", "-").encode(), v.encode())
                     for k, v in headers.items()]
            scope = {"type": kind, "path": path, "method": "GET", "headers": pairs}
            return guard.rejection(scope, token="secret")

        self.assertEqual(code("/"), 0)
        self.assertEqual(code("/api/requests"), 401)
        self.assertEqual(code("/api/internal/request"), 401)
        self.assertEqual(code("/ws", "websocket"), 401)
        self.assertEqual(code("/api/requests", x_blackwire_token="bad"), 401)
        self.assertEqual(code("/api/requests", x_blackwire_token="secret"), 0)
        self.assertEqual(code("/ws", "websocket", x_blackwire_token="secret"), 0)

    async def test_a_ticket_opens_only_its_page(self) -> None:
        res = await self.api.post("/api/tickets",
                                  json={"path": "/api/requests/7/render"})
        query = res.json()["url"].split("?")[1].encode()

        def code(path: str, method: str = "GET") -> int:
            return guard.rejection({"type": "http", "path": path, "method": method,
                                    "query_string": query}, token="secret")

        self.assertEqual(code("/api/requests/7/render"), 0)
        self.assertEqual(code("/api/requests/8/render"), 401)
        self.assertEqual(code("/api/requests/7/render", "POST"), 401)
        res = await self.api.post("/api/tickets", json={"path": "/api/requests"})
        self.assertEqual(res.status_code, 400)

    async def test_captured_pages_are_sandboxed_and_escaped(self) -> None:
        evil = "</script><script>alert(1)</script>"
        rid = (await self.capture(url=f"https://h/{evil}", body=evil,
                                  response_body=evil, response_status=200))["id"]
        for page in ("render", "replay"):
            res = await self.api.get(f"/api/requests/{rid}/{page}")
            policy = res.headers["content-security-policy"]
            self.assertIn("sandbox", policy)
            self.assertNotIn("allow-same-origin", policy)
        self.assertNotIn("alert(1)</script>", res.text)


class ProjectTests(ApiCase):
    def proxy_config(self) -> dict:
        return json.loads(self.config_file.read_text())

    async def test_selecting_a_project_updates_the_proxy(self) -> None:
        await self.api.post("/api/scope/rules", json={"pattern": "a.com"})
        self.assertEqual(len(self.proxy_config()["scope_rules"]), 1)
        await self.api.post("/api/projects/b/select")
        self.assertEqual(self.proxy_config()["project"], "b")
        self.assertEqual(self.proxy_config()["scope_rules"], [])

    async def test_a_late_response_stays_in_its_project(self) -> None:
        await self.api.post("/api/projects/b/select")
        self.assertEqual((await self.capture(project="a"))["status"], "received")
        self.assertEqual((await self.search())["total"], 0)
        await self.api.post("/api/projects/a/select")
        self.assertEqual((await self.search())["total"], 1)

    async def test_a_deleted_project_is_not_recreated(self) -> None:
        await self.api.delete("/api/projects/b")
        self.assertEqual((await self.capture(project="b"))["status"], "no_project")
        self.assertEqual((await self.capture(project="../b"))["status"], "no_project")


class HistoryTests(ApiCase):
    async def test_live_updates_only_return_new_rows(self) -> None:
        ids = [(await self.capture(url=f"https://h/{i}"))["id"] for i in range(3)]
        res = await self.search(after_id=ids[0])
        self.assertEqual([r["id"] for r in res["requests"]], [ids[2], ids[1]])
        self.assertEqual(res["total"], 2)

    async def test_annotations_are_listed_and_filtered(self) -> None:
        rid = (await self.capture())["id"]
        await self.capture()
        res = await self.api.put(f"/api/requests/{rid}/annotate",
                                 json={"tags": ["idor", " sesión ", "idor", ""],
                                       "notes": "ver"})
        self.assertEqual(res.status_code, 200)
        ast = {"type": "comparison", "namespace": "req", "field": "tag",
               "operator": "cont", "value": "sesión"}
        rows = (await self.search(ast=ast))["requests"]
        self.assertEqual([r["id"] for r in rows], [rid])
        self.assertEqual(rows[0]["tags"], ["idor", "sesión"])
        self.assertEqual(rows[0]["notes"], "ver")
        res = await self.api.put("/api/requests/999/annotate", json={"notes": "x"})
        self.assertEqual(res.status_code, 404)

    async def test_websocket_frames_page_both_ways(self) -> None:
        for i in range(12):
            await self.capture(url="wss://h/ws", body=str(i),
                               request_type="websocket", response_body="↓")

        async def frames(**params) -> list:
            res = await self.api.get("/api/websocket/frames",
                                     params={"url": "wss://h/ws", "limit": 5, **params})
            return res.json()

        last = await frames()
        self.assertEqual([f["content"] for f in last], ["7", "8", "9", "10", "11"])
        before = await frames(before_id=last[0]["id"])
        self.assertEqual([f["content"] for f in before], ["2", "3", "4", "5", "6"])
        after = await frames(after_id=before[0]["id"])
        self.assertEqual([f["content"] for f in after], ["3", "4", "5", "6", "7"])

    async def test_an_old_database_is_migrated_and_exported(self) -> None:
        old = config.get_project_db("a")
        old.unlink()
        async with db.aiosqlite.connect(old) as conn:
            await conn.execute(
                "CREATE TABLE requests (id INTEGER PRIMARY KEY AUTOINCREMENT, "
                "method TEXT, url TEXT, headers TEXT, body TEXT, "
                "response_status INTEGER, response_headers TEXT, response_body TEXT, "
                "timestamp TEXT, request_type TEXT, tags TEXT, notes TEXT, "
                "saved INTEGER, in_scope INTEGER, hash TEXT UNIQUE)")
            await conn.execute(
                "INSERT INTO requests (method, url, headers, timestamp, request_type,"
                " saved, in_scope) VALUES ('GET', 'https://old/', '{}', 't', 'http',"
                " 1, 1)")
            await conn.commit()
        for _ in range(2):
            await self.api.post("/api/projects/a/select")
        await self.send("/new")
        rows = (await self.search())["requests"]
        self.assertEqual([r["source"] for r in rows], ["repeater", "proxy"])
        dump = (await self.api.get("/api/projects/a/export")).json()
        res = await self.api.post("/api/projects/b/import", json=dump)
        self.assertEqual(res.status_code, 200, res.text)
        await self.api.post("/api/projects/b/select")
        copied = (await self.search())["requests"]
        keys = ("source", "mime", "response_size", "duration_ms")
        self.assertEqual([[r[k] for k in keys] for r in copied],
                         [[r[k] for k in keys] for r in rows])


class ConcurrentWriteTests(ApiCase):
    async def test_simultaneous_captures_share_a_transaction(self) -> None:
        with mock.patch.object(capture, "_flush", wraps=capture._flush) as flush:
            results = await asyncio.gather(
                *(self.capture(url=f"https://h/{i}", capture_id=str(i % 40))
                  for i in range(50)),
                self.capture(project="b", url="https://h/b"))
        self.assertLess(flush.await_count, 25)
        ids = [r["id"] for r in results[:40]]
        self.assertEqual(len(set(ids)), 40)
        rows = (await self.search())["requests"]
        self.assertEqual({r["id"]: r["url"] for r in rows if r["id"] == ids[7]},
                         {ids[7]: "https://h/7"})

    async def test_a_failed_write_reaches_everyone_and_does_not_block(self) -> None:
        with mock.patch.object(capture, "_INSERT", "INSERT INTO nope VALUES (?)"):
            writes = [capture.store("a", {"method": "GET", "url": "u"}, True)
                      for _ in range(5)]
            results = await asyncio.gather(*writes, return_exceptions=True)
        self.assertTrue(all(isinstance(r, Exception) for r in results), results)
        self.assertEqual((await self.capture())["status"], "received")

    async def test_a_cancelled_writer_does_not_hang_the_rest(self) -> None:
        started = asyncio.Event()
        connect = capture.aiosqlite.connect

        def slow(*args, **kwargs):
            started.set()
            return connect(*args, **kwargs)

        data = {"method": "GET", "url": "u"}
        with mock.patch.object(capture.aiosqlite, "connect", slow):
            first = asyncio.create_task(capture.store("a", data, True))
            await started.wait()
            second = asyncio.create_task(capture.store("a", data, True))
            await asyncio.sleep(0)
            first.cancel()
            self.assertIsInstance(await asyncio.wait_for(second, 5), int)


class SenderTests(ApiCase):
    async def test_tool_traffic_is_recorded_with_its_source(self) -> None:
        await self.send("/x", source="intruder", headers=[["X-A", "1"], ["X-A", "2"]])
        await self.send("/y", record=False)
        row, = (await self.search())["requests"]
        self.assertEqual((row["source"], row["mime"]), ("intruder", "application/json"))
        self.assertGreater(row["response_size"], 0)
        detail = (await self.api.get(f"/api/requests/{row['id']}/detail")).json()
        self.assertEqual(detail["headers"]["X-A"], ["1", "2"])

    async def test_every_redirect_hop_is_recorded(self) -> None:
        res = await self.send("/jump", follow_redirects=True)
        self.assertEqual(res["status_code"], 200)
        rows = (await self.search())["requests"]
        self.assertEqual([r["response_status"] for r in rows], [200, 302])

    async def test_a_failed_send_is_recorded(self) -> None:
        res = await self.send("", url="http://127.0.0.1:9/")
        self.assertIn("error", res)
        self.assertEqual((await self.search())["total"], 1)

    async def test_macro_steps_share_cookies(self) -> None:
        steps = [{"method": "GET", "url": self.target + p, "headers": "{}", "body": ""}
                 for p in ("/login", "/me")]
        mid = (await self.api.post("/api/session/macros",
                                   json={"name": "m", "requests": steps})).json()["id"]
        res = await self.api.post(f"/api/session/macros/{mid}/execute")
        echoed = json.loads(res.json()["results"][1]["body"])["headers"]
        self.assertEqual(echoed["Cookie"], "sid=abc")


class SessionRuleTests(ApiCase):
    async def rule(self, **extra) -> int:
        rule = {"name": "r", "when": "response", "target": "body",
                "regex": r'"token": "([^"]+)"', "group": 1, "variable": "tok", **extra}
        res = await self.api.post("/api/session/rules", json=rule)
        return res.json()["id"]

    async def variables(self) -> dict:
        return (await self.api.get("/api/session/variables")).json()

    async def test_a_captured_value_is_used_by_the_tools(self) -> None:
        await self.rule()
        await self.capture(response_body='{"token": "live"}')
        self.assertEqual(await self.variables(), {"tok": "live"})
        res = await self.send("/{{tok}}/{{other}}", record=False,
                              headers={"X-T": "{{tok}}", "X-Ssti": "{{7*7}}"})
        echo = json.loads(res["body"])
        self.assertTrue(echo["path"].startswith("/live/"))
        self.assertEqual(echo["headers"]["X-T"], "live")
        self.assertEqual(echo["headers"]["X-Ssti"], "{{7*7}}")

    async def test_values_never_cross_projects_or_come_from_out_of_scope(self) -> None:
        await self.rule()
        await self.api.post("/api/scope/rules", json={"pattern": "good.com"})
        await self.capture(url="https://evil.com/", response_body='{"token": "bad"}')
        self.assertEqual(await self.variables(), {})
        await self.capture(url="https://good.com/", response_body='{"token": "ok"}')
        self.assertEqual(await self.variables(), {"tok": "ok"})
        await self.api.post("/api/projects/b/select")
        self.assertEqual(await self.variables(), {})

    async def test_edits_apply_at_once_and_bad_rules_are_harmless(self) -> None:
        rid = await self.rule(regex="(")
        self.assertEqual((await self.capture(response_body="x"))["status"], "received")
        await self.api.put(f"/api/session/rules/{rid}",
                           json={"regex": "sid=(\\w+)", "target": "header",
                                 "header": "set-cookie"})
        await self.capture(response_headers={"Set-Cookie": "sid=9; Path=/"})
        self.assertEqual(await self.variables(), {"tok": "9"})
        await self.api.put(f"/api/session/rules/{rid}", json={"enabled": False})
        await self.capture(response_headers={"Set-Cookie": "sid=10"})
        self.assertEqual(await self.variables(), {"tok": "9"})


if __name__ == "__main__":
    unittest.main()
