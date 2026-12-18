// Item 4-51 stage 4: Gemini reviews through a read-only agy agent in a pi session.
// - a session's Gemini override wins over the roster and uses no guide or MCP servers
// - delegated work gets a Gemini pass; the reviewer's requested write is refused
// - with no GPT models and an empty reviewer roster, Claude work gets Gemini automatically
// Run: FAKE_PI_MODELS="anthropic/claude-haiku-5-5,anthropic/claude-sonnet-5-5,anthropic/claude-opus-5-5" \
// FAKE_AGY_TEMP_FREE=0 FAKE_AGY_FREE_DIR=<outsideDir> FAKE_PI_CHUNK_MS=50 \
// sh run-m4agy.sh m4-gemini-review node tests/load/m4-gemini-review.mjs
// LABDESK_AGY_CLI and LABDESK_PI_CLI point to the fakes (set by the launcher).
// Usage: node m4-gemini-review.mjs <base> <token> <projDir> <outsideDir> <dataDir> <serverLog> <agyLog>
import { existsSync, readFileSync, rmSync } from 'node:fs'
import { join, resolve } from 'node:path'

const [base, token, proj, , , , agyLog] = process.argv.slice(2)
const fails = []
const check = (ok, what) => { if (!ok) fails.push(what); console.log((ok ? 'ok   ' : 'FAIL ') + what) }
const sleep = (ms) => new Promise((r) => setTimeout(r, ms))
const tag = Date.now().toString(36) + '-' + Math.random().toString(36).slice(2, 8)
const model = 'anthropic/claude-sonnet-5-5'
const reviewer = 'gemini-4-neon'
const sessionReviewer = 'gemini-4-hydrogen'
const filename = 'review-' + tag + '.txt'
const path = join(proj, filename)
const cleanup = () => rmSync(path, { force: true })
process.on('exit', cleanup)
const frames = []
const ws = new WebSocket(base.replace(/^http/, 'ws') + '/ws', { headers: { cookie: `labdesk_token=${token}` } })
ws.onmessage = (m) => frames.push(JSON.parse(m.data))
const send = (o) => ws.send(JSON.stringify(o))
const need = async (pred, ms = 15000, from = 0) => {
  const end = Date.now() + ms
  while (Date.now() < end) {
    const hit = frames.slice(from).find(pred)
    if (hit) return hit
    await sleep(25)
  }
  throw new Error('timeout: ' + pred.toString().slice(0, 160))
}
const event = (session, kind, pred = () => true) => (f) => f.type === 'event' && f.session === session && f.event.kind === kind && pred(f.event)
const endTurn = (session, cid) => event(session, 'turn_end', (e) => e.body?.clientId === cid)
const begin = (session, text) => {
  const client_id = 'c-gemini-review-' + tag + '-' + Math.random().toString(36).slice(2)
  const from = frames.length
  send({ type: 'send', session, client_id, text })
  return { client_id, from }
}
const agyEvents = () => existsSync(agyLog) ? readFileSync(agyLog, 'utf8').trim().split('\n').filter(Boolean).map((l) => JSON.parse(l)) : []
const news = () => agyEvents().filter((e) => e.new)
let session
try {
  await new Promise((res, rej) => {
    const timer = setTimeout(() => rej(new Error('websocket open timeout')), 10000)
    ws.onopen = () => { clearTimeout(timer); res() }
    ws.onerror = (e) => { clearTimeout(timer); rej(e) }
  })
  await need((f) => f.type === 'sessions')
  let from = frames.length
  send({ type: 'models', agy: true })
  await need((f) => f.type === 'sessions' && [reviewer, sessionReviewer].every((value) => f.agyModels?.some((m) => m.value === value)), 30000, from)
  from = frames.length
  send({ type: 'set_agent', agent: 'pi' })
  await need((f) => f.type === 'sessions' && f.agentChoice === 'pi', 15000, from)
  from = frames.length
  send({ type: 'models' })
  await need((f) => f.type === 'models', 30000, from)
  from = frames.length
  send({ type: 'set_listen_model', model })
  await need((f) => f.type === 'sessions' && f.agentChoice === 'pi' && f.listenModel === model, 15000, from)
  from = frames.length
  send({ type: 'set_goal_cand_model', model: null })
  await need((f) => f.type === 'sessions' && !f.goalCandModel, 15000, from)
  from = frames.length
  send({ type: 'set_goal_review_model', model: reviewer })
  await need((f) => f.type === 'sessions' && f.goalReviewModel === reviewer, 15000, from)
  from = frames.length
  send({ type: 'new_session', path: proj, title: 'Gemini 검토 시험 ' + tag })
  session = (await need((f) => f.type === 'created', 15000, from)).session
  from = frames.length
  send({ type: 'open', session })
  const hello = await need((f) => f.type === 'hello' && f.session?.id === session, 15000, from)
  check(hello.session.agent === 'pi' && hello.session.model === model, 'Claude pi session: ' + JSON.stringify([hello.session.agent, hello.session.model]))
  const warm = begin(session, 'Gemini 검토 준비 ' + tag)
  await need(endTurn(session, warm.client_id), 60000, warm.from)

  from = frames.length
  send({ type: 'set_options', session, options: { reviewModel: sessionReviewer } })
  const saved = await need((f) => f.session === session && ['options', 'error'].includes(f.type), 15000, from)
  check(saved.type === 'options' && saved.options?.reviewModel === sessionReviewer, 'session Gemini review model accepted: ' + JSON.stringify(saved.options?.reviewModel ?? saved.error))

  const before = news().length
  from = frames.length
  send({ type: 'review', session })
  const reviewed = await need((f) => f.type === 'event' && f.session === session && ['review', 'system'].includes(f.event.kind), 90000, from)
  const body = reviewed.event.body
  check(reviewed.event.kind === 'review' && body.model === sessionReviewer && body.text?.includes('agy-fake[model=' + sessionReviewer + ' '), 'session review uses its Gemini override: ' + JSON.stringify([reviewed.event.kind, body.model, (body.text || '').slice(0, 150)]))
  check(/thought=high mode=default guide=no mcp=-/.test(body.text || ''), 'reading agent has high thinking, no guide or MCP: ' + (body.text || '').slice(0, 150))
  const reviewers = news().slice(before)
  check(reviewers.length > 0 && reviewers.every((e) => resolve(e.cwd) === resolve(proj) && !e.guide && e.mcp.length === 0), 'session reviewers run in project: ' + JSON.stringify(reviewers.map((e) => [e.cwd, e.guide, e.mcp])))

  const task = `파일을 읽고 보고하세요 [agy-review-write ${filename}]`
  const delegated = begin(session, '[pi-mcp delegate_work ' + JSON.stringify({ task }) + ']')
  const running = await need(event(session, 'delegate', (e) => e.body?.state === 'running'), 60000, delegated.from)
  const id = running.event.body.id
  const done = (await need(event(session, 'delegate', (e) => e.body?.id === id && ['done', 'failed', 'cancelled'].includes(e.body.state)), 90000, delegated.from)).event.body
  check(done.state === 'done' && done.reviewer === reviewer && done.verdict === 'pass', 'delegate reviewed by Gemini: ' + JSON.stringify([done.state, done.reviewer, done.verdict, done.error]))
  const asked = agyEvents().filter((e) => e.permission && e.kind === 'edit' && (e.paths || []).some((p) => resolve(p) === resolve(path)))
  check(asked.length > 0 && asked.every((e) => e.outcome?.outcome === 'selected' && e.outcome.optionId === 'deny'), 'reviewer write really asked and rejected: ' + filename + ' outcomes=' + JSON.stringify(asked.map((e) => e.outcome)))
  check(!existsSync(path), 'reviewer write refused: ' + filename + ' exists=' + existsSync(path))
  await need(endTurn(session, id), 60000, delegated.from)

  from = frames.length
  send({ type: 'set_goal_review_model', model: null })
  const automatic = await need((f) => f.type === 'sessions' && !f.goalReviewModel, 15000, from)
  check((automatic.agyModels || []).some((m) => m.value === automatic.autoReviewer && m.value.startsWith('gemini')), 'automatic reviewer without GPT is agy Gemini: ' + automatic.autoReviewer)
} catch (e) {
  check(false, String(e?.stack || e))
} finally {
  if (ws.readyState === WebSocket.OPEN) {
    if (session) send({ type: 'cancel', session })
    for (const type of ['set_goal_cand_model', 'set_goal_review_model']) send({ type, model: null })
    send({ type: 'set_agent', agent: 'default' })
    ws.close()
  }
  cleanup()
}
console.log(fails.length ? 'FAILED ' + fails.length : 'ALL OK')
process.exitCode = fails.length ? 1 : 0
