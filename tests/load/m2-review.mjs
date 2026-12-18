// Reviewer test against a running labdesk server that uses the fake ACP agent.
// Usage: node m2-review.mjs <baseUrl> <token>
// Start the server with FAKE_ACP_CHUNKS=30 FAKE_ACP_CHUNK_MS=20 (a turn takes about 0.6 s).
import { execSync } from 'node:child_process'

const [base, token] = process.argv.slice(2)
const sleep = (ms) => new Promise((r) => setTimeout(r, ms))
const failures = []
const check = (ok, what) => { if (!ok) failures.push(what); console.log((ok ? 'ok   ' : 'FAIL ') + what) }

const frames = []
const ws = new WebSocket(base.replace(/^http/, 'ws') + '/ws', { headers: { cookie: `labdesk_token=${token}` } })
ws.onmessage = (m) => {
  const f = JSON.parse(m.data)
  frames.push(f)
  // Approve every permission request in the main session.
  if (f.type === 'permission') ws.send(JSON.stringify({ type: 'permission_reply', session: f.session, perm_id: f.permId, option_id: 'allow' }))
}
await new Promise((r) => (ws.onopen = r))
const send = (o) => ws.send(JSON.stringify(o))
const until = async (pred, ms = 20000) => {
  const end = Date.now() + ms
  while (Date.now() < end) { const f = frames.find(pred); if (f) return f; await sleep(20) }
  throw new Error('timeout')
}
const mark = () => frames.length
const after = (m, pred) => (f) => frames.indexOf(f) >= m && pred(f)
const create = async () => { const m = mark(); send({ type: 'new_session', project: 0 }); return (await until(after(m, (f) => f.type === 'created'))).session }
const open = async (s) => { const m = mark(); send({ type: 'open', session: s }); return until(after(m, (f) => f.type === 'hello' && f.session.id === s)) }
const turn = async (s, id, text) => {
  send({ type: 'send', session: s, client_id: id, text })
  return until((f) => f.type === 'event' && f.event.kind === 'turn_end' && f.event.body.clientId === id)
}
const review = async (s) => {
  const m = mark()
  send({ type: 'review', session: s })
  return until(after(m, (f) => (f.type === 'event' && (f.event.kind === 'review' || f.event.kind === 'system')) || f.type === 'error'))
}
const reviewDone = (m) => until(after(m, (f) => f.type === 'review_status' && !f.running))

const s1 = await create()
const h1 = await open(s1)
check(h1.reviewing === false && typeof h1.session.options === 'object', 'hello carries review state and options')

// 1) Empty session: nothing to review
const empty = await review(s1)
check(empty.type === 'event' && empty.event.kind === 'system' && empty.event.body.text.includes('검토할 턴이 없습니다'), 'empty session: nothing to review')

// 2) A turn whose tool asks permission; the user approves
await turn(s1, 't1', '[perm] analyze the data')
const answer = frames.filter((f) => f.type === 'event' && f.event.kind === 'assistant').pop().event.body.text
check(answer.startsWith('perm=selected'), 'main session permission reaches the user')

// 3) Manual review: stored as a review event; the reviewer's permission request is refused
let m = mark()
const r1 = await review(s1)
check(r1.type === 'event' && r1.event.kind === 'review', 'review stored as a review event')
check(r1.event.body.text.startsWith('perm=cancelled'), 'reviewer permission request is refused automatically')
check(r1.event.body.text.includes('[plan]echo['), 'review session runs in plan mode (read-only)')
check(r1.event.body.text.includes('REVIEWER') && r1.event.body.text.includes('analyze the data'), 'reviewer got the rubric and the last turn')
check(r1.event.body.trigger === 'manual', 'trigger recorded')
await reviewDone(m)

// 4) Review while a turn runs is refused; a second review while one runs is refused
m = mark()
send({ type: 'send', session: s1, client_id: 't2', text: 'long task' })
await until(after(m, (f) => f.type === 'dispatch' && f.clientId === 't2'))
send({ type: 'review', session: s1 })
const busyErr = await until(after(m, (f) => f.type === 'error'))
check(busyErr.error.includes('작업이 끝난 뒤'), 'review refused while busy')
await until((f) => f.type === 'event' && f.event.kind === 'turn_end' && f.event.body.clientId === 't2')
await until(after(m, (f) => f.type === 'status' && f.session === s1 && !f.busy && f.queue.length === 0))
m = mark()
send({ type: 'review', session: s1 })
send({ type: 'review', session: s1 })
const dupErr = await until(after(m, (f) => f.type === 'error'))
check(dupErr.error.includes('이미 검토 중'), 'second review refused while one runs')
await reviewDone(m)

// 5) Review model option
m = mark()
send({ type: 'set_options', session: s1, options: { reviewModel: 'fake/b' } })
await until(after(m, (f) => f.type === 'options' && f.options.reviewModel === 'fake/b'))
const r2 = await review(s1)
check(r2.event?.body?.text?.includes('echo[fake/b]') && r2.event.body.model === 'fake/b', 'review uses the review model')
await reviewDone(m)

// 6) Automatic review after every turn (no hourly limit since 2026-12-05)
const s2 = await create()
await open(s2)
m = mark()
send({ type: 'set_options', session: s2, options: { autoReview: true } })
await until(after(m, (f) => f.type === 'options' && f.options.autoReview === true))
for (let i = 0; i < 5; i++) {
  const mm = mark()
  await turn(s2, `a${i}`, `auto ${i}`)
  await reviewDone(mm)
}
await sleep(1500)
const autoReviews = frames.filter((f) => f.type === 'event' && f.event.kind === 'review' && f.event.body.trigger === 'auto').length
check(autoReviews === 5, `automatic review after each of 5 turns (${autoReviews})`)
const reopened = await open(s2)
check(reopened.session.options.autoReview === true, 'options survive reopening')

// 7) Agent dies during a review: the review state clears (auto review off, so only the manual one runs)
m = mark()
send({ type: 'set_options', session: s2, options: { autoReview: false } })
await until(after(m, (f) => f.type === 'options' && f.options.autoReview === false))
await turn(s2, 'k1', 'one more')
await sleep(300)
m = mark()
send({ type: 'review', session: s2 })
await until(after(m, (f) => f.type === 'review_status' && f.running))
await sleep(150)
execSync('taskkill /F /IM fake-acp-agent.exe', { stdio: 'ignore' })
await reviewDone(m)
const failNote = await until(after(m, (f) => f.type === 'event' && f.event.kind === 'system' && f.event.body.text.includes('검토하지 못했습니다')))
check(!!failNote, 'agent exit during review: review state clears and a note is stored')
const r3 = await review(s2)
check(r3.type === 'event' && r3.event.kind === 'review', 'next review restarts the agent')

ws.close()
console.log(failures.length ? `FAIL (${failures.length})` : 'PASS')
process.exit(failures.length ? 1 : 0)
