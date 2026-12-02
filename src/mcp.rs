//! `urithiru mcp`: an MCP server, over stdio, for one project's container.
//!
//! It gives any agent, not just Syl, two tools: `env_show` (what the
//! container has) and `env_add` (install a tool or Debian package now, and
//! get back the spec change that would keep it). A harness such as Bondsmith
//! starts it next to each agent and passes it in ACP's `session/new`
//! `mcpServers`.
//!
//! JSON-RPC 2.0, one message per line. Progress goes to stderr; stdout
//! carries only protocol messages.
use std::io::{BufRead, Write};

use serde_json::{json, Value};

use crate::env::AddKind;
use crate::Container;

/// The protocol version answered when the client names none.
pub const PROTOCOL_VERSION: &str = "2025-06-18";

fn tools() -> Value {
    json!([
        {
            "name": "env_show",
            "description": "Show this project's container environment: whether it is running, its image, Debian packages, runtimes the project declares and which are missing, tools added this session, and its devcontainer.json. Read-only.",
            "inputSchema": {"type": "object", "properties": {}, "additionalProperties": false}
        },
        {
            "name": "env_add",
            "description": "Install a missing tool or Debian package into this project's running container, right now (for example protoc, jq, terraform, or libpq-dev). A tool from mise's registry arrives in seconds; otherwise the name is installed with apt. Returns a diff to mise.toml or urithiru.toml that would make it permanent: show it to the user and let them decide whether to apply it. Until it is applied, a recreated container won't have the tool.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "name": {"type": "string", "description": "The tool (as mise names it) or Debian package to install."},
                    "kind": {"type": "string", "enum": ["auto", "tool", "package"], "description": "auto (the default) prefers a tool from mise's registry and falls back to a Debian package."}
                },
                "required": ["name"],
                "additionalProperties": false
            }
        }
    ])
}

fn text_result(value: &Value, is_error: bool) -> Value {
    let text = match value {
        Value::String(s) => s.clone(),
        other => serde_json::to_string_pretty(other).unwrap_or_default(),
    };
    json!({"content": [{"type": "text", "text": text}], "isError": is_error})
}

/// Answer one request: `Ok(result)` or `Err((code, message))`.
fn handle(container: &Container, method: &str, params: &Value) -> Result<Value, (i64, String)> {
    let progress = |m: &str| eprintln!("[urithiru] {m}");
    match method {
        "initialize" => Ok(json!({
            "protocolVersion": params["protocolVersion"].as_str().unwrap_or(PROTOCOL_VERSION),
            "capabilities": {"tools": {}},
            "serverInfo": {"name": "urithiru", "version": env!("CARGO_PKG_VERSION")},
            "instructions": "Tools for this project's development container. If a command fails because a tool or library is missing, call env_add instead of trying to install it yourself, then show the user the diff it returns."
        })),
        "ping" => Ok(json!({})),
        "tools/list" => Ok(json!({"tools": tools()})),
        "tools/call" => {
            let args = &params["arguments"];
            match params["name"].as_str() {
                Some("env_show") => Ok(text_result(&container.env_show(), false)),
                Some("env_add") => {
                    let Some(name) = args["name"].as_str().filter(|n| !n.trim().is_empty()) else {
                        return Ok(text_result(&json!("env_add needs a name"), true));
                    };
                    let kind = match args["kind"].as_str() {
                        None => AddKind::Auto,
                        Some(k) => match AddKind::parse(k) {
                            Some(k) => k,
                            None => return Ok(text_result(&json!(format!("kind must be auto, tool or package, not {k}")), true)),
                        },
                    };
                    match container.env_add(name.trim(), kind, &progress) {
                        Ok(added) => Ok(text_result(&added.to_json(), false)),
                        Err(e) => Ok(text_result(&json!(e.to_string()), true)),
                    }
                }
                Some(other) => Err((-32602, format!("no tool named {other}"))),
                None => Err((-32602, "tools/call needs a tool name".into())),
            }
        }
        other => Err((-32601, format!("method not found: {other}"))),
    }
}

/// Serve requests from `input` until it closes, writing responses to
/// `output`. Notifications (no `id`) get no answer.
pub fn serve(container: &Container, input: impl BufRead, mut output: impl Write) -> std::io::Result<()> {
    for line in input.lines() {
        let line = line?;
        if line.trim().is_empty() {
            continue;
        }
        let msg: Value = match serde_json::from_str(&line) {
            Ok(v) => v,
            Err(e) => {
                let err = json!({"jsonrpc": "2.0", "id": null, "error": {"code": -32700, "message": format!("parse error: {e}")}});
                writeln!(output, "{err}")?;
                output.flush()?;
                continue;
            }
        };
        let Some(id) = msg.get("id").cloned() else { continue };
        let method = msg["method"].as_str().unwrap_or("");
        let reply = match handle(container, method, &msg["params"]) {
            Ok(result) => json!({"jsonrpc": "2.0", "id": id, "result": result}),
            Err((code, message)) => json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": message}}),
        };
        writeln!(output, "{reply}")?;
        output.flush()?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Engine, Profile};

    fn run(lines: &[Value]) -> Vec<Value> {
        let c = Container::new(std::path::Path::new("/nonexistent/proj"), Profile::new("demo", "/m"))
            .with_engine_binary(Engine::Podman, "/nonexistent/engine");
        let input: String = lines.iter().map(|l| format!("{l}\n")).collect();
        let mut out = Vec::new();
        serve(&c, input.as_bytes(), &mut out).unwrap();
        String::from_utf8(out).unwrap().lines().map(|l| serde_json::from_str(l).unwrap()).collect()
    }

    #[test]
    fn a_session_lists_the_tools() {
        let out = run(&[
            json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": "2025-03-26", "capabilities": {}, "clientInfo": {"name": "t", "version": "0"}}}),
            json!({"jsonrpc": "2.0", "method": "notifications/initialized"}),
            json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list"}),
            json!({"jsonrpc": "2.0", "id": 3, "method": "ping"}),
        ]);
        assert_eq!(out.len(), 3, "the notification gets no answer: {out:?}");
        assert_eq!(out[0]["result"]["protocolVersion"], "2025-03-26");
        assert_eq!(out[0]["result"]["serverInfo"]["name"], "urithiru");
        let names: Vec<&str> = out[1]["result"]["tools"].as_array().unwrap().iter().map(|t| t["name"].as_str().unwrap()).collect();
        assert_eq!(names, ["env_show", "env_add"]);
        assert_eq!(out[2]["result"], json!({}));
    }

    #[test]
    fn bad_calls_are_answered_not_fatal() {
        let out = run(&[
            json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {"name": "env_add", "arguments": {}}}),
            json!({"jsonrpc": "2.0", "id": 2, "method": "tools/call", "params": {"name": "env_add", "arguments": {"name": "protoc", "kind": "brew"}}}),
            json!({"jsonrpc": "2.0", "id": 3, "method": "tools/call", "params": {"name": "rm_rf"}}),
            json!({"jsonrpc": "2.0", "id": 4, "method": "resources/list"}),
            json!({"jsonrpc": "2.0", "id": 5, "method": "tools/call", "params": {"name": "env_add", "arguments": {"name": "protoc"}}}),
        ]);
        assert_eq!(out[0]["result"]["isError"], true);
        assert!(out[1]["result"]["content"][0]["text"].as_str().unwrap().contains("auto, tool or package"));
        assert_eq!(out[2]["error"]["code"], -32602);
        assert_eq!(out[3]["error"]["code"], -32601);
        // The engine isn't there, so the container isn't running.
        assert!(out[4]["result"]["content"][0]["text"].as_str().unwrap().contains("isn't running"), "{}", out[4]);
    }

    #[test]
    fn garbage_gets_a_parse_error() {
        let c = Container::new(std::path::Path::new("/nonexistent/proj"), Profile::new("demo", "/m"));
        let mut out = Vec::new();
        serve(&c, "{not json\n".as_bytes(), &mut out).unwrap();
        let v: Value = serde_json::from_slice(&out).unwrap();
        assert_eq!(v["error"]["code"], -32700);
    }
}
