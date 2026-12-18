// Item 4-61 stage 1. Run with node tests/load/m4-paper-run.mjs after cargo build.
// Owns its debug server, fake agent, project and data directory.
import { spawn } from 'node:child_process'
import { randomBytes } from 'node:crypto'
import { once } from 'node:events'
import { existsSync, mkdirSync, mkdtempSync, readFileSync, readdirSync, rmSync, writeFileSync } from 'node:fs'
import { createServer } from 'node:net'
import { dirname, join, resolve } from 'node:path'
import { fileURLToPath } from 'node:url'

const target = fileURLToPath(new URL('../../target/', import.meta.url))
const suffix = process.platform === 'win32' ? '.exe' : ''
const bin = join(target, 'debug', 'labdesk' + suffix)
const fake = join(target, 'debug', 'fake-acp-agent' + suffix)
const fixture = mkdtempSync(join(target, 'm4-paper-run-'))
const data = join(fixture, 'data')
const project = join(fixture, 'project')
const profile = join(fixture, 'profile')
const log = join(fixture, 'push.jsonl')
for (const dir of [data, project, profile]) mkdirSync(dir)
writeFileSync(join(data, 'settings.json'), JSON.stringify({ fileHistory: false, memory: false }))
const token = randomBytes(24).toString('hex')
const sleep = (ms) => new Promise((done) => setTimeout(done, ms))
const failures = []
const check = (ok, what) => { if (!ok) failures.push(what); console.log((ok ? 'ok   ' : 'FAIL ') + what) }
const waitFor = async (read, what, ms = 15000) => {
  const deadline = Date.now() + ms
  do {
    const value = read()
    if (value) return value
    await sleep(20)
  } while (Date.now() < deadline)
  throw new Error('timeout waiting for ' + what)
}

const listener = createServer()
await new Promise((done, fail) => listener.once('error', fail).listen(0, '127.0.0.1', done))
const port = listener.address().port
await new Promise((done) => listener.close(done))
const base = 'http://127.0.0.1:' + port
let child, exited, output = ''
const sockets = new Set()
const received = []
const startServer = async () => {
  child = spawn(bin, ['--port', String(port), '--token', token, '--no-tailscale-auth',
    '--agent', fake, '--data-dir', data, '--project', project], {
    stdio: ['ignore', 'pipe', 'pipe'], windowsHide: true,
    env: { ...process.env, USERPROFILE: profile, LOCALAPPDATA: profile, APPDATA: profile,
      LABDESK_HARNESS_TEST: profile, LABDESK_HIDE_HARNESSES: 'pi,agy,codex,claude', LABDESK_NO_KEEPER: '1',
      LABDESK_PUSH_LOG: log, FAKE_ACP_CHUNKS: '2', FAKE_ACP_CHUNK_MS: '5' },
  })
  exited = once(child, 'exit')
  exited.catch(() => {})
  for (const stream of [child.stdout, child.stderr]) {
    stream.on('data', (chunk) => { output += chunk })
  }
  await Promise.race([waitFor(() => output.includes('listening on'), 'server'), exited.then(() => {
    throw new Error('debug server exited before listening')
  })])
}
const stopServer = async () => {
  for (const ws of sockets) ws.close()
  sockets.clear()
  if (child && child.exitCode === null && child.signalCode === null) child.kill()
  if (exited) await exited.catch(() => {})
  output = ''
}

const event = (kind, pred = () => true) => (f) => f.type === 'event' && f.event.kind === kind && pred(f.event)
const paperStart = event('system', (e) => e.body.source === 'paper_run' && !e.body.end)
const paperEnd = event('system', (e) => e.body.source === 'paper_run' && e.body.end)
const step = event('user', (e) => e.clientId?.startsWith('prun-'))
const turnEnd = (id) => event('turn_end', (e) => e.body.clientId === id)
const answerHas = (phrase) => event('assistant', (e) => e.body.text?.includes(phrase))
const connect = async () => {
  const ws = new WebSocket(base.replace('http:', 'ws:') + '/ws', { headers: { cookie: `labdesk_token=${token}` } })
  sockets.add(ws)
  const frames = []
  ws.onmessage = (m) => {
    const frame = JSON.parse(m.data)
    frames.push(frame)
    if (frame.type === 'event' || frame.type === 'ack') received.push(frame)
  }
  await new Promise((done, fail) => {
    const timer = setTimeout(() => fail(new Error('websocket open timeout')), 5000)
    ws.onopen = () => { clearTimeout(timer); done() }
    ws.onerror = () => { clearTimeout(timer); fail(new Error('websocket failed')) }
  })
  const send = (f) => ws.send(JSON.stringify(f))
  const until = (pred, what, from = 0) => waitFor(() => frames.slice(from).find(pred), what)
  const open = (session) => {
    const from = frames.length
    send({ type: 'open', session })
    return until((f) => f.type === 'hello' && f.session.id === session, 'open ' + session, from)
  }
  const create = async () => {
    const from = frames.length
    send({ type: 'new_session', project: 0 })
    const { session } = await until((f) => f.type === 'created', 'new session', from)
    await open(session)
    return session
  }
  return { frames, send, until, open, create }
}
const user = (c, session, id, text) => c.send({ type: 'send', session, client_id: id, text })
const mcp = (name, args) => `m ${name} ${JSON.stringify(args)}`
const report = (note, fields = {}) => mcp('paper_step', { note, ...fields })
const scenario = (name, hours, steps) => {
  const dir = join(project, name)
  mkdirSync(dir)
  const text = `논문 끝까지 써 [goal-fake:${dir}]`
  writeFileSync(join(dir, 'steps.txt'), [mcp('start_paper_run', { text, hours }), ...steps].join('\n') + '\n')
  return { dir, text }
}
const statePath = (id) => join(data, 'paper-runs', id, 'state.json')
const readState = (id) => JSON.parse(readFileSync(statePath(id), 'utf8'))
const pushes = () => existsSync(log) ? readFileSync(log, 'utf8').trim().split('\n').filter(Boolean).map(JSON.parse) : []
const expectPush = async (session, from, kind) => {
  const expected = `🔬 자동 연구 끝: ${kind}`
  await waitFor(() => pushes().slice(from).some((p) => p.session === session && p.body === expected), expected)
  const seen = pushes().slice(from).filter((p) => p.session === session)
  check(seen.length === 1 && seen[0].tag === 'paper-run-' + session, `one paper run push (${JSON.stringify(seen)})`)
}
const idle = (session) => (f) => f.type === 'status' && f.session === session && !f.busy

try {
  await startServer()
  let owner = await connect()
  let session = await owner.create()
  const other = await connect()
  const secondSession = await other.create()
  const first = scenario('first', 1, [
    's 1300',
    's 500 ;; ' + report('첫 보고', { blocked: ['바꿀 항목'] }) + ' ;; ' +
      report('서버 판정 없음', { passed: true, end: 'success' }) + ' ;; ' +
      report('마지막 보고', { assumptions: ['가정'], blocked: ['지침'], end: 'failed' }),
  ])
  const second = scenario('second', 1, [])
  user(owner, session, 'paper-start', first.text)
  const start = await owner.until(paperStart, 'start system event')
  const run = start.event.body.run
  check(/예산 1시간 \(끝: \d\d-\d\d \d\d:\d\d\), 질문 찾기는 \d\d-\d\d \d\d:\d\d까지/.test(start.event.body.text), 'stored start notice (' + start.event.body.text + ')')
  await owner.until(answerHas('mcp start_paper_run ok'), 'start tool reply')
  const one = await owner.until(step, 'first step')
  const firstText = one.event.body.text
  check(one.event.clientId === `prun-${run}-1` && firstText.startsWith('🔬 자동 연구 1단계') && firstText.includes(statePath(run)), 'first step ID and absolute state path (' + one.event.clientId + ')')
  user(other, secondSession, 'second-start', second.text)
  const refused = await other.until(answerHas('이미 자동 연구가 진행 중입니다'), 'second tool refused across sessions')
  check(refused.event.body.text.includes('mcp start_paper_run error') && readdirSync(join(data, 'paper-runs')).length === 1, 'second start refused (' + refused.event.body.text.trim().split('\n').at(-1) + ')')
  const between = owner.frames.length
  const goalFixture = join(project, 'goal-attempt')
  mkdirSync(goalFixture)
  writeFileSync(join(goalFixture, 'steps.txt'), mcp('start_goal', { text: '새 목표' }) + '\n')
  user(owner, session, 'between', `보통 메시지 [goal-fake:${goalFixture}]`)
  owner.send({ type: 'goal', session, text: '/goal 새 목표' })
  const goal = await owner.until((f) => f.type === 'notice' && f.text.includes('자동 연구가 진행 중'), '/goal refused', between)
  check(goal.text.includes('이 세션'), 'goal start guard (' + goal.text + ')')
  const normal = await owner.until(turnEnd('between'), 'regular turn during a paper run', between)
  const goalTool = await owner.until(answerHas('mcp start_goal error: 이 세션에서 자동 연구가 진행 중입니다'), 'start_goal tool refused', between)
  check(goalTool.event.body.text.includes('mcp start_goal error'), 'goal tool refused inside a normal user turn')
  const two = await owner.until(event('user', (e) => e.clientId === `prun-${run}-2`), 'second step')
  check(owner.frames.indexOf(normal) < owner.frames.indexOf(two), 'user turn finished before step 2')
  const secondText = two.event.body.text
  check(secondText.split('\n')[1].includes('지난 단계 보고가 없습니다'), 'missed report reminder (' + secondText.split('\n')[1] + ')')
  const before = pushes().length
  const optionsMark = owner.frames.length
  owner.send({ type: 'set_options', session, options: { autoReview: true, autoFix: true } })
  await owner.until((f) => f.type === 'options' && f.options.autoReview && f.options.autoFix, 'enable review and fix during the step', optionsMark)
  const ended = await owner.until(paperEnd, 'tool ended the run')
  await expectPush(session, before, '실패')
  const state = readState(run)
  const earlier = pushes().slice(0, before).filter((p) => p.session === session)
  check(earlier.length === 0, 'no completion push while the run owns the session, start turn included (' + JSON.stringify(earlier) + ')')
  check(!owner.frames.some((f) => f.type === 'review_status' && f.running) && !owner.frames.some(event('review')), 'paper steps started no review')
  const refusedSuccess = await owner.until(answerHas('통과한 질문이 있어야 success 또는 incomplete'), 'unjudged success refused')
  check(ended.event.body.end === 'failed' && state.status === 'ended' && state.end === 'failed' && state.step === 2 &&
    state.request === first.text && state.session === session && state.folder === project && state.missedReports === 0 &&
    !state.passed && refusedSuccess.event.body.text.includes('mcp paper_step error') &&
    state.notes.join() === '마지막 보고' && state.assumptions.join() === '가정' &&
    state.blocked.join() === '지침', 'last report wins and an agent-supplied pass cannot end in success (' + JSON.stringify(state) + ')')

  // A retry is persisted across restart, and the chat command stops it before it can fire.
  const retry = scenario('retry', 1, ['x 429 usage limit retry-after-ms=60000'])
  let from = owner.frames.length
  user(owner, session, 'retry-start', retry.text)
  const waiting = (await owner.until(paperStart, 'retry run start', from)).event.body.run
  const retryAt = await waitFor(() => readState(waiting).retryAt, 'saved retry time')
  await owner.until(idle(session), 'idle in retry wait', from)
  await stopServer()
  await startServer()
  owner = await connect()
  await owner.open(session)
  check(readState(waiting).retryAt === retryAt, 'restart kept retryAt (' + retryAt + ')')
  from = owner.frames.length
  const stopPush = pushes().length
  user(owner, session, 'paper-stop', '  중단  ')
  const stopped = await owner.until(paperEnd, '중단 ends the waiting run', from)
  await expectPush(session, stopPush, '중단')
  const stoppedState = readState(waiting)
  check(stopped.event.body.end === 'stopped' && stoppedState.status === 'stopped' && stoppedState.retryAt === null &&
    !owner.frames.some(event('user', (e) => e.clientId === 'paper-stop')), '중단 stopped the pending retry without a user turn (' + stoppedState.status + ')')

  // A cut step gets a new step number after a restart.
  const cut = scenario('cut', 1, ['s 5000', report('재시작 뒤 보고', { end: 'failed' })])
  from = owner.frames.length
  user(owner, session, 'cut-start', cut.text)
  const cutId = (await owner.until(paperStart, 'cut run start', from)).event.body.run
  await waitFor(() => existsSync(join(cut.dir, 'step')) && readFileSync(join(cut.dir, 'step'), 'utf8') === '2', 'first fake step is running')
  await stopServer()
  await startServer()
  owner = await connect()
  await owner.open(session)
  const cutState = await waitFor(() => {
    const state = readState(cutId)
    return state.status === 'ended' && state
  }, 'resumed run finished')
  check(cutState.step === 2 && cutState.notes.join() === '재시작 뒤 보고', 'restart queued the next step (' + cutState.step + ')')

  // Shorten this isolated fixture's saved wait to exercise the re-armed timer.
  const resumeRetry = scenario('resume-retry', 1, ['x connection reset', report('재시도 보고', { end: 'failed' })])
  from = owner.frames.length
  user(owner, session, 'resume-retry-start', resumeRetry.text)
  const retryId = (await owner.until(paperStart, 'same-step retry run start', from)).event.body.run
  await waitFor(() => readState(retryId).retryAt, 'persisted transient retry')
  await stopServer()
  const retryState = readState(retryId)
  retryState.retryAt = Date.now() + 1500
  writeFileSync(statePath(retryId), JSON.stringify(retryState))
  await startServer()
  owner = await connect()
  await owner.open(session)
  const retried = await owner.until((f) => f.type === 'dispatch' && f.clientId === `prun-${retryId}-1`, 'same step dispatched after saved wait')
  await owner.until(paperEnd, 'retried step ended')
  const retriedState = readState(retryId)
  check(retriedState.step === 1 && retriedState.retryAt === null && retriedState.notes.join() === '재시도 보고', 'saved timer retried the same step (' + retried.clientId + ')')

  // The running step may go past the deadline; only the final step follows it.
  const tiny = scenario('tiny', 0.0003, ['s 1300 ;; ' + report('질문 검토'), 't final step deliberately unreported'])
  from = owner.frames.length
  user(owner, session, 'tiny-start', tiny.text)
  const tinyId = (await owner.until(paperStart, 'tiny run start', from)).event.body.run
  const tinyFinal = await owner.until(event('user', (e) => e.clientId === `prun-${tinyId}-2`), 'final deadline step', from)
  check(tinyFinal.event.body.text.startsWith('🔬 자동 연구 2단계 · 마무리') &&
    tinyFinal.event.body.text.includes('질문 찾기 종료') && tinyFinal.event.body.text.includes('마지막 보고: 질문 검토'), 'deadline queued one final step (' + tinyFinal.event.body.text.split('\n')[0] + ')')
  await owner.until(paperEnd, 'deadline run ended', from)
  const tinyState = readState(tinyId)
  check(tinyState.finalStep && tinyState.status === 'ended' && tinyState.end === 'failed' &&
    tinyState.step === 2 && tinyState.notes.join() === '질문 검토', 'deadline fallback state (' + JSON.stringify(tinyState) + ')')

  for (const method of ['stop-button', 'chat-stop']) {
    const active = scenario(method, 1, ['s 700'])
    from = owner.frames.length
    user(owner, session, method + '-start', active.text)
    const id = (await owner.until(paperStart, method + ' run start', from)).event.body.run
    const clientId = `prun-${id}-1`
    await owner.until((f) => f.type === 'dispatch' && f.clientId === clientId, method + ' active dispatch', from)
    if (method === 'stop-button') owner.send({ type: 'cancel', session })
    else user(owner, session, 'active-stop', '중단')
    await owner.until((f) => paperEnd(f) && f.event.body.run === id, method + ' ended the active run', from)
    await owner.until(turnEnd(clientId), method + ' step turn ended', from)
    const stopped = readState(id)
    check(stopped.status === 'stopped' && stopped.end === 'stopped' && stopped.step === 1 &&
      !owner.frames.slice(from).some(event('user', (e) => e.clientId === 'active-stop')),
    method + ' stopped the running step (' + stopped.end + ')')
  }

  from = owner.frames.length
  owner.send({ type: 'set_options', session, options: { autoReview: false, autoFix: false } })
  await owner.until((f) => f.type === 'options' && !f.options.autoReview, 'disable review before deleting', from)
  const deleting = scenario('delete', 1, ['x 429 usage limit'])
  user(owner, session, 'delete-start', deleting.text)
  const deletingId = (await owner.until(paperStart, 'run in the session to delete', from)).event.body.run
  const deleteTurn = await owner.until(event('send_failed', (e) => e.body.clientId === `prun-${deletingId}-1`), 'step waiting for retry', from)
  await owner.until(idle(session), 'owner idle before deletion', owner.frames.indexOf(deleteTurn) + 1)
  const beforeDelete = pushes().length
  user(owner, session, 'paper-stop', '중단')
  await owner.until((f) => f.type === 'ack' && f.clientId === 'paper-stop' && !f.error, 'ack for repeated stop ID', from)
  check(readState(deletingId).status === 'running', 'a replayed stop did not stop the next run')
  owner.send({ type: 'delete_session', session })
  await owner.until((f) => f.type === 'deleted' && f.session === session, 'owner session deleted', from)
  const deleted = readState(deletingId)
  check(deleted.status === 'stopped' && deleted.retryAt === null && pushes().length === beforeDelete &&
    !owner.frames.slice(from).some(paperEnd), 'deletion stopped the waiting run without an end notice (' + deleted.end + ')')
} catch (e) {
  check(false, e.message)
  console.error(received.slice(-8).map((f) => JSON.stringify(f)).join('\n'))
  console.error(output.replaceAll(token, '<test token>').trimEnd().split(/\r?\n/).slice(-12).join('\n'))
} finally {
  await stopServer()
  if (dirname(resolve(fixture)) === resolve(target)) rmSync(fixture, { recursive: true, force: true, maxRetries: 3 })
}
console.log(failures.length ? `FAIL (${failures.length})` : 'ALL OK')
process.exitCode = failures.length ? 1 : 0
