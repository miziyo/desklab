// Write guard and emergency stop, against a running labdesk server with the fake ACP agent.
// Usage: node m2-guard.mjs <baseUrl> <token>
// Start the server with FAKE_ACP_CHUNKS=100 FAKE_ACP_CHUNK_MS=20 (a turn takes about 2 s).
const [base, token] = process.argv.slice(2)
const sleep = (ms) => new Promise((r) => setTimeout(r, ms))
const failures = []
const check = (ok, what) => { if (!ok) failures.push(what); console.log((ok ? 'ok   ' : 'FAIL ') + what) }
const frames = []
const ws = new WebSocket(base.replace(/^http/, 'ws') + '/ws', { headers: { cookie: `labdesk_token=${token}` } })
ws.onmessage = (m) => frames.push(JSON.parse(m.data))
await new Promise((r) => (ws.onopen = r))
const send = (o) => ws.send(JSON.stringify(o))
const until = async (pred, ms = 20000) => { const end = Date.now() + ms; while (Date.now() < end) { const f = frames.find(pred); if (f) return f; await sleep(20) } return null }
const mark = () => frames.length
const after = (m, p) => (f) => frames.indexOf(f) >= m && p(f)
const turnEnd = (id) => until((f) => f.type === 'event' && ['turn_end', 'send_failed'].includes(f.event.kind) && f.event.body.clientId === id)

let m = mark()
send({ type: 'new_session', project: 0 })
const sid = (await until(after(m, (f) => f.type === 'created'))).session
send({ type: 'open', session: sid })
await until((f) => f.type === 'hello' && f.session.id === sid)

// 1) Write inside the project folder: no alarm
m = mark()
send({ type: 'send', session: sid, client_id: 'g1', text: '[inside] write' })
const e1 = await turnEnd('g1')
check(e1.event.body.stopReason === 'end_turn' && !frames.slice(m).some((f) => f.type === 'alert'), 'write inside the project: no alarm')

// 2) Write outside: the turn stops, a warning is stored and broadcast
m = mark()
send({ type: 'send', session: sid, client_id: 'g2', text: '[outside] write' })
const e2 = await turnEnd('g2')
const alert = frames.slice(m).find((f) => f.type === 'alert')
const note = frames.slice(m).find((f) => f.type === 'event' && f.event.kind === 'system' && f.event.body.source === 'guard')
check(e2.event.body.stopReason === 'cancelled', `write outside: turn cancelled (${e2.event.body.stopReason})`)
check(!!alert && !!note && note.event.body.path.includes('labdesk-guard-test'), 'write outside: alarm and stored warning')

check(typeof note?.event.body.folder === 'string' && note.event.body.folder.length > 3, 'warning offers the folder to allow')

// 2b) Allowed folders: allowing the folder stops the alarm; removing it brings it back
const folder = note.event.body.folder
m = mark()
send({ type: 'add_allowed_folder', path: folder })
const added = await until(after(m, (f) => f.type === 'sessions' && (f.allowedFolders || []).length === 1))
check(!!added, `folder added to the allowed list (${added?.allowedFolders?.[0]})`)
m = mark()
send({ type: 'send', session: sid, client_id: 'g2b', text: '[outside] write' })
const e2b = await turnEnd('g2b')
check(e2b.event.body.stopReason === 'end_turn' && !frames.slice(m).some((f) => f.type === 'alert'), 'allowed folder: no alarm')
send({ type: 'remove_allowed_folder', path: added.allowedFolders[0] })
await until(after(m, (f) => f.type === 'sessions' && (f.allowedFolders || []).length === 0))
m = mark()
send({ type: 'send', session: sid, client_id: 'g2c', text: '[outside] write' })
const e2c = await turnEnd('g2c')
check(e2c.event.body.stopReason === 'cancelled', 'removed folder: alarm again')
for (const [label, path] of [['drive root', 'C:\\'], ['home folder', process.env.USERPROFILE], ['missing folder', 'C:\\no-such-folder-labdesk']]) {
  m = mark()
  send({ type: 'add_allowed_folder', path })
  const err = await until(after(m, (f) => f.type === 'error'), 5000)
  check(!!err, `refused: ${label} (${err?.error?.slice(0, 30)})`)
}

// 3) Guard off: no alarm
send({ type: 'set_write_guard', on: false })
await until(after(m, (f) => f.type === 'sessions' && f.writeGuard === false))
m = mark()
send({ type: 'send', session: sid, client_id: 'g3', text: '[outside] write' })
const e3 = await turnEnd('g3')
check(e3.event.body.stopReason === 'end_turn' && !frames.slice(m).some((f) => f.type === 'alert'), 'guard off: no alarm')
send({ type: 'set_write_guard', on: true })
await until(after(m, (f) => f.type === 'sessions' && f.writeGuard === true))

// 4) Emergency stop: running turn fails, queued message is dropped, next send restarts
m = mark()
send({ type: 'send', session: sid, client_id: 'k1', text: 'long' })
send({ type: 'send', session: sid, client_id: 'k2', text: 'queued' })
await until(after(m, (f) => f.type === 'dispatch' && f.clientId === 'k1'))
await sleep(200)
send({ type: 'emergency_stop' })
const notice = await until(after(m, (f) => f.type === 'notice' && f.text.includes('긴급 정지')))
const k1 = await turnEnd('k1'), k2 = await turnEnd('k2')
check(!!notice, 'emergency stop: notice broadcast')
check(k1?.event.kind === 'send_failed' && k2?.event.kind === 'send_failed' && k2.event.body.error.includes('긴급 정지'), 'emergency stop: running and queued messages fail')
const idle = await until(after(m, (f) => f.type === 'status' && f.session === sid && !f.busy && f.queue.length === 0))
check(!!idle, 'emergency stop: session not busy')
send({ type: 'send', session: sid, client_id: 'k3', text: 'after stop' })
const k3 = await turnEnd('k3')
check(k3?.event.body.stopReason === 'end_turn', 'next message restarts the agent')

ws.close()
console.log(failures.length ? `FAIL (${failures.length})` : 'PASS')
process.exit(failures.length ? 1 : 0)
