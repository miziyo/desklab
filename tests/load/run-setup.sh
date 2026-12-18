#!/usr/bin/env bash
# Item 4-62 stage 3: the setup screen on a new, empty home folder, with a fake Tailscale and a
# test logon folder, and the PC's own key (first access from the PC's browser).
# Reviewer-only, isolated fake agent. Never uses the installed app, its data or the real Tailscale.
# Prerequisites: cargo build, Node, curl, bash (e.g. Git Bash). The browser part needs
# puppeteer-core in ~/.labdesk/tools/hyperframes (as ui-switch.mjs); NO_UI=1 skips it.
# Usage from the repository: bash tests/load/run-setup.sh [port]
set -euo pipefail
repo=$(cd "$(dirname "$0")/../.." && pwd)
suffix=
if [[ -f "$repo/target/debug/labdesk.exe" ]]; then suffix=.exe; fi
root=$(mktemp -d "$repo/target/setup.XXXXXX")
pid=
own() { jobs -rp | grep -qx "$1"; }
cleanup() {
  # Only this shell's own running job: on Git Bash a bare number can name another Windows process.
  if [[ -n "$pid" ]] && own "$pid"; then kill "$pid" 2>/dev/null || true; wait "$pid" 2>/dev/null || true; fi
  printf 'Test artifacts: %s\n' "$root"
}
trap cleanup EXIT
mkdir -p "$root/bin" "$root/projects" "$root/data" "$root/tools" "$root/harness" "$root/tailscale" "$root/startup" "$root/other"
cp "$repo/target/debug/fake-acp-agent$suffix" "$root/bin/omp$suffix"
echo login > "$root/tailscale/state"
export FAKE_ACP_MODELS=fake/a,fake/b
export LABDESK_SETUP_TEST=1 LABDESK_TOOLS="$root/tools" LABDESK_HARNESS_TEST="$root/harness"
export LABDESK_TAILSCALE_TEST="$repo/tests/load/fake-tailscale.mjs" FAKE_TAILSCALE_DIR="$root/tailscale"
export LABDESK_STARTUP_TEST="$root/startup"
port=${1:-18841}
base="http://127.0.0.1:$port"
token=setup-isolated-test-token-2026
"$repo/target/debug/labdesk$suffix" --port "$port" --project "$root/projects" \
  --data-dir "$root/data" --agent "$root/bin/omp$suffix" --model fake/a \
  --token "$token" >"$root/server.log" 2>&1 &
pid=$!
ready=
for ((i=0; i<100; i++)); do
  if ! own "$pid"; then cat "$root/server.log"; exit 1; fi
  if curl --max-time 1 -fsS -o /dev/null -H "Cookie: labdesk_token=$token" "$base/"; then ready=1; break; fi
  sleep 0.1
done
if [[ -z "$ready" ]]; then cat "$root/server.log"; exit 1; fi
status=0
say() { if [[ "$1" == ok ]]; then echo "ok   $2"; else echo "FAIL $2"; status=1; fi; }
code() { curl --max-time 5 -s -o /dev/null -w '%{http_code}' "$@"; }

# The PC's own key.
key=$(cat "$root/data/local-key")
[[ ${#key} -ge 32 ]] && say ok "the data folder has a key (${#key} characters)" || say fail "key length ${#key}"
hdr=$(curl --max-time 5 -s -D - -o /dev/null "$base/?key=$key")
grep -qi '^set-cookie: labdesk_local=' <<<"$hdr" && grep -q ' 303\| 302\| 307' <<<"$hdr" && say ok "?key= sets the cookie and leaves the URL" || say fail "?key=: $hdr"
c=$(code -H "Cookie: labdesk_local=$key" "$base/"); [[ $c == 200 ]] && say ok "the key cookie opens the page ($c)" || say fail "key cookie: $c"
c=$(code -H "Cookie: labdesk_local=wrong$key" "$base/"); [[ $c == 401 ]] && say ok "a wrong key is refused ($c)" || say fail "wrong key: $c"
c=$(code -H "Cookie: labdesk_local=$key" -H "Tailscale-User-Login: someone@example.com" "$base/"); [[ $c == 401 ]] && say ok "the key does not work through tailscale serve ($c)" || say fail "key with Tailscale header: $c"
c=$(code -H "Cookie: labdesk_local=$key" -H "Host: pc.example.ts.net" "$base/"); [[ $c == 401 ]] && say ok "the key does not work for a .ts.net name ($c)" || say fail "key with ts.net host: $c"
hdr=$(curl --max-time 5 -s -D - -o /dev/null -H "Host: pc.example.ts.net" "$base/?key=$key")
! grep -qi '^set-cookie: labdesk_local=' <<<"$hdr" && say ok "?key= on a .ts.net name sets no cookie" || say fail "?key= on ts.net: $hdr"

if [[ -z "${NO_UI:-}" ]]; then
  node "$repo/tests/load/ui-setup.mjs" "$base" "$token" "$root" "$port" || status=1
fi
exit $status
