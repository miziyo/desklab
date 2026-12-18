#!/usr/bin/env bash
# Builds the public "desk lab" source tree from this repository (plan 4-62 step 7).
#
#   scripts/public-tree.sh OUT_DIR [--denylist FILE] [--commit]
#
# 1. Copies the files git tracks (the committed state of HEAD, not the working tree), minus the
#    private parts listed in EXCLUDE.
# 2. Drops the Open-Science importer crate from the workspace and refreshes Cargo.lock.
# 3. Writes THIRD_PARTY_NOTICES.md for the public crate set.
# 4. Checks every file for personal information and stops on any hit:
#    - general patterns (this script, public): e-mail addresses, *.ts.net names, Tailscale
#      100.64.0.0/10 addresses, home folders with a user name;
#    - your own list (local only, never in the public tree): one string per line, case-insensitive,
#      `#` starts a comment. Default ~/.labdesk/public-denylist.txt. Put your real name, private
#      e-mail, PC name, Tailscale names and folder names there.
# 5. With --commit: a new git repository in OUT_DIR with one commit. The author comes from
#    PUBLIC_GIT_NAME (default "copley") and PUBLIC_GIT_EMAIL (required: use your GitHub noreply
#    address). The settings go only into that repository's .git/config.
#
# It never creates a GitHub repository and never pushes: publishing is a separate step (plan
# 4-62 step 9, only after the user's "yes").
set -euo pipefail

ROOT=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
OUT=""; DENYLIST="$HOME/.labdesk/public-denylist.txt"; COMMIT=0
while [[ $# -gt 0 ]]; do
  case "$1" in
    --denylist) DENYLIST=$2; shift 2 ;;
    --commit) COMMIT=1; shift ;;
    -h|--help) sed -n '2,22p' "$0"; exit 0 ;;
    -*) echo "unknown option $1" >&2; exit 2 ;;
    *) OUT=$1; shift ;;
  esac
done
[[ -n $OUT ]] || { echo "usage: $0 OUT_DIR [--denylist FILE] [--commit]" >&2; exit 2; }
if [[ -e $OUT && -n $(ls -A "$OUT" 2>/dev/null) ]]; then
  echo "$OUT is not empty; give a new folder" >&2; exit 2
fi

# Private parts. notes: the Korean plan and handoff (paths, decisions, quotes). tools/uxtest: real
# session ids. import-open-science: reads another app's private session files. AGENTS.md: the
# private worker/reviewer workflow.
EXCLUDE='^(notes/|tools/uxtest/|crates/import-open-science/|crates/server/src/bin/labdesk-import\.rs$|AGENTS\.md$)'

mkdir -p "$OUT"
OUT=$(cd "$OUT" && pwd)
cd "$ROOT"
git ls-files -z | grep -zvE "$EXCLUDE" | xargs -0 git archive --format=tar HEAD -- | tar -x -C "$OUT"
echo "copied $(cd "$OUT" && find . -type f | wc -l) files"

# 2. Workspace without the importer.
cd "$OUT"
sed -i -e 's/, *"crates\/import-open-science"//' Cargo.toml
sed -i -e '/^labdesk-import-open-science *=/d' crates/server/Cargo.toml
if grep -rq 'import.open.science\|import_open_science' Cargo.toml crates/*/Cargo.toml crates/*/src; then
  echo "the importer is still referenced:" >&2
  grep -rn 'import.open.science\|import_open_science' Cargo.toml crates/*/Cargo.toml crates/*/src >&2
  exit 1
fi
# The workflows build and pack labdesk-import too.
sed -i -e 's/ --bin labdesk-import//' -e 's/ labdesk-claude labdesk-import;/ labdesk-claude;/' .github/workflows/*.yml
if grep -n 'labdesk-import' .github/workflows/*.yml >&2; then echo "the workflows still build labdesk-import" >&2; exit 1; fi
cargo metadata --format-version 1 --quiet > /dev/null   # rewrites Cargo.lock without the crate

# 3. Notices for exactly this crate set.
python3 scripts/third-party-notices.py "$OUT/THIRD_PARTY_NOTICES.md"

# 4. Personal information.
hits=$(mktemp)
# Made-up names the tests use on purpose, and addresses inside bundled license files.
allow='(@example\.(com|org|invalid)|example\.ts\.net|tail12?34?\.ts\.net|noreply@anthropic\.com|@oikoi\.com|Users[\\/]+(me|name|이름)[\\/]|/home/(user|me)/|hunter2pass@db\.local|\.ts\.net"\)|ends_with\("\.ts\.net"\)|\(PC 이름\)\.ts\.net|<this PC>\.ts\.net|a \.ts\.net)'
# This script itself is skipped: it holds the patterns.
grep -rnIE --exclude-dir=.git --exclude=THIRD_PARTY_NOTICES.md --exclude=public-tree.sh \
  -e '[A-Za-z0-9._%+-]+@[A-Za-z0-9-]+(\.[A-Za-z0-9-]+)*\.[A-Za-z]{2,}' \
  -e '[A-Za-z0-9-]+\.ts\.net' \
  -e '(^|[^0-9.])100\.(6[4-9]|[7-9][0-9]|1[01][0-9]|12[0-7])\.[0-9]{1,3}\.[0-9]{1,3}' \
  -e '[A-Za-z]:\\+Users\\+[A-Za-z0-9._-]+' -e '/(home|Users)/[a-z][a-z0-9._-]+/' . \
  | grep -vE "$allow" >> "$hits" || true
if [[ -f $DENYLIST ]]; then
  while IFS= read -r word; do
    word=${word%%#*}; word=$(echo "$word" | xargs)
    [[ -n $word ]] || continue
    grep -rnIiF --exclude-dir=.git -e "$word" . >> "$hits" || true
    # File names too.
    find . -path ./.git -prune -o -iname "*$word*" -print >> "$hits"
  done < "$DENYLIST"
  echo "checked your list ($DENYLIST, $(grep -cvE '^\s*(#|$)' "$DENYLIST") entries)"
else
  echo "warning: no personal list at $DENYLIST; only the general patterns were checked" >&2
fi
if [[ -s $hits ]]; then
  echo "personal information found (fix the source or the allow list, then run again):" >&2
  cut -c1-200 "$hits" >&2
  rm -f "$hits"; exit 1
fi
rm -f "$hits"
echo "personal information check: clean"

# 5. A new history with the public author only.
if [[ $COMMIT == 1 ]]; then
  : "${PUBLIC_GIT_EMAIL:?set PUBLIC_GIT_EMAIL to your GitHub noreply address}"
  git init -q -b main
  git config user.name "${PUBLIC_GIT_NAME:-copley}"
  git config user.email "$PUBLIC_GIT_EMAIL"
  git add -A
  git commit -q -m "desk lab preview"
  echo "committed $(git rev-parse --short HEAD) as $(git config user.name) <$(git config user.email)>"
fi
echo "public tree: $OUT"
