// Thinking level (effort) per session, with the real OMP agent.
// Usage: node m3-effort.mjs <baseUrl> <token> <ompSessionsDir>
// Start the server with real `omp acp` and --model anthropic/claude-haiku-4-5.
// OMP writes each thinking level change into its session file; the test reads those entries.
import { readdirSync, readFileSync, statSync } from 'node:fs'
import { join } from 'node:path'
const [base, token, ompSessions] = process.argv.slice(2)
const sleep = (ms) => new Promise((r) => setTimeout(r, ms))
const failures = []
const check = (ok, what) => { if (!ok) failures.push(what); console.log((ok ? 'ok   ' : 'FAIL ') + what) }
const frames = []
const ws = new WebSocket(base.replace(/^http/, 'ws') + '/ws', { headers: { cookie: `labdesk_token=${token}` } })
ws.onmessage = (m) => frames.push(JSON.parse(m.data))
await new Promise((r) => (ws.onopen = r))
const send = (o) => ws.send(JSON.stringify(o))
const until = async (pred, ms = 60000) => { const end = Date.now() + ms; while (Date.now() < end) { const f = frames.find(pred); if (f) return f; await sleep(20) } return null }
const mark = () => frames.length
const after = (m, p) => (f) => frames.indexOf(f) >= m && p(f)
const started = Date.now()

// Thinking levels OMP stored in session files written since the test began.
function levels() {
  const out = []
  const walk = (dir) => {
    for (const name of readdirSync(dir)) {
      const p = join(dir, name)
      const st = statSync(p)
      if (st.isDirectory()) walk(p)
      else if (name.endsWith('.jsonl') && st.mtimeMs >= started - 1000) {
        for (const line of readFileSync(p, 'utf8').split('\n')) {
          if (!line.includes('thinking_level_change')) continue
          try { const e = JSON.parse(line); out.push(e.thinkingLevel ?? e.level ?? JSON.stringify(e)) } catch {}
        }
      }
    }
  }
  walk(ompSessions)
  return out
}

let m = mark()
send({ type: 'new_session', project: 0 })
const sid = (await until(after(m, (f) => f.type === 'created'))).session
send({ type: 'open', session: sid })
await until((f) => f.type === 'hello' && f.session.id === sid)

// 1) Pick "high" before the session has an agent session: stored, default for new sessions
m = mark()
send({ type: 'set_options', session: sid, options: { effort: 'high' } })
const opt = await until(after(m, (f) => f.type === 'options' && f.session === sid))
check(opt?.options.effort === 'high', 'effort stored in session options')
const list = await until(after(m, (f) => f.type === 'sessions'))
check(list?.defaultEffort === 'high', 'effort becomes the default for new sessions')

// 2) The first message attaches the session; the level applies then
m = mark()
send({ type: 'send', session: sid, client_id: 'e1', text: 'Reply with the single word: ok' })
const end1 = await until(after(m, (f) => f.type === 'event' && f.event.kind === 'turn_end' && f.event.body.clientId === 'e1'), 120000)
check(end1?.event.body.stopReason === 'end_turn', 'first turn ended')
await sleep(500)
check(levels().includes('high'), `OMP recorded level high (seen: ${levels().join(',') || '-'})`)

// 3) Change while attached: applies now
m = mark()
send({ type: 'set_options', session: sid, options: { effort: 'low' } })
await until(after(m, (f) => f.type === 'options' && f.options.effort === 'low'))
send({ type: 'send', session: sid, client_id: 'e2', text: 'Reply with the single word: ok' })
await until(after(m, (f) => f.type === 'event' && f.event.kind === 'turn_end' && f.event.body.clientId === 'e2'), 120000)
await sleep(500)
check(levels().at(-1) === 'low', `level changed to low while attached (last: ${levels().at(-1)})`)
check(!frames.slice(m).some((f) => f.type === 'error'), 'no error frames')

// 4) Unknown value is ignored
m = mark()
send({ type: 'set_options', session: sid, options: { effort: 'huge' } })
const o4 = await until(after(m, (f) => f.type === 'options'))
check(o4?.options.effort === 'low', 'unknown level ignored')

ws.close()
console.log(failures.length ? `FAIL (${failures.length})` : 'PASS')
process.exit(failures.length ? 1 : 0)
