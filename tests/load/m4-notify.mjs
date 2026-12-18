// Reviewer test against an isolated labdesk debug server.
// Usage: node m4-notify.mjs <baseUrl> <token> <pushLogPath>
// Use target/debug/fake-acp-agent.exe with FAKE_ACP_CHUNKS=30 FAKE_ACP_CHUNK_MS=20.
// Start the server with LABDESK_PUSH_LOG=<pushLogPath>.
import { readFileSync } from 'node:fs'

const [base, token, pushLogPath] = process.argv.slice(2)
if (!base || !token || !pushLogPath) {
  console.error('FAIL Usage: node m4-notify.mjs <baseUrl> <token> <pushLogPath>')
  process.exit(1)
}
const sleep = (ms) => new Promise((r) => setTimeout(r, ms))
const failures = []
const check = (ok, what) => { if (!ok) failures.push(what); console.log((ok ? 'ok   ' : 'FAIL ') + what) }
const readPushLog = () => {
  try {
    return readFileSync(pushLogPath, 'utf8').split('\n').filter(Boolean)
  } catch (e) {
    if (e.code === 'ENOENT') return []
    throw e
  }
}

const frames = []
const ws = new WebSocket(base.replace(/^http/, 'ws') + '/ws', { headers: { cookie: `labdesk_token=${token}` } })
ws.onmessage = (m) => {
  const f = JSON.parse(m.data)
  // Read at the frame boundary to check that the debug hook writes synchronously.
  if (f.type === 'review_status') f.pushLog = readPushLog()
  frames.push(f)
}
const send = (o) => ws.send(JSON.stringify(o))
const mark = () => frames.length
const until = async (m, pred, what) => {
  const end = Date.now() + 20000
  while (Date.now() < end) {
    const f = frames.slice(m).find(pred)
    if (f) return f
    await sleep(20)
  }
  throw new Error(`timeout waiting for ${what}`)
}
const event = (s, kind) => (f) => f.type === 'event' && f.session === s && f.event.kind === kind
const reviewStatus = (s, running) => (f) => f.type === 'review_status' && f.session === s && f.running === running
const idle = (s) => (f) => f.type === 'status' && f.session === s && !f.busy && f.queue.length === 0
const create = async (autoReview, autoFix) => {
  let m = mark()
  send({ type: 'new_session', project: 0 })
  const s = (await until(m, (f) => f.type === 'created', 'session creation')).session
  m = mark()
  send({ type: 'open', session: s })
  await until(m, (f) => f.type === 'hello' && f.session.id === s, 'session open')
  m = mark()
  send({ type: 'set_options', session: s, options: { autoReview, autoFix } })
  await until(m, (f) => f.type === 'options' && f.session === s &&
    f.options.autoReview === autoReview && f.options.autoFix === autoFix, 'session options')
  return s
}
const turn = async (s, id, text) => {
  const m = mark()
  send({ type: 'send', session: s, client_id: id, text })
  return until(m, (f) => event(s, 'turn_end')(f) && f.event.body.clientId === id, 'turn end')
}
const expectPush = (lines, s, body, what) => {
  const [push] = lines.map((line) => JSON.parse(line))
  check(lines.length === 1 && push.session === s && push.body === body && push.tag === `done-${s}`,
    `${what}: ${lines.length} new lines ${lines.join(', ')}`)
}

try {
  const opened = new Promise((resolve, reject) => {
    ws.onopen = resolve
    ws.onerror = () => reject(new Error('websocket connection failed'))
    ws.onclose = () => reject(new Error('websocket closed before opening'))
  })
  await Promise.race([opened, sleep(10000).then(() => { throw new Error('websocket open timeout') })])

  const plain = await create(false, false)
  let baseline = readPushLog().length
  const plainEnd = await turn(plain, 'notify-plain', 'ordinary task')
  await until(frames.indexOf(plainEnd) + 1, idle(plain), 'idle after turn without review')
  await sleep(1000)
  expectPush(readPushLog().slice(baseline), plain, '✅ 작업이 끝났습니다', 'auto review off')

  const auto = await create(true, false)
  baseline = readPushLog().length
  const autoEnd = await turn(auto, 'notify-auto', 'another ordinary task')
  const autoStart = await until(frames.indexOf(autoEnd) + 1, reviewStatus(auto, true), 'automatic review start')
  const early = autoStart.pushLog.length - baseline
  check(early === 0, `automatic review starts after turn end with ${early} new lines`)
  const autoDone = await until(frames.indexOf(autoStart) + 1, reviewStatus(auto, false), 'automatic review end')
  expectPush(autoDone.pushLog.slice(baseline), auto, '✅ 작업과 검토가 끝났습니다', 'automatic review end')

  const fix = await create(true, true)
  baseline = readPushLog().length
  const m = mark()
  await turn(fix, 'notify-fix', '[verdict-fix] revise the result')
  const stop = await until(m, (f) => event(fix, 'system')(f) && f.event.body.source === 'autofix', 'automatic fix loop stop')
  const fixDone = await until(frames.indexOf(stop) + 1, reviewStatus(fix, false), 'final fix review end')
  const lastStatus = frames.slice(m, frames.indexOf(fixDone)).findLast((f) => f.type === 'status' && f.session === fix)
  await sleep(3000)
  const resumed = frames.slice(frames.indexOf(fixDone) + 1).some((f) =>
    reviewStatus(fix, true)(f) || (f.type === 'status' && f.session === fix && !idle(fix)(f)))
  check(lastStatus && idle(fix)(lastStatus) && !resumed, `fix loop idle for 3 s (busy=${lastStatus?.busy}, resumed=${resumed})`)
  const reviews = frames.slice(m).filter(event(fix, 'review'))
  const needsFix = reviews.filter((f) => f.event.body.text.startsWith('판정: 수정 필요')).length
  check(reviews.length === 2 && needsFix === 2, `initial and follow-up reviews need fixes (${needsFix}/${reviews.length})`)
  const fixLines = readPushLog().slice(baseline)
  check(fixLines.length === 0, `whole fix loop sent ${fixLines.length} notices ${fixLines.join(', ')}`)

  const openMark = mark()
  send({ type: 'open', session: plain })
  await until(openMark, (f) => f.type === 'hello' && f.session.id === plain && !f.busy && !f.reviewing, 'reopen idle session')
  baseline = readPushLog().length
  const manualMark = mark()
  send({ type: 'review', session: plain })
  const manualDone = await until(manualMark, reviewStatus(plain, false), 'manual review end')
  expectPush(manualDone.pushLog.slice(baseline), plain, '✅ 작업과 검토가 끝났습니다', 'manual review end with auto review off')
} catch (e) {
  check(false, e.message)
} finally {
  ws.close()
}
console.log(failures.length ? `FAIL (${failures.length})` : 'PASS')
process.exit(failures.length ? 1 : 0)
