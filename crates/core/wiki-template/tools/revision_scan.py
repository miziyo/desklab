"""출처 파일의 개정 표시 줄과 더 새 형제 파일을 찾는다 (갱신 절차 4-2단계, 대체 확인).

사용:
    python tools/revision_scan.py <출처 경로> [...]     (경로는 인용 형식, WIKI_RULES 3절)
    python tools/revision_scan.py --changed             (origin/main 대비 바뀐 페이지가 인용한 출처 전체)
파일 전체(인용 줄 위와 아래 모두)를 본다. 개정 절은 파일 맨 위에 있을 수도 있다.
찾기만 한다. 고치지 않는다.
"""
from __future__ import annotations

import re
import subprocess
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import wikilib as W  # noqa: E402

MARK_RE = re.compile(r"개정|정정|폐기|철회|대체됨|superseded|erratum|\bREV\s*\d|\bREV\b|_rev\d|_REV\d|\brev\d", re.I)
STEM_RE = re.compile(r"(_rev\d+|_REV\d+|_v\d+(_\d+)?|_ver\d+|_rev|_REV)$")
TEXT_EXT = {".md", ".txt", ".csv", ".tsv", ".json", ".py", ".m", ".log"}
MAX_LINES = 12


def base_stem(p: Path) -> str:
    s = p.stem
    while True:
        t = STEM_RE.sub("", s)
        if t == s:
            return s
        s = t


VER_RE = re.compile(r"(?:_rev|_REV|_v|_ver)(\d+)")


def version_no(p: Path) -> int:
    """Highest trailing version number in the stem (rev13 -> 13); 0 when none."""
    nums = [int(m.group(1)) for m in VER_RE.finditer(p.stem)]
    return nums[-1] if nums else 0


def scan(ref: str):
    p = W.resolve(ref)
    if not p or not p.is_file():
        return {"ref": ref, "missing": True, "marks": [], "siblings": []}
    marks = []
    if p.suffix.lower() in TEXT_EXT:
        for i, line in enumerate(p.read_text(encoding="utf-8", errors="replace").splitlines(), 1):
            if MARK_RE.search(line):
                marks.append((i, line.strip()[:120]))
    sib = []
    b = base_stem(p)
    mine = version_no(p)
    for q in p.parent.iterdir():
        if not (q.is_file() and q != p and q.suffix == p.suffix and base_stem(q) == b):
            continue
        theirs = version_no(q)
        # compare version numbers when they exist; copies in raw_snapshot have copy-time mtimes
        newer = theirs > mine if (theirs or mine) else q.stat().st_mtime > p.stat().st_mtime
        if newer:
            sib.append(q.name)
    return {"ref": ref, "missing": False, "marks": marks, "siblings": sorted(sib)}


def changed_refs():
    out = subprocess.run(["git", "-C", str(W.WIKI), "diff", "--name-only", "origin/main", "--", "pages"],
                         capture_output=True, text=True, encoding="utf-8").stdout.split()
    out += [l[3:] for l in subprocess.run(["git", "-C", str(W.WIKI), "status", "--porcelain", "--", "pages"],
                                          capture_output=True, text=True, encoding="utf-8").stdout.splitlines()]
    refs = set()
    for rel in set(out):
        f = W.WIKI / rel
        if f.is_file():
            for _, line in W.page_body(f.read_text(encoding="utf-8").splitlines()):
                found, _manual = W.parse_refs(line)
                for path, _a, _b in found:
                    refs.add(path)
    return sorted(refs)


def report(refs):
    rows = [scan(r) for r in refs]
    hit = [r for r in rows if r["marks"] or r["siblings"] or r["missing"]]
    return rows, hit


def main(argv):
    refs = changed_refs() if argv[:1] == ["--changed"] else argv
    rows, hit = report(refs)
    print(f"출처 {len(rows)}개, 개정 표시·새 형제 파일·없는 파일이 있는 출처 {len(hit)}개")
    for r in hit:
        print(f"\n## {r['ref']}")
        if r["missing"]:
            print("- 파일 없음")
        for n, s in r["marks"][:MAX_LINES]:
            print(f"- L{n}: {s}")
        if len(r["marks"]) > MAX_LINES:
            print(f"- … 개정 표시 줄 {len(r['marks']) - MAX_LINES}개 더")
        for s in r["siblings"]:
            print(f"- 더 새 형제 파일: {s}")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
