// Item 4-49 stage 2: research folder documents into the wiki, on a fake Drive and wiki
// (LABDESK_DRIVE_TEST, the night run forced by LABDESK_DRIVE_TICK_NOW: the first check of the
// 5-minute loop, about a minute after start). The fake agent: "중요결과" in a document is worth
// an event (with a fact on line 1 and one on a line that is not there), "개인정보" is private.
// Usage: node m4-ingest.mjs <base> <token> <research> <wiki> <inbox> <data> <ingestLog>
import { existsSync, readFileSync, readdirSync } from 'node:fs'
const [base, token, research, wiki, inbox, data, ingestLog] = process.argv.slice(2)
const fails = []
const check = (ok, what) => { if (!ok) fails.push(what); console.log((ok ? 'ok   ' : 'FAIL ') + what) }
const sleep = (ms) => new Promise((r) => setTimeout(r, ms))
const frames = []
const ws = new WebSocket(base.replace(/^http/, 'ws') + '/ws', { headers: { cookie: `labdesk_token=${token}` } })
ws.onmessage = (m) => frames.push(JSON.parse(m.data))
await new Promise((r) => (ws.onopen = r))
const send = (o) => ws.send(JSON.stringify(o))
const until = async (pred, ms = 30000) => { const end = Date.now() + ms; while (Date.now() < end) { const f = frames.find(pred); if (f) return f; await sleep(50) } return null }
const mark = () => frames.length
const after = (m, p) => (f) => frames.indexOf(f) >= m && p(f)
const ingest = async () => { const m = mark(); send({ type: 'dream' }); return (await until(after(m, (f) => f.type === 'dream')))?.wikiIngest }

await until((f) => f.type === 'sessions')
send({ type: 'set_wiki', dir: wiki, inbox })
let g = await ingest()
check(g && !g.lastRun, 'nothing run yet')
const end = Date.now() + 180000
while (Date.now() < end && !(g?.lastRun > 0 && !g.busy)) { await sleep(3000); g = await ingest() }
check(g?.lastRun > 0 && !g.lastError, 'the night run ran: ' + JSON.stringify(g))
check(g.targets === 25 && g.done === 25, 'all 25 text documents looked at (csv left out): ' + g.targets + ' / ' + g.done)
check(g.known === 1 && g.events === 3 && g.queued === 3, 'known 1, 3 events (the night cap), 3 still waiting: ' + JSON.stringify({ k: g.known, e: g.events, q: g.queued }))
const st = JSON.parse(readFileSync(data + '/wiki-ingest.json', 'utf8')).docs
const by = (s) => Object.entries(st).filter(([, d]) => d.status === s).map(([r]) => r)
check(by('evented').length === 15 && by('skipped').sort().join('|') === '10_보고서/empty.md|16_백업/research_summary_20261017/cv.md', 'evented 15; skipped: the empty one and the résumé folder: ' + by('skipped').join(', '))
check(st['10_보고서/cited.md'].status === 'known' && st['10_보고서/개인.md'].value === 'private' && st['10_보고서/메모.txt'].value === 'low', 'cited known, private and low read')
check(st['10_보고서/listed.md'].pc_path === 'robot-pack/docs/listed.md', 'a listed (not cited) PC original is named: ' + st['10_보고서/listed.md'].pc_path)
const asked = existsSync(ingestLog) ? readFileSync(ingestLog, 'utf8') : ''
check(/<<LABDESK-WIKI-INGEST>>/.test(asked) && /\n1: 중요결과 \d+: 셀 전압 3\.5 V\n2: 둘째 줄\n/.test(asked) && /1: 배터리 메모/.test(asked) && /- \[fake\]\(pages\/fake\.md\)/.test(asked), 'the question: numbered lines, EUC-KR decoded, the wiki index')
check(!/중요결과 이력서|이미 인용된 문서/.test(asked), 'the résumé folder and the cited document were not sent')
const events = readdirSync(inbox).filter((n) => /wiki_ingest_\d+_T6/.test(n))
check(events.length === 3, 'three inbox events: ' + events.join(', '))
const ev = events.length ? readFileSync(inbox + '/' + events[0], 'utf8') : ''
const src = /원자료 경로: (.+)/.exec(ev)?.[1]?.trim()
const ex = src && existsSync(src) ? readFileSync(src, 'utf8') : ''
check(/T6/.test(ev) && /문서 5개/.test(ev) && (ex.match(/^## \d\. /gm) || []).length === 5, 'an event names 5 documents in its excerpt')
check(/L1: fake fact 3\.5 V \(조건: 25 °C\)/.test(ex) && !/L9999/.test(ex) && /원본 경로: .*배터리_연구_통합자료_2026/.test(ex), 'facts with lines in the document only, and the full path')

// The settings line
const m = mark(); send({ type: 'dream' })
const f = await until(after(m, (x) => x.type === 'dream'))
check(f?.wikiIngest?.events === 3, 'status frame has the ingest numbers')

ws.close()
console.log(fails.length ? `\n${fails.length} FAILED` : '\nall passed')
process.exit(fails.length ? 1 : 0)
