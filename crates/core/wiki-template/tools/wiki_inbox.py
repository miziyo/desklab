"""PC wiki inbox: list waiting event files, or mark one as applied.

Usage:
    python tools/wiki_inbox.py list
    python tools/wiki_inbox.py done <file name> <wiki commit>
The inbox folder: WIKI_INBOX (environment), else "inbox" in .wiki_local.json (labdesk writes it).
"""
from __future__ import annotations

import datetime as dt
import os
import shutil
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import wikilib as W  # noqa: E402


def main(argv: list[str]) -> int:
    where = os.environ.get("WIKI_INBOX") or W.local().get("inbox")
    if not where or not Path(where).is_dir():
        print("STOP no inbox folder (set it in labdesk: 설정 → 기억 → 연구 위키)")
        return 1
    INBOX = Path(where)
    DONE = INBOX / "processed"
    DONE.mkdir(parents=True, exist_ok=True)
    if not argv or argv[0] == "list":
        files = sorted(p for p in INBOX.glob("*.md"))
        for p in files:
            print(f"{p.name}\t{dt.datetime.fromtimestamp(p.stat().st_mtime):%Y-%m-%d %H:%M}")
        print(f"waiting {len(files)}")
        return 0
    if argv[0] == "done" and len(argv) == 3:
        src = INBOX / argv[1]
        if not src.is_file():
            print(f"STOP no such file: {src}")
            return 1
        dst = DONE / src.name
        if dst.exists():
            dst = DONE / f"{src.stem}_{dt.datetime.now():%H%M%S}{src.suffix}"
        shutil.move(str(src), str(dst))
        with open(DONE / "LOG.md", "a", encoding="utf-8", newline="\n") as f:
            f.write(f"{dt.datetime.now().astimezone():%Y-%m-%dT%H:%M%z} | {src.name} | wiki {argv[2]}\n")
        pending = INBOX / "PENDING.txt"
        if pending.exists() and not any(INBOX.glob("*.md")):
            pending.unlink()
        print(f"moved {dst.name}")
        return 0
    print(__doc__)
    return 2


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
