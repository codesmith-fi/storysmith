use chrono::{SecondsFormat, Utc};
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

use crate::attach::{AttachPolicy, LoadedFile};
use crate::db::{Database, DbError};
use crate::model::{
    CreateCommentInput, CreateProjectInput, CreateTaskInput, ProjectRef, ReopenTaskInput,
    UpdateTaskInput, parse_task_id,
};

const PROTOCOL_VERSION: &str = "2024-11-05";

fn log_stderr(msg: &str) {
    let ts = Utc::now().to_rfc3339_opts(SecondsFormat::Secs, true);
    eprintln!("[{ts}] mcp: {msg}");
}

pub async fn run_stdio(db: Database, policy: AttachPolicy) -> Result<(), Box<dyn std::error::Error>> {
    let db = db.via_api();
    let stdin = tokio::io::stdin();
    let mut stdout = tokio::io::stdout();
    let mut lines = BufReader::new(stdin).lines();

    while let Some(line) = lines.next_line().await? {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }

        let response = match serde_json::from_str::<Value>(trimmed) {
            Ok(msg) => {
                log_request(&msg);
                handle_message(&db, &policy, msg)
            }
            Err(err) => {
                log_stderr(&format!("invalid JSON: {err}"));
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

fn log_request(msg: &Value) {
    let method = msg
        .get("method")
        .and_then(Value::as_str)
        .unwrap_or("<missing>");
    let id = msg
        .get("id")
        .map(Value::to_string)
        .unwrap_or_else(|| "notification".to_string());

    if method == "tools/call" {
        let params = msg.get("params").unwrap_or(&Value::Null);
        let name = params
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or("<missing>");
        let args = params.get("arguments").unwrap_or(&Value::Null);
        log_stderr(&format!("-> id={id} tools/call {name} args={args}"));
    } else {
        log_stderr(&format!("-> id={id} {method}"));
    }
}

fn handle_message(db: &Database, policy: &AttachPolicy, msg: Value) -> Option<Value> {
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
        "tools/call" => handle_tool_call(db, policy, req_id, &params),
        _ => json_rpc_error(req_id, -32601, format!("Method not found: {method}")),
    };

    Some(resp)
}

fn handle_tool_call(
    db: &Database,
    policy: &AttachPolicy,
    req_id: Value, params: &Value) -> Value {
    let Some(name) = params.get("name").and_then(Value::as_str) else {
        return json_rpc_error(req_id, -32602, "Invalid params: missing tool name");
    };
    let args = params
        .get("arguments")
        .cloned()
        .unwrap_or_else(|| json!({}));

    let result = match name {
        "create_project" => call_create_project(db, &args),
        "list_projects" => call_list_projects(db),
        "delete_project" => call_delete_project(db, &args),
        "create_task" => call_create_task(db, policy, &args),
        "list_tasks" => call_list_tasks(db, &args),
        "get_task" => call_get_task(db, &args),
        "update_task" => call_update_task(db, policy, &args),
        "reopen_task" => call_reopen_task(db, &args),
        "delete_task" => call_delete_task(db, &args),
        "delete_attachment" => call_delete_attachment(db, &args),
        "add_comment" => call_add_comment(db, policy, &args),
        "delete_comment" => call_delete_comment(db, &args),
        _ => {
            return json_rpc_error(req_id, -32602, format!("Unknown tool: {name}"));
        }
    };

    match result {
        Ok(text) => {
            log_stderr(&format!("<- id={req_id} {name} ok"));
            json_rpc_result(
                req_id,
                json!({
                    "content": [{ "type": "text", "text": text }],
                    "isError": false
                }),
            )
        }
        Err(err_text) => {
            log_stderr(&format!("<- id={req_id} {name} error: {err_text}"));
            json_rpc_result(
                req_id,
                json!({
                    "content": [{ "type": "text", "text": err_text }],
                    "isError": true
                }),
            )
        }
    }
}

fn call_create_project(db: &Database, args: &Value) -> Result<String, String> {
    let input: CreateProjectInput =
        serde_json::from_value(args.clone()).map_err(|e| format!("Invalid arguments: {e}"))?;
    let project = db.create_project(input).map_err(|e| e.to_string())?;
    serde_json::to_string_pretty(&project).map_err(|e| e.to_string())
}

fn call_list_projects(db: &Database) -> Result<String, String> {
    let projects = db.list_projects().map_err(|e| e.to_string())?;
    serde_json::to_string_pretty(&projects).map_err(|e| e.to_string())
}

fn call_delete_project(db: &Database, args: &Value) -> Result<String, String> {
    let raw = match args.get("id_or_name") {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Number(n)) => n.to_string(),
        _ => return Err("Missing required parameter 'id_or_name'".to_string()),
    };
    db.delete_project(&raw).map_err(|e| e.to_string())?;
    Ok(format!("Deleted project '{raw}'"))
}

fn call_create_task(db: &Database, policy: &AttachPolicy, args: &Value) -> Result<String, String> {
    let input: CreateTaskInput =
        serde_json::from_value(args.clone()).map_err(|e| format!("Invalid arguments: {e}"))?;
    let files = load_attachments(policy, args)?;
    let mut task = db.create_task(input).map_err(|e| e.to_string())?;
    if !files.is_empty() {
        for file in files {
            db.add_attachment(task.id, &file.filename, None, &file.data)
                .map_err(|e| format!("Failed to attach '{}': {e}", file.filename))?;
        }
        task = db.get_task(task.id).map_err(|e| e.to_string())?;
    }
    serde_json::to_string_pretty(&task).map_err(|e| e.to_string())
}

fn call_list_tasks(db: &Database, args: &Value) -> Result<String, String> {
    let completed = args.get("completed").and_then(Value::as_bool);
    let project = extract_project_ref(args);
    let search = args.get("search").and_then(Value::as_str);
    let tasks = db
        .list_tasks(completed, project.as_ref(), search)
        .map_err(|e| e.to_string())?;
    serde_json::to_string_pretty(&tasks).map_err(|e| e.to_string())
}

fn call_get_task(db: &Database, args: &Value) -> Result<String, String> {
    let id = extract_id(args)?;
    let task = db.get_task(id).map_err(|e| e.to_string())?;
    serde_json::to_string_pretty(&task).map_err(|e| e.to_string())
}

fn call_update_task(db: &Database, policy: &AttachPolicy, args: &Value) -> Result<String, String> {
    let id = extract_id(args)?;
    let input = UpdateTaskInput {
        title: args.get("title").and_then(Value::as_str).map(String::from),
        description: args
            .get("description")
            .and_then(Value::as_str)
            .map(String::from),
        task_type: extract_field(args, "type")?,
        severity: extract_field(args, "severity")?,
        completed: args.get("completed").and_then(Value::as_bool),
        project: extract_project_ref(args),
        project_id: args.get("project_id").and_then(Value::as_i64),
    };
    let files = load_attachments(policy, args)?;
    let mut task = db.update_task(id, input).map_err(|e| match e {
        DbError::ReopenRequiresComment(id) => format!(
            "TASK-{id} is completed: use the reopen_task tool with a comment stating the reason"
        ),
        other => other.to_string(),
    })?;
    if !files.is_empty() {
        for file in files {
            db.add_attachment(task.id, &file.filename, None, &file.data)
                .map_err(|e| format!("Failed to attach '{}': {e}", file.filename))?;
        }
        task = db.get_task(task.id).map_err(|e| e.to_string())?;
    }
    serde_json::to_string_pretty(&task).map_err(|e| e.to_string())
}

fn call_reopen_task(db: &Database, args: &Value) -> Result<String, String> {
    let id = extract_id(args)?;
    let input: ReopenTaskInput =
        serde_json::from_value(args.clone()).map_err(|e| format!("Invalid arguments: {e}"))?;
    let task = db.reopen_task(id, input).map_err(|e| e.to_string())?;
    serde_json::to_string_pretty(&task).map_err(|e| e.to_string())
}

fn call_delete_task(db: &Database, args: &Value) -> Result<String, String> {
    let id = extract_id(args)?;
    db.delete_task(id).map_err(|e| e.to_string())?;
    Ok(format!("Deleted TASK-{id}"))
}

fn call_delete_attachment(db: &Database, args: &Value) -> Result<String, String> {
    let att_id = match args.get("attachment_id") {
        Some(Value::Number(n)) => n
            .as_i64()
            .filter(|&id| id > 0)
            .ok_or_else(|| format!("Invalid attachment_id: {n}"))?,
        Some(Value::String(s)) => s
            .trim()
            .parse::<i64>()
            .ok()
            .filter(|&id| id > 0)
            .ok_or_else(|| format!("Invalid attachment_id: {s}"))?,
        _ => return Err("Missing required parameter 'attachment_id'".to_string()),
    };
    if let Some(task_id) = db.delete_attachment(att_id).map_err(|e| e.to_string())? {
        db.mark_edited(task_id).map_err(|e| e.to_string())?;
    }
    Ok(format!("Deleted attachment {att_id}"))
}

fn call_add_comment(db: &Database, policy: &AttachPolicy, args: &Value) -> Result<String, String> {
    let task_id = extract_id(args)?;
    let body = args
        .get("body")
        .and_then(Value::as_str)
        .ok_or_else(|| "Missing required parameter 'body'".to_string())?;
    let author = args
        .get("author")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let files = load_attachments(policy, args)?;
    let mut comment = db
        .add_comment(
            task_id,
            CreateCommentInput {
                author,
                body: body.to_string(),
            },
        )
        .map_err(|e| e.to_string())?;
    for file in files {
        let att = db
            .add_comment_attachment(comment.id, &file.filename, None, &file.data)
            .map_err(|e| format!("Failed to attach '{}': {e}", file.filename))?;
        comment.attachments.push(att);
    }
    serde_json::to_string_pretty(&comment).map_err(|e| e.to_string())
}

fn call_delete_comment(db: &Database, args: &Value) -> Result<String, String> {
    let comment_id = match args.get("comment_id") {
        Some(Value::Number(n)) => n
            .as_i64()
            .filter(|&id| id > 0)
            .ok_or_else(|| format!("Invalid comment_id: {n}"))?,
        Some(Value::String(s)) => s
            .trim()
            .parse::<i64>()
            .ok()
            .filter(|&id| id > 0)
            .ok_or_else(|| format!("Invalid comment_id: {s}"))?,
        _ => return Err("Missing required parameter 'comment_id'".to_string()),
    };
    db.delete_comment(comment_id).map_err(|e| e.to_string())?;
    Ok(format!("Deleted comment {comment_id}"))
}

fn load_attachments(policy: &AttachPolicy, args: &Value) -> Result<Vec<LoadedFile>, String> {
    extract_attachment_paths(args)?
        .iter()
        .map(|path| {
            policy
                .load(std::path::Path::new(path))
                .map_err(|e| format!("Failed to attach '{path}': {e}"))
        })
        .collect()
}

fn extract_attachment_paths(args: &Value) -> Result<Vec<String>, String> {
    match args.get("attachments") {
        None | Some(Value::Null) => Ok(Vec::new()),
        Some(Value::String(s)) => {
            let trimmed = s.trim();
            if trimmed.is_empty() {
                Ok(Vec::new())
            } else {
                Ok(vec![trimmed.to_string()])
            }
        }
        Some(Value::Array(items)) => {
            let mut paths = Vec::with_capacity(items.len());
            for item in items {
                let s = item
                    .as_str()
                    .ok_or_else(|| "Each attachment must be a file path string".to_string())?;
                let trimmed = s.trim();
                if !trimmed.is_empty() {
                    paths.push(trimmed.to_string());
                }
            }
            Ok(paths)
        }
        _ => Err("Invalid 'attachments': expected a file path string or array of file paths".to_string()),
    }
}

/// Reads an optional argument, rejecting invalid values instead of ignoring them.
fn extract_field<T: DeserializeOwned>(args: &Value, name: &str) -> Result<Option<T>, String> {
    serde_json::from_value(args.get(name).cloned().unwrap_or(Value::Null))
        .map_err(|e| format!("Invalid arguments: {e}"))
}

fn extract_project_ref(args: &Value) -> Option<ProjectRef> {
    match args.get("project") {
        Some(Value::Number(n)) => n.as_i64().map(ProjectRef::Id),
        Some(Value::String(s)) => {
            let trimmed = s.trim();
            if trimmed.is_empty() {
                None
            } else {
                Some(ProjectRef::from_query(trimmed))
            }
        }
        _ => None,
    }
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
            "name": "create_project",
            "description": "Create a new project (case-insensitive unique name).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "name": { "type": "string", "description": "Project name (e.g. 'Void Drifter')" }
                },
                "required": ["name"]
            }
        },
        {
            "name": "list_projects",
            "description": "List all projects.",
            "inputSchema": {
                "type": "object",
                "properties": {}
            }
        },
        {
            "name": "delete_project",
            "description": "Delete an empty project by numeric ID or name.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "id_or_name": { "type": ["string", "integer"], "description": "Project ID or name" }
                },
                "required": ["id_or_name"]
            }
        },
        {
            "name": "create_task",
            "description": "Create a new task with a required title, optional description, type (BUG or TASK), severity (LOW, MED, HIGH, SHOWSTOPPER), optional project (name or ID; auto-creates project by name if missing, defaults to 'General'), and optional attachments (list of local file paths).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "title": { "type": "string", "description": "Short task title" },
                    "author": { "type": "string", "description": "Your name, stored as the task's creator (e.g. 'Antigravity', 'Codex', 'Erno')" },
                    "description": { "type": "string", "description": "Optional task details" },
                    "type": { "type": "string", "enum": ["BUG", "TASK"], "description": "Optional task type (default TASK)" },
                    "severity": { "type": "string", "enum": ["LOW", "MED", "HIGH", "SHOWSTOPPER"], "description": "Optional severity (default MED)" },
                    "project": { "type": ["string", "integer"], "description": "Optional project name or ID" },
                    "attachments": {
                        "type": "array",
                        "items": { "type": "string" },
                        "description": "Optional local file paths to attach (max 25 MB each). Only non-hidden files inside the directories the user has allowed are accepted."
                    }
                },
                "required": ["title"]
            }
        },
        {
            "name": "list_tasks",
            "description": "List tasks, optionally filtered by completion state, project, and/or search term (matches title, description, comments, or the task number).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "completed": { "type": "boolean", "description": "Filter for completed (true) or open (false) tasks" },
                    "project": { "type": ["string", "integer"], "description": "Filter by project name or ID" },
                    "search": { "type": "string", "description": "Case-insensitive search term matched against task title, description, and comments. A number or key ('42', 'TASK-42') also finds that task" }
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
            "description": "Update a task's title, description, type, severity, mark it completed, move it to another project, or attach additional files. Completed tasks cannot be reopened with this tool; use reopen_task.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "id": { "type": ["string", "integer"], "description": "Task ID (e.g. 1 or 'TASK-1')" },
                    "title": { "type": "string", "description": "New task title" },
                    "description": { "type": "string", "description": "New task description" },
                    "type": { "type": "string", "enum": ["BUG", "TASK"], "description": "New task type" },
                    "severity": { "type": "string", "enum": ["LOW", "MED", "HIGH", "SHOWSTOPPER"], "description": "New severity" },
                    "completed": { "type": "boolean", "description": "Set true to mark the task completed. To reopen a completed task, use reopen_task instead." },
                    "project": { "type": ["string", "integer"], "description": "Move task to project (name or ID)" },
                    "attachments": {
                        "type": "array",
                        "items": { "type": "string" },
                        "description": "Optional local file paths to attach (max 25 MB each). Only non-hidden files inside the directories the user has allowed are accepted."
                    }
                },
                "required": ["id"]
            }
        },
        {
            "name": "reopen_task",
            "description": "Reopen a completed task. Requires a comment stating why it is reopened; the comment is added to the task thread. Fails if the comment is empty or the task is not completed.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "id": { "type": ["string", "integer"], "description": "Task ID (e.g. 22 or 'TASK-22')" },
                    "comment": { "type": "string", "description": "Reason for reopening (Markdown supported)" },
                    "author": { "type": "string", "description": "Optional author name (e.g. 'Antigravity', 'Codex', 'Erno')" }
                },
                "required": ["id", "comment"]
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
        },
        {
            "name": "delete_attachment",
            "description": "Delete an attachment by its numeric attachment_id.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "attachment_id": { "type": "integer", "description": "Attachment ID to delete" }
                },
                "required": ["attachment_id"]
            }
        },
        {
            "name": "add_comment",
            "description": "Append a comment or handover reply to a task thread without overwriting the task description. Supports optional file attachments.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "id": { "type": ["string", "integer"], "description": "Task ID (e.g. 22 or 'TASK-22')" },
                    "body": { "type": "string", "description": "Comment text (Markdown supported)" },
                    "author": { "type": "string", "description": "Optional author name (e.g. 'Antigravity', 'Codex', 'Erno')" },
                    "attachments": {
                        "type": "array",
                        "items": { "type": "string" },
                        "description": "Optional local file paths to attach to the comment"
                    }
                },
                "required": ["id", "body"]
            }
        },
        {
            "name": "delete_comment",
            "description": "Delete a comment from a task thread by its numeric comment_id.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "comment_id": { "type": "integer", "description": "Comment ID to delete" }
                },
                "required": ["comment_id"]
            }
        }
    ])
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn handles_mcp_lifecycle_projects_and_tool_calls() {
        let dir = tempdir().unwrap();
        let db = Database::open(dir.path().join("tasks.db")).unwrap();
        let policy = AttachPolicy::default();

        let init = handle_message(
            &db,
            &policy,
            json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {}}),
        )
        .unwrap();
        assert_eq!(init["result"]["serverInfo"]["name"], "storysmith");

        // Notification produces no response
        assert!(
            handle_message(
                &db,
                &policy,
                json!({"jsonrpc": "2.0", "method": "notifications/initialized"})
            )
            .is_none()
        );

        let tools = handle_message(
            &db,
            &policy,
            json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list"}),
        )
        .unwrap();
        assert_eq!(tools["result"]["tools"].as_array().unwrap().len(), 12);

        let proj = handle_message(
            &db,
            &policy,
            json!({
                "jsonrpc": "2.0",
                "id": 3,
                "method": "tools/call",
                "params": {
                    "name": "create_project",
                    "arguments": { "name": "Void Drifter" }
                }
            }),
        )
        .unwrap();
        assert_eq!(proj["result"]["isError"], false);

        let created = handle_message(
            &db,
            &policy,
            json!({
                "jsonrpc": "2.0",
                "id": 4,
                "method": "tools/call",
                "params": {
                    "name": "create_task",
                    "arguments": {
                        "title": "Write tests",
                        "description": "MCP flow",
                        "project": "Void Drifter"
                    }
                }
            }),
        )
        .unwrap();
        assert_eq!(created["result"]["isError"], false);
        assert!(
            created["result"]["content"][0]["text"]
                .as_str()
                .unwrap()
                .contains("\"project_name\": \"Void Drifter\"")
        );

        let listed = handle_message(
            &db,
            &policy,
            json!({
                "jsonrpc": "2.0",
                "id": 5,
                "method": "tools/call",
                "params": {
                    "name": "list_tasks",
                    "arguments": { "completed": false, "project": "void drifter" }
                }
            }),
        )
        .unwrap();
        assert!(
            listed["result"]["content"][0]["text"]
                .as_str()
                .unwrap()
                .contains("TASK-1")
        );

        let moved = handle_message(
            &db,
            &policy,
            json!({
                "jsonrpc": "2.0",
                "id": 6,
                "method": "tools/call",
                "params": {
                    "name": "update_task",
                    "arguments": {
                        "id": "TASK-1",
                        "completed": true,
                        "project": "Storysmith Tasks"
                    }
                }
            }),
        )
        .unwrap();
        assert_eq!(moved["result"]["isError"], false);
        assert!(
            moved["result"]["content"][0]["text"]
                .as_str()
                .unwrap()
                .contains("\"project_name\": \"Storysmith Tasks\"")
        );

        let del_proj = handle_message(
            &db,
            &policy,
            json!({
                "jsonrpc": "2.0",
                "id": 7,
                "method": "tools/call",
                "params": {
                    "name": "delete_project",
                    "arguments": { "id_or_name": "Void Drifter" }
                }
            }),
        )
        .unwrap();
        assert_eq!(del_proj["result"]["isError"], false);

        let call = |name: &str, arguments: Value| {
            let resp = handle_message(
                &db,
                &policy,
                json!({
                    "jsonrpc": "2.0",
                    "id": 9,
                    "method": "tools/call",
                    "params": { "name": name, "arguments": arguments }
                }),
            )
            .unwrap();
            let text = resp["result"]["content"][0]["text"]
                .as_str()
                .unwrap()
                .to_string();
            (resp["result"]["isError"].as_bool().unwrap(), text)
        };
        let (is_err, text) = call("update_task", json!({ "id": "TASK-1", "completed": false }));
        assert!(is_err && text.contains("reopen_task"));
        let (is_err, text) = call("reopen_task", json!({ "id": "TASK-1" }));
        assert!(is_err && text.contains("comment"));
        let (is_err, text) = call(
            "reopen_task",
            json!({ "id": "TASK-1", "comment": "Regression found", "author": "Codex" }),
        );
        assert!(!is_err);
        let task: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(task["completed"], false);
        assert_eq!(task["comments"][0]["body"], "Regression found");
        assert_eq!(task["comments"][0]["author"], "Codex");

        let deleted = handle_message(
            &db,
            &policy,
            json!({
                "jsonrpc": "2.0",
                "id": 8,
                "method": "tools/call",
                "params": { "name": "delete_task", "arguments": { "id": "TASK-1" } }
            }),
        )
        .unwrap();
        assert_eq!(deleted["result"]["isError"], false);
    }

    #[test]
    fn sets_type_and_severity_and_rejects_unknown_values() {
        let dir = tempdir().unwrap();
        let db = Database::open(dir.path().join("tasks.db")).unwrap();
        let policy = AttachPolicy::default();
        let call = |name: &str, arguments: Value| {
            let msg = json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call",
                             "params": {"name": name, "arguments": arguments}});
            let resp = handle_message(&db, &policy, msg).unwrap();
            let text = resp["result"]["content"][0]["text"].as_str().unwrap();
            (resp["result"]["isError"] == true, text.to_string())
        };
        let parsed = |text: &str| serde_json::from_str::<Value>(text).unwrap();

        let (is_err, text) = call("create_task", json!({"title": "t"}));
        assert!(!is_err);
        assert_eq!(parsed(&text)["type"], "TASK");
        assert_eq!(parsed(&text)["created_by"], "");
        let (_, by) = call("create_task", json!({"title": "by", "author": "Claude"}));
        assert_eq!(parsed(&by)["created_by"], "Claude");
        call("delete_task", json!({"id": parsed(&by)["id"]}));
        assert_eq!(parsed(&text)["severity"], "MED");

        let (is_err, text) =
            call("update_task", json!({"id": 1, "type": "bug", "severity": "High"}));
        assert!(!is_err);
        assert_eq!(parsed(&text)["type"], "BUG");
        assert_eq!(parsed(&text)["severity"], "HIGH");

        let (is_err, text) = call("update_task", json!({"id": 1, "severity": "urgent"}));
        assert!(is_err && text.contains("SHOWSTOPPER"));
        let (is_err, _) = call("create_task", json!({"title": "u", "type": "EPIC"}));
        assert!(is_err);
        assert_eq!(db.list_tasks(None, None, None).unwrap().len(), 1);
    }

    #[test]
    fn refused_attachment_leaves_nothing_behind() {
        let dir = tempdir().unwrap();
        let db = Database::open(dir.path().join("tasks.db")).unwrap();
        let allowed = dir.path().join("allowed");
        std::fs::create_dir(&allowed).unwrap();
        std::fs::write(allowed.join("ok.txt"), "ok").unwrap();
        std::fs::write(dir.path().join("secret.txt"), "secret").unwrap();
        let (policy, _) = AttachPolicy::new([allowed.clone()]);

        let failed = |name: &str, arguments: Value| {
            let msg = json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call",
                             "params": {"name": name, "arguments": arguments}});
            handle_message(&db, &policy, msg).unwrap()["result"]["isError"] == true
        };
        let ok = allowed.join("ok.txt");
        let secret = dir.path().join("secret.txt");

        assert!(failed("create_task", json!({"title": "t", "attachments": [ok, secret]})));
        assert!(db.list_tasks(None, None, None).unwrap().is_empty());

        assert!(!failed("create_task", json!({"title": "t", "attachments": [ok]})));
        assert!(failed("update_task", json!({"id": 1, "title": "new", "attachments": [secret]})));
        assert!(failed("add_comment", json!({"id": 1, "body": "b", "attachments": [secret]})));
        let task = db.get_task(1).unwrap();
        assert_eq!(task.title, "t");
        assert_eq!(task.attachments.len(), 1);
        assert!(task.comments.is_empty());
    }
}
