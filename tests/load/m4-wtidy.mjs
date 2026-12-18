// Item 4-49 stage 4: the weekly tidy request on a fake wiki (night run forced by
// LABDESK_DRIVE_TICK_NOW; keeper off). The fake agent puts pages whose summary says "중복" in one
// merge group and names pages whose summary says "낡은" for an index line.
// Usage: node m4-wtidy.mjs <base> <token> <wiki> <inbox> <data> <log>
import { existsSync, readFileSync, readdirSync } from 'node:fs'
const [base, token, wiki, inbox, data, log] = process.argv.slice(2)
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
const status = async () => { const m = mark(); send({ type: 'dream' }); return (await until(after(m, (f) => f.type === 'dream')))?.wikiTidy }

await until((f) => f.type === 'sessions')
send({ type: 'set_wiki', dir: wiki, inbox })
let y = await status()
check(y && !y.lastRun, 'nothing run yet')
const end = Date.now() + 180000
while (Date.now() < end && !(y?.lastRun > 0 && !y.busy)) { await sleep(3000); y = await status() }
check(y?.lastRun > 0 && !y.lastError && y.pages === 4 && y.events === 1, 'the weekly run ran: ' + JSON.stringify(y))
check(/합칠 묶음 1개 · 목차 줄 1개/.test(y.lastLine || ''), 'one merge group and one index line: ' + y.lastLine)
const asked = existsSync(log) ? readFileSync(log, 'utf8') : ''
check(/<<LABDESK-WIKI-TIDY>>/.test(asked) && /- c\.md · type result · status superseded/.test(asked) && /목차 줄: 가/.test(asked) && /제목: 중복 주제 A/.test(asked) && /절: 절 1/.test(asked), 'the question sums up every page (status, title, index line, sections)')
const events = readdirSync(inbox).filter((n) => /wiki_tidy_T6/.test(n))
const ev = events.length ? readFileSync(inbox + '/' + events[0], 'utf8') : ''
const src = /원자료 경로: (.+)/.exec(ev)?.[1]?.trim()
const ex = src && existsSync(src) ? readFileSync(src, 'utf8') : ''
check(events.length === 1 && /합칠 묶음 1개, 목차 줄 1개/.test(ev) && /지우지 않음/.test(ev), 'one T6 event: ' + events.join(', '))
check(/a\.md \+ b\.md → 남길 페이지 a\.md/.test(ex) && /- d\.md: fake: 목차 줄이 낡음/.test(ex) && /페이지 수: 4장 \(한도 150장\)/.test(ex), 'the excerpt names the group, the kept page, the index line and the page count')
const st = JSON.parse(readFileSync(data + '/wiki-tidy.json', 'utf8'))
check(st.asked.join() === 'a.md + b.md', 'the group is remembered (not asked again): ' + st.asked.join())

ws.close()
console.log(fails.length ? `\n${fails.length} FAILED` : '\nall passed')
process.exit(fails.length ? 1 : 0)
