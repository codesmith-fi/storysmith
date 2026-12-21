#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
BIN="$SCRIPT_DIR/target/release/storysmith"
DB_PATH="${TASKMANAGER_DB:-$HOME/.local/share/taskmanager/tasks.db}"

# Build release binary if missing or older than sources.
# Redirect all cargo output to stderr to keep MCP stdout strictly clean.
needs_build=0
if [[ ! -x "$BIN" ]]; then
  needs_build=1
elif find "$SCRIPT_DIR/src" "$SCRIPT_DIR/Cargo.toml" "$SCRIPT_DIR/Cargo.lock" -type f -newer "$BIN" -print -quit 2>/dev/null | grep -q .; then
  needs_build=1
fi

if [[ "$needs_build" -eq 1 ]]; then
  echo "storysmith: building release binary..." >&2
  cargo build --release --manifest-path "$SCRIPT_DIR/Cargo.toml" >&2
fi

# Database migrations run automatically on startup via PRAGMA user_version.
exec "$BIN" --db "$DB_PATH" mcp "$@"
