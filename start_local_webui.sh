#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
BIN="$SCRIPT_DIR/target/release/storysmith"
DB_PATH="${TASKMANAGER_DB:-$HOME/.local/share/taskmanager/tasks.db}"
PORT="${PORT:-3030}"

# Build release binary if missing or older than sources.
needs_build=0
if [[ ! -x "$BIN" ]]; then
  needs_build=1
elif find "$SCRIPT_DIR/src" "$SCRIPT_DIR/Cargo.toml" "$SCRIPT_DIR/Cargo.lock" -type f -newer "$BIN" -print -quit 2>/dev/null | grep -q .; then
  needs_build=1
fi

if [[ "$needs_build" -eq 1 ]]; then
  echo "storysmith: building release binary..."
  cargo build --release --manifest-path "$SCRIPT_DIR/Cargo.toml"
fi

echo "storysmith: database=$DB_PATH (migrations run automatically on startup)"
exec "$BIN" --db "$DB_PATH" ui --port "$PORT" "$@"
