// Queue pause on stop, resume, clear, unqueue, and emergency stop.
// Usage: node m3-schedule.mjs <baseUrl> <token>
// Start the server with the fake agent and FAKE_ACP_CHUNKS=50 FAKE_ACP_CHUNK_MS=20 (1 s turns).
const [base, token] = process.argv.slice(2)
const sleep = (ms) => new Promise((r) => setTimeout(r, ms))
const failures = []
const check = (ok, what) => { if (!ok) failures.push(what); console.log((ok ? 'ok   ' : 'FAIL ') + what) }
const frames = []
const ws = new WebSocket(base.replace(/^http/, 'ws') + '/ws', { headers: { cookie: `labdesk_token=${token}` } })
ws.onmessage = (m) => frames.push(JSON.parse(m.data))
await new Promise((r) => (ws.onopen = r))
const send = (o) => ws.send(JSON.stringify(o))
const until = async (pred, ms = 20000) => { const end = Date.now() + ms; while (Date.now() < end) { const f = frames.find(pred); if (f) return f; await sleep(10) } return null }
const mark = () => frames.length
const after = (m, p) => (f) => frames.indexOf(f) >= m && p(f)
const ended = (id) => (f) => f.type === 'event' && ['turn_end', 'send_failed'].includes(f.event.kind) && f.event.body.clientId === id

let m = mark()
send({ type: 'new_session', project: 0 })
const sid = (await until(after(m, (f) => f.type === 'created'))).session
send({ type: 'open', session: sid })
await until((f) => f.type === 'hello' && f.session.id === sid)

// 1) Stop the running message while two wait: the queue pauses
m = mark()
send({ type: 'send', session: sid, client_id: 'q1', text: 'first' })
send({ type: 'send', session: sid, client_id: 'q2', text: 'second' })
send({ type: 'send', session: sid, client_id: 'q3', text: 'third' })
await until(after(m, (f) => f.type === 'chunk' && f.session === sid))
send({ type: 'cancel', session: sid })
const e1 = await until(after(m, ended('q1')))
check(e1?.event.body.stopReason === 'cancelled', 'first message stopped')
const paused = await until(after(m, (f) => f.type === 'status' && f.session === sid && f.paused && !f.busy))
check(!!paused && paused.queue.join() === 'q2,q3', 'queue paused with the two waiting')
const note = await until(after(m, (f) => f.type === 'event' && f.event.kind === 'system' && f.event.body.source === 'queue'))
check(!!note && note.event.body.text.includes('2개'), 'pause note stored')
await sleep(1500)
check(!frames.slice(m).some((f) => f.type === 'dispatch' && f.clientId === 'q2'), 'nothing runs while paused')

// 2) Resume: the rest runs
m = mark()
send({ type: 'resume_queue', session: sid })
const e2 = await until(after(m, ended('q2')))
const e3 = await until(after(m, ended('q3')))
check(e2?.event.body.stopReason === 'end_turn' && e3?.event.body.stopReason === 'end_turn', 'resume runs the waiting messages')

// 3) Clear: waiting messages are cancelled
m = mark()
send({ type: 'send', session: sid, client_id: 'c1', text: 'run' })
send({ type: 'send', session: sid, client_id: 'c2', text: 'wait 1' })
send({ type: 'send', session: sid, client_id: 'c3', text: 'wait 2' })
await until(after(m, (f) => f.type === 'chunk' && f.session === sid))
send({ type: 'cancel', session: sid })
await until(after(m, (f) => f.type === 'status' && f.session === sid && f.paused))
send({ type: 'clear_queue', session: sid })
const c2 = await until(after(m, ended('c2')))
const c3 = await until(after(m, ended('c3')))
check(c2?.event.kind === 'send_failed' && c3?.event.kind === 'send_failed', 'clear cancels the waiting messages')
const unpaused = await until(after(m, (f) => f.type === 'status' && f.session === sid && !f.paused && f.queue.length === 0))
check(!!unpaused, 'queue empty and not paused')

// 3b) Paused, then each waiting message cancelled one by one: the pause ends with them
m = mark()
send({ type: 'send', session: sid, client_id: 'u1', text: 'run' })
send({ type: 'send', session: sid, client_id: 'u2', text: 'wait 1' })
send({ type: 'send', session: sid, client_id: 'u3', text: 'wait 2' })
await until(after(m, (f) => f.type === 'chunk' && f.session === sid))
send({ type: 'cancel', session: sid })
await until(after(m, (f) => f.type === 'status' && f.session === sid && f.paused && !f.busy))
send({ type: 'unqueue', session: sid, client_id: 'u2' })
send({ type: 'unqueue', session: sid, client_id: 'u3' })
check(!!(await until(after(m, (f) => f.type === 'status' && f.session === sid && !f.paused && f.queue.length === 0))), 'unqueue of the last waiting message ends the pause')
m = mark()
send({ type: 'send', session: sid, client_id: 'u4', text: 'after unqueue' })
check((await until(after(m, ended('u4'))))?.event.body.stopReason === 'end_turn', 'next message runs without pressing resume')

// 3c) Paused, then emergency stop: the next message runs
m = mark()
send({ type: 'send', session: sid, client_id: 'x1', text: 'run' })
send({ type: 'send', session: sid, client_id: 'x2', text: 'wait' })
await until(after(m, (f) => f.type === 'chunk' && f.session === sid))
send({ type: 'cancel', session: sid })
await until(after(m, (f) => f.type === 'status' && f.session === sid && f.paused && !f.busy))
send({ type: 'emergency_stop' })
await until(after(m, (f) => f.type === 'notice' && f.text.includes('긴급 정지')))
m = mark()
send({ type: 'send', session: sid, client_id: 'x3', text: 'after stop' })
check((await until(after(m, ended('x3'))))?.event.body.stopReason === 'end_turn', 'after emergency stop the next message runs')

ws.close()
console.log(failures.length ? `FAIL (${failures.length})` : 'PASS')
process.exit(failures.length ? 1 : 0)
