"""Pre-push check C1-C10 (WIKI_RULES 6절) and REPORT.md.

Usage:
    python tools/check_wiki.py [--baseline <file>] [--event "<T번호 설명>"] [--report <file>]
--baseline: file written by tools/research_repo_state.py at the start of the update
            (C5: the research repo did not change during the update).
--report:   where to write the report (default REPORT.md in the wiki). The weekly check writes outside the wiki.
Writes the report. Exit code 1 if any check fails. Do not push on exit code 1.
"""
from __future__ import annotations

import argparse
import datetime
import csv
import re
import subprocess
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import wikilib as W  # noqa: E402
import check_numbers as CN  # noqa: E402
import revision_scan as RS  # noqa: E402

MAX_PAGES = 150
MAX_BYTES = 10_000_000
SECRET_RE = re.compile(
    r"ghp_[A-Za-z0-9]{20,}|gho_[A-Za-z0-9]{20,}|github_pat_[A-Za-z0-9_]{20,}|sk-[A-Za-z0-9]{20,}|sk-ant-[A-Za-z0-9_-]{20,}|AKIA[0-9A-Z]{16}"
    r"|xox[abpr]-[A-Za-z0-9-]{10,}|-----BEGIN [A-Z ]*PRIVATE KEY-----|(?i:password|passwd|api[_-]?key|secret[_-]?key)\s*[=:]\s*[^\s`'\x22|,)]{4,}"
)
PERSONAL_RE = re.compile(r"[\w.+-]+@[\w-]+\.[A-Za-z]{2,}|(?<!\d)01[016789]-\d{3,4}-\d{4}(?!\d)", re.I)
# Banned words and allowed addresses come from wiki_config.json (WIKI_RULES 4절 9번).
BANNED = [(w, why) for w, why in W.config().get("banned_words", [])]
PERSONAL_OK = {"noreply@anthropic.com", *(s.lower() for s in W.config().get("personal_ok", []))}
BINARY_SUFFIXES = {".png", ".jpg", ".jpeg", ".gif", ".gz", ".zip", ".pdf"}


def git(*args):
    return subprocess.run(["git", "-C", str(W.WIKI), *args], capture_output=True, text=True, encoding="utf-8").stdout


def wiki_files():
    out = git("ls-files", "--cached", "--others", "--exclude-standard")
    return [W.WIKI / p for p in out.splitlines() if p]


def link_targets(page: Path, text: str):
    for m in W.LINK_RE.finditer(text):
        t = m.group(2)
        if re.match(r"^[a-z]+://|^mailto:|^#", t):
            continue
        t = t.split("#", 1)[0]
        if t:
            yield (page.parent / t).resolve()


def strip_quoted(s: str) -> str:
    s = W.CODE_RE.sub(" ", s)
    s = W.CITE_RE.sub(" ", s)
    s = re.sub(r'"[^"]*"|“[^”]*”|「[^」]*」', " ", s)
    s = W.LINK_RE.sub(lambda m: m.group(1), s)
    return s


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--baseline")
    ap.add_argument("--event", default="")
    ap.add_argument("--report")
    a = ap.parse_args()

    pages = W.page_files()
    notes = W.note_files()
    names = {p.name for p in pages}
    res = {}

    # C1 numbers (pages and source notes)
    c1 = {"no_source": [], "mismatch": [], "bad_ref": [], "manual": []}
    checked = 0
    cited = set()
    cited_pages_refs = set()
    for p in pages + notes:
        r = CN.check_page(p)
        checked += r["checked"]
        cited |= r["refs"]
        if p in pages:
            cited_pages_refs |= r["refs"]
        for k in c1:
            c1[k] += [(p.name, n, m) for n, m in r[k]]

    # C2 links, index, orphans
    broken, inbound = [], {n: set() for n in names}
    note_in = {p.name: set() for p in notes}
    for p in pages + notes + [W.WIKI / "index.md", W.WIKI / "README.md", W.WIKI / "notes" / "INDEX.md"]:
        if not p.exists():
            continue
        text = p.read_text(encoding="utf-8")
        for tgt in link_targets(p, text):
            if not tgt.exists() and tgt.name != "REPORT.md":  # REPORT.md is written below
                broken.append((p.name, str(tgt)))
            elif tgt.parent == (W.WIKI / "pages").resolve() and tgt.name in inbound and p.name != tgt.name:
                if p.parent.name == "pages":
                    inbound[tgt.name].add(p.name)
            elif tgt.parent == (W.WIKI / "notes").resolve() and tgt.name in note_in and p.parent.name == "pages":
                note_in[tgt.name].add(p.name)
    superseded_notes = {p.name for p in notes
                        if W.front_matter(p.read_text(encoding="utf-8").splitlines()).get("status") == "superseded"}
    # a superseded source may lose all page citations once pages move to the newer source; INDEX still lists it
    note_orphans = sorted(n for n, s in note_in.items() if not s and n not in superseded_notes)
    nidx = (W.WIKI / "notes" / "INDEX.md")
    nidx_links = {t.name for t in link_targets(nidx, nidx.read_text(encoding="utf-8"))} if nidx.exists() else set()
    notes_not_in_index = sorted(p.name for p in notes if p.name not in nidx_links)
    # source notes: no blanks left; stale when the source changed
    note_blank, note_stale, note_fm = [], [], []
    for p in notes:
        t = p.read_text(encoding="utf-8")
        fm = W.front_matter(t.splitlines())
        miss = [k for k in ("type", "status", "updated", "source", "sha256") if not fm.get(k)]
        if miss:
            note_fm.append(f"{p.name}: {','.join(miss)}")
        if "<!-- 작성" in t:
            note_blank.append(p.name)
        src = W.resolve(fm.get("source", "")) if fm.get("source") else None
        if src and src.is_file() and fm.get("sha256") and W.sha256(src) != fm["sha256"]:
            note_stale.append(f"{p.name} ({fm['source']})")
    idx = (W.WIKI / "index.md").read_text(encoding="utf-8") if (W.WIKI / "index.md").exists() else ""
    idx_links = {t.name for t in link_targets(W.WIKI / "index.md", idx)}
    not_in_index = sorted(n for n in names if n not in idx_links)
    orphans = sorted(n for n, s in inbound.items() if not s)

    # front matter
    bad_fm = []
    for p in pages:
        fm = W.front_matter(p.read_text(encoding="utf-8").splitlines())
        miss = [k for k in ("type", "status", "updated") if k not in fm]
        if miss or not fm.get("sources[]"):
            bad_fm.append((p.name, ",".join(miss + ([] if fm.get("sources[]") else ["sources"]))))

    # C3 log
    log = (W.WIKI / "log.md").read_text(encoding="utf-8") if (W.WIKI / "log.md").exists() else ""
    c3_ok = bool(a.event) and a.event in log if a.event else bool(re.search(r"^\d{4}-\d{2}-\d{2} \|", log, re.M))

    # C4 sources.csv hashes; reread needed
    rows = {}
    if (W.WIKI / "sources.csv").exists():
        with open(W.WIKI / "sources.csv", encoding="utf-8-sig", newline="") as f:
            rows = {r["path"]: r for r in csv.DictReader(f)}
    no_hash, reread = [], []
    for c in sorted(cited):
        r = rows.get(c)
        if not r or not r.get("sha256"):
            no_hash.append(c)
            continue
        p = W.resolve(c)
        if p.is_file() and W.sha256(p) != r["sha256"]:
            reread.append(c)
        elif not p.is_file():
            reread.append(c + " (파일 없음)")

    # wiki-internal sources must be committed (staged counts), or the pushed wiki cites missing files
    tracked = set(git("-c", "core.quotepath=false", "ls-files", "--cached").splitlines())
    pre = W.wiki_ref("")
    untracked_src = sorted(c for c in cited if c.lower().startswith(pre.lower()) and c[len(pre):] not in tracked)

    # C5 scope: research repo unchanged
    c5 = []
    if a.baseline:
        now = subprocess.run([sys.executable, str(W.WIKI / "tools" / "research_repo_state.py")], capture_output=True,
                             text=True, encoding="utf-8").stdout
        base = Path(a.baseline).read_text(encoding="utf-8")
        if now.strip() != base.strip():
            c5.append("원자료 저장소 상태가 시작 때와 다름")
    outside = [l for l in git("status", "--porcelain").splitlines() if l[3:].startswith("..")]
    c5 += outside

    # C6 no deleted pages; raw_snapshot unchanged
    # One exception (2026-11-19 user decision, WIKI_RULES 6): a changed snapshot passes when its
    # new bytes are exactly the bytes recorded in sources.csv (a commit back to the original).
    def restores_record(path):
        r = rows.get(W.wiki_ref(path))
        f = W.WIKI / path
        return bool(r and r.get("sha256")) and f.is_file() and W.sha256(f) == r["sha256"]
    c6, restored = [], set()
    has_remote = git("rev-parse", "--verify", "--quiet", "origin/main").strip()
    if has_remote:
        for l in git("diff", "--name-status", "origin/main", "--").splitlines():
            st, path = l.split("\t", 1)
            if st.startswith("D") and (path.startswith("pages/") or path.startswith("raw_snapshot/")):
                c6.append("지움: " + path)
            if st.startswith("M") and path.startswith("raw_snapshot/"):
                if restores_record(path):
                    restored.add(path)
                else:
                    c6.append("바뀜: " + path)
    pushed = set(git("ls-tree", "-r", "--name-only", "origin/main", "--", "raw_snapshot").splitlines()) if has_remote else set()
    for l in git("status", "--porcelain", "--", "raw_snapshot").splitlines():
        if l[:2].strip() in ("M", "D", "MM", "AM", "RM") and l[3:] in pushed:
            if l[:2].strip() in ("M", "MM", "AM") and restores_record(l[3:]):
                restored.add(l[3:])
            else:
                c6.append("작업 중 바뀜: " + l[3:])  # only snapshots already pushed are write-once

    # C7 size; C8 secrets and personal info
    files = [f for f in wiki_files() if f.is_file()]
    big = [f.relative_to(W.WIKI).as_posix() for f in files if f.stat().st_size > MAX_BYTES]
    secrets, personal = [], []
    for f in files:
        rel = f.relative_to(W.WIKI).as_posix()
        if rel.startswith("tools/"):
            continue  # the patterns themselves live here
        if f.suffix.lower() in BINARY_SUFFIXES:
            continue  # pattern hits inside image or archive bytes are noise
        if f.name == ".env" or f.suffix == ".env":
            secrets.append(rel)
        try:
            t = f.read_text(encoding="utf-8", errors="replace")
        except OSError:
            continue
        for m in SECRET_RE.finditer(t):
            secrets.append(f"{rel}: {m.group(0)[:12]}…")
        for m in PERSONAL_RE.finditer(t):
            if m.group(0).lower() not in PERSONAL_OK:
                personal.append(f"{rel}: {m.group(0)}")

    # wording (WIKI_RULES 4절 9번)
    wording = []
    for p in pages + notes:
        for n, line in W.page_body(p.read_text(encoding="utf-8").splitlines()):
            s = strip_quoted(line)
            for w, why in BANNED:
                if w in s:
                    wording.append((p.name, n, w))

    # topics
    missing_topics = []
    tp = W.WIKI / "tests" / "topics.md"
    if tp.exists():
        for line in tp.read_text(encoding="utf-8").splitlines():
            m = re.match(r"^\|\s*(T\d+)\s*\|([^|]*)\|([^|]*)\|", line)
            if m:
                want = re.findall(r"[\w.-]+\.md", m.group(3))
                if not want or not any(w in names for w in want):
                    missing_topics.append(m.group(1) + " " + m.group(2).strip())

    # supersede check (WIKI_RULES 6, step 4-2): revision marks in sources cited by changed pages
    _rows, rev_hit = RS.report(RS.changed_refs())

    disagree = sum(p.read_text(encoding="utf-8").count("불일치") for p in pages)

    checks = [
        ("페이지 수", len(pages), f"{MAX_PAGES} 이하", len(pages) <= MAX_PAGES),
        ("출처 없는 숫자", len(c1["no_source"]), "0", not c1["no_source"]),
        ("출처 줄과 다른 숫자 (C1)", len(c1["mismatch"]), "0", not c1["mismatch"]),
        ("깨진 출처 (파일·줄 범위)", len(c1["bad_ref"]), "0", not c1["bad_ref"]),
        ("깨진 링크 (C2)", len(broken), "0", not broken),
        ("index에 없는 페이지 (C2)", len(not_in_index), "0", not not_in_index),
        ("고아 페이지", len(orphans), "0", not orphans),
        ("머리말 빠진 페이지", len(bad_fm), "0", not bad_fm),
        ("log.md 기록 (C3)", "있음" if c3_ok else "없음", "있음", c3_ok),
        ("sha256 없는 출처 (C4)", len(no_hash), "0", not no_hash),
        ("git에 없는 위키 안 출처 (C4)", len(untracked_src), "0 (git add 뒤 점검)", not untracked_src),
        ("다시 읽기 필요한 출처 (해시 바뀜)", len(reread), "0", not reread),
        ("범위 밖 변경 (C5)" if a.baseline else "범위 밖 변경 (C5, 기준 파일 없음: 위키 밖 경로만 봄)", len(c5), "0", not c5),
        ("지운 페이지·바뀐 사본 (C6)", len(c6), "0", not c6),
        ("기록된 원본 바이트로 되돌린 사본 (C6 예외)", len(restored), "기록만", True),
        ("10 MB 넘는 파일 (C7)", len(big), "0", not big),
        ("비밀값 형식 (C8)", len(secrets), "0", not secrets),
        ("개인 정보 형식 (C8)", len(personal), "0", not personal),
        ("금지 표현 (4절 9번)", len(wording), "0", not wording),
        ("주제 목록 대비 빠진 주제", len(missing_topics), "0", not missing_topics),
        ("수동 확인 출처 (자동 대조 불가)", len(c1["manual"]), "기록만", True),
        ("\"불일치\" 표시 수", disagree, "사용자가 확인", True),
        ("대조한 숫자 수", checked, "기록만", True),
        ("바뀐 페이지 출처 중 개정 표시가 있는 출처", len(rev_hit), "기록만 (모두 읽음)", True),
        ("원본 요약 노트 수", f"{len(notes)}/{len(cited_pages_refs)}", "기록만 (8절)", True),
        ("빈 칸이 남은 노트", len(note_blank), "0", not note_blank),
        ("원본이 바뀐 노트", len(note_stale), "0", not note_stale),
        ("머리말 빠진 노트", len(note_fm), "0", not note_fm),
        ("주제 페이지 링크가 없는 노트", len(note_orphans), "0", not note_orphans),
        ("notes/INDEX.md에 없는 노트", len(notes_not_in_index), "0", not notes_not_in_index),
    ]
    # push gate = C1-C8 (+ stale sources); the other rows are for reading
    gate_names = {"출처 없는 숫자", "출처 줄과 다른 숫자 (C1)", "깨진 출처 (파일·줄 범위)", "깨진 링크 (C2)",
                  "index에 없는 페이지 (C2)", "log.md 기록 (C3)", "sha256 없는 출처 (C4)", "git에 없는 위키 안 출처 (C4)",
                  "다시 읽기 필요한 출처 (해시 바뀜)", "범위 밖 변경 (C5)", "지운 페이지·바뀐 사본 (C6)",
                  "10 MB 넘는 파일 (C7)", "비밀값 형식 (C8)", "개인 정보 형식 (C8)",
                  "빈 칸이 남은 노트", "원본이 바뀐 노트"}
    ok = all(c[3] for c in checks if c[0] in gate_names)
    test_c = all(c[3] for c in checks)
    head = git("rev-parse", "--short", "HEAD").strip() or "(커밋 전)"
    out = ["# 자동 점검 보고 (REPORT.md)", "",
           f"만든 때: {datetime.datetime.now().strftime('%Y-%m-%d %H:%M')} (PC 시각). 기준 커밋: {head}. 사건: {a.event or '-'}",
           "이 파일은 `tools/check_wiki.py`가 만든다. 손으로 고치지 않는다.", "",
           "| 항목 | 값 | 합격 기준 | 합격 |", "|---|---|---|---|"]
    for name, val, crit, good in checks:
        out.append(f"| {name} | {val} | {crit} | {'예' if good else '**아니오**'} |")
    out += ["", f"푸시 전 점검 (C1–C8): {'통과' if ok else '**실패**'}",
            f"모든 칸: {'통과' if test_c else '**실패**'}",
            "C9 (독립 검토)와 C10 (강제 푸시 금지)은 `log.md`와 git 기록으로 확인한다.", ""]

    def section(title, items):
        if items:
            out.append(f"## {title}")
            out.append("")
            out.extend(f"- {i}" for i in items[:200])
            out.append("")

    section("출처 없는 숫자", [f"{a}:{b} {c}" for a, b, c in c1["no_source"]])
    section("출처 줄과 다른 숫자", [f"{a}:{b} {c}" for a, b, c in c1["mismatch"]])
    section("깨진 출처", [f"{a}:{b} {c}" for a, b, c in c1["bad_ref"]])
    section("깨진 링크", [f"{a} -> {b}" for a, b in broken])
    section("index에 없는 페이지", not_in_index)
    section("고아 페이지", orphans)
    section("머리말 빠진 페이지", [f"{a}: {b}" for a, b in bad_fm])
    section("sha256 없는 출처", no_hash)
    section("git에 없는 위키 안 출처", untracked_src)
    section("다시 읽기 필요한 출처", reread)
    section("범위 밖 변경", c5)
    section("지운 페이지·바뀐 사본", c6)
    section("10 MB 넘는 파일", big)
    section("비밀값 형식", secrets)
    section("개인 정보 형식", personal)
    section("금지 표현", [f"{a}:{b} {c}" for a, b, c in wording])
    section("빠진 주제", missing_topics)
    section("수동 확인 출처", [f"{a}:{b} {c}" for a, b, c in c1["manual"]])
    section("빈 칸이 남은 노트", note_blank)
    section("원본이 바뀐 노트", note_stale)
    section("머리말 빠진 노트", note_fm)
    section("주제 페이지 링크가 없는 노트", note_orphans)
    section("notes/INDEX.md에 없는 노트", notes_not_in_index)
    section("개정 표시가 있는 출처 (바뀐 페이지, 줄 번호)",
            [r["ref"] + (" (파일 없음)" if r["missing"] else "") + ": " + ", ".join(f"L{n}" for n, _ in r["marks"][:20])
             + (" / 더 새 형제 파일: " + ", ".join(r["siblings"]) if r["siblings"] else "") for r in rev_hit])
    rp = Path(a.report) if a.report else W.WIKI / "REPORT.md"
    rp.parent.mkdir(parents=True, exist_ok=True)
    rp.write_text("\n".join(out), encoding="utf-8")
    print("\n".join(out[:len(checks) + 8]))
    return 0 if ok else 1


if __name__ == "__main__":
    sys.exit(main())
