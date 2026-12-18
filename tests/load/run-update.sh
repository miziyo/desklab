#!/usr/bin/env bash
# Item 4-62 stage 6: labdesk's own update from a (fake) GitHub release, under the supervisor.
# A copy of the debug labdesk runs from a test folder; the release zip carries the same program
# with a marker added, so the swap can be seen. Never touches the installed app or GitHub.
# Prerequisites: cargo build, Node, curl, python3, bash. The browser part needs puppeteer-core in
# ~/.labdesk/tools/hyperframes (as ui-setup.mjs).
# Usage from the repository: bash tests/load/run-update.sh [port]
set -euo pipefail
repo=$(cd "$(dirname "$0")/../.." && pwd)
suffix=
if [[ -f "$repo/target/debug/labdesk.exe" ]]; then suffix=.exe; fi
root=$(mktemp -d "$repo/target/update.XXXXXX")
pids=()
own() { jobs -rp | grep -qx "$1"; }
cleanup() {
  touch "$root/data/watchdog.stop" 2>/dev/null || true
  for p in "${pids[@]}"; do if own "$p"; then kill "$p" 2>/dev/null || true; wait "$p" 2>/dev/null || true; fi; done
  # The server the supervisor started (only this test's own program, by its path).
  if [[ -n "$suffix" ]]; then
    # Windows: every program that runs from this test's own folder (also one renamed to .old).
    UPDATE_TEST_ROOT=$(cygpath -w "$root") powershell -NoProfile -Command \
      'Get-Process | Where-Object { $_.Path -and $_.Path.StartsWith($env:UPDATE_TEST_ROOT + "\", [StringComparison]::OrdinalIgnoreCase) } | Stop-Process -Force' || true
  else
    pkill -f "$root/bin/labdesk" 2>/dev/null || true
  fi
  printf 'Test artifacts: %s\n' "$root"
}
trap cleanup EXIT
mkdir -p "$root/bin" "$root/projects" "$root/data" "$root/gh/assets" "$root/agent"
cp "$repo/target/debug/labdesk$suffix" "$root/bin/labdesk$suffix"
cp "$repo/target/debug/fake-acp-agent$suffix" "$root/agent/omp$suffix"
port=${1:-18851}
ghport=$((port + 1))
base="http://127.0.0.1:$port"
token=update-isolated-test-token-2026
asset=$(python3 -c "import platform,sys;o={'win32':'windows','darwin':'macos'}.get(sys.platform,'linux');a={'amd64':'x86_64','x86_64':'x86_64','arm64':'aarch64','aarch64':'aarch64'}[platform.machine().lower()];print(f'labdesk-{o}-{a}.zip')" | tr -d '\r')
# The running labdesk says it is 0.0.9; the release's program (this build) says 0.1.0.
# The release: the same program plus a marker at its end (still runs), and its hash list.
python3 - "$root/bin/labdesk$suffix" "$root/gh/assets/$asset" "labdesk$suffix" <<'PY'
import sys, zipfile, hashlib, os
src, out, name = sys.argv[1:]
data = open(src, 'rb').read() + b'\nlabdesk-update-test-marker\n'
info = zipfile.ZipInfo(name); info.external_attr = 0o755 << 16; info.compress_type = zipfile.ZIP_DEFLATED
with zipfile.ZipFile(out, 'w') as z:
    z.writestr(info, data)
    z.writestr('README.md', 'not a program')
PY
( cd "$root/gh/assets" && sha256sum "$asset" | sed 's/^\(.\{64\}\)/0000000000000000000000000000000000000000000000000000000000000000/' > SHA256SUMS.txt )
echo v0.2.0 > "$root/gh/tag"
node "$repo/tests/load/fake-github.mjs" "$ghport" "$root/gh" & pids+=($!)
if [[ -n "$suffix" ]]; then
  # The form scripts/install-windows.ps1 and setup.rs write.
  w() { cygpath -w "$1"; }
  printf '@echo off\r\n"%s" --port %s --project "%s" --data-dir "%s" --agent "%s" --model fake/a --token %s > "%s" 2>&1\r\n' \
    "$(w "$root/bin/labdesk.exe")" "$port" "$(w "$root/projects")" "$(w "$root/data")" "$(w "$root/agent/omp.exe")" "$token" "$(w "$root/data/server.log")" > "$root/data/start.cmd"
fi
cat > "$root/data/start.sh" <<SH
#!/bin/sh
exec '$root/bin/labdesk$suffix' --port $port --project '$root/projects' --data-dir '$root/data' --agent '$root/agent/omp$suffix' --model fake/a --token $token > '$root/data/server.log' 2>&1
SH
export FAKE_ACP_MODELS=fake/a,fake/b
export LABDESK_UPDATE_TEST_REPO=example/desklab LABDESK_UPDATE_TEST_API="http://127.0.0.1:$ghport" LABDESK_UPDATE_TEST_VERSION=0.0.9
# DIRECT=1: no supervisor (a double-clicked labdesk): the update starts the new program itself.
if [[ -n "${DIRECT:-}" ]]; then
  sh "$root/data/start.sh" & pids+=($!)
else
  "$root/bin/labdesk$suffix" --supervise "$root/data" & pids+=($!)
fi
for ((i=0; i<150; i++)); do
  if curl --max-time 1 -fsS -o /dev/null -H "Cookie: labdesk_token=$token" "$base/"; then break; fi
  sleep 0.2
done
node "$repo/tests/load/ui-update.mjs" "$base" "$token" "$root" "$asset" "labdesk$suffix"
