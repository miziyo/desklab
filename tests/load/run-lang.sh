#!/usr/bin/env bash
# Item 4-62 stage 4: the screen in English or Korean (browser test). Isolated fake agent.
# Prerequisites: cargo build, Node, curl, puppeteer-core in ~/.labdesk/tools/hyperframes.
# Usage from the repository: bash tests/load/run-lang.sh [port]
set -euo pipefail
repo=$(cd "$(dirname "$0")/../.." && pwd)
suffix=
if [[ -f "$repo/target/debug/labdesk.exe" ]]; then suffix=.exe; fi
root=$(mktemp -d "$repo/target/lang.XXXXXX")
pid=
own() { jobs -rp | grep -qx "$1"; }
cleanup() {
  if [[ -n "$pid" ]] && own "$pid"; then kill "$pid" 2>/dev/null || true; wait "$pid" 2>/dev/null || true; fi
  printf 'Test artifacts: %s\n' "$root"
}
trap cleanup EXIT
mkdir -p "$root/bin" "$root/project" "$root/data" "$root/tools" "$root/harness"
cp "$repo/target/debug/fake-acp-agent$suffix" "$root/bin/omp$suffix"
export FAKE_ACP_MODELS=fake/a,fake/b LABDESK_TOOLS="$root/tools" LABDESK_HARNESS_TEST="$root/harness"
port=${1:-18845}
base="http://127.0.0.1:$port"
token=lang-isolated-test-token-2026
"$repo/target/debug/labdesk$suffix" --port "$port" --project "$root/project" \
  --data-dir "$root/data" --agent "$root/bin/omp$suffix" --model fake/a \
  --no-tailscale-auth --token "$token" >"$root/server.log" 2>&1 &
pid=$!
for ((i=0; i<100; i++)); do
  if ! own "$pid"; then cat "$root/server.log"; exit 1; fi
  if curl --max-time 1 -fsS -o /dev/null -H "Cookie: labdesk_token=$token" "$base/"; then break; fi
  sleep 0.1
done
status=0
node "$repo/tests/load/ui-lang.mjs" "$base" "$token" || status=1
if grep -q '"lang":"ko"' "$root/data/settings.json"; then echo 'ok   the choice is saved in settings.json'; else echo "FAIL settings.json: $(cat "$root/data/settings.json")"; status=1; fi
exit $status
