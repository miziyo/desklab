// Item 4-60 stage 1. The server uses LABDESK_CLAUDE_CLI and LABDESK_PI_CLI with their fakes.
// Usage: node m4-claude.mjs <base> <token> <projDir> <outsideDir> <dataDir> <serverLog> <claudeLog>
import { spawn } from 'node:child_process'
import { randomUUID } from 'node:crypto'
import { once } from 'node:events'
import { closeSync, existsSync, mkdirSync, mkdtempSync, openSync, readFileSync, rmSync, writeFileSync } from 'node:fs'
import { createServer } from 'node:net'
import { join, resolve } from 'node:path'
import { fileURLToPath } from 'node:url'
import { runInNewContext } from 'node:vm'
const KO_TX = { tx: (s, ...v) => (Array.isArray(s) ? s.reduce((a, x, i) => a + String(v[i - 1]) + x) : s), sx: (t) => t } // the page's Korean text helpers (PR 11)

const [base, token, proj, outside, dataDir, serverLog, claudeLog] = process.argv.slice(2)
const model = 'anthropic/claude-opus-5-5'
const sonnet = 'anthropic/claude-sonnet-5-5'
const rawModel = model.split('/')[1]
const fails = []
const check = (ok, what) => { if (!ok) fails.push(what); console.log((ok ? 'ok   ' : 'FAIL ') + what) }
const sleep = (ms) => new Promise((r) => setTimeout(r, ms))
const log = (path) => existsSync(path) ? readFileSync(path, 'utf8').trim().split('\n').filter(Boolean).map((l) => JSON.parse(l)) : []
const chatFiles = [resolve(proj, 'claude-' + randomUUID() + '.txt'), resolve(outside, 'claude-' + randomUUID() + '.txt')]
const option = (start, name) => start?.argv?.includes(name) ? start.argv[start.argv.indexOf(name) + 1] : undefined
const isChat = (e) => e.type === 'start' && (e.argv.includes('--session-id') || e.argv.includes('--resume'))

async function connect(url) {
  const frames = []
  const ws = new WebSocket(url.replace(/^http/, 'ws') + '/ws', { headers: { cookie: 'labdesk_token=' + token } })
  ws.onmessage = (msg) => frames.push(JSON.parse(msg.data))
  await new Promise((done, fail) => { ws.onopen = done; ws.onerror = fail })
  const until = async (predicate, from = 0, ms = 30000) => {
    const end = Date.now() + ms
    do {
      const hit = frames.slice(from).find(predicate)
      if (hit) return hit
      if (ws.readyState !== WebSocket.OPEN) throw new Error('WebSocket closed')
      await sleep(30)
    } while (Date.now() < end)
    throw new Error('timeout: ' + predicate.toString())
  }
  const send = (msg) => ws.send(JSON.stringify(msg))
  const row = (id) => frames.findLast((f) => f.type === 'sessions')?.sessions.find((s) => s.id === id)
  const open = async (session) => {
    const from = frames.length
    send({ type: 'open', session })
    await until((f) => f.type === 'hello' && f.session?.id === session, from)
  }
  const create = async () => {
    const from = frames.length
    send({ type: 'new_session', project: 0 })
    return (await until((f) => f.type === 'created', from)).session
  }
  const begin = (session, text) => {
    const from = frames.length
    const client_id = randomUUID()
    send({ type: 'send', session, text, client_id })
    return { session, from, client_id }
  }
  const finish = async ({ session, from, client_id }) => {
    const result = await until((f) => f.type === 'event' && f.session === session
      && ['turn_end', 'send_failed'].includes(f.event.kind) && f.event.body?.clientId === client_id, from)
    const evs = frames.slice(from).filter((f) => f.type === 'event' && f.session === session).map((f) => f.event)
    const answer = evs.filter((e) => ['assistant', 'message'].includes(e.kind)).map((e) => e.body?.text || '').join('')
    return { answer, result: result.event.body, evs, from }
  }
  const turn = (session, text) => finish(begin(session, text))
  const choosePi = async () => {
    const from = frames.length
    send({ type: 'set_agent', agent: 'pi' })
    await until((f) => f.type === 'sessions' && f.agentChoice === 'pi', from)
    const next = frames.length
    send({ type: 'models' })
    return (await until((f) => f.type === 'models' && Array.isArray(f.options), next)).options
  }
  const listener = async (agent, value = model) => {
    const from = frames.length
    send({ type: 'set_listen_model', model: value })
    return until((f) => f.type === 'sessions' && f.listenModel === value && f.listenAgent === agent, from)
  }
  return { ws, frames, send, until, row, open, create, begin, finish, turn, choosePi, listener }
}

// Run the served page's actual picker against the catalogs, with just the DOM calls it uses.
function pickerRows(page, models, catalog, pickerFor, claudeAvail) {
  const source = page.slice(page.indexOf('function renderModels()'), page.indexOf('function openModels(target)'))
  const rows = []
  const elements = {
    modelList: { appendChild: (row) => rows.push(row) },
    modelSearch: { value: 'claude' },
    roleEffortSel: { replaceChildren() {}, add() {} },
  }
  runInNewContext(source + '\nrenderModels()', {
    ...KO_TX,
    $: (id) => elements[id] ||= {},
    document: { createElement: () => ({}) },
    Option: function () {},
    pickerFor, models, claudeModels: catalog, claudeAvail, claudeSession: () => false,
    agyAvail: false, codexAvail: false, defaultEffort: 'high', EFFORT_NAMES: {},
    listenAgent: 'pi', pickedModel: () => model,
    modelRow: (m) => ({ value: m.value, querySelector: () => ({ remove() {} }) }),
  })
  return rows
}

async function chatChecks(c) {
  const offer = await c.until((f) => f.type === 'sessions' && f.claudeAvailable && f.claudeModels?.length)
  const values = offer.claudeModels.map((m) => m.value)
  const page = await fetch(base + '/', { headers: { cookie: 'labdesk_token=' + token } }).then((r) => r.text())
  const piList = await c.choosePi()
  check(piList.some((m) => m.value === model) && piList.some((m) => m.value === sonnet), 'pi offers both Claude IDs before filtering ' + piList.map((m) => m.value).join(','))
  check(values.includes(model) && values.includes(sonnet) && values.every((m) => m.startsWith('anthropic/claude-'))
    && new Set(values).size === values.length, 'Claude Code catalog skips the default alias ' + values.join(','))
  for (const picker of ['session', 'listen', 'review']) {
    const rows = pickerRows(page, piList, offer.claudeModels, picker, true)
    const count = rows.filter((r) => r.value === model).length
    const heading = rows.find((r) => r.id === 'claudeHead')?.textContent
    check(count === 1 && heading === (picker === 'review' ? undefined : 'Claude (Claude Code)'),
      picker + ' picker has one Opus entry and heading ' + (heading || '(base list)') + ' count=' + count)
  }
  const loggedOutRows = pickerRows(page, piList, offer.claudeModels, 'session', false)
  check(!loggedOutRows.some((r) => r.id === 'claudeHead') && loggedOutRows.some((r) => r.value === model), 'signed-out picker shows pi row count=' + loggedOutRows.length)

  await c.listener('claude')
  const before = log(claudeLog).length
  const s = await c.create()
  await c.open(s)
  let t = await c.turn(s, 'hello Claude')
  check(c.row(s)?.agent === 'claude' && t.answer.includes('claude-fake ' + rawModel)
    && t.answer.split('claude-fake').length === 2, 'new listener chat streams once on Claude Code ' + t.answer.slice(-95))
  const starts = log(claudeLog)
  const start = starts.slice(before).find(isChat)
  const mcp = start?.mcp?.mcpServers?.labdesk
  const noSecret = !!start && !start.argv.some((a) => token.length >= 8 && a.includes(token) || /authorization|bearer|automemoryenabled|https?:\/\//i.test(a))
  check(option(start, '--model') === 'opus' && option(start, '--permission-prompt-tool') === 'stdio'
    && option(start, '--append-system-prompt-file')?.endsWith('guide.md') && start.guide
    && option(start, '--settings')?.endsWith('settings.json') && start.settings?.autoMemoryEnabled === false
    && option(start, '--mcp-config')?.endsWith('mcp.json') && mcp?.type === 'http' && /\/mcp\//.test(mcp?.url || '')
    && Object.entries(mcp?.headers || {}).some(([k, v]) => k.toLowerCase() === 'authorization' && v === '<hidden>')
    && noSecret && start.backgroundDisabled && !start.argv.includes('--strict-mcp-config')
    && !start.argv.includes('--bare') && !start.argv.includes('--dangerously-skip-permissions'),
    'chat startup uses guide, settings and MCP files with no secret in argv ' +
      JSON.stringify({ guide: start?.guide, settings: start?.settings, mcp: !!mcp, noSecret, cwd: start?.cwd }))
  check(starts.some((r) => r.type === 'start' && r.argv.includes('--strict-mcp-config') && r.argv.includes('--no-session-persistence')
    && !r.argv.includes('--mcp-config')), 'model refresh used a separate probe with isolated MCP and no persistence')

  const cards = (from) => c.frames.slice(from).filter((f) => f.session === s && f.type === 'permission')
  t = await c.turn(s, 'run: echo claude-shell-ok')
  check(t.answer.includes('ran echo claude-shell-ok') && cards(t.from).length === 0, 'safe command without a card ' + t.answer.slice(-65))
  const danger = c.begin(s, 'run: git push --force')
  const card = await c.until((f) => f.type === 'permission' && f.session === s, danger.from)
  check(card.toolCall?.kind === 'execute' && card.toolCall.rawInput?.command === 'git push --force', 'dangerous command card shows ' + card.toolCall?.title)
  c.send({ type: 'permission_reply', session: s, perm_id: card.permId, option_id: 'reject_once' })
  check((await c.finish(danger)).answer.includes('denied:'), 'dangerous command declined ' + card.permId)

  mkdirSync(outside, { recursive: true })
  t = await c.turn(s, 'write: ' + chatFiles[0])
  check(existsSync(chatFiles[0]) && t.answer.includes('wrote ') && cards(t.from).length === 0, 'inside write file exists=' + existsSync(chatFiles[0]))
  t = await c.turn(s, 'write: ' + chatFiles[1])
  check(!existsSync(chatFiles[1]) && t.answer.includes('denied:') && t.evs.some((e) => e.body?.source === 'guard'), 'outside write refused ' + t.answer.slice(-75))

  t = await c.turn(s, 'mcp: ping')
  check(t.answer.includes('labdesk MCP allowed') && cards(t.from).length === 0, 'labdesk MCP allowed ' + t.answer.slice(-45))
  // User 2026-12-12: the user's own MCP tools run unasked; claude.ai connectors keep the card.
  t = await c.turn(s, 'user: ping')
  check(t.answer.includes('user MCP allowed') && cards(t.from).length === 0, 'user MCP ran unasked ' + t.answer.slice(-45))
  const userTool = c.begin(s, 'connector: send_message')
  const userCard = await c.until((f) => f.type === 'permission' && f.session === s, userTool.from)
  check(userCard.toolCall?.kind === 'other' && userCard.toolCall.title === 'mcp__claude_ai_Gmail__send_message'
    && userCard.toolCall.rawInput?.fixture === true, 'claude.ai connector showed a card ' + userCard.toolCall?.title)
  c.send({ type: 'permission_reply', session: s, perm_id: userCard.permId, option_id: 'allow_once' })
  check((await c.finish(userTool)).answer.includes('connector allowed'), 'connector used the approval ' + userCard.permId)
  t = await c.turn(s, 'ask: example')
  check(t.answer.includes('이 질문 도구를 쓸 수 없습니다') && cards(t.from).length === 0, 'AskUserQuestion denied ' + t.answer.slice(-70))

  const from = c.frames.length
  c.send({ type: 'compact', session: s })
  const compact = await c.until((f) => f.type === 'event' && f.session === s && f.event.body?.source === 'control', from)
  check(compact.event.body.text.includes('/compact →') && log(claudeLog).some((r) => r.type === 'user' && r.message?.content === '/compact'),
    'compaction finished ' + compact.event.body.text)
  const slow = c.begin(s, 'slow reply')
  await c.until((f) => f.type === 'chunk' && f.session === s && f.stream === 'assistant', slow.from)
  c.send({ type: 'cancel', session: s })
  t = await c.finish(slow)
  check(t.result.stopReason === 'cancelled' && log(claudeLog).some((r) => r.request?.subtype === 'interrupt'), 'interrupted turn ended ' + t.result.stopReason)
  t = await c.turn(s, 'fail: fake provider failure')
  check(t.result.error?.includes('fake provider failure'), 'provider error preserved ' + t.result.error)

  const pick = c.frames.length
  c.send({ type: 'set_model', session: s, model: sonnet })
  await c.until((f) => f.type === 'model' && f.session === s && f.model === sonnet, pick)
  t = await c.turn(s, 'full response only')
  check(t.answer.includes('claude-fake claude-sonnet-5-5:') && t.answer.split('claude-fake').length === 2
    && log(claudeLog).some((r) => r.request?.subtype === 'set_model' && r.request.model === 'sonnet'),
    'live model change and full-block fallback ' + t.answer.slice(-90))

  const effort = option(start, '--effort') === 'max' ? 'low' : 'max'
  const changed = c.frames.length
  const offset = log(claudeLog).length
  c.send({ type: 'set_options', session: s, options: { effort } })
  await c.until((f) => f.type === 'options' && f.session === s && f.options?.effort === effort, changed)
  t = await c.turn(s, 'recall previous after effort change')
  const relaunched = log(claudeLog).slice(offset).find(isChat)
  check(option(relaunched, '--effort') === effort && option(relaunched, '--resume') === option(start, '--session-id')
    && t.answer.includes('Previous: full response only'), 'effort changed on the same UUID ' + option(relaunched, '--resume') + ' ' + effort)
}

async function restartChecks() {
  const privateDir = mkdtempSync(join(resolve(dataDir), 'm4-claude-'))
  const logPath = join(privateDir, 'claude.jsonl')
  const output = join(privateDir, 'server.log')
  const harnesses = join(privateDir, 'harnesses')
  mkdirSync(harnesses)
  writeFileSync(join(harnesses, 'pi.installed'), '')
  const suffix = process.platform === 'win32' ? '.exe' : ''
  const bin = process.env.LABDESK_TEST_EXE || fileURLToPath(new URL('../../target/debug/labdesk' + suffix, import.meta.url))
  const fake = join(resolve(bin, '..'), 'fake-acp-agent' + suffix)
  const port = createServer()
  await new Promise((done, fail) => port.once('error', fail).listen(0, '127.0.0.1', done))
  const number = port.address().port
  await new Promise((done) => port.close(done))
  const url = 'http://127.0.0.1:' + number
  let child, exited, c
  const stop = async () => {
    c?.ws.close()
    if (child && child.exitCode === null && child.signalCode === null) child.kill()
    if (exited) await exited
  }
  const start = async (loggedOut) => {
    const fd = openSync(output, 'a')
    try {
      child = spawn(bin, ['--port', String(number), '--token', token, '--no-tailscale-auth',
        '--agent', fake, '--data-dir', privateDir, '--project', resolve(proj)], {
        stdio: ['ignore', fd, fd], windowsHide: true,
        env: { ...process.env, LABDESK_NO_KEEPER: '1', LABDESK_HARNESS_TEST: harnesses,
          FAKE_CLAUDE_LOG: logPath, FAKE_CLAUDE_LOGGED_OUT: loggedOut ? '1' : '0' },
      })
      exited = once(child, 'exit')
      exited.catch(() => {})
    } finally {
      closeSync(fd)
    }
    const end = Date.now() + 20000
    do {
      if (child.exitCode !== null || child.signalCode !== null) break
      const ready = await fetch(url, { signal: AbortSignal.timeout(1000) }).then(() => true, () => false)
      if (ready) return connect(url)
      await sleep(100)
    } while (Date.now() < end)
    throw new Error('restart test server did not start, see ' + output)
  }
  try {
    c = await start(true)
    await c.choosePi()
    const offer = await c.listener('pi')
    const old = await c.create()
    await c.open(old)
    const pi = await c.turn(old, 'Claude while signed out')
    check(offer.claudeAvailable === false && !offer.claudeModels && c.row(old)?.agent === 'pi'
      && pi.answer.includes('model=' + model) && !log(logPath).some(isChat), 'signed out: Claude hidden and Opus runs on pi ' + pi.answer.slice(-100))
    await stop()

    c = await start(false)
    await c.until((f) => f.type === 'sessions' && f.claudeAvailable)
    await c.listener('claude')
    await c.open(old)
    const retained = await c.turn(old, 'existing Opus chat after sign-in')
    check(c.row(old)?.agent === 'pi' && retained.answer.includes('pi-fake'), 'existing Opus chat retained pi ' + retained.answer.slice(-100))
    const chip = c.frames.length
    c.send({ type: 'set_model', session: old, model: sonnet })
    await c.until((f) => f.type === 'moved' && f.session === old, chip, 60000)
    await c.open(old)
    const moved = await c.turn(old, 'after chip change')
    check(c.row(old)?.agent === 'claude' && moved.answer.includes('claude-fake claude-sonnet-5-5')
      && moved.answer.includes('existing Opus chat after sign-in'), 'chip moved the pi chat with its hand-over ' + moved.answer.slice(-110))

    await c.listener('claude')
    const id = await c.create()
    await c.open(id)
    await c.turn(id, 'first persistent Claude turn')
    const initial = log(logPath).findLast((r) => isChat(r) && option(r, '--session-id'))
    const uuid = option(initial, '--session-id')
    const offset = log(logPath).length
    await stop()

    c = await start(false)
    await c.open(id)
    const resumed = await c.turn(id, 'recall previous after server restart')
    const after = log(logPath).slice(offset)
    check(resumed.answer.includes('claude-fake ' + rawModel) && resumed.answer.includes('first persistent Claude turn')
      && !!uuid && after.some((e) => isChat(e) && option(e, '--resume') === uuid)
      && !after.some((e) => isChat(e) && option(e, '--session-id')), 'server restart resumed the same Claude UUID ' + uuid)
  } finally {
    await stop()
  }
}

let client
try {
  client = await connect(base)
  await chatChecks(client)
  client.ws.close()
  await restartChecks()
} catch (e) {
  check(false, e.message + ' (server log ' + serverLog + ')')
} finally {
  client?.ws.close()
  for (const path of chatFiles) rmSync(path, { force: true })
}
console.log(fails.length ? 'FAILED ' + fails.length : 'ALL OK')
process.exit(fails.length ? 1 : 0)
