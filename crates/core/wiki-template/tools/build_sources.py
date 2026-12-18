"""Build and maintain sources.csv (the list of raw sources).

Usage:
    python tools/build_sources.py init      # first full scan (refuses if sources.csv exists)
    python tools/build_sources.py sync      # add cited paths and snapshot files; mark cited rows '넣음'
    python tools/build_sources.py refresh <path> [...]   # store the current sha256 after a re-read

Rules (WIKI_RULES.md section 5):
- 'sync' never changes a stored sha256. A changed source shows up in the check as
  "다시 읽기 필요" until someone re-reads it and runs 'refresh'.
- Paths are relative to the projects folder (the wiki's parent), as in citations (WIKI_RULES 3절).
- 'init' scans the research folders named in wiki_config.json "research_repos".
"""
from __future__ import annotations

import csv
import datetime as dt
import os
import sys
from collections import Counter, defaultdict
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import wikilib as W  # noqa: E402

CSV = W.WIKI / "sources.csv"
COLS = ["path", "kind", "date", "size", "sha256", "status", "note"]
CODE = {".md", ".py", ".m", ".ps1", ".sh", ".bat", ".tex"}
TABLE = {".csv", ".json", ".txt", ".tsv", ".yaml", ".yml"}
DOCS = {".pptx", ".pdf", ".docx", ".xlsx"}
SKIP_DIRS = {"runs", "jobs", "__pycache__", ".git"}
SKIP_TOP = {"data": "원시 데이터 (git 제외)", "vendor": "외부 코드 사본"}
# "<research folder>/<sub folder>": "이유" (예: "이력서·포트폴리오"). labdesk leaves these out too.
EXCLUDE_DIRS = dict(W.config().get("exclude_dirs", {}))
BIG_TABLE_DIR = 50       # more table files than this in one folder -> one summary row
MAX_HASH = 5_000_000     # table files above this size are listed without sha256


def row_for(p: Path, rel: str, status="목록", note=""):
    st = p.stat()
    return {
        "path": rel,
        "kind": p.suffix.lower().lstrip(".") or "file",
        "date": dt.datetime.fromtimestamp(st.st_mtime).strftime("%Y-%m-%dT%H:%M"),
        "size": st.st_size,
        "sha256": W.sha256(p),
        "status": status,
        "note": note,
    }


def scan_research(rows):
    for name in W.config().get("research_repos", []):
        if (W.PROJECTS / name).is_dir():
            scan_repo(rows, name)


def scan_repo(rows, name):
    root = W.PROJECTS / name
    summary = defaultdict(lambda: [0, 0])
    for dp, dns, fns in os.walk(root):
        relp = Path(dp).relative_to(root).as_posix()
        parts = [] if relp == "." else relp.split("/")
        if parts and (parts[0] in SKIP_TOP or parts[0].startswith(".venv")):
            key = f"{name}/{parts[0]}/"
            n = sum(len(f) for _, _, f in os.walk(dp))
            rows.append({"path": key, "kind": "folder", "date": "", "size": "", "sha256": "",
                         "status": "뺌", "note": f"{SKIP_TOP.get(parts[0], 'Python 환경')}; 파일 {n}개"})
            dns[:] = []
            continue
        here = f"{name}/{relp}"
        ex = next((v for k, v in EXCLUDE_DIRS.items() if here == k or here.startswith(k + "/")), None)
        if ex:
            rows.append({"path": f"{name}/{relp}/", "kind": "folder", "date": "", "size": "",
                         "sha256": "", "status": "뺌", "note": ex})
            dns[:] = []
            continue
        if any(p in SKIP_DIRS for p in parts):
            dns[:] = []
            n = sum(len(f) for _, _, f in os.walk(dp))
            rows.append({"path": f"{name}/{relp}/", "kind": "folder", "date": "", "size": "",
                         "sha256": "", "status": "뺌", "note": f"실행 폴더; 파일 {n}개"})
            continue
        tables = [f for f in fns if Path(f).suffix.lower() in TABLE]
        many = len(tables) > BIG_TABLE_DIR
        for f in fns:
            p = Path(dp) / f
            ext = p.suffix.lower()
            rel = f"{name}/{relp}/{f}" if parts else f"{name}/{f}"
            if f.startswith("tmp_"):
                continue
            try:
                if ext in CODE or ext in DOCS:
                    rows.append(row_for(p, rel))
                elif ext in TABLE and not many:
                    if p.stat().st_size <= MAX_HASH:
                        rows.append(row_for(p, rel))
                    else:
                        st = p.stat()
                        rows.append({"path": rel, "kind": ext.lstrip("."), "date": dt.datetime.fromtimestamp(st.st_mtime).strftime("%Y-%m-%dT%H:%M"),
                                     "size": st.st_size, "sha256": "", "status": "목록", "note": "큰 파일, 해시 생략"})
                else:
                    key = f"{name}/{relp}/" if parts else f"{name}/"
                    summary[(key, "table" if ext in TABLE else "binary")][0] += 1
                    summary[(key, "table" if ext in TABLE else "binary")][1] += p.stat().st_size
            except OSError:
                continue
    for (key, kind), (n, size) in sorted(summary.items()):
        rows.append({"path": key, "kind": f"folder-{kind}", "date": "", "size": size, "sha256": "",
                     "status": "목록" if kind == "table" else "뺌",
                     "note": f"이 폴더의 {'표 파일' if kind == 'table' else '이진 파일'} {n}개 (묶음 행)"})


def scan_snapshot(rows, have):
    snap = W.WIKI / "raw_snapshot"
    if not snap.exists():
        return
    for p in sorted(snap.rglob("*")):
        if p.is_file():
            rel = W.wiki_ref(p.relative_to(W.WIKI).as_posix())
            if rel not in have:
                rows.append(row_for(p, rel, note="raw_snapshot 사본"))
                have.add(rel)


def load():
    if not CSV.exists():
        return []
    with open(CSV, encoding="utf-8-sig", newline="") as f:
        return list(csv.DictReader(f))


def save(rows):
    with open(CSV, "w", encoding="utf-8", newline="") as f:
        w = csv.DictWriter(f, fieldnames=COLS)
        w.writeheader()
        w.writerows(rows)


def cited_paths():
    out = set()
    for page in W.page_files() + W.note_files():
        for _, line in W.page_body(page.read_text(encoding="utf-8").splitlines()):
            for path, _, _ in W.parse_refs(line)[0]:
                out.add(path.strip())
        fm = W.front_matter(page.read_text(encoding="utf-8").splitlines())
        for s in fm.get("sources[]", []):
            out.add(s.split("#")[0].strip())
    return out


def main(argv):
    cmd = argv[0] if argv else "sync"
    if cmd == "init":
        if CSV.exists():
            print("sources.csv exists; use sync")
            return 1
        rows = []
        scan_research(rows)
        scan_snapshot(rows, {r["path"] for r in rows})
        save(rows)
        print("rows", len(rows), Counter(r["status"] for r in rows))
        return 0
    rows = load()
    by = {r["path"]: r for r in rows}
    if cmd == "refresh":
        for rel in argv[1:]:
            p = W.resolve(rel)
            new = row_for(p, rel, status=by.get(rel, {}).get("status", "넣음"), note=by.get(rel, {}).get("note", ""))
            if rel in by:
                by[rel].update(new)
            else:
                rows.append(new)
        save(rows)
        return 0
    # sync
    scan_snapshot(rows, set(by))
    by = {r["path"]: r for r in rows}
    missing = []
    for rel in sorted(cited_paths()):
        p = W.resolve(rel)
        if rel not in by:
            if p.is_file():
                r = row_for(p, rel, status="넣음")
                rows.append(r)
                by[rel] = r
            else:
                missing.append(rel)
                continue
        if by[rel]["status"] in ("목록", ""):
            by[rel]["status"] = "넣음"
        if not by[rel]["sha256"] and p.is_file():
            by[rel]["sha256"] = W.sha256(p)  # big file cited for the first time
    save(rows)
    print("rows", len(rows), Counter(r["status"] for r in rows))
    for m in missing:
        print("MISSING", m)
    return 1 if missing else 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
