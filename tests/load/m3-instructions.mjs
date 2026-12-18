// Project instructions editor, against a running labdesk server with the fake ACP agent.
// Usage: node m3-instructions.mjs <baseUrl> <token> <projectDir>
// Start the server with FAKE_ACP_CHUNKS=50 FAKE_ACP_CHUNK_MS=20 (a turn takes about 1 s).
// The project folder must start without AGENTS.md and CLAUDE.md.
import { existsSync, readFileSync, rmSync, writeFileSync } from 'node:fs'
import { join } from 'node:path'

const [base, token, project] = process.argv.slice(2)
const sleep = (ms) => new Promise((r) => setTimeout(r, ms))
const failures = []
const check = (ok, what) => { if (!ok) failures.push(what); console.log((ok ? 'ok   ' : 'FAIL ') + what) }
const frames = []
const ws = new WebSocket(base.replace(/^http/, 'ws') + '/ws', { headers: { cookie: `labdesk_token=${token}` } })
ws.onmessage = (m) => frames.push(JSON.parse(m.data))
await new Promise((r) => (ws.onopen = r))
const send = (o) => ws.send(JSON.stringify(o))
const until = async (pred, ms = 10000) => { const end = Date.now() + ms; while (Date.now() < end) { const f = frames.find(pred); if (f) return f; await sleep(20) } return null }
const mark = () => frames.length
const after = (m, p) => (f) => frames.indexOf(f) >= m && p(f)
const agents = join(project, 'AGENTS.md'), claude = join(project, 'CLAUDE.md')
rmSync(agents, { force: true }); rmSync(claude, { force: true })

let m = mark()
send({ type: 'new_session', project: 0 })
const sid = (await until(after(m, (f) => f.type === 'created'))).session

// 1) No file yet
m = mark()
send({ type: 'get_instructions', session: sid })
let f = await until(after(m, (x) => x.type === 'instructions'))
check(f && f.exists === false && f.text === '' && f.path.endsWith('AGENTS.md'), 'no file: empty, AGENTS.md offered')

// 2) Save, then read back (Windows line ends become \n)
m = mark()
send({ type: 'set_instructions', session: sid, text: '# 지침\r\n답은 한국어로.\r\n' })
const n = await until(after(m, (x) => x.type === 'notice'))
check(!!n && n.text.includes('저장'), 'save: notice')
check(existsSync(agents) && readFileSync(agents, 'utf8') === '# 지침\n답은 한국어로.\n', 'save: file written with \\n line ends')
m = mark()
send({ type: 'get_instructions', session: sid })
f = await until(after(m, (x) => x.type === 'instructions'))
check(f?.exists === true && f.text === '# 지침\n답은 한국어로.\n', 'read back: same text')

// 2b) Saving while a turn runs: the restart waits for the turn; the turn is not cut
send({ type: 'open', session: sid })
await until((x) => x.type === 'hello' && x.session.id === sid)
m = mark()
send({ type: 'send', session: sid, client_id: 'i1', text: 'long turn' })
await until(after(m, (x) => x.type === 'dispatch' && x.clientId === 'i1'))
send({ type: 'set_instructions', session: sid, text: 'rules v2' })
const busyNote = await until(after(m, (x) => x.type === 'notice'))
check(!!busyNote && busyNote.text.includes('끝나면'), 'save during a turn: applies after it')
const t1 = await until(after(m, (x) => x.type === 'event' && ['turn_end', 'send_failed'].includes(x.event.kind) && x.event.body.clientId === 'i1'))
check(t1?.event.body.stopReason === 'end_turn', 'running turn finished normally')
m = mark()
send({ type: 'send', session: sid, client_id: 'i2', text: 'after restart' })
const t2 = await until(after(m, (x) => x.type === 'event' && ['turn_end', 'send_failed'].includes(x.event.kind) && x.event.body.clientId === 'i2'))
check(t2?.event.body.stopReason === 'end_turn', 'next turn runs on the restarted agent')

// 2c) Saving while a review runs: the restart waits for the review, then happens.
// The caller checks the server log for the restart ("agent restarted" lines).
m = mark()
send({ type: 'review', session: sid })
await until(after(m, (x) => x.type === 'review_status' && x.running))
send({ type: 'set_instructions', session: sid, text: 'rules v3' })
const ctlNote = await until(after(m, (x) => x.type === 'notice'))
check(!!ctlNote && ctlNote.text.includes('끝나면'), `save during a review: applies after it (${ctlNote?.text?.slice(-30)})`)
await until(after(m, (x) => x.type === 'review_status' && !x.running))
await sleep(500)

// 2d) A file that is not UTF-8 is never replaced
writeFileSync(agents, Buffer.from([0xc7, 0xd1, 0xb1, 0xdb, 0x0a, 0xff, 0xfe]))
m = mark()
send({ type: 'get_instructions', session: sid })
f = await until(after(m, (x) => x.type === 'instructions'))
check(f?.exists === true && typeof f.error === 'string' && f.text === '', 'unreadable file: error, not "missing"')
m = mark()
send({ type: 'set_instructions', session: sid, text: 'replace it' })
const refused = await until(after(m, (x) => x.type === 'error'))
check(!!refused && readFileSync(agents).length === 7, 'unreadable file: save refused, file unchanged')

// 3) Only CLAUDE.md exists: that file is edited
rmSync(agents)
writeFileSync(claude, 'claude rules\n')
m = mark()
send({ type: 'get_instructions', session: sid })
f = await until(after(m, (x) => x.type === 'instructions'))
check(f?.path.endsWith('CLAUDE.md') && f.text === 'claude rules\n', 'only CLAUDE.md: it is shown')

// 4) Too long: refused
m = mark()
send({ type: 'set_instructions', session: sid, text: 'x'.repeat(200 * 1024) })
const err = await until(after(m, (x) => x.type === 'error'))
check(!!err && readFileSync(claude, 'utf8') === 'claude rules\n', 'too long: refused, file unchanged')

// 5) Unknown session: error
m = mark()
send({ type: 'get_instructions', session: 'no-such' })
check(!!(await until(after(m, (x) => x.type === 'error'))), 'unknown session: error')

rmSync(claude, { force: true })
ws.close()
console.log(failures.length ? `FAIL (${failures.length})` : 'PASS')
process.exit(failures.length ? 1 : 0)
