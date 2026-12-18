// Agent dies while two sessions are busy. Usage: node m2-agent-exit.mjs <baseUrl> <token>
// Start the server with the fake agent and FAKE_ACP_CHUNKS=200 FAKE_ACP_CHUNK_MS=20 (4 s turns).
// Expects: one send_failed per running message, both sessions not busy, next send restarts the agent.
import { execSync } from 'node:child_process'
const [base, token] = process.argv.slice(2)
const sleep = (ms) => new Promise((r) => setTimeout(r, ms))
const frames = []
const ws = new WebSocket(base.replace(/^http/, 'ws') + '/ws', { headers: { cookie: `labdesk_token=${token}` } })
ws.onmessage = (m) => frames.push(JSON.parse(m.data))
await new Promise((r) => (ws.onopen = r))
const send = (o) => ws.send(JSON.stringify(o))
const until = async (pred, ms = 20000) => { const end = Date.now() + ms; while (Date.now() < end) { const f = frames.find(pred); if (f) return f; await sleep(20) } throw new Error('timeout') }
const ids = []
for (let i = 0; i < 2; i++) {
  const mark = frames.length
  send({ type: 'new_session', project: 0 })
  ids.push((await until((f) => f.type === 'created' && frames.indexOf(f) >= mark)).session)
}
// Subscribe to events of both sessions by opening each in turn is not possible on one socket;
// failures are checked from the store via a fresh open after the kill.
send({ type: 'send', session: ids[0], client_id: 'x0', text: 'long one' })
send({ type: 'send', session: ids[1], client_id: 'x1', text: 'long two' })
await until((f) => f.type === 'status' && f.session === ids[0] && f.busy)
await until((f) => f.type === 'status' && f.session === ids[1] && f.busy)
await sleep(500)
execSync('taskkill /F /IM fake-acp-agent.exe', { stdio: 'ignore' })
for (const s of ids) await until((f) => f.type === 'status' && f.session === s && !f.busy && f.queue.length === 0 && frames.indexOf(f) > frames.findIndex((g) => g.type === 'status' && g.session === s && g.busy))
let ok = true
for (const [i, s] of ids.entries()) {
  send({ type: 'open', session: s })
  const h = await until((f) => f.type === 'hello' && f.session.id === s)
  const failed = h.events.filter((e) => e.kind === 'send_failed' && e.body.clientId === 'x' + i).length
  const ended = h.events.filter((e) => e.kind === 'turn_end').length
  console.log(`session ${i}: send_failed=${failed} turn_end=${ended} busy=${h.busy}`)
  if (failed !== 1 || ended !== 0 || h.busy) ok = false
}
// Next send restarts the agent and completes
send({ type: 'send', session: ids[1], client_id: 'after', text: 'after restart' })
const done = await until((f) => f.type === 'event' && f.event.kind === 'turn_end' && f.event.body.clientId === 'after', 30000)
console.log('after restart:', done.event.body.stopReason)
if (done.event.body.stopReason !== 'end_turn') ok = false
ws.close()
console.log(ok ? 'PASS' : 'FAIL')
process.exit(ok ? 0 : 1)
