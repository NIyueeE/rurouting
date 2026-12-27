//! MCP server for rurouting.
//!
//! `rurouting mcp` speaks newline-delimited JSON-RPC 2.0 over stdio.
//! `rurouting mcp --http <address>` serves a stateless, JSON-only Streamable
//! HTTP endpoint at `POST /mcp` (alias `POST /v1/mcp`). The server implements
//! protocol version 2025-06-18 and exposes the `route`, `drc` and `inspect`
//! tools with JSON Schema 2020-12 input/output contracts.

use std::collections::HashMap;
use std::fs;
use std::io::{BufRead, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use serde_json::{Map, Value, json};

use crate::drc;
use crate::engine::{
    self, DEFAULT_COPPER_TO_EDGE_UM, RouteConfig, parse_board_text, route_and_check,
};
use crate::model::Board;
use crate::ses;

const PROTOCOL_VERSION: &str = "2025-06-18";
const MAX_BODY_BYTES: usize = 32 * 1024 * 1024;
const MAX_HEADER_BYTES: usize = 64 * 1024;
const MAX_CONCURRENT_CONNECTIONS: usize = 32;
const HTTP_TIMEOUT_SECONDS: u64 = 30;
const MCP_PATHS: [&str; 2] = ["/mcp", "/v1/mcp"];

struct RpcError {
    code: i64,
    message: String,
}

impl RpcError {
    fn invalid_params(message: impl Into<String>) -> Self {
        Self {
            code: -32_602,
            message: message.into(),
        }
    }
}

struct HttpRequest {
    method: String,
    path: String,
    headers: HashMap<String, String>,
    body: Vec<u8>,
}

impl HttpRequest {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers.get(name).map(String::as_str)
    }
}

struct HttpError {
    status: &'static str,
    message: String,
}

impl HttpError {
    fn new(status: &'static str, message: impl Into<String>) -> Self {
        Self {
            status,
            message: message.into(),
        }
    }
}

/// Runs the MCP server entry point.
pub fn run(args: &[String]) -> ExitCode {
    let mut http_address: Option<String> = None;
    let mut index = 0_usize;
    while index < args.len() {
        let argument = args[index].as_str();
        match argument {
            "--help" | "-h" => {
                println!("{USAGE}");
                return ExitCode::SUCCESS;
            }
            "--http" | "--listen" => {
                let Some(address) = args.get(index + 1) else {
                    eprintln!("rurouting mcp: {argument} needs an address");
                    return ExitCode::from(2);
                };
                http_address = Some(address.clone());
                index += 2;
                continue;
            }
            other => {
                if let Some(address) = other
                    .strip_prefix("--http=")
                    .or_else(|| other.strip_prefix("--listen="))
                {
                    http_address = Some(address.to_string());
                } else {
                    eprintln!("rurouting mcp: unknown argument '{other}'");
                    return ExitCode::from(2);
                }
            }
        }
        index += 1;
    }
    let result = http_address.map_or_else(run_stdio, |address| run_http(&address));
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("rurouting mcp: {error}");
            ExitCode::from(1)
        }
    }
}

fn run_stdio() -> Result<(), String> {
    let stdin = std::io::stdin();
    let mut stdout = std::io::stdout().lock();
    for line in stdin.lock().lines() {
        let line = line.map_err(|error| error.to_string())?;
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let response = match serde_json::from_str::<Value>(trimmed) {
            Ok(value) => handle_payload(&value),
            Err(error) => Some(error_response(
                &Value::Null,
                -32_700,
                format!("Parse error: {error}"),
            )),
        };
        if let Some(response) = response {
            let text = serde_json::to_string(&response).map_err(|error| error.to_string())?;
            writeln!(stdout, "{text}").map_err(|error| error.to_string())?;
            stdout.flush().map_err(|error| error.to_string())?;
        }
    }
    Ok(())
}

fn run_http(address: &str) -> Result<(), String> {
    let listener =
        TcpListener::bind(address).map_err(|error| format!("cannot bind {address}: {error}"))?;
    let local = listener
        .local_addr()
        .map_err(|error| format!("cannot read local address: {error}"))?;
    let token = std::env::var("RURUTING_MCP_TOKEN")
        .ok()
        .filter(|token| !token.is_empty());
    if !local.ip().is_loopback() && token.is_none() {
        eprintln!(
            "rurouting mcp: warning: listening on non-loopback address {local} without authentication; set RURUTING_MCP_TOKEN"
        );
    }
    println!("rurouting MCP HTTP listening on http://{local}/mcp (alias /v1/mcp)");
    let active = Arc::new(AtomicUsize::new(0));
    for incoming in listener.incoming() {
        match incoming {
            Ok(mut stream) => {
                let previous = active.fetch_add(1, Ordering::SeqCst);
                if previous >= MAX_CONCURRENT_CONNECTIONS {
                    active.fetch_sub(1, Ordering::SeqCst);
                    let _ = stream.set_write_timeout(Some(Duration::from_secs(1)));
                    let _ = send_http_error(
                        &mut stream,
                        "503 Service Unavailable",
                        "too many concurrent connections",
                        &[],
                    );
                    continue;
                }
                let guard = ConnectionGuard(Arc::clone(&active));
                let connection_token = token.clone();
                let spawned = std::thread::Builder::new()
                    .name("rurouting-mcp-http".to_string())
                    .spawn(move || {
                        let _guard = guard;
                        let _ = stream
                            .set_read_timeout(Some(Duration::from_secs(HTTP_TIMEOUT_SECONDS)));
                        let _ = stream
                            .set_write_timeout(Some(Duration::from_secs(HTTP_TIMEOUT_SECONDS)));
                        if let Err(error) = handle_http(&mut stream, connection_token.as_deref()) {
                            eprintln!("rurouting mcp http: {error}");
                        }
                    });
                if let Err(error) = spawned {
                    eprintln!("rurouting mcp http spawn: {error}");
                }
            }
            Err(error) => eprintln!("rurouting mcp http accept: {error}"),
        }
    }
    Ok(())
}

struct ConnectionGuard(Arc<AtomicUsize>);

impl Drop for ConnectionGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

fn handle_http(stream: &mut TcpStream, token: Option<&str>) -> Result<(), String> {
    let request = match read_http_request(stream) {
        Ok(request) => request,
        Err(error) => {
            let body = serde_json::to_vec(&json!({"error": error.message}))
                .map_err(|error| format!("serialize HTTP error: {error}"))?;
            return send_http_response(stream, error.status, "application/json", &body, &[]);
        }
    };
    let origin = request.header("origin").map(str::to_string);
    if let Some(origin) = origin.as_deref()
        && !allowed_origin(origin)
    {
        return send_http_error(stream, "403 Forbidden", "Origin not allowed", &[]);
    }
    if MCP_PATHS.contains(&request.path.as_str())
        && !request.method.eq_ignore_ascii_case("OPTIONS")
        && let Some(expected) = token
        && !bearer_authorized(&request, expected)
    {
        return send_http_error(
            stream,
            "401 Unauthorized",
            "Missing or invalid bearer token",
            &[("WWW-Authenticate", "Bearer")],
        );
    }
    if let Some(version) = request.header("mcp-protocol-version")
        && !supported_protocol_version(version)
    {
        return send_http_error(
            stream,
            "400 Bad Request",
            &format!("Unsupported MCP-Protocol-Version: {version}"),
            &[],
        );
    }
    dispatch_http(stream, &request, origin.as_deref())
}

const fn supported_protocol_version(version: &str) -> bool {
    version.eq_ignore_ascii_case(PROTOCOL_VERSION)
}

fn bearer_authorized(request: &HttpRequest, expected: &str) -> bool {
    let Some(header) = request.header("authorization") else {
        return false;
    };
    let Some((scheme, token)) = header.split_once(' ') else {
        return false;
    };
    scheme.eq_ignore_ascii_case("Bearer")
        && constant_time_eq(token.trim().as_bytes(), expected.as_bytes())
}

fn constant_time_eq(left: &[u8], right: &[u8]) -> bool {
    let mut diff = left.len() ^ right.len();
    let (longer, shorter) = if left.len() >= right.len() {
        (left, right)
    } else {
        (right, left)
    };
    for (a, b) in longer
        .iter()
        .copied()
        .zip(shorter.iter().copied().chain(std::iter::repeat(0)))
    {
        diff |= usize::from(a ^ b);
    }
    diff == 0
}

fn allowed_origin(origin: &str) -> bool {
    if !origin.bytes().all(is_visible_byte) {
        return false;
    }
    let Some(rest) = origin
        .strip_prefix("http://")
        .or_else(|| origin.strip_prefix("https://"))
    else {
        return false;
    };
    let authority = rest.split('/').next().unwrap_or(rest);
    let host = if let Some(after_bracket) = authority.strip_prefix('[') {
        after_bracket.split(']').next().unwrap_or("")
    } else {
        authority.split(':').next().unwrap_or(authority)
    };
    host.eq_ignore_ascii_case("localhost") || host == "127.0.0.1" || host == "::1"
}

const fn is_visible_byte(byte: u8) -> bool {
    byte >= 0x21 && byte <= 0x7e
}

fn is_token_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric()
        || matches!(
            byte,
            b'!' | b'#'
                | b'$'
                | b'%'
                | b'&'
                | b'\''
                | b'*'
                | b'+'
                | b'-'
                | b'.'
                | b'^'
                | b'_'
                | b'`'
                | b'|'
                | b'~'
        )
}

fn is_header_value_byte(byte: u8) -> bool {
    byte == b'\t' || (0x20..=0x7e).contains(&byte)
}

fn read_http_request(stream: &mut TcpStream) -> Result<HttpRequest, HttpError> {
    let (buffer, header_end) = read_http_head(stream)?;
    let header_text = std::str::from_utf8(&buffer[..header_end])
        .map_err(|_| HttpError::new("400 Bad Request", "request headers are not valid UTF-8"))?;
    let (method, path, headers) = parse_http_head(header_text)?;
    let body = read_http_body(
        stream,
        &buffer[(header_end + 4).min(buffer.len())..],
        &method,
        &headers,
    )?;
    Ok(HttpRequest {
        method,
        path,
        headers,
        body,
    })
}

fn read_http_head(stream: &mut TcpStream) -> Result<(Vec<u8>, usize), HttpError> {
    let mut buffer = Vec::new();
    let mut chunk = [0_u8; 4096];
    let header_end = loop {
        if let Some(position) = find_bytes(&buffer, b"\r\n\r\n") {
            break position;
        }
        if buffer.len() > MAX_HEADER_BYTES {
            return Err(HttpError::new(
                "431 Request Header Fields Too Large",
                "request headers too large",
            ));
        }
        let read = stream
            .read(&mut chunk)
            .map_err(|error| read_http_error(&error, "read request"))?;
        if read == 0 {
            return Err(HttpError::new(
                "400 Bad Request",
                "connection closed before request headers",
            ));
        }
        buffer.extend_from_slice(&chunk[..read]);
    };
    if header_end > MAX_HEADER_BYTES {
        return Err(HttpError::new(
            "431 Request Header Fields Too Large",
            "request headers too large",
        ));
    }
    Ok((buffer, header_end))
}

fn parse_http_head(
    header_text: &str,
) -> Result<(String, String, HashMap<String, String>), HttpError> {
    let mut lines = header_text.split("\r\n");
    let request_line = lines
        .next()
        .ok_or_else(|| HttpError::new("400 Bad Request", "missing request line"))?;
    let mut parts = request_line.split_whitespace();
    let method = parts
        .next()
        .ok_or_else(|| HttpError::new("400 Bad Request", "missing HTTP method"))?;
    let target = parts
        .next()
        .ok_or_else(|| HttpError::new("400 Bad Request", "missing request target"))?;
    let version = parts
        .next()
        .ok_or_else(|| HttpError::new("400 Bad Request", "missing HTTP version"))?;
    if parts.next().is_some() {
        return Err(HttpError::new("400 Bad Request", "malformed request line"));
    }
    if !method.bytes().all(is_token_byte)
        || !target.bytes().all(is_visible_byte)
        || !version.bytes().all(is_visible_byte)
    {
        return Err(HttpError::new(
            "400 Bad Request",
            "request line contains invalid characters",
        ));
    }
    if !matches!(version, "HTTP/1.0" | "HTTP/1.1") {
        return Err(HttpError::new(
            "505 HTTP Version Not Supported",
            "only HTTP/1.0 and HTTP/1.1 are supported",
        ));
    }
    if !target.starts_with('/') {
        return Err(HttpError::new(
            "400 Bad Request",
            "request target must start with '/'",
        ));
    }
    let path = target.split('?').next().unwrap_or(target).to_string();
    let mut headers = HashMap::new();
    for line in lines {
        if line.is_empty() {
            continue;
        }
        let (name, value) = line
            .split_once(':')
            .ok_or_else(|| HttpError::new("400 Bad Request", "malformed header"))?;
        let raw_name = name.trim();
        if raw_name.is_empty() || !raw_name.bytes().all(is_token_byte) {
            return Err(HttpError::new("400 Bad Request", "invalid header name"));
        }
        let value = value.trim_matches([' ', '\t']);
        if !value.bytes().all(is_header_value_byte) {
            return Err(HttpError::new("400 Bad Request", "invalid header value"));
        }
        headers.insert(raw_name.to_ascii_lowercase(), value.to_string());
    }
    Ok((method.to_string(), path, headers))
}

fn read_http_body(
    stream: &mut TcpStream,
    initial: &[u8],
    method: &str,
    headers: &HashMap<String, String>,
) -> Result<Vec<u8>, HttpError> {
    if let Some(transfer) = headers.get("transfer-encoding")
        && !transfer.eq_ignore_ascii_case("identity")
    {
        return Err(HttpError::new(
            "501 Not Implemented",
            "Transfer-Encoding is not supported; send Content-Length",
        ));
    }
    let content_length = match headers.get("content-length") {
        Some(value) => Some(
            value
                .parse::<usize>()
                .map_err(|_| HttpError::new("400 Bad Request", "invalid Content-Length"))?,
        ),
        None => None,
    };
    if let Some(length) = content_length
        && length > MAX_BODY_BYTES
    {
        return Err(HttpError::new(
            "413 Payload Too Large",
            "request body exceeds 32 MiB limit",
        ));
    }
    if let Some(expect) = headers.get("expect")
        && !expect.eq_ignore_ascii_case("100-continue")
    {
        return Err(HttpError::new(
            "417 Expectation Failed",
            "only Expect: 100-continue is supported",
        ));
    }
    let wants_body = method.eq_ignore_ascii_case("POST");
    if wants_body && content_length.is_none() {
        return Err(HttpError::new(
            "411 Length Required",
            "POST requests require Content-Length",
        ));
    }
    let body_length = if wants_body {
        content_length.unwrap_or(0)
    } else {
        0
    };
    if headers
        .get("expect")
        .is_some_and(|value| value.eq_ignore_ascii_case("100-continue"))
        && body_length > 0
    {
        stream
            .write_all(b"HTTP/1.1 100 Continue\r\n\r\n")
            .map_err(|error| {
                HttpError::new("400 Bad Request", format!("write 100 Continue: {error}"))
            })?;
        stream.flush().map_err(|error| {
            HttpError::new("400 Bad Request", format!("flush 100 Continue: {error}"))
        })?;
    }
    let mut chunk = [0_u8; 4096];
    let mut body = initial.to_vec();
    while body.len() < body_length {
        let read = stream
            .read(&mut chunk)
            .map_err(|error| read_http_error(&error, "read request body"))?;
        if read == 0 {
            return Err(HttpError::new(
                "400 Bad Request",
                "request body ended early",
            ));
        }
        body.extend_from_slice(&chunk[..read]);
    }
    body.truncate(body_length);
    Ok(body)
}

fn read_http_error(error: &std::io::Error, context: &str) -> HttpError {
    let status = match error.kind() {
        std::io::ErrorKind::TimedOut | std::io::ErrorKind::WouldBlock => "408 Request Timeout",
        _ => "400 Bad Request",
    };
    HttpError::new(status, format!("{context}: {error}"))
}

fn dispatch_http(
    stream: &mut TcpStream,
    request: &HttpRequest,
    allow_origin: Option<&str>,
) -> Result<(), String> {
    let method = request.method.as_str();
    let path = request.path.as_str();
    match (method, path) {
        ("OPTIONS", path) if MCP_PATHS.contains(&path) => handle_preflight(stream, allow_origin),
        ("POST", path) if MCP_PATHS.contains(&path) => {
            handle_mcp_post(stream, request, allow_origin)
        }
        ("GET", "/health") => send_http_response(
            stream,
            "200 OK",
            "text/plain; charset=utf-8",
            b"ok\n",
            &cors_headers(allow_origin),
        ),
        ("GET", "/.well-known/agent.json") => {
            let body = serde_json::to_vec(&agent_card())
                .map_err(|error| format!("serialize agent card: {error}"))?;
            send_http_response(
                stream,
                "200 OK",
                "application/json",
                &body,
                &cors_headers(allow_origin),
            )
        }
        (_, path) if MCP_PATHS.contains(&path) => {
            let mut headers = cors_headers(allow_origin);
            headers.push(("Allow", "POST, OPTIONS"));
            send_http_response(
                stream,
                "405 Method Not Allowed",
                "application/json",
                br#"{"error":"this stateless MCP endpoint only supports POST JSON-RPC requests"}"#,
                &headers,
            )
        }
        (_, "/health" | "/.well-known/agent.json") => {
            let mut headers = cors_headers(allow_origin);
            headers.push(("Allow", "GET"));
            send_http_response(
                stream,
                "405 Method Not Allowed",
                "application/json",
                br#"{"error":"method not allowed"}"#,
                &headers,
            )
        }
        _ => send_http_response(
            stream,
            "404 Not Found",
            "application/json",
            br#"{"error":"not found"}"#,
            &cors_headers(allow_origin),
        ),
    }
}

fn handle_preflight(stream: &mut TcpStream, allow_origin: Option<&str>) -> Result<(), String> {
    let mut headers = cors_headers(allow_origin);
    if allow_origin.is_some() {
        headers.push(("Access-Control-Allow-Methods", "POST, OPTIONS"));
        headers.push((
            "Access-Control-Allow-Headers",
            "Content-Type, Accept, MCP-Protocol-Version, Mcp-Session-Id, Last-Event-ID",
        ));
        headers.push(("Access-Control-Max-Age", "600"));
    }
    send_http_response(
        stream,
        "204 No Content",
        "text/plain; charset=utf-8",
        b"",
        &headers,
    )
}

fn handle_mcp_post(
    stream: &mut TcpStream,
    request: &HttpRequest,
    allow_origin: Option<&str>,
) -> Result<(), String> {
    let cors = cors_headers(allow_origin);
    let content_type = request.header("content-type").unwrap_or_default();
    let media_type = content_type.split(';').next().unwrap_or_default().trim();
    if !media_type.eq_ignore_ascii_case("application/json") {
        return send_http_error(
            stream,
            "415 Unsupported Media Type",
            "Content-Type must be application/json",
            &cors,
        );
    }
    if !accepts_json(request.header("accept")) {
        return send_http_error(
            stream,
            "406 Not Acceptable",
            "Accept must allow application/json",
            &cors,
        );
    }
    let value = match serde_json::from_slice::<Value>(&request.body) {
        Ok(value) => value,
        Err(error) => {
            let response = error_response(&Value::Null, -32_700, format!("Parse error: {error}"));
            let body = serde_json::to_vec(&response)
                .map_err(|error| format!("serialize response: {error}"))?;
            return send_http_response(stream, "400 Bad Request", "application/json", &body, &cors);
        }
    };
    match handle_payload(&value) {
        Some(response) => {
            let body = serde_json::to_vec(&response)
                .map_err(|error| format!("serialize response: {error}"))?;
            let status = if invalid_request_response(&response) {
                "400 Bad Request"
            } else {
                "200 OK"
            };
            send_http_response(stream, status, "application/json", &body, &cors)
        }
        None => send_http_response(stream, "202 Accepted", "application/json", b"", &cors),
    }
}

fn accepts_json(accept: Option<&str>) -> bool {
    let Some(accept) = accept else {
        return true;
    };
    accept.split(',').any(|part| {
        let media = part.split(';').next().unwrap_or_default().trim();
        media.eq_ignore_ascii_case("application/json")
            || media.eq_ignore_ascii_case("application/*")
            || media == "*/*"
    })
}

fn invalid_request_response(response: &Value) -> bool {
    matches!(
        response.pointer("/error/code").and_then(Value::as_i64),
        Some(-32_700 | -32_600)
    )
}

fn cors_headers(origin: Option<&str>) -> Vec<(&str, &str)> {
    let mut headers = vec![("Vary", "Origin")];
    if let Some(origin) = origin {
        headers.push(("Access-Control-Allow-Origin", origin));
    }
    headers
}

fn send_http_response(
    stream: &mut TcpStream,
    status: &str,
    content_type: &str,
    body: &[u8],
    extra_headers: &[(&str, &str)],
) -> Result<(), String> {
    let mut head = format!(
        "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nCache-Control: no-store\r\nX-Content-Type-Options: nosniff\r\nConnection: close\r\n",
        body.len()
    );
    for (name, value) in extra_headers {
        head.push_str(name);
        head.push_str(": ");
        head.push_str(value);
        head.push_str("\r\n");
    }
    head.push_str("\r\n");
    stream
        .write_all(head.as_bytes())
        .map_err(|error| format!("write headers: {error}"))?;
    if !body.is_empty() {
        stream
            .write_all(body)
            .map_err(|error| format!("write body: {error}"))?;
    }
    stream
        .flush()
        .map_err(|error| format!("flush response: {error}"))
}

fn send_http_error(
    stream: &mut TcpStream,
    status: &str,
    message: &str,
    extra_headers: &[(&str, &str)],
) -> Result<(), String> {
    let body = serde_json::to_vec(&json!({"error": message}))
        .map_err(|error| format!("serialize HTTP error: {error}"))?;
    send_http_response(stream, status, "application/json", &body, extra_headers)
}

fn find_bytes(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

fn agent_card() -> Value {
    json!({
        "name": "rurouting",
        "description": "Headless Rust PCB autorouter for Specctra DSN and KiCad JSON designs",
        "version": env!("CARGO_PKG_VERSION"),
        "protocolVersion": PROTOCOL_VERSION,
        "supportedProtocolVersions": [PROTOCOL_VERSION],
        "capabilities": {"tools": {"listChanged": false}},
        "transport": {
            "type": "streamable-http",
            "stateless": true,
            "jsonResponses": true,
            "sse": false,
            "sessions": false,
        },
        "endpoints": {"mcp": "/mcp", "mcpV1": "/v1/mcp"},
    })
}

fn handle_payload(value: &Value) -> Option<Value> {
    if value.is_array() {
        return Some(error_response(
            &Value::Null,
            -32_600,
            "Invalid Request: JSON-RPC batching is not supported",
        ));
    }
    handle_message(value)
}

fn handle_message(message: &Value) -> Option<Value> {
    let Some(object) = message.as_object() else {
        return Some(error_response(
            &Value::Null,
            -32_600,
            "Invalid Request: message must be an object",
        ));
    };
    let id = match object.get("id") {
        None => None,
        Some(Value::String(_) | Value::Number(_)) => object.get("id").cloned(),
        Some(_) => {
            return Some(error_response(
                &Value::Null,
                -32_600,
                "Invalid Request: id must be a string or number",
            ));
        }
    };
    let null_id = Value::Null;
    let error_id = id.as_ref().unwrap_or(&null_id);
    if object.get("jsonrpc").and_then(Value::as_str) != Some("2.0") {
        return Some(error_response(
            error_id,
            -32_600,
            "Invalid Request: jsonrpc must be \"2.0\"",
        ));
    }
    if !object.contains_key("method") {
        if object.contains_key("result") || object.contains_key("error") {
            return None;
        }
        return Some(error_response(
            error_id,
            -32_600,
            "Invalid Request: missing method",
        ));
    }
    let Some(method) = object.get("method").and_then(Value::as_str) else {
        return Some(error_response(
            error_id,
            -32_600,
            "Invalid Request: method must be a string",
        ));
    };
    if method.is_empty() {
        return Some(error_response(
            error_id,
            -32_600,
            "Invalid Request: method must not be empty",
        ));
    }
    let id = id?;
    let params = object.get("params").unwrap_or(&Value::Null);
    let outcome = match method {
        "initialize" => initialize_result(params),
        "ping" => ping_result(params),
        "tools/list" => tools_list_result(params),
        "tools/call" => call_tool(params),
        other => Err(RpcError {
            code: -32_601,
            message: format!("Method not found: {other}"),
        }),
    };
    Some(match outcome {
        Ok(result) => json!({"jsonrpc": "2.0", "id": id, "result": result}),
        Err(error) => error_response(&id, error.code, error.message),
    })
}

fn initialize_result(params: &Value) -> Result<Value, RpcError> {
    let object = params
        .as_object()
        .ok_or_else(|| RpcError::invalid_params("initialize params must be an object"))?;
    reject_unknown_keys(
        object,
        &["protocolVersion", "capabilities", "clientInfo"],
        "initialize",
    )?;
    let requested = object
        .get("protocolVersion")
        .and_then(Value::as_str)
        .filter(|version| !version.is_empty())
        .ok_or_else(|| RpcError::invalid_params("initialize requires a string protocolVersion"))?;
    if object
        .get("capabilities")
        .and_then(Value::as_object)
        .is_none()
    {
        return Err(RpcError::invalid_params(
            "initialize requires a capabilities object",
        ));
    }
    let Some(client) = object.get("clientInfo").and_then(Value::as_object) else {
        return Err(RpcError::invalid_params(
            "initialize requires a clientInfo object",
        ));
    };
    if !client.get("name").is_some_and(Value::is_string)
        || !client.get("version").is_some_and(Value::is_string)
    {
        return Err(RpcError::invalid_params(
            "initialize clientInfo requires string name and version",
        ));
    }
    let negotiated = if requested == PROTOCOL_VERSION {
        requested
    } else {
        PROTOCOL_VERSION
    };
    Ok(json!({
        "protocolVersion": negotiated,
        "capabilities": {"tools": {"listChanged": false}},
        "serverInfo": {
            "name": "rurouting",
            "title": "rurouting PCB autorouter",
            "version": env!("CARGO_PKG_VERSION"),
        },
        "instructions": "Headless Specctra DSN/KiCad autorouter. Use the route, drc and inspect tools.",
    }))
}

fn ping_result(params: &Value) -> Result<Value, RpcError> {
    if !params.is_null() {
        let object = params
            .as_object()
            .ok_or_else(|| RpcError::invalid_params("ping params must be an object"))?;
        reject_unknown_keys(object, &[], "ping")?;
    }
    Ok(json!({}))
}

fn tools_list_result(params: &Value) -> Result<Value, RpcError> {
    if !params.is_null() {
        let object = params
            .as_object()
            .ok_or_else(|| RpcError::invalid_params("tools/list params must be an object"))?;
        reject_unknown_keys(object, &["cursor"], "tools/list")?;
        if let Some(cursor) = object.get("cursor")
            && !cursor.is_null()
        {
            let cursor = cursor
                .as_str()
                .ok_or_else(|| RpcError::invalid_params("tools/list cursor must be a string"))?;
            if !cursor.is_empty() {
                return Err(RpcError::invalid_params(format!(
                    "Invalid cursor: {cursor}"
                )));
            }
        }
    }
    Ok(json!({"tools": tool_definitions()}))
}

fn reject_unknown_keys(
    object: &Map<String, Value>,
    allowed: &[&str],
    context: &str,
) -> Result<(), RpcError> {
    if let Some(meta) = object.get("_meta")
        && !meta.is_object()
    {
        return Err(RpcError::invalid_params(format!(
            "{context} '_meta' must be an object"
        )));
    }
    for key in object.keys() {
        if key != "_meta" && !allowed.contains(&key.as_str()) {
            return Err(RpcError::invalid_params(format!(
                "Unknown {context} parameter '{key}'"
            )));
        }
    }
    Ok(())
}

fn error_response(id: &Value, code: i64, message: impl Into<String>) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": {"code": code, "message": message.into()},
    })
}

fn tool_definitions() -> Vec<Value> {
    vec![
        json!({
            "name": "route",
            "title": "Route PCB",
            "description": "Route a Specctra DSN or KiCad JSON design, optionally write a SES session and DRC report, and return structured routing statistics and DRC results.",
            "inputSchema": route_input_schema(),
            "outputSchema": route_output_schema(),
            "annotations": {
                "readOnlyHint": false,
                "destructiveHint": true,
                "idempotentHint": true,
                "openWorldHint": false,
            },
        }),
        json!({
            "name": "drc",
            "title": "Run DRC",
            "description": "Run design-rule checking on an existing Specctra DSN or KiCad JSON design without routing and return the structured JSON report.",
            "inputSchema": drc_input_schema(),
            "outputSchema": drc_report_schema(),
            "annotations": {
                "readOnlyHint": false,
                "destructiveHint": true,
                "idempotentHint": true,
                "openWorldHint": false,
            },
        }),
        json!({
            "name": "inspect",
            "title": "Inspect PCB",
            "description": "Parse a design and return a structured board summary with layers, nets, classes, pads, planes and wiring counts.",
            "inputSchema": inspect_input_schema(),
            "outputSchema": inspect_output_schema(),
            "annotations": {
                "readOnlyHint": true,
                "destructiveHint": false,
                "idempotentHint": true,
                "openWorldHint": false,
            },
        }),
    ]
}

fn tool_input_schema(name: &str) -> Option<Value> {
    match name {
        "route" => Some(route_input_schema()),
        "drc" => Some(drc_input_schema()),
        "inspect" => Some(inspect_input_schema()),
        _ => None,
    }
}

fn design_input_schema() -> Value {
    json!({
        "design": {
            "type": "string",
            "minLength": 1,
            "description": "Path to the input Specctra DSN or KiCad JSON board; '+' joins supplemental .rules/.kicad_dru/.kicad_pro/.kicad_pcb files."
        },
        "design_text": {
            "type": "string",
            "minLength": 1,
            "description": "Inline Specctra DSN text."
        },
        "name": {
            "type": "string",
            "minLength": 1,
            "description": "Design name used for inline design_text input."
        },
    })
}

fn merge_properties(parts: &[Value]) -> Value {
    let mut properties = Map::new();
    for part in parts {
        if let Some(object) = part.as_object() {
            for (key, value) in object {
                properties.insert(key.clone(), value.clone());
            }
        }
    }
    Value::Object(properties)
}

fn output_options_schema() -> Value {
    json!({
        "output": {
            "type": "string",
            "minLength": 1,
            "description": "Optional output path for the routed Specctra SES session."
        },
        "drc_output": {
            "type": "string",
            "minLength": 1,
            "description": "Optional output path for the JSON DRC report."
        },
        "include_session": {
            "type": "boolean",
            "description": "Include generated SES text in the structured result (default false)."
        },
    })
}

fn routing_options_schema() -> Value {
    json!({
        "max_passes": {
            "type": "integer",
            "minimum": 1,
            "description": "Routing passes per negotiation round (default 10)."
        },
        "grid_pitch_um": {
            "type": "number",
            "exclusiveMinimum": 0,
            "description": "Explicit grid pitch in micrometres (default adaptive 25-100 um)."
        },
        "copper_to_edge_um": {
            "type": "number",
            "minimum": 0,
            "description": "Copper-to-board-edge clearance in micrometres (default 250)."
        },
        "plane_as_obstacle": {
            "type": "boolean",
            "description": "Treat planes as obstacles for foreign nets (default false)."
        },
        "optimizer_enabled": {
            "type": "boolean",
            "description": "Enable the post-route optimizer (default true)."
        },
        "optimizer_passes": {
            "type": "integer",
            "minimum": 0,
            "description": "Optimizer passes (default 2)."
        },
        "optimizer_improvement_threshold": {
            "type": "number",
            "minimum": 0,
            "description": "Stop optimizing when a pass improves weighted cost by less than this percent (default 2.5)."
        },
        "max_threads": {
            "type": "integer",
            "minimum": 0,
            "description": "Worker threads; 0 uses all available cores (default 0)."
        },
        "fanout_enabled": {
            "type": "boolean",
            "description": "Pre-place fanout vias for high-pin-count components (default false)."
        },
        "fanout_min_pins": {
            "type": "integer",
            "minimum": 2,
            "description": "Minimum unique pins for fanout via placement (default 12)."
        },
        "teardrops_enabled": {
            "type": "boolean",
            "description": "Add widened teardrop stubs at pad-to-trace junctions (default false)."
        },
        "negotiation_rounds": {
            "type": "integer",
            "minimum": 1,
            "description": "Negotiated-congestion rounds; 1 disables negotiation (default 4)."
        },
        "max_steps": {
            "type": "integer",
            "minimum": 0,
            "description": "Deterministic per-search A* step limit; 0 disables the limit (default 10000000)."
        },
        "gpu_enabled": {
            "type": "boolean",
            "description": "Use GPU obstacle-map rasterization when the build has the gpu feature; defaults to true when compiled with it, with CPU fallback."
        },
        "octilinear_style_enabled": {
            "type": "boolean",
            "description": "Rewrite final traces into clearance-checked octilinear segments (default false)."
        },
    })
}

fn class_options_schema() -> Value {
    json!({
        "priority_net_classes": {
            "type": "array",
            "items": {"type": "string", "minLength": 1},
            "description": "Net class names routed before other classes."
        },
        "ignore_net_classes": {
            "type": "array",
            "items": {"type": "string", "minLength": 1},
            "description": "Net class names skipped during routing."
        },
    })
}

fn route_input_schema() -> Value {
    let properties = merge_properties(&[
        design_input_schema(),
        output_options_schema(),
        routing_options_schema(),
        class_options_schema(),
    ]);
    json!({
        "type": "object",
        "additionalProperties": false,
        "oneOf": [
            {"required": ["design"]},
            {"required": ["design_text"]},
        ],
        "properties": properties,
    })
}

fn drc_input_schema() -> Value {
    let properties = merge_properties(&[
        design_input_schema(),
        json!({
            "output": {
                "type": "string",
                "minLength": 1,
                "description": "Optional output path for the JSON DRC report."
            },
            "copper_to_edge_um": {
                "type": "number",
                "minimum": 0,
                "description": "Copper-to-board-edge clearance in micrometres (default 250)."
            },
        }),
    ]);
    json!({
        "type": "object",
        "additionalProperties": false,
        "oneOf": [
            {"required": ["design"]},
            {"required": ["design_text"]},
        ],
        "properties": properties,
    })
}

fn inspect_input_schema() -> Value {
    json!({
        "type": "object",
        "additionalProperties": false,
        "oneOf": [
            {"required": ["design"]},
            {"required": ["design_text"]},
        ],
        "properties": design_input_schema(),
    })
}

fn drc_report_schema() -> Value {
    json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["violations"],
        "properties": {
            "violations": {
                "type": "array",
                "items": {
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["type", "layer", "net", "net2", "item", "item2", "x", "y", "required"],
                    "properties": {
                        "type": {"type": "string", "enum": ["clearance", "edge_clearance"]},
                        "layer": {"type": "string"},
                        "net": {"type": ["string", "null"]},
                        "net2": {"type": ["string", "null"]},
                        "item": {"type": "string"},
                        "item2": {"type": "string"},
                        "x": {"type": "integer"},
                        "y": {"type": "integer"},
                        "required": {"type": "integer"},
                    },
                },
            },
        },
    })
}

fn route_output_schema() -> Value {
    json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["board", "routing", "unrouted", "drc", "wrote"],
        "properties": {
            "board": {
                "type": "object",
                "additionalProperties": false,
                "required": ["name", "layers", "nets", "pads"],
                "properties": {
                    "name": {"type": "string"},
                    "layers": {"type": "integer"},
                    "nets": {"type": "integer"},
                    "pads": {"type": "integer"},
                },
            },
            "routing": {
                "type": "object",
                "additionalProperties": false,
                "required": [
                    "connections", "routed", "unrouted", "passes", "nodes",
                    "optimizer_improved", "optimizer_vias_saved", "fanout_vias",
                    "teardrops", "negotiation_rounds", "grid_pitch", "grid_width",
                    "grid_height", "gpu_maps", "grid_refinements", "style_traces"
                ],
                "properties": {
                    "connections": {"type": "integer"},
                    "routed": {"type": "integer"},
                    "unrouted": {"type": "integer"},
                    "passes": {"type": "integer"},
                    "nodes": {"type": "integer"},
                    "optimizer_improved": {"type": "integer"},
                    "optimizer_vias_saved": {"type": "integer"},
                    "fanout_vias": {"type": "integer"},
                    "teardrops": {"type": "integer"},
                    "negotiation_rounds": {"type": "integer"},
                    "grid_pitch": {"type": "integer"},
                    "grid_width": {"type": "integer"},
                    "grid_height": {"type": "integer"},
                    "gpu_maps": {"type": "integer"},
                    "grid_refinements": {"type": "integer"},
                    "style_traces": {"type": "integer"},
                },
            },
            "unrouted": {
                "type": "array",
                "items": {
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["net", "from", "to"],
                    "properties": {
                        "net": {"type": "string"},
                        "from": {"type": "string"},
                        "to": {"type": "string"},
                    },
                },
            },
            "drc": drc_report_schema(),
            "wrote": {
                "type": "object",
                "additionalProperties": false,
                "required": ["session", "drc"],
                "properties": {
                    "session": {"type": ["string", "null"]},
                    "drc": {"type": ["string", "null"]},
                },
            },
            "session": {"type": "string"},
        },
    })
}

fn inspect_output_schema() -> Value {
    json!({
        "type": "object",
        "additionalProperties": false,
        "required": [
            "name", "resolution", "layers", "nets", "classes", "pads", "vias",
            "planes", "keepouts", "existing_traces", "existing_vias", "components"
        ],
        "properties": {
            "name": {"type": "string"},
            "resolution": {
                "type": "object",
                "additionalProperties": false,
                "required": ["unit", "value"],
                "properties": {
                    "unit": {"type": "string"},
                    "value": {"type": "integer"},
                },
            },
            "layers": {
                "type": "array",
                "items": {
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["name", "signal"],
                    "properties": {
                        "name": {"type": "string"},
                        "signal": {"type": "boolean"},
                    },
                },
            },
            "nets": {
                "type": "array",
                "items": {
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["index", "name", "class", "pins"],
                    "properties": {
                        "index": {"type": "integer"},
                        "name": {"type": "string"},
                        "class": {"type": "string"},
                        "pins": {"type": "integer"},
                    },
                },
            },
            "classes": {
                "type": "array",
                "items": {
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["name", "width", "clearance", "nets"],
                    "properties": {
                        "name": {"type": "string"},
                        "width": {"type": "integer"},
                        "clearance": {"type": "integer"},
                        "nets": {"type": "integer"},
                    },
                },
            },
            "pads": {"type": "integer"},
            "vias": {"type": "integer"},
            "planes": {
                "type": "array",
                "items": {
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["index", "net", "layer"],
                    "properties": {
                        "index": {"type": "integer"},
                        "net": {"type": "string"},
                        "layer": {"type": "string"},
                    },
                },
            },
            "keepouts": {"type": "integer"},
            "existing_traces": {"type": "integer"},
            "existing_vias": {"type": "integer"},
            "components": {"type": "integer"},
        },
    })
}

fn call_tool(params: &Value) -> Result<Value, RpcError> {
    let object = params
        .as_object()
        .ok_or_else(|| RpcError::invalid_params("tools/call params must be an object"))?;
    reject_unknown_keys(object, &["name", "arguments"], "tools/call")?;
    let name = object
        .get("name")
        .and_then(Value::as_str)
        .filter(|name| !name.is_empty())
        .ok_or_else(|| RpcError::invalid_params("tools/call requires a non-empty tool name"))?;
    let no_arguments = json!({});
    let arguments = match object.get("arguments") {
        None | Some(Value::Null) => &no_arguments,
        Some(value) => value,
    };
    let Some(input_schema) = tool_input_schema(name) else {
        return Err(RpcError::invalid_params(format!("Unknown tool: {name}")));
    };
    validate_schema(&input_schema, arguments, "arguments")
        .map_err(|message| RpcError::invalid_params(format!("Invalid arguments: {message}")))?;
    let result = match name {
        "route" => run_route_tool(arguments),
        "drc" => run_drc_tool(arguments),
        "inspect" => run_inspect_tool(arguments),
        _ => return Err(RpcError::invalid_params(format!("Unknown tool: {name}"))),
    };
    Ok(tool_result(result))
}

fn tool_result(result: Result<Value, String>) -> Value {
    match result {
        Ok(value) => {
            let text = serde_json::to_string_pretty(&value).unwrap_or_else(|_| String::from("{}"));
            json!({
                "content": [{"type": "text", "text": text}],
                "structuredContent": value,
                "isError": false,
            })
        }
        Err(error) => json!({
            "content": [{"type": "text", "text": error}],
            "isError": true,
        }),
    }
}

fn validate_schema(schema: &Value, value: &Value, path: &str) -> Result<(), String> {
    if let Some(expected) = schema.get("type") {
        let matches = match expected {
            Value::String(kind) => schema_type_matches(kind, value),
            Value::Array(kinds) => kinds
                .iter()
                .filter_map(Value::as_str)
                .any(|kind| schema_type_matches(kind, value)),
            _ => true,
        };
        if !matches {
            return Err(format!("{path} must be {}", describe_types(expected)));
        }
    }
    if let Some(options) = schema.get("oneOf").and_then(Value::as_array) {
        let matches = options
            .iter()
            .filter(|option| validate_schema(option, value, path).is_ok())
            .count();
        if matches != 1 {
            let forms: Vec<String> = options
                .iter()
                .filter_map(|option| {
                    option
                        .get("required")
                        .and_then(Value::as_array)
                        .map(|required| {
                            required
                                .iter()
                                .filter_map(Value::as_str)
                                .collect::<Vec<_>>()
                                .join("+")
                        })
                })
                .collect();
            return Err(format!(
                "{path} must match exactly one of: {}",
                forms.join(" or ")
            ));
        }
    }
    if let Some(values) = schema.get("enum").and_then(Value::as_array)
        && !values.iter().any(|candidate| candidate == value)
    {
        return Err(format!("{path} must be one of {values:?}"));
    }
    if let Some(minimum) = schema.get("minimum").and_then(Value::as_f64)
        && let Some(number) = value.as_f64()
        && number < minimum
    {
        return Err(format!("{path} must be at least {minimum}"));
    }
    if let Some(minimum) = schema.get("exclusiveMinimum").and_then(Value::as_f64)
        && let Some(number) = value.as_f64()
        && number <= minimum
    {
        return Err(format!("{path} must be greater than {minimum}"));
    }
    if let Some(min_len) = schema.get("minLength").and_then(Value::as_u64)
        && let Some(text) = value.as_str()
        && usize::try_from(min_len).is_ok_and(|min_len| text.chars().count() < min_len)
    {
        return Err(format!("{path} must have at least {min_len} character(s)"));
    }
    if let Some(required) = schema.get("required").and_then(Value::as_array) {
        let Some(object) = value.as_object() else {
            return Err(format!("{path} must be an object"));
        };
        for key in required.iter().filter_map(Value::as_str) {
            if !object.contains_key(key) {
                return Err(format!("{path}.{key} is required"));
            }
        }
    }
    if let Some(properties) = schema.get("properties").and_then(Value::as_object) {
        let Some(object) = value.as_object() else {
            return Err(format!("{path} must be an object"));
        };
        let deny_extra = schema.get("additionalProperties").and_then(Value::as_bool) == Some(false);
        for (key, item) in object {
            if let Some(property_schema) = properties.get(key) {
                validate_schema(property_schema, item, &format!("{path}.{key}"))?;
            } else if deny_extra {
                return Err(format!("{path}.{key} is not allowed"));
            }
        }
    } else if schema.get("additionalProperties").and_then(Value::as_bool) == Some(false)
        && let Some(object) = value.as_object()
        && !object.is_empty()
    {
        return Err(format!("{path} does not allow properties"));
    }
    if let Some(item_schema) = schema.get("items")
        && let Some(array) = value.as_array()
    {
        for (index, item) in array.iter().enumerate() {
            validate_schema(item_schema, item, &format!("{path}[{index}]"))?;
        }
    }
    Ok(())
}

fn schema_type_matches(kind: &str, value: &Value) -> bool {
    match kind {
        "object" => value.is_object(),
        "array" => value.is_array(),
        "string" => value.is_string(),
        "boolean" => value.is_boolean(),
        "null" => value.is_null(),
        "number" => value.is_number(),
        "integer" => value.is_i64() || value.is_u64(),
        _ => true,
    }
}

fn describe_types(expected: &Value) -> String {
    match expected {
        Value::String(kind) => kind.clone(),
        Value::Array(kinds) => kinds
            .iter()
            .filter_map(Value::as_str)
            .collect::<Vec<_>>()
            .join(" or "),
        _ => String::from("valid"),
    }
}

fn config_from_args(args: &Value) -> Result<RouteConfig, String> {
    let mut config = RouteConfig::default();
    if let Some(value) = arg_u32(args, "max_passes")? {
        config.max_passes = value;
    }
    if let Some(value) = arg_f64(args, "grid_pitch_um")? {
        config.grid_pitch_um = Some(value);
    }
    if let Some(value) = arg_f64(args, "copper_to_edge_um")? {
        config.copper_to_edge_um = value;
    }
    if let Some(value) = arg_bool(args, "plane_as_obstacle")? {
        config.plane_as_obstacle = value;
    }
    if let Some(value) = arg_bool(args, "optimizer_enabled")? {
        config.optimizer = value;
    }
    if let Some(value) = arg_u32(args, "optimizer_passes")? {
        config.optimizer_passes = value;
    }
    if let Some(value) = arg_f64(args, "optimizer_improvement_threshold")? {
        config.optimizer_improvement_threshold = value;
    }
    if let Some(value) = arg_u32(args, "max_threads")? {
        config.max_threads = usize::try_from(value).map_err(|_| "max_threads too large")?;
    }
    if let Some(value) = arg_bool(args, "fanout_enabled")? {
        config.fanout = value;
    }
    if let Some(value) = arg_u32(args, "fanout_min_pins")? {
        config.fanout_min_pins = usize::try_from(value).map_err(|_| "fanout_min_pins too large")?;
    }
    if let Some(value) = arg_bool(args, "teardrops_enabled")? {
        config.teardrops = value;
    }
    if let Some(value) = arg_u32(args, "negotiation_rounds")? {
        config.negotiation_rounds = value;
    }
    if let Some(value) = args.get("max_steps")
        && !value.is_null()
    {
        config.max_steps = value
            .as_u64()
            .ok_or_else(|| "'max_steps' must be a non-negative integer".to_string())?;
    }
    if let Some(value) = arg_string_list(args, "priority_net_classes")? {
        config.priority_net_classes = value;
    }
    if let Some(value) = arg_bool(args, "gpu_enabled")? {
        config.gpu = value;
    }
    if let Some(value) = arg_bool(args, "octilinear_style_enabled")? {
        config.octilinear_style = value;
    }
    if let Some(value) = arg_string_list(args, "ignore_net_classes")? {
        config.ignore_net_classes = value;
    }
    Ok(config)
}

fn run_route_tool(args: &Value) -> Result<Value, String> {
    let (board, session_name, copper_override) = load_design(args)?;
    let mut config = config_from_args(args)?;
    if arg_f64(args, "copper_to_edge_um")?.is_none()
        && let Some(value) = copper_override
    {
        config.copper_to_edge_um = value;
    }
    let options = config.to_router_options(&board);
    let (routing, report) = route_and_check(&board, &options);
    let include_session = arg_bool(args, "include_session")?.unwrap_or(false);
    let output = arg_str(args, "output");
    let drc_output = arg_str(args, "drc_output");
    let ses_text = if include_session || output.is_some() {
        Some(ses::write_ses(
            &board,
            &routing.traces,
            &routing.vias,
            &session_name,
        ))
    } else {
        None
    };
    if let Some(path) = output {
        let text = ses_text.as_deref().unwrap_or_default();
        fs::write(path, text).map_err(|error| format!("cannot write {path}: {error}"))?;
    }
    if let Some(path) = drc_output {
        fs::write(path, report.to_json())
            .map_err(|error| format!("cannot write {path}: {error}"))?;
    }
    let stats = &routing.stats;
    let unrouted: Vec<Value> = routing
        .unrouted
        .iter()
        .map(|entry| {
            json!({
                "net": entry.net,
                "from": format!("{}-{}", entry.from.component, entry.from.pin),
                "to": entry.to,
            })
        })
        .collect();
    let drc_json = serde_json::from_str::<Value>(&report.to_json())
        .map_err(|error| format!("serialize DRC report: {error}"))?;
    let mut summary = json!({
        "board": {
            "name": board.name,
            "layers": board.layers.len(),
            "nets": board.nets.len(),
            "pads": board.pads.len(),
        },
        "routing": {
            "connections": stats.connections,
            "routed": stats.routed,
            "unrouted": stats.unrouted,
            "passes": stats.passes,
            "nodes": stats.nodes,
            "optimizer_improved": stats.optimizer_improved,
            "optimizer_vias_saved": stats.optimizer_vias_saved,
            "fanout_vias": stats.fanout_vias,
            "teardrops": stats.teardrops,
            "negotiation_rounds": stats.negotiation_rounds,
            "grid_pitch": stats.grid_pitch,
            "grid_width": stats.grid_width,
            "grid_height": stats.grid_height,
            "gpu_maps": stats.gpu_maps,
            "grid_refinements": stats.grid_refinements,
            "style_traces": stats.style_traces,
        },
        "unrouted": unrouted,
        "drc": drc_json,
        "wrote": {
            "session": output,
            "drc": drc_output,
        },
    });
    if include_session && let Some(text) = ses_text {
        summary["session"] = json!(text);
    }
    Ok(summary)
}

fn run_drc_tool(args: &Value) -> Result<Value, String> {
    let (board, _, copper_override) = load_design(args)?;
    let copper_to_edge_um = arg_f64(args, "copper_to_edge_um")?
        .or(copper_override)
        .unwrap_or(DEFAULT_COPPER_TO_EDGE_UM);
    let units_per_micrometer = board.resolution.units_per_micrometer();
    let copper_to_edge = {
        #[expect(
            clippy::cast_possible_truncation,
            reason = "micrometre values are small positive lengths"
        )]
        let value = (copper_to_edge_um * units_per_micrometer).round() as i64;
        value.max(0)
    };
    let report = drc::check_board(&board, &[], &[], copper_to_edge);
    let json = report.to_json();
    if let Some(path) = arg_str(args, "output") {
        fs::write(path, &json).map_err(|error| format!("cannot write {path}: {error}"))?;
    }
    serde_json::from_str::<Value>(&json).map_err(|error| format!("serialize DRC report: {error}"))
}

fn run_inspect_tool(args: &Value) -> Result<Value, String> {
    let (board, _, _) = load_design(args)?;
    let layers: Vec<Value> = board
        .layers
        .iter()
        .map(|layer| json!({"name": layer.name, "signal": layer.signal}))
        .collect();
    let classes: Vec<Value> = board
        .classes
        .iter()
        .map(|class| {
            json!({
                "name": class.name,
                "width": class.width,
                "clearance": class.clearance,
                "nets": class.nets.len(),
            })
        })
        .collect();
    let planes: Vec<Value> = board
        .planes
        .iter()
        .enumerate()
        .map(|(index, plane)| {
            json!({
                "index": index,
                "net": board.nets.get(plane.net).map_or("", |net| net.name.as_str()),
                "layer": board.layers.get(plane.layer).map_or("", |layer| layer.name.as_str()),
            })
        })
        .collect();
    let nets: Vec<Value> = board
        .nets
        .iter()
        .enumerate()
        .map(|(index, net)| {
            json!({
                "index": index,
                "name": net.name,
                "class": board.classes.get(net.class).map_or("", |class| class.name.as_str()),
                "pins": net.pins.len(),
            })
        })
        .collect();
    Ok(json!({
        "name": board.name,
        "resolution": {
            "unit": board.resolution.unit.as_str(),
            "value": board.resolution.value,
        },
        "layers": layers,
        "nets": nets,
        "classes": classes,
        "pads": board.pads.len(),
        "vias": board.vias.len(),
        "planes": planes,
        "keepouts": board.keepouts.len(),
        "existing_traces": board.traces.len(),
        "existing_vias": board.placed_vias.len(),
        "components": board.components.len(),
    }))
}

fn load_design(args: &Value) -> Result<(Board, String, Option<f64>), String> {
    if let Some(path) = arg_str(args, "design") {
        let loaded = engine::load_design(&[PathBuf::from(path)])?;
        return Ok((loaded.board, loaded.session_name, loaded.copper_to_edge_um));
    }
    if let Some(text) = arg_str(args, "design_text") {
        let name = arg_str(args, "name").unwrap_or("design");
        let board = parse_board_text(text, name)?;
        return Ok((board, name.to_string(), None));
    }
    Err("tool requires 'design' (file path) or 'design_text'".to_string())
}

fn arg_str<'a>(args: &'a Value, key: &str) -> Option<&'a str> {
    args.get(key).and_then(Value::as_str)
}

fn arg_bool(args: &Value, key: &str) -> Result<Option<bool>, String> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(value) => value
            .as_bool()
            .map(Some)
            .ok_or_else(|| format!("'{key}' must be a boolean")),
    }
}

fn arg_u32(args: &Value, key: &str) -> Result<Option<u32>, String> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(value) => value
            .as_u64()
            .and_then(|number| u32::try_from(number).ok())
            .map(Some)
            .ok_or_else(|| format!("'{key}' must be a non-negative integer")),
    }
}

fn arg_f64(args: &Value, key: &str) -> Result<Option<f64>, String> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(value) => value
            .as_f64()
            .map(Some)
            .ok_or_else(|| format!("'{key}' must be a number")),
    }
}

fn arg_string_list(args: &Value, key: &str) -> Result<Option<Vec<String>>, String> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Array(items)) => {
            let mut result = Vec::with_capacity(items.len());
            for item in items {
                let Some(text) = item.as_str() else {
                    return Err(format!("'{key}' must contain only strings"));
                };
                result.push(text.to_string());
            }
            Ok(Some(result))
        }
        Some(_) => Err(format!("'{key}' must be an array of strings")),
    }
}

const USAGE: &str = "\
rurouting MCP server

USAGE:
  rurouting mcp                      newline-delimited JSON-RPC over stdio
  rurouting mcp --http <address>     stateless Streamable HTTP at POST /mcp
                                     (alias /v1/mcp; e.g. 127.0.0.1:8765)

TOOLS:
  route     route a DSN/KiCad design, optionally write SES/DRC files
  drc       run DRC on an existing design
  inspect   return a board summary
";

#[cfg(test)]
mod tests {
    use std::io::{Read, Write};
    use std::net::{TcpListener, TcpStream};
    use std::time::Duration;

    use serde_json::{Value, json};

    use super::{PROTOCOL_VERSION, handle_http, handle_payload, validate_schema};

    fn fixture(name: &str) -> String {
        format!("{}/tests/fixtures/{name}", env!("CARGO_MANIFEST_DIR"))
    }

    fn initialize_request(protocol_version: &str) -> Value {
        json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {
                "protocolVersion": protocol_version,
                "capabilities": {},
                "clientInfo": {"name": "rurouting-test", "version": "1.0.0"},
            },
        })
    }

    fn dispatch(request: &Value) -> Result<Value, String> {
        handle_payload(request).ok_or_else(|| "no response".to_string())
    }

    fn response_error(response: &Value) -> Result<(i64, String), String> {
        let error = response
            .get("error")
            .ok_or_else(|| format!("unexpected response: {response}"))?;
        let code = error
            .get("code")
            .and_then(Value::as_i64)
            .ok_or_else(|| "missing error code".to_string())?;
        let message = error
            .get("message")
            .and_then(Value::as_str)
            .ok_or_else(|| "missing error message".to_string())?
            .to_string();
        Ok((code, message))
    }

    fn call_tool_result(name: &str, arguments: &Value) -> Result<Value, String> {
        let response = dispatch(&json!({
            "jsonrpc": "2.0",
            "id": 7,
            "method": "tools/call",
            "params": {"name": name, "arguments": arguments},
        }))?;
        if let Some(error) = response.get("error") {
            return Err(format!("JSON-RPC error: {error}"));
        }
        response
            .get("result")
            .cloned()
            .ok_or_else(|| "missing result".to_string())
    }

    fn tool_definition(name: &str) -> Result<Value, String> {
        let response = dispatch(&json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/list",
            "params": {},
        }))?;
        response
            .pointer("/result/tools")
            .and_then(Value::as_array)
            .and_then(|tools| {
                tools
                    .iter()
                    .find(|tool| tool.get("name").and_then(Value::as_str) == Some(name))
            })
            .cloned()
            .ok_or_else(|| format!("missing tool {name}"))
    }

    fn http_exchange(request: &str) -> Result<String, String> {
        http_exchange_with_token(request, None)
    }

    fn http_exchange_with_token(request: &str, token: Option<&str>) -> Result<String, String> {
        let listener = TcpListener::bind("127.0.0.1:0").map_err(|error| error.to_string())?;
        let address = listener.local_addr().map_err(|error| error.to_string())?;
        let token = token.map(str::to_string);
        let server = std::thread::spawn(move || -> Result<(), String> {
            let (mut stream, _) = listener.accept().map_err(|error| error.to_string())?;
            handle_http(&mut stream, token.as_deref())
        });
        let mut client = TcpStream::connect(address).map_err(|error| error.to_string())?;
        client
            .set_read_timeout(Some(Duration::from_secs(5)))
            .map_err(|error| error.to_string())?;
        client
            .set_write_timeout(Some(Duration::from_secs(5)))
            .map_err(|error| error.to_string())?;
        client
            .write_all(request.as_bytes())
            .map_err(|error| error.to_string())?;
        let _ = client.shutdown(std::net::Shutdown::Write);
        let mut response = Vec::new();
        client
            .read_to_end(&mut response)
            .map_err(|error| error.to_string())?;
        server
            .join()
            .map_err(|_| "HTTP test server panicked".to_string())??;
        String::from_utf8(response).map_err(|error| error.to_string())
    }

    fn http_request(method: &str, path: &str, headers: &[(&str, &str)], body: &str) -> String {
        let mut request = format!(
            "{method} {path} HTTP/1.1\r\nHost: localhost\r\nContent-Length: {}\r\n",
            body.len()
        );
        for (name, value) in headers {
            request.push_str(name);
            request.push_str(": ");
            request.push_str(value);
            request.push_str("\r\n");
        }
        request.push_str("\r\n");
        request.push_str(body);
        request
    }

    fn split_http_response(response: &str) -> Result<(&str, &str), String> {
        response
            .split_once("\r\n\r\n")
            .ok_or_else(|| format!("malformed HTTP response: {response}"))
    }

    #[test]
    fn initialize_negotiates_version_and_requires_shape() -> Result<(), String> {
        let response = dispatch(&initialize_request(PROTOCOL_VERSION))?;
        let result = response
            .get("result")
            .ok_or_else(|| "missing initialize result".to_string())?;
        assert_eq!(
            result.get("protocolVersion").and_then(Value::as_str),
            Some(PROTOCOL_VERSION)
        );
        assert_eq!(
            result
                .pointer("/capabilities/tools/listChanged")
                .and_then(Value::as_bool),
            Some(false)
        );
        assert_eq!(
            result.pointer("/serverInfo/name").and_then(Value::as_str),
            Some("rurouting")
        );

        let older = dispatch(&initialize_request("2025-03-26"))?;
        assert_eq!(
            older
                .pointer("/result/protocolVersion")
                .and_then(Value::as_str),
            Some(PROTOCOL_VERSION)
        );

        let missing = dispatch(&json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "initialize",
            "params": {"protocolVersion": PROTOCOL_VERSION},
        }))?;
        let (code, message) = response_error(&missing)?;
        assert_eq!(code, -32_602);
        assert!(message.contains("capabilities"), "{message}");

        let mut invalid_client = initialize_request(PROTOCOL_VERSION);
        invalid_client["params"]["clientInfo"] = json!({"name": "test"});
        let response = dispatch(&invalid_client)?;
        let (code, message) = response_error(&response)?;
        assert_eq!(code, -32_602);
        assert!(message.contains("version"), "{message}");
        Ok(())
    }

    #[test]
    fn jsonrpc_classifies_requests_notifications_and_responses() -> Result<(), String> {
        let batch = dispatch(&json!([
            {"jsonrpc": "2.0", "id": 1, "method": "ping", "params": {}}
        ]))?;
        let (code, message) = response_error(&batch)?;
        assert_eq!(code, -32_600);
        assert!(message.contains("batching"), "{message}");
        assert_eq!(batch.get("id"), Some(&Value::Null));

        let invalid_version = dispatch(&json!({
            "jsonrpc": "1.0",
            "id": 2,
            "method": "ping",
            "params": {},
        }))?;
        let (code, _) = response_error(&invalid_version)?;
        assert_eq!(code, -32_600);

        let unknown = dispatch(&json!({
            "jsonrpc": "2.0",
            "id": "abc",
            "method": "unknown/method",
            "params": {},
        }))?;
        let (code, message) = response_error(&unknown)?;
        assert_eq!(code, -32_601);
        assert_eq!(unknown.get("id"), Some(&json!("abc")));
        assert!(message.contains("unknown/method"), "{message}");

        let notification = json!({
            "jsonrpc": "2.0",
            "method": "notifications/initialized",
        });
        assert!(handle_payload(&notification).is_none());

        let response = json!({"jsonrpc": "2.0", "id": 4, "result": {}});
        assert!(handle_payload(&response).is_none());

        let ping = dispatch(&json!({
            "jsonrpc": "2.0",
            "id": 5,
            "method": "ping",
            "params": {},
        }))?;
        assert_eq!(ping.get("result"), Some(&json!({})));
        Ok(())
    }

    #[test]
    fn tools_list_publishes_schemas_and_annotations() -> Result<(), String> {
        for name in ["route", "drc", "inspect"] {
            let tool = tool_definition(name)?;
            assert!(tool.get("title").and_then(Value::as_str).is_some());
            assert!(tool.get("description").and_then(Value::as_str).is_some());
            let input = tool
                .get("inputSchema")
                .and_then(Value::as_object)
                .ok_or_else(|| format!("{name} missing inputSchema"))?;
            assert_eq!(input.get("type"), Some(&json!("object")));
            assert_eq!(input.get("additionalProperties"), Some(&json!(false)));
            assert!(input.contains_key("oneOf"), "{name} missing oneOf");
            assert!(
                tool.get("outputSchema")
                    .and_then(Value::as_object)
                    .is_some(),
                "{name} missing outputSchema"
            );
            let annotations = tool
                .get("annotations")
                .and_then(Value::as_object)
                .ok_or_else(|| format!("{name} missing annotations"))?;
            for hint in [
                "readOnlyHint",
                "destructiveHint",
                "idempotentHint",
                "openWorldHint",
            ] {
                assert!(
                    annotations.get(hint).is_some_and(Value::is_boolean),
                    "{name} missing {hint}"
                );
            }
        }
        let inspect = tool_definition("inspect")?;
        assert_eq!(
            inspect
                .pointer("/annotations/readOnlyHint")
                .and_then(Value::as_bool),
            Some(true)
        );
        let route = tool_definition("route")?;
        assert_eq!(
            route
                .pointer("/inputSchema/properties/gpu_enabled/type")
                .and_then(Value::as_str),
            Some("boolean")
        );
        let required = route
            .pointer("/outputSchema/properties/routing/required")
            .and_then(Value::as_array)
            .ok_or("route output schema missing routing required fields")?;
        assert!(
            required.iter().any(|value| value == "gpu_maps"),
            "route output schema missing gpu_maps"
        );
        assert!(
            required.iter().any(|value| value == "grid_refinements"),
            "route output schema missing grid_refinements"
        );
        assert!(
            required.iter().any(|value| value == "style_traces"),
            "route output schema missing style_traces"
        );
        assert_eq!(
            route
                .pointer("/outputSchema/properties/routing/properties/gpu_maps/type")
                .and_then(Value::as_str),
            Some("integer")
        );
        let config = super::config_from_args(&json!({"gpu_enabled": true}))?;
        assert!(config.gpu);
        Ok(())
    }

    #[test]
    fn tool_errors_separate_protocol_and_execution_failures() -> Result<(), String> {
        let cases = [
            ("route", json!({}), "design"),
            (
                "route",
                json!({"design": "a.dsn", "design_text": "(pcb)"}),
                "exactly one",
            ),
            (
                "route",
                json!({"design": "a.dsn", "typo": true}),
                "not allowed",
            ),
            (
                "route",
                json!({"design": "a.dsn", "max_passes": 0}),
                "at least 1",
            ),
            (
                "route",
                json!({"design": "a.dsn", "priority_net_classes": "default"}),
                "array",
            ),
            (
                "inspect",
                json!({"design": "a.dsn", "max_threads": 1}),
                "not allowed",
            ),
        ];
        for (tool, arguments, expected) in cases {
            let response = dispatch(&json!({
                "jsonrpc": "2.0",
                "id": 8,
                "method": "tools/call",
                "params": {"name": tool, "arguments": arguments},
            }))?;
            let (code, message) = response_error(&response)?;
            assert_eq!(code, -32_602, "{message}");
            assert!(
                message.contains(expected),
                "expected '{expected}' in '{message}'"
            );
        }

        let unknown_tool = dispatch(&json!({
            "jsonrpc": "2.0",
            "id": 9,
            "method": "tools/call",
            "params": {"name": "missing", "arguments": {}},
        }))?;
        let (code, message) = response_error(&unknown_tool)?;
        assert_eq!(code, -32_602);
        assert!(message.contains("Unknown tool"), "{message}");

        let missing_file = call_tool_result(
            "inspect",
            &json!({"design": "/nonexistent/rurouting-design.dsn"}),
        )?;
        assert_eq!(missing_file.get("isError"), Some(&json!(true)));
        assert!(missing_file.get("structuredContent").is_none());
        assert!(
            missing_file
                .pointer("/content/0/text")
                .and_then(Value::as_str)
                .is_some_and(|text| !text.is_empty())
        );

        let invalid_arguments = dispatch(&json!({
            "jsonrpc": "2.0",
            "id": 10,
            "method": "tools/call",
            "params": {"name": "inspect", "arguments": "not-an-object"},
        }))?;
        let (code, message) = response_error(&invalid_arguments)?;
        assert_eq!(code, -32_602);
        assert!(message.contains("must be object"), "{message}");
        Ok(())
    }

    #[test]
    fn tool_results_include_schema_valid_structured_content() -> Result<(), String> {
        for (name, arguments) in [
            (
                "route",
                json!({"design": fixture("two_pin.dsn"), "max_threads": 1, "include_session": true}),
            ),
            ("drc", json!({"design": fixture("two_pin.dsn")})),
            ("inspect", json!({"design": fixture("two_pin.dsn")})),
        ] {
            let result = call_tool_result(name, &arguments)?;
            assert_eq!(result.get("isError"), Some(&json!(false)));
            let structured = result
                .get("structuredContent")
                .ok_or_else(|| format!("{name} missing structuredContent"))?;
            let text = result
                .pointer("/content/0/text")
                .and_then(Value::as_str)
                .ok_or_else(|| format!("{name} missing text content"))?;
            let parsed: Value = serde_json::from_str(text).map_err(|error| error.to_string())?;
            assert_eq!(&parsed, structured);
            let tool = tool_definition(name)?;
            let output_schema = tool
                .get("outputSchema")
                .ok_or_else(|| format!("{name} missing outputSchema"))?;
            validate_schema(output_schema, structured, "structuredContent")?;
            match name {
                "route" => {
                    assert_eq!(
                        structured
                            .pointer("/routing/routed")
                            .and_then(Value::as_u64),
                        Some(1)
                    );
                    assert!(
                        structured
                            .pointer("/session")
                            .and_then(Value::as_str)
                            .is_some()
                    );
                }
                "drc" => {
                    assert!(
                        structured
                            .get("violations")
                            .and_then(Value::as_array)
                            .is_some()
                    );
                }
                "inspect" => {
                    assert_eq!(
                        structured.get("name").and_then(Value::as_str),
                        Some("two_pin")
                    );
                }
                _ => {}
            }
        }
        Ok(())
    }

    #[test]
    fn output_schemas_accept_violations_and_unrouted_entries() -> Result<(), String> {
        let violation = json!({
            "type": "clearance",
            "layer": "F.Cu",
            "net": "SIG",
            "net2": null,
            "item": "trace",
            "item2": "pad",
            "x": 10,
            "y": 20,
            "required": 30,
        });
        let drc_tool = tool_definition("drc")?;
        let drc_schema = drc_tool
            .get("outputSchema")
            .ok_or("drc missing outputSchema")?;
        validate_schema(
            drc_schema,
            &json!({"violations": [violation.clone()]}),
            "drc",
        )?;
        let route_result = call_tool_result(
            "route",
            &json!({"design": fixture("two_pin.dsn"), "max_threads": 1}),
        )?;
        let mut structured = route_result
            .get("structuredContent")
            .cloned()
            .ok_or("route missing structuredContent")?;
        structured["drc"] = json!({"violations": [violation]});
        structured["unrouted"] = json!([
            {"net": "SIG", "from": "U1-1", "to": "U1-2"}
        ]);
        let route_tool = tool_definition("route")?;
        let route_schema = route_tool
            .get("outputSchema")
            .ok_or("route missing outputSchema")?;
        validate_schema(route_schema, &structured, "route")?;
        Ok(())
    }

    #[test]
    fn http_initialize_and_origin_policy() -> Result<(), String> {
        let body = serde_json::to_string(&initialize_request(PROTOCOL_VERSION))
            .map_err(|error| error.to_string())?;
        let request = http_request(
            "POST",
            "/mcp",
            &[
                ("Content-Type", "application/json"),
                ("Accept", "application/json, text/event-stream"),
                ("Origin", "http://localhost:3000"),
                ("MCP-Protocol-Version", PROTOCOL_VERSION),
            ],
            &body,
        );
        let response = http_exchange(&request)?;
        let (head, response_body) = split_http_response(&response)?;
        assert!(head.starts_with("HTTP/1.1 200 OK"), "{head}");
        assert!(
            head.to_ascii_lowercase()
                .contains("access-control-allow-origin: http://localhost:3000"),
            "{head}"
        );
        assert!(
            head.to_ascii_lowercase()
                .contains("cache-control: no-store")
        );
        let parsed: Value =
            serde_json::from_str(response_body).map_err(|error| error.to_string())?;
        assert_eq!(
            parsed
                .pointer("/result/protocolVersion")
                .and_then(Value::as_str),
            Some(PROTOCOL_VERSION)
        );

        let disallowed_origin = http_exchange(&http_request(
            "POST",
            "/mcp",
            &[
                ("Content-Type", "application/json"),
                ("Accept", "application/json"),
                ("Origin", "https://attacker.example"),
            ],
            &body,
        ))?;
        assert!(
            disallowed_origin.starts_with("HTTP/1.1 403 Forbidden"),
            "{disallowed_origin}"
        );

        let unsupported_version = http_exchange(&http_request(
            "POST",
            "/mcp",
            &[
                ("Content-Type", "application/json"),
                ("Accept", "application/json"),
                ("MCP-Protocol-Version", "1999-01-01"),
            ],
            &body,
        ))?;
        assert!(
            unsupported_version.starts_with("HTTP/1.1 400 Bad Request"),
            "{unsupported_version}"
        );
        Ok(())
    }

    #[test]
    fn http_post_validation_and_jsonrpc_status() -> Result<(), String> {
        let body = serde_json::to_string(&initialize_request(PROTOCOL_VERSION))
            .map_err(|error| error.to_string())?;
        let wrong_type = http_exchange(&http_request(
            "POST",
            "/v1/mcp",
            &[
                ("Content-Type", "text/plain"),
                ("Accept", "application/json"),
            ],
            &body,
        ))?;
        assert!(
            wrong_type.starts_with("HTTP/1.1 415 Unsupported Media Type"),
            "{wrong_type}"
        );

        let wrong_accept = http_exchange(&http_request(
            "POST",
            "/mcp",
            &[
                ("Content-Type", "application/json"),
                ("Accept", "text/plain"),
            ],
            &body,
        ))?;
        assert!(
            wrong_accept.starts_with("HTTP/1.1 406 Not Acceptable"),
            "{wrong_accept}"
        );

        let parse_error = http_exchange(&http_request(
            "POST",
            "/mcp",
            &[
                ("Content-Type", "application/json"),
                ("Accept", "application/json"),
            ],
            "{",
        ))?;
        assert!(
            parse_error.starts_with("HTTP/1.1 400 Bad Request"),
            "{parse_error}"
        );
        let (_, parse_body) = split_http_response(&parse_error)?;
        let parsed: Value = serde_json::from_str(parse_body).map_err(|error| error.to_string())?;
        assert_eq!(
            parsed.pointer("/error/code").and_then(Value::as_i64),
            Some(-32_700)
        );

        let batch_error = http_exchange(&http_request(
            "POST",
            "/mcp",
            &[
                ("Content-Type", "application/json"),
                ("Accept", "application/json"),
            ],
            "[]",
        ))?;
        assert!(
            batch_error.starts_with("HTTP/1.1 400 Bad Request"),
            "{batch_error}"
        );
        let (_, batch_body) = split_http_response(&batch_error)?;
        let parsed: Value = serde_json::from_str(batch_body).map_err(|error| error.to_string())?;
        assert_eq!(
            parsed.pointer("/error/code").and_then(Value::as_i64),
            Some(-32_600)
        );

        let missing_length = http_exchange(
            "POST /mcp HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/json\r\nAccept: application/json\r\n\r\n",
        )?;
        assert!(
            missing_length.starts_with("HTTP/1.1 411 Length Required"),
            "{missing_length}"
        );
        Ok(())
    }

    #[test]
    fn http_notifications_methods_and_preflight() -> Result<(), String> {
        let notification = http_exchange(&http_request(
            "POST",
            "/mcp",
            &[
                ("Content-Type", "application/json"),
                ("Accept", "application/json"),
            ],
            r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#,
        ))?;
        assert!(
            notification.starts_with("HTTP/1.1 202 Accepted"),
            "{notification}"
        );
        let (_, empty_body) = split_http_response(&notification)?;
        assert_eq!(empty_body, "");

        let get_mcp = http_exchange(&http_request("GET", "/mcp", &[], ""))?;
        assert!(
            get_mcp.starts_with("HTTP/1.1 405 Method Not Allowed"),
            "{get_mcp}"
        );
        assert!(
            get_mcp
                .to_ascii_lowercase()
                .contains("allow: post, options")
        );

        let delete_mcp = http_exchange(&http_request("DELETE", "/mcp", &[], ""))?;
        assert!(
            delete_mcp.starts_with("HTTP/1.1 405 Method Not Allowed"),
            "{delete_mcp}"
        );

        let health = http_exchange(&http_request("GET", "/health", &[], ""))?;
        assert!(health.starts_with("HTTP/1.1 200 OK"), "{health}");
        let (_, health_body) = split_http_response(&health)?;
        assert_eq!(health_body, "ok\n");

        let card = http_exchange(&http_request("GET", "/.well-known/agent.json", &[], ""))?;
        let (_, card_body) = split_http_response(&card)?;
        let parsed: Value = serde_json::from_str(card_body).map_err(|error| error.to_string())?;
        assert_eq!(
            parsed.get("protocolVersion").and_then(Value::as_str),
            Some(PROTOCOL_VERSION)
        );
        assert_eq!(
            parsed.pointer("/endpoints/mcp").and_then(Value::as_str),
            Some("/mcp")
        );

        let preflight = http_exchange(&http_request(
            "OPTIONS",
            "/mcp",
            &[("Origin", "http://127.0.0.1:5173")],
            "",
        ))?;
        assert!(
            preflight.starts_with("HTTP/1.1 204 No Content"),
            "{preflight}"
        );
        assert!(
            preflight
                .to_ascii_lowercase()
                .contains("access-control-allow-origin: http://127.0.0.1:5173")
        );
        assert!(
            preflight
                .to_ascii_lowercase()
                .contains("access-control-allow-methods: post, options")
        );
        assert!(
            preflight
                .to_ascii_lowercase()
                .contains("access-control-allow-headers: content-type")
        );
        Ok(())
    }

    #[test]
    fn http_bearer_token_authentication() -> Result<(), String> {
        let body = serde_json::to_string(&initialize_request(PROTOCOL_VERSION))
            .map_err(|error| error.to_string())?;
        let request = http_request(
            "POST",
            "/mcp",
            &[
                ("Content-Type", "application/json"),
                ("Accept", "application/json"),
            ],
            &body,
        );
        let unauthorized = http_exchange_with_token(&request, Some("secret-token"))?;
        assert!(
            unauthorized.starts_with("HTTP/1.1 401 Unauthorized"),
            "{unauthorized}"
        );
        assert!(
            unauthorized
                .to_ascii_lowercase()
                .contains("www-authenticate: bearer")
        );

        let wrong = http_request(
            "POST",
            "/mcp",
            &[
                ("Content-Type", "application/json"),
                ("Accept", "application/json"),
                ("Authorization", "Bearer wrong-token"),
            ],
            &body,
        );
        let unauthorized = http_exchange_with_token(&wrong, Some("secret-token"))?;
        assert!(
            unauthorized.starts_with("HTTP/1.1 401 Unauthorized"),
            "{unauthorized}"
        );

        let authorized = http_request(
            "POST",
            "/mcp",
            &[
                ("Content-Type", "application/json"),
                ("Accept", "application/json"),
                ("Authorization", "Bearer secret-token"),
            ],
            &body,
        );
        let response = http_exchange_with_token(&authorized, Some("secret-token"))?;
        assert!(response.starts_with("HTTP/1.1 200 OK"), "{response}");
        Ok(())
    }
}
