#!/usr/bin/env bash
# Run Stage 1 ast-grep checks:
#   1. Rule unit tests and snapshots (sgconfig.yml).
#   2. Full-repository error gate for stub/debug macros (no-ai-stubs.yml).
#   3. Diff-scoped checks on added/modified Rust lines when --base is given.
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
AST_GREP_BIN="${AST_GREP_BIN:-ast-grep}"
BASE_REF="${AI_LINT_BASE_REF:-}"

while [ "$#" -gt 0 ]; do
  case "$1" in
    --base)
      if [ "$#" -lt 2 ]; then
        echo "[ai-lints] --base requires a git ref" >&2
        exit 2
      fi
      BASE_REF="$2"
      shift 2
      ;;
    *)
      echo "[ai-lints] unknown argument: $1" >&2
      exit 2
      ;;
  esac
done

if ! command -v "$AST_GREP_BIN" >/dev/null 2>&1; then
  echo "[ai-lints] ast-grep binary not found: $AST_GREP_BIN" >&2
  exit 127
fi

PYTHON_BIN="${PYTHON_BIN:-}"
if [ -z "$PYTHON_BIN" ]; then
  if command -v python3 >/dev/null 2>&1; then
    PYTHON_BIN="python3"
  elif command -v python >/dev/null 2>&1; then
    PYTHON_BIN="python"
  else
    echo "[ai-lints] python3 not found" >&2
    exit 127
  fi
fi

cd "$ROOT_DIR"

echo "[ai-lints] running ast-grep rule tests..."
"$AST_GREP_BIN" test

echo "[ai-lints] scanning repository for stub/debug macros..."
"$AST_GREP_BIN" scan --rule .ast-grep/rules/no-ai-stubs.yml --error

if [ -z "$BASE_REF" ]; then
  echo "[ai-lints] no base ref supplied; skipped diff-scoped scan."
  exit 0
fi

if ! git rev-parse --verify --quiet "$BASE_REF" >/dev/null; then
  echo "[ai-lints] base ref not resolvable: $BASE_REF" >&2
  exit 1
fi

mapfile -d '' -t changed_rs < <(
  git diff --name-only --diff-filter=ACMR --no-renames -z "$BASE_REF" HEAD -- '*.rs'
)

if [ "${#changed_rs[@]}" -eq 0 ]; then
  echo "[ai-lints] no changed Rust files relative to $BASE_REF."
  exit 0
fi

tmp_dir="$(mktemp -d)"
trap 'rm -rf "$tmp_dir"' EXIT
scan_json="$tmp_dir/scan.jsonl"
scan_err="$tmp_dir/scan.err"
diff_txt="$tmp_dir/diff.patch"

git -c core.quotepath=false diff -U0 --no-renames "$BASE_REF" HEAD -- "${changed_rs[@]}" > "$diff_txt"

scan_rc=0
"$AST_GREP_BIN" scan --config sgconfig.yml --json=stream -- "${changed_rs[@]}" \
  > "$scan_json" 2> "$scan_err" || scan_rc=$?

if [ "$scan_rc" -ne 0 ] && [ "$scan_rc" -ne 1 ]; then
  cat "$scan_err" >&2
  echo "[ai-lints] ast-grep scan failed with exit $scan_rc" >&2
  exit "$scan_rc"
fi

"$PYTHON_BIN" - "$diff_txt" "$scan_json" <<'PY'
import json
import os
import re
import sys

diff_path, scan_path = sys.argv[1], sys.argv[2]
added_lines: dict[str, set[int]] = {}
current_file: str | None = None
hunk_re = re.compile(r"^@@ -\d+(?:,\d+)? \+(\d+)(?:,(\d+))? @@")

with open(diff_path, "r", encoding="utf-8", errors="replace") as fh:
    for line in fh:
        if line.startswith("+++ b/"):
            current_file = line[6:].strip().replace("\\", "/")
            added_lines.setdefault(current_file, set())
        elif line.startswith("@@ ") and current_file is not None:
            m = hunk_re.match(line)
            if not m:
                continue
            start = int(m.group(1))
            count = 1 if m.group(2) is None else int(m.group(2))
            if count > 0:
                added_lines[current_file].update(range(start, start + count))

gh_actions = os.environ.get("GITHUB_ACTIONS", "").lower() == "true"
errors = 0
warnings = 0

with open(scan_path, "r", encoding="utf-8", errors="replace") as fh:
    for raw in fh:
        raw = raw.strip()
        if not raw:
            continue
        item = json.loads(raw)
        rel = item["file"].replace("\\", "/").lstrip("./")
        lines = added_lines.get(rel)
        if not lines:
            continue
        start_line = item["range"]["start"]["line"] + 1
        end_line = item["range"]["end"]["line"] + 1
        if not any(start_line <= ln <= end_line for ln in lines):
            continue
        sev = str(item.get("severity", "warning")).lower()
        rule_id = item.get("ruleId", "unknown")
        msg = " ".join(str(item.get("message", "")).split())
        if sev == "error":
            errors += 1
        else:
            warnings += 1
        if gh_actions:
            def esc_prop(val: str) -> str:
                return val.replace("%", "%25").replace("\r", "%0D").replace("\n", "%0A").replace(":", "%3A").replace(",", "%2C")
            def esc_data(val: str) -> str:
                return val.replace("%", "%25").replace("\r", "%0D").replace("\n", "%0A")
            level = "error" if sev == "error" else "warning"
            print(f"::{level} file={esc_prop(rel)},line={start_line},title={esc_prop(rule_id)}::{esc_data(msg)}")
        else:
            print(f"{rel}:{start_line}: {sev}[{rule_id}]: {msg}")

print(f"[ai-lints] diff-scoped summary: errors={errors} warnings={warnings}")
sys.exit(1 if errors > 0 else 0)
PY
