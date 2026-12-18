// Item 4-53: listener effort overrides open chips; worker/reviewer effort reaches both harnesses.
// Run: FAKE_PI_MODELS="anthropic/claude-haiku-5-5,anthropic/claude-sonnet-5-5,anthropic/claude-opus-5-5" \
// FAKE_AGY_TEMP_FREE=0 FAKE_AGY_FREE_DIR=<outsideDir> FAKE_PI_CHUNK_MS=50 \
// sh run-m4agy.sh m4-effort node tests/load/m4-effort.mjs
// Usage: node m4-effort.mjs <base> <token> <projDir> <outsideDir> <dataDir> <serverLog> <agyLog>
// Use a dedicated, empty launcher fixture. Restore settings through messages and restore the
// exact saved keys on disk too: unset listener defaults have no clear API; the launcher stops
// this disposable server after the test. No existing sessions are changed by this test.
import { existsSync, readFileSync, writeFileSync } from 'node:fs'
import { join } from 'node:path'

const [base, token, proj, , dataDir, , agyLog] = process.argv.slice(2)
const fails = []
const check = (ok, what) => { if (!ok) fails.push(what); console.log((ok ? 'ok   ' : 'FAIL ') + what) }
const sleep = (ms) => new Promise((r) => setTimeout(r, ms))
const tag = Date.now().toString(36) + '-' + Math.random().toString(36).slice(2, 8)
const model = 'anthropic/claude-sonnet-5-5'
const claudeReviewer = 'anthropic/claude-opus-5-5'
const gemini = 'gemini-4-neon'
const frames = [], sockets = [], sessions = []
const settingsPath = join(dataDir, 'settings.json')
const savedSettings = existsSync(settingsPath) ? JSON.parse(readFileSync(settingsPath, 'utf8')) : {}
const changedKeys = ['agent', 'defaultModel', 'defaultEffort', 'goalCandModel', 'goalReviewModel', 'goalCandEffort', 'goalReviewEffort']
let original, changed = false
const need = async (pred, ms = 15000, from = 0) => {
  const end = Date.now() + ms
  while (Date.now() < end) {
    const hit = frames.slice(from).find(pred)
    if (hit) return hit
    await sleep(25)
  }
  throw new Error('timeout: ' + pred.toString().slice(0, 160))
}
const connect = async () => {
  const ws = new WebSocket(base.replace(/^http/, 'ws') + '/ws', { headers: { cookie: `labdesk_token=${token}` } })
  sockets.push(ws)
  ws.onmessage = (m) => frames.push(JSON.parse(m.data))
  await new Promise((res, rej) => {
    const timer = setTimeout(() => rej(new Error('websocket open timeout')), 10000)
    ws.onopen = () => { clearTimeout(timer); res() }
    ws.onerror = (e) => { clearTimeout(timer); rej(e) }
  })
  return ws
}
const send = (ws, o) => ws.send(JSON.stringify(o))
const setting = async (ws, message, pred) => {
  const from = frames.length
  send(ws, message)
  return need((f) => f.type === 'sessions' && pred(f), 30000, from)
}
const event = (session, kind, pred = () => true) => (f) => f.type === 'event' && f.session === session && f.event.kind === kind && pred(f.event)
const endTurn = (session, cid) => event(session, 'turn_end', (e) => e.body?.clientId === cid)
const begin = (ws, session, text) => {
  const cid = 'c-effort-' + tag + '-' + Math.random().toString(36).slice(2)
  const from = frames.length
  send(ws, { type: 'send', session, client_id: cid, text })
  return { cid, from }
}
const open = async (ws, session) => {
  const from = frames.length
  send(ws, { type: 'open', session })
  return need((f) => f.type === 'hello' && f.session?.id === session, 15000, from)
}
const create = async (ws, suffix) => {
  const from = frames.length
  send(ws, { type: 'new_session', path: proj, title: '생각 수준 시험 ' + tag + '-' + suffix })
  const id = (await need((f) => f.type === 'created', 15000, from)).session
  sessions.push(id)
  await open(ws, id)
  return id
}
const turn = async (ws, session, text) => {
  const t = begin(ws, session, text)
  await need(endTurn(session, t.cid), 60000, t.from)
  return t
}
const lines = (path) => existsSync(path) ? readFileSync(path, 'utf8').trim().split('\n').filter(Boolean).map((l) => JSON.parse(l)) : []
const piPrompts = () => lines(join(dataDir, 'pi', 'fake-pi-prompts.log')).filter((e) => typeof e.prompt === 'string')
const review = async (ws, session, reviewer, level, agy = false) => {
  const before = piPrompts().length
  const from = frames.length
  send(ws, { type: 'review', session })
  const f = await need(event(session, 'review'), 90000, from)
  await need((f) => f.type === 'review_status' && f.session === session && !f.running, 15000, from)
  check(f.event.body.model === reviewer, 'session reviewer=' + f.event.body.model)
  if (agy) {
    check((f.event.body.text || '').includes('thought=' + level), 'agy reviewer level: ' + (f.event.body.text || '').slice(0, 160))
  } else {
    const prompts = piPrompts().slice(before)
    check(prompts.length > 0 && prompts.every((e) => e.model === reviewer && e.thinking === level), 'pi reviewer thinking=' + JSON.stringify(prompts.map((e) => [e.model, e.thinking])))
  }
}
const delegate = async (ws, session, level, reviewerLevel) => {
  const task = '보고만 하세요. effort-worker-' + level + '-' + tag
  const before = piPrompts().length
  const t = begin(ws, session, '[pi-mcp delegate_work ' + JSON.stringify({ task }) + ']')
  const running = await need(event(session, 'delegate', (e) => e.body?.state === 'running'), 60000, t.from)
  const id = running.event.body.id
  const done = (await need(event(session, 'delegate', (e) => e.body?.id === id && ['done', 'failed', 'cancelled'].includes(e.body.state)), 90000, t.from)).event.body
  check(done.state === 'done' && done.report?.includes('thinking=' + level), 'delegate worker thinking=' + level + ': ' + JSON.stringify([done.state, done.report, done.error]))
  const prompts = piPrompts().slice(before)
  const workers = prompts.filter((e) => e.prompt.startsWith(task + '\n\n규칙:'))
  check(workers.length === 1 && workers[0].thinking === level, 'worker prompt log=' + JSON.stringify(workers.map((e) => e.thinking)))
  const reviewers = prompts.filter((e) => e.prompt.startsWith('<<LABDESK-DELEGATE-REVIEW>>'))
  check(reviewers.length > 0 && reviewers.every((e) => e.thinking === reviewerLevel), 'delegate reviewer thinking=' + JSON.stringify(reviewers.map((e) => e.thinking)))
  await need(endTurn(session, t.cid), 60000, t.from)
  await need(endTurn(session, id), 60000, t.from)
}

try {
  const ws = await connect()
  original = await need((f) => f.type === 'sessions')
  if (original.sessions?.length) throw new Error('m4-effort requires an empty, dedicated launcher fixture')
  // Item 4-51 setup order: agy list, pi choice, pi models, then roster messages.
  await setting(ws, { type: 'models', agy: true }, (f) => f.agyModels?.some((m) => m.value === gemini))
  changed = true
  await setting(ws, { type: 'set_agent', agent: 'pi' }, (f) => f.agentChoice === 'pi')
  let from = frames.length
  send(ws, { type: 'models' })
  await need((f) => f.type === 'models', 30000, from)
  await setting(ws, { type: 'set_listen_model', model }, (f) => f.listenModel === model)
  await setting(ws, { type: 'set_goal_cand_model', model }, (f) => f.goalCandModel === model)
  await setting(ws, { type: 'set_goal_review_model', model: claudeReviewer }, (f) => f.goalReviewModel === claudeReviewer)

  const s1 = await create(ws, 'one')
  const ws2 = await connect()
  const s2 = await create(ws2, 'two')
  for (const [socket, session, effort] of [[ws, s1, 'medium'], [ws2, s2, 'xhigh']]) {
    from = frames.length
    send(socket, { type: 'set_options', session, options: { effort } })
    await need((f) => f.type === 'options' && f.session === session && f.options.effort === effort, 15000, from)
    await turn(socket, session, 'effort-warm-' + session + '-' + tag)
  }
  from = frames.length
  const low = await setting(ws, { type: 'set_listen_effort', effort: 'low' }, (f) => f.defaultEffort === 'low' && [s1, s2].every((id) => f.sessions.some((s) => s.id === id && s.effort === 'low')))
  check(low.defaultEffort === 'low', 'listener defaultEffort=' + low.defaultEffort)
  for (const [socket, session] of [[ws, s1], [ws2, s2]]) {
    const opts = await need((f) => f.type === 'options' && f.session === session && f.options.effort === 'low', 15000, from)
    check(opts.options.effort === 'low', 'open options effort=' + session + ':' + opts.options.effort)
    const hello = await open(socket, session)
    check(hello.session.options.effort === 'low', 'persisted effort=' + session + ':' + hello.session.options.effort)
    const marker = 'effort-live-' + session + '-' + tag
    await turn(socket, session, marker)
    const prompt = piPrompts().findLast((e) => e.prompt.includes(marker))
    check(prompt?.thinking === 'low', 'attached listener thinking=' + session + ':' + prompt?.thinking)
  }
  const s3 = await create(ws2, 'new-low')
  const marker = 'effort-new-' + tag
  await turn(ws2, s3, marker)
  check(piPrompts().findLast((e) => e.prompt.includes(marker))?.thinking === 'low', 'new listener thinking=' + piPrompts().findLast((e) => e.prompt.includes(marker))?.thinking)

  await setting(ws, { type: 'set_goal_review_effort', effort: 'medium' }, (f) => f.goalReviewEffort === 'medium')
  await review(ws, s1, claudeReviewer, 'medium')
  await setting(ws, { type: 'set_goal_review_model', model: gemini }, (f) => f.goalReviewModel === gemini)
  await setting(ws, { type: 'set_goal_review_effort', effort: 'minimal' }, (f) => f.goalReviewEffort === 'minimal')
  const agyBefore = lines(agyLog).filter((e) => e.new).length
  await review(ws, s1, gemini, 'low', true)
  check(lines(agyLog).filter((e) => e.new).length > agyBefore, 'agy reviewer starts=' + agyBefore + ' -> ' + lines(agyLog).filter((e) => e.new).length)
  await setting(ws, { type: 'set_goal_review_model', model: claudeReviewer }, (f) => f.goalReviewModel === claudeReviewer)
  await setting(ws, { type: 'set_goal_cand_effort', effort: 'xhigh' }, (f) => f.goalCandEffort === 'xhigh')
  await delegate(ws, s1, 'xhigh', 'minimal')

  await setting(ws, { type: 'set_goal_cand_effort', effort: null }, (f) => f.goalCandEffort === null)
  const cleared = await setting(ws, { type: 'set_goal_review_effort', effort: null }, (f) => f.goalReviewEffort === null && f.goalCandEffort === null)
  check(cleared.goalCandEffort === null && cleared.goalReviewEffort === null, 'cleared frame=' + JSON.stringify([cleared.goalCandEffort, cleared.goalReviewEffort]))
  await review(ws, s1, claudeReviewer, 'high')
  await delegate(ws, s1, 'high', 'high')
  for (const [type, effort] of [['set_listen_effort', 'huge'], ['set_goal_cand_effort', 'huge'], ['set_goal_review_effort', 'huge'], ['set_goal_cand_effort', 'auto'], ['set_goal_review_effort', 'auto']]) {
    from = frames.length
    send(ws, { type, effort })
    const error = await need((f) => f.type === 'error', 15000, from)
    const after = await setting(ws, { type: 'list' }, () => true)
    check(!!error.error && after.defaultEffort === 'low' && after.goalCandEffort === null && after.goalReviewEffort === null && after.sessions.every((s) => s.effort === 'low'), 'refused ' + type + '=' + effort + ': ' + error.error + ' settings=' + JSON.stringify([after.defaultEffort, after.goalCandEffort, after.goalReviewEffort]))
  }
} catch (e) {
  check(false, String(e?.stack || e))
} finally {
  const ws = sockets.find((s) => s.readyState === WebSocket.OPEN)
  if (ws && changed) {
    try {
      for (const session of sessions) {
        send(ws, { type: 'cancel', session })
        await setting(ws, { type: 'delete_session', session }, (f) => !f.sessions.some((s) => s.id === session))
      }
      for (const [type, key] of [['set_goal_cand_effort', 'goalCandEffort'], ['set_goal_review_effort', 'goalReviewEffort']]) {
        await setting(ws, { type, effort: original[key] ?? null }, (f) => (f[key] ?? null) === (original[key] ?? null))
      }
      for (const [type, key] of [['set_goal_cand_model', 'goalCandModel'], ['set_goal_review_model', 'goalReviewModel']]) {
        await setting(ws, { type, model: original[key] ?? null }, (f) => (f[key] ?? null) === (original[key] ?? null))
      }
      await setting(ws, { type: 'set_listen_effort', effort: original.defaultEffort || 'auto' }, (f) => f.defaultEffort === (original.defaultEffort || 'auto'))
      if (original.defaultModel) await setting(ws, { type: 'set_listen_model', model: original.defaultModel }, (f) => f.defaultModel === original.defaultModel)
      await setting(ws, { type: 'set_agent', agent: original.agentChoice || 'default' }, (f) => f.agentChoice === (original.agentChoice || 'default'))
    } catch (e) { check(false, 'cleanup: ' + String(e?.stack || e)) }
  }
  for (const socket of sockets) socket.close()
  if (changed) {
    const settings = JSON.parse(readFileSync(settingsPath, 'utf8'))
    for (const key of changedKeys) {
      if (Object.hasOwn(savedSettings, key)) settings[key] = savedSettings[key]
      else delete settings[key]
    }
    writeFileSync(settingsPath, JSON.stringify(settings))
    const restored = JSON.parse(readFileSync(settingsPath, 'utf8'))
    check(changedKeys.every((key) => JSON.stringify(restored[key]) === JSON.stringify(savedSettings[key])), 'restored saved setting keys=' + changedKeys.join(','))
  }
}
console.log(fails.length ? 'FAILED ' + fails.length : 'ALL OK')
process.exitCode = fails.length ? 1 : 0
