#!/usr/bin/env bash
# Thread 2026-12-17 (simulation harness): solver logs, KPI limits, physics gate, run records.
# Prerequisites: cargo build --offline, Node with WebSocket support, curl, bash (e.g. Git Bash).
# Usage from the repository: bash tests/load/run-simrun.sh [port]
set -euo pipefail
repo=$(cd "$(dirname "$0")/../.." && pwd)
suffix=
if [[ -f "$repo/target/debug/labdesk.exe" ]]; then suffix=.exe; fi
root=$(mktemp -d "$repo/target/simrun.XXXXXX")
pid=
own() { jobs -rp | grep -qx "$1"; }
cleanup() {
  # Only this shell's own running job: on Git Bash a bare number can name another Windows process.
  if [[ -n "$pid" ]] && own "$pid"; then kill "$pid" 2>/dev/null || true; wait "$pid" 2>/dev/null || true; fi
  # Keep the isolated data and log for reviewer inspection, including after a failure.
  printf 'Test artifacts: %s\n' "$root"
}
trap cleanup EXIT
mkdir -p "$root/bin" "$root/project" "$root/data"
# The file name makes labdesk use the OMP attach path and the OMP label.
cp "$repo/target/debug/fake-acp-agent$suffix" "$root/bin/omp$suffix"
export FAKE_ACP_MODELS=anthropic/claude-sonnet-5-5,anthropic/claude-opus-5-5
export FAKE_ACP_CHUNKS=2 FAKE_ACP_CHUNK_MS=5 FAKE_ACP_USED_STEP=100000
port=${1:-18839}
base="http://127.0.0.1:$port"
token=simrun-isolated-test-token-2026
"$repo/target/debug/labdesk$suffix" --port "$port" --project "$root/project" \
  --data-dir "$root/data" --agent "$root/bin/omp$suffix" --model anthropic/claude-sonnet-5-5 \
  --no-tailscale-auth --token "$token" >"$root/server.log" 2>&1 &
pid=$!
ready=
for ((i=0; i<100; i++)); do
  if ! own "$pid"; then cat "$root/server.log"; exit 1; fi
  if curl --max-time 1 -fsS -o /dev/null -H "Cookie: labdesk_token=$token" "$base/"; then ready=1; break; fi
  sleep 0.1
done
if [[ -z "$ready" ]]; then cat "$root/server.log"; exit 1; fi
node "$repo/tests/load/m4-simrun.mjs" "$base" "$token" "$root/project"
