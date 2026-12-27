#!/bin/bash
# p5.js Skill — Local Development Server
# Serves the current directory over HTTP for loading local assets (fonts, images)
#
# Usage:
#   bash scripts/serve.sh [port] [directory]
#
# Examples:
#   bash scripts/serve.sh                    # serve CWD on port 8080
#   bash scripts/serve.sh 3000               # serve CWD on port 3000
#   bash scripts/serve.sh 8080 ./my-project  # serve specific directory

PORT="${1:-8080}"
DIR="${2:-.}"

case "$PORT" in
  ''|0*|*[!0-9]*|??????*)
    echo "Error: invalid port '$PORT' (expected 1-65535)" >&2
    exit 1
    ;;
esac
if [ "$PORT" -lt 1 ] || [ "$PORT" -gt 65535 ]; then
  echo "Error: invalid port '$PORT' (expected 1-65535)" >&2
  exit 1
fi
if command -v python3 >/dev/null 2>&1; then
  SERVER=(python3 -m http.server "$PORT" --bind 127.0.0.1)
elif command -v npx >/dev/null 2>&1; then
  SERVER=(npx serve --listen "tcp://127.0.0.1:$PORT")
else
  echo "Error: need python3 or npx (Node.js) for the local server" >&2
  exit 1
fi
ABS_DIR="$(CDPATH= cd -- "$DIR" && pwd)" || {
  echo "Error: directory not accessible: $DIR" >&2
  exit 1
}

echo "=== p5.js Dev Server ==="
echo "Serving: $ABS_DIR"
echo "URL:     http://127.0.0.1:$PORT"
echo "Press Ctrl+C to stop"
echo ""

CDPATH= cd -- "$ABS_DIR" || exit 1
exec "${SERVER[@]}"
