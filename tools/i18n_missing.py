#!/usr/bin/env python3
"""Item 4-62 stage 4: list page texts (tx() and the fixed HTML) that have no English in
crates/core/web/i18n/en.json. Needs Node. Usage: python3 tools/i18n_missing.py"""
import re,json,subprocess,html
from html.parser import HTMLParser
H=re.compile(r'[\uac00-\ud7a3]')
import os,sys,tempfile
repo=os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
src=open(os.path.join(repo,'crates/core/web/index.html'),encoding='utf8').read()
lits=[]
i=0
while True:
    m=re.compile(r'\b(tx|sx)(\(|`)').search(src,i)
    if not m: break
    k=m.end()
    if m.group(2)=='(':
        q=src[k]
        if q not in "'\"`": i=k; continue
        j=k+1
        while src[j]!=q:
            j+= 2 if src[j]=='\\' else 1
        lit=src[k:j+1]
        if q=='`' and '${' in lit: lit=None
        if lit: lits.append(lit)
        i=j+1
    else:
        j=k; out=['`']; n=0
        while src[j]!='`':
            if src[j]=='\\': out.append(src[j:j+2]); j+=2; continue
            if src.startswith('${',j):
                d=1; j+=2
                while d:
                    c=src[j]
                    if c=='{': d+=1
                    elif c=='}': d-=1
                    elif c in "'\"`":
                        # skip nested string
                        q=c; j+=1
                        while src[j]!=q: j+= 2 if src[j]=='\\' else 1
                    j+=1
                out.append('{%d}'%n); n+=1; continue
            out.append(src[j]); j+=1
        out.append('`'); lits.append(''.join(out)); i=j+1
js='console.log(JSON.stringify(['+',\n'.join(lits)+']))'
tmp=os.path.join(tempfile.mkdtemp(),'ev.js'); open(tmp,'w',encoding='utf8').write(js)
vals=json.loads(subprocess.check_output(['node',tmp]))
keys=[v for v in vals if H.search(v)]
# static html
body=src[src.index('<body>'):]
body=re.sub(r'<script>.*?</script>','',body,flags=re.S)
class P(HTMLParser):
    def __init__(s): super().__init__(convert_charrefs=True); s.k=[]; s.skip=0
    def handle_starttag(s,t,a):
        if t in('style','script','svg'): s.skip+=1
        for n,v in a:
            if n in('title','placeholder','aria-label') and v and H.search(v): s.k.append(' '.join(v.split()))
    def handle_endtag(s,t):
        if t in('style','script','svg'): s.skip-=1
    def handle_data(s,d):
        if not s.skip and H.search(d): s.k.append(' '.join(d.split()))
p=P(); p.feed(body)
keys+=p.k
en=json.load(open(os.path.join(repo,'crates/core/web/i18n/en.json'),encoding='utf8'))
miss=sorted({k for k in keys if k not in en['ui'] and k not in en['server']})
for k in miss: print(json.dumps(k,ensure_ascii=False))
print(len(miss),'page texts without English', file=sys.stderr)
sys.exit(1 if miss else 0)
