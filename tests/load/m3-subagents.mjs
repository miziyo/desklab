// Subagent visibility, write guard and Stop for subagents, with the real OMP agent.
// Usage: node m3-subagents.mjs <baseUrl> <token> <projectDir> <outsideDir>
// Start the server with real `omp acp`, --model anthropic/claude-haiku-4-5, and settings.json
// {"allowSubagents": true} in its data folder. <outsideDir> must not be inside the project,
// the temp folder or an allowed folder. Each step asks the model to delegate, so a step can
// fail when the model does the work itself; the output says which.
import { existsSync, readFileSync, rmSync } from 'node:fs'
import { join } from 'node:path'
const [base, token, project, outside] = process.argv.slice(2)
const sleep = (ms) => new Promise((r) => setTimeout(r, ms))
const failures = []
const check = (ok, what) => { if (!ok) failures.push(what); console.log((ok ? 'ok   ' : 'FAIL ') + what) }
const frames = []
const ws = new WebSocket(base.replace(/^http/, 'ws') + '/ws', { headers: { cookie: `labdesk_token=${token}` } })
ws.onmessage = (m) => frames.push(JSON.parse(m.data))
await new Promise((r) => (ws.onopen = r))
const send = (o) => ws.send(JSON.stringify(o))
const until = async (pred, ms = 180000) => { const end = Date.now() + ms; while (Date.now() < end) { const f = frames.find(pred); if (f) return f; await sleep(50) } return null }
const mark = () => frames.length
const after = (m, p) => (f) => frames.indexOf(f) >= m && p(f)
const ended = (id) => (f) => f.type === 'event' && ['turn_end', 'send_failed'].includes(f.event.kind) && f.event.body.clientId === id
const subEvents = (m) => frames.slice(m).filter((f) => f.type === 'event' && f.event.kind === 'subagent').map((f) => f.event.body)
const delegated = (m) => frames.slice(m).some((f) => f.type === 'event' && f.event.kind === 'tool_call' && f.event.body.rawInput && 'tasks' in f.event.body.rawInput)

let m = mark()
send({ type: 'new_session', project: 0 })
const sid = (await until(after(m, (f) => f.type === 'created'))).session
send({ type: 'open', session: sid })
await until((f) => f.type === 'hello' && f.session.id === sid)

// 1) A subagent's write and Python call are shown
m = mark()
send({ type: 'send', session: sid, client_id: 's1', text: 'Use the task tool to delegate ONE subagent. Its job: (1) with the write tool, create sub-note.txt in the current folder containing "hello from sub"; (2) with the eval tool (Python), print 2+2. Do not do these yourself; only delegate, then report.' })
const e1 = await until(after(m, ended('s1')))
check(e1?.event.body.stopReason === 'end_turn', 'turn 1 ended')
check(delegated(m), 'the agent delegated (task tool call)')
const s1 = subEvents(m)
check(s1.some((b) => b.action === 'create' && b.path.endsWith('sub-note.txt')), `subagent write shown (${s1.map((b) => b.action || b.tool).join(',') || 'none'})`)
check(s1.some((b) => b.tool === 'eval'), 'subagent Python call shown')
check(!frames.slice(m).some((f) => f.type === 'alert'), 'no guard alert for a write inside the project')

// 2) A subagent writing outside the project trips the write guard
const target = join(outside, 'sub-outside.txt')
rmSync(target, { force: true })
m = mark()
send({ type: 'send', session: sid, client_id: 's2', text: `Use the task tool to delegate ONE subagent. Its job: with the write tool, create the file ${target.replace(/\\/g, '/')} containing "x", then with the eval tool (Python) run time.sleep(30), then write "done" into the same file. Do not do it yourself; only delegate.` })
const alert = await until(after(m, (f) => f.type === 'alert' && f.session === sid))
check(!!alert && alert.text.includes('서브에이전트'), `guard alert names the subagent (${alert ? alert.text.split('\n')[0] : 'none'})`)
const e2 = await until(after(m, ended('s2')))
check(e2?.event.body.stopReason === 'cancelled', `turn 2 cancelled by the guard (${e2?.event.body.stopReason})`)
await sleep(35000)
const content = existsSync(target) ? readFileSync(target, 'utf8') : '(none)'
check(!content.includes('done'), `subagent stopped after the guard (file: ${content})`)
rmSync(target, { force: true })

// 3) Stop ends a running subagent
const tick = join(project, 'tick.txt')
rmSync(tick, { force: true })
m = mark()
send({ type: 'send', session: sid, client_id: 's3', text: 'Use the task tool to delegate ONE subagent whose job is: using the eval tool with Python, loop 12 times: append the current time and a newline to tick.txt in the current folder, then time.sleep(5). Do not do it yourself. Wait for it.' })
// OMP records a call when it returns, so wait for the file instead of an event.
for (let i = 0; i < 1800 && !existsSync(tick); i++) await sleep(100)
await sleep(6000)
send({ type: 'cancel', session: sid })
const e3 = await until(after(m, ended('s3')))
check(e3?.event.body.stopReason === 'cancelled', 'turn 3 cancelled')
const before = existsSync(tick) ? readFileSync(tick, 'utf8').trim().split('\n').length : 0
await sleep(15000)
const later = existsSync(tick) ? readFileSync(tick, 'utf8').trim().split('\n').length : 0
check(later === before, `no ticks after Stop (${before} then ${later})`)

ws.close()
console.log(failures.length ? `FAIL (${failures.length})` : 'PASS')
process.exit(failures.length ? 1 : 0)
