// Stored model refusal and failed-prompt dispatch. Do not run against the installed app.
// Launcher: bash tests/load/run-model-refused.sh (plain OMP fake, isolated project/data).
// Usage: node m4-model-refused.mjs <baseUrl> <token> <projectDir>
// Server: --model fake/removed, FAKE_ACP_MODELS=fake/a,fake/b,
// FAKE_ACP_CHUNKS=30 FAKE_ACP_CHUNK_MS=20 FAKE_ACP_USED_STEP=100000.
// No new error marker: [goal-fake:<dir>] consumes steps.txt; `x <text>` fails the prompt.
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs'
import { join, resolve } from 'node:path'

const [base, token, project] = process.argv.slice(2)
const sleep = (ms) => new Promise((r) => setTimeout(r, ms))
const failures = []
const check = (ok, what) => { if (!ok) failures.push(what); console.log((ok ? 'ok   ' : 'FAIL ') + what) }
const frames = []
const ws = new WebSocket(base.replace(/^http/, 'ws') + '/ws', { headers: { cookie: `labdesk_token=${token}` } })
ws.onmessage = (m) => frames.push(JSON.parse(m.data))
await new Promise((res, rej) => { ws.onopen = res; ws.onerror = rej })
const send = (o) => ws.send(JSON.stringify(o))
const mark = () => frames.length
const after = (m, pred) => (f) => frames.indexOf(f) >= m && pred(f)
const until = async (pred, ms = 20000) => {
  const end = Date.now() + ms
  while (Date.now() < end) { const f = frames.find(pred); if (f) return f; await sleep(20) }
  throw new Error('timeout: ' + pred.toString())
}
const create = async () => { const m = mark(); send({ type: 'new_session', project: 0 }); return (await until(after(m, (f) => f.type === 'created'))).session }
const open = async (s) => { const m = mark(); send({ type: 'open', session: s }); return until(after(m, (f) => f.type === 'hello' && f.session.id === s)) }
const options = async (s, options) => {
  const m = mark()
  send({ type: 'set_options', session: s, options })
  return until(after(m, (f) => f.type === 'options' && f.session === s))
}
const event = (kind, id) => (f) => f.type === 'event' && f.event.kind === kind && f.event.body.clientId === id
const events = (s, m = 0) => frames.slice(m).filter((f) => f.type === 'event' && f.session === s).map((f) => f.event)
const idle = (s, m) => until(after(m, (f) => f.type === 'status' && f.session === s && !f.busy))
const fixture = mkdtempSync(join(resolve(project), 'model-refused-'))

try {
  // --model seeds the stored choice before the fake advertises its smaller model list.
  const s = await create()
  let h = await open(s)
  check(h.session.agent === 'omp' && h.session.model === 'fake/removed', `stored OMP model: ${h.session.agent} / ${h.session.model}`)
  await options(s, { autoReview: true, autoFix: true })
  let m = mark()
  send({ type: 'send', session: s, client_id: 'missing-model', text: 'must not answer on the default model' })
  const failed = await until(after(m, event('send_failed', 'missing-model')))
  let status = await idle(s, frames.indexOf(failed))
  check(status.failed === true, `refused model marks session failed: ${status.failed}`)
  const expected = 'OMP에 fake/removed 모델이 없어 멈췄습니다. 모델 칩에서 모델을 다시 고르세요. 다른 하네스의 모델을 고르면 이 세션이 그 하네스로 옮겨집니다.'
  check(events(s, m).some((e) => e.kind === 'system' && e.body.text === expected), `model refusal system line: ${events(s, m).find((e) => e.body.text === expected)?.body.text}`)
  check(failed.event.body.error.includes('에이전트를 시작하지 못했습니다'), `attach failure: ${failed.event.body.error}`)
  await sleep(1600)
  h = await open(s)
  check(h.session.model === 'fake/removed' && h.events.filter((e) => e.kind === 'send_failed').length === 1, `stored model kept, one failure: ${h.session.model} / ${h.events.filter((e) => e.kind === 'send_failed').length}`)
  check(!h.events.some((e) => ['assistant', 'turn_end', 'review'].includes(e.kind)) && !h.live.assistant, `no fallback answer, end or review: ${h.events.map((e) => e.kind).join(',')}`)
  check(!frames.slice(m).some((f) => f.type === 'review_status' && f.session === s && f.running), 'no review started after attach failure: 0')

  // Picking a listed model must attach afresh after the refused session was closed.
  await options(s, { autoReview: false, autoFix: false })
  m = mark()
  send({ type: 'set_model', session: s, model: 'fake/b' })
  await until(after(m, (f) => f.type === 'model' && f.session === s && f.model === 'fake/b'))
  send({ type: 'send', session: s, client_id: 'model-recovered', text: 'answer on the selected model' })
  const recovered = await until(after(m, event('turn_end', 'model-recovered')))
  // The status after this turn's end, not an older one from before the send.
  status = await idle(s, frames.indexOf(recovered))
  const answer = events(s, m).filter((e) => e.kind === 'assistant').map((e) => e.body.text).join('')
  check(answer.includes('echo[fake/b]') && !status.failed, `model reselection recovers: failed=${status.failed}, ${answer.slice(0, 80)}`)

  // Error comes after streamed text and usage, as with an HTTP 402 in a real turn.
  // A second step would let an incorrectly started review finish and request a fix.
  writeFileSync(join(fixture, 'steps.txt'), 'x HTTP 402 fake no credits\n-\n')
  const broken = await create()
  await open(broken)
  const opt = await options(broken, { autoReview: true, autoFix: true, reviewModel: 'fake/b', contextLimit: 100000 })
  check(opt.options.autoReview && opt.options.autoFix && opt.options.contextLimit === 100000, `error test options: ${JSON.stringify(opt.options)}`)
  m = mark()
  send({ type: 'send', session: broken, client_id: 'prompt-error', text: `[verdict-fix] [goal-fake:${fixture}]` })
  await until(after(m, (f) => f.type === 'dispatch' && f.clientId === 'prompt-error'))
  send({ type: 'send', session: broken, client_id: 'behind-error', text: 'must wait for the failed message' })
  await until(after(m, (f) => f.type === 'status' && f.session === broken && f.busy && f.queue.includes('behind-error')))
  const error = await until(after(m, event('send_failed', 'prompt-error')))
  status = await idle(broken, frames.indexOf(error))
  check(error.event.body.error.includes('HTTP 402'), `prompt failed: ${error.event.body.error}`)
  check(status.failed && status.paused && status.queue.includes('behind-error'), `queue paused, session failed: ${JSON.stringify(status)}`)
  await sleep(2500)
  h = await open(broken)
  const evs = h.events
  const count = (kind) => evs.filter((e) => e.kind === kind).length
  check(evs.filter((e) => e.kind === 'send_failed' && e.body.clientId === 'prompt-error').length === 1 && count('turn_end') === 0, `one prompt failure, no successful end: failures=${count('send_failed')}, ends=${count('turn_end')}`)
  check(count('review') === 0 && !frames.slice(m).some((f) => f.type === 'review_status' && f.session === broken && f.running), `no review started or stored: reviews=${count('review')}`)
  const fixes = evs.filter((e) => e.kind === 'user' && (e.clientId || '').startsWith('fix-'))
  check(fixes.length === 0 && count('user') === 2, `no automatic fix message: fixes=${fixes.length}, users=${count('user')}`)
  const compacts = evs.filter((e) => e.kind === 'system' && (e.body.source === 'compact' || (e.body.source === 'control' && e.body.text.startsWith('/compact'))))
  const usage = [...frames.slice(m)].reverse().find((f) => f.type === 'usage' && f.session === broken)
  check(usage?.update.used >= 100000 && compacts.length === 0, `failed turn skips compaction above limit: used=${usage?.update.used}, compacts=${compacts.length}`)
  const steps = readFileSync(join(fixture, 'step'), 'utf8').trim()
  check(h.paused && h.queue.includes('behind-error') && steps === '1' && !frames.slice(m).some((f) => f.type === 'dispatch' && f.clientId === 'behind-error'), `queued message stays waiting: paused=${h.paused}, queue=${h.queue}, fake prompts=${steps}`)

  // Positive control: the same fake and options can review and auto-fix a successful turn.
  const good = await create()
  await open(good)
  await options(good, { autoReview: true, autoFix: true, reviewModel: 'fake/b' })
  m = mark()
  send({ type: 'send', session: good, client_id: 'review-control', text: '[verdict-fix] successful turn' })
  await until(after(m, event('turn_end', 'review-control')))
  const review = await until(after(m, (f) => f.type === 'event' && f.session === good && f.event.kind === 'review' && f.event.body.trigger === 'auto'))
  const fix = await until(after(m, (f) => f.type === 'event' && f.session === good && f.event.kind === 'user' && f.event.clientId?.startsWith('fix-')))
  await until(after(m, event('turn_end', fix.event.clientId)))
  check(review.event.body.text.includes('수정 필요') && !!fix, `successful turn still reviews and auto-fixes: review=${review.event.seq}, fix=${fix.event.clientId}`)
} finally {
  ws.close()
  rmSync(fixture, { recursive: true, force: true })
}
console.log(failures.length ? `FAIL (${failures.length})` : 'PASS')
process.exit(failures.length ? 1 : 0)
