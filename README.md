# storysmith

Single self-contained Rust binary backed by SQLite (`rusqlite` with `bundled` + `WAL` mode) providing both an **MCP stdio server** and a **built-in Web UI**.

## Build & Test

```bash
cargo test
cargo build --release
```

The compiled binary is written to `target/release/storysmith`.

## CLI Usage

Both modes accept `--db <path>` or the `TASKMANAGER_DB` environment variable.  
If omitted, the database defaults to `~/.local/share/taskmanager/tasks.db` (or `./tasks.db` if `HOME` is unset).

```bash
# Run the MCP JSON-RPC 2.0 server over stdio
./start_mcp_server.sh

# Start the local Web UI on http://127.0.0.1:3030 (override with PORT=...)
./start_local_webui.sh
```

Both scripts automatically build `target/release/storysmith` if missing or outdated, and `storysmith` runs versioned SQLite migrations (`PRAGMA user_version`) inside transactions on startup. In `start_mcp_server.sh`, all build output is redirected to `stderr` to keep MCP `stdout` strictly clean.

You can also invoke the compiled binary directly:

```bash
# Run the MCP JSON-RPC 2.0 server over stdio
./target/release/storysmith mcp

# Start the local Web UI on http://127.0.0.1:3030
./target/release/storysmith ui --port 3030
```

## Antigravity `mcp_config.json`

Add this to `~/.gemini/config/mcp_config.json`:

```json
{
  "mcpServers": {
    "storysmith": {
      "command": "/home/erno/Projects/code/storysmith/target/release/storysmith",
      "args": ["mcp"],
      "env": {
        "TASKMANAGER_DB": "/home/erno/.local/share/taskmanager/tasks.db"
      }
    }
  }
}
```

## MCP Tools

- `create_task(title, description?)`
- `list_tasks(completed?)`
- `get_task(id)` — accepts integer ID (e.g. `1`) or key (e.g. `"TASK-1"`)
- `update_task(id, title?, description?, completed?)`
- `delete_task(id)`

## REST API (Web UI Mode)

- `GET /` — embedded dark/minimal single-page UI (zero external dependencies)
- `GET /api/tasks?completed=true|false`
- `POST /api/tasks`
- `GET /api/tasks/{id}`
- `PUT /api/tasks/{id}` (and `PATCH /api/tasks/{id}`)
- `DELETE /api/tasks/{id}`
