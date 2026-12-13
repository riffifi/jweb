# jweb 0.2.0

A small, synchronous web microframework for Ject 1.0. It has a router you can
test without making requests, JSON helpers, and a real HTTP/1.x listener built
with Rust and `httparse`. The listener is **IPv4 loopback only**. Use it for
local tools and experiments, not as a production or internet-facing server.

## Run the demo

From this package root, with the Ject 1.0 CLI and a Rust toolchain installed:

```sh
ject examples/hello.ject 8080
```

In another terminal:

```sh
curl -i 'http://127.0.0.1:8080/hello/Ada?style=brief'
curl -i 'http://127.0.0.1:8080/echo' -H 'Content-Type: application/json' --data '{"note":"hello"}'
```

Pass port `0` for an ephemeral port. The optional second argument is the
maximum number of accepted connections before exit (handy for tests).

## Use from another Ject project

From a Ject 1.0 application directory:

```sh
ject add jweb --git https://github.com/riffifi/jweb --branch main
ject native trust jweb
ject install --locked
```

For a local checkout, use `ject add jweb --path ../jweb` instead.

Inspect native dependencies before trusting them; they run with Ject's process
permissions. A `[security]` allowlist must include `jweb` before building it.

```ject
import "jweb" as web

let app = web.router()
web.route(app, "GET", "/users/:id", fn(req) -> web.json({id: req.params.id}))

let listener = web.listen(8080)
print "Listening on http://127.0.0.1:${web.port(listener)}"
web.serve(app, listener)
web.close(listener)
```

## New in 0.2

- `query_params(req)` decodes the query string without changing raw
  `req.query`. `form_params(req)` decodes an
  `application/x-www-form-urlencoded` request body and checks its Content-Type
  (one header, optional parameters). These return a dictionary of decoded
  names to **arrays** of values, preserving duplicate values in request order.
  A field with no '=' has one empty value. Invalid percent escapes or UTF-8
  throw. Limits: 256 fields, 4096 query bytes or 1 MiB form bytes.
- `middleware(app, fn(req,next) … end)` wraps matched routes in registration
  order, outermost first. Call `next(req)` to continue or return a response
  to short-circuit; normally call it at most once. You can update or replace
  the returned response. Middleware applies to matches registered before or after
  it, including HEAD fallback, but does not wrap unmatched 404/405 responses.
  All middleware/handler exceptions still return a generic 500 response.

```ject
web.middleware(app, fn(req, next)
    let out = next(req)
    let headers = out.headers
    headers["x-local-app"] = "notebook"
    return out
end)
web.route(app, "GET", "/search", fn(req) -> web.json(web.query_params(req)))
```

## Router and HTTP helpers

- `route(app, method, pattern, handler)` registers a function of one request.
  Uppercase methods: GET, HEAD, POST, PUT, PATCH, DELETE, OPTIONS. A pattern
  can use a whole-segment parameter such as `/users/:id`. A literal matches
  ahead of a parameter at the first differing segment, and two routes of
  the same method cannot register the same shape. An explicit HEAD route
  takes precedence; otherwise a matching GET route handles HEAD.
- Requests have `method`, `target`, `path`, `query`, `params`, `headers`, and
  `body`. Path, query and parameters are not percent-decoded or normalized.
  Query excludes the first `?`. Header names are lowercase and each has an
  array of values. Bodies must be UTF-8. Treat all input as untrusted.
- `text(body, status=200)`, `json(value, status=200)`, and
  `response(status, body="", headers=nil)` build responses. Headers are
  a single string per name. The listener writes its own framing headers.
  `read_json(req)` parses body text and throws on invalid JSON. It does
  not enforce Content-Type; route handlers may enforce it as needed.
- `request(method, target, headers=nil, body="")` and `dispatch(app, req)`
  exercise your router directly without a socket. Unknown paths are 404;
  wrong methods are 405 with `Allow`; handler exceptions return a generic
  500 page. For real HEAD requests the listener strips the body.
- `listen(port=0)`, `port(listener)`, `close(listener)` manage a listener.
  `serve_one(app, listener, timeout_ms=1000)` returns false for an idle
  accept timeout. `serve(app, listener, max_connections=nil)` loops and
  optionally returns after a fixed total, counting rejected requests too.

## Limits

Only `127.0.0.1` is bound (no wildcard or external interface). Requests accept
only localhost/127.0.0.1 Host headers and refuse foreign Origin or a cross-site
browser fetch marker. These are local-service guardrails, not identity or an
authorization boundary. Any local process can still issue requests.

Per connection: 16 KiB raw request header limit, 64 headers, a 4 KiB
target, 1 MiB request and response body limits, and three-second socket read
and write deadlines. There is one request per connection. No TLS, chunked
transfer, keep-alive, streaming, WebSockets, concurrent request handling,
reverse-proxy support, multipart file uploads or production hardening. Do not bind a
reverse proxy in front of this lightweight server or expose it remotely.
Handler runtime is not bounded by the socket deadlines.

## Verify

```sh
ject check
ject test
cargo test --manifest-path native/Cargo.toml --locked
python3 tests/http_smoke.py
```

The Python smoke test is optional and uses the standard library only. It
runs the Ject demo on a free loopback port and verifies actual HTTP status,
routing, JSON, HEAD, malformed requests and local-origin restrictions. Override
the test CLI with `JECT_BIN=/path/to/ject` if needed.
