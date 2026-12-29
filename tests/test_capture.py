"""Regression tests: every request that crosses the proxy must be recorded.

Run inside the backend environment: python -m unittest discover -s tests
"""

import asyncio
import json
import sqlite3
import sys
import tempfile
import threading
import unittest
from pathlib import Path
from unittest import mock

sys.path.insert(0, str(Path(__file__).resolve().parent.parent / "backend"))

from mitmproxy.test import tflow, tutils  # noqa: E402

import mitm_addon  # noqa: E402
from routes import internal  # noqa: E402
from services import capture, session_vars  # noqa: E402

CONFIG = {"intercept_enabled": True, "scope_rules": [], "extensions": {}}


def make_flow(body: bytes, **kwargs):
    """Flow to a fixed endpoint; only the body changes."""
    return tflow.tflow(req=tutils.treq(method=b"POST", content=body), **kwargs)


class AddonTests(unittest.TestCase):
    def setUp(self) -> None:
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.runtime = Path(tmp.name)
        self.sent: list = []
        for name, value in {
            "load_config": lambda: dict(CONFIG),
            "EXTENSIONS_DIR": self.runtime / "none",
            "_send_console_log": lambda *a, **k: None,
            "_RUNTIME_DIR": self.runtime,
            "send_to_backend": lambda path, data: self.sent.append((path, data)),
        }.items():
            patch = mock.patch.object(mitm_addon, name, value)
            patch.start()
            self.addCleanup(patch.stop)
        self.addon = mitm_addon.BlackwireAddon()

    def test_repeated_headers_are_captured_and_restored(self) -> None:
        flow = make_flow(b"x", resp=True)
        flow.response.headers.add("Set-Cookie", "a=1")
        flow.response.headers.add("Set-Cookie", "b=2")
        captured = mitm_addon.header_dict(flow.response.headers)
        self.assertEqual(captured["Set-Cookie"], ["a=1", "b=2"])
        mitm_addon.set_headers(flow.response.headers, captured)
        self.assertEqual(flow.response.headers.get_all("Set-Cookie"), ["a=1", "b=2"])

    def queued(self) -> list:
        return [d for path, d in self.sent if path.endswith("/intercept")]

    def forward(self, request_id: str, modified=None) -> None:
        path = self.runtime / f".action_{request_id}.json"
        path.write_text(json.dumps({"action": "forward", "modified": modified}))

    def test_a_held_request_does_not_block_the_next_ones(self) -> None:
        async def scenario() -> None:
            flows = [make_flow(b"%d" % i) for i in range(3)]
            tasks = [asyncio.create_task(self.addon.request(f)) for f in flows]
            await asyncio.sleep(0.3)
            self.assertEqual({d["body"] for d in self.queued()}, {"0", "1", "2"})
            for data in self.queued():
                self.forward(data["request_id"])
            await asyncio.wait_for(asyncio.gather(*tasks), 5)

        asyncio.run(scenario())

    def test_the_body_can_be_edited_and_emptied(self) -> None:
        async def scenario() -> None:
            for body in ("edited", ""):
                self.sent.clear()
                flow = make_flow(b"original")
                task = asyncio.create_task(self.addon.request(flow))
                await asyncio.sleep(0.2)
                self.forward(self.queued()[0]["request_id"], {"body": body})
                await asyncio.wait_for(task, 5)
                self.assertEqual(flow.request.content, body.encode())

        asyncio.run(scenario())

    def test_failed_requests_keep_their_body(self) -> None:
        self.addon.error(make_flow(b"payload", err=True))
        self.assertEqual(self.sent[0][1]["body"], "payload")
        self.assertTrue(self.sent[0][1]["in_scope"])

    def test_corrupt_encoding_is_still_captured(self) -> None:
        flow = make_flow(b"x", resp=True)
        flow.response.raw_content = b"not gzip"
        flow.response.headers["content-encoding"] = "gzip"
        with mock.patch.dict(CONFIG, intercept_enabled=False):
            asyncio.run(self.addon.response(flow))
        self.assertEqual(self.sent[0][1]["response_body"], "not gzip")

    def test_uploads_to_static_looking_urls_are_captured(self) -> None:
        for method, captured in ((b"POST", 1), (b"GET", 0)):
            self.sent.clear()
            req = tutils.treq(method=method, path=b"/avatar.svg")
            flow = tflow.tflow(req=req, resp=True)
            with mock.patch.dict(CONFIG, intercept_enabled=False):
                asyncio.run(self.addon.response(flow))
            self.assertEqual(len(self.sent), captured, method)

    def test_a_capture_carries_the_project_it_started_in(self) -> None:
        flow = make_flow(b"x", resp=True)
        with mock.patch.dict(CONFIG, intercept_enabled=False, project="old"):
            asyncio.run(self.addon.request(flow))
        with mock.patch.dict(CONFIG, intercept_enabled=False, project="new"):
            asyncio.run(self.addon.response(flow))
        self.assertEqual(self.sent[0][1]["project"], "old")
        self.assertEqual(self.sent[0][1]["response_size"], len(b"message"))


class RetryTests(unittest.TestCase):
    def test_server_errors_are_retried(self) -> None:
        request = mitm_addon.httpx.Request("POST", "http://backend/")
        replies = [mitm_addon.httpx.Response(c, request=request) for c in (500, 200)]
        post = mock.Mock(side_effect=replies)
        with (
            mock.patch.object(mitm_addon.httpx.Client, "post", post),
            mock.patch.object(mitm_addon.time, "sleep"),
        ):
            mitm_addon.send_to_backend("/x", {})
        self.assertEqual(post.call_count, 2)


class StorageTests(unittest.TestCase):
    def setUp(self) -> None:
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.path = Path(tmp.name) / "blackwire.db"
        with sqlite3.connect(self.path) as db:
            db.execute(
                """CREATE TABLE requests (id INTEGER PRIMARY KEY, method, url,
                headers, body, response_status, response_headers, response_body,
                timestamp, request_type, in_scope, hash TEXT UNIQUE,
                source, duration_ms, response_size, mime)"""
            )
        for target, name, value in (
            (internal.state, "get_current_project", lambda: "p"),
            (capture, "get_project_db", lambda _project: self.path),
            (session_vars, "learn", mock.AsyncMock()),
        ):
            patch = mock.patch.object(target, name, value)
            patch.start()
            self.addCleanup(patch.stop)

    def store(self, **extra) -> str:
        data = {"method": "POST", "url": "http://h/a", "body": "same", **extra}
        return asyncio.run(internal.receive_request(data))["status"]

    def test_identical_requests_are_all_stored(self) -> None:
        results = [self.store(capture_id=str(i)) for i in range(3)]
        self.assertEqual(results, ["received"] * 3)

    def test_a_retry_of_the_same_capture_is_stored_once(self) -> None:
        results = [self.store(capture_id="same") for _ in range(2)]
        self.assertEqual(results, ["received", "duplicate"])

    def test_a_busy_database_delays_but_does_not_lose(self) -> None:
        lock = sqlite3.connect(
            self.path, isolation_level=None, check_same_thread=False
        )
        lock.execute("BEGIN IMMEDIATE")
        timer = threading.Timer(6, lambda: lock.execute("ROLLBACK"))
        timer.start()
        self.assertEqual(self.store(), "received")
        timer.join()
        lock.close()


if __name__ == "__main__":
    unittest.main()
