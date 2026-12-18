#!/usr/bin/env bash
# Item 4-62 stage 2: start labdesk on a new, empty home folder (--data-dir) with the night runs
# forced and a fake Drive that has a research folder, then check that nothing shows or runs.
# Reviewer-only, isolated fake agent. Never uses the installed app or its data.
# Prerequisites: cargo build --offline, Node with WebSocket support, curl, bash (e.g. Git Bash).
# The browser part needs puppeteer-core in ~/.labdesk/tools/hyperframes (as ui-switch.mjs);
# NO_UI=1 skips it.
# Usage from the repository: bash tests/load/run-freshhome.sh [port]
set -euo pipefail
repo=$(cd "$(dirname "$0")/../.." && pwd)
suffix=
if [[ -f "$repo/target/debug/labdesk.exe" ]]; then suffix=.exe; fi
root=$(mktemp -d "$repo/target/freshhome.XXXXXX")
pid=
own() { jobs -rp | grep -qx "$1"; }
cleanup() {
  # Only this shell's own running job: on Git Bash a bare number can name another Windows process.
  if [[ -n "$pid" ]] && own "$pid"; then kill "$pid" 2>/dev/null || true; wait "$pid" 2>/dev/null || true; fi
  printf 'Test artifacts: %s\n' "$root"
}
trap cleanup EXIT
mkdir -p "$root/bin" "$root/project" "$root/data" "$root/tools" "$root/logs" "$root/harness" "$root/drive/연구"
echo pdf > "$root/drive/연구/a.pdf"
echo pdf > "$root/drive/research note.pdf"
cp "$repo/target/debug/fake-acp-agent$suffix" "$root/bin/omp$suffix"
export FAKE_ACP_MODELS=fake/a,fake/b
# Night runs at the first check, on the fake Drive. No film tools, no other harness.
export LABDESK_DRIVE_TICK_NOW=1 LABDESK_DRIVE_TEST="$root/drive" LABDESK_TOOLS="$root/tools" LABDESK_HARNESS_TEST="$root/harness"
# Any night question the fake agent gets is written here (there must be none).
export FAKE_TIDY_LOG="$root/logs/drive-tidy.txt" FAKE_INGEST_LOG="$root/logs/ingest.txt" FAKE_CHECK_LOG="$root/logs/check.txt" FAKE_TIDYW_LOG="$root/logs/wiki-tidy.txt"
port=${1:-18839}
base="http://127.0.0.1:$port"
token=freshhome-isolated-test-token-2026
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
status=0
if [[ -z "${NO_UI:-}" ]]; then node "$repo/tests/load/ui-freshhome.mjs" "$base" "$token" || status=1; fi
node "$repo/tests/load/m4-freshhome.mjs" "$base" "$token" "$root/data" "$root/drive" "$root/logs" || status=1
# An empty --data-dir value is refused before anything starts.
if "$repo/target/debug/labdesk$suffix" --port $((port + 1)) --project "$root/project" --data-dir "" \
  --no-tailscale-auth --token "$token" >"$root/empty.log" 2>&1; then
  echo 'FAIL an empty --data-dir started the server'; status=1
elif grep -q 'needs a folder' "$root/empty.log"; then
  echo 'ok   an empty --data-dir is refused'
else
  echo "FAIL an empty --data-dir: $(cat "$root/empty.log")"; status=1
fi
exit $status
