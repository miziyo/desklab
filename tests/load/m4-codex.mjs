// Item 4-52 stage 1. Run against a test server using LABDESK_CODEX_CLI, LABDESK_PI_CLI and the
// two fakes. FAKE_PI_MODELS must include openai-codex/gpt-6.2-sol. The restart cases own a
// separate test server and reuse its data directory. LABDESK_TEST_EXE can select its binary.
// Usage: node m4-codex.mjs <base> <token> <projDir> <outsideDir> <dataDir> <serverLog> <codexLog>
import { spawn } from 'node:child_process'
import { randomUUID } from 'node:crypto'
import { once } from 'node:events'
import { closeSync, existsSync, mkdirSync, mkdtempSync, openSync, readFileSync, rmSync, writeFileSync } from 'node:fs'
import { createServer } from 'node:net'
import { join, resolve } from 'node:path'
import { fileURLToPath } from 'node:url'

const [base, token, proj, outside, dataDir, serverLog, codexLog] = process.argv.slice(2)
const model = 'openai-codex/gpt-6.2-sol'
const rawModel = model.split('/')[1]
const fails = []
const check = (ok, what) => { if (!ok) fails.push(what); console.log((ok ? 'ok   ' : 'FAIL ') + what) }
const sleep = (ms) => new Promise((r) => setTimeout(r, ms))
const log = (path) => existsSync(path) ? readFileSync(path, 'utf8').trim().split('\n').filter(Boolean).map((l) => JSON.parse(l)) : []
const chatFiles = [resolve(proj, 'codex-' + randomUUID() + '.txt'), resolve(outside, 'codex-' + randomUUID() + '.txt')]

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
  const sessions = () => frames.findLast((f) => f.type === 'sessions')
  const row = (id) => sessions()?.sessions.find((s) => s.id === id)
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
    const list = await until((f) => f.type === 'models', next)
    check(list.options.some((o) => o.value === model), 'pi lists the same GPT ID: ' + list.options.map((o) => o.value).join(','))
    return list.options
  }
  const listener = async (agent, value = model) => {
    const from = frames.length
    send({ type: 'set_listen_model', model: value })
    await until((f) => f.type === 'sessions' && f.listenModel === value && f.listenAgent === agent, from)
  }
  return { ws, frames, send, until, row, open, create, begin, finish, turn, choosePi, listener }
}

async function chatChecks(c) {
  const offer = await c.until((f) => f.type === 'sessions' && f.codexAvailable && f.codexModels?.length
    && f.harnesses.some((h) => h.key === 'codex' && h.connected))
  const values = offer.codexModels.map((m) => m.value)
  const page = await fetch(base + '/', { headers: { cookie: 'labdesk_token=' + token } }).then((r) => r.text())
  const row = offer.harnesses.find((h) => h.key === 'codex')
  check(row.installed && /^codex-cli /.test(row.version || ''), 'Codex offered for chat and listed in settings: ' + JSON.stringify(row))
  check(page.includes('GPT (Codex)') && values.includes(model) && values.every((v) => v.startsWith('openai-codex/gpt-')),
    'GPT (Codex) group gets its catalog before any turn: ' + values.join(','))

  const piList = await c.choosePi()
  const baseline = piList.find((m) => !m.value.startsWith('openai-codex/'))
  if (baseline) await c.listener('pi', baseline.value)
  const old = await c.create()
  await c.open(old)
  check(c.row(old)?.agent === 'pi' && /pi-fake/.test((await c.turn(old, 'before Codex pick')).answer),
    'existing session starts on pi: ' + c.row(old)?.agent)
  await c.listener('codex')
  const s = await c.create()
  await c.open(s)
  const before = log(codexLog).length
  let t = await c.turn(s, 'hello Codex')
  check(c.row(s)?.agent === 'codex' && t.answer.includes('codex-fake ' + rawModel), 'new listener chat on Codex: ' + t.answer.slice(0, 80))
  const start = log(codexLog).slice(before).find((e) => e.method === 'thread/start')?.params
  const mcp = start?.config?.mcp_servers?.labdesk
  check(start?.model === rawModel && start.approvalPolicy === 'untrusted' && start.sandbox === 'workspace-write'
    && start.ephemeral === false && !!start.developerInstructions?.trim() && /\/mcp\//.test(mcp?.url || ''),
    'thread opened with guide, labdesk MCP and workspace approval: ' + JSON.stringify({ model: start?.model, approval: start?.approvalPolicy,
      sandbox: start?.sandbox, guide: !!start?.developerInstructions, mcp: !!mcp?.url }))

  t = await c.turn(s, 'run: echo codex-shell-ok')
  check(t.answer.includes('ran echo codex-shell-ok') && !c.frames.slice(t.from).some((f) => f.type === 'permission'), 'safe command without a card: ' + t.answer.slice(-65))
  const danger = c.begin(s, 'run: git push --force')
  const card = await c.until((f) => f.type === 'permission' && f.session === s, danger.from)
  check(card.toolCall?.kind === 'execute' && card.toolCall.rawInput?.command === 'git push --force', 'dangerous command shows a card: ' + card.toolCall?.title)
  c.send({ type: 'permission_reply', session: s, perm_id: card.permId, option_id: 'reject_once' })
  check((await c.finish(danger)).answer.includes('command declined'), 'dangerous command declined: ' + card.permId)

  let from = c.frames.length
  c.send({ type: 'set_project_settings', path: proj, settings: { approval: 'deny' } })
  await c.until((f) => f.type === 'project_settings' && f.session === s && f.settings.approval === 'deny', from)
  try {
    t = await c.turn(s, 'run: echo denied-by-project')
    check(t.answer.includes('command declined') && t.evs.some((e) => e.kind === 'auto_approval' && e.body?.decision === 'deny'),
      'project deny wins for a safe command: ' + t.answer.slice(-65))
  } finally {
    from = c.frames.length
    c.send({ type: 'set_project_settings', path: proj, settings: { approval: 'ask' } })
    await c.until((f) => f.type === 'project_settings' && f.session === s && f.settings.approval === 'ask', from)
  }
  mkdirSync(outside, { recursive: true })
  t = await c.turn(s, 'write: ' + chatFiles[0])
  check(existsSync(chatFiles[0]) && t.answer.includes('wrote ') && !c.frames.slice(t.from).some((f) => f.type === 'permission'),
    'inside write without a card: ' + existsSync(chatFiles[0]))
  t = await c.turn(s, 'write: ' + chatFiles[1])
  check(!existsSync(chatFiles[1]) && t.answer.includes('write declined') && t.evs.some((e) => e.body?.source === 'guard'),
    'outside write refused by the guard: ' + t.answer.slice(-65))

  from = c.frames.length
  c.send({ type: 'compact', session: s })
  const compact = await c.until((f) => f.type === 'event' && f.session === s && f.event.body?.source === 'control', from)
  check(compact.event.body.text.includes('/compact →') && log(codexLog).some((r) => r.method === 'thread/compact/start'),
    'compression finished: ' + compact.event.body.text)
  const slow = c.begin(s, 'slow reply')
  await c.until(() => log(codexLog).some((e) => e.method === 'turn/start' && e.params?.input?.[0]?.text.endsWith('slow reply')), slow.from)
  c.send({ type: 'cancel', session: s })
  t = await c.finish(slow)
  check(t.result.stopReason === 'cancelled' && log(codexLog).some((r) => r.method === 'turn/interrupt'), 'cancel stopped the Codex turn: ' + t.result.stopReason)
  t = await c.turn(s, 'fail: fake provider failure')
  check(t.result.error?.includes('fake provider failure'), 'failed turn preserves the provider message: ' + t.result.error)

  await c.open(old)
  t = await c.turn(old, 'after Codex pick')
  check(c.row(old)?.agent === 'pi' && /pi-fake/.test(t.answer), 'earlier session still answers on pi: ' + t.answer.slice(0, 80))
  from = c.frames.length
  c.send({ type: 'set_model', session: old, model })
  await c.until((f) => f.type === 'moved' && f.session === old, from, 60000)
  await c.open(old)
  t = await c.turn(old, 'continue after the chip pick')
  check(c.row(old)?.agent === 'codex' && t.answer.includes('codex-fake ' + rawModel) && t.answer.includes('before Codex pick'),
    'chip pick moved the pi chat with its hand-over: ' + t.answer.slice(0, 80))
}

async function restartChecks() {
  const privateDir = mkdtempSync(join(resolve(dataDir), 'm4-codex-'))
  const logPath = join(privateDir, 'codex.jsonl')
  const output = join(privateDir, 'server.log')
  const harnesses = join(privateDir, 'harnesses')
  mkdirSync(harnesses)
  writeFileSync(join(harnesses, 'pi.installed'), '')
  const bin = process.env.LABDESK_TEST_EXE || fileURLToPath(new URL('../../target/debug/labdesk' + (process.platform === 'win32' ? '.exe' : ''), import.meta.url))
  const fake = join(resolve(bin, '..'), 'fake-acp-agent' + (process.platform === 'win32' ? '.exe' : ''))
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
          FAKE_CODEX_LOG: logPath, FAKE_CODEX_LOGGED_OUT: loggedOut ? '1' : '0' },
      })
      exited = once(child, 'exit')
      // Startup below handles both an early exit and a spawn failure.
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
    c = await start(false)
    await c.until((f) => f.type === 'sessions' && f.codexAvailable)
    await c.choosePi()
    await c.listener('codex')
    const id = await c.create()
    await c.open(id)
    await c.turn(id, 'first persistent Codex turn')
    const thread = log(logPath).find((e) => e.method === 'turn/start')?.params?.threadId
    const offset = log(logPath).length
    await stop()

    c = await start(false)
    await c.open(id)
    const resumed = await c.turn(id, 'after a server restart')
    const after = log(logPath).slice(offset)
    check(resumed.answer.includes('codex-fake ' + rawModel) && !!thread && after.some((e) => e.method === 'thread/resume' && e.params.threadId === thread)
      && after.some((e) => e.method === 'turn/start' && e.params.threadId === thread) && !after.some((e) => e.method === 'thread/start'),
      'server restart resumed the same Codex thread: ' + thread)
    await stop()

    c = await start(true)
    await c.choosePi()
    await c.listener('pi')
    const fallback = await c.create()
    await c.open(fallback)
    const reply = await c.turn(fallback, 'GPT while logged out')
    const offer = await c.until((f) => f.type === 'sessions' && f.listenAgent === 'pi' && f.listenModel === model)
    check(offer.codexAvailable === false && !offer.codexModels && c.row(id)?.agent === 'codex'
      && c.row(fallback)?.agent === 'pi' && reply.answer.includes('model=' + model), 'signed out: Codex hidden, GPT on pi: ' + reply.answer.slice(0, 150))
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
  check(false, e.message + ' (server log: ' + serverLog + ')')
} finally {
  client?.ws.close()
  for (const path of chatFiles) rmSync(path, { force: true })
}
console.log(fails.length ? 'FAILED ' + fails.length : 'ALL OK')
process.exit(fails.length ? 1 : 0)
