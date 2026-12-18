// Item 4-52 stage 4. Start with LABDESK_HIDE_HARNESSES=omp,pi,agy and a missing --agent.
// LABDESK_CODEX_CLI may point to the fake .mjs or a missing .mjs in the fixture. In the latter
// case this test copies in the fake and checks discovery without a restart.
// Use a fresh data dir, FAKE_CODEX_LOG, FAKE_CODEX_UPDATE_DIR and LABDESK_NO_KEEPER=1.
// Usage: node m4-codex-only.mjs <base> <token> <project> <dataDir> <serverLog> <codexLog> <updateDir>
import { randomUUID } from 'node:crypto'
import { constants, copyFileSync, existsSync, readFileSync } from 'node:fs'
import { join, resolve } from 'node:path'

const [base, token, project, dataDir, serverLog, codexLog, updateDir] = process.argv.slice(2)
const sol = 'openai-codex/gpt-6.2-sol'
const astra = 'openai-codex/gpt-6.2-astra'
const marker = join(updateDir, 'codex.updated')
const cli = process.env.LABDESK_CODEX_CLI
const fails = []
const frames = []
const check = (ok, what) => { if (!ok) fails.push(what); console.log((ok ? 'ok   ' : 'FAIL ') + what) }
const sleep = (ms) => new Promise((done) => setTimeout(done, ms))
const rows = () => existsSync(codexLog) ? readFileSync(codexLog, 'utf8').split('\n').filter(Boolean).map((l) => JSON.parse(l)) : []
const harness = (f, key) => f.harnesses?.find((h) => h.key === key)
const count = () => existsSync(marker) ? Number(readFileSync(marker, 'utf8')) : 0
let ws

async function need(pred, from = 0, ms = 30000) {
  const end = Date.now() + ms
  do {
    const f = frames.slice(from).find(pred)
    if (f) return f
    if (ws.readyState === WebSocket.CLOSED) throw new Error('WebSocket closed')
    await sleep(30)
  } while (Date.now() < end)
  throw new Error('timeout: ' + pred.toString())
}
const send = (m) => ws.send(JSON.stringify(m))
const request = (message, pred, ms) => { const from = frames.length; send(message); return need(pred, from, ms) }
const notice = (fragment) => (f) => f.type === 'notice' && f.text?.includes(fragment)

try {
  ws = new WebSocket(base.replace(/^http/, 'ws') + '/ws', { headers: { cookie: 'labdesk_token=' + token } })
  ws.onmessage = (m) => frames.push(JSON.parse(m.data))
  await new Promise((done, fail) => { ws.onopen = done; ws.onerror = fail })
  if (cli?.endsWith('.mjs') && !existsSync(cli)) {
    const before = await need((f) => f.type === 'sessions' && harness(f, 'codex')?.installed === false)
    check(!before.codexAvailable, 'Codex is missing at startup: ' + JSON.stringify(harness(before, 'codex')))
    copyFileSync(new URL('../../crates/server/codex/fake-codex.mjs', import.meta.url), cli, constants.COPYFILE_EXCL)
    const found = await request({ type: 'find_harnesses' }, notice('하네스를 찾았습니다'))
    check(found.text.includes('Codex 연결됨'), 'found and connected Codex after startup: ' + found.text)
  }
  const ready = await need((f) => f.type === 'sessions' && harness(f, 'codex')?.connected && harness(f, 'codex')?.version)
  const version = harness(ready, 'codex').version
  check(ready.listenModel === sol && ready.listenAgent === 'codex' && ready.autoReviewer === astra && ready.debateReady === false,
    'automatic listener, reviewer and debate: ' + JSON.stringify([ready.listenModel, ready.listenAgent, ready.autoReviewer, ready.debateReady]))
  check(harness(ready, 'codex').installed && ['omp', 'pi', 'agy'].every((key) =>
    harness(ready, key)?.installed === false && harness(ready, key)?.connected === false),
  'only Codex is installed and connected: ' + JSON.stringify(ready.harnesses))
  const listed = await request({ type: 'models' }, (f) => f.type === 'models')
  check(listed.options?.map((m) => m.value).join(',') === ready.codexModels.map((m) => m.value).join(','),
    'main model list is the Codex catalog: ' + JSON.stringify(listed.options?.map((m) => m.value)))

  const skills = await request({ type: 'skills', project }, (f) => f.type === 'skills')
  check(skills.skills?.length === 1 && skills.skills[0].name === 'fake-skill' && skills.skills[0].scope === 'repo'
    && skills.skills[0].description === 'Fake project skill' && resolve(skills.project) === resolve(project),
  'enabled project skill with short description and scope: ' + JSON.stringify(skills))

  const { session } = await request({ type: 'new_session', project: 0 }, (f) => f.type === 'created')
  const hello = await request({ type: 'open', session }, (f) => f.type === 'hello' && f.session?.id === session)
  check(hello.session.agent === 'codex' && hello.session.model === sol,
    'new session uses Codex Sol: ' + JSON.stringify([hello.session.agent, hello.session.model]))
  const event = (kind) => (f) => f.type === 'event' && f.session === session && f.event.kind === kind
  const idle = (f) => f.type === 'status' && f.session === session && !f.busy
  async function turn(text) {
    const client_id = randomUUID()
    const end = await request({ type: 'send', session, text, client_id }, (f) => event('turn_end')(f) && f.event.body.clientId === client_id)
    await need(idle, frames.indexOf(end))
  }

  const from = frames.length
  await turn('/fake-skill check the Codex fixture')
  const commands = await need((f) => f.type === 'commands' && f.session === session, from)
  const skill = rows().find((r) => r.method === 'fake/skill')?.params
  check(commands.commands.map((c) => c.name).join(',') === 'fake-skill' && skill?.name === 'fake-skill'
    && resolve(skill.path) === resolve(project, '.agents', 'skills', 'fake-skill', 'SKILL.md'),
  'slash menu and structured skill input: ' + JSON.stringify([commands.commands, skill]))
  await turn('/unknown-codex-command keep this as text')
  const unknown = rows().find((r) => r.method === 'turn/start' && r.params.input[0].text.includes('/unknown-codex-command'))
  check(unknown?.params.input.length === 1, 'unknown slash command stays text: ' + JSON.stringify(unknown?.params.input))

  const improved = await request({ type: 'improve_prompt', session, text: 'Polish the Codex fixture' }, (f) => f.type === 'improved' && f.session === session)
  const helper = rows().find((r) => r.helper === 'tools-off' && r.method === 'turn/start' && r.params.input[0].text.includes('Polish the Codex fixture'))
  check(!!improved.text && helper?.params.model === 'gpt-6.2-sol',
    'prompt polish uses Codex Sol: ' + JSON.stringify([improved.text, improved.error, helper?.params.model]))
  const reviewFrom = frames.length
  await request({ type: 'review', session }, (f) => f.type === 'review_status' && f.session === session && !f.running)
  const reviewed = frames.slice(reviewFrom).find(event('review'))?.event.body
  const reviewer = rows().find((r) => r.helper === 'read' && r.method === 'turn/start')?.params.model
  check(reviewed?.model === astra && reviewer === 'gpt-6.2-astra', 'empty reviewer uses Codex Astra: ' + JSON.stringify([reviewed?.model, reviewer]))

  const updates = count()
  const client_id = randomUUID()
  const slowFrom = frames.length
  await request({ type: 'send', session, client_id, text: 'slow Codex-only update check' },
    (f) => f.type === 'dispatch' && f.session === session && f.clientId === client_id)
  const refused = await request({ type: 'update_codex' }, notice('Codex 작업 중에는 업데이트할 수 없습니다'))
  check(count() === updates, 'update refused while Codex is busy: ' + refused.text + ' · marker=' + count())
  const end = await need((f) => event('turn_end')(f) && f.event.body.clientId === client_id, slowFrom)
  await need(idle, frames.indexOf(end))

  const logStart = rows().length
  const updated = await request({ type: 'update_codex' }, (f) => f.type === 'sessions'
    && harness(f, 'codex')?.connected && harness(f, 'codex')?.version !== version)
  const changed = harness(updated, 'codex').version
  const catalog = rows().slice(logStart).some((r) => r.method === 'model/list')
  check(count() === updates + 1 && /^codex-cli /.test(changed || '') && catalog,
    'fake update, changed version and refreshed catalog: ' + JSON.stringify([count(), version, changed, catalog]))
  await turn('Codex still answers after the update')
  const resumed = rows().slice(logStart).find((r) => r.method === 'thread/resume')
  check(!!resumed, 'existing session resumed after replacing the bridge: ' + resumed?.params.threadId)

  const starts = [...readFileSync(serverLog, 'utf8').matchAll(/agent started: (\S+)/g)].map((m) => m[1])
  check(starts.length >= 2 && starts.every((name) => name === 'codex')
    && !existsSync(join(dataDir, 'pi', 'fake-pi-prompts.log')) && !(process.env.FAKE_AGY_LOG && existsSync(process.env.FAKE_AGY_LOG)),
  'no non-Codex harness used: ' + starts.join(','))
} catch (e) {
  check(false, e.message + ' (server log: ' + serverLog + ')')
} finally {
  ws?.close()
}
console.log(fails.length ? 'FAILED ' + fails.length : 'ALL OK')
process.exitCode = fails.length ? 1 : 0
