//! MCP server for rurouting.
//!
//! Supports newline-delimited JSON-RPC over stdio (`rurouting mcp`) and
//! JSON-RPC over HTTP at `POST /v1/mcp` (`rurouting mcp --http <addr>`).
//! Tools expose routing, DRC and board inspection.

use std::fs;
use std::io::{BufRead, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Duration;

use serde_json::{Value, json};

use crate::drc;
use crate::engine::{
    self, DEFAULT_COPPER_TO_EDGE_UM, RouteConfig, parse_board_text, route_and_check,
};
use crate::model::Board;
use crate::ses;

const PROTOCOL_VERSION: &str = "2025-06-18";
const MAX_BODY_BYTES: usize = 32 * 1024 * 1024;
const MAX_HEADER_BYTES: usize = 1024 * 1024;

struct RpcError {
    code: i64,
    message: String,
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
            Ok(value) => handle_payload(value),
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
    println!("rurouting MCP HTTP listening on http://{local}/v1/mcp");
    for incoming in listener.incoming() {
        match incoming {
            Ok(stream) => {
                let _ = stream.set_read_timeout(Some(Duration::from_secs(30)));
                let _ = stream.set_write_timeout(Some(Duration::from_secs(30)));
                std::thread::spawn(move || {
                    if let Err(error) = handle_http(stream) {
                        eprintln!("rurouting mcp http: {error}");
                    }
                });
            }
            Err(error) => eprintln!("rurouting mcp http accept: {error}"),
        }
    }
    Ok(())
}

fn handle_http(mut stream: TcpStream) -> Result<(), String> {
    let mut buffer = Vec::new();
    let mut chunk = [0_u8; 4096];
    let header_end = loop {
        if let Some(position) = find_bytes(&buffer, b"\r\n\r\n") {
            break position;
        }
        if buffer.len() > MAX_HEADER_BYTES {
            return Err("request headers too large".to_string());
        }
        let read = stream
            .read(&mut chunk)
            .map_err(|error| format!("read request: {error}"))?;
        if read == 0 {
            return Err("connection closed before request headers".to_string());
        }
        buffer.extend_from_slice(&chunk[..read]);
    };
    let header_text = String::from_utf8_lossy(&buffer[..header_end]);
    let mut lines = header_text.split("\r\n");
    let request_line = lines.next().unwrap_or_default();
    let mut request_parts = request_line.split_whitespace();
    let method = request_parts.next().unwrap_or_default();
    let raw_path = request_parts.next().unwrap_or_default();
    let path = raw_path.split('?').next().unwrap_or(raw_path);
    let mut content_length = 0_usize;
    for line in lines {
        if let Some((name, value)) = line.split_once(':')
            && name.eq_ignore_ascii_case("content-length")
        {
            content_length = value
                .trim()
                .parse::<usize>()
                .map_err(|_| "invalid Content-Length".to_string())?;
        }
    }
    if content_length > MAX_BODY_BYTES {
        return send_http(
            &mut stream,
            "413 Payload Too Large",
            "application/json",
            b"",
        );
    }
    let mut body = buffer[(header_end + 4).min(buffer.len())..].to_vec();
    while body.len() < content_length {
        let read = stream
            .read(&mut chunk)
            .map_err(|error| format!("read body: {error}"))?;
        if read == 0 {
            break;
        }
        body.extend_from_slice(&chunk[..read]);
    }
    body.truncate(content_length.min(body.len()));
    match (method, path) {
        ("POST", "/v1/mcp") => {
            let response = match serde_json::from_slice::<Value>(&body) {
                Ok(value) => handle_payload(value),
                Err(error) => Some(error_response(
                    &Value::Null,
                    -32_700,
                    format!("Parse error: {error}"),
                )),
            };
            match response {
                Some(value) => {
                    let text = serde_json::to_vec(&value)
                        .map_err(|error| format!("serialize response: {error}"))?;
                    send_http(&mut stream, "200 OK", "application/json", &text)
                }
                None => send_http(&mut stream, "202 Accepted", "application/json", b""),
            }
        }
        ("GET", "/health") => {
            send_http(&mut stream, "200 OK", "text/plain; charset=utf-8", b"ok\n")
        }
        ("GET", "/.well-known/agent.json") => {
            let card = serde_json::to_vec(&agent_card())
                .map_err(|error| format!("serialize agent card: {error}"))?;
            send_http(&mut stream, "200 OK", "application/json", &card)
        }
        ("OPTIONS", _) => send_http(&mut stream, "204 No Content", "text/plain", b""),
        _ => send_http(
            &mut stream,
            "404 Not Found",
            "application/json",
            br#"{"error":"not found"}"#,
        ),
    }
}

fn send_http(
    stream: &mut TcpStream,
    status: &str,
    content_type: &str,
    body: &[u8],
) -> Result<(), String> {
    let head = format!(
        "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nAccess-Control-Allow-Origin: *\r\nConnection: close\r\n\r\n",
        body.len()
    );
    stream
        .write_all(head.as_bytes())
        .map_err(|error| format!("write headers: {error}"))?;
    stream
        .write_all(body)
        .map_err(|error| format!("write body: {error}"))?;
    stream
        .flush()
        .map_err(|error| format!("flush response: {error}"))
}

fn find_bytes(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

fn agent_card() -> Value {
    json!({
        "name": "rurouting",
        "description": "Headless Rust PCB autorouter for Specctra DSN designs",
        "version": env!("CARGO_PKG_VERSION"),
        "protocolVersion": PROTOCOL_VERSION,
        "capabilities": {"tools": {}},
        "endpoints": {"mcp": "/v1/mcp"},
    })
}

fn handle_payload(value: Value) -> Option<Value> {
    match value {
        Value::Array(items) => {
            let responses: Vec<Value> = items
                .into_iter()
                .filter_map(|item| handle_message(&item))
                .collect();
            (!responses.is_empty()).then_some(Value::Array(responses))
        }
        other => handle_message(&other),
    }
}

fn handle_message(message: &Value) -> Option<Value> {
    let id = message.get("id").cloned();
    let method = message.get("method").and_then(Value::as_str);
    let Some(method) = method else {
        return id.map(|id| error_response(&id, -32_600, "Invalid Request"));
    };
    let id = id?;
    let params = message.get("params").cloned().unwrap_or(Value::Null);
    let outcome = match method {
        "initialize" => Ok(initialize_result(&params)),
        "ping" => Ok(json!({})),
        "tools/list" => Ok(json!({"tools": tool_definitions()})),
        "tools/call" => call_tool(&params),
        "resources/list" => Ok(json!({"resources": []})),
        "prompts/list" => Ok(json!({"prompts": []})),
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

fn initialize_result(params: &Value) -> Value {
    let protocol = params
        .get("protocolVersion")
        .and_then(Value::as_str)
        .unwrap_or(PROTOCOL_VERSION);
    json!({
        "protocolVersion": protocol,
        "capabilities": {"tools": {}},
        "serverInfo": {"name": "rurouting", "version": env!("CARGO_PKG_VERSION")},
        "instructions": "Headless Specctra DSN autorouter. Use the route, drc and inspect tools.",
    })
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
            "description": "Route a Specctra DSN design, optionally write a SES session and a DRC report, and return routing statistics.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "design": {"type": "string", "description": "Path to the input DSN design"},
                    "design_text": {"type": "string", "description": "Inline DSN document"},
                    "name": {"type": "string", "description": "Design name for inline input"},
                    "output": {"type": "string", "description": "Path for the output SES session"},
                    "drc_output": {"type": "string", "description": "Path for the JSON DRC report"},
                    "include_session": {"type": "boolean", "description": "Include the SES text in the result"},
                    "max_passes": {"type": "integer", "minimum": 1},
                    "grid_pitch_um": {"type": "number", "exclusiveMinimum": 0},
                    "copper_to_edge_um": {"type": "number", "minimum": 0},
                    "plane_as_obstacle": {"type": "boolean"},
                    "optimizer_enabled": {"type": "boolean"},
                    "optimizer_passes": {"type": "integer", "minimum": 0},
                    "optimizer_improvement_threshold": {"type": "number"},
                    "max_threads": {"type": "integer", "minimum": 0},
                    "fanout_enabled": {"type": "boolean"},
                    "fanout_min_pins": {"type": "integer", "minimum": 2},
                    "teardrops_enabled": {"type": "boolean"},
                    "negotiation_rounds": {"type": "integer", "minimum": 1},
                    "max_steps": {"type": "integer", "minimum": 0},
                    "priority_net_classes": {
                        "type": "array",
                        "items": {"type": "string"}
                    },
                    "ignore_net_classes": {
                        "type": "array",
                        "items": {"type": "string"}
                    }
                }
            }
        }),
        json!({
            "name": "drc",
            "description": "Run design-rule checking on an existing design without routing and return the JSON report.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "design": {"type": "string"},
                    "design_text": {"type": "string"},
                    "name": {"type": "string"},
                    "output": {"type": "string", "description": "Optional path for the JSON report"},
                    "copper_to_edge_um": {"type": "number", "minimum": 0}
                }
            }
        }),
        json!({
            "name": "inspect",
            "description": "Parse a design and return a board summary: layers, nets, pads, classes, planes and wiring.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "design": {"type": "string"},
                    "design_text": {"type": "string"},
                    "name": {"type": "string"}
                }
            }
        }),
    ]
}

fn call_tool(params: &Value) -> Result<Value, RpcError> {
    let name = params
        .get("name")
        .and_then(Value::as_str)
        .ok_or_else(|| RpcError {
            code: -32_602,
            message: "tools/call requires a tool name".to_string(),
        })?;
    let arguments = params
        .get("arguments")
        .cloned()
        .unwrap_or_else(|| json!({}));
    let result = match name {
        "route" => run_route_tool(&arguments),
        "drc" => run_drc_tool(&arguments),
        "inspect" => run_inspect_tool(&arguments),
        other => {
            return Err(RpcError {
                code: -32_602,
                message: format!("Unknown tool: {other}"),
            });
        }
    };
    Ok(tool_result(result))
}

fn tool_result(result: Result<String, String>) -> Value {
    match result {
        Ok(text) => json!({
            "content": [{"type": "text", "text": text}],
            "isError": false,
        }),
        Err(error) => json!({
            "content": [{"type": "text", "text": error}],
            "isError": true,
        }),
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
    if let Some(value) = arg_string_list(args, "ignore_net_classes")? {
        config.ignore_net_classes = value;
    }
    Ok(config)
}

fn run_route_tool(args: &Value) -> Result<String, String> {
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
    let drc_json = serde_json::from_str::<Value>(&report.to_json()).unwrap_or(Value::Null);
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
    serde_json::to_string_pretty(&summary).map_err(|error| error.to_string())
}

fn run_drc_tool(args: &Value) -> Result<String, String> {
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
    if let Some(path) = arg_str(args, "output") {
        fs::write(path, report.to_json())
            .map_err(|error| format!("cannot write {path}: {error}"))?;
    }
    Ok(report.to_json())
}

fn run_inspect_tool(args: &Value) -> Result<String, String> {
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
    let summary = json!({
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
    });
    serde_json::to_string_pretty(&summary).map_err(|error| error.to_string())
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
        Some(Value::String(text)) => Ok(Some(
            text.split(',')
                .map(str::trim)
                .filter(|part| !part.is_empty())
                .map(str::to_string)
                .collect(),
        )),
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
        Some(_) => Err(format!("'{key}' must be a string or string array")),
    }
}

const USAGE: &str = "\
rurouting MCP server

USAGE:
  rurouting mcp                      newline-delimited JSON-RPC over stdio
  rurouting mcp --http <address>     HTTP JSON-RPC at POST /v1/mcp (e.g. 127.0.0.1:8765)

TOOLS:
  route     route a DSN design, optionally write SES/DRC files
  drc       run DRC on an existing design
  inspect   return a board summary
";

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::handle_payload;

    fn fixture(name: &str) -> String {
        format!("{}/tests/fixtures/{name}", env!("CARGO_MANIFEST_DIR"))
    }

    fn call_tool(name: &str, arguments: &Value) -> Result<Value, String> {
        let request = json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "tools/call",
            "params": {"name": name, "arguments": arguments},
        });
        let response = handle_payload(request).ok_or("no response")?;
        let result = response.get("result").ok_or("missing result")?;
        let is_error = result
            .get("isError")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let text = result
            .get("content")
            .and_then(Value::as_array)
            .and_then(|items| items.first())
            .and_then(|item| item.get("text"))
            .and_then(Value::as_str)
            .ok_or("missing text")?;
        if is_error {
            Err(text.to_string())
        } else {
            Ok(Value::String(text.to_string()))
        }
    }

    #[test]
    fn initialize_and_list_tools() -> Result<(), String> {
        let initialize = handle_payload(json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {"protocolVersion": "2025-06-18"},
        }))
        .ok_or("no initialize response")?;
        assert_eq!(
            initialize
                .get("result")
                .and_then(|result| result.get("serverInfo"))
                .and_then(|info| info.get("name"))
                .and_then(Value::as_str),
            Some("rurouting")
        );
        let listed = handle_payload(json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/list",
            "params": {},
        }))
        .ok_or("no tools response")?;
        let tools = listed
            .get("result")
            .and_then(|result| result.get("tools"))
            .and_then(Value::as_array)
            .ok_or("missing tools")?;
        assert_eq!(tools.len(), 3);
        Ok(())
    }

    #[test]
    fn inspect_tool_returns_board_summary() -> Result<(), String> {
        let text = call_tool("inspect", &json!({"design": fixture("two_pin.dsn")}))?;
        let text = text.as_str().ok_or("text is not a string")?;
        let summary: Value = serde_json::from_str(text).map_err(|error| error.to_string())?;
        assert_eq!(summary.get("name").and_then(Value::as_str), Some("two_pin"));
        assert_eq!(
            summary.get("nets").and_then(Value::as_array).map(Vec::len),
            Some(1)
        );
        Ok(())
    }

    #[test]
    fn route_tool_returns_session() -> Result<(), String> {
        let text = call_tool(
            "route",
            &json!({
                "design": fixture("two_pin.dsn"),
                "include_session": true,
                "max_threads": 1,
            }),
        )?;
        let text = text.as_str().ok_or("text is not a string")?;
        let summary: Value = serde_json::from_str(text).map_err(|error| error.to_string())?;
        assert_eq!(
            summary
                .get("routing")
                .and_then(|routing| routing.get("routed"))
                .and_then(Value::as_u64),
            Some(1)
        );
        let session = summary
            .get("session")
            .and_then(Value::as_str)
            .ok_or("missing session")?;
        assert!(session.contains("(session two_pin"));
        Ok(())
    }
}
