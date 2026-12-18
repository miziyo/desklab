"""C1: every number on a page line must appear in the cited source lines.

Usage:
    python tools/check_numbers.py            # all pages
    python tools/check_numbers.py pages/x.md # some pages
Exit code 1 if any number has no source, does not match, or a ref is broken.
"""
from __future__ import annotations

import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import wikilib as W  # noqa: E402


def check_page(page: Path):
    res = {"no_source": [], "mismatch": [], "bad_ref": [], "manual": [], "checked": 0, "refs": set()}
    lines = page.read_text(encoding="utf-8").splitlines()
    for n, line in W.page_body(lines):
        refs, manual = W.parse_refs(line)
        for path, a, b in refs:
            res["refs"].add(path)
        toks = W.numbers(W.clean_for_numbers(line))
        pool: set[str] = set()
        for path, a, b in refs:
            src = W.read_lines(W.resolve(path))
            if src is None:
                res["bad_ref"].append((n, f"{path} (파일 없음)"))
                continue
            if a < 1 or b < a or b > len(src):
                res["bad_ref"].append((n, f"{path}#L{a}-L{b} (줄 범위 밖, 파일 {len(src)}줄)"))
                continue
            for s in src[a - 1:b]:
                pool.update(W.numbers(s))
        if not toks:
            continue
        if not refs:
            if manual:
                res["manual"].append((n, " ".join(toks)))
            else:
                res["no_source"].append((n, " ".join(toks)))
            continue
        for t in toks:
            res["checked"] += 1
            if t not in pool:
                res["mismatch"].append((n, t))
    return res


def main(argv):
    pages = [Path(a).resolve() for a in argv] if argv else W.page_files() + W.note_files()
    total = {"no_source": 0, "mismatch": 0, "bad_ref": 0, "manual": 0, "checked": 0}
    for p in pages:
        r = check_page(p)
        for k in total:
            total[k] += r[k] if k == "checked" else len(r[k])
        for k in ("no_source", "mismatch", "bad_ref", "manual"):
            for n, msg in r[k]:
                rel = p.relative_to(W.WIKI).as_posix() if p.is_relative_to(W.WIKI) else str(p)
                print(f"{k}\t{rel}:{n}\t{msg}")
    print("TOTAL", total)
    return 1 if (total["no_source"] or total["mismatch"] or total["bad_ref"]) else 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
