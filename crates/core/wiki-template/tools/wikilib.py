"""Shared helpers for the research wiki checks (labdesk starter wiki).

Citation grammar (WIKI_RULES.md section 3):
    [출처: <path>#L<a>-L<b>]          one range
    [출처: <path>#L<a>]               one line
    [출처: <p1>#L1-L5; <p2>#L9]       several refs, separated by ';'
Path roots (the wiki folder sits in a projects folder, which sits in a root folder):
    <wiki folder name>/...   -> this wiki folder (raw_snapshot copies)
    <root folder name>/...   -> the folder two above the wiki (when no project folder has that name)
    anything else            -> the projects folder (the wiki's parent folder)
WIKI_PROJECTS (environment) sets another projects folder.
A ref without '#L' is a manual ref (for example a slide). The checker counts it
but cannot verify numbers against it.
"""
from __future__ import annotations

import hashlib
import json
import os
import re
from pathlib import Path

WIKI = Path(__file__).resolve().parents[1]
WIKI_NAME = WIKI.name
PROJECTS = Path(os.environ.get("WIKI_PROJECTS") or WIKI.parent)
ROOT = PROJECTS.parent

CITE_RE = re.compile(r"\[출처:\s*([^\]]+)\]")
REF_RE = re.compile(r"^(?P<path>.+?)#L(?P<a>\d+)(?:-L?(?P<b>\d+))?$")
LINK_RE = re.compile(r"(?<!!)\[([^\]]*)\]\(([^)\s]+)\)")
CODE_RE = re.compile(r"`[^`]*`")
DATE_RE = re.compile(
    r"(?<!\d)20\d{2}-\d{2}-\d{2}(?:T\d{2}:\d{2}(?::\d{2})?Z?)?(?!\d)|(?<!\d)20\d{6}(?:T\d{6})?(?!\d)|\b\d{1,2}:\d{2}(?::\d{2})?(?:Z| KST)?"
)
NUM_RE = re.compile(r"\d{1,3}(?:,\d{3})+(?:\.\d+)?|\d+(?:\.\d+)?")
MINUS = "-−–"


def _strip(p: str, name: str):
    head, sep, rest = p.partition("/")
    return rest if sep and name and head.lower() == name.lower() else None


def resolve(path: str) -> Path:
    p = path.strip().replace("\\", "/")
    rest = _strip(p, WIKI_NAME)
    if rest is not None:
        return WIKI / rest
    # A project folder with the root's name wins: the root form is only for paths outside it.
    rest = _strip(p, ROOT.name)
    if rest is not None and not (PROJECTS / p).exists():
        return ROOT / rest
    return PROJECTS / p


def wiki_ref(rel: str) -> str:
    """The citation path of a file inside this wiki (rel: path from the wiki folder)."""
    return f"{WIKI_NAME}/{rel}"


def config() -> dict:
    """wiki_config.json: this wiki's own settings (all optional)."""
    try:
        return json.loads((WIKI / "wiki_config.json").read_text(encoding="utf-8-sig"))
    except (OSError, ValueError):
        return {}


def local() -> dict:
    """.wiki_local.json: settings of this PC (not in git; labdesk writes the inbox here)."""
    try:
        return json.loads((WIKI / ".wiki_local.json").read_text(encoding="utf-8-sig"))
    except (OSError, ValueError):
        return {}


def parse_refs(line: str):
    """Return list of (path, a, b) refs and count of manual refs on a line."""
    refs, manual = [], 0
    for m in CITE_RE.finditer(line):
        for part in m.group(1).split(";"):
            part = part.strip()
            if not part:
                continue
            r = REF_RE.match(part)
            if r:
                a = int(r.group("a"))
                b = int(r.group("b") or a)
                refs.append((r.group("path").strip(), a, b))
            else:
                manual += 1
    return refs, manual


_cache: dict[Path, list[str] | None] = {}


def read_lines(p: Path):
    if p not in _cache:
        try:
            # split on \n only, like editors and GitHub #L anchors; splitlines() also breaks on \x0b (pptx text)
            text = p.read_text(encoding="utf-8-sig", errors="replace")
            _cache[p] = [s.rstrip("\r") for s in text.split("\n")]
            if text.endswith("\n"):
                _cache[p].pop()
        except OSError:
            _cache[p] = None
    return _cache[p]


def numbers(text: str) -> list[str]:
    """Number tokens, normalised: thousands commas removed, unicode minus -> '-'."""
    out = []
    for m in NUM_RE.finditer(text):
        s = m.start()
        prev = text[s - 1] if s > 0 else ""
        if prev and (prev.isascii() and (prev.isalpha() or prev in "_.#")):
            continue  # ver05, G2, v4.1, PR#2: identifiers, not values
        tok = m.group(0).replace(",", "") if "," in m.group(0) and re.fullmatch(r"\d{1,3}(?:,\d{3})+(?:\.\d+)?", m.group(0)) else m.group(0)
        if prev and prev in MINUS and (s < 2 or not text[s - 2].isalnum()):
            tok = "-" + tok
        out.append(tok)
    return out


def clean_for_numbers(line: str) -> str:
    """Remove parts of a page line whose digits are not claims."""
    t = CITE_RE.sub(" ", line)
    t = CODE_RE.sub(" ", t)
    t = LINK_RE.sub(lambda m: m.group(1), t)
    t = re.sub(r"<!--.*?-->", " ", t)
    t = DATE_RE.sub(" ", t)
    t = re.sub(r"^\s*(?:#+\s*)?(?:[-*]\s+)?\d+(?:\.\d+)*[.)]\s+", " ", t)  # list or section numbers
    return t


def page_body(lines: list[str]):
    """Yield (lineno, line) outside front matter and fenced code."""
    i = 0
    if lines and lines[0].strip() == "---":
        i = 1
        while i < len(lines) and lines[i].strip() != "---":
            i += 1
        i += 1
    fence = False
    for n in range(i, len(lines)):
        s = lines[n]
        if s.lstrip().startswith("```"):
            fence = not fence
            continue
        if fence:
            continue
        yield n + 1, s


def front_matter(lines: list[str]) -> dict:
    fm = {}
    if not lines or lines[0].strip() != "---":
        return fm
    key = None
    for s in lines[1:]:
        if s.strip() == "---":
            break
        m = re.match(r"^([A-Za-z0-9_ /]+):\s*(.*)$", s)
        if m:
            key = m.group(1).strip()
            fm[key] = m.group(2).strip()
        elif key and s.strip().startswith("- "):
            fm.setdefault(key + "[]", []).append(s.strip()[2:].strip())
    return fm


def sha256(p: Path) -> str:
    h = hashlib.sha256()
    with open(p, "rb") as f:
        for chunk in iter(lambda: f.read(1 << 20), b""):
            h.update(chunk)
    return h.hexdigest()


def page_files():
    return sorted((WIKI / "pages").glob("*.md"))


def note_files():
    """Source notes (WIKI_RULES 8). INDEX.md is generated and not a note."""
    return sorted(p for p in (WIKI / "notes").glob("*.md") if p.name != "INDEX.md")
