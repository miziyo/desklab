// Item 4-49 stage 3: the wiki's claims against their cited lines, on a fake LAB folder and wiki
// (night run forced by LABDESK_DRIVE_TICK_NOW; the keeper off by LABDESK_NO_KEEPER). The fake
// agent flags claims with "틀린주장". The suspicion goes to the keeper as one T4 event.
// Usage: node m4-check.mjs <base> <token> <wiki> <inbox> <data> <checkLog>
import { existsSync, readFileSync, readdirSync } from 'node:fs'
const [base, token, wiki, inbox, data, checkLog] = process.argv.slice(2)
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
const status = async () => { const m = mark(); send({ type: 'dream' }); return (await until(after(m, (f) => f.type === 'dream')))?.wikiCheck }

await until((f) => f.type === 'sessions')
send({ type: 'set_wiki', dir: wiki, inbox })
let k = await status()
check(k && !k.lastRun, 'nothing run yet')
const end = Date.now() + 180000
while (Date.now() < end && !(k?.lastRun > 0 && !k.busy)) { await sleep(3000); k = await status() }
check(k?.lastRun > 0 && !k.lastError, 'the night run ran: ' + JSON.stringify(k))
check(k.claims === 3 && k.done === 3 && k.flagged === 1, 'three claims (superseded page, slide ref, missing file and code left out), one suspected: ' + JSON.stringify({ c: k.claims, d: k.done, f: k.flagged }))
const asked = existsSync(checkLog) ? readFileSync(checkLog, 'utf8') : ''
check(/<<LABDESK-WIKI-CHECK>>/.test(asked) && /> ?3: 용량 5 Ah/.test(asked) && / 2: 전압 3\.5 V/.test(asked) && /\(개정 표시 줄\) 5: 개정 1: 용량은 4\.8 Ah로 정정/.test(asked), 'cited lines marked, context and the revision line shown')
check(/raw_snapshot\/x\.md#L1/.test(asked) && /LAB\/reports\/y\.md#L2/.test(asked) && /y 둘째 줄 7/.test(asked), 'a table row with two refs: both sources read (wiki copy and LAB root)')
check(!/틀린주장 옛 값|슬라이드만|없는 파일|코드 \[/.test(asked), 'superseded page, slide-only ref, missing file and code block not asked')
const lines = existsSync(data + '/wiki-check-findings.jsonl') ? readFileSync(data + '/wiki-check-findings.jsonl', 'utf8').trim().split('\n').map((l) => JSON.parse(l)) : []
check(lines.length === 1 && lines[0].flag.page === 'a.md' && lines[0].flag.line === 9 && lines[0].flag.kind === 'condition' && /틀린주장/.test(lines[0].flag.claim), 'the finding names page, line, kind and claim: ' + JSON.stringify(lines[0]?.flag))
const events = readdirSync(inbox).filter((n) => /wiki_check_\d+_T4/.test(n))
const ev = events.length ? readFileSync(inbox + '/' + events[0], 'utf8') : ''
const src = /원자료 경로: (.+)/.exec(ev)?.[1]?.trim()
const ex = src && existsSync(src) ? readFileSync(src, 'utf8') : ''
check(events.length === 1 && /T4 \(정정 의심/.test(ev) && /주장 1개/.test(ev) && /변경 없음/.test(ev), 'one T4 event, worded as a suspicion: ' + events.join(', '))
check(/pages\/a\.md L9 \(condition\)/.test(ex) && /틀린주장 용량 5 Ah/.test(ex) && /의심입니다\. 정정이 아닙니다/.test(ex) && />3: 용량 5 Ah/.test(ex), 'the excerpt has page, line, claim and the cited lines')
const k2 = await status()
check(k2.sent === 1, 'status: one sent to the keeper')
const st = JSON.parse(readFileSync(data + '/wiki-check.json', 'utf8'))
check(Object.keys(st.seen).length === 3 && Object.keys(st.flagged).length === 1, 'state: three read, one flagged')

ws.close()
console.log(fails.length ? `\n${fails.length} FAILED` : '\nall passed')
process.exit(fails.length ? 1 : 0)
