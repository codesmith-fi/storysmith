use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

use crate::db::Database;
use crate::model::{CreateTaskInput, UpdateTaskInput, parse_task_id};

const PROTOCOL_VERSION: &str = "2024-11-05";

pub async fn run_stdio(db: Database) -> Result<(), Box<dyn std::error::Error>> {
    let stdin = tokio::io::stdin();
    let mut stdout = tokio::io::stdout();
    let mut lines = BufReader::new(stdin).lines();

    while let Some(line) = lines.next_line().await? {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }

        let response = match serde_json::from_str::<Value>(trimmed) {
            Ok(msg) => handle_message(&db, msg),
            Err(err) => {
                eprintln!("storysmith mcp: invalid JSON: {err}");
                Some(json_rpc_error(Value::Null, -32700, format!("Parse error: {err}")))
            }
        };

        if let Some(resp) = response {
            let mut out = serde_json::to_string(&resp)?;
            out.push('\n');
            stdout.write_all(out.as_bytes()).await?;
            stdout.flush().await?;
        }
    }

    Ok(())
}

fn handle_message(db: &Database, msg: Value) -> Option<Value> {
    let id = msg.get("id").cloned();
    let method = match msg.get("method").and_then(Value::as_str) {
        Some(m) => m,
        None => {
            return id.map(|req_id| json_rpc_error(req_id, -32600, "Invalid Request: missing method"));
        }
    };

    // Notifications (no id) do not receive a JSON-RPC response.
    let req_id = id?;
    let params = msg.get("params").cloned().unwrap_or(Value::Null);

    let resp = match method {
        "initialize" => json_rpc_result(
            req_id,
            json!({
                "protocolVersion": PROTOCOL_VERSION,
                "capabilities": {
                    "tools": {}
                },
                "serverInfo": {
                    "name": "storysmith",
                    "version": env!("CARGO_PKG_VERSION")
                }
            }),
        ),
        "ping" => json_rpc_result(req_id, json!({})),
        "tools/list" => json_rpc_result(req_id, json!({ "tools": tool_definitions() })),
        "tools/call" => handle_tool_call(db, req_id, &params),
        _ => json_rpc_error(req_id, -32601, format!("Method not found: {method}")),
    };

    Some(resp)
}

fn handle_tool_call(db: &Database, req_id: Value, params: &Value) -> Value {
    let Some(name) = params.get("name").and_then(Value::as_str) else {
        return json_rpc_error(req_id, -32602, "Invalid params: missing tool name");
    };
    let args = params
        .get("arguments")
        .cloned()
        .unwrap_or_else(|| json!({}));

    let result = match name {
        "create_task" => call_create_task(db, &args),
        "list_tasks" => call_list_tasks(db, &args),
        "get_task" => call_get_task(db, &args),
        "update_task" => call_update_task(db, &args),
        "delete_task" => call_delete_task(db, &args),
        _ => {
            return json_rpc_error(req_id, -32602, format!("Unknown tool: {name}"));
        }
    };

    match result {
        Ok(text) => json_rpc_result(
            req_id,
            json!({
                "content": [{ "type": "text", "text": text }],
                "isError": false
            }),
        ),
        Err(err_text) => json_rpc_result(
            req_id,
            json!({
                "content": [{ "type": "text", "text": err_text }],
                "isError": true
            }),
        ),
    }
}

fn call_create_task(db: &Database, args: &Value) -> Result<String, String> {
    let input: CreateTaskInput =
        serde_json::from_value(args.clone()).map_err(|e| format!("Invalid arguments: {e}"))?;
    let task = db.create_task(input).map_err(|e| e.to_string())?;
    serde_json::to_string_pretty(&task).map_err(|e| e.to_string())
}

fn call_list_tasks(db: &Database, args: &Value) -> Result<String, String> {
    let completed = args.get("completed").and_then(Value::as_bool);
    let tasks = db.list_tasks(completed).map_err(|e| e.to_string())?;
    serde_json::to_string_pretty(&tasks).map_err(|e| e.to_string())
}

fn call_get_task(db: &Database, args: &Value) -> Result<String, String> {
    let id = extract_id(args)?;
    let task = db.get_task(id).map_err(|e| e.to_string())?;
    serde_json::to_string_pretty(&task).map_err(|e| e.to_string())
}

fn call_update_task(db: &Database, args: &Value) -> Result<String, String> {
    let id = extract_id(args)?;
    let input = UpdateTaskInput {
        title: args.get("title").and_then(Value::as_str).map(String::from),
        description: args
            .get("description")
            .and_then(Value::as_str)
            .map(String::from),
        completed: args.get("completed").and_then(Value::as_bool),
    };
    let task = db.update_task(id, input).map_err(|e| e.to_string())?;
    serde_json::to_string_pretty(&task).map_err(|e| e.to_string())
}

fn call_delete_task(db: &Database, args: &Value) -> Result<String, String> {
    let id = extract_id(args)?;
    db.delete_task(id).map_err(|e| e.to_string())?;
    Ok(format!("Deleted TASK-{id}"))
}

fn extract_id(args: &Value) -> Result<i64, String> {
    match args.get("id") {
        Some(Value::String(s)) => parse_task_id(s).map_err(|e| e.to_string()),
        Some(Value::Number(n)) => n
            .as_i64()
            .filter(|&id| id > 0)
            .ok_or_else(|| format!("Invalid task id: {n}")),
        _ => Err("Missing required parameter 'id'".to_string()),
    }
}

fn json_rpc_result(id: Value, result: Value) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "result": result
    })
}

fn json_rpc_error(id: Value, code: i64, message: impl Into<String>) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": {
            "code": code,
            "message": message.into()
        }
    })
}

fn tool_definitions() -> Value {
    json!([
        {
            "name": "create_task",
            "description": "Create a new task with a required title and optional description.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "title": { "type": "string", "description": "Short task title" },
                    "description": { "type": "string", "description": "Optional task details" }
                },
                "required": ["title"]
            }
        },
        {
            "name": "list_tasks",
            "description": "List tasks, optionally filtered by completion state.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "completed": { "type": "boolean", "description": "Filter for completed (true) or open (false) tasks" }
                }
            }
        },
        {
            "name": "get_task",
            "description": "Get a single task by numeric id or key (e.g. 'TASK-1').",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "id": { "type": ["string", "integer"], "description": "Task ID (e.g. 1 or 'TASK-1')" }
                },
                "required": ["id"]
            }
        },
        {
            "name": "update_task",
            "description": "Update a task's title, description, or completed flag.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "id": { "type": ["string", "integer"], "description": "Task ID (e.g. 1 or 'TASK-1')" },
                    "title": { "type": "string", "description": "New task title" },
                    "description": { "type": "string", "description": "New task description" },
                    "completed": { "type": "boolean", "description": "Completion status" }
                },
                "required": ["id"]
            }
        },
        {
            "name": "delete_task",
            "description": "Delete a task by numeric id or key (e.g. 'TASK-1').",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "id": { "type": ["string", "integer"], "description": "Task ID (e.g. 1 or 'TASK-1')" }
                },
                "required": ["id"]
            }
        }
    ])
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn handles_mcp_lifecycle_and_tool_calls() {
        let dir = tempdir().unwrap();
        let db = Database::open(dir.path().join("tasks.db")).unwrap();

        let init = handle_message(
            &db,
            json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {}}),
        )
        .unwrap();
        assert_eq!(init["result"]["serverInfo"]["name"], "storysmith");

        // Notification produces no response
        assert!(
            handle_message(
                &db,
                json!({"jsonrpc": "2.0", "method": "notifications/initialized"})
            )
            .is_none()
        );

        let tools = handle_message(
            &db,
            json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list"}),
        )
        .unwrap();
        assert_eq!(tools["result"]["tools"].as_array().unwrap().len(), 5);

        let created = handle_message(
            &db,
            json!({
                "jsonrpc": "2.0",
                "id": 3,
                "method": "tools/call",
                "params": {
                    "name": "create_task",
                    "arguments": { "title": "Write tests", "description": "MCP flow" }
                }
            }),
        )
        .unwrap();
        assert_eq!(created["result"]["isError"], false);

        let listed = handle_message(
            &db,
            json!({
                "jsonrpc": "2.0",
                "id": 4,
                "method": "tools/call",
                "params": { "name": "list_tasks", "arguments": { "completed": false } }
            }),
        )
        .unwrap();
        assert!(listed["result"]["content"][0]["text"].as_str().unwrap().contains("TASK-1"));

        let updated = handle_message(
            &db,
            json!({
                "jsonrpc": "2.0",
                "id": 5,
                "method": "tools/call",
                "params": {
                    "name": "update_task",
                    "arguments": { "id": "TASK-1", "completed": true }
                }
            }),
        )
        .unwrap();
        assert_eq!(updated["result"]["isError"], false);

        let deleted = handle_message(
            &db,
            json!({
                "jsonrpc": "2.0",
                "id": 6,
                "method": "tools/call",
                "params": { "name": "delete_task", "arguments": { "id": "TASK-1" } }
            }),
        )
        .unwrap();
        assert_eq!(deleted["result"]["isError"], false);
    }
}
