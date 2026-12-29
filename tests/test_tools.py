#!/usr/bin/env python3
"""Tests of raw sending, automatic login, authorization, findings and importers.

Run them from the repo root:

    python3 -m unittest discover -s tests

Every server here is local to the test.
"""

import asyncio
import gzip
import json
import sys
import threading
import unittest
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
sys.path.insert(0, str(Path(__file__).resolve().parent.parent / "backend"))

import test_api  # noqa: E402
from services import (authz, findings, importers, sender,  # noqa: E402
                      session_vars)
from utils import headers as header_utils  # noqa: E402

ApiCase = test_api.ApiCase


class Case(ApiCase):
    def raw_server(self, answer: bytes, close: bool = True) -> tuple:
        """Server that records the bytes it gets and sends `answer`."""
        seen: list = []

        async def handle(reader, writer) -> None:
            seen.append(await reader.read(65536))
            writer.write(answer)
            await writer.drain()
            if not close:
                await asyncio.sleep(3)
            writer.close()

        return handle, seen

    async def serve(self, answer: bytes, close: bool = True) -> tuple:
        handle, seen = self.raw_server(answer, close)
        server = await asyncio.start_server(handle, "127.0.0.1", 0)
        self.addAsyncCleanup(server.wait_closed)
        self.addCleanup(server.close)
        return f"http://127.0.0.1:{server.sockets[0].getsockname()[1]}", seen

    async def ok(self, method: str, path: str, **kw):
        res = await self.api.request(method, path, **kw)
        self.assertEqual(res.status_code, 200, res.text)
        return res.json()

    async def http(self, handler) -> str:
        server = ThreadingHTTPServer(("127.0.0.1", 0), handler)
        threading.Thread(target=server.serve_forever, args=(0.02,), daemon=True).start()
        self.addCleanup(server.server_close)
        self.addCleanup(server.shutdown)
        return f"http://127.0.0.1:{server.server_port}"


class RawSendTests(Case):
    async def raw(self, url: str, raw: str) -> dict:
        return await self.ok("POST", "/api/repeater/send-raw", json={"url": url, "raw": raw})

    async def test_bytes_are_sent_untouched(self) -> None:
        url, seen = await self.serve(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok")
        raw = ("POST /a/../%2e%2e/b HTTP/1.1\r\nhost: x\r\nHost : y\r\nX: 1\r\nX: 2\r\n"
               "Content-Length: 3\r\nTransfer-Encoding: chunked\r\n\r\n0\r\n\r\nGET / HTTP/1.1")
        res = await self.raw(url, raw)
        self.assertEqual(seen, [raw.encode()])
        self.assertEqual((res["status_code"], res["body"], res["size"]), (200, "ok", 2))
        detail = await self.ok("GET", f"/api/requests/{res['request_id']}/detail")
        self.assertEqual(detail["url"], f"{url}/a/../%2e%2e/b")
        self.assertEqual(detail["headers"]["X"], ["1", "2"])

    async def test_repeated_headers_chunks_and_a_second_response(self) -> None:
        body = gzip.compress(b"hola")
        url, _ = await self.serve(
            b"HTTP/1.1 100 Continue\r\n\r\nHTTP/1.1 200 OK\r\nSet-Cookie: a=1, x\r\n"
            b"Set-Cookie: b=2\r\nContent-Encoding: gzip\r\nTransfer-Encoding: chunked\r\n\r\n"
            + f"{len(body):x}\r\n".encode() + body + b"\r\n0\r\n\r\nHTTP/1.1 404 Smuggled\r\n\r\n")
        res = await self.raw(url, "GET / HTTP/1.1\r\n\r\n")
        self.assertEqual(res["headers"]["Set-Cookie"], ["a=1, x", "b=2"])
        self.assertEqual(res["body"], "hola")
        self.assertIn("404 Smuggled", res["trailing"])
        self.assertIsNone(res["note"])

    async def test_broken_answers_are_reported(self) -> None:
        cases = {b"HTTP/1.1 200 OK\r\nContent-Length: 9\r\n\r\nabc": "closed",
                 b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\nzz\r\n": "malformed",
                 b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n-5\r\n": "malformed"}
        for answer, note in cases.items():
            url, _ = await self.serve(answer)
            res = await self.raw(url, "GET / HTTP/1.1\r\n\r\n")
            self.assertEqual(res["status_code"], 200)
            self.assertIn(note, res["note"])
        for answer in (b"", b"SSH-2.0-x\r\n\r\n"):
            url, _ = await self.serve(answer)
            self.assertIn("error", await self.raw(url, "GET / HTTP/1.1\r\n\r\n"))
        self.assertIn("error", await self.raw("ftp://h", "GET / HTTP/1.1\r\n\r\n"))

    async def test_dot_segments_survive_only_on_the_first_hop(self) -> None:
        seen = []

        class Jump(BaseHTTPRequestHandler):
            def do_GET(self) -> None:
                seen.append(self.path)
                self.send_response(302 if len(seen) == 1 else 200)
                self.send_header("Location", "/end")
                self.send_header("Content-Length", "0")
                self.end_headers()

            def log_message(self, *_args) -> None:
                pass

        url = await self.http(Jump)
        res = await self.ok("POST", "/api/repeater/send-raw", json={
            "method": "GET", "url": f"{url}/a/../..%2f/x?q=../y", "follow_redirects": True})
        self.assertEqual(seen, ["/a/../..%2f/x?q=../y", "/end"])
        self.assertEqual(res["status_code"], 200)
        urls = {r["url"] for r in (await self.search())["requests"]}
        self.assertEqual(urls, {f"{url}/a/../..%2f/x?q=../y", f"{url}/end"})
        for plain in ("http://h", "http://h/a?x=/../y", "http://h?x=/../", "http://h/a..b/#/../"):
            self.assertIsNone(sender.literal_target(plain), plain)

    async def test_variables_keep_a_correct_content_length(self) -> None:
        await self.ok("PUT", "/api/session/variables", json={"who": "somebody-long"})
        url, seen = await self.serve(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n")
        raw = "POST / HTTP/1.1\r\nHost: x\r\nContent-Length: %s\r\n\r\n{{who}}"
        await self.raw(url, raw % 7)
        await self.raw(url, raw % 99)
        self.assertIn(b"Content-Length: 13\r\n", seen[0])
        self.assertIn(b"Content-Length: 99\r\n", seen[1])
        res = await self.ok("POST", "/api/repeater/send-raw", json={
            "method": "POST", "url": url, "headers": {"Content-Length": "7"},
            "body": "{{who}}"})
        self.assertEqual(res.get("status_code"), 200, res)
        self.assertTrue(seen[2].endswith(b"somebody-long"))


class LoginHandler(BaseHTTPRequestHandler):
    """/login issues a new token; anything else needs the latest one."""

    logins = 0
    frozen = False
    lock = threading.Lock()

    def do_GET(self) -> None:
        cls = type(self)
        if self.path == "/login":
            with cls.lock:
                cls.logins += not cls.frozen
            status, body = 200, f'{{"token":"t{cls.logins}"}}'
        elif self.path == "/admin":
            status, body = 401, "no"
        else:
            good = self.headers.get("Authorization") == f"Bearer t{cls.logins}"
            status, body = (200, "in") if good and cls.logins else (401, "out")
        self.send_response(status)
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body.encode())

    def log_message(self, *_args) -> None:
        pass


class ReloginTests(Case):
    async def asyncSetUp(self) -> None:
        await super().asyncSetUp()
        self.handler = type("Login", (LoginHandler,), {"logins": 0, "lock": threading.Lock()})
        self.site = await self.http(self.handler)
        macro = await self.ok("POST", "/api/session/macros", json={
            "name": "login", "requests": [
                {"method": "GET", "url": f"{self.site}/login", "headers": "{}"}]})
        await self.ok("POST", "/api/session/rules", json={
            "name": "t", "when": "response", "target": "body",
            "regex": '"token":"([^"]+)"', "variable": "tok"})
        await self.ok("PUT", "/api/session/relogin",
                      json={"enabled": True, "macro_id": macro["id"]})

    async def call(self, path: str = "/data", auth: str = "Bearer {{tok}}", **extra) -> dict:
        return await self.ok("POST", "/api/repeater/send-raw", json={
            "method": "GET", "url": self.site + path,
            "headers": {"Authorization": auth}, **extra})

    async def test_expired_session_is_renewed_once_for_everyone(self) -> None:
        results = await asyncio.gather(*(self.call(source="intruder") for _ in range(8)))
        self.assertEqual({r["status_code"] for r in results}, {200})
        self.assertEqual(self.handler.logins, 1)
        raw = f"GET /data HTTP/1.1\r\nHost: x\r\nAuthorization: Bearer {{{{tok}}}}\r\n\r\n"
        self.handler.logins = 5  # el servidor invalida la sesión
        self.assertEqual((await self.call(raw=raw))["status_code"], 200)

    async def test_no_login_storm_when_access_is_denied(self) -> None:
        self.assertEqual((await self.call("/admin"))["status_code"], 401)
        for _ in range(4):
            await self.call("/admin")
        self.assertEqual(self.handler.logins, 1)

    async def test_requests_without_variables_never_log_in(self) -> None:
        await self.call(auth="Bearer fixed")
        self.assertEqual(self.handler.logins, 0)

    async def test_a_useless_macro_is_not_repeated(self) -> None:
        self.handler.frozen = True
        await session_vars.define("a", "tok", "t0")
        for _ in range(3):
            self.assertEqual((await self.call())["status_code"], 401)
        rows = (await self.search())["requests"]
        self.assertEqual(sum(r["source"] == "macro" for r in rows), 1)

    async def test_settings_are_validated(self) -> None:
        for bad in ({"pattern": "("}, {"statuses": ["x"]}, {"macro_id": None}):
            res = await self.api.put("/api/session/relogin", json=bad)
            self.assertEqual(res.status_code, 400, bad)

    async def test_manual_variables_persist(self) -> None:
        await self.ok("PUT", "/api/session/variables", json={"id": 7, "gone": "x"})
        await self.ok("PUT", "/api/session/variables", json={"gone": None})
        session_vars.forget("a")
        self.assertEqual(await self.ok("GET", "/api/session/variables"), {"id": "7"})
        self.assertEqual(await session_vars.values("b"), {})
        res = await self.api.put("/api/session/variables", json={"a}}": "x"})
        self.assertEqual(res.status_code, 400)


class Shop(BaseHTTPRequestHandler):
    seen: list = []

    def do_GET(self) -> None:
        self.seen.append(dict(self.headers))
        user = {"sid=a": "alice", "sid=b": "bob"}.get(self.headers.get("Cookie"))
        status, body = 200, f"hello {user} your private page number one two three"
        if self.path == "/order/1":  # IDOR: any user reads it
            status, body = (200, "order 1 of alice total 99") if user else (401, "login")
        elif self.path == "/open":
            body = "the same for everybody"
        elif self.path == "/panel" and not user:
            status, body = 302, ""
        self.send_response(status)
        self.send_header("Location", "/login?next=/panel")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body.encode())

    do_POST = do_GET

    def log_message(self, *_args) -> None:
        pass


class AuthorizationTests(Case):
    async def asyncSetUp(self) -> None:
        await super().asyncSetUp()
        self.handler = type("S", (Shop,), {"seen": []})
        self.site = await self.http(self.handler)
        await self.ok("POST", "/api/authz/identities",
                      json={"name": "bob", "headers": {"Cookie": "sid=b"}})

    async def check(self, path: str, method: str = "GET", **extra) -> dict:
        sent = await self.ok("POST", "/api/repeater/send-raw", json={
            "method": method, "url": self.site + path,
            "headers": {"Cookie": "sid=a", "X-Api-Key": "k", "X-Keep": "1"}})
        self.handler.seen.clear()
        return await self.ok("POST", "/api/authz/test",
                             json={"request_id": sent["request_id"], **extra})

    async def verdicts(self, path: str) -> dict:
        return {r["identity"]: r["verdict"] for r in (await self.check(path))["results"]}

    async def test_verdicts(self) -> None:
        self.assertEqual(await self.verdicts("/order/1"),
                         {"bob": "bypass", "anonymous": "blocked"})
        self.assertEqual(await self.verdicts("/open"),
                         {"bob": "bypass", "anonymous": "bypass"})
        self.assertEqual((await self.verdicts("/panel"))["anonymous"], "blocked")
        self.assertEqual(authz.verdict({"response_status": 200}, 200, None, 0.5), "review")
        self.assertEqual(authz.verdict({"response_status": 200}, 404, None, 1), "review")

    async def test_original_credentials_never_leak(self) -> None:
        await self.check("/order/1")
        bob, anonymous = self.handler.seen
        self.assertEqual(bob["Cookie"], "sid=b")
        self.assertNotIn("Cookie", anonymous)
        for headers in (bob, anonymous):
            self.assertNotIn("X-Api-Key", headers)
            self.assertEqual(headers["X-Keep"], "1")

    async def test_unsafe_methods_need_permission(self) -> None:
        self.assertEqual((await self.check("/open", "POST"))["skipped"], "unsafe method")
        self.assertEqual(self.handler.seen, [])
        self.assertEqual(len((await self.check("/open", "POST", allow_unsafe=True))["results"]), 2)

    async def test_a_failed_original_is_skipped(self) -> None:
        rid = (await self.capture(response_status=500))["id"]
        res = await self.ok("POST", "/api/authz/test", json={"request_id": rid})
        self.assertIn("skipped", res)
        res = await self.api.post("/api/authz/test", json={"request_id": 999})
        self.assertEqual(res.status_code, 404)


class FindingTests(Case):
    async def finding(self, **extra) -> int:
        rid = (await self.capture(
            url="https://h/login?token=abc123", method="POST",
            headers={"Authorization": "Bearer SECRET1", "Host": "h"},
            body="user=bob&password=SECRET2&next=/x", response_status=200,
            response_headers=[("Set-Cookie", "a=SECRET3"), ("Set-Cookie", "b=SECRET4")],
            response_body='{"access_token": "SECRET5", "ok": true, "md": "```"}'))["id"]
        res = await self.ok("POST", "/api/findings", json={
            "title": "IDOR | orders", "severity": "high",
            "evidence": [{"request_id": rid, "note": "as bob"}], **extra})
        return res["id"]

    async def test_evidence_survives_the_history(self) -> None:
        fid = await self.finding()
        await self.ok("DELETE", "/api/requests")
        data = await self.ok("GET", f"/api/findings/{fid}")
        self.assertEqual(data["evidence"][0]["response_headers"]["Set-Cookie"],
                         ["a=SECRET3", "b=SECRET4"])
        self.assertEqual((await self.ok("GET", "/api/findings"))[0]["evidence_count"], 1)

    async def test_exports_hide_credentials_by_default(self) -> None:
        await self.finding()
        for fmt in ("md", "json"):
            text = (await self.api.get(f"/api/findings/export?format={fmt}")).text
            self.assertNotIn("SECRET", text)
            self.assertNotIn("abc123", text)
            self.assertIn("next=/x", text)
            full = (await self.api.get(f"/api/findings/export?format={fmt}&redact=false")).text
            for n in range(1, 6):
                self.assertIn(f"SECRET{n}", full)
        data = json.loads(full)
        self.assertEqual((data["format"], data["version"]), ("blackwire-findings", 1))
        cookies = data["findings"][0]["evidence"][0]["response"]["headers"]
        self.assertEqual([c["name"] for c in cookies], ["Set-Cookie"] * 2)

    async def test_markdown_cannot_be_broken_by_its_content(self) -> None:
        await self.finding(title="A\n# fake | x")
        text = (await self.api.get("/api/findings/export")).text
        self.assertIn("````http", text)
        self.assertNotIn("\n# fake", text)
        self.assertIn("A # fake \\| x", text)

    async def test_editing_validation_and_order(self) -> None:
        low = await self.finding(severity="low")
        high = await self.finding()
        self.assertEqual([f["id"] for f in await self.ok("GET", "/api/findings")], [high, low])
        await self.ok("PUT", f"/api/findings/{low}", json={"severity": "critical"})
        self.assertEqual((await self.ok("GET", "/api/findings"))[0]["id"], low)
        for bad in ({"severity": "huge"}, {"status": "x"}, {"title": " "}):
            res = await self.api.put(f"/api/findings/{low}", json=bad)
            self.assertEqual(res.status_code, 400, bad)
        self.assertEqual((await self.api.post("/api/findings", json={})).status_code, 400)
        self.assertEqual((await self.api.put("/api/findings/99", json={})).status_code, 404)
        res = await self.api.post("/api/findings", json={
            "title": "x", "evidence": [{"request_id": 999}]})
        self.assertEqual(res.status_code, 404)
        self.assertEqual(len(await self.ok("GET", "/api/findings")), 2)
        evidence = (await self.ok("GET", f"/api/findings/{low}"))["evidence"][0]["id"]
        await self.ok("DELETE", f"/api/findings/{low}/evidence/{evidence}")
        await self.ok("DELETE", f"/api/findings/{high}")
        self.assertEqual((await self.ok("GET", "/api/findings"))[0]["evidence_count"], 0)

    async def test_evidence_is_an_ordered_chain(self) -> None:
        fid = await self.finding()
        path = f"/api/findings/{fid}/evidence"
        two = [(await self.capture(url=f"https://h/{n}"))["id"] for n in ("b", "c")]
        res = await self.ok("POST", path, json={
            "evidence": [{"request_id": r} for r in reversed(two)]})

        async def paths() -> list:
            steps = (await self.ok("GET", f"/api/findings/{fid}"))["evidence"]
            return [(e["id"], e["url"].split("/")[-1][:5]) for e in steps]

        steps = await paths()
        self.assertEqual([p for _, p in steps], ["login", "c", "b"])
        self.assertEqual([i for i, _ in steps[1:]], res["ids"])
        first, c, b = (i for i, _ in steps)
        await self.ok("PUT", f"{path}/order", json={"ids": [b, first, c]})
        self.assertEqual([p for _, p in await paths()], ["b", "login", "c"])
        text = (await self.api.get("/api/findings/export")).text
        marks = ["step 1 of 3", "GET https://h/b", "step 2 of 3", "/login", "step 3 of 3",
                 "GET https://h/c"]
        at = [text.index(m) for m in marks]
        self.assertEqual(at, sorted(at))

        for bad in ([b, first], [b, first, c, c], [b, first, 999], None, ["x"]):
            res = await self.api.put(f"{path}/order", json={"ids": bad})
            self.assertEqual(res.status_code, 400, bad)
        # Todos o ninguno.
        res = await self.api.post(path, json={
            "evidence": [{"request_id": two[0]}, {"request_id": 999}]})
        self.assertEqual(res.status_code, 404)
        self.assertEqual((await self.api.post(path, json={"evidence": []})).status_code, 400)
        # Lo nuevo va al final, también tras quitar un paso, y el proyecto conserva el orden.
        await self.ok("DELETE", f"{path}/{first}")
        await self.ok("POST", path, json={"request_id": two[0]})
        self.assertEqual([p for _, p in await paths()], ["b", "c", "b"])
        x, y, z = (i for i, _ in await paths())
        await self.ok("PUT", f"{path}/order", json={"ids": [y, x, z]})
        data = await self.ok("GET", "/api/projects/a/export")
        data["project_name"] = "chain"
        await self.ok("POST", "/api/projects/import", json=data)
        await self.api.post("/api/projects/chain/select")
        fid = (await self.ok("GET", "/api/findings"))[0]["id"]
        self.assertEqual([p for _, p in await paths()], ["c", "b", "b"])

    async def test_project_export_round_trip(self) -> None:
        await self.finding()
        await self.ok("POST", "/api/authz/identities",
                      json={"name": "bob", "headers": {"Cookie": "x"}})
        await self.ok("PUT", "/api/session/variables", json={"id": "7"})
        await self.ok("POST", "/api/collections/import", json={"content": json.dumps(
            {"openapi": "3.0.0", "paths": {"/a": {"get": {"summary": "List"}}}})})
        data = await self.ok("GET", "/api/projects/a/export")
        data["project_name"] = "copy"
        await self.ok("POST", "/api/projects/import", json=data)
        await self.ok("POST", "/api/projects/b/import", json=data)
        for name in ("copy", "b"):
            await self.api.post(f"/api/projects/{name}/select")
            row = (await self.ok("GET", "/api/findings"))[0]
            self.assertEqual((row["title"], row["evidence_count"]), ("IDOR | orders", 1))
            self.assertEqual(len(await self.ok("GET", "/api/authz/identities")), 1)
            self.assertEqual(await self.ok("GET", "/api/session/variables"), {"id": "7"})
            cid = (await self.ok("GET", "/api/collections"))[0]["id"]
            items = await self.ok("GET", f"/api/collections/{cid}/items")
            self.assertEqual(items[0]["name"], "List")


OPENAPI = """
openapi: 3.0.1
info: {title: Shop}
servers: [{url: "https://{env}.shop.test/v1", variables: {env: {default: api}}}]
security: [{bearer: []}]
paths:
  /orders/{id}:
    parameters: [{name: id, in: path, required: true, schema: {type: integer}}]
    get:
      summary: Read order
      parameters:
        - {name: full, in: query, schema: {type: boolean, default: true}}
        - {name: q, in: query, schema: {type: string}, example: "a b&c"}
    put:
      security: [{key: []}]
      requestBody: {content: {application/json: {schema: {$ref: "#/components/schemas/Order"}}}}
components:
  securitySchemes:
    bearer: {type: http, scheme: bearer}
    key: {type: apiKey, in: header, name: X-Key}
  schemas:
    Order:
      type: object
      properties:
        id: {type: integer, readOnly: true}
        email: {type: string, format: email}
        parent: {$ref: "#/components/schemas/Order"}
        tags: {type: array, items: {type: string, enum: [new, old]}}
"""


class ImporterTests(Case):
    def test_openapi(self) -> None:
        found = importers.load(OPENAPI)
        get, put = found.items
        self.assertEqual((found.format, found.name, get["name"]), ("OpenAPI", "Shop", "Read order"))
        self.assertEqual(get["url"], "https://api.shop.test/v1/orders/{{id}}?full=true&q=a%20b%26c")
        self.assertEqual(get["headers"], {"Authorization": "Bearer {{token}}"})
        self.assertEqual(put["headers"], {"Content-Type": "application/json", "X-Key": "{{key}}"})
        body = json.loads(put["body"])
        self.assertEqual((body["email"], body["tags"]), ("user@example.com", ["new"]))
        self.assertNotIn("id", body)
        self.assertEqual(importers.placeholders(found.items), ["id", "token", "key"])
        moved = importers.load(OPENAPI, "http://127.0.0.1:9/").items[0]["url"]
        self.assertTrue(moved.startswith("http://127.0.0.1:9/v1/orders/"), moved)

    def test_swagger_2(self) -> None:
        found = importers.load(json.dumps({
            "swagger": "2.0", "host": "h.test", "basePath": "/v2", "schemes": ["http"],
            "paths": {"/pet": {"post": {"parameters": [
                {"in": "formData", "name": "n", "default": "x y"},
                {"in": "header", "name": "X-A", "type": "string"}]}}}}))
        item = found.items[0]
        self.assertEqual((item["url"], item["body"]), ("http://h.test/v2/pet", "n=x%20y"))
        self.assertEqual(item["headers"]["X-A"], "{{X-A}}")

    def test_postman(self) -> None:
        found = importers.load(json.dumps({
            "info": {"name": "C"}, "variable": [{"key": "host", "value": "https://h.test"}],
            "auth": {"type": "bearer", "bearer": [{"key": "token", "value": "{{jwt}}"}]},
            "item": [{"name": "Users", "item": [{"name": "Get", "request": {
                "method": "GET", "header": [{"key": "A", "value": "1"},
                                            {"key": "B", "value": "2", "disabled": True}],
                "url": {"raw": "{{host}}/u/:id?x={{x}}",
                        "variable": [{"key": "id", "value": "5"}]}}}]},
                {"name": "Login", "request": {
                    "method": "POST", "url": "{{host}}/login",
                    "auth": {"type": "basic", "basic": {"username": "u", "password": "p"}},
                    "body": {"mode": "raw", "raw": "{\"a\": 1}"}}},
                {"name": "Plain", "request": "h2.test/x"}]}))
        users, login, plain = found.items
        self.assertEqual((users["name"], users["url"]),
                         ("Users / Get", "https://h.test/u/5?x={{x}}"))
        self.assertEqual(users["headers"], {"A": "1", "Authorization": "Bearer {{jwt}}"})
        self.assertEqual(login["headers"], {"Content-Type": "application/json",
                                            "Authorization": "Basic dTpw"})
        self.assertEqual(plain["url"], "https://h2.test/x")

    async def test_graphql_from_the_endpoint(self) -> None:
        def scalar(name):
            return {"kind": "SCALAR", "name": name}

        schema = {"data": {"__schema": {
            "queryType": {"name": "Q"}, "mutationType": None, "types": [
                {"kind": "OBJECT", "name": "Q", "fields": [{
                    "name": "user", "type": {"kind": "OBJECT", "name": "User"},
                    "args": [{"name": "id", "type": {
                        "kind": "NON_NULL", "ofType": scalar("ID")}}]}]},
                {"kind": "OBJECT", "name": "User", "fields": [
                    {"name": "email", "args": [], "type": scalar("String")},
                    {"name": "friend", "args": [], "type": {"kind": "OBJECT", "name": "User"}}]},
                scalar("ID"), scalar("String")]}}}
        answer = json.dumps(schema).encode()
        url, seen = await self.serve(
            b"HTTP/1.1 200 OK\r\nContent-Length: %d\r\n\r\n" % len(answer) + answer)
        res = await self.ok("POST", "/api/collections/import-graphql", json={
            "url": f"{url}/graphql", "headers": {"Authorization": "Bearer x"}})
        self.assertEqual((res["items"], res["variables"]), (1, []))
        self.assertIn(b"IntrospectionQuery", seen[0])
        item = (await self.ok("GET", f"/api/collections/{res['id']}/items"))[0]
        self.assertEqual((item["name"], item["url"]), ("query user", f"{url}/graphql"))
        self.assertEqual(item["headers"]["Authorization"], "Bearer x")
        body = json.loads(item["body"])
        self.assertIn("query user($id: ID!) {\n  user(id: $id) {\n    email", body["query"])
        self.assertEqual(body["query"].count("{"), body["query"].count("}"))
        self.assertEqual(body["variables"], {"id": "1"})

    async def test_bad_files_are_rejected(self) -> None:
        loop = {"openapi": "3", "paths": {"/a": {"$ref": "#/paths/~1a"}}}
        for bad in ("", "[]", "{}", "a: [", "x", '{"openapi": "3"}', json.dumps(loop),
                    '{"item": [1]}', "[" * 100000):
            res = await self.api.post("/api/collections/import", json={"content": bad})
            self.assertEqual(res.status_code, 400, bad[:40])
        self.assertEqual(await self.ok("GET", "/api/collections"), [])

    async def test_imported_items_run_with_session_variables(self) -> None:
        doc = {"openapi": "3.0.0", "paths": {"/o/{id}": {"get": {}}}}
        res = await self.ok("POST", "/api/collections/import", json={
            "content": json.dumps(doc), "base_url": self.target, "name": "Mine"})
        self.assertEqual((res["name"], res["variables"]), ("Mine", ["id"]))
        await self.ok("PUT", "/api/session/variables", json={"id": 42})
        item = (await self.ok("GET", f"/api/collections/{res['id']}/items"))[0]
        run = await self.ok(
            "POST", f"/api/collections/{res['id']}/items/{item['id']}/execute", json={})
        self.assertEqual(json.loads(run["body"])["path"], "/o/42")


class HeaderTests(unittest.TestCase):
    def test_repeated_headers(self) -> None:
        pairs = [("A", "1"), ("Set-Cookie", "x"), ("Set-Cookie", "y"), ("cookie", "a"),
                 ("cookie", "b")]
        data = header_utils.to_dict(pairs)
        self.assertEqual(data, {"A": "1", "Set-Cookie": ["x", "y"], "cookie": "a; b"})
        self.assertEqual(header_utils.to_pairs(data)[1:3], pairs[1:3])
        self.assertEqual(header_utils.first(data, "set-cookie"), "x")
        self.assertIsNone(header_utils.first(None, "x"))

    def test_redaction_keeps_ordinary_text(self) -> None:
        text = "the token bucket; description=ok&page=2"
        self.assertEqual(findings.redact(text), text)


if __name__ == "__main__":
    unittest.main()
