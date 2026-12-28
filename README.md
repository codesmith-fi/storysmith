# storysmith

A single self-contained **Rust** binary backed by **SQLite** (`rusqlite` with `bundled` + `WAL` mode) that provides both an **MCP stdio server** and a **built-in Web UI** — designed as a lightweight, local task tracker and shared handover context between humans and coding agents.

Tell to agent: "Add new project Void Drifter and then add new task: Highscore view with description XYZ"

![Storysmith Web UI - Tasks](assets/screenshot_tasks.png)
![Storysmith Web UI - Task details](assets/screenshot1.png)
![Storysmith Web UI - Task attachments](assets/screenshot3.png)
![Storysmith Web UI - Task comments](assets/screenshot2.png)

For example. I use this MCP as a shared context and a handover tool between two different coding agents. 

## Features

- **Multi-project support** with case-insensitive unique project names and `RESTRICT` deletion while tasks exist.
- **Task management** with human-readable keys (`TASK-1`, `TASK-2`, …), completion timestamps (`completed_at`), open-first grouping/sorting, and compact expandable rows.
- **Drag-and-drop prioritization** — open tasks can be dragged into any order in the Web UI; new and re-opened tasks start at the top. MCP `list_tasks` returns open tasks in the same order.
- **Re-open with a reason** — a completed task can only be reopened with a comment, which is saved to its thread.
- **Comment / handover threads** on every task with optional author names so agents and developers can log progress without overwriting the task description.
- **Image & file attachments** on both tasks and comments (stored as SQLite `BLOB`s with `ON DELETE CASCADE`; images render as clickable thumbnails, other files as icons with sizes).
- **Agents can read and add attachments over MCP** — `get_attachment` shows images to the agent directly (optionally scaled down with `max_width`), and `add_attachment` puts files such as before-and-after screenshots on an existing task or comment.
- **Sanitized Markdown rendering** in task descriptions and comments (pure DOM-node renderer, zero `innerHTML`, strict URL allowlist: `https://`, `http://`, `mailto:`, `/`).
- **Live auto-refresh** in the Web UI backed by SQLite `meta.revision` triggers (`GET /api/revision`), preserving open rows and in-progress edits/replies across both Web UI and MCP writes.
- **Automatic versioned migrations** (`PRAGMA user_version`, currently v11) executed transactionally on startup.
- **Zero external frontend dependencies** — the dark single-page UI is embedded directly into the binary via `include_str!`.

## Build & Test

Requires a Rust toolchain (edition 2024).

```bash
cargo test
cargo build --release
```

The compiled binary is written to `target/release/storysmith`.

## Quick Start

Two helper scripts are included. Both automatically build `target/release/storysmith` if missing or outdated, and apply any pending SQLite migrations on startup.

```bash
# Run the MCP JSON-RPC 2.0 server over stdio (build output redirected to stderr)
./start_mcp_server.sh

# Start the local Web UI on http://127.0.0.1:3030 (override with PORT=...)
./start_local_webui.sh
```

Or run the binary directly:

```bash
./target/release/storysmith mcp
./target/release/storysmith ui --port 3030
```

### Configuration

- `--db <path>` or `TASKMANAGER_DB` env var — path to the SQLite database file.
  - Defaults to `~/.local/share/taskmanager/tasks.db` on Linux/macOS, `%LOCALAPPDATA%\taskmanager\tasks.db` on Windows (or `./tasks.db` if unset).
- `--attach-dir <path>` (repeatable, `mcp` only) or `TASKMANAGER_ATTACH_DIRS` env var (`:`-separated on Linux/macOS, `;`-separated on Windows) — directories the MCP tools may attach files from. **Without it, file attachments over MCP are disabled.** If `--attach-dir` is given, the variable is ignored. See [Security Notes](#security-notes).
- `PORT` env var (for `start_local_webui.sh`) or `--port <port>` — Web UI port on `127.0.0.1` (default `3030`).

## MCP Setup

Build the binary first (`cargo build --release`). Every client runs the same stdio command, `storysmith mcp`, with these settings:

| Setting | Value |
| --- | --- |
| Command | `/path/to/storysmith/target/release/storysmith` |
| Arguments | `mcp` |
| `TASKMANAGER_DB` | Database file (optional, see [Configuration](#configuration)). Use the same file in every client to share tasks. |
| `TASKMANAGER_ATTACH_DIRS` | Directories files may be attached from. **Attachments are disabled without it.** |

In `TASKMANAGER_ATTACH_DIRS`, use absolute paths (`~` and `$HOME` are not expanded) and separate several directories with `:` (`;` on Windows). Directories that don't exist are ignored with a warning. Restart the client after changing the settings or rebuilding the binary.

### Claude Code

```bash
claude mcp add storysmith --scope user \
  -e TASKMANAGER_DB=/path/to/tasks.db \
  -e TASKMANAGER_ATTACH_DIRS=/home/you/Pictures:/home/you/Videos \
  -- /path/to/storysmith/target/release/storysmith mcp
```

Check the result with `claude mcp get storysmith`. To change an existing entry, run `claude mcp remove storysmith --scope user` first, or edit `mcpServers` in `~/.claude.json`.

### Claude desktop app (chat)

Open **Settings → Developer → Edit Config** (`claude_desktop_config.json`) and add:

```json
{
  "mcpServers": {
    "storysmith": {
      "command": "/path/to/storysmith/target/release/storysmith",
      "args": ["mcp"],
      "env": {
        "TASKMANAGER_DB": "/path/to/tasks.db",
        "TASKMANAGER_ATTACH_DIRS": "/home/you/Pictures:/home/you/Videos"
      }
    }
  }
}
```

### Antigravity

Add the same `mcpServers` entry as above to `~/.gemini/config/mcp_config.json`. In the IDE you can open the file from the agent panel: **… → MCP Servers → Manage MCP Servers → View raw config**.

### Codex and the ChatGPT desktop app

The ChatGPT desktop app, Codex CLI and the Codex IDE extension share `~/.codex/config.toml`:

```toml
[mcp_servers.storysmith]
command = "/path/to/storysmith/target/release/storysmith"
args = ["mcp"]

[mcp_servers.storysmith.env]
TASKMANAGER_DB = "/path/to/tasks.db"
TASKMANAGER_ATTACH_DIRS = "/home/you/Pictures:/home/you/Videos"
```

Or with the Codex CLI:

```bash
codex mcp add storysmith \
  --env TASKMANAGER_DB=/path/to/tasks.db \
  --env TASKMANAGER_ATTACH_DIRS=/home/you/Pictures:/home/you/Videos \
  -- /path/to/storysmith/target/release/storysmith mcp
```

In the ChatGPT desktop app you can also use **Settings → MCP servers → Add server**, choose **STDIO** and enter the values from the table above.

### Start script

Instead of the binary, a client can run `/path/to/storysmith/start_mcp_server.sh` with no arguments. It rebuilds the binary when the sources change, and takes the same environment variables.

> **Note:** `stdout` is strictly reserved for JSON-RPC 2.0 messages. Startup info (database path, attachment directories) and request/response logs are written to `stderr`.

## MCP Tools Reference

All task IDs (`id`) accept either a numeric integer (e.g. `22`) or a prefixed key (e.g. `"TASK-22"`, case-insensitive). Project references (`project`, `id_or_name`) accept either a numeric ID or a project name (case-insensitive).

### Projects

| Tool | Parameters | Description |
| --- | --- | --- |
| `create_project` | `name` *(string, required)* | Create a new project (case-insensitive unique name). |
| `list_projects` | *(none)* | List all projects sorted alphabetically. |
| `delete_project` | `id_or_name` *(string \| integer, required)* | Delete an empty project. Fails if tasks still belong to it. |

### Tasks

| Tool | Parameters | Description |
| --- | --- | --- |
| `create_task` | `title` *(string, required)*<br>`author?` *(string)*<br>`description?` *(string)*<br>`type?` *(`BUG` \| `TASK`)*<br>`severity?` *(`LOW` \| `MED` \| `HIGH` \| `SHOWSTOPPER`)*<br>`project?` *(string \| integer)*<br>`attachments?` *(string[])* | Create a task. Defaults to project `"General"`, type `TASK` and severity `MED`; passing a missing project name auto-creates it. `attachments` takes local file paths inside the [allowed directories](#security-notes). |
| `list_tasks` | `completed?` *(boolean)*<br>`project?` *(string \| integer)*<br>`search?` *(string)* | List tasks ordered open-first (priority order set in the Web UI; unprioritized ones first, `created_at DESC`), then completed (`completed_at DESC`). Includes `attachments` and `comments`. `search` is case-insensitive and matches titles, descriptions, creators and comments (body and author); a task number or key (`42`, `TASK-42`) also finds that task. |
| `get_task` | `id` *(string \| integer, required)* | Fetch a single task with its metadata, `attachments`, and `comments`. |
| `update_task` | `id` *(string \| integer, required)*<br>`title?` *(string)*<br>`description?` *(string)*<br>`type?` *(`BUG` \| `TASK`)*<br>`severity?` *(`LOW` \| `MED` \| `HIGH` \| `SHOWSTOPPER`)*<br>`completed?` *(boolean)*<br>`project?` *(string \| integer)*<br>`attachments?` *(string[])* | Update fields, mark completed (sets `completed_at`), move between projects, or attach additional files. Setting `completed: false` on a completed task fails; use `reopen_task`. |
| `reopen_task` | `id` *(string \| integer, required)*<br>`comment` *(string, required)*<br>`author?` *(string)* | Reopen a completed task (clears `completed_at`) and add the reason to its comment thread. Fails without a comment. |
| `delete_task` | `id` *(string \| integer, required)* | Delete a task and cascade-delete its comments and attachments. |

### Comments & Attachments

| Tool | Parameters | Description |
| --- | --- | --- |
| `add_comment` | `id` *(string \| integer, required)*<br>`body` *(string, required)*<br>`author?` *(string)*<br>`attachments?` *(string[])* | Append a Markdown comment or handover note to a task thread, optionally attaching local files. |
| `get_attachment` | `attachment_id` *(integer, required)*<br>`max_width?` *(integer)* | Read a task or comment attachment. PNG, JPEG, GIF and WebP are returned as images (`max_width` scales them down to save tokens), text files as text, and other files as base64 data with their MIME type. |
| `add_attachment` | `attachments` *(string[], required)*<br>`id?` *(string \| integer)*<br>`comment_id?` *(integer)* | Attach local files to an existing task or comment; give exactly one of `id` or `comment_id`. |
| `delete_comment` | `comment_id` *(integer, required)* | Delete a comment and cascade-delete its attachments. |
| `delete_attachment` | `attachment_id` *(integer, required)* | Delete a task or comment attachment by ID. |

Every task also reports its `type`, `severity` and `created_by` (the `author` given to `create_task`, empty if none).

Tasks report `created_via_api` and `edited_via_api` (the latest edit), and comments report `via_api`. They are set for everything written through MCP and shown as a green **API** badge in the Web UI.

## REST API (Web UI Mode)

### UI & Sync
- `GET /` — embedded single-page Web UI (includes an **Instructions** quick-reference modal).
- `GET /api/revision` — returns `{ "revision": <n> }`, incremented by SQLite triggers on every mutation.

### Projects
- `GET /api/projects` — list all projects.
- `POST /api/projects` — create a project (`{ "name": "..." }`).
- `DELETE /api/projects/{id}` — delete an empty project by ID or name.

### Tasks
- `GET /api/tasks?completed=true|false&project=<id_or_name>` — list tasks with optional filters.
- `POST /api/tasks` — create a task (`{ "title": "...", "author?": "...", "description?": "...", "type?": "BUG", "severity?": "HIGH", "project?": "...", "project_id?": 1 }`).
- `GET /api/tasks/{id}` — get a single task (with `attachments` and `comments`).
- `PUT /api/tasks/{id}` / `PATCH /api/tasks/{id}` — update a task (`completed: false` on a completed task returns `409`; use the reopen endpoint).
- `POST /api/tasks/{id}/reopen` — reopen a completed task (`{ "comment": "...", "author?": "..." }`); `comment` is required.
- `POST /api/tasks/reorder` — set the priority order of open tasks (`{ "ids": [3, 1, 2] }`); the listed tasks trade places among themselves, others stay put.
- `DELETE /api/tasks/{id}` — delete a task (cascades comments and attachments).

### Comments
- `GET /api/tasks/{id}/comments` — list comments for a task.
- `POST /api/tasks/{id}/comments` — add a comment (`{ "author?": "...", "body": "..." }`).
- `DELETE /api/comments/{id}` — delete a comment (cascades its attachments).

### Attachments
- `POST /api/tasks/{id}/attachments?filename=<name>` — upload raw binary body (max 25 MB) to a task.
- `POST /api/comments/{id}/attachments?filename=<name>` — upload raw binary body (max 25 MB) to a comment.
- `GET /api/attachments/{id}` — serve attachment with `Content-Type`, `X-Content-Type-Options: nosniff`, `Content-Security-Policy`, and `Content-Disposition` (`inline` for safe media/text/PDF, `attachment` for HTML/SVG/XML/other types).
- `DELETE /api/attachments/{id}` — delete an attachment.

## Security Notes

- MCP tools attach only regular files, at most 25 MB each, inside the directories set with `--attach-dir` / `TASKMANAGER_ATTACH_DIRS`. Symlinks and `..` are resolved before the check, and hidden files and directories below an allowed directory are refused (list a hidden directory itself to allow it). Use absolute paths without `~`. One refused file fails the whole call without changing anything. These limits apply to attaching only: `get_attachment` returns any stored attachment, including files uploaded in the Web UI, to the connected agent.
- The Web UI binds strictly to `127.0.0.1` (localhost only) and validates `Host`, `Origin` (when present), and `Sec-Fetch-Site` (on `/api/*`) headers against the bound loopback address and port to mitigate DNS rebinding and cross-site browser requests.
- Uploaded filenames are sanitized to strip path separators, quotes, and control characters.
- Task descriptions and comments are rendered via a pure DOM-node Markdown parser with no `innerHTML`, ensuring raw HTML/scripts are always displayed as literal text and link schemes are restricted to `https://`, `http://`, `mailto:`, and relative `/` paths.
- Attachment downloads include `X-Content-Type-Options: nosniff` and a strict `Content-Security-Policy` (`default-src 'none'; sandbox`, or `default-src 'none'` for PDFs). Only safe media, plain text, and PDFs are served `inline`; active or unknown types (including HTML, SVG, and XML) are forced to `Content-Disposition: attachment` to prevent Stored XSS.

## Author

Designed by Erno Pakarinen, implemented by Claude, Antigravity and Codex. Comments: mailto: codesmith.moonlite (at) gmail.com
