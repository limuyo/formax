pub mod handlers;
pub mod schema;

use formax_ir::SceneStore;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::io::{self, BufRead, Write};

use crate::handlers::call_tool;
use crate::schema::{resource_list, tool_definitions, IR_GUIDE_MD, IR_GUIDE_MIME, IR_GUIDE_URI};

pub const MCP_PROTOCOL_VERSION: &str = "2024-11-05";

#[derive(Debug, Clone, Deserialize)]
pub struct JsonRpcRequest {
    #[allow(dead_code)]
    pub jsonrpc: Option<String>,
    pub id: Option<Value>,
    pub method: String,
    #[serde(default)]
    pub params: Value,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct JsonRpcError {
    pub code: i32,
    pub message: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct JsonRpcResponse {
    pub jsonrpc: String,
    pub id: Value,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub result: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<JsonRpcError>,
}

impl JsonRpcResponse {
    fn ok(id: Value, result: Value) -> Self {
        Self {
            jsonrpc: "2.0".into(),
            id,
            result: Some(result),
            error: None,
        }
    }

    fn err(id: Value, code: i32, message: impl Into<String>) -> Self {
        Self {
            jsonrpc: "2.0".into(),
            id,
            result: None,
            error: Some(JsonRpcError {
                code,
                message: message.into(),
            }),
        }
    }
}

#[derive(Debug, Default)]
pub struct McpServer {
    store: SceneStore,
}

impl McpServer {
    pub fn new() -> Self {
        Self {
            store: SceneStore::default(),
        }
    }

    pub fn with_store(store: SceneStore) -> Self {
        Self { store }
    }

    pub fn store(&self) -> &SceneStore {
        &self.store
    }

    pub fn handle_request(&mut self, req: JsonRpcRequest) -> Option<JsonRpcResponse> {
        if req.method == "notifications/initialized"
            || (req.id.is_none() && req.method.starts_with("notifications/"))
        {
            return None;
        }
        let id = req.id.unwrap_or(Value::Null);
        let resp = match req.method.as_str() {
            "initialize" => JsonRpcResponse::ok(
                id,
                json!({
                    "protocolVersion": MCP_PROTOCOL_VERSION,
                    "capabilities": { "tools": {}, "resources": {} },
                    "serverInfo": { "name": "formax-mcp", "version": env!("CARGO_PKG_VERSION") }
                }),
            ),
            "ping" => JsonRpcResponse::ok(id, json!({})),
            "tools/list" => JsonRpcResponse::ok(id, json!({ "tools": tool_definitions() })),
            "tools/call" => {
                let Some(name) = req.params.get("name").and_then(Value::as_str) else {
                    return Some(JsonRpcResponse::err(id, -32602, "missing params.name"));
                };
                let args = req.params.get("arguments").cloned().unwrap_or(Value::Null);
                let result = call_tool(&mut self.store, name, args);
                JsonRpcResponse::ok(
                    id,
                    serde_json::to_value(result).unwrap_or_else(|_| json!({})),
                )
            }
            "resources/list" => JsonRpcResponse::ok(id, json!({ "resources": resource_list() })),
            "resources/read" => {
                let uri = req.params.get("uri").and_then(Value::as_str).unwrap_or("");
                if uri == IR_GUIDE_URI {
                    JsonRpcResponse::ok(
                        id,
                        json!({
                            "contents": [{
                                "uri": IR_GUIDE_URI,
                                "mimeType": IR_GUIDE_MIME,
                                "text": IR_GUIDE_MD
                            }]
                        }),
                    )
                } else {
                    JsonRpcResponse::err(id, -32602, format!("unknown resource uri '{uri}'"))
                }
            }
            other => JsonRpcResponse::err(id, -32601, format!("method not found: {other}")),
        };
        Some(resp)
    }

    pub fn handle_line(&mut self, line: &str) -> Option<String> {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            return None;
        }
        let resp = match serde_json::from_str::<JsonRpcRequest>(trimmed) {
            Ok(req) => self.handle_request(req)?,
            Err(e) => JsonRpcResponse::err(Value::Null, -32700, format!("parse error: {e}")),
        };
        serde_json::to_string(&resp).ok()
    }

    pub fn run_stdio<R: BufRead, W: Write>(&mut self, reader: R, mut writer: W) -> io::Result<()> {
        for line in reader.lines() {
            let line = line?;
            if let Some(out) = self.handle_line(&line) {
                writeln!(writer, "{out}")?;
                writer.flush()?;
            }
        }
        Ok(())
    }
}
