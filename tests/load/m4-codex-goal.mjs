// Item 4-52 stage 3. Use a dedicated server with fake Codex, fake pi, FAKE_CODEX_LOG
// and LABDESK_NO_KEEPER=1. FAKE_PI_MODELS must include Claude, Sol and Terra.
// Usage: node m4-codex-goal.mjs <base> <token> <projDir> <outsideDir> <dataDir> <serverLog> <codexLog>
import { randomUUID } from 'node:crypto'
import { existsSync, mkdirSync, readFileSync, writeFileSync } from 'node:fs'
import { join, resolve } from 'node:path'

const [base, token, proj, outside, dataDir, serverLog, codexLog] = process.argv.slice(2)
const claude = 'anthropic/claude-opus-5-5'
const sol = 'openai-codex/gpt-6.2-sol'
const astra = 'openai-codex/gpt-6.2-astra'
const terra = 'openai-codex/gpt-5.6-terra'
const raw = (model) => model.split('/')[1]
const tag = 'codex-goal-' + randomUUID().slice(0, 8)
const names = ['c1', 'c2', 'c3']
const scores = [3, 6, 4]
const deadline = Date.now() + 280000
const fails = []
const frames = []
let ws
const check = (ok, what) => { if (!ok) fails.push(what); console.log((ok ? 'ok   ' : 'FAIL ') + what) }
const sleep = (ms) => new Promise((done) => setTimeout(done, ms))
const log = (path) => existsSync(path) ? readFileSync(path, 'utf8').split('\n').filter(Boolean).map((line) => JSON.parse(line)) : []
const codexRows = () => log(codexLog)
const piPrompts = () => log(join(dataDir, 'pi', 'fake-pi-prompts.log'))
const textOf = (p) => p?.input?.[0]?.text || ''
const candidatePrompt = (text) => /· 후보 c[123]\n너는 이 후보/.test(text)
const sameFolder = (a, b) => !!a && resolve(a) === resolve(b)
const event = (session, kind) => (f) => f.type === 'event' && f.session === session && f.event.kind === kind
const goalCard = (session, what) => (f) => event(session, 'goal')(f) && f.event.body.what === what
const idle = (session) => (f) => f.type === 'status' && f.session === session && !f.busy
const permission = (session, from) => frames.slice(from).some((f) => f.session === session && f.type === 'permission'
  || f.type === 'hello' && f.session?.id === session && f.permissions?.length)

async function poll(get, label, ms = 30000) {
  const end = Math.min(deadline, Date.now() + ms)
  do {
    const hit = await get()
    if (hit) return hit
    await sleep(30)
  } while (Date.now() < end)
  throw new Error('timeout: ' + label)
}

const send = (m) => ws.send(JSON.stringify(m))
const need = (pred, from, ms) => poll(() => {
  if (ws.readyState !== WebSocket.OPEN) throw new Error('WebSocket closed')
  return frames.slice(from).find(pred)
}, pred.toString().slice(0, 150), ms)
const request = (message, pred, ms) => {
  const from = frames.length
  send(message)
  return need(pred, from, ms)
}
const setting = (type, fields, pred) => request({ type, ...fields }, (f) => f.type === 'sessions' && pred(f))
const open = (id) => request({ type: 'open', session: id }, (f) => f.type === 'hello' && f.session?.id === id)

async function create(model, agent) {
  await setting('set_listen_model', { model }, (f) => f.listenModel === model && f.listenAgent === agent)
  const { session } = await request({ type: 'new_session', path: proj }, (f) => f.type === 'created')
  const hello = await open(session)
  check(hello.session.agent === agent && hello.session.model === model,
    'listener model and harness: ' + JSON.stringify([hello.session.model, hello.session.agent]))
  return session
}

async function goalRound(session, label, escalation) {
  await open(session)
  const work = join(proj, tag + '-' + label)
  const script = join(outside, tag + '-' + label)
  mkdirSync(work, { recursive: true })
  mkdirSync(script, { recursive: true })
  writeFileSync(join(work, 'x.txt'), '1')
  writeFileSync(join(work, 'score.cjs'), "const fs = require('node:fs')\nconsole.log('score=' + Number(fs.readFileSync(__dirname + '/x.txt', 'utf8')))\n")
  const candidates = names.map((name, i) => ({ name, hypothesis: '가설 ' + (i + 1) }))
  writeFileSync(join(script, 'steps.txt'), 'b candidates ' + JSON.stringify(candidates) + '\n')
  for (const [i, { name, hypothesis }] of candidates.entries()) {
    const journal = { candidate: name, hypothesis, mechanism: '점수는 x와 같다', basis: '추측', param: 'x', similar_to: '없음' }
    const actions = ['W x.txt|' + scores[i], 'b journal ' + JSON.stringify(journal)]
    if (i === 0 && escalation) actions.unshift('escalate: ' + escalation)
    writeFileSync(join(script, 'steps-' + name + '.txt'), actions.join(' ;; ') + '\n')
  }

  const codexBefore = codexRows().length
  const piBefore = piPrompts().length
  const from = frames.length
  const target = '/goal 후보 시험 [goal-fake:' + script + ']\n평가: node score.cjs\n폴더: ' + work
    + '\n지표: score 최대\n잠금: score.cjs\n예산: 1회 30분'
  send({ type: 'goal', session, text: target })
  const round = (await need(goalCard(session, 'round'), from, 60000)).event.body
  const done = await need(goalCard(session, 'done'), from, 20000)
  await need(idle(session), frames.indexOf(done))
  const observed = names.map((name) => round.candidates?.find((c) => c.cand === name)?.value)
  const kept = readFileSync(join(work, 'x.txt'), 'utf8').trim()
  check(round.verdict === 'keep' && kept === '6' && observed.every((v, i) => v === scores[i]),
    label + ' completed, each candidate wrote in its folder: ' + JSON.stringify([round.verdict, kept, observed]))
  return { work, from, rows: codexRows().slice(codexBefore), piWorkers: piPrompts().slice(piBefore).filter((p) => candidatePrompt(p.prompt)) }
}

function checkCodexWorkers(round, model, label) {
  const starts = round.rows.filter((r) => r.helper === 'work' && r.method === 'thread/start').map((r) => r.params)
  const workers = round.rows.filter((r) => r.method === 'turn/start' && candidatePrompt(textOf(r.params)))
  check(starts.length === 3 && workers.length === 3 && round.piWorkers.length === 0
    && names.every((name) => starts.some((p) => sameFolder(p.cwd, join(round.work, 'labdesk-candidates', name))))
    && starts.every((p) => p.ephemeral === true && p.model === raw(model) && p.sandbox === 'workspace-write'
      && p.approvalPolicy === 'untrusted' && !!p.developerInstructions && p.config.mcp_servers.matlab?.enabled === false
      && p.config.features.apps === false && p.config.features.plugins === false && p.config.web_search === 'disabled')
    && workers.every((r) => r.helper === 'work' && r.params.model === raw(model) && r.params.effort === 'max'
      && r.params.sandboxPolicy?.type === 'workspaceWrite' && r.params.approvalPolicy === 'untrusted'),
  label + ': ' + JSON.stringify(starts.map((p) => [p.model, p.cwd, p.ephemeral, p.sandbox, !!p.developerInstructions]))
    + ', turns=' + JSON.stringify(workers.map((r) => [r.params.model, r.params.effort, r.params.sandboxPolicy?.type])))
}

async function delegation(session) {
  const command = 'echo delegated-' + tag
  const before = codexRows().length
  const from = frames.length
  send({ type: 'send', session, client_id: randomUUID(), text: '[pi-mcp delegate_work ' + JSON.stringify({ task: 'escalate: ' + command }) + ']' })
  const running = (await need((f) => event(session, 'delegate')(f) && f.event.body.state === 'running', from)).event.body
  const result = (await need((f) => event(session, 'delegate')(f) && f.event.body.id === running.id && f.event.body.state !== 'running', from, 45000)).event.body
  const end = await need((f) => event(session, 'turn_end')(f) && f.event.body.clientId === running.id, from)
  await need(idle(session), frames.indexOf(end))
  const escalated = codexRows().slice(before).find((r) => r.method === 'fake/escalation' && r.params.command === command)
  check(result.state === 'done' && result.harness === 'Codex' && escalated?.params.result === 'escalated ran'
    && result.report?.includes('escalated ran') && !permission(session, from),
  'project worker allowed a safe escalation: ' + JSON.stringify([result.state, result.harness, escalated?.params.result, result.error]))
}

const setWiki = (dir, inbox) => request({ type: 'set_wiki', dir, inbox }, (f) => f.type === 'dream' && f.wiki?.dir === (dir || null))
const keeperPrompt = (p) => textOf(p).includes('[labdesk 위키 반영]')

async function wikiKeeper() {
  const wiki = join(proj, tag + '-wiki')
  const inbox = join(wiki, 'inbox')
  const box = join(inbox, 'event.md')
  const rules = join(wiki, 'WIKI_RULES.md')
  const command = 'echo keeper-' + tag
  const commands = ['git pull', 'git push', command]
  const fakeRules = '<!-- fake-codex-keeper -->\nrun: git pull\nrun: git push\nescalate: ' + command + '\n'
  const ended = new Map()
  mkdirSync(inbox, { recursive: true })
  writeFileSync(join(wiki, 'index.md'), '# 시험 위키\n')
  // Item 4-62 stage 2: the keeper needs a wiki with its tools (WIKI_RULES.md is written below).
  mkdirSync(join(wiki, 'tools'), { recursive: true }); for (const f of ['check_wiki.py', 'wiki_inbox.py']) writeFileSync(join(wiki, 'tools', f), '# fixture\n')
  writeFileSync(rules, fakeRules)
  writeFileSync(box, '# T3 시험 사건\n출처: 시험 위키\n')

  async function batch() {
    const from = frames.length
    const reply = await request({ type: 'wiki_apply' }, (f) => f.type === 'wiki_keeper' || f.type === 'error')
    if (reply.type === 'error') throw new Error(reply.error)
    const id = reply.session
    return poll(async () => {
      const hello = await open(id)
      const terminal = hello.events.findLast((e) => e.kind === 'turn_end' && e.body.clientId?.startsWith('wiki-') && e.seq > (ended.get(id) || 0))
      if (hello.busy || !terminal) return null
      ended.set(id, terminal.seq)
      const approvals = hello.events.filter((e) => e.kind === 'auto_approval' && e.seq < terminal.seq && e.body.decision === 'allow').map((e) => e.body.command)
      return { session: hello.session, terminal, approvals, card: permission(id, from) }
    }, 'keeper batch ' + id, 35000)
  }

  try {
    await setWiki(wiki, inbox)
    await setting('set_wiki_keeper_model', { model: claude }, (f) => f.wikiKeeperModel === claude)
    const pi = await batch()
    check(pi.session.agent === 'pi' && pi.session.options.wikiKeeper === true,
      'first keeper is pi: ' + JSON.stringify([pi.session.agent, pi.session.title]))
    await setting('set_wiki_keeper_model', { model: sol }, (f) => f.wikiKeeperModel === sol)
    const before = codexRows().length
    const codex = await batch()
    const rows = codexRows().slice(before)
    const start = rows.find((r) => r.method === 'thread/start' && sameFolder(r.params.cwd, wiki))?.params
    const turn = rows.find((r) => r.method === 'turn/start' && keeperPrompt(r.params))?.params
    const escalated = rows.find((r) => r.method === 'fake/escalation' && r.params.threadId === turn?.threadId && r.params.command === command)
    const retired = await open(pi.session.id)
    check(codex.session.agent === 'codex' && codex.session.model === sol && codex.session.id !== pi.session.id
      && codex.session.options.wikiKeeper === true && retired.session.title.endsWith('(이전)') && retired.session.options.wikiKeeper === false,
    'Codex replaced the idle pi keeper: ' + JSON.stringify([codex.session.agent, codex.session.model, retired.session.title]))
    check(start?.sandbox === 'danger-full-access' && start.ephemeral === false && start.approvalPolicy === 'untrusted'
      && turn?.sandboxPolicy?.type === 'dangerFullAccess' && turn.approvalPolicy === 'untrusted' && !codex.card
      && commands.every((c) => codex.approvals.includes(c)) && escalated?.params.result === 'escalated ran',
    'keeper used full access and auto-approved its commands: ' + JSON.stringify([start?.sandbox, turn?.sandboxPolicy, codex.approvals, escalated?.params.result]))

    // Saving the wiki settings restarts an idle runtime. The same keeper resumes with full access.
    writeFileSync(rules, fakeRules + 'usage: 310000\n')
    await setWiki(wiki, inbox)
    const resumeAt = codexRows().length
    const resumed = await batch()
    const resumedRows = codexRows().slice(resumeAt)
    const resume = resumedRows.find((r) => r.method === 'thread/resume' && r.params.threadId === turn?.threadId)?.params
    const resumedTurn = resumedRows.find((r) => r.method === 'turn/start' && keeperPrompt(r.params))?.params
    check(resumed.session.id === codex.session.id && resume?.sandbox === 'danger-full-access'
      && resumedTurn?.sandboxPolicy?.type === 'dangerFullAccess' && resumed.terminal.body.usage?.used === 310000,
    'resumed keeper retained full access and recorded context use: ' + JSON.stringify([resumed.session.id, resume?.sandbox, resumed.terminal.body.usage]))

    const next = await batch()
    const old = await open(codex.session.id)
    check(next.session.id !== old.session.id && next.session.agent === 'codex' && old.session.title.endsWith('(이전)'),
      'Codex usage rotated the long keeper at the next batch: ' + JSON.stringify([old.session.title, next.session.id]))
    const oldAt = codexRows().length
    const client_id = randomUUID()
    await request({ type: 'send', session: old.session.id, client_id, text: 'Retired keeper ' + tag },
      (f) => event(old.session.id, 'turn_end')(f) && f.event.body.clientId === client_id)
    const oldRows = codexRows().slice(oldAt)
    const oldResume = oldRows.find((r) => r.method === 'thread/resume')?.params
    const oldTurn = oldRows.find((r) => r.method === 'turn/start')?.params
    check(oldResume?.threadId === turn?.threadId && oldResume?.sandbox === 'workspace-write' && oldTurn?.sandboxPolicy?.type === 'workspaceWrite',
      'retired keeper resumed its history with the workspace sandbox: ' + JSON.stringify([oldResume?.sandbox, oldTurn?.sandboxPolicy]))

    // A GPT model Codex does not list stays on pi (pi lists it).
    await setting('set_wiki_keeper_model', { model: terra }, (f) => f.wikiKeeperModel === terra)
    const unlisted = await batch()
    check(unlisted.session.agent === 'pi' && unlisted.session.model === terra && unlisted.session.id !== next.session.id,
      'unlisted GPT keeper ran on pi: ' + JSON.stringify([unlisted.session.agent, unlisted.session.model]))
  } finally {
    // The fakes leave events in the inbox, so each manual batch has the same fixture.
    await setWiki('', '')
  }
}

try {
  ws = new WebSocket(base.replace(/^http/, 'ws') + '/ws', { headers: { cookie: 'labdesk_token=' + token } })
  ws.onmessage = (m) => frames.push(JSON.parse(m.data))
  await poll(() => ws.readyState === WebSocket.OPEN, 'WebSocket open', 10000)
  const catalog = await need((f) => f.type === 'sessions' && f.codexAvailable && f.codexModels?.some((m) => m.value === astra), 0)
  check(catalog.codexModels.some((m) => m.value === sol) && !catalog.codexModels.some((m) => m.value === terra),
    'fake Codex catalog has Sol and omits Terra: ' + catalog.codexModels.map((m) => m.value).join(','))
  await setting('set_agent', { agent: 'pi' }, (f) => f.agentChoice === 'pi')
  const piModels = await request({ type: 'models' }, (f) => f.type === 'models')
  check([claude, sol, terra].every((m) => piModels.options?.some((o) => o.value === m)),
    'fake pi catalog: ' + piModels.options?.map((m) => m.value).join(','))
  await setting('set_file_history', { on: true }, (f) => f.fileHistory === true)
  await setting('set_goal_review_model', { model: sol }, (f) => f.goalReviewModel === sol)
  await setting('set_goal_cand_effort', { effort: 'max' }, (f) => f.goalCandEffort === 'max')
  await setting('set_goal_cand_model', { model: sol }, (f) => f.goalCandModel === sol)
  const pi = await create(claude, 'pi')
  const command = 'echo candidate-' + tag
  const first = await goalRound(pi, 'pi-with-sol', command)
  checkCodexWorkers(first, sol, 'pi round used three ephemeral Codex workers')
  const declined = first.rows.find((r) => r.method === 'fake/escalation' && r.helper === 'work' && r.params.command === command)
  check(declined?.params.result === 'escalation declined' && !permission(pi, first.from),
    'candidate refused escalation without a card: ' + declined?.params.result)
  await delegation(pi)

  await setting('set_goal_cand_model', { model: null }, (f) => f.goalCandModel === null)
  const codex = await create(astra, 'codex')
  await setting('set_listen_model', { model: sol }, (f) => f.listenModel === sol && f.listenAgent === 'codex')
  const automatic = await goalRound(codex, 'codex-automatic')
  checkCodexWorkers(automatic, astra, 'Codex round used the session model for all three workers')
  const main = automatic.rows.find((r) => r.method === 'turn/start' && !r.helper && textOf(r.params).includes('후보 시험'))
  const mainText = textOf(main?.params)
  check(main?.params.model === raw(astra) && main.params.sandboxPolicy?.type === 'workspaceWrite'
    && mainText.includes('일꾼 3개') && mainText.includes('candidates')
    && !mainText.includes('task 도구') && !mainText.includes('task 호출'),
  'main Codex turn kept workspace access and asked for hypotheses: '
    + JSON.stringify([main?.params.sandboxPolicy?.type, mainText.match(/후보 규칙[^\n]*/)?.[0]]))

  await setting('set_goal_cand_model', { model: terra }, (f) => f.goalCandModel === terra)
  const fallback = await goalRound(pi, 'pi-with-terra')
  const codexWorkers = fallback.rows.filter((r) => r.method === 'thread/start' && r.helper === 'work')
  check(fallback.piWorkers.length === 3 && fallback.piWorkers.every((p) => p.model === terra) && codexWorkers.length === 0,
    'unlisted GPT workers fell back to pi: ' + JSON.stringify([fallback.piWorkers.map((p) => p.model), codexWorkers.length]))
  await wikiKeeper()
} catch (e) {
  check(false, e.message + ' (server log: ' + serverLog + ')')
} finally {
  ws?.close()
}
console.log(fails.length ? 'FAILED ' + fails.length : 'ALL OK')
process.exit(fails.length ? 1 : 0)
