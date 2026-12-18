"""Build a read-only browser view of the wiki (one offline HTML file).

    python tools/build_view.py [출력 파일]     (기본: 위키 옆 폴더 <위키 이름>_view/index.html)

The view has a page list, the rendered page text and a link graph (page = dot, link = line).
It also lists orphan pages and broken links (test E). It never changes wiki files.
Needs the `markdown` package (pip install markdown); without it the view is skipped.
"""
from __future__ import annotations

import datetime
import html
import json
import re
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import wikilib as W  # noqa: E402

OUT = W.WIKI.parent / f"{W.WIKI_NAME}_view" / "index.html"
CITE_RE = re.compile(r"\[출처:([^\]]*)\]")
HREF_RE = re.compile(r'href="([^"]+)"')


def docs():
    root = [W.WIKI / n for n in ("index.md", "README.md", "WIKI_RULES.md", "log.md")]
    files = [p for p in root if p.exists()] + W.page_files() + sorted((W.WIKI / "notes").glob("*.md"))
    files += sorted((W.WIKI / "tests").glob("*.md"))
    return files


def kind(rel: str) -> str:
    if rel.startswith("pages/"):
        return "page"
    if rel.startswith("notes/"):
        return "index" if rel == "notes/INDEX.md" else "note"
    return "root"


def strip_fm(text: str) -> str:
    if text.startswith("---"):
        end = text.find("\n---", 3)
        if end > 0:
            return text[end + 4:].lstrip("\r\n")
    return text


def title_of(text: str, rel: str) -> str:
    for line in text.splitlines():
        if line.startswith("# "):
            return line[2:].strip().strip("`")
    return Path(rel).stem


def main(argv):
    try:
        import markdown
    except ImportError:
        print("skip: the markdown package is not installed (pip install markdown)")
        return 0
    out = Path(argv[0]) if argv else OUT
    files = docs()
    rels = {p: p.relative_to(W.WIKI).as_posix() for p in files}
    known = set(rels.values())
    md = markdown.Markdown(extensions=["tables", "fenced_code", "sane_lists"])
    nodes, edges, broken = [], [], []
    for p in files:
        rel = rels[p]
        raw = p.read_text(encoding="utf-8")
        body = strip_fm(raw)
        md.reset()
        h = md.convert(body)
        h = CITE_RE.sub(lambda m: f'<span class="cite">[출처:{m.group(1)}]</span>', h)

        def fix(m):
            href = html.unescape(m.group(1))
            if re.match(r"^[a-z]+://|^mailto:|^#", href):
                return f'href="{html.escape(href)}" target="_blank" rel="noopener"'
            tgt = (p.parent / href.split("#", 1)[0]).resolve()
            try:
                trel = tgt.relative_to(W.WIKI.resolve()).as_posix()
            except ValueError:
                trel = None
            if trel in known:
                edges.append([rel, trel])
                return f'href="#{html.escape(trel)}" data-doc="{html.escape(trel)}"'
            if trel and not tgt.exists():
                broken.append([rel, href])
            return f'href="#" class="dead" title="{html.escape(href)}"'
        h = HREF_RE.sub(fix, h)
        nodes.append({"id": rel, "kind": kind(rel), "title": title_of(body, rel), "html": h})
    edges = [list(e) for e in {tuple(e) for e in edges if e[0] != e[1]}]
    inbound = {n["id"]: set() for n in nodes}
    for a, b in edges:
        if kind(a) == "page" or a == "index.md":
            inbound[b].add(a)
    orphans = [n["id"] for n in nodes if n["kind"] == "page" and not (inbound[n["id"]] - {"index.md"})]
    not_in_index = [n["id"] for n in nodes if n["kind"] == "page" and "index.md" not in inbound[n["id"]]]
    data = {
        "built": datetime.datetime.now().strftime("%Y-%m-%d %H:%M"),
        "nodes": nodes, "edges": edges, "broken": broken, "orphans": orphans, "notInIndex": not_in_index,
    }
    blob = json.dumps(data, ensure_ascii=False).replace("</", "<\\/")
    out.parent.mkdir(parents=True, exist_ok=True)
    out.write_text(TEMPLATE.replace("__DATA__", blob), encoding="utf-8")
    pages = sum(1 for n in nodes if n["kind"] == "page")
    notes = sum(1 for n in nodes if n["kind"] == "note")
    print(f"{out} | 페이지 {pages}, 노트 {notes}, 링크 {len(edges)}, 고아 페이지 {len(orphans)}, "
          f"index에 없는 페이지 {len(not_in_index)}, 깨진 링크 {len(broken)}")
    return 0


TEMPLATE = r"""<!doctype html>
<html lang="ko"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1">
<title>연구 위키 보기</title>
<style>
:root{--bg:#fbfaf7;--panel:#f2f0ea;--ink:#1f2328;--muted:#5d6670;--line:#d9d5cc;--accent:#2f6f9f;--page:#2f6f9f;--note:#9aa3ad;--root:#b4572e;--bad:#c0392b}
@media (prefers-color-scheme:dark){:root{--bg:#16181b;--panel:#1e2125;--ink:#e6e6e3;--muted:#9aa3ad;--line:#33373d;--accent:#7fb3dd;--page:#7fb3dd;--note:#5d6670;--root:#e39a74;--bad:#ef7b6f}}
*{box-sizing:border-box}body{margin:0;background:var(--bg);color:var(--ink);font:15px/1.6 "Malgun Gothic","Apple SD Gothic Neo",system-ui,sans-serif}
header{display:flex;gap:12px;align-items:center;flex-wrap:wrap;padding:10px 16px;border-bottom:1px solid var(--line);background:var(--panel)}
header h1{font-size:17px;margin:0}header .stats{color:var(--muted);font-size:13px}
.tabs button{border:1px solid var(--line);background:var(--bg);color:var(--ink);padding:5px 12px;border-radius:6px;cursor:pointer}
.tabs button.on{background:var(--accent);color:#fff;border-color:var(--accent)}
main{display:flex;height:calc(100vh - 54px)}
nav{width:300px;min-width:220px;border-right:1px solid var(--line);overflow:auto;padding:10px}
nav input{width:100%;padding:6px 8px;border:1px solid var(--line);border-radius:6px;background:var(--bg);color:var(--ink)}
nav h3{font-size:12px;color:var(--muted);margin:14px 0 4px;text-transform:none}
nav a{display:block;padding:3px 6px;border-radius:4px;color:var(--ink);text-decoration:none;font-size:13.5px;overflow:hidden;text-overflow:ellipsis;white-space:nowrap}
nav a:hover,nav a.on{background:var(--panel)}nav a.orphan{color:var(--bad)}
#doc{flex:1;overflow:auto;padding:16px 28px;max-width:1000px}
#doc table{border-collapse:collapse;font-size:13.5px;display:block;overflow-x:auto}#doc td,#doc th{border:1px solid var(--line);padding:4px 7px;vertical-align:top}
#doc code{background:var(--panel);padding:0 3px;border-radius:3px;font-size:.92em}#doc pre{background:var(--panel);padding:10px;overflow:auto}
#doc a{color:var(--accent)}#doc a.dead{color:var(--bad);text-decoration:line-through}
.cite{color:var(--muted);font-size:12px}
.path{color:var(--muted);font-size:12px;margin-bottom:6px}
#graphwrap{flex:1;position:relative;display:none}#graph{width:100%;height:100%;display:block}
#graphbar{position:absolute;left:12px;top:10px;background:var(--panel);border:1px solid var(--line);border-radius:8px;padding:8px 10px;font-size:13px;max-width:360px}
#graphbar .dot{display:inline-block;width:10px;height:10px;border-radius:50%;margin:0 4px 0 10px;vertical-align:middle}
#report{padding:16px 28px;overflow:auto;flex:1;display:none}#report li{margin:2px 0}
.ok{color:#2e7d32}.bad{color:var(--bad)}
@media (max-width:720px){main{flex-direction:column;height:auto}nav{width:auto;max-height:40vh;border-right:0;border-bottom:1px solid var(--line)}#doc{padding:12px 16px}#graphwrap{height:70vh}}
</style></head><body>
<header><h1>연구 위키 보기</h1><span class="tabs"><button id="tPage" class="on">페이지</button> <button id="tGraph">연결 그림</button> <button id="tRep">시험 E 결과</button></span><span class="stats" id="stats"></span></header>
<main><nav><input id="q" placeholder="찾기 (제목, 파일 이름)"><div id="list"></div></nav>
<div id="doc"></div>
<div id="graphwrap"><svg id="graph"></svg><div id="graphbar"><label><input type="checkbox" id="showNotes"> 원본 노트도 보기</label><br>
<span class="dot" style="background:var(--root)"></span>시작 파일<span class="dot" style="background:var(--page)"></span>주제 페이지<span class="dot" style="background:var(--note)"></span>원본 노트<span class="dot" style="background:var(--bad)"></span>고아<br>점을 누르면 페이지가 열립니다. 끌어서 옮길 수 있습니다.</div></div>
<div id="report"></div></main>
<script>
const D=__DATA__;const byId=Object.fromEntries(D.nodes.map(n=>[n.id,n]));const orphan=new Set(D.orphans);
const $=s=>document.querySelector(s);
$('#stats').textContent=`페이지 ${D.nodes.filter(n=>n.kind==='page').length} · 노트 ${D.nodes.filter(n=>n.kind==='note').length} · 링크 ${D.edges.length} · 고아 ${D.orphans.length} · 깨진 링크 ${D.broken.length} · 만든 때 ${D.built}`;
function list(){const q=$('#q').value.trim().toLowerCase();const g={root:'시작',page:'주제 페이지',index:'목록',note:'원본 요약 노트'};let h='';
for(const k of ['root','page','index','note']){const ns=D.nodes.filter(n=>n.kind===k&&(!q||n.title.toLowerCase().includes(q)||n.id.toLowerCase().includes(q)));if(!ns.length)continue;
h+=`<h3>${g[k]} (${ns.length})</h3>`+ns.map(n=>`<a href="#${encodeURI(n.id)}" data-doc="${n.id}" class="${orphan.has(n.id)?'orphan':''}" title="${n.id}">${n.title.replace(/</g,'&lt;')}</a>`).join('');}
$('#list').innerHTML=h;}
function show(id){const n=byId[id]||byId['index.md'];tab('page');$('#doc').innerHTML=`<div class="path">${n.id}</div>`+n.html;$('#doc').scrollTop=0;
document.querySelectorAll('nav a').forEach(a=>a.classList.toggle('on',a.dataset.doc===n.id));}
document.addEventListener('click',e=>{const a=e.target.closest('a[data-doc]');if(a){e.preventDefault();location.hash=encodeURI(a.dataset.doc);}
const d=e.target.closest('a.dead');if(d)e.preventDefault();});
window.addEventListener('hashchange',()=>show(decodeURI(location.hash.slice(1))));
function tab(t){$('#tPage').classList.toggle('on',t==='page');$('#tGraph').classList.toggle('on',t==='graph');$('#tRep').classList.toggle('on',t==='rep');
$('#doc').style.display=t==='page'?'block':'none';$('#graphwrap').style.display=t==='graph'?'block':'none';$('#report').style.display=t==='rep'?'block':'none';if(t==='graph')graph();}
$('#tPage').onclick=()=>tab('page');$('#tGraph').onclick=()=>tab('graph');$('#tRep').onclick=()=>tab('rep');$('#q').oninput=list;$('#showNotes').onchange=()=>{built=false;graph();};
const li=a=>a.length?'<ul>'+a.map(x=>`<li>${x}</li>`).join('')+'</ul>':'<p class="ok">없음</p>';
$('#report').innerHTML=`<h2>시험 E: 연결 점검</h2><p>위키 링크로 만든 그림을 기준으로 셉니다. 주제 페이지가 다른 주제 페이지에서 한 번도 링크되지 않으면 고아입니다.</p>
<h3>고아 주제 페이지 (${D.orphans.length})</h3>${li(D.orphans.map(i=>`<a href="#${encodeURI(i)}" data-doc="${i}">${i}</a>`))}
<h3>index.md에 없는 주제 페이지 (${D.notInIndex.length})</h3>${li(D.notInIndex.map(i=>`<a href="#${encodeURI(i)}" data-doc="${i}">${i}</a>`))}
<h3>깨진 링크 (${D.broken.length})</h3>${li(D.broken.map(([a,b])=>`${a} → ${b}`))}`;
let built=false;
function graph(){if(built)return;built=true;const svg=$('#graph');svg.innerHTML='';const W=svg.clientWidth||900,H=svg.clientHeight||600;
const withNotes=$('#showNotes').checked;const ns=D.nodes.filter(n=>n.kind!=='note'||withNotes).map((n,i)=>({...n,x:W/2+Math.cos(i)*W*.3*Math.random(),y:H/2+Math.sin(i)*H*.3*Math.random(),vx:0,vy:0}));
const idx=Object.fromEntries(ns.map((n,i)=>[n.id,i]));const es=D.edges.filter(([a,b])=>a in idx&&b in idx).map(([a,b])=>[idx[a],idx[b]]);
const deg=ns.map(()=>0);es.forEach(([a,b])=>{deg[a]++;deg[b]++;});
const NS='http://www.w3.org/2000/svg';const gE=document.createElementNS(NS,'g'),gN=document.createElementNS(NS,'g');svg.append(gE,gN);
const lines=es.map(()=>{const l=document.createElementNS(NS,'line');l.setAttribute('stroke','var(--line)');gE.append(l);return l;});
const col=n=>orphan.has(n.id)?'var(--bad)':n.kind==='page'?'var(--page)':n.kind==='note'?'var(--note)':'var(--root)';
const dots=ns.map((n,i)=>{const g=document.createElementNS(NS,'g');g.style.cursor='pointer';const c=document.createElementNS(NS,'circle');c.setAttribute('r',n.kind==='note'?3.5:Math.min(12,5+Math.sqrt(deg[i])));c.setAttribute('fill',col(n));
const t=document.createElementNS(NS,'title');t.textContent=n.title+' ('+n.id+')';c.append(t);g.append(c);
if(n.kind!=='note'){const tx=document.createElementNS(NS,'text');tx.textContent=n.title.length>18?n.title.slice(0,18)+'…':n.title;tx.setAttribute('font-size','11');tx.setAttribute('fill','var(--ink)');tx.setAttribute('x',9);tx.setAttribute('y',4);g.append(tx);}
g.addEventListener('click',()=>{if(!moved)location.hash=encodeURI(n.id);});gN.append(g);return g;});
let drag=null,moved=false;gN.addEventListener('mousedown',e=>{const i=dots.indexOf(e.target.closest('g'));if(i>=0){drag=i;moved=false;}});
svg.addEventListener('mousemove',e=>{if(drag===null)return;const r=svg.getBoundingClientRect();ns[drag].x=e.clientX-r.left;ns[drag].y=e.clientY-r.top;moved=true;draw();});
window.addEventListener('mouseup',()=>{drag=null;setTimeout(()=>moved=false,0);});
function draw(){es.forEach(([a,b],k)=>{lines[k].setAttribute('x1',ns[a].x);lines[k].setAttribute('y1',ns[a].y);lines[k].setAttribute('x2',ns[b].x);lines[k].setAttribute('y2',ns[b].y);});
dots.forEach((g,i)=>g.setAttribute('transform',`translate(${ns[i].x},${ns[i].y})`));}
let it=0;const K=Math.sqrt(W*H/ns.length)*.55;
(function step(){for(let r=0;r<3;r++){for(let i=0;i<ns.length;i++){for(let j=i+1;j<ns.length;j++){let dx=ns[i].x-ns[j].x,dy=ns[i].y-ns[j].y,d2=dx*dx+dy*dy+.01,f=K*K/d2;
dx*=f*.02;dy*=f*.02;ns[i].vx+=dx;ns[i].vy+=dy;ns[j].vx-=dx;ns[j].vy-=dy;}}
es.forEach(([a,b])=>{const dx=ns[b].x-ns[a].x,dy=ns[b].y-ns[a].y,d=Math.sqrt(dx*dx+dy*dy)+.01,f=(d-K)/d*.02;ns[a].vx+=dx*f;ns[a].vy+=dy*f;ns[b].vx-=dx*f;ns[b].vy-=dy*f;});
ns.forEach((n,i)=>{if(i===drag)return;n.vx+=(W/2-n.x)*.002;n.vy+=(H/2-n.y)*.002;n.x+=Math.max(-8,Math.min(8,n.vx));n.y+=Math.max(-8,Math.min(8,n.vy));n.vx*=.6;n.vy*=.6;
n.x=Math.max(10,Math.min(W-10,n.x));n.y=Math.max(10,Math.min(H-10,n.y));});}
draw();if(++it<120)requestAnimationFrame(step);})();}
list();show(decodeURI(location.hash.slice(1))||'index.md');
</script></body></html>"""

if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
