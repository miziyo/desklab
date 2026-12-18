#!/usr/bin/env bash
# Reviewer-only isolated OMP fake. Never uses the installed app or its data.
# Prerequisites: cargo build --offline, Node with WebSocket support, curl, bash.
# Usage: bash tests/load/run-fixloop.sh [port]
set -euo pipefail
repo=$(cd "$(dirname "$0")/../.." && pwd)
suffix=
if [[ -f "$repo/target/debug/labdesk.exe" ]]; then suffix=.exe; fi
root=$(mktemp -d "$repo/target/fixloop.XXXXXX")
pid=
own() { jobs -rp | grep -qx "$1"; }
cleanup() {
  # Only this shell's own running job: on Git Bash a bare number can name another Windows process.
  if [[ -n "$pid" ]] && own "$pid"; then kill "$pid" 2>/dev/null || true; wait "$pid" 2>/dev/null || true; fi
  printf 'Test artifacts: %s\n' "$root"
}
trap cleanup EXIT
mkdir -p "$root/bin" "$root/project" "$root/data"
cp "$repo/target/debug/fake-acp-agent$suffix" "$root/bin/omp$suffix"
export FAKE_ACP_MODELS=fake/a,fake/b
export FAKE_ACP_CHUNKS=6 FAKE_ACP_CHUNK_MS=20 FAKE_ACP_USED_STEP=500
port=${1:-18838}
base="http://127.0.0.1:$port"
token=fixloop-isolated-test-token
"$repo/target/debug/labdesk$suffix" --port "$port" --project "$root/project" \
  --data-dir "$root/data" --agent "$root/bin/omp$suffix" --model fake/a \
  --no-tailscale-auth --token "$token" >"$root/server.log" 2>&1 &
pid=$!
ready=
for ((i=0; i<100; i++)); do
  if ! own "$pid"; then cat "$root/server.log"; exit 1; fi
  if curl --max-time 1 -fsS -o /dev/null -H "Cookie: labdesk_token=$token" "$base/"; then ready=1; break; fi
  sleep 0.1
done
if [[ -z "$ready" ]]; then cat "$root/server.log"; exit 1; fi
node "$repo/tests/load/m4-fixloop.mjs" "$base" "$token"
