// Item 4-60 stage 3. Use a dedicated server with LABDESK_CLAUDE_CLI, LABDESK_PI_CLI and
// LABDESK_CODEX_CLI pointing to the fakes, FAKE_CLAUDE_LOG, FAKE_CLAUDE_CONTEXT_STEP=200000,
// LABDESK_NO_KEEPER=1, and agy hidden. FAKE_PI_MODELS must include Sonnet 5.4 and Sol.
// The wiki is created under projDir.
// Usage: node m4-claude-goal.mjs <base> <token> <projDir> <outsideDir> <dataDir> <serverLog> <claudeLog>
import { randomUUID } from 'node:crypto'
import { existsSync, mkdirSync, readFileSync, writeFileSync } from 'node:fs'
import { join, resolve } from 'node:path'

const [base, token, proj, outside, dataDir, serverLog, claudeLog] = process.argv.slice(2)
const opus = 'anthropic/claude-opus-5-5'
const sonnet = 'anthropic/claude-sonnet-5-5'
const unlisted = 'anthropic/claude-sonnet-5-4'
const sol = 'openai-codex/gpt-6.2-sol'
const tag = 'claude-goal-' + randomUUID().slice(0, 8)
const names = ['c1', 'c2', 'c3']
const scores = [3, 6, 4]
const contextStep = 200000
const contextWindow = 1000000
const deadline = Date.now() + 280000
const fails = []
const frames = []
let ws
const check = (ok, what) => { if (!ok) fails.push(what); console.log((ok ? 'ok   ' : 'FAIL ') + what) }
const sleep = (ms) => new Promise((done) => setTimeout(done, ms))
const log = (path) => existsSync(path) ? readFileSync(path, 'utf8').split('\n').filter(Boolean).map((line) => JSON.parse(line)) : []
const claudeRows = () => log(claudeLog)
const piPrompts = () => log(join(dataDir, 'pi', 'fake-pi-prompts.log'))
const prompt = (row) => row?.message?.content || ''
const option = (row, flag) => row?.argv?.includes(flag) ? row.argv[row.argv.indexOf(flag) + 1] : undefined
const candidatePrompt = (text) => /· 후보 c[123]\n너는 이 후보/.test(text)
const sameFolder = (a, b) => !!a && resolve(a) === resolve(b)
const event = (session, kind) => (f) => f.type === 'event' && f.session === session && f.event.kind === kind
const goalCard = (session, what) => (f) => event(session, 'goal')(f) && f.event.body.what === what
const idle = (session) => (f) => f.type === 'status' && f.session === session && !f.busy
const usage = (session) => (f) => f.type === 'usage' && f.session === session
const permission = (session, from) => frames.slice(from).some((f) => (f.type === 'permission' && f.session === session)
  || (f.type === 'hello' && f.session?.id === session && f.permissions?.length))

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
const need = (pred, from = 0, ms) => poll(() => {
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

async function goalRound(session, label, denied) {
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
    if (i === 0 && denied) actions.unshift('W ' + denied.path + '|outside write', 'run: ' + denied.command)
    writeFileSync(join(script, 'steps-' + name + '.txt'), actions.join(' ;; ') + '\n')
  }

  const claudeBefore = claudeRows().length
  const piBefore = piPrompts().length
  const from = frames.length
  const text = '/goal 후보 시험 [goal-fake:' + script + ']\n평가: node score.cjs\n폴더: ' + work
    + '\n지표: score 최대\n잠금: score.cjs\n예산: 1회 30분'
  send({ type: 'goal', session, text })
  const round = (await need(goalCard(session, 'round'), from, 60000)).event.body
  const done = await need(goalCard(session, 'done'), from, 20000)
  await need(idle(session), frames.indexOf(done))
  const observed = names.map((name) => round.candidates?.find((c) => c.cand === name)?.value)
  const kept = readFileSync(join(work, 'x.txt'), 'utf8').trim()
  check(round.verdict === 'keep' && kept === '6' && observed.every((v, i) => v === scores[i]),
    label + ' completed and kept the best candidate: ' + JSON.stringify([round.verdict, kept, observed]))
  const rows = claudeRows().slice(claudeBefore)
  const starts = rows.filter((r) => r.type === 'start' && r.helper === 'work' && r.argv.includes('--permission-prompt-tool'))
  const piWorkers = piPrompts().slice(piBefore).filter((p) => candidatePrompt(p.prompt))
  return { work, rows, starts, piWorkers, card: permission(session, from) }
}

function checkClaudeWorkers(round, model, label) {
  const workers = round.rows.filter((r) => r.type === 'user' && candidatePrompt(prompt(r)))
  const inits = round.rows.filter((r) => r.type === 'system' && r.subtype === 'init' && workers.some((w) => w.pid === r.pid))
  check(round.starts.length === 3 && workers.length === 3 && inits.length === 3 && round.piWorkers.length === 0
    && names.every((name) => {
      const start = round.starts.find((r) => sameFolder(r.cwd, join(round.work, 'labdesk-candidates', name)))
      return start?.guide && !start.argv.includes('--mcp-config') && start.argv.includes('--no-session-persistence')
        && option(start, '--effort') === 'max'
        && workers.some((r) => r.pid === start.pid && r.helper === 'work' && prompt(r).includes('· 후보 ' + name + '\n'))
    }) && inits.every((r) => r.model === model && r.mcp_servers.length === 0),
  label + ': ' + JSON.stringify(round.starts.map((r) => [r.cwd, r.guide, r.mcp, option(r, '--effort')]))
    + ', models=' + inits.map((r) => r.model).join(','))
}

async function contextMeter(session) {
  const from = frames.length
  const client_id = randomUUID()
  // A tool call makes result.usage bigger than the last assistant message's context.
  const end = await request({ type: 'send', session, client_id, text: 'Check context ' + tag + '\nrun: echo meter' },
    (f) => event(session, 'turn_end')(f) && f.event.body.clientId === client_id)
  const current = (await need(usage(session), from)).update
  check(current.used === contextStep && current.size === contextWindow && end.event.body.usage?.used === contextStep,
    'chat reported last-call context and window: ' + JSON.stringify(current))
  await need(idle(session), frames.indexOf(end))
  const beforeCompact = frames.length
  const compact = await request({ type: 'compact', session },
    (f) => event(session, 'system')(f) && f.event.body?.source === 'control')
  const reduced = (await need(usage(session), beforeCompact)).update
  await need(idle(session), frames.indexOf(compact))
  check(compact.event.body.text.includes('/compact →') && reduced.used === 10 && reduced.size === contextWindow,
    'compaction updated the context meter: ' + JSON.stringify(reduced))
}

async function wikiKeeper() {
  const wiki = join(proj, tag + '-wiki')
  const inbox = join(wiki, 'inbox')
  const commands = ['git pull', 'git push']
  const page = 'keeper-note.md'
  mkdirSync(inbox, { recursive: true })
  writeFileSync(join(wiki, 'index.md'), '# 시험 위키\n')
  // Item 4-62 stage 2: the keeper needs a wiki with its tools (WIKI_RULES.md is written below).
  mkdirSync(join(wiki, 'tools'), { recursive: true }); for (const f of ['check_wiki.py', 'wiki_inbox.py']) writeFileSync(join(wiki, 'tools', f), '# fixture\n')
  writeFileSync(join(wiki, 'WIKI_RULES.md'), '<!-- fake-claude-keeper -->\n'
    + commands.map((c) => 'run: ' + c + '\n').join('') + 'write: ' + page + '\n')
  writeFileSync(join(inbox, 'event.md'), '# T3 시험 사건\n출처: 시험 위키\n')
  const setWiki = (dir, inbox) => request({ type: 'set_wiki', dir, inbox }, (f) => f.type === 'dream' && f.wiki?.dir === (dir || null))
  const choose = (model) => setting('set_wiki_keeper_model', { model }, (f) => f.wikiKeeperModel === model)
  const ended = new Map()

  async function batch() {
    const from = frames.length
    const before = claudeRows().length
    const reply = await request({ type: 'wiki_apply' }, (f) => f.type === 'wiki_keeper' || f.type === 'error')
    if (reply.type === 'error') throw new Error(reply.error)
    const id = reply.session
    return poll(async () => {
      const hello = await open(id)
      const previous = ended.get(id) || 0
      const terminal = hello.events.findLast((e) => e.kind === 'turn_end' && e.body.clientId?.startsWith('wiki-') && e.seq > previous)
      if (hello.busy || !terminal) return null
      ended.set(id, terminal.seq)
      const batchEvents = hello.events.filter((e) => e.seq > previous && e.seq < terminal.seq)
      const approvals = batchEvents.filter((e) => e.kind === 'auto_approval' && e.body.decision === 'allow').map((e) => e.body.command)
      const report = batchEvents.findLast((e) => e.kind === 'assistant')?.body.text
      const rows = claudeRows().slice(before)
      const start = rows.find((r) => r.type === 'start' && !r.helper && sameFolder(r.cwd, wiki) && r.argv.includes('--permission-prompt-tool'))
      return { session: hello.session, terminal, report, approvals, card: permission(id, from), rows, start }
    }, 'keeper batch ' + id, 35000)
  }

  try {
    await setWiki(wiki, inbox)
    await choose(unlisted)
    const pi = await batch()
    check(pi.session.agent === 'pi' && pi.session.options.wikiKeeper === true, 'first keeper ran on ' + pi.session.agent)
    await choose(sonnet)
    const claude = await batch()
    const retired = (await open(pi.session.id)).session
    check(claude.session.agent === 'claude' && claude.session.model === sonnet && claude.session.options.wikiKeeper === true
      && claude.session.id !== pi.session.id && retired.title.endsWith('(이전)') && retired.options.wikiKeeper === false,
    'Claude Code replaced the idle pi keeper: ' + JSON.stringify([claude.session.agent, claude.session.model, retired.title]))
    const writes = claude.rows.filter((r) => r.type === 'permission' && r.name === 'Write' && r.input.file_path === page)
    check(!claude.card && commands.every((c) => claude.approvals.includes(c)) && writes.some((r) => r.allowed)
      && existsSync(join(wiki, page)) && claude.report?.endsWith('WIKI_RESULT: ok'),
    'keeper ran git and wrote inside the wiki without a card: ' + JSON.stringify([claude.approvals, writes.map((r) => r.allowed), claude.report]))
    const cliSession = option(claude.start, '--session-id')
    check(cliSession && claude.start.settings?.autoMemoryEnabled === false && claude.start.guide
      && !claude.start.argv.includes('--setting-sources') && !!claude.start.mcp?.mcpServers?.labdesk,
    'keeper uses a normal Claude Code session with guide and labdesk MCP: ' + JSON.stringify([cliSession, claude.start?.guide, Object.keys(claude.start?.mcp?.mcpServers || {})]))

    // Re-saving the wiki restarts idle runtimes. The same keeper resumes for batch two.
    await setWiki(wiki, inbox)
    const resumed = await batch()
    const firstUse = claude.terminal.body.usage
    const secondUse = resumed.terminal.body.usage
    check(cliSession && resumed.session.id === claude.session.id && option(resumed.start, '--resume') === cliSession
      && firstUse?.used === contextStep && secondUse?.used === 2 * contextStep && secondUse?.size === contextWindow
      && resumed.session.title === '📚 위키 반영',
    'keeper resumed and crossed 300k during its second batch: ' + JSON.stringify([resumed.session.title, firstUse, secondUse]))

    const fresh = await batch()
    const old = (await open(claude.session.id)).session
    check(fresh.session.id !== old.id && fresh.session.agent === 'claude' && fresh.session.model === sonnet && old.title.endsWith('(이전)')
      && fresh.terminal.body.usage?.used === contextStep,
    'context rotated the Claude Code keeper at the next batch: ' + JSON.stringify([old.title, fresh.session.id, fresh.terminal.body.usage]))

    await choose(sol)
    const codex = await batch()
    check(codex.session.agent === 'codex' && codex.session.model === sol,
      'the Sol keeper still ran on Codex: ' + JSON.stringify([codex.session.agent, codex.session.model]))
  } finally {
    await setWiki('', '')
  }
}

try {
  ws = new WebSocket(base.replace(/^http/, 'ws') + '/ws', { headers: { cookie: 'labdesk_token=' + token } })
  ws.onmessage = (m) => frames.push(JSON.parse(m.data))
  await poll(() => ws.readyState === WebSocket.OPEN, 'WebSocket open', 10000)
  const catalog = await need((f) => f.type === 'sessions' && f.claudeAvailable && f.codexAvailable
    && f.claudeModels?.some((m) => m.value === sonnet) && f.codexModels?.some((m) => m.value === sol))
  check(catalog.claudeModels.some((m) => m.value === opus) && !catalog.claudeModels.some((m) => m.value === unlisted),
    'fake Claude catalog has Opus and Sonnet 5.5 and omits 5.4: ' + catalog.claudeModels.map((m) => m.value).join(','))
  await setting('set_agent', { agent: 'pi' }, (f) => f.agentChoice === 'pi')
  const piModels = await request({ type: 'models' }, (f) => f.type === 'models')
  check(piModels.options?.some((m) => m.value === unlisted), 'fake pi catalog has Sonnet 5.4: ' + piModels.options?.map((m) => m.value).join(','))
  await setting('set_file_history', { on: true }, (f) => f.fileHistory === true)
  await setting('set_write_guard', { on: true }, (f) => f.writeGuard === true)
  await setting('set_goal_review_model', { model: sol }, (f) => f.goalReviewModel === sol)
  await setting('set_goal_cand_effort', { effort: 'max' }, (f) => f.goalCandEffort === 'max')
  await setting('set_goal_cand_model', { model: sonnet }, (f) => f.goalCandModel === sonnet)
  const pi = await create(unlisted, 'pi')
  const denied = { path: resolve(outside, tag + '-blocked.txt'), command: 'rm -rf candidate-fixture' }
  const first = await goalRound(pi, 'pi-with-sonnet', denied)
  checkClaudeWorkers(first, 'claude-sonnet-5-5', 'pi round launched three Claude Code workers')
  const answers = first.rows.filter((r) => r.type === 'permission' && r.helper === 'work')
  check(answers.filter((r) => r.name === 'Write' && r.input.file_path === 'x.txt' && r.allowed).length === 3
    && answers.some((r) => r.name === 'Write' && r.input.file_path === denied.path && !r.allowed)
    && answers.some((r) => r.name === 'Bash' && r.input.command === denied.command && !r.allowed)
    && !existsSync(denied.path) && !first.card,
  'inside writes allowed and outside write and dangerous command denied without a card: '
    + JSON.stringify(answers.map((r) => [r.input.file_path || r.input.command, r.allowed])))

  await setting('set_goal_cand_model', { model: null }, (f) => f.goalCandModel === null)
  const claude = await create(opus, 'claude')
  await contextMeter(claude)
  await setting('set_listen_model', { model: sonnet }, (f) => f.listenModel === sonnet && f.listenAgent === 'claude')
  const automatic = await goalRound(claude, 'claude-automatic')
  checkClaudeWorkers(automatic, 'claude-opus-5-5', 'Claude Code round used its own session model for all three workers')
  const main = automatic.rows.find((r) => r.type === 'user' && !r.helper && prompt(r).includes('후보 시험'))
  const mainText = prompt(main)
  check(mainText.includes('일꾼 3개') && mainText.includes('```candidates') && !mainText.includes('task 도구') && !mainText.includes('task 호출'),
    'main Claude Code turn was asked for hypotheses: ' + mainText.match(/후보 규칙[^\n]*/)?.[0])

  await setting('set_goal_cand_model', { model: unlisted }, (f) => f.goalCandModel === unlisted)
  const fallback = await goalRound(pi, 'pi-with-unlisted')
  check(fallback.piWorkers.length === 3 && fallback.piWorkers.every((p) => p.model === unlisted) && fallback.starts.length === 0,
    'unlisted Sonnet workers ran on pi: ' + JSON.stringify([fallback.piWorkers.map((p) => p.model), fallback.starts.length]))
  await wikiKeeper()
} catch (e) {
  check(false, e.message + ' (server log: ' + serverLog + ')')
} finally {
  ws?.close()
}
console.log(fails.length ? 'FAILED ' + fails.length : 'ALL OK')
process.exit(fails.length ? 1 : 0)
