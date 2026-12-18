// Item 4-51 stage 3: delegated pi work, review, restore card, result-first queue, guards and stop.
// Run with FAKE_PI_CHUNK_MS=50 and FAKE_PI_DELEGATE_REVIEW unset, using run-m4pi.sh.
// Usage: node m4-delegate.mjs <base> <token> <projDir> <piHome> <dataDir> <serverLog>
import { existsSync, readFileSync, rmSync } from 'node:fs'
import { dirname, isAbsolute, join, relative, resolve, sep } from 'node:path'
import { tmpdir } from 'node:os'

const [base, token, proj, piHome, dataDir] = process.argv.slice(2)
const fails = []
const check = (ok, what) => { if (!ok) fails.push(what); console.log((ok ? 'ok   ' : 'FAIL ') + what) }
const sleep = (ms) => new Promise((r) => setTimeout(r, ms))
const tag = Date.now().toString(36) + '-' + Math.random().toString(36).slice(2, 8)
const model = 'anthropic/claude-haiku-5-5'
const filename = 'delegate-' + tag + '-notes.txt'
const inside = join(proj, filename)
const outsideName = 'outside-' + tag + '.txt'
const inTemp = (p) => { const r = relative(resolve(tmpdir()), resolve(p)); return !r || (r !== '..' && !r.startsWith('..' + sep) && !isAbsolute(r)) }
// Temp is permitted by the session guard. On those launchers use piHome's sibling, as m4-pi
// does, so this checks a forbidden relative path rather than a permitted temporary file.
const sibling = resolve(proj, '..', outsideName)
const outside = inTemp(sibling) ? resolve(dirname(resolve(piHome)), outsideName) : sibling
const outsideMarker = relative(resolve(proj), outside).replaceAll('\\', '/')
const cleanup = () => [inside, outside].forEach((p) => rmSync(p, { force: true }))
process.on('exit', cleanup)

const frames = []
const ws = new WebSocket(base.replace(/^http/, 'ws') + '/ws', { headers: { cookie: `labdesk_token=${token}` } })
ws.onmessage = (m) => frames.push(JSON.parse(m.data))
const send = (o) => ws.send(JSON.stringify(o))
const until = async (pred, ms = 60000, from = 0) => {
  const end = Date.now() + ms
  while (Date.now() < end) {
    const hit = frames.slice(from).find(pred)
    if (hit) return hit
    await sleep(25)
  }
  return null
}
const need = async (pred, ms, from) => {
  const hit = await until(pred, ms, from)
  if (!hit) throw new Error('timeout: ' + pred.toString().slice(0, 160))
  return hit
}
const event = (sid, kind, pred = () => true) => (f) => f.type === 'event' && f.session === sid && f.event.kind === kind && pred(f.event)
const endTurn = (sid, cid) => event(sid, 'turn_end', (e) => e.body?.clientId === cid)
const delegate = (sid, state, id) => event(sid, 'delegate', (e) => e.body?.state === state && (!id || e.body.id === id))
const begin = (session, text) => {
  const client_id = 'c-delegate-' + tag + '-' + Math.random().toString(36).slice(2)
  const from = frames.length
  send({ type: 'send', session, client_id, text })
  return { client_id, from }
}
const mcp = (name, args) => '[pi-mcp ' + name + ' ' + JSON.stringify(args) + ']'
const starts = () => existsSync(join(dataDir, 'pi', 'fake-pi.log'))
  ? readFileSync(join(dataDir, 'pi', 'fake-pi.log'), 'utf8').trim().split('\n').filter(Boolean).map((l) => JSON.parse(l)) : []
let session
try {
  await new Promise((res, rej) => {
    const timer = setTimeout(() => rej(new Error('websocket open timeout')), 10000)
    ws.onopen = () => { clearTimeout(timer); res() }
    ws.onerror = (e) => { clearTimeout(timer); rej(e) }
  })
  await need((f) => f.type === 'sessions', 15000)
  let from = frames.length
  send({ type: 'set_agent', agent: 'pi' })
  await need((f) => f.type === 'sessions' && f.agentChoice === 'pi', 15000, from)
  for (const type of ['set_goal_cand_model', 'set_goal_review_model']) {
    from = frames.length
    send({ type, model: null })
    await need((f) => f.type === 'sessions', 15000, from)
  }
  from = frames.length
  send({ type: 'new_session', path: proj })
  session = (await need((f) => f.type === 'created', 15000, from)).session
  from = frames.length
  send({ type: 'open', session })
  const hello = await need((f) => f.type === 'hello' && f.session?.id === session, 15000, from)
  check(hello.session.agent === 'pi', 'created pi session: ' + session + ' agent=' + hello.session.agent)
  from = frames.length
  send({ type: 'set_model', session, model })
  await need((f) => f.type === 'sessions' && f.sessions?.some((s) => s.id === session && s.model === model), 15000, from)
  send({ type: 'set_project_settings', path: proj, settings: { approval: 'ask' } })
  // Warm up pi's model list. The default fake has only Claude, so no other-company reviewer.
  const warm = begin(session, 'delegate test ready')
  await need(endTurn(session, warm.client_id), 60000, warm.from)

  // The worker's long stream leaves time to observe the held queue and both start guards.
  const task = `파일 ${filename} 작성 [pi-write ${filename}] [pi-bash echo delegate-check] [pi-long]`
  const turn = begin(session, [mcp('delegate_work', { task }), mcp('delegate_work', { task: 'duplicate job' }), mcp('start_goal', { text: '거절할 목표\n예산: 1회 1시간' })].join('\n'))
  const running = await need(delegate(session, 'running'), 60000, turn.from)
  const id = running.event.body.id
  check(id.startsWith('dlg-') && running.event.body.worker === model && running.event.body.harness === 'pi', 'running job: ' + JSON.stringify(running.event.body))
  const queued = begin(session, '작업 뒤에 답할 메시지 ' + tag)
  await need(event(session, 'user', (e) => e.clientId === queued.client_id), 10000, queued.from)
  from = frames.length
  send({ type: 'goal', session, text: '/goal 위임 중 시작 거절\n예산: 1회 1시간' })
  const refusal = await need((f) => f.type === 'notice' && (f.text || '').includes('맡긴 일이 끝난 뒤 목표 순환을 시작하세요'), 15000, from)
  check(!!refusal, 'typed /goal refused: ' + refusal.text)
  const listenerEnd = await need(endTurn(session, turn.client_id), 60000, turn.from)
  const listenerEvents = frames.slice(turn.from, frames.indexOf(listenerEnd) + 1).filter((f) => f.type === 'event' && f.session === session)
  const listenerText = listenerEvents.filter((f) => ['assistant', 'tool_update'].includes(f.event.kind)).map((f) => JSON.stringify(f.event.body)).join('\n')
  check(listenerText.includes('맡겼습니다'), 'delegate_work answered at once: 맡겼습니다=' + listenerText.includes('맡겼습니다'))
  check(listenerText.includes('이미 맡긴 일이 진행 중입니다'), 'second delegate refused: ' + listenerText.includes('이미 맡긴 일이 진행 중입니다'))
  check(listenerText.includes('맡긴 일이 끝난 뒤 목표 순환을 시작하세요'), 'start_goal tool refused: ' + listenerText.includes('맡긴 일이 끝난 뒤 목표 순환을 시작하세요'))
  const busy = await need((f) => f.type === 'status' && f.session === session && f.busy === true && f.queue?.includes(queued.client_id), 15000, frames.indexOf(listenerEnd))
  check(!!busy && !frames.slice(turn.from).some(endTurn(session, queued.client_id)), 'delegating stays busy with held message: ' + JSON.stringify(busy))
  const done = (await need(delegate(session, 'done', id), 90000, turn.from)).event.body
  check(existsSync(inside) && readFileSync(inside, 'utf8') === 'x', 'worker wrote project file: ' + inside + ' exists=' + existsSync(inside))
  const changes = await need(event(session, 'file_changes', (e) => e.body?.clientId === id), 10000, turn.from)
  check(changes.event.body.files?.some((f) => f.path === filename) && done.files >= 1, 'restore card uses job id: ' + id + ' files=' + done.files)
  check(done.verdict === 'pass' && done.reviewer === model, 'default review pass, session model: ' + JSON.stringify([done.verdict, done.reviewer, done.why]))
  const result = await need(event(session, 'user', (e) => e.clientId === id), 10000, turn.from)
  check(result.event.body.text.startsWith('🛠 [labdesk 일 맡기기 결과]'), 'labdesk result is a user event: ' + result.event.clientId)
  const resultEnd = await need(endTurn(session, id), 60000, turn.from)
  const queuedEnd = await need(endTurn(session, queued.client_id), 60000, turn.from)
  const resultDispatch = frames.findIndex((f) => f.type === 'dispatch' && f.session === session && f.clientId === id)
  const queuedDispatch = frames.findIndex((f) => f.type === 'dispatch' && f.session === session && f.clientId === queued.client_id)
  check(resultDispatch >= 0 && resultDispatch < queuedDispatch && frames.indexOf(resultEnd) < frames.indexOf(queuedEnd), 'result answered before held user message: dispatch=' + resultDispatch + '/' + queuedDispatch + ' end=' + frames.indexOf(resultEnd) + '/' + frames.indexOf(queuedEnd))

  // A forbidden write is refused before touching the file; the listener still gets a result.
  const blocked = begin(session, mcp('delegate_work', { task: `[pi-write ${outsideMarker}]` }))
  const blockedRun = await need(delegate(session, 'running'), 60000, blocked.from)
  const blockedId = blockedRun.event.body.id
  const blockedDone = await need(event(session, 'delegate', (e) => e.body?.id === blockedId && ['done', 'failed'].includes(e.body.state)), 60000, blocked.from)
  const blockedBody = blockedDone.event.body
  check(!existsSync(outside) && /write failed|허용|폴더/.test(blockedBody.report + ' ' + (blockedBody.error || '')), 'outside write refused: ' + outsideMarker + ' exists=' + existsSync(outside) + ' state=' + blockedBody.state + ' report=' + blockedBody.report.slice(-160))
  await need(event(session, 'user', (e) => e.clientId === blockedId), 10000, blocked.from)
  await need(endTurn(session, blockedId), 60000, blocked.from)

  // Stop after the initiating listener turn ends, while the independent worker still streams.
  const startsBefore = starts().length
  const stopped = begin(session, mcp('delegate_work', { task: '[pi-long]' }))
  const stopRun = await need(delegate(session, 'running'), 60000, stopped.from)
  const stopId = stopRun.event.body.id
  await need(endTurn(session, stopped.client_id), 60000, stopped.from)
  const startLimit = Date.now() + 20000
  // The listener's pi process keeps running between turns: only the worker is a new start.
  while (starts().length <= startsBefore && Date.now() < startLimit) await sleep(50)
  check(starts().length > startsBefore, 'independent worker started before stop: starts=' + startsBefore + ' -> ' + starts().length)
  send({ type: 'cancel', session })
  const cancelled = await need(delegate(session, 'cancelled', stopId), 30000, stopped.from)
  await need((f) => f.type === 'status' && f.session === session && f.busy === false, 15000, frames.indexOf(cancelled))
  const afterStop = begin(session, '중지 뒤 새 메시지 ' + tag)
  await need(endTurn(session, afterStop.client_id), 60000, afterStop.from)
  check(!frames.slice(stopped.from).some(event(session, 'user', (e) => e.clientId === stopId)), 'cancelled job queued no result: ' + stopId)
} catch (e) {
  check(false, String(e?.stack || e))
} finally {
  if (ws.readyState === WebSocket.OPEN) {
    if (session) send({ type: 'cancel', session })
    send({ type: 'set_agent', agent: 'default' })
    ws.close()
  }
  cleanup()
}
console.log(fails.length ? 'FAILED ' + fails.length : 'ALL OK')
process.exitCode = fails.length ? 1 : 0
