"""원본별 요약 노트(`notes/`) 도구 (WIKI_RULES 8절).

    python tools/notes_lib.py list                  인용된 원본 목록 (인용 수 순)
    python tools/notes_lib.py skeleton <폴더> <원본 경로>...   작성용 틀을 위키 밖 폴더에 만든다
    python tools/notes_lib.py link                  주제 페이지 끝 "원본 요약 노트" 절과 notes/INDEX.md를 다시 만든다

틀은 위키 안에 두지 않는다 (빈 노트 금지). 다 쓴 노트만 `notes/`로 옮긴다.
"""
from __future__ import annotations

import collections
import datetime
import re
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import wikilib as W  # noqa: E402
import revision_scan as RS  # noqa: E402

NOTES = W.WIKI / "notes"
SEC = "## 원본 요약 노트"


def slug(ref: str) -> str:
    s = ref.replace("\\", "/").strip("/")
    s = re.sub(r"[^\w.\-가-힣/]", "_", s)
    s = s.replace("/", "__")
    return (s[:-3] if s.endswith(".md") else s) + ".md"


def cited():
    cnt, pages = collections.Counter(), collections.defaultdict(set)
    for p in W.page_files():
        for _, line in W.page_body(p.read_text(encoding="utf-8").splitlines()):
            found, _m = W.parse_refs(line)
            for path, _a, _b in found:
                cnt[path] += 1
                pages[path].add(p.name)
    return cnt, pages


def skeleton(outdir: Path, ref: str, pages: set[str]) -> Path:
    src = W.resolve(ref)
    r = RS.scan(ref)
    marks = ", ".join(f"L{n}" for n, _ in r["marks"][:40]) or "없음"
    if len(r["marks"]) > 40:
        marks += " 외 더 있음 (`tools/revision_scan.py`로 본다)"
    sib = ", ".join(f"`{s}`" for s in r["siblings"]) or "없음"
    plinks = ", ".join(f"[{Path(p).stem}](../pages/{p})" for p in sorted(pages))
    today = datetime.date.today().isoformat()
    text = f"""---
type: source-note
status: current
updated: {today}
source: {ref}
sha256: {W.sha256(src) if src.is_file() else ''}
bytes: {src.stat().st_size if src.is_file() else ''}
---

# 원본 요약: `{Path(ref).name}`

- 원본: `{ref}`
- 개정·정정 표시가 있는 줄 (자동 찾기): {marks}
- 더 새 형제 파일 (자동 찾기): {sib}
- 이 원본을 인용한 주제 페이지: {plinks}

## 무엇인가

<!-- 작성: 1–3문장. 무엇을, 언제, 왜 만든 문서인가. 숫자를 쓰면 같은 줄에 [출처: 원본#Lx-Ly]. -->

## 주요 내용

<!-- 작성: 3–10개 항목. 결과·결정·조건. 숫자는 원본 그대로, 같은 줄에 [출처: {ref}#Lx-Ly]. -->

## 개정·정정

<!-- 작성: 위 자동 찾기 줄을 모두 읽고, 실제 개정·정정 절이 무엇을 바꿨는지 쓴다. 없으면 "개정·정정 절 없음." -->

## 상태

<!-- 작성: "지금 쓰는 원본이다." 또는 "더 새 원본이 대체했다: ..." (출처) -->
"""
    out = outdir / slug(ref)
    out.write_text(text, encoding="utf-8", newline="\n")
    return out


def link():
    cnt, pages = cited()
    have = {p.name: p for p in NOTES.glob("*.md") if p.name != "INDEX.md"}
    by_page = collections.defaultdict(list)
    rows = []
    for ref in sorted(cnt):
        n = slug(ref)
        if n in have:
            for pg in pages[ref]:
                by_page[pg].append((ref, n))
    # INDEX lists every note, also notes whose source no page cites any more (superseded history)
    for n, p in sorted(have.items()):
        ref = W.front_matter(p.read_text(encoding="utf-8").splitlines()).get("source", n)
        rows.append((ref, n))
    for p in W.page_files():
        t = open(p, encoding="utf-8", newline="").read()
        nl = "\r\n" if "\r\n" in t else "\n"
        if SEC in t:
            t = t[: t.index(SEC)].rstrip("\r\n") + nl
        items = sorted(by_page.get(p.name, []))
        if items:
            t = t.rstrip("\r\n") + nl + nl + SEC + nl + nl + "".join(
                f"- [`{Path(r).name}`](../notes/{n})" + nl for r, n in items)
        open(p, "w", encoding="utf-8", newline="").write(t)
    idx = ["# 원본 요약 노트 목록", "", f"인용된 원본 {len(cnt)}개 가운데 노트가 있는 원본 {len(rows)}개. `tools/notes_lib.py link`가 만든다.", ""]
    idx += [f"- [{r}]({n})" for r, n in rows]
    (NOTES / "INDEX.md").write_text("\n".join(idx) + "\n", encoding="utf-8", newline="\n")
    print(f"notes {len(rows)}/{len(cnt)}")


def main(argv):
    if argv[:1] == ["list"]:
        cnt, _ = cited()
        for ref, c in cnt.most_common():
            print(f"{c}\t{ref}")
    elif argv[:1] == ["skeleton"]:
        outdir = Path(argv[1])
        outdir.mkdir(parents=True, exist_ok=True)
        _, pages = cited()
        for ref in argv[2:]:
            print(skeleton(outdir, ref, pages[ref]))
    elif argv[:1] == ["refresh-auto"]:
        # rewrite the auto-found sibling line (version numbers, not copy-time mtimes)
        dirs = [Path(d) for d in argv[1:]] or [NOTES]
        for d in dirs:
            for f in d.glob("*.md"):
                if f.name == "INDEX.md":
                    continue
                t = open(f, encoding="utf-8", newline="").read()
                ref = W.front_matter(t.splitlines()).get("source", "")
                if not ref:
                    continue
                sib = ", ".join(f"`{s}`" for s in RS.scan(ref)["siblings"]) or "없음"
                t2 = re.sub(r"^- 더 새 형제 파일 \(자동 찾기\): .*$", f"- 더 새 형제 파일 (자동 찾기): {sib}", t, count=1, flags=re.M)
                if t2 != t:
                    open(f, "w", encoding="utf-8", newline="").write(t2)
                    print("refreshed", f.name)
    elif argv[:1] == ["link"]:
        NOTES.mkdir(exist_ok=True)
        link()
    else:
        print(__doc__)
        return 2
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
