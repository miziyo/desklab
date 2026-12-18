// Reviewer-only: isolated OMP fake, never the installed app. Do not run as a coding worker.
// Usage: node tests/load/m4-fixloop.mjs <base> <token>
// Launcher: bash tests/load/run-fixloop.sh [port]. Fake: 6 chunks, 20 ms per chunk.
// [fixloop-write:<filename>] enables real writes on automatic fix turns in that session.
import { randomUUID } from 'node:crypto'
import { readFileSync } from 'node:fs'
import { join } from 'node:path'

const [base, token] = process.argv.slice(2)
if (!base || !token) throw new Error('Usage: m4-fixloop.mjs <base> <token>')
const sleep = (ms) => new Promise((r) => setTimeout(r, ms))
const failures = []
const check = (ok, what) => { if (!ok) failures.push(what); console.log((ok ? 'ok   ' : 'FAIL ') + what) }
const frames = []
const ws = new WebSocket(base.replace(/^http/, 'ws') + '/ws', { headers: { cookie: `labdesk_token=${token}` } })
ws.onmessage = (m) => frames.push(JSON.parse(m.data))
await Promise.race([
  new Promise((res, rej) => { ws.onopen = res; ws.onerror = rej }),
  sleep(10000).then(() => { throw new Error('websocket open timeout') }),
])
const send = (o) => ws.send(JSON.stringify(o))
const until = async (pred, ms = 30000) => {
  const end = Date.now() + ms
  while (Date.now() < end) { const f = frames.find(pred); if (f) return f; await sleep(20) }
  throw new Error('timeout: ' + pred.toString())
}
const after = (m, pred) => (f) => frames.indexOf(f) >= m && pred(f)
const event = (s, kind) => (f) => f.type === 'event' && f.session === s && f.event.kind === kind
const open = async (s) => {
  const m = frames.length
  send({ type: 'open', session: s })
  return until(after(m, (f) => f.type === 'hello' && f.session.id === s))
}
const options = async (s, options) => {
  const m = frames.length
  send({ type: 'set_options', session: s, options })
  return until(after(m, (f) => f.type === 'options' && f.session === s))
}
const turn = async (s, id, text) => {
  const m = frames.length
  send({ type: 'send', session: s, client_id: id, text })
  await until(after(m, (f) => event(s, 'turn_end')(f) && f.event.body.clientId === id))
  await until(after(m, (f) => f.type === 'status' && f.session === s && !f.busy))
}
const noProgress = '🔍 고친 것 없이 같은 지적이 남아 자동 수정을 멈췄습니다. 검토 카드를 보고 직접 정하세요.'
const cap = "🔍 이 메시지에 자동 수정 요청을 이미 10번 했습니다. 더 고치려면 검토 카드의 '이대로 수정 요청'을 누르세요."

try {
  for (const writes of [false, true]) {
    const unique = `fixloop-${writes ? 'writes' : 'text'}-${randomUUID()}`
    let m = frames.length
    send({ type: 'new_session', project: 0 })
    const s = (await until(after(m, (f) => f.type === 'created'))).session
    const h = await open(s)
    check(h.session.agent === 'omp', `${unique}: OMP fake=${h.session.agent}`)
    await options(s, { autoReview: false, autoFix: false, reviewModel: 'fake/b' })
    const file = `${unique}.txt`
    const proposal = `${unique}: 이 파일에 결과를 정리하겠습니다. ${writes ? `[fixloop-write:${file}]` : ''}`
    await turn(s, `${unique}-proposal`, proposal)
    await options(s, { autoReview: true, autoFix: true })
    m = frames.length
    const requestId = `${unique}-approval`
    await turn(s, requestId, '[verdict-fix] 그렇게 해')
    const expected = writes ? cap : noProgress
    const stopped = await until(after(m, (f) => event(s, 'system')(f) && f.event.body.source === 'autofix' && f.event.body.text === expected), 60000)
    await until(after(frames.indexOf(stopped), (f) => f.type === 'review_status' && f.session === s && !f.running))
    // Wait beyond several fake turns to catch an accidentally queued second/eleventh fix.
    await sleep(1500)
    const stored = await open(s)
    // Count the live event frames: the hello frame of `open` holds only the newest events.
    const evs = frames.slice(m).filter((f) => f.type === 'event' && f.session === s).map((f) => f.event)
    const fixes = evs.filter((e) => e.kind === 'user' && e.clientId?.startsWith('fix-'))
    const reviews = evs.filter((e) => e.kind === 'review')
    const count = writes ? 10 : 1
    check(fixes.length === count, `${unique}: fixes=${fixes.length}, expected=${count}`)
    check(reviews.length === count + 1 && reviews.every((e) => e.body.text.startsWith('판정: 수정 필요')), `${unique}: all reviews still need fixes, reviews=${reviews.length}`)
    check(evs.filter((e) => e.kind === 'system' && e.body.source === 'autofix').length === 1, `${unique}: one stop line=${evs.filter((e) => e.body.source === 'autofix').length}`)
    check(reviews.slice(1).every((e, i) => e.body.followUp === reviews[i].seq), `${unique}: follow-up links=${reviews.slice(1).map((e) => e.body.followUp).join(',')}`)
    check(reviews.every((e) => {
      const block = e.body.text.split('<previous_exchange>')[1]?.split('</previous_exchange>')[0] || ''
      return block.includes(proposal) && block.includes('에이전트 최종 답변:') && block.includes('echo[fake/a]')
    }), `${unique}: reviewer received previous request and final answer in ${reviews.length} prompts`)
    check(reviews[0]?.body.text.includes('<recorded_facts>') && reviews.slice(1).every((e) => e.body.text.includes('<earlier_review>')), `${unique}: fixed checks then follow-up prompts=${reviews.length}`)
    check(fixes.every((e) => e.body.text.includes('사용자 답이 필요한 지적은 다시 묻지 말고 그대로 두세요.')), `${unique}: waiting instruction in ${fixes.length} fix requests`)
    const edits = evs.filter((e) => e.kind === 'tool_call' && e.body.title === 'Write fix-loop fixture')
    check(edits.length === (writes ? 10 : 0), `${unique}: mutation tools=${edits.length}`)
    if (writes) {
      const completions = evs.filter((e) => e.kind === 'tool_update' && e.body.toolCallId?.startsWith('fixloop-') && e.body.status === 'completed')
      check(completions.length === 10, `${unique}: successful writes=${completions.length}`)
      const actual = readFileSync(join(stored.session.cwd, file), 'utf8')
      check(actual.includes(edits.at(-1).body.toolCallId), `${unique}: file contains last fix=${actual.trim()}`)
    }
    await options(s, { autoReview: false, autoFix: false })
  }
} finally {
  ws.close()
}
console.log(failures.length ? `FAIL (${failures.length})` : 'PASS')
process.exit(failures.length ? 1 : 0)
