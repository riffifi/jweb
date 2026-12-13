"""Run real TCP/HTTP requests against the bundled Ject app using an ephemeral port."""
import http.client
import json
import os
from pathlib import Path
import re
import socket
import subprocess
import threading

ROOT = Path(__file__).resolve().parents[1]
JECT = os.environ.get("JECT_BIN", "ject")
COUNT = 13


def main():
    process = subprocess.Popen(
        [JECT, "examples/hello.ject", "0", str(COUNT)],
        cwd=ROOT, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True,
    )
    timer = threading.Timer(60, process.kill)
    timer.start()
    try:
        assert process.stdout is not None
        greeting = process.stdout.readline()
        match = re.fullmatch(r"Listening on http://127\.0\.0\.1:(\d+)\s*", greeting)
        if not match:
            out, errors = process.communicate(timeout=5)
            raise AssertionError(f"server did not print a port: {greeting!r} {out!r} {errors}")
        port = int(match.group(1))

        def exchange(method, path, body=None, headers=None):
            client = http.client.HTTPConnection("127.0.0.1", port, timeout=5)
            try:
                client.request(method, path, body=body, headers=headers or {})
                result = client.getresponse()
                return result.status, dict(result.getheaders()), result.read()
            finally:
                client.close()

        def wire(raw):
            with socket.create_connection(("127.0.0.1", port), timeout=5) as conn:
                conn.sendall(raw)
                return conn.makefile("rb").read()

        status, headers, body = exchange("GET", "/")
        assert status == 200 and body == b"Hello from Ject" and headers["Connection"] == "close"
        status, headers, body = exchange("GET", "/hello/Ada?q=1")
        assert status == 200 and json.loads(body) == {"hello": "Ada", "query": "q=1"}
        status, headers, body = exchange("GET", "/query?tag=red&tag=blue&name=Jos%C3%A9+S")
        assert status == 200 and json.loads(body) == {"tag": ["red", "blue"], "name": ["José S"]}
        assert headers["x-jweb-demo"] == "local"
        assert exchange("GET", "/query?x=%")[0] == 400
        status, _, body = exchange("POST", "/echo", json.dumps({"value": "á"}), {
            "Content-Type": "application/json",
        })
        assert status == 201 and json.loads(body) == {"echo": {"value": "á"}}
        assert exchange("POST", "/echo", "not-json")[0] == 400
        status, headers, body = exchange("HEAD", "/")
        assert status == 200 and body == b"" and int(headers["Content-Length"]) == 15
        status, headers, _ = exchange("DELETE", "/hello/Ada")
        assert status == 405 and headers["allow"] == "GET, HEAD"
        assert exchange("GET", "/does-not-exist")[0] == 404
        assert exchange("GET", "/", headers={"Host": "example.org"})[0] == 403
        assert exchange("GET", "/", headers={"Origin": "https://example.org"})[0] == 403
        assert wire(b"POST /echo HTTP/1.1\r\nHost: localhost\r\nContent-Length: 1048577\r\n\r\n").startswith(b"HTTP/1.1 413 ")
        assert wire(b"POST /echo HTTP/1.1\r\nHost: localhost\r\nContent-Length: 0\r\nContent-Length: 1\r\n\r\n").startswith(b"HTTP/1.1 400 ")
        _, errors = process.communicate(timeout=8)
        assert process.returncode == 0, errors
        print(f"Passed {COUNT} HTTP exchanges on a loopback-only Ject server")
    finally:
        timer.cancel()
        if process.poll() is None:
            process.kill()
            process.communicate()


if __name__ == "__main__":
    main()
