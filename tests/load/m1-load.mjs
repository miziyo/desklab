// Milestone 1 load test against a running labdesk server.
// Usage: node m1-load.mjs <baseUrl> <token> [sends=20] [sessionId=main]
// Measures: session open time, older-page time, ack latency for N back-to-back sends,
// lost messages, duplicate handling, and server responsiveness (probe every 100 ms).

const [base, token, nArg, sessionArg] = process.argv.slice(2)
const SESSION = sessionArg ?? 'main'
const N = Number(nArg ?? 20)
const sleep = (ms) => new Promise((r) => setTimeout(r, ms))
const pct = (arr, p) => { const s = [...arr].sort((a, b) => a - b); return s[Math.min(s.length - 1, Math.floor(p * s.length))] }

// Responsiveness probe: an unauthenticated GET returns 401 without touching the store.
const probe = []
let probing = true
;(async () => {
  while (probing) {
    const t = performance.now()
    try { await (await fetch(base + '/', { signal: AbortSignal.timeout(10000) })).arrayBuffer() } catch {}
    probe.push(performance.now() - t)
    await sleep(100)
  }
})()

const wsUrl = base.replace(/^http/, 'ws') + '/ws'
const t0 = performance.now()
const ws = new WebSocket(wsUrl, { headers: { cookie: `labdesk_token=${token}` } })
const frames = []
let hello = null, helloAt = 0, helloBytes = 0
const acks = new Map()
const turnEnds = new Set()
const failures = []
let olderResolve = null
ws.onmessage = (m) => {
  const f = JSON.parse(m.data)
  if (f.type === 'sessions' && !hello) { ws.send(JSON.stringify({ type: 'open', session: SESSION })); return }
  if (f.type === 'hello') { hello = f; helloAt = performance.now(); helloBytes = m.data.length; return }
  if (f.type === 'ack') { const a = acks.get(f.clientId); if (a) a.push({ t: performance.now(), dup: f.duplicate, err: f.error }); return }
  if (f.type === 'older' && olderResolve) { olderResolve(f); return }
  if (f.type === 'event') {
    const e = f.event
    if (e.kind === 'turn_end' && e.body?.clientId) turnEnds.add(e.body.clientId)
    if (e.kind === 'send_failed') failures.push(e.body)
  }
  frames.push(f.type)
}
await new Promise((res, rej) => { ws.onopen = res; ws.onerror = (e) => rej(new Error('ws error ' + (e.message ?? ''))) })
while (!hello) await sleep(5)
const openMs = helloAt - t0

// Older page
const tOlder = performance.now()
const older = await new Promise((res) => { olderResolve = res; ws.send(JSON.stringify({ type: 'older', session: SESSION, before: hello.events[0].seq })) })
const olderMs = performance.now() - tOlder

// N back-to-back sends
const sent = []
for (let i = 0; i < N; i++) {
  const id = `load-${Date.now()}-${i}`
  acks.set(id, [])
  sent.push({ id, t: performance.now() })
  ws.send(JSON.stringify({ type: 'send', session: SESSION, client_id: id, text: `load test message ${i}` }))
}
// one duplicate of the first message
ws.send(JSON.stringify({ type: 'send', session: SESSION, client_id: sent[0].id, text: 'duplicate' }))

const deadline = performance.now() + 120000
while (performance.now() < deadline && sent.some((s) => !turnEnds.has(s.id))) await sleep(50)
await sleep(300)
probing = false
ws.close()

const ackMs = sent.map((s) => (acks.get(s.id)[0] ? acks.get(s.id)[0].t - s.t : Infinity))
const lost = sent.filter((s) => !turnEnds.has(s.id)).length
const dupAck = acks.get(sent[0].id)[1]
const result = {
  open: { ms: Math.round(openMs), helloKB: Math.round(helloBytes / 1024), events: hello.events.length, hasMore: hello.hasMore },
  olderPage: { ms: Math.round(olderMs), events: older.events.length, hasMore: older.hasMore },
  sends: {
    n: N,
    ackP50ms: Math.round(pct(ackMs, 0.5)),
    ackMaxMs: Math.round(Math.max(...ackMs)),
    under200ms: ackMs.filter((x) => x < 200).length,
    completedTurns: N - lost,
    lost,
    failures: failures.length,
    duplicateHandled: !!dupAck?.dup,
  },
  probe: { n: probe.length, p50ms: Math.round(pct(probe, 0.5)), p99ms: Math.round(pct(probe, 0.99)), maxMs: Math.round(Math.max(...probe)) },
}
console.log(JSON.stringify(result, null, 2))
const pass = openMs < 1000 && result.sends.under200ms === N && lost === 0 && result.sends.duplicateHandled && result.probe.maxMs <= 100
console.log(pass ? 'PASS' : 'FAIL')
process.exit(pass ? 0 : 1)
