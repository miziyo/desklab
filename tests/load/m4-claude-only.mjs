// Item 4-60 stage 4. Use a debug server with a fresh --data-dir and --project, a missing
// --agent, --port <port>, --token <token> and --no-tailscale-auth. Put node on PATH.
// Set LABDESK_HIDE_HARNESSES=omp,pi,agy,codex, LABDESK_NO_KEEPER=1, LABDESK_CLAUDE_CLI
// (fake-claude.mjs or a missing .mjs to exercise discovery), and LABDESK_CODEX_CLI
// (fake-codex.mjs, to verify it stays hidden). Set FAKE_CLAUDE_LOG and FAKE_CODEX_LOG to fresh
// files, and FAKE_CLAUDE_UPDATE_DIR to a fresh directory. For an unsorted catalog with older
// versions too, use FAKE_CLAUDE_MODELS=opus-old:claude-opus-5-4,sonnet-old:claude-sonnet-5-4,sonnet:claude-sonnet-5-5,opus:claude-opus-5-5.
// The second server is started here.
// Usage: node m4-claude-only.mjs <base> <token> <project> <dataDir> <serverLog>
import { spawn } from 'node:child_process'
import { randomUUID } from 'node:crypto'
import { once } from 'node:events'
import { closeSync, constants, copyFileSync, existsSync, mkdtempSync, openSync, readFileSync } from 'node:fs'
import { createServer } from 'node:net'
import { join, resolve } from 'node:path'
import { fileURLToPath } from 'node:url'
import { runInNewContext } from 'node:vm'
const KO_TX = { tx: (s, ...v) => (Array.isArray(s) ? s.reduce((a, x, i) => a + String(v[i - 1]) + x) : s), sx: (t) => t } // the page's Korean text helpers (PR 11)

const [base, token, project, dataDir, serverLog] = process.argv.slice(2)
const { LABDESK_CLAUDE_CLI: cli, FAKE_CLAUDE_LOG: claudeLog, FAKE_CODEX_LOG: codexLog, FAKE_CLAUDE_UPDATE_DIR: updateDir } = process.env
const fakeClaude = new URL('../../crates/server/claude/fake-claude.mjs', import.meta.url)
const fakeCodex = new URL('../../crates/server/codex/fake-codex.mjs', import.meta.url)
const opus = 'anthropic/claude-opus-5-5'
const sonnet = 'anthropic/claude-sonnet-5-5'
const sol = 'openai-codex/gpt-6.2-sol'
const fails = []
const check = (ok, what) => { if (!ok) fails.push(what); console.log((ok ? 'ok   ' : 'FAIL ') + what) }
const sleep = (ms) => new Promise((done) => setTimeout(done, ms))
const rows = () => existsSync(claudeLog) ? readFileSync(claudeLog, 'utf8').split('\n').filter(Boolean).map((line) => JSON.parse(line)) : []
const harness = (f, key) => f.harnesses?.find((h) => h.key === key)
const notice = (text) => (f) => f.type === 'notice' && f.text?.includes(text)

async function connect(url) {
  const frames = []
  const ws = new WebSocket(url.replace(/^http/, 'ws') + '/ws', { headers: { cookie: 'labdesk_token=' + token } })
  ws.onmessage = (m) => frames.push(JSON.parse(m.data))
  await new Promise((done, fail) => { ws.onopen = done; ws.onerror = fail })
  async function need(pred, from = 0, ms = 30000) {
    const end = Date.now() + ms
    do {
      const frame = frames.slice(from).find(pred)
      if (frame) return frame
      if (ws.readyState !== WebSocket.OPEN) throw new Error('WebSocket closed')
      await sleep(25)
    } while (Date.now() < end)
    throw new Error('timeout: ' + pred.toString())
  }
  const send = (m) => ws.send(JSON.stringify(m))
  const request = (m, pred) => { const from = frames.length; send(m); return need(pred, from) }
  const create = async () => (await request({ type: 'new_session', project: 0 }, (f) => f.type === 'created')).session
  const open = (session) => request({ type: 'open', session }, (f) => f.type === 'hello' && f.session?.id === session)
  return { ws, frames, need, send, request, create, open }
}

async function claudeOnly(c) {
  if (cli.endsWith('.mjs') && !existsSync(cli)) {
    const before = await c.need((f) => f.type === 'sessions' && harness(f, 'claude')?.installed === false)
    check(before.claudeAvailable === false, 'Claude Code missing at startup: ' + JSON.stringify(harness(before, 'claude')))
    copyFileSync(fakeClaude, cli, constants.COPYFILE_EXCL)
    const found = await c.request({ type: 'find_harnesses' }, notice('하네스를 찾았습니다'))
    check(found.text.includes('Claude Code 연결됨'), 'found and connected Claude Code: ' + found.text)
  }
  const ready = await c.need((f) => f.type === 'sessions' && harness(f, 'claude')?.connected && harness(f, 'claude')?.version)
  const version = harness(ready, 'claude').version
  check(ready.listenModel === opus && ready.listenAgent === 'claude' && ready.wikiKeeperDefaultModel === opus
    && ready.helperAgent === 'claude' && ready.claudeHelperDefault === sonnet && ready.autoReviewer === opus && ready.debateReady === false,
  'listener, keeper, helper, reviewer and debate: ' + JSON.stringify([ready.listenModel, ready.wikiKeeperDefaultModel,
    ready.claudeHelperDefault, ready.autoReviewer, ready.debateReady]))
  check(harness(ready, 'claude').installed && ['omp', 'pi', 'agy', 'codex'].every((key) =>
    harness(ready, key)?.installed === false && harness(ready, key)?.connected === false),
  'only Claude Code is installed and connected: ' + JSON.stringify(ready.harnesses))

  const listed = await c.request({ type: 'models' }, (f) => f.type === 'models')
  check(listed.defaultModel === opus && listed.options?.map((m) => m.value).join(',') === ready.claudeModels.map((m) => m.value).join(','),
    'main model list is the Claude Code catalog: ' + JSON.stringify(listed.options?.map((m) => m.value)))

  const offset = rows().length
  const skills = await c.request({ type: 'skills', project }, (f) => f.type === 'skills')
  const probeRows = rows().slice(offset)
  const probe = probeRows.find((r) => r.type === 'start' && r.argv.includes('--no-session-persistence') && r.argv.includes('--tools'))
  check(skills.skills?.map((s) => s.name).join(',') === 'fake-skill,plugin:skill' && skills.skills[0].description === 'Example skill'
    && probe && resolve(probe.cwd) === resolve(project) && !probe.argv.includes('--session-id') && !probe.argv.includes('--resume')
    && probeRows.some((r) => r.pid === probe.pid && r.request?.subtype === 'initialize')
    && !probeRows.some((r) => r.pid === probe.pid && r.type === 'user'),
  'project skills omit builtins and use an initialize-only child: ' + JSON.stringify(skills))

  const session = await c.create()
  const hello = await c.open(session)
  check(hello.session.agent === 'claude' && hello.session.model === opus,
    'new session uses Claude Code Opus: ' + JSON.stringify([hello.session.agent, hello.session.model]))
  const commandsFrame = (f) => f.type === 'commands' && f.session === session
  const commands = hello.commands?.length ? hello.commands : (await c.need(commandsFrame)).commands
  check(commands.map((x) => x.name).join(',') === 'compact,fake-skill,plugin:skill' && commands[1].input?.hint === '[topic]',
    'command list at open includes skills, argument hint and compact: ' + JSON.stringify(commands))

  const page = await fetch(base + '/', { headers: { cookie: 'labdesk_token=' + token } }).then((r) => r.text())
  const menuCode = page.slice(page.indexOf('const COMMANDS = ['), page.indexOf('function putSlash('))
  const menu = runInNewContext(menuCode + '\nagentCommands = commands; slashMatches().map((entry) => entry[0])', {
    ...KO_TX,
    commands, input: { value: '/', selectionStart: 1 }, claudeSession: () => true, codexSession: () => false,
    piSession: () => false, agySession: () => false, PI_HIDDEN_COMMANDS: new Set(), filmState: { available: false },
  })
  check(['/compact', '/fake-skill', '/plugin:skill'].every((name) => menu.includes(name))
    && !menu.some((name) => ['/clear', '/code-review'].includes(name)), 'page slash menu: ' + menu.join(','))

  const event = (kind) => (f) => f.type === 'event' && f.session === session && f.event.kind === kind
  function begin(text, id = session) {
    const from = c.frames.length
    const client_id = randomUUID()
    c.send({ type: 'send', session: id, text, client_id })
    return { from, client_id, id }
  }
  async function finish({ from, client_id, id }, kind = 'turn_end') {
    const end = await c.need((f) => f.type === 'event' && f.session === id && f.event.kind === kind && f.event.body.clientId === client_id, from)
    await c.need((f) => f.type === 'status' && f.session === id && !f.busy, c.frames.indexOf(end))
    return end.event.body
  }
  const rawPrompts = () => rows().filter((r) => r.type === 'user').map((r) => r.message?.content)
  const slash = ['/fake-skill read  this', '/plugin:skill x', '/unknown-claude-command plain text']
  for (const prompt of slash) await finish(begin(prompt))
  check(slash.every((prompt) => rawPrompts().includes(prompt)), 'skills and unknown slash command reach Claude Code unchanged: ' + JSON.stringify(rawPrompts()))

  const improved = await c.request({ type: 'improve_prompt', session, text: 'Polish the Claude Code fixture' },
    (f) => f.type === 'improved' && f.session === session)
  const helper = rows().find((r) => r.type === 'system' && r.subtype === 'init' && r.helper === 'tools-off')
  check(!!improved.text && helper?.model === sonnet.split('/')[1] && !helper.slash_commands?.length,
    'helper uses newest Sonnet with slash commands disabled: ' + JSON.stringify([improved.text, improved.error, helper?.model]))
  const reviewFrom = c.frames.length
  await c.request({ type: 'review', session }, (f) => f.type === 'review_status' && f.session === session && !f.running)
  const review = c.frames.slice(reviewFrom).find(event('review'))?.event.body
  const reviewer = rows().find((r) => r.type === 'system' && r.subtype === 'init' && r.helper === 'read')
  check(review?.model === opus && reviewer?.model === opus.split('/')[1],
    'empty reviewer uses newest Opus: ' + JSON.stringify([review?.model, reviewer?.model]))

  const untouched = await c.create()
  await c.open(untouched)
  const refused = await finish(begin('/model x', untouched), 'send_failed')
  check(refused.error?.includes('labdesk에서는 이 Claude Code 명령을 쓸 수 없습니다: /model') && !rawPrompts().includes('/model x'),
    'built-in command refused before reaching Claude Code: ' + refused.error)
  await c.open(session)

  const marker = join(updateDir, 'claude.updated')
  const count = () => existsSync(marker) ? Number(readFileSync(marker, 'utf8')) : 0
  const updates = count()
  const slow = begin('slow Claude-only update check')
  await c.need((f) => f.type === 'chunk' && f.session === session && f.stream === 'assistant', slow.from)
  const controls = {}
  const $ = (id) => controls[id] ||= {}
  const button = page.match(/^\$\('claudeUpdate'\)\.onclick = .*$/m)?.[0]
  const renderVersion = page.slice(page.indexOf("  const claude = (f.harnesses"), page.indexOf('  piNewer ='))
  const shown = (f) => runInNewContext(renderVersion + "\n$('claudeInfo').textContent", { ...KO_TX, f, $ })
  const originalShown = shown(ready)
  runInNewContext(button || '', { ...KO_TX, $, send: c.send })
  const click = controls.claudeUpdate?.onclick
  if (!click) throw new Error('page update button handler missing')
  let from = c.frames.length
  click()
  const busy = await c.need(notice('Claude Code 작업 중에는 업데이트할 수 없습니다'), from)
  check(count() === updates, 'update button refused during a Claude Code turn: ' + busy.text + ' · marker=' + count())
  await finish(slow)

  from = c.frames.length
  const updateLogStart = rows().length
  click()
  const updated = await c.need((f) => f.type === 'sessions' && harness(f, 'claude')?.connected
    && harness(f, 'claude')?.version && harness(f, 'claude').version !== version, from)
  await c.need(notice('업데이트했습니다'), from)
  const changed = harness(updated, 'claude').version
  const updateRows = rows().slice(updateLogStart)
  const catalog = updateRows.some((r) => r.type === 'start' && r.argv[0] === 'auth')
    && updateRows.some((r) => r.request?.subtype === 'initialize')
  check(count() === updates + 1 && changed.endsWith(' (Claude Code)') && catalog && originalShown === version && shown(updated) === changed,
    'update button ran the fake and refreshed version and catalog: ' + JSON.stringify([count(), version, changed, catalog]))
  const resumeFrom = c.frames.length
  await finish(begin('recall previous after Claude Code update'))
  const resume = rows().slice(updateLogStart).find((r) => r.type === 'start' && r.argv.includes('--resume'))
  check(!!resume && (await c.need(commandsFrame, resumeFrom)).commands.some((command) => command.name === 'fake-skill'),
    'chat resumed with its commands after update: ' + resume?.argv[resume.argv.indexOf('--resume') + 1])
  await c.open(untouched)
  const firstTurn = await finish(begin('First prompt after refusing a command and updating', untouched))
  check(firstTurn.stopReason === 'end_turn', 'a session with only a refused command can still start after update: ' + firstTurn.stopReason)

  const server = readFileSync(serverLog, 'utf8')
  const starts = [...server.matchAll(/agent started: (\S+)/g)].map((m) => m[1])
  check(starts.length >= 2 && starts.every((name) => name === 'claude') && !existsSync(codexLog)
    && !existsSync(join(dataDir, 'pi', 'fake-pi-prompts.log')),
  'no non-Claude harness used: ' + starts.join(','))
  const saved = ['models-claude.json', 'agent-commands.json', 'claude/catalog-cache.json'].map((file) => readFileSync(join(dataDir, file), 'utf8'))
  check(![JSON.stringify(c.frames), server, ...saved].some((value) => value.includes('fixture@example.invalid')),
    'account data stayed inside the bridge')
}

async function bothBridges() {
  const fixture = mkdtempSync(join(resolve(dataDir), 'both-bridges-'))
  const output = join(fixture, 'server.log')
  const suffix = process.platform === 'win32' ? '.exe' : ''
  const bin = process.env.LABDESK_TEST_EXE || fileURLToPath(new URL('../../target/debug/labdesk' + suffix, import.meta.url))
  const listener = createServer()
  await new Promise((done, fail) => listener.once('error', fail).listen(0, '127.0.0.1', done))
  const port = listener.address().port
  await new Promise((done) => listener.close(done))
  const url = 'http://127.0.0.1:' + port
  const fd = openSync(output, 'a')
  let child, exited, c
  try {
    child = spawn(bin, ['--port', String(port), '--token', token, '--no-tailscale-auth', '--agent', join(fixture, 'missing' + suffix),
      '--data-dir', fixture, '--project', resolve(project)], {
      stdio: ['ignore', fd, fd], windowsHide: true,
      env: { ...process.env, LABDESK_HIDE_HARNESSES: 'omp,pi,agy', LABDESK_NO_KEEPER: '1',
        LABDESK_CLAUDE_CLI: fileURLToPath(fakeClaude), LABDESK_CODEX_CLI: fileURLToPath(fakeCodex),
        FAKE_CLAUDE_LOG: join(fixture, 'claude.jsonl'), FAKE_CODEX_LOG: join(fixture, 'codex.jsonl'),
        FAKE_CLAUDE_UPDATE_DIR: fixture },
    })
    exited = once(child, 'exit')
    exited.catch(() => {})
    const deadline = Date.now() + 20000
    while (Date.now() < deadline && child.exitCode === null && child.signalCode === null && child.pid) {
      if (await fetch(url, { signal: AbortSignal.timeout(1000) }).then(() => true, () => false)) {
        c = await connect(url)
        break
      }
      await sleep(100)
    }
    if (!c) throw new Error('both-bridges server did not start, see ' + output)
    await c.need((f) => f.type === 'sessions' && f.claudeAvailable && f.codexAvailable)
    const first = await c.open(await c.create())
    check(first.session.agent === 'codex' && first.session.model === sol,
      'both present, no Claude pick: ' + JSON.stringify([first.session.agent, first.session.model]))
    await c.request({ type: 'set_model', session: first.session.id, model: sonnet },
      (f) => f.type === 'sessions' && f.listenAgent === 'claude' && f.listenModel === sonnet)
    const next = await c.open(await c.create())
    check(next.session.agent === 'claude' && next.session.model === sonnet,
      'both present, Claude picked in chat: ' + JSON.stringify([next.session.agent, next.session.model]))
  } finally {
    closeSync(fd)
    c?.ws.close()
    if (child?.pid && child.exitCode === null && child.signalCode === null) child.kill()
    await exited
  }
}

let client
try {
  if (!cli || !claudeLog || !codexLog || !updateDir) throw new Error('set the fixture environment listed at the top of this test')
  client = await connect(base)
  await claudeOnly(client)
  await bothBridges()
} catch (e) {
  check(false, e.message + ' (server log: ' + serverLog + ')')
} finally {
  client?.ws.close()
}
console.log(fails.length ? 'FAILED ' + fails.length : 'ALL OK')
process.exitCode = fails.length ? 1 : 0
