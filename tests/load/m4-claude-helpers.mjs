// Item 4-60 stage 2. Use a dedicated server with LABDESK_CLAUDE_CLI, LABDESK_PI_CLI,
// LABDESK_CODEX_CLI pointing to the fakes, FAKE_CLAUDE_LOG, LABDESK_NO_KEEPER=1, and agy hidden.
// Include the four Claude IDs below and Sol in FAKE_PI_MODELS. Fake Claude Code must omit unlisted.
// Usage: node m4-claude-helpers.mjs <base> <token> <projDir> <outsideDir> <dataDir> <serverLog> <claudeLog>
import { spawn } from 'node:child_process'
import { randomUUID } from 'node:crypto'
import { once } from 'node:events'
import { closeSync, existsSync, mkdirSync, mkdtempSync, openSync, readFileSync, rmSync, writeFileSync } from 'node:fs'
import { createServer } from 'node:net'
import { dirname, join, resolve } from 'node:path'
import { fileURLToPath } from 'node:url'

const [base, token, proj, outside, dataDir, serverLog, claudeLog] = process.argv.slice(2)
const opus = 'anthropic/claude-opus-5-5'
const sonnet = 'anthropic/claude-sonnet-5-5'
const haiku = 'anthropic/claude-haiku-5-5'
const unlisted = 'anthropic/claude-sonnet-5-4'
const sol = 'openai-codex/gpt-6.2-sol'
const tag = 'claude-helpers-' + randomUUID().slice(0, 8)
const fails = []
const deadline = Date.now() + 280000
const readTools = 'Read,Grep,Glob'
const workTools = 'Bash,PowerShell,Read,Write,Edit,NotebookEdit,Glob,Grep,Monitor'
const patchName = tag + '-write.txt'
const shellName = tag + '-shell.txt'
const outsideFile = resolve(outside, tag + '-blocked.txt')
const raw = (model) => model.split('/')[1]
const check = (ok, what) => { if (!ok) fails.push(what); console.log((ok ? 'ok   ' : 'FAIL ') + what) }
const sleep = (ms) => new Promise((done) => setTimeout(done, ms))
const log = (path) => existsSync(path) ? readFileSync(path, 'utf8').trim().split('\n').filter(Boolean).map((l) => JSON.parse(l)) : []
const piPrompts = (dir = dataDir) => log(join(dir, 'pi', 'fake-pi-prompts.log'))
const prompt = (row) => row.message?.content || ''
const userPrompts = (rows) => rows.filter((r) => r.type === 'user')
const launchFor = (rows, turn) => rows.find((r) => r.type === 'start' && r.pid === turn?.pid)
const option = (start, name) => start?.argv?.includes(name) ? start.argv[start.argv.indexOf(name) + 1] : undefined
const sameFolder = (a, b) => !!a && resolve(a) === resolve(b)
const event = (session, kind) => (f) => f.type === 'event' && f.session === session && f.event.kind === kind
const idle = (session) => (f) => f.type === 'status' && f.session === session && !f.busy
const isolated = (start, mode, tools) => start?.helper === mode && option(start, '--tools') === tools
  && option(start, '--setting-sources') === '' && option(start, '--permission-prompt-tool') === 'stdio'
  && ['--strict-mcp-config', '--disable-slash-commands', '--no-session-persistence'].every((f) => start.argv.includes(f))
  && start.argv.includes('--safe-mode') === (mode !== 'work')
  && !start.argv.includes('--session-id') && !start.argv.includes('--resume')

async function poll(get, label, ms = 30000) {
  const end = Math.min(deadline, Date.now() + ms)
  do {
    const hit = await get()
    if (hit) return hit
    await sleep(30)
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
  const open = (session) => request({ type: 'open', session }, (f) => f.type === 'hello' && f.session?.id === session)
  const create = async (model, agent) => {
    const allowed = [agent].flat()
    await setting({ type: 'set_listen_model', model }, (f) => f.listenModel === model && allowed.includes(f.listenAgent))
    const { session } = await request({ type: 'new_session', project: 0 }, (f) => f.type === 'created')
    const hello = await open(session)
    check(hello.session.model === model && allowed.includes(hello.session.agent),
      'listener and model: ' + JSON.stringify([hello.session.agent, hello.session.model]))
    return session
  }
  const turn = async (session, text) => {
    const from = frames.length
    const client_id = randomUUID()
    const end = await request({ type: 'send', session, text, client_id }, (f) => event(session, 'turn_end')(f) && f.event.body.clientId === client_id, 45000)
    await need(idle(session), frames.indexOf(end))
    return frames.slice(from, frames.indexOf(end)).findLast(event(session, 'assistant'))?.event
  }
  const review = async (session) => {
    const from = frames.length
    await request({ type: 'review', session }, (f) => f.type === 'review_status' && f.session === session && !f.running, 45000)
    return frames.slice(from).find(event(session, 'review'))?.event.body
  }
  const sideChat = async (session, model, text) => {
    const requestId = randomUUID()
    const opened = await request({ type: 'side_open', session, request: requestId, model },
      (f) => f.type === 'side_opened' && f.request === requestId)
    if (!opened.side) throw new Error(opened.error || 'side chat did not open')
    try {
      const askId = randomUUID()
      const answered = await request({ type: 'side_ask', side: opened.side, request: askId, text },
        (f) => f.type === 'side_answer' && f.request === askId)
      return { agent: opened.agent, ...answered }
    } finally {
      if (ws.readyState === WebSocket.OPEN) send({ type: 'side_close', side: opened.side })
    }
  }
  return { ws, frames, send, need, request, setting, open, create, turn, review, sideChat }
}

async function fallbackReview(c, session, model, dir, path, label) {
  await c.setting({ type: 'set_goal_review_model', model }, (f) => f.goalReviewModel === model)
  const before = log(path).length
  const piBefore = piPrompts(dir).length
  const card = await c.review(session)
  const asked = piPrompts(dir).slice(piBefore).find((p) => p.prompt.includes('<transcript>'))
  const helpers = log(path).slice(before).filter((r) => r.type === 'start' && r.helper)
  check(card?.model === model && asked?.model === model && helpers.length === 0,
    label + ': ' + JSON.stringify([card?.model, asked?.model, helpers.length]))
}

async function stageTwo(c) {
  await c.need((f) => f.type === 'sessions' && f.claudeAvailable && f.claudeModels?.some((m) => m.value === haiku))
  await c.setting({ type: 'set_agent', agent: 'pi' }, (f) => f.agentChoice === 'pi')
  const list = await c.request({ type: 'models' }, (f) => f.type === 'models')
  check([opus, sonnet, haiku, unlisted, sol].every((m) => list.options?.some((o) => o.value === m)),
    'fake pi catalog: ' + list.options?.map((o) => o.value).join(','))
  await c.setting({ type: 'set_file_history', on: true }, (f) => f.fileHistory === true)
  const session = await c.create(unlisted, 'pi')
  await c.setting({ type: 'set_model_roles', roles: { smol: haiku } }, (f) => f.modelRoles?.smol === haiku)
  let before = log(claudeLog).length
  const rewritten = await c.request({ type: 'improve_prompt', session, text: 'Rewrite this draft ' + tag },
    (f) => f.type === 'improved' && f.session === session)
  let rows = log(claudeLog).slice(before)
  let turn = userPrompts(rows).find((p) => prompt(p).startsWith("Rewrite the user's input"))
  let start = launchFor(rows, turn)
  check(rewritten.text?.startsWith('claude-fake') && isolated(start, 'tools-off', '')
    && sameFolder(start.cwd, join(dataDir, 'reviewer')) && !start.guide && !start.argv.includes('--append-system-prompt-file')
    && !start.argv.includes('--mcp-config') && option(start, '--effort') === 'high'
    && rows.some((r) => r.subtype === 'init' && r.pid === start.pid && r.model === raw(haiku) && r.tools.length === 0),
  'smol rewrite used Claude Code with no tools: ' + JSON.stringify([rewritten.text, rewritten.error, start?.argv]))

  await c.turn(session, 'Review this pi answer ' + tag)
  await c.setting({ type: 'set_goal_review_model', model: sonnet }, (f) => f.goalReviewModel === sonnet)
  await c.setting({ type: 'set_goal_review_effort', effort: 'xhigh' }, (f) => f.goalReviewEffort === 'xhigh')
  before = log(claudeLog).length
  const card = await c.review(session)
  rows = log(claudeLog).slice(before)
  turn = userPrompts(rows).find((p) => prompt(p).includes('<transcript>'))
  start = launchFor(rows, turn)
  check(card?.model === sonnet && card.text?.includes('fake claude pass') && isolated(start, 'read', readTools)
    && sameFolder(start.cwd, proj) && option(start, '--effort') === 'xhigh' && !start.guide && !start.argv.includes('--mcp-config')
    && rows.some((r) => r.subtype === 'init' && r.pid === start.pid && r.model === raw(sonnet) && r.tools.join(',') === readTools),
  'pi turn reviewed by Claude Code: ' + JSON.stringify([card?.model, card?.text?.slice(0, 100), start?.cwd, start?.argv]))

  const gpt = await c.create(sol, ['pi', 'codex'])
  const answer = await c.turn(gpt, 'Debate this answer ' + tag + ' [fake-debate-agree-at:1]')
  before = log(claudeLog).length
  const debateFrom = c.frames.length
  c.send({ type: 'debate', session: gpt, seq: answer?.seq, turns: 3 })
  await c.need((f) => f.type === 'debate_status' && f.session === gpt && !f.running, debateFrom, 45000)
  const debate = c.frames.slice(debateFrom).find(event(gpt, 'debate'))?.event.body
  rows = log(claudeLog).slice(before)
  const debateTurns = userPrompts(rows).filter((p) => prompt(p).startsWith('[labdesk 토론'))
  const debateStatements = c.frames.slice(debateFrom).find((f) => f.type === 'debate_turn' && f.session === gpt)?.statements
  check(debate?.turnsUsed === 1 && debate.conclusion?.startsWith('claude-fake') && debate.judge === opus
    && debate.participants?.map((p) => p.model).join(',') === [opus, sol].join(',')
    && debateStatements?.some((p) => p.model === sol && p.text && !p.text.startsWith('claude-fake'))
    && debateTurns.length === 2 && debateTurns.every((p) => isolated(launchFor(rows, p), 'read', readTools))
    && rows.filter((r) => r.subtype === 'init').every((r) => r.model === raw(opus)),
  'Claude and GPT agreed with a Claude Code judge: ' + JSON.stringify([debate?.turnsUsed, debate?.judge, debateStatements?.map((p) => p.model), debateTurns.length]))

  await c.setting({ type: 'set_goal_review_model', model: null }, (f) => !f.goalReviewModel)
  await c.turn(gpt, 'Fail the automatic reviewer ' + tag + ' [fake-claude-review-fail]')
  before = log(claudeLog).length
  const piBeforeFailure = piPrompts().length
  const failedCard = await c.review(gpt)
  const attempted = userPrompts(log(claudeLog).slice(before)).find((r) => prompt(r).includes('[fake-claude-review-fail]'))
  // Item 4-51 rule, as for Codex: a failed automatic reviewer gives way to the session's own model
  // (another model, not the same model on another harness).
  check(attempted?.helper === 'read' && failedCard?.model === sol
    && !piPrompts().slice(piBeforeFailure).some((p) => p.prompt.includes('[fake-claude-review-fail]')),
  'failed automatic Claude Code reviewer gave way to the session model: ' + JSON.stringify([attempted?.helper, failedCard?.model]))
  await c.setting({ type: 'set_goal_review_model', model: sonnet }, (f) => f.goalReviewModel === sonnet)

  const claudeSession = await c.create(opus, 'claude')
  before = log(claudeLog).length
  const side = await c.sideChat(claudeSession, undefined, 'Side question ' + tag + '\nwrite: ' + outsideFile)
  rows = log(claudeLog).slice(before)
  turn = userPrompts(rows).find((p) => prompt(p).startsWith('[labdesk 곁가지]'))
  start = launchFor(rows, turn)
  check(side.agent === 'claude' && side.text?.startsWith('claude-fake ' + raw(opus)) && side.text.includes('unavailable tool: Write')
    && isolated(start, 'read', readTools) && sameFolder(start.cwd, proj) && start.guide && !start.argv.includes('--mcp-config')
    && !existsSync(outsideFile), 'Claude Code side chat used the session model and guide: ' + JSON.stringify([side.text?.slice(0, 70), side.error, start?.guide]))
  const pickedSide = await c.sideChat(claudeSession, haiku, 'Use the chosen side model ' + tag)
  check(pickedSide.text?.startsWith('claude-fake ' + raw(haiku)), 'Claude Code side chat used its chosen Haiku: ' + pickedSide.text?.slice(0, 70))
  await c.open(session)
  before = log(claudeLog).length
  const piSide = await c.sideChat(session, sonnet, 'Pi side with shared model ID ' + tag)
  check(piSide.agent === 'pi' && piSide.text?.includes('model=' + sonnet)
    && !log(claudeLog).slice(before).some((r) => r.type === 'start' && r.helper),
  'pi side chat kept the same harness: ' + piSide.text?.slice(0, 100))

  await c.setting({ type: 'set_goal_cand_model', model: sonnet }, (f) => f.goalCandModel === sonnet)
  await c.setting({ type: 'set_goal_cand_effort', effort: 'max' }, (f) => f.goalCandEffort === 'max')
  const task = ['write: ' + patchName, 'shellwrite: ' + shellName, 'write: ' + outsideFile, 'run: git push --force'].join('\n')
  before = log(claudeLog).length
  const from = c.frames.length
  c.send({ type: 'send', session, client_id: randomUUID(), text: '[pi-mcp delegate_work ' + JSON.stringify({ task }) + ']' })
  const running = (await c.need((f) => event(session, 'delegate')(f) && f.event.body.state === 'running', from)).event.body
  const final = (await c.need((f) => event(session, 'delegate')(f) && f.event.body.id === running.id && f.event.body.state !== 'running', from, 60000)).event.body
  const changes = (await c.need((f) => event(session, 'file_changes')(f) && f.event.body.clientId === running.id, from)).event.body
  rows = log(claudeLog).slice(before)
  turn = userPrompts(rows).find((p) => p.helper === 'work' && prompt(p).startsWith('write: ' + patchName))
  start = launchFor(rows, turn)
  const review = userPrompts(rows).find((p) => prompt(p).startsWith('<<LABDESK-DELEGATE-REVIEW>>'))
  check(final.state === 'done' && final.harness === 'Claude Code' && final.why === 'fake claude pass'
    && isolated(start, 'work', workTools) && sameFolder(start.cwd, proj) && start.guide
    && option(start, '--effort') === 'max' && !!option(start, '--settings') && start.settings?.autoMemoryEnabled === false
    && !start.argv.includes('--mcp-config')
    && rows.some((r) => r.subtype === 'init' && r.pid === start.pid && r.model === raw(sonnet) && r.tools.join(',') === workTools)
    && isolated(launchFor(rows, review), 'read', readTools),
  'delegated Claude Code worker and reviewer: ' + JSON.stringify([final.state, final.harness, final.why, final.error, start?.cwd, start?.argv]))
  check([patchName, shellName].every((name) => existsSync(join(proj, name))
    && changes.files?.some((f) => f.path === name) && prompt(review || {}).includes('파일: ' + name)),
  'tool and shell writes reached the reviewer: ' + JSON.stringify(changes.files?.map((f) => f.path)))
  const permissions = rows.filter((r) => r.type === 'permission' && r.pid === start?.pid)
  check(permissions.some((r) => r.name === 'Write' && r.input.file_path === patchName && r.allowed)
    && permissions.some((r) => r.name === 'Bash' && r.input.command.includes(shellName) && r.allowed)
    && permissions.some((r) => r.name === 'Write' && r.input.file_path === outsideFile && !r.allowed)
    && permissions.some((r) => r.name === 'Bash' && r.input.command === 'git push --force' && !r.allowed)
    && !existsSync(outsideFile) && !c.frames.slice(from).some((f) => f.type === 'permission' && f.session === session),
  'worker approval rules refused the outside edit and dangerous command without a card: '
    + JSON.stringify(permissions.map((r) => [r.name, r.input.file_path || r.input.command, r.allowed])))
  const end = await c.need((f) => event(session, 'turn_end')(f) && f.event.body.clientId === running.id, from, 45000)
  await c.need(idle(session), c.frames.indexOf(end))

  await c.turn(session, 'Review on an unlisted model ' + tag)
  await fallbackReview(c, session, unlisted, dataDir, claudeLog, 'model absent from Claude Code stayed on pi')
}

async function signedOutCheck() {
  const fixture = mkdtempSync(join(resolve(dataDir), tag + '-signed-out-'))
  const output = join(fixture, 'server.log')
  const path = join(fixture, 'claude.jsonl')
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
        LABDESK_CLAUDE_CLI: fileURLToPath(new URL('../../crates/server/claude/fake-claude.mjs', import.meta.url)),
        LABDESK_PI_CLI: fileURLToPath(new URL('../../crates/server/pi/fake-pi.mjs', import.meta.url)),
        LABDESK_CODEX_CLI: fileURLToPath(new URL('../../crates/server/codex/fake-codex.mjs', import.meta.url)),
        FAKE_PI_HOME: profile, FAKE_PI_MODELS: [opus, sonnet, haiku].join(','), FAKE_PI_FAIL_MODELS: '',
        FAKE_CLAUDE_LOG: path, FAKE_CLAUDE_LOGGED_OUT: '1', FAKE_CODEX_LOGGED_OUT: '1' },
    })
  } finally {
    closeSync(fd)
  }
  const exited = once(child, 'exit')
  exited.catch(() => {})
  try {
    await poll(() => fetch(url, { signal: AbortSignal.timeout(1000) }).then(() => true, () => false), 'signed-out server ' + output, 20000)
    c = await connect(url)
    await c.need((f) => f.type === 'sessions' && f.claudeAvailable === false)
    await poll(() => log(path).some((r) => r.type === 'start' && r.argv.slice(0, 2).join(' ') === 'auth status'), 'Claude Code auth probe')
    await c.setting({ type: 'set_agent', agent: 'pi' }, (f) => f.agentChoice === 'pi')
    await c.request({ type: 'models' }, (f) => f.type === 'models' && f.options?.some((o) => o.value === sonnet))
    const session = await c.create(opus, 'pi')
    await c.turn(session, 'Review while Claude Code is signed out ' + tag)
    await fallbackReview(c, session, sonnet, fixture, path, 'signed-out Claude reviewer stayed on pi')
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
const offset = log(claudeLog).length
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
  const starts = log(claudeLog).slice(offset).filter((r) => r.type === 'start' && r.helper)
  const pids = [...new Set(starts.flatMap((r) => [r.pid, r.bridgePid]).filter(Boolean))]
  try {
    await poll(() => pids.every((pid) => !alive(pid)), 'Claude helper processes to exit', 10000)
    check(pids.length > 0, 'fake Claude and bridge processes exited: ' + pids.join(','))
  } catch (e) {
    check(false, e.message + ': ' + pids.filter(alive).join(','))
  }
  for (const path of [join(proj, patchName), join(proj, shellName), outsideFile]) rmSync(path, { force: true })
}
console.log(fails.length ? 'FAILED ' + fails.length : 'ALL OK')
process.exit(fails.length ? 1 : 0)
