"""Print the state of the research folders (C5 baseline). Read-only.

Run at the start of an update and save the output; check_wiki.py --baseline compares.
The folders are the git folders named in wiki_config.json "research_repos" (under the projects
folder). With none named, the baseline is empty and C5 only checks paths outside the wiki.
"""
import hashlib
import subprocess
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import wikilib as W  # noqa: E402


def g(repo, *a):
    return subprocess.run(["git", "-C", str(repo), *a], capture_output=True, text=True, encoding="utf-8").stdout


lines = []
for name in W.config().get("research_repos", []):
    repo = W.PROJECTS / name
    if not (repo / ".git").exists():
        lines.append(f"{name} not-a-git-folder")
        continue
    st = g(repo, "status", "--porcelain")
    lines.append(f"{name} HEAD " + g(repo, "rev-parse", "HEAD").strip())
    lines.append(f"{name} branches " + " ".join(sorted(g(repo, "for-each-ref", "--format=%(refname)=%(objectname)", "refs/heads").split())))
    lines.append(f"{name} status_sha256 " + hashlib.sha256(st.encode("utf-8")).hexdigest())
    lines.append(f"{name} status_lines {len(st.splitlines())}")
text = "\n".join(lines) + "\n" if lines else "no research folders\n"
if len(sys.argv) > 1:  # write UTF-8 file (PowerShell redirection would write UTF-16)
    open(sys.argv[1], "w", encoding="utf-8").write(text)
print(text, end="")
