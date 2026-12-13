use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, HashMap};
use std::io::{self, Read, Write};
use std::net::{Ipv4Addr, SocketAddrV4, TcpListener, TcpStream};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

const SERVER: &str = "jweb_listener";
const CONNECTION: &str = "jweb_connection";
const HEADER_BYTES: usize = 16 * 1024;
const BODY_BYTES: usize = 1024 * 1024;
const IO_TIME: Duration = Duration::from_secs(3);
const MAX_SERVERS: usize = 16;
const MAX_CONNECTIONS: usize = 64;

type Result<T> = std::result::Result<T, String>;
type Headers = BTreeMap<String, Vec<String>>;

#[derive(Default)]
struct Store {
    id: u64,
    servers: HashMap<u64, Arc<TcpListener>>,
    streams: HashMap<u64, TcpStream>,
}

impl Store {
    fn next_id(&mut self) -> Result<u64> {
        self.id = self.id.checked_add(1).ok_or("resource IDs exhausted")?;
        Ok(self.id)
    }
}

fn store() -> &'static Mutex<Store> {
    static STORE: OnceLock<Mutex<Store>> = OnceLock::new();
    STORE.get_or_init(|| Mutex::new(Store::default()))
}

fn resource(value: &Value, expected: &str) -> Result<u64> {
    let v = value
        .get("$ject_resource")
        .ok_or("expected a jweb resource")?;
    if v.get("type").and_then(Value::as_str) != Some(expected) {
        return Err(format!("expected {expected}"));
    }
    v.get("id")
        .and_then(Value::as_u64)
        .ok_or_else(|| "invalid jweb handle".into())
}

fn server(value: &Value) -> Result<Arc<TcpListener>> {
    let id = resource(value, SERVER)?;
    store()
        .lock()
        .map_err(|_| "jweb state unavailable")?
        .servers
        .get(&id)
        .cloned()
        .ok_or_else(|| "listener is closed".into())
}

fn remaining(until: Instant) -> io::Result<Duration> {
    let duration = until.saturating_duration_since(Instant::now());
    if duration.is_zero() {
        return Err(io::Error::new(
            io::ErrorKind::TimedOut,
            "request deadline exceeded",
        ));
    }
    Ok(duration)
}

fn read_some(stream: &mut TcpStream, dst: &mut [u8], until: Instant) -> io::Result<usize> {
    loop {
        stream.set_read_timeout(Some(remaining(until)?))?;
        match stream.read(dst) {
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            result => return result,
        }
    }
}

fn io_status(error: io::Error) -> u16 {
    if matches!(
        error.kind(),
        io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock
    ) {
        408
    } else {
        400
    }
}

struct Request {
    method: String,
    target: String,
    headers: Headers,
    body: String,
}

fn unique<'a>(headers: &'a Headers, name: &str) -> std::result::Result<Option<&'a str>, u16> {
    match headers.get(name).map(Vec::as_slice) {
        Some([value]) => Ok(Some(value.as_str())),
        Some(_) => Err(400),
        None => Ok(None),
    }
}

fn read_request(stream: &mut TcpStream, port: u16) -> std::result::Result<Request, u16> {
    let until = Instant::now() + IO_TIME;
    let mut buffer = Vec::new();
    let mut read_buf = [0; 4096];
    let end = loop {
        let start = buffer.len().saturating_sub(3);
        let room = (HEADER_BYTES - buffer.len()).min(read_buf.len());
        if room == 0 {
            return Err(431);
        }
        let count = read_some(stream, &mut read_buf[..room], until).map_err(io_status)?;
        if count == 0 {
            return Err(400);
        }
        buffer.extend_from_slice(&read_buf[..count]);
        if let Some(offset) = buffer[start..].windows(4).position(|p| p == b"\r\n\r\n") {
            break start + offset + 4;
        }
    };
    let mut slots = [httparse::EMPTY_HEADER; 64];
    let mut parsed = httparse::Request::new(&mut slots);
    match parsed.parse(&buffer[..end]) {
        Ok(httparse::Status::Complete(n)) if n == end => {}
        Err(httparse::Error::TooManyHeaders) => return Err(431),
        _ => return Err(400),
    }
    let method = parsed.method.ok_or(400u16)?.to_owned();
    let target = parsed.path.ok_or(400u16)?.to_owned();
    if target.len() > 4096 {
        return Err(414);
    }
    if !target.starts_with('/')
        || target.starts_with("//")
        || target.contains(['#', '\\'])
        || target.bytes().any(|b| !(0x21..=0x7e).contains(&b))
    {
        return Err(400);
    }
    let mut headers = Headers::new();
    for h in parsed.headers.iter() {
        let value = std::str::from_utf8(h.value).map_err(|_| 400u16)?;
        headers
            .entry(h.name.to_ascii_lowercase())
            .or_default()
            .push(value.trim_matches([' ', '\t']).to_string());
    }
    let host = unique(&headers, "host")?;
    let localhost = format!("localhost:{port}");
    let ip = format!("127.0.0.1:{port}");
    match host {
        None if parsed.version == Some(1) => return Err(400),
        Some(host)
            if !["localhost", "127.0.0.1", localhost.as_str(), ip.as_str()]
                .iter()
                .any(|name| host.eq_ignore_ascii_case(name)) =>
        {
            return Err(403)
        }
        _ => {}
    }
    if let Some(origin) = unique(&headers, "origin")? {
        if origin != format!("http://{localhost}") && origin != format!("http://{ip}") {
            return Err(403);
        }
    }
    if matches!(unique(&headers, "sec-fetch-site")?, Some("cross-site")) {
        return Err(403);
    }
    if headers.contains_key("expect") {
        return Err(417);
    }
    if headers.contains_key("transfer-encoding") {
        return Err(400);
    }
    let bytes = match unique(&headers, "content-length")? {
        Some(value) => {
            if value.is_empty() || !value.bytes().all(|b| b.is_ascii_digit()) {
                return Err(400);
            }
            value.parse::<usize>().map_err(|_| 413u16)?
        }
        None => 0,
    };
    if bytes > BODY_BYTES {
        return Err(413);
    }
    buffer.truncate(end + bytes);
    while buffer.len() < end + bytes {
        let capacity = (end + bytes - buffer.len()).min(read_buf.len());
        let count = read_some(stream, &mut read_buf[..capacity], until).map_err(io_status)?;
        if count == 0 {
            return Err(400);
        }
        buffer.extend_from_slice(&read_buf[..count]);
    }
    let body = std::str::from_utf8(&buffer[end..])
        .map_err(|_| 400u16)?
        .to_owned();
    Ok(Request {
        method,
        target,
        headers,
        body,
    })
}

fn reason(status: u16) -> &'static str {
    match status {
        200 => "OK",
        201 => "Created",
        202 => "Accepted",
        204 => "No Content",
        301 => "Moved Permanently",
        302 => "Found",
        304 => "Not Modified",
        307 => "Temporary Redirect",
        308 => "Permanent Redirect",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        408 => "Request Timeout",
        409 => "Conflict",
        413 => "Content Too Large",
        414 => "URI Too Long",
        415 => "Unsupported Media Type",
        417 => "Expectation Failed",
        422 => "Unprocessable Content",
        429 => "Too Many Requests",
        431 => "Request Header Fields Too Large",
        500 => "Internal Server Error",
        501 => "Not Implemented",
        503 => "Service Unavailable",
        _ => "Response",
    }
}

fn write_bounded(stream: &mut TcpStream, mut src: &[u8], deadline: Instant) -> io::Result<()> {
    while !src.is_empty() {
        stream.set_write_timeout(Some(remaining(deadline)?))?;
        match stream.write(src) {
            Ok(0) => {
                return Err(io::Error::new(
                    io::ErrorKind::WriteZero,
                    "connection closed",
                ))
            }
            Ok(n) => src = &src[n..],
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

fn write_response(
    stream: &mut TcpStream,
    status: u16,
    headers: &[(String, String)],
    body: &str,
    head: bool,
) -> io::Result<()> {
    let until = Instant::now() + IO_TIME;
    let mut text = format!(
        "HTTP/1.1 {status} {}\r\nConnection: close\r\n",
        reason(status)
    );
    let no_body = matches!(status, 204 | 205 | 304);
    if !matches!(status, 204 | 304) {
        let size = if no_body { 0 } else { body.len() };
        text.push_str(&format!("Content-Length: {size}\r\n"));
    }
    for (name, value) in headers {
        text.push_str(&format!("{name}: {value}\r\n"));
    }
    text.push_str("\r\n");
    write_bounded(stream, text.as_bytes(), until)?;
    if !head && !no_body {
        write_bounded(stream, body.as_bytes(), until)?;
    }
    Ok(())
}

fn error_response(stream: &mut TcpStream, status: u16) {
    let _ = write_response(
        stream,
        status,
        &[("content-type".into(), "text/plain; charset=utf-8".into())],
        reason(status),
        false,
    );
}

fn response_headers(source: &Map<String, Value>) -> Result<Vec<(String, String)>> {
    if source.len() > 32 {
        return Err("at most 32 response headers supported".into());
    }
    let mut headers = BTreeMap::new();
    let mut total = 0;
    for (name, value) in source {
        let name = name.to_ascii_lowercase();
        let value = value.as_str().ok_or("header values must be strings")?;
        if name.is_empty()
            || name
                .bytes()
                .any(|b| !b.is_ascii_alphanumeric() && !b"!#$%&'*+-.^_`|~".contains(&b))
        {
            return Err("invalid response header name".into());
        }
        if matches!(
            name.as_str(),
            "connection" | "transfer-encoding" | "content-length" | "upgrade" | "trailer"
        ) || value
            .bytes()
            .any(|b| b != b'\t' && !(0x20..=0x7e).contains(&b))
        {
            return Err(format!("invalid or managed response header: {name}"));
        }
        total += name.len() + value.len() + 4;
        if total > HEADER_BYTES / 2 || headers.insert(name, value.to_owned()).is_some() {
            return Err("response headers are too large or contain duplicate names".into());
        }
    }
    Ok(headers.into_iter().collect())
}

fn accept(value: &Value, timeout_ms: u64) -> Result<Value> {
    if timeout_ms > 30000 {
        return Err("accept timeout must be 0..30000 milliseconds".into());
    }
    let listener = server(value)?;
    let port = listener.local_addr().map_err(|e| e.to_string())?.port();
    let deadline = Instant::now() + Duration::from_millis(timeout_ms);
    let mut stream = loop {
        match listener.accept() {
            Ok((stream, peer)) => {
                if !peer.ip().is_loopback() {
                    return Err("non-loopback client refused".into());
                }
                break stream;
            }
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => match remaining(deadline) {
                Ok(left) => thread::sleep(left.min(Duration::from_millis(5))),
                Err(_) => return Ok(Value::Null),
            },
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {
                if remaining(deadline).is_err() {
                    return Ok(Value::Null);
                }
            }
            Err(e) => return Err(format!("cannot accept connection: {e}")),
        }
    };
    stream.set_nonblocking(false).map_err(|e| e.to_string())?;
    let req = match read_request(&mut stream, port) {
        Ok(req) => req,
        Err(status) => {
            error_response(&mut stream, status);
            return Ok(json!({"rejected": true}));
        }
    };
    let mut state = store().lock().map_err(|_| "jweb state unavailable")?;
    if state.streams.len() >= MAX_CONNECTIONS {
        drop(state);
        error_response(&mut stream, 503);
        return Ok(json!({"rejected": true}));
    }
    let id = state.next_id()?;
    state.streams.insert(id, stream);
    Ok(
        json!({"rejected": false, "connection": ject_native::resource(id, CONNECTION),
        "method": req.method, "target": req.target, "headers": header_entries(req.headers), "body": req.body}),
    )
}

const FIELD_LIMIT: usize = 256;

fn form_hex(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn decode_component(input: &str) -> Result<String> {
    let mut output = Vec::with_capacity(input.len());
    let mut rest = input.bytes();
    while let Some(b) = rest.next() {
        output.push(match b {
            b'+' => b' ',
            b'%' => {
                let hi = rest.next().and_then(form_hex).ok_or("invalid percent escape")?;
                let lo = rest.next().and_then(form_hex).ok_or("invalid percent escape")?;
                hi * 16 + lo
            }
            byte => byte,
        });
    }
    String::from_utf8(output).map_err(|_| "decoded field is not valid UTF-8".into())
}

fn decode_fields(input: &str, max_bytes: usize) -> Result<Headers> {
    if input.len() > max_bytes {
        return Err(format!("encoded fields exceed {max_bytes} bytes"));
    }
    let mut fields = Headers::new();
    for (i, pair) in input.split('&').filter(|item| !item.is_empty()).enumerate() {
        if i >= FIELD_LIMIT {
            return Err("at most 256 fields supported".into());
        }
        let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
        fields.entry(decode_component(key)?).or_default().push(decode_component(value)?);
    }
    Ok(fields)
}

// Use entry pairs at the ABI boundary so a user-controlled header or field
// name cannot be mistaken for one of the SDK's reserved native-value tags.
fn header_entries(map: Headers) -> Vec<(String, Vec<String>)> {
    map.into_iter().collect()
}

fn call(function: &str, args: Vec<Value>) -> Result<Value> {
    match (function, args.as_slice()) {
        ("decode_query", [text]) => Ok(json!(header_entries(decode_fields(
            text.as_str().ok_or("expected query text")?,
            4096,
        )?))),
        ("decode_form", [text]) => Ok(json!(header_entries(decode_fields(
            text.as_str().ok_or("expected form text")?,
            BODY_BYTES,
        )?))),
        ("listen", [value]) => {
            let port = value
                .as_u64()
                .and_then(|v| u16::try_from(v).ok())
                .ok_or("port must be 0..65535")?;
            let listener = TcpListener::bind(SocketAddrV4::new(Ipv4Addr::LOCALHOST, port))
                .map_err(|e| format!("cannot bind 127.0.0.1:{port}: {e}"))?;
            listener.set_nonblocking(true).map_err(|e| e.to_string())?;
            let mut state = store().lock().map_err(|_| "jweb state unavailable")?;
            if state.servers.len() >= MAX_SERVERS {
                return Err("too many listeners".into());
            }
            let id = state.next_id()?;
            state.servers.insert(id, Arc::new(listener));
            Ok(ject_native::resource(id, SERVER))
        }
        ("port", [value]) => Ok(json!(server(value)?
            .local_addr()
            .map_err(|e| e.to_string())?
            .port())),
        ("accept", [value, timeout]) => accept(
            value,
            timeout
                .as_u64()
                .ok_or("timeout must be a nonnegative integer")?,
        ),
        ("respond", [value, status, headers, body, head]) => {
            let id = resource(value, CONNECTION)?;
            let status = status
                .as_u64()
                .filter(|n| (200..=599).contains(n))
                .ok_or("response status must be 200..599")? as u16;
            let headers = response_headers(
                headers
                    .as_object()
                    .ok_or("response headers must be a dictionary")?,
            )?;
            let body = body
                .as_str()
                .filter(|s| s.len() <= BODY_BYTES)
                .ok_or("response body must be text of at most 1 MiB")?;
            let head = head.as_bool().ok_or("invalid HEAD flag")?;
            let mut stream = store()
                .lock()
                .map_err(|_| "jweb state unavailable")?
                .streams
                .remove(&id)
                .ok_or("connection is closed")?;
            // A disconnected client is not a fatal server error. The only possible
            // errors after consuming the stream are I/O errors to that client.
            Ok(json!(write_response(
                &mut stream,
                status,
                &headers,
                body,
                head
            )
            .is_ok()))
        }
        ("close", [value]) => {
            let id = resource(value, SERVER)?;
            store()
                .lock()
                .map_err(|_| "jweb state unavailable")?
                .servers
                .remove(&id);
            Ok(Value::Null)
        }
        ("__drop_resource", [value]) => {
            let id = value.as_u64().ok_or("invalid resource ID")?;
            let mut state = store().lock().map_err(|_| "jweb state unavailable")?;
            state.servers.remove(&id);
            state.streams.remove(&id);
            Ok(Value::Null)
        }
        _ => Err(format!("invalid jweb call: {function}")),
    }
}

ject_native::ject_plugin!(
    "jweb",
    ["listen", "port", "accept", "respond", "close", "decode_query", "decode_form"],
    call
);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_invalid_and_managed_response_headers() {
        let cases = [
            json!({"Invalid Header": "value"}),
            json!({"X-Label": "line one\r\nline two"}),
            json!({"Content-Length": "3"}),
            json!({"Transfer-Encoding": "chunked"}),
            json!({"Content-Type": "a", "content-type": "b"}),
        ];
        for case in cases {
            assert!(response_headers(case.as_object().unwrap()).is_err());
        }
        let valid = json!({"X-Label": "some value"});
        assert_eq!(
            response_headers(valid.as_object().unwrap()).unwrap(),
            vec![("x-label".to_owned(), "some value".to_owned())]
        );
    }

    #[test]
    fn does_not_override_a_listeners_explicit_close() {
        let listen = call("listen", vec![json!(0)]).unwrap();
        let port = call("port", vec![listen.clone()]).unwrap();
        assert!(port.as_u64().unwrap() > 0);
        call("close", vec![listen.clone()]).unwrap();
        assert!(call("accept", vec![listen, json!(0)]).is_err());
    }
}
