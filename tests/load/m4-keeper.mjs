// Item 4-49 follow-up: a keeper session whose context passed 300k tokens is retired (kept, titled
// "(이전)") and a fresh keeper takes the next batch. The fake agent's context grows by
// FAKE_ACP_USED_STEP (200k) a turn; the automatic keeper is off (LABDESK_NO_KEEPER), so each
// batch starts with "위키 반영". A fake turn takes well under a second; each batch gets 5 s.
// Item 4-55: project 0 is a regular project outside the wiki folder, using the same fake agent.
// Usage: node m4-keeper.mjs <base> <token> <wiki> <inbox>
import { readdirSync } from 'node:fs'
const [base, token, wiki, inbox] = process.argv.slice(2)
const fails = []
const check = (ok, what) => { if (!ok) fails.push(what); console.log((ok ? 'ok   ' : 'FAIL ') + what) }
const sleep = (ms) => new Promise((r) => setTimeout(r, ms))
const frames = []
const ws = new WebSocket(base.replace(/^http/, 'ws') + '/ws', { headers: { cookie: `labdesk_token=${token}` } })
ws.onmessage = (m) => frames.push(JSON.parse(m.data))
await new Promise((r) => (ws.onopen = r))
const send = (o) => ws.send(JSON.stringify(o))
const lastSessions = () => [...frames].reverse().find((f) => f.type === 'sessions')?.sessions || []
const keepers = () => lastSessions().filter((s) => (s.title || '').startsWith('📚 위키 반영'))
const until = async (pred, ms = 30000) => { const end = Date.now() + ms; while (Date.now() < end) { if (pred()) return true; await sleep(100) } return false }

await until(() => frames.some((f) => f.type === 'sessions'))
send({ type: 'set_wiki', dir: wiki, inbox })
await sleep(500)
async function batch(label) {
  const before = frames.length
  send({ type: 'wiki_apply' })
  await sleep(5000)
  const err = frames.slice(before).find((f) => f.type === 'error')
  check(!err && keepers().some((s) => s.title === '📚 위키 반영'), label + ': sent to a keeper' + (err ? ' (' + err.error + ')' : ''))
}
await batch('batch 1')
const first = keepers().find((s) => s.title === '📚 위키 반영')?.id
await batch('batch 2 (same keeper, context 400k after it)')
check(keepers().filter((s) => s.title === '📚 위키 반영').map((s) => s.id).join() === first, 'batches 1 and 2 used one keeper')
await batch('batch 3 (fresh keeper)')
const k = keepers()
const old = k.find((s) => s.id === first)
const fresh = k.find((s) => s.title === '📚 위키 반영')
check(old?.title === '📚 위키 반영 (이전)', 'the long keeper is kept, titled "(이전)": ' + old?.title)
check(fresh && fresh.id !== first, 'a fresh keeper took batch 3: ' + fresh?.id)
check(k.length === 2, 'two keeper sessions in the list: ' + k.map((s) => s.title).join(' | '))

// The fake extractor only turns this marker into an event if the prompt has the new rule.
const from = frames.length
send({ type: 'new_session', project: 0 })
const created = () => frames.slice(from).find((f) => f.type === 'created')
await until(created)
const session = created()?.session
const marker = 'dream-rule-' + Date.now().toString(36)
let event, idle = false
if (session) {
  send({ type: 'open', session })
  await until(() => frames.slice(from).some((f) => f.type === 'hello' && f.session?.id === session))
  const sent = frames.length
  send({ type: 'send', session, client_id: marker, text: '위키 규칙 확인: ' + marker })
  const ended = () => frames.findIndex((f, i) => i >= sent && f.type === 'event' && f.session === session && f.event.kind === 'turn_end' && f.event.body.clientId === marker)
  idle = await until(() => ended() >= 0 && frames.slice(ended() + 1).some((f) => f.type === 'status' && f.session === session && !f.busy))
  if (idle) {
    send({ type: 'dream_run' })
    await until(() => (event = readdirSync(inbox).find((name) => name.endsWith('_T6_' + marker + '.md'))))
  }
}
check(!!event, 'Dreaming sent the linked-wiki result rule: ' + (event || `event missing (session=${session}, idle=${idle})`))

ws.close()
console.log(fails.length ? `\n${fails.length} FAILED` : '\nall passed')
process.exit(fails.length ? 1 : 0)
