#!/usr/bin/env python3
"""
Envío HTTP/1.1 crudo: los bytes salen tal como se escribieron.

Sirve para lo que un cliente HTTP corrige o rechaza: Content-Length falso, headers
repetidos o mal formados, Transfer-Encoding ambiguo, rutas sin normalizar. La lectura
es tolerante: una respuesta rota también interesa.
"""

import asyncio
import ssl
import time
from functools import lru_cache
from typing import List, NamedTuple, Optional, Tuple
from urllib.parse import urlsplit

import httpx

TIMEOUT = 30.0
# Cuánto se espera a una segunda respuesta en la misma conexión (smuggling).
TRAILING_WAIT = 0.5
MAX_HEAD = 1024 * 1024
MAX_BYTES = 50 * 1024 * 1024

Pairs = List[Tuple[str, str]]


class RawExchange(NamedTuple):
    status: int
    headers: Pairs
    text: str
    size: int
    elapsed: float
    # Bytes que llegaron después de la respuesta: otra respuesta, o basura.
    trailing: str
    # Por qué la respuesta está incompleta, si lo está.
    note: Optional[str]

    @staticmethod
    def request_parts(url: str, raw: str) -> dict:
        """Campos de la petición para el historial."""
        head, _, body = raw.partition("\r\n\r\n")
        line, *rest = head.split("\r\n")
        method, _, target = line.partition(" ")
        if target.rpartition(" ")[2].startswith("HTTP/"):
            target = target.rpartition(" ")[0]
        base = urlsplit(url)
        if "://" not in target.split("?")[0]:
            slash = "" if target.startswith("/") else "/"
            target = f"{base.scheme}://{base.netloc}{slash}{target}"
        headers = [(k.strip(), v.strip()) for k, _, v in
                   (h.partition(":") for h in rest) if k.strip()]
        return {"method": method or "RAW", "url": target, "headers": headers,
                "body": body or None}


@lru_cache(maxsize=1)
def _tls() -> ssl.SSLContext:
    ctx = httpx.create_ssl_context(verify=False)
    ctx.set_alpn_protocols(["http/1.1"])
    return ctx


class _Reader:
    """Lectura con un plazo y un tamaño máximos comunes a toda la respuesta."""

    def __init__(self, stream: asyncio.StreamReader) -> None:
        self.stream, self.buffer, self.total = stream, b"", 0
        self.deadline = time.monotonic() + TIMEOUT

    async def more(self) -> bool:
        """Añade datos al buffer; False si el servidor cerró."""
        left = self.deadline - time.monotonic()
        data = await asyncio.wait_for(self.stream.read(65536), max(left, 0.001))
        self.total += len(data)
        if self.total > MAX_BYTES:
            raise ValueError(f"response larger than {MAX_BYTES // 1024 // 1024} MB")
        self.buffer += data
        return bool(data)

    async def until(self, mark: bytes, limit: int) -> bytes:
        while mark not in self.buffer:
            if len(self.buffer) > limit:
                raise ValueError("line or head too long")
            if not await self.more():
                raise EOFError
        out, _, self.buffer = self.buffer.partition(mark)
        return out

    async def exactly(self, size: int, sink: bytearray) -> None:
        while size:
            if not self.buffer and not await self.more():
                raise EOFError
            part, self.buffer = self.buffer[:size], self.buffer[size:]
            sink += part
            size -= len(part)


def _parse_head(head: bytes) -> Tuple[int, Pairs]:
    lines = head.decode("latin-1").replace("\r\n", "\n").split("\n")
    parts = lines[0].split(None, 2)
    if len(parts) < 2 or not parts[0].startswith("HTTP/") or not parts[1].isdigit():
        raise ValueError("the server did not answer with HTTP")
    pairs = [(k.strip(), v.strip()) for k, sep, v in
             (line.partition(":") for line in lines[1:]) if sep]
    return int(parts[1]), pairs


async def _read_head(reader: _Reader) -> Tuple[int, Pairs]:
    """Cabecera de la respuesta, tras saltar las provisionales (100 Continue)."""
    while True:
        while b"\r\n\r\n" not in reader.buffer and b"\n\n" not in reader.buffer:
            if len(reader.buffer) > MAX_HEAD:
                raise ValueError("response head too long")
            if not await reader.more():
                if not reader.buffer:
                    raise ConnectionError("the server closed without answering")
                break
        cuts = [(reader.buffer.find(m), len(m)) for m in (b"\r\n\r\n", b"\n\n")]
        at, size = min((c for c in cuts if c[0] >= 0), default=(len(reader.buffer), 0))
        head, reader.buffer = reader.buffer[:at], reader.buffer[at + size:]
        status, pairs = _parse_head(head)
        if status == 101 or not 100 <= status < 200:
            return status, pairs


async def _read_body(reader: _Reader, method: str, status: int, headers: httpx.Headers,
                     sink: bytearray) -> None:
    if method == "HEAD" or status in (101, 204, 304):
        return
    if "chunked" in headers.get("transfer-encoding", "").lower():
        while True:
            line = await reader.until(b"\n", MAX_HEAD)
            size = int(line.split(b";")[0].strip(), 16)
            if size < 0:
                raise ValueError("negative chunk size")
            if size == 0:
                while (await reader.until(b"\n", MAX_HEAD)).strip():
                    pass  # trailers
                return
            await reader.exactly(size, sink)
            await reader.until(b"\n", MAX_HEAD)
    lengths = headers.get_list("content-length")
    if lengths and lengths[0].isdigit():
        return await reader.exactly(int(lengths[0]), sink)
    while reader.buffer or await reader.more():
        sink += reader.buffer
        reader.buffer = b""


def _decoded(status: int, pairs: Pairs, body: bytes) -> str:
    """Texto del body, descomprimido si se puede."""
    keep = [(k, v) for k, v in pairs
            if k.lower() in ("content-type", "content-encoding")]
    for headers in (keep, [h for h in keep if h[0].lower() == "content-type"], []):
        try:
            return httpx.Response(status, headers=headers, content=body).text
        except Exception:
            continue
    return body.decode("latin-1")


async def exchange(url: str, raw: bytes) -> RawExchange:
    """Conecta con el host de `url`, envía `raw` y lee la respuesta."""
    parts = urlsplit(url)
    if parts.scheme not in ("http", "https") or not parts.hostname:
        raise ValueError("the URL must be http(s)://host")
    secure = parts.scheme == "https"
    start = time.perf_counter()
    stream, writer = await asyncio.wait_for(asyncio.open_connection(
        parts.hostname, parts.port or (443 if secure else 80),
        ssl=_tls() if secure else None,
        server_hostname=parts.hostname if secure else None), TIMEOUT)
    try:
        writer.write(raw)
        reader = _Reader(stream)
        # Sin esperar a que salga todo: el servidor puede responder y cerrar antes.
        drain = asyncio.ensure_future(writer.drain())
        drain.add_done_callback(lambda t: t.cancelled() or t.exception())
        try:
            status, pairs = await _read_head(reader)
        except asyncio.TimeoutError:
            raise TimeoutError(f"no response in {TIMEOUT:.0f} s") from None
        finally:
            drain.cancel()
        body, note = bytearray(), None
        method = raw.split(b" ", 1)[0].decode("latin-1").upper()
        try:
            await _read_body(reader, method, status, httpx.Headers(pairs), body)
        except asyncio.TimeoutError:
            note = f"incomplete response: timeout after {TIMEOUT:.0f} s"
        except (EOFError, ConnectionError):
            note = "incomplete response: the server closed the connection"
        except ValueError as e:
            note = f"malformed response: {e}"
        elapsed = time.perf_counter() - start
        if note is None:
            reader.deadline = time.monotonic() + TRAILING_WAIT
            try:
                while await reader.more():
                    pass
            except (asyncio.TimeoutError, ConnectionError, ValueError):
                pass
        return RawExchange(status, pairs, _decoded(status, pairs, bytes(body)),
                           len(body), elapsed,
                           reader.buffer.decode("utf-8", "replace"), note)
    finally:
        writer.close()
