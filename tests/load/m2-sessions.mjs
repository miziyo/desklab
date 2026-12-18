// Milestone 2 session test against a running labdesk server that uses the fake ACP agent.
// Usage: node m2-sessions.mjs <baseUrl> <token> [readOnlySessionId]
// Start the server with FAKE_ACP_CHUNKS=30 FAKE_ACP_CHUNK_MS=20 so a turn takes about 0.6 s.
// Checks: create, auto title, rename, two sessions running at once, no cross-talk between
// sessions, cancel in one session does not stop the other, read-only imported sessions.

const [base, token, readOnlyId] = process.argv.slice(2)
const sleep = (ms) => new Promise((r) => setTimeout(r, ms))
const failures = []
const check = (ok, what) => { if (!ok) failures.push(what); console.log((ok ? 'ok   ' : 'FAIL ') + what) }

class Client {
  constructor(name) {
    this.name = name
    this.frames = []
    this.sessions = null
    this.waiters = []
  }
  async connect() {
    this.ws = new WebSocket(base.replace(/^http/, 'ws') + '/ws', { headers: { cookie: `labdesk_token=${token}` } })
    this.ws.onmessage = (m) => {
      const f = JSON.parse(m.data)
      f.at = performance.now()
      this.frames.push(f)
      if (f.type === 'sessions') this.sessions = f
      this.waiters = this.waiters.filter((w) => !w(f))
    }
    await new Promise((res, rej) => { this.ws.onopen = res; this.ws.onerror = rej })
    await this.until((f) => f.type === 'sessions')
  }
  send(obj) { this.ws.send(JSON.stringify(obj)) }
  until(pred, ms = 15000) {
    const hit = this.frames.find(pred)
    if (hit) return Promise.resolve(hit)
    return new Promise((res, rej) => {
      const t = setTimeout(() => rej(new Error(`${this.name}: timeout`)), ms)
      this.waiters.push((f) => (pred(f) ? (clearTimeout(t), res(f), true) : false))
    })
  }
  async create() {
    const mark = this.frames.length
    this.send({ type: 'new_session', project: 0 })
    const f = await this.until((f, i) => f.type === 'created' && this.frames.indexOf(f) >= mark)
    return f.session
  }
  async open(id) {
    this.send({ type: 'open', session: id })
    return this.until((f) => f.type === 'hello' && f.session.id === id)
  }
  events(kind) { return this.frames.filter((f) => f.type === 'event' && (!kind || f.event.kind === kind)) }
  turnEnd(clientId) { return this.until((f) => f.type === 'event' && f.event.kind === 'turn_end' && f.event.body.clientId === clientId, 30000) }
}

const a = new Client('A'), b = new Client('B'), watcher = new Client('W')
await Promise.all([a.connect(), b.connect(), watcher.connect()])
const sa = await a.create()
const sb = await b.create()
check(sa !== sb && sa.startsWith('s-'), 'two new sessions created')
await a.open(sa)
await b.open(sb)

// 1) Concurrent turns in two sessions
const send = (c, s, id, text) => c.send({ type: 'send', session: s, client_id: id, text })
send(a, sa, 'a1', 'alpha first message')
send(b, sb, 'b1', 'bravo first message')
const [ea, eb] = await Promise.all([a.turnEnd('a1'), b.turnEnd('b1')])
// Busy goes off right after the turn end is stored; wait for both status frames.
await Promise.all([sa, sb].map((s) => watcher.until((f) => f.type === 'status' && f.session === s && !f.busy && f.queue.length === 0 && watcher.frames.some((g) => g.type === 'status' && g.session === s && g.busy))))
const busyFrames = watcher.frames.filter((f) => f.type === 'status')
if (process.env.DEBUG_STATUS) console.log(busyFrames.map((f) => [f.session === sa ? 'A' : f.session === sb ? 'B' : '?', f.busy, f.queue.length, Math.round(f.at)].join(':')).join(' '))
const startA = busyFrames.find((f) => f.session === sa && f.busy)?.at
const startB = busyFrames.find((f) => f.session === sb && f.busy)?.at
const endA = busyFrames.find((f) => f.session === sa && !f.busy && f.at > startA)?.at
const endB = busyFrames.find((f) => f.session === sb && !f.busy && f.at > startB)?.at
check(startA < endB && startB < endA, `both sessions were busy at the same time (A ${Math.round(endA - startA)} ms, B ${Math.round(endB - startB)} ms)`)
check(ea.event.body.stopReason === 'end_turn' && eb.event.body.stopReason === 'end_turn', 'both turns ended normally')

// 2) No cross-talk
const textsA = a.events('assistant').map((f) => f.event.body.text).join(' ')
const textsB = b.events('assistant').map((f) => f.event.body.text).join(' ')
check(textsA.includes('alpha') && !textsA.includes('bravo'), 'A received only its own answer')
check(textsB.includes('bravo') && !textsB.includes('alpha'), 'B received only its own answer')
const strayA = a.frames.filter((f) => typeof f.session === 'string' && f.type !== 'status' && f.session !== sa)
if (strayA.length) console.log(JSON.stringify(strayA.slice(0, 2)))
check(!strayA.length, 'A got no session frames from B')
check(watcher.frames.every((f) => f.type !== 'event' && f.type !== 'chunk'), 'a client with no open session got no session frames')

// 3) Auto title and rename
await sleep(100)
const titleA = watcher.sessions.sessions.find((s) => s.id === sa)?.title
check(titleA === 'alpha first message', `auto title from first message (${titleA})`)
b.send({ type: 'rename', session: sb, title: '바꾼 이름' })
await watcher.until((f) => f.type === 'sessions' && f.sessions.find((s) => s.id === sb)?.title === '바꾼 이름')
check(true, 'rename reached other clients')
check(watcher.sessions.sessions[0].id === sa || watcher.sessions.sessions[0].id === sb, 'most recent sessions listed first')

// 4) Cancel one session only
send(a, sa, 'a2', 'alpha long task')
send(b, sb, 'b2', 'bravo long task')
await a.until((f) => f.type === 'dispatch' && f.clientId === 'a2')
await sleep(200)
a.send({ type: 'cancel', session: sa })
const [ca, cb] = await Promise.all([a.turnEnd('a2'), b.turnEnd('b2')])
check(ca.event.body.stopReason === 'cancelled', `cancelled session stopped (${ca.event.body.stopReason})`)
check(cb.event.body.stopReason === 'end_turn', `other session finished (${cb.event.body.stopReason})`)

// 5) Reopen shows stored history
const c = new Client('C')
await c.connect()
const h = await c.open(sa)
const kinds = h.events.map((e) => e.kind)
check(kinds.filter((k) => k === 'user').length === 2 && kinds.includes('assistant'), 'reopened session shows its history')
check(h.session.title === 'alpha first message' && h.session.readOnly === false, 'hello carries session info')

// 6) Unknown session and read-only session
c.send({ type: 'open', session: 'no-such-session' })
await c.until((f) => f.type === 'error' && f.session === 'no-such-session')
check(true, 'unknown session gives an error')
if (readOnlyId) {
  const r = await c.open(readOnlyId)
  check(r.session.readOnly === true, 'imported session is read-only')
  c.send({ type: 'send', session: readOnlyId, client_id: 'ro1', text: 'should be refused' })
  const ack = await c.until((f) => f.type === 'ack' && f.clientId === 'ro1')
  check(!!ack.error, 'send to read-only session refused')
}

// 7b) Model picker: list, apply to a running session, default for new sessions, unknown model refused
a.send({ type: 'models' })
const ml = await a.until((f) => f.type === 'models')
check(ml.options?.some((o) => o.value === 'fake/b'), `model list arrives (${ml.options?.length ?? 0} models)`)
a.send({ type: 'set_model', session: sa, model: 'fake/b' })
await a.until((f) => f.type === 'model' && f.session === sa && f.model === 'fake/b')
send(a, sa, 'a3', 'alpha after model change')
await a.turnEnd('a3')
const lastA = a.events('assistant').map((f) => f.event.body.text).pop()
check(lastA.includes('echo[fake/b]'), `agent uses the chosen model (${lastA.slice(0, 30)})`)
const sNew = await a.create()
await sleep(100)
const newModel = a.sessions.sessions.find((s) => s.id === sNew)?.model
check(newModel === 'fake/b', `new session starts with the last chosen model (${newModel})`)
a.send({ type: 'set_model', session: sa, model: 'no/such-model' })
const bad = await a.until((f) => f.type === 'error' && f.error === '알 수 없는 모델')
check(!!bad, 'unknown model refused')

// 7) A page from before the update sends without a session: it gets an error, not silence
c.send({ type: 'send', client_id: 'old1', text: 'old page' })
const oldAck = await c.until((f) => f.type === 'ack' && f.clientId === 'old1')
check(!!oldAck.error, 'old-format send gets an error ack')

for (const x of [a, b, c, watcher]) x.ws.close()
console.log(failures.length ? `FAIL (${failures.length})` : 'PASS')
process.exit(failures.length ? 1 : 0)
