"""Ranged HTTP reads for chunked_reader.py, and the loopback server that scripts a bad network.

Usage:
  python3 -EB http_source.py serve ARCHIVE --port 12NNN [--script STEPS]
  python3 -EB chunked_reader.py http://127.0.0.1:12NNN/song.sasplay [--steps N]

The server answers HEAD and single-range GET (`Range: bytes=a-b`, 206 with `Content-Range`) for one file, on
127.0.0.1 only, on a port from 12000 to 12999. It never listens on another interface, and the
reader refuses any URL that is not 127.0.0.1, localhost or ::1 on such a port: this is a reference for a player's network reads
(Chrome over HTTP) to match byte for byte, not a network client.

--script makes the network bad, in comma-separated steps:
- `throttle=BYTES`: send at most BYTES a second, in 16 KiB pieces.
- `stall@OFFSETxN`: the first N answers whose range reaches OFFSET send up to it, then go silent for `--stall-seconds`
  (default 3) and close. The reader's read timeout (2 s by default) fires first; it retries from the byte it reached.
- `drop@OFFSETxN`: the first N answers whose range reaches OFFSET send up to it and close the connection.
- `headers@OFFSETxN`: the first N answers whose range reaches OFFSET send the status line and the headers up to the
  middle of `Content-Range`, then close (a drop inside the response headers).
- `end@OFFSET`: the file as served ends at OFFSET (a transfer cut short): a range starting at or after it gets 416, a
  range crossing it is cut there. HEAD still announces the whole size, and the tail (the central directory and the
  end record) still answers, as with progressive_reader.py's `truncate@`.

A connection that closes inside the response headers (before the blank line that ends them) is a cut like any other:
http.client stops reading headers at the end of the stream without complaint, so the reader watches for
the blank line itself (`WatchedResponse`) and retries such an answer under the same rule, instead of judging a
half-received `Content-Range` as a wrong answer. A complete answer with a wrong or missing `Content-Range` is still
refused at once, and a 404 is still final.

The reader's side (`Retrying`) follows progressive_reader.py's transfer rule exactly: a short answer continues from
the byte it reached; no answer (a timeout or a dropped connection) or an empty one is retried from the same byte up
to 5 times with a doubling wait (0.25 s to 8 s); then NETWORK_STALLED or ARCHIVE_TRUNCATED. Nothing is used until a
whole chunk has arrived and matched its sha256, so a stall or a drop never plays a partial chunk.

The reference to match: the receipt's `reads` (the ranges the reader asked for, in order, before any retry) and
`readsSha256` (sha256 of one "OFFSET LENGTH" line per read), with the chain and `firstAudioAtByte`, are the same over
HTTP, under every script, as from the local file.
"""

import argparse
from hashlib import sha256
import http.client
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
from pathlib import Path
import re
import socket
import sys
import threading
import time
from urllib.parse import urlsplit

from progressive_reader import RETRIES, TransferRefusal
from stream_reference import UncodedRefusal
from wav_folder import Refusal

LOOPBACK = {"127.0.0.1", "localhost", "::1"}
PORTS = range(12000, 13000)
PIECE = 16 * 1024
TIMEOUT = 2.0


def loopback_issue(host, port):
    if host not in LOOPBACK or port not in PORTS:
        return f"only 127.0.0.1, localhost or ::1 on a port from 12000 to 12999 (got {host}:{port}); no outside network"
    return None


# ------------------------------------------------------------------------------------------------------ the reader

class _Watched:
    """The response's stream, noting whether the header block ended with its blank line."""

    def __init__(self, stream):
        self.stream, self.headers_ended = stream, False

    def readline(self, *args):
        line = self.stream.readline(*args)
        if line in (b"\r\n", b"\n"):
            self.headers_ended = True
        return line

    def __getattr__(self, name):
        return getattr(self.stream, name)


class WatchedResponse(http.client.HTTPResponse):
    """An HTTPResponse that knows whether its headers arrived whole."""

    def __init__(self, sock, *args, **kwargs):
        super().__init__(sock, *args, **kwargs)
        self.fp = _Watched(self.fp)

    def begin(self):
        super().begin()
        if not self.fp.headers_ended:
            raise ConnectionError("the connection closed inside the answer's headers")


class HttpSource:
    """One ranged GET per read, on a new loopback connection. A read returns the bytes that arrived (possibly fewer
    than asked); it raises TimeoutError or ConnectionError when none did, and returns b"" when the server says the
    file ends before `offset`."""

    def __init__(self, url, timeout=TIMEOUT):
        parts = urlsplit(url)
        if parts.scheme != "http":
            raise UncodedRefusal(f"{url}: only http:// on loopback")
        issue = loopback_issue(parts.hostname, parts.port)
        if issue:
            raise UncodedRefusal(issue)
        self.host, self.port, self.path, self.timeout = parts.hostname, parts.port, parts.path or "/", timeout
        self.wire_bytes, self.requests = 0, 0
        connection = self.connect()
        try:
            connection.request("HEAD", self.path)
            answer = connection.getresponse()
            answer.read()
            if answer.status != 200 or answer.getheader("Accept-Ranges") != "bytes":
                raise UncodedRefusal(f"{url}: HEAD answered {answer.status} without byte ranges")
            self.length = int(answer.getheader("Content-Length"))
        except (OSError, http.client.HTTPException) as error:
            raise TransferRefusal("NETWORK_STALLED", f"{url}: no answer to HEAD: {error}") from None
        finally:
            connection.close()

    def connect(self):
        connection = http.client.HTTPConnection(self.host, self.port, timeout=self.timeout)
        connection.response_class = WatchedResponse
        return connection

    def size(self):
        return self.length

    def read(self, offset, length):
        connection = self.connect()
        self.requests += 1
        data = bytearray()
        try:
            connection.request("GET", self.path, headers={"Range": f"bytes={offset}-{offset + length - 1}"})
            answer = connection.getresponse()
            if answer.status == 416:
                answer.read()
                return b""
            expected = f"bytes {offset}-{offset + length - 1}/{self.length}"
            if answer.status != 206 or answer.getheader("Content-Range") != expected:
                raise UncodedRefusal(f"the server answered {answer.status} {answer.getheader('Content-Range')!r} to the "
                              f"range {offset}-{offset + length - 1}; expected 206 {expected!r}")
            while len(data) < length:
                piece = answer.read1(length - len(data))
                if not piece:
                    break
                data += piece
        except socket.timeout as error:
            if not data:
                raise TimeoutError(f"stalled at byte {offset}: {error}") from None
        except (ConnectionError, http.client.HTTPException) as error:
            if not data:
                raise ConnectionError(f"dropped at byte {offset}: {error}") from None
        finally:
            connection.close()
        self.wire_bytes += len(data)
        return bytes(data)

    def close(self):
        pass


class Retrying:
    """Exactly the bytes asked for, through short answers, stalls and early ends: progressive_reader.py's rule. It
    keeps the reader's own reads (before any retry) for the receipt, and counts what it took on the wire."""

    def __init__(self, source, retries=RETRIES, sleep=time.sleep):
        self.source, self.retries, self.sleep = source, retries, sleep
        self.read_bytes, self.retried, self.reads = 0, 0, []

    def size(self):
        return self.source.size()

    def read(self, offset, length):
        self.reads.append((offset, length))
        data, attempts = bytearray(), 0
        while len(data) < length:
            at = offset + len(data)
            try:
                piece = self.source.read(at, length - len(data))
            except (TimeoutError, ConnectionError) as error:
                piece, failure = None, error
            if piece:
                data += piece[:length - len(data)]
                attempts = 0
                continue
            attempts += 1
            self.retried += 1
            if attempts > self.retries:
                if piece is None:
                    raise TransferRefusal("NETWORK_STALLED", f"no answer at byte {at} after {self.retries} retries: "
                                                             f"{failure}")
                raise TransferRefusal("ARCHIVE_TRUNCATED", f"the file ends at byte {at} of {self.size()}; nothing "
                                                           "after it was used")
            self.sleep(min(0.25 * 2 ** (attempts - 1), 8.0))
        self.read_bytes += length
        return bytes(data)

    def close(self):
        self.source.close()


def reads_digest(reads):
    return sha256("".join(f"{offset} {length}\n" for offset, length in reads).encode()).hexdigest()


# ------------------------------------------------------------------------------------------------------ the server

def parse_script(text):
    script = {"throttle": None, "stall": {}, "drop": {}, "headers": {}, "end": None}
    for step in filter(None, (text or "").split(",")):
        match = re.fullmatch(r"(stall|drop|headers)@(\d+)(?:x(\d+))?|throttle=(\d+)|end@(\d+)", step)
        if not match:
            raise Refusal(f"--script: unknown step {step!r}; use throttle=BYTES, stall@OFFSETxN, drop@OFFSETxN, "
                          "headers@OFFSETxN or end@OFFSET")
        if match.group(1):
            script[match.group(1)][int(match.group(2))] = int(match.group(3) or 1)
        elif match.group(4):
            script["throttle"] = int(match.group(4))
            if script["throttle"] <= 0:
                raise Refusal("--script: throttle needs a positive byte rate")
        else:
            script["end"] = int(match.group(5))
    return script


def make_handler(body, name, script, stall_seconds, log):
    central_start = int.from_bytes(body[-6:-2], "little")
    lock = threading.Lock()

    class Handler(BaseHTTPRequestHandler):
        protocol_version = "HTTP/1.1"

        def log_message(self, *args):
            pass

        def do_HEAD(self):
            if self.path != name:
                self.send_error(404)
                return
            self.send_response(200)
            self.send_header("Content-Length", str(len(body)))
            self.send_header("Accept-Ranges", "bytes")
            self.end_headers()

        def do_GET(self):
            match = re.fullmatch(r"bytes=(\d+)-(\d+)", self.headers.get("Range", ""))
            if self.path != name or not match:
                self.send_error(404 if self.path != name else 400)
                return
            first, last = int(match.group(1)), int(match.group(2))
            if first > last or last >= len(body):
                self.send_error(416)
                return
            stop = last + 1
            end = script["end"]
            if end is not None and end <= first < central_start:
                self.send_response(416)
                self.send_header("Content-Range", f"bytes */{len(body)}")
                self.send_header("Content-Length", "0")
                self.end_headers()
                log.append(("416", first, last))
                return
            cut, hold = None, False
            if end is not None and first < end < stop and first < central_start:
                cut = end
            with lock:                                   # A drop inside the headers comes first
                hit = next((offset for offset in sorted(script["headers"]) if script["headers"][offset] > 0
                            and first <= offset < stop), None)
                if hit is not None:
                    script["headers"][hit] -= 1
            if hit is not None:
                log.append(("GET headers cut", first, last))
                self.wfile.write(f"HTTP/1.1 206 Partial Content\r\nContent-Range: bytes {first}-".encode())
                self.wfile.flush()
                self.close_connection = True
                return
            with lock:                                   # the first scripted event this answer reaches
                for kind in ("stall", "drop"):
                    hit = next((offset for offset in sorted(script[kind]) if script[kind][offset] > 0
                                and first <= offset < stop and (cut is None or offset < cut)), None)
                    if hit is not None:
                        script[kind][hit] -= 1
                        cut, hold = hit, kind == "stall"
                        break
            log.append(("GET", first, last))
            self.send_response(206)
            self.send_header("Content-Range", f"bytes {first}-{last}/{len(body)}")
            self.send_header("Content-Length", str(stop - first))
            self.end_headers()
            at = first
            limit = stop if cut is None else cut
            try:
                while at < limit:
                    piece = body[at:min(limit, at + PIECE)]
                    self.wfile.write(piece)
                    self.wfile.flush()
                    at += len(piece)
                    if script["throttle"]:
                        time.sleep(len(piece) / script["throttle"])
                if hold:
                    time.sleep(stall_seconds)
            except (BrokenPipeError, ConnectionResetError):
                pass
            if cut is not None:
                self.close_connection = True

    return Handler


def serve(path, port, script=None, stall_seconds=3.0):
    """Start the loopback server in a thread. Returns (server, url, log); call server.shutdown() and
    server.server_close() when done."""
    issue = loopback_issue("127.0.0.1", port)
    if issue:
        raise Refusal(issue)
    body = Path(path).read_bytes()
    name = "/" + Path(path).name
    log = []
    server = ThreadingHTTPServer(("127.0.0.1", port), make_handler(body, name, parse_script(script), stall_seconds,
                                                                     log))
    server.daemon_threads = True
    threading.Thread(target=server.serve_forever, daemon=True).start()
    return server, f"http://127.0.0.1:{port}{name}", log


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    commands = parser.add_subparsers(dest="command", required=True)
    serving = commands.add_parser("serve")
    serving.add_argument("archive", type=Path)
    serving.add_argument("--port", type=int, required=True)
    serving.add_argument("--script")
    serving.add_argument("--stall-seconds", type=float, default=3.0)
    args = parser.parse_args(argv)
    try:
        server, url, _ = serve(args.archive, args.port, args.script, args.stall_seconds)
    except (OSError, Refusal) as error:
        print(json.dumps({"issues": [str(error)]}, indent=2))
        return 2
    print(json.dumps({"serving": url, "script": args.script or ""}), flush=True)
    try:
        threading.Event().wait()
    except KeyboardInterrupt:
        pass
    finally:
        server.shutdown()
        server.server_close()
    return 0


if __name__ == "__main__":
    sys.exit(main())
