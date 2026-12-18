// Item 4-52 stage 2. Use a dedicated test server with both CLI fakes and FAKE_CODEX_LOG.
// FAKE_PI_MODELS must include the Claude, Sol and Terra IDs below. The launcher should hide agy.
// Usage: node m4-codex-helpers.mjs <base> <token> <projDir> <outsideDir> <dataDir> <serverLog> <codexLog>
import { spawn } from 'node:child_process'
import { randomUUID } from 'node:crypto'
import { once } from 'node:events'
import { closeSync, existsSync, mkdirSync, mkdtempSync, openSync, readFileSync, rmSync, writeFileSync } from 'node:fs'
import { createServer } from 'node:net'
import { dirname, join, resolve } from 'node:path'
import { fileURLToPath } from 'node:url'

const [base, token, proj, outside, dataDir, serverLog, codexLog] = process.argv.slice(2)
const claude = 'anthropic/claude-opus-5-5'
const sol = 'openai-codex/gpt-6.2-sol'
const astra = 'openai-codex/gpt-6.2-astra'
const unlisted = 'openai-codex/gpt-5.6-terra'
const raw = (model) => model.split('/')[1]
const tag = 'codex-helpers-' + randomUUID().slice(0, 8)
const fails = []
const check = (ok, what) => { if (!ok) fails.push(what); console.log((ok ? 'ok   ' : 'FAIL ') + what) }
const sleep = (ms) => new Promise((done) => setTimeout(done, ms))
const deadline = Date.now() + 420000
const log = (path) => existsSync(path) ? readFileSync(path, 'utf8').trim().split('\n').filter(Boolean).map((line) => JSON.parse(line)) : []
const piPrompts = (dir) => log(join(dir, 'pi', 'fake-pi-prompts.log'))
const textOf = (p) => p?.input?.[0]?.text || ''
const threads = (rows) => rows.filter((r) => r.method === 'thread/start')
const turns = (rows) => rows.filter((r) => r.method === 'turn/start')
const event = (session, kind) => (f) => f.type === 'event' && f.session === session && f.event.kind === kind
const readOnly = (p) => p?.sandboxPolicy?.type === 'readOnly' && p.approvalPolicy === 'never'
const sameFolder = (a, b) => !!a && resolve(a) === resolve(b)

async function poll(get, label, ms = 30000) {
  const end = Math.min(deadline, Date.now() + ms)
  do {
    const hit = await get()
    if (hit) return hit
    await sleep(25)
  } while (Date.now() < end)
  throw new Error('timeout: ' + label)
}

async function connect(url) {
  const frames = []
  const ws = new WebSocket(url.replace(/^http/, 'ws') + '/ws', { headers: { cookie: 'labdesk_token=' + token } })
  ws.onmessage = (msg) => frames.push(JSON.parse(msg.data))
  await poll(() => ws.readyState === WebSocket.OPEN, 'WebSocket open', 10000)
  const send = (m) => ws.send(JSON.stringify(m))
  const need = (pred, from = 0, ms) => poll(() => {
    if (ws.readyState !== WebSocket.OPEN) throw new Error('WebSocket closed')
    return frames.slice(from).find(pred)
  }, pred.toString().slice(0, 140), ms)
  const request = (msg, pred, ms) => {
    const from = frames.length
    send(msg)
    return need(pred, from, ms)
  }
  const setting = (msg, pred) => request(msg, (f) => f.type === 'sessions' && pred(f))
  const create = async (model, agent) => {
    await setting({ type: 'set_listen_model', model }, (f) => f.listenModel === model && f.listenAgent === agent)
    const { session } = await request({ type: 'new_session', path: proj }, (f) => f.type === 'created')
    const hello = await request({ type: 'open', session }, (f) => f.type === 'hello' && f.session?.id === session)
    check(hello.session.agent === agent && hello.session.model === model,
      'listener ' + agent + ': ' + JSON.stringify([hello.session.agent, hello.session.model]))
    return session
  }
  const turn = async (session, text) => {
    const from = frames.length
    const client_id = randomUUID()
    const end = await request({ type: 'send', session, text, client_id }, (f) => event(session, 'turn_end')(f) && f.event.body.clientId === client_id, 45000)
    await need((f) => f.type === 'status' && f.session === session && !f.busy, frames.indexOf(end), 20000)
    return frames.slice(from, frames.indexOf(end)).findLast(event(session, 'assistant'))?.event
  }
  const review = async (session) => {
    const from = frames.length
    send({ type: 'review', session })
    await need((f) => f.type === 'review_status' && f.session === session && !f.running, from, 45000)
    const card = frames.slice(from).find(event(session, 'review'))?.event.body
    if (!card) throw new Error('review produced no card: ' + JSON.stringify(frames.slice(from).filter(event(session, 'system'))))
    return card
  }
  const sideChat = async (session, model, text) => {
    let id
    try {
      let requestId = randomUUID()
      const opened = await request({ type: 'side_open', session, request: requestId, model }, (f) => f.type === 'side_opened' && f.request === requestId)
      if (!opened.side) throw new Error(opened.error || 'side chat did not open')
      id = opened.side
      requestId = randomUUID()
      const answer = await request({ type: 'side_ask', side: id, request: requestId, text }, (f) => f.type === 'side_answer' && f.request === requestId)
      return { agent: opened.agent, ...answer }
    } finally {
      if (id && ws.readyState === WebSocket.OPEN) send({ type: 'side_close', side: id })
    }
  }
  return { ws, frames, send, need, request, setting, create, turn, review, sideChat }
}

async function fallbackReview(c, session, model, dir, path, label) {
  await c.setting({ type: 'set_goal_review_model', model }, (f) => f.goalReviewModel === model)
  const codeBefore = threads(log(path)).length
  const piBefore = piPrompts(dir).length
  const card = await c.review(session)
  const prompts = piPrompts(dir).slice(piBefore).filter((p) => p.prompt.includes('<transcript>'))
  check(card.model === model && prompts.some((p) => p.model === model) && threads(log(path)).length === codeBefore,
    label + ': ' + JSON.stringify([card.model, prompts.map((p) => p.model), codeBefore, threads(log(path)).length]))
}

async function stageTwo(c) {
  await c.need((f) => f.type === 'sessions' && f.codexAvailable && f.codexModels?.some((m) => m.value === astra))
  await c.setting({ type: 'set_agent', agent: 'pi' }, (f) => f.agentChoice === 'pi')
  const list = await c.request({ type: 'models' }, (f) => f.type === 'models')
  check([claude, sol, unlisted].every((m) => list.options?.some((o) => o.value === m)), 'fake pi catalog: ' + list.options?.map((m) => m.value).join(','))
  await c.setting({ type: 'set_file_history', on: true }, (f) => f.fileHistory === true)
  const session = await c.create(claude, 'pi')
  await c.setting({ type: 'set_model_roles', roles: { smol: sol } }, (f) => f.modelRoles?.smol === sol)

  let before = log(codexLog).length
  const rewrite = await c.request({ type: 'improve_prompt', session, text: 'Rewrite this draft ' + tag }, (f) => f.type === 'improved' && f.session === session)
  let rows = log(codexLog).slice(before)
  let start = threads(rows)[0]?.params
  check(rewrite.text?.startsWith('codex-fake') && start?.model === raw(sol) && start.ephemeral === true
    && sameFolder(start.cwd, join(dataDir, 'reviewer')) && start.config.mcp_servers.matlab?.enabled === false
    && start.config.features.shell_tool === false && start.config.features.unified_exec === false
    && start.config.web_search === 'disabled' && !start.developerInstructions && readOnly(turns(rows)[0]?.params),
  'smol helper uses an ephemeral tool-less turn: ' + JSON.stringify(start))

  const answer = await c.turn(session, 'Review and debate this answer ' + tag + ' [fake-debate-agree-at:1]')
  await c.setting({ type: 'set_goal_review_model', model: astra }, (f) => f.goalReviewModel === astra)
  await c.setting({ type: 'set_goal_review_effort', effort: 'xhigh' }, (f) => f.goalReviewEffort === 'xhigh')
  before = log(codexLog).length
  const reviewed = await c.review(session)
  rows = log(codexLog).slice(before)
  start = threads(rows)[0]?.params
  const reviewTurn = turns(rows)[0]?.params
  check(reviewed.model === astra && reviewed.text?.includes('fake codex pass') && start?.model === raw(astra)
    && start.ephemeral === true && sameFolder(start.cwd, proj) && !start.developerInstructions
    && start.config.features.shell_tool !== false && readOnly(reviewTurn) && reviewTurn.effort === 'xhigh',
  'Claude turn reviewed by Codex: ' + JSON.stringify([reviewed.model, reviewed.text?.slice(0, 80), start?.cwd, reviewTurn?.effort]))

  before = log(codexLog).length
  const piBefore = piPrompts(dataDir).length
  const debateFrom = c.frames.length
  c.send({ type: 'debate', session, seq: answer?.seq, turns: 3 })
  await c.need((f) => f.type === 'debate_status' && f.session === session && !f.running, debateFrom, 45000)
  const debate = c.frames.slice(debateFrom).find(event(session, 'debate'))?.event.body
  const debateTurns = turns(log(codexLog).slice(before)).filter((r) => textOf(r.params).startsWith('[labdesk 토론'))
  const piDebate = piPrompts(dataDir).slice(piBefore).filter((p) => p.prompt.startsWith('[labdesk 토론'))
  check(debate?.turnsUsed === 1 && debate.conclusion?.startsWith('codex-fake')
    && debate.participants.map((p) => p.model).join(',') === [claude, sol].join(',')
    && debateTurns.length === 2 && debateTurns.every((r) => r.params.model === raw(sol) && readOnly(r.params))
    && piDebate.length === 1 && piDebate[0].model === claude,
  'debate reached a conclusion after Claude and Codex agreed: ' + JSON.stringify([debate?.turnsUsed, debate?.judge, debateTurns.length, piDebate.length]))

  const codexSession = await c.create(sol, 'codex')
  before = log(codexLog).length
  const codexSide = await c.sideChat(codexSession, undefined, 'Codex side ' + tag)
  rows = log(codexLog).slice(before)
  start = threads(rows)[0]?.params
  check(codexSide.agent === 'codex' && codexSide.text?.startsWith('codex-fake ' + raw(sol))
    && start?.ephemeral === true && sameFolder(start.cwd, proj) && !!start.developerInstructions && readOnly(turns(rows)[0]?.params),
  'Codex side chat uses the session model and guide: ' + codexSide.text?.slice(0, 80))
  before = log(codexLog).length
  const piSide = await c.sideChat(session, sol, 'GPT side on pi ' + tag)
  check(piSide.agent === 'pi' && piSide.text?.includes('model=' + sol) && threads(log(codexLog).slice(before)).length === 0,
    'pi side chat keeps pi for the same GPT ID: ' + piSide.text?.slice(0, 150))

  await c.request({ type: 'open', session }, (f) => f.type === 'hello' && f.session?.id === session)
  await c.setting({ type: 'set_goal_cand_model', model: sol }, (f) => f.goalCandModel === sol)
  await c.setting({ type: 'set_goal_cand_effort', effort: 'max' }, (f) => f.goalCandEffort === 'max')
  const patchName = tag + '-patch.txt'
  const shellName = tag + '-shell.txt'
  const outsideFile = resolve(outside, tag + '-blocked.txt')
  const task = `write: ${patchName}\nshellwrite: ${shellName}\nwrite: ${outsideFile}\nshellwrite: ${outsideFile}\nrun: git push --force`
  before = log(codexLog).length
  const from = c.frames.length
  c.send({ type: 'send', session, client_id: randomUUID(), text: '[pi-mcp delegate_work ' + JSON.stringify({ task }) + ']' })
  const running = (await c.need((f) => event(session, 'delegate')(f) && f.event.body.state === 'running', from)).event.body
  const result = (await c.need((f) => event(session, 'delegate')(f) && f.event.body.id === running.id && f.event.body.state !== 'running', from, 60000)).event.body
  const changes = (await c.need((f) => event(session, 'file_changes')(f) && f.event.body.clientId === running.id, from)).event.body
  rows = log(codexLog).slice(before)
  start = threads(rows.filter((r) => r.helper === 'work'))[0]?.params
  const worker = turns(rows).find((r) => r.helper === 'work')?.params
  const evidence = turns(rows).map((r) => textOf(r.params)).find((t) => t.startsWith('<<LABDESK-DELEGATE-REVIEW>>')) || ''
  check(result.state === 'done' && result.harness === 'Codex' && result.why === 'fake codex pass' && start?.model === raw(sol)
    && start.ephemeral === true && start.sandbox === 'workspace-write' && start.approvalPolicy === 'untrusted'
    && sameFolder(start.cwd, proj) && !!start.developerInstructions && worker?.effort === 'max'
    && worker.sandboxPolicy?.type === 'workspaceWrite' && worker.approvalPolicy === 'untrusted',
  'delegated Codex worker uses the guide and approval rules: ' + JSON.stringify([result.state, result.harness, start?.cwd, worker?.effort, result.error]))
  check(existsSync(join(proj, patchName)) && existsSync(join(proj, shellName))
    && [patchName, shellName].every((name) => changes.files?.some((f) => f.path === name) && evidence.includes('파일: ' + name)),
  'both the patch and the command write reached the reviewer: ' + JSON.stringify(changes.files?.map((f) => f.path)))
  check(!existsSync(outsideFile) && result.report?.includes('write declined') && result.report.includes('command declined')
    && result.report.includes('shell write blocked by workspace sandbox')
    && !c.frames.slice(from).some((f) => f.type === 'permission' && f.session === session),
  'outside write and dangerous command refused without a permission card: ' + result.report?.slice(-180))
  const resultEnd = await c.need((f) => event(session, 'turn_end')(f) && f.event.body.clientId === running.id, from, 45000)
  await c.need((f) => f.type === 'status' && f.session === session && !f.busy, c.frames.indexOf(resultEnd))

  await fallbackReview(c, session, unlisted, dataDir, codexLog, 'GPT absent from Codex stayed on pi')

  await c.setting({ type: 'set_goal_review_model', model: null }, (f) => !f.goalReviewModel)
  await c.turn(session, 'Automatic reviewer failure ' + tag + ' [fake-codex-review-fail]')
  before = log(codexLog).length
  const piBeforeFailure = piPrompts(dataDir).length
  const failureFrom = c.frames.length
  c.send({ type: 'review', session })
  await c.need((f) => f.type === 'review_status' && f.session === session && !f.running, failureFrom, 45000)
  const failureFrames = c.frames.slice(failureFrom)
  const attempted = turns(log(codexLog).slice(before)).find((r) => textOf(r.params).includes('[fake-codex-review-fail]'))
  const note = failureFrames.find((f) => event(session, 'system')(f) && f.event.body.text?.includes('fake Codex review failure'))
  // Item 4-51 decision 3: a failed automatic other-company reviewer gives way to the session model.
  const fellBack = piPrompts(dataDir).slice(piBeforeFailure).filter((p) => p.prompt.includes('[fake-codex-review-fail]'))
  const card = failureFrames.find(event(session, 'review'))
  check(attempted?.params.model === raw(sol) && fellBack.some((p) => p.model === claude) && card?.event.body.model === claude,
  'failed automatic Codex reviewer gave way to the session model: ' + JSON.stringify([attempted?.params.model, fellBack.map((p) => p.model), card?.event.body.model, note?.event.body.text]))
}

async function signedOutCheck() {
  const fixture = mkdtempSync(join(resolve(dataDir), tag + '-signed-out-'))
  const output = join(fixture, 'server.log')
  const path = join(fixture, 'codex.jsonl')
  const harnesses = join(fixture, 'harnesses')
  const profile = join(fixture, 'pi-home')
  mkdirSync(harnesses)
  mkdirSync(profile)
  writeFileSync(join(harnesses, 'pi.installed'), '')
  const ext = process.platform === 'win32' ? '.exe' : ''
  const bin = process.env.LABDESK_TEST_EXE || fileURLToPath(new URL('../../target/debug/labdesk' + ext, import.meta.url))
  const fake = join(dirname(bin), 'fake-acp-agent' + ext)
  const port = createServer()
  await new Promise((done, fail) => port.once('error', fail).listen(0, '127.0.0.1', done))
  const number = port.address().port
  await new Promise((done) => port.close(done))
  const url = 'http://127.0.0.1:' + number
  const fd = openSync(output, 'a')
  let child, c
  try {
    child = spawn(bin, ['--port', String(number), '--token', token, '--no-tailscale-auth', '--agent', fake,
      '--data-dir', fixture, '--project', resolve(proj)], {
      stdio: ['ignore', fd, fd], windowsHide: true,
      env: { ...process.env, LABDESK_NO_KEEPER: '1', LABDESK_HARNESS_TEST: harnesses,
        LABDESK_CODEX_CLI: fileURLToPath(new URL('../../crates/server/codex/fake-codex.mjs', import.meta.url)),
        LABDESK_PI_CLI: fileURLToPath(new URL('../../crates/server/pi/fake-pi.mjs', import.meta.url)),
        FAKE_PI_HOME: profile, FAKE_PI_MODELS: [claude, sol].join(','), FAKE_CODEX_LOG: path, FAKE_CODEX_LOGGED_OUT: '1' },
    })
  } finally {
    closeSync(fd)
  }
  const exited = once(child, 'exit')
  exited.catch(() => {})
  try {
    await poll(() => fetch(url, { signal: AbortSignal.timeout(1000) }).then(() => true, () => false), 'signed-out server: ' + output, 20000)
    c = await connect(url)
    await c.need((f) => f.type === 'sessions' && f.codexAvailable === false)
    await poll(() => log(path).some((r) => r.method === 'account/read'), 'signed-out probe')
    await c.setting({ type: 'set_agent', agent: 'pi' }, (f) => f.agentChoice === 'pi')
    // pi's model list is read on the first models request after pi is chosen.
    await c.request({ type: 'models' }, (f) => f.type === 'models' && f.options?.some((o) => o.value === claude))
    const session = await c.create(claude, 'pi')
    await c.turn(session, 'GPT review while signed out ' + tag)
    await fallbackReview(c, session, sol, fixture, path, 'signed-out GPT reviewer stayed on pi')
  } finally {
    c?.ws.close()
    if (child.exitCode === null && child.signalCode === null) child.kill()
    await exited
  }
}

function alive(pid) {
  try { process.kill(pid, 0); return true } catch (e) { if (e.code !== 'ESRCH') throw e; return false }
}

let client
try {
  mkdirSync(outside, { recursive: true })
  client = await connect(base)
  await stageTwo(client)
  client.ws.close()
  await signedOutCheck()
} catch (e) {
  check(false, e.message + ' (server log: ' + serverLog + ')')
} finally {
  client?.ws.close()
  const ephemeral = log(codexLog).filter((r) => r.helper)
  const pids = [...new Set(ephemeral.flatMap((r) => [r.pid, r.bridgePid]).filter(Boolean))]
  try {
    await poll(() => pids.every((pid) => !alive(pid)), 'Codex helper processes to exit', 10000)
    check(pids.length > 0, 'Codex app-server and bridge processes exited: ' + pids.join(','))
  } catch (e) {
    check(false, e.message + ': ' + pids.filter(alive).join(','))
  }
  const saved = turns(ephemeral).filter((r) => existsSync(join(dataDir, 'codex', 'fake-threads', r.params.threadId + '.json')))
  check(ephemeral.length > 0 && saved.length === 0, 'saved ephemeral threads: ' + saved.length)
  for (const path of [join(proj, tag + '-patch.txt'), join(proj, tag + '-shell.txt'), join(outside, tag + '-blocked.txt')]) {
    rmSync(path, { force: true })
  }
}
console.log(fails.length ? 'FAILED ' + fails.length : 'ALL OK')
process.exit(fails.length ? 1 : 0)
