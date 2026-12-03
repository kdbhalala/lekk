//! MCP server over stdio: newline-delimited JSON-RPC 2.0. Tools are `ops::TOOLS`.

use std::io::{self, BufRead, Write};
use std::path::Path;

use serde_json::{json, Value};

use crate::ops::{self, TOOLS};

const PROTOCOL: &str = "2024-11-05";

pub fn serve(sock: &Path) -> io::Result<()> {
    let mut out = io::stdout().lock();
    for line in io::stdin().lock().lines() {
        let line = line?;
        if line.trim().is_empty() {
            continue;
        }
        if let Some(resp) = handle(sock, &line) {
            writeln!(out, "{resp}")?;
            out.flush()?;
        }
    }
    Ok(())
}

/// Returns the reply, or `None` for a notification (a message without `id`).
fn handle(sock: &Path, line: &str) -> Option<Value> {
    let req: Value = match serde_json::from_str(line) {
        Ok(v) => v,
        Err(e) => return Some(rpc_error(Value::Null, -32700, &e.to_string())),
    };
    let id = req.get("id")?.clone();
    let result = match req["method"].as_str() {
        Some("initialize") => Ok(json!({
            "protocolVersion": PROTOCOL,
            "capabilities": {"tools": {}},
            "serverInfo": {"name": "lekk", "version": env!("CARGO_PKG_VERSION")},
        })),
        Some("ping") => Ok(json!({})),
        Some("tools/list") => Ok(json!({"tools": tool_list()})),
        Some("tools/call") => Ok(call_tool(sock, &req["params"])),
        Some(m) => Err((-32601, format!("unknown method {m}"))),
        None => Err((-32600, "missing method".to_string())),
    };
    Some(match result {
        Ok(r) => json!({"jsonrpc": "2.0", "id": id, "result": r}),
        Err((code, msg)) => rpc_error(id, code, &msg),
    })
}

fn tool_list() -> Vec<Value> {
    TOOLS
        .iter()
        .map(|t| {
            json!({
                "name": t.name,
                "description": t.description,
                // ops.rs tests check that every schema parses.
                "inputSchema": serde_json::from_str::<Value>(t.schema).expect("valid schema"),
            })
        })
        .collect()
}

/// Runs the tool. `events_follow` returns `null`, so its pushed events go into the result.
fn call_tool(sock: &Path, params: &Value) -> Value {
    let name = params["name"].as_str().unwrap_or("");
    let Some(tool) = ops::find(name) else {
        return tool_result(Err(format!("unknown tool {name}")));
    };
    let args = match &params["arguments"] {
        Value::Null => json!({}),
        a => a.clone(),
    };
    let mut events = Vec::new();
    let r = (tool.run)(sock, args, &mut |ev| events.push(ev.clone()));
    tool_result(r.map(|v| if v.is_null() { json!({"events": events}) } else { v }))
}

fn tool_result(r: Result<Value, String>) -> Value {
    match r {
        Ok(v) => json!({"content": [{"type": "text", "text": v.to_string()}], "isError": false}),
        Err(e) => json!({"content": [{"type": "text", "text": e}], "isError": true}),
    }
}

fn rpc_error(id: Value, code: i32, msg: &str) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": msg}})
}
