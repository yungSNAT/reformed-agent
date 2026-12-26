#!/usr/bin/env bash
# Verify every Anneal proof unit under verify/anneal/ and assert that every
# Receipt v3 matches its declared scope kind with zero taint.
set -euo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
VERIFY_DIR="$REPO_ROOT/verify/anneal"
ANNEAL_BIN="${CARGO_ANNEAL:-cargo-anneal}"
TMP_DIR="$(mktemp -d "${TMPDIR:-/tmp}/ra-anneal-run.XXXXXX")"
trap 'rm -rf "$TMP_DIR"' EXIT

if ! command -v "$ANNEAL_BIN" >/dev/null 2>&1; then
    echo "error: $ANNEAL_BIN not found in PATH" >&2
    exit 1
fi

shopt -s nullglob
UNITS=()
for req in "$VERIFY_DIR"/*/request.json; do
    UNITS+=("$(basename "$(dirname "$req")")")
done
shopt -u nullglob
if [[ "${#UNITS[@]}" -eq 0 ]]; then
    echo "error: no proof units (*/request.json) under $VERIFY_DIR" >&2
    exit 1
fi

# Allowed ExecSeal sandboxes in Receipt v3 (comma-separated). Both Linux
# ExecSeal backends fail closed; unsandboxed ("none") is never accepted.
ALLOWED_SANDBOXES="${ANNEAL_EXPECTED_SANDBOX:-linux_bwrap,linux_landlock_seccomp}"
CACHE_ARGS=()
if [[ -n "${ANNEAL_OLEAN_CACHE_DIR:-}" ]]; then
    CACHE_ARGS=(--olean-cache-dir "$ANNEAL_OLEAN_CACHE_DIR")
fi

for unit in "${UNITS[@]}"; do
    req="$VERIFY_DIR/$unit/request.json"
    receipt="$TMP_DIR/$unit-receipt.json"
    echo "[anneal] verifying $unit ($req)"
    "$ANNEAL_BIN" verify \
        --request "$req" \
        --receipt-out "$receipt" \
        "${CACHE_ARGS[@]}"
    python3 - "$unit" "$req" "$receipt" "$ALLOWED_SANDBOXES" <<'PY'
import json
import sys

unit, req_path, path, allowed_raw = sys.argv[1], sys.argv[2], sys.argv[3], sys.argv[4]
known_sandboxes = {"linux_bwrap", "linux_landlock_seccomp"}
allowed = {s.strip() for s in allowed_raw.split(",") if s.strip()}
if not allowed or not allowed.issubset(known_sandboxes):
    sys.exit(f"FAIL: invalid allowed sandbox set {allowed_raw!r}")

with open(req_path, encoding="utf-8") as handle:
    request = json.load(handle)
scope_kind = (request.get("scope") or {}).get("kind") if isinstance(request, dict) else None
expected_status_map = {
    "crate": "crate_verified",
    "selected_unit": "selected_unit_verified",
}
if scope_kind not in expected_status_map:
    sys.exit(f"FAIL: {unit} unsupported scope.kind={scope_kind!r}")
expected_status = expected_status_map[scope_kind]

with open(path, encoding="utf-8") as handle:
    receipt = json.load(handle)
if not isinstance(receipt, dict):
    sys.exit(f"FAIL: {unit} receipt is not a JSON object")

schema_version = receipt.get("schema_version")
status = receipt.get("status")
taint = receipt.get("taint_reasons")
sandbox = receipt.get("elaboration_sandbox")
spec_warnings = receipt.get("spec_warnings")
excluded = receipt.get("excluded_items")
config = receipt.get("configuration")
if not isinstance(config, dict):
    sys.exit(f"FAIL: {unit} missing configuration object")
assumed_stubs = config.get("assumed_stubs")
audit = receipt.get("audit")
if not isinstance(audit, dict):
    sys.exit(f"FAIL: {unit} missing audit object")
sorry = audit.get("sorryDeclarations")
exact_type = audit.get("exactType")
replay = audit.get("replay")
kernels = audit.get("kernelsPassed")
replayed = audit.get("replayedDeclarations")
print(
    f"[anneal] {unit}: schema={schema_version} status={status} sandbox={sandbox} "
    f"taint={taint} kernels={kernels} replayed={replayed}"
)
if type(schema_version) is not int or schema_version != 3:
    sys.exit(f"FAIL: {unit} schema_version={schema_version!r}, expected 3")
if status != expected_status:
    sys.exit(f"FAIL: {unit} status={status!r}, expected {expected_status!r}")
if taint != []:
    sys.exit(f"FAIL: {unit} expected taint_reasons == [], got {taint!r}")
if spec_warnings != []:
    sys.exit(f"FAIL: {unit} expected spec_warnings == [], got {spec_warnings!r}")
if excluded is not None and excluded != []:
    sys.exit(f"FAIL: {unit} unexpected excluded_items={excluded!r}")
if assumed_stubs is not None and assumed_stubs != []:
    sys.exit(f"FAIL: {unit} unexpected assumed_stubs={assumed_stubs!r}")
if not isinstance(sandbox, str) or sandbox not in allowed:
    sys.exit(f"FAIL: {unit} elaboration_sandbox={sandbox!r}, expected one of {sorted(allowed)!r}")
if (
    sorry != []
    or exact_type is not True
    or replay is not True
    or not isinstance(kernels, list)
    or not kernels
    or not all(isinstance(k, str) and k.strip() for k in kernels)
    or type(replayed) is not int
    or replayed <= 0
):
    sys.exit(
        f"FAIL: {unit} incomplete audit (sorry={sorry!r}, exactType={exact_type!r}, "
        f"replay={replay!r}, kernelsPassed={kernels!r}, replayedDeclarations={replayed!r})"
    )
PY
done

echo "[anneal] all ${#UNITS[@]} units verified untainted."
