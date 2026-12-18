// Item 4-48 stage 1: Antigravity CLI sessions on the fake agy (crates/server/agy/fake-agy.mjs).
// The server runs with LABDESK_AGY_CLI=<fake-agy.mjs> and FAKE_AGY_LOG=<log> (see run-m4agy.sh).
// Usage: node m4-agy.mjs <base> <token> <projDir> <outsideDir> <dataDir> <serverLog> <agyLog>
import { existsSync, mkdirSync, readFileSync, rmSync, writeFileSync } from 'node:fs'
import { join } from 'node:path'
import { tmpdir } from 'node:os'
import { createRequire } from 'node:module'
const [base, token, proj, outside, dataDir, , agyLog] = process.argv.slice(2)
const fails = []
const check = (ok, what) => { if (!ok) fails.push(what); console.log((ok ? 'ok   ' : 'FAIL ') + what) }
const sleep = (ms) => new Promise((r) => setTimeout(r, ms))
const frames = []
let waiters = []
const ws = new WebSocket(base.replace(/^http/, 'ws') + '/ws', { headers: { cookie: `labdesk_token=${token}` } })
ws.onmessage = (m) => { const f = JSON.parse(m.data); frames.push(f); waiters = waiters.filter((w) => !w(f)) }
await new Promise((res, rej) => { ws.onopen = res; ws.onerror = rej })
const send = (o) => ws.send(JSON.stringify(o))
const until = (pred, ms = 30000, from = 0) => {
  const hit = frames.slice(from).find(pred)
  if (hit) return Promise.resolve(hit)
  return new Promise((res, rej) => { const t = setTimeout(() => rej(new Error('timeout: ' + pred.toString().slice(0, 100))), ms); waiters.push((f) => (pred(f) ? (clearTimeout(t), res(f), true) : false)) })
}
const leftovers = () => { rmSync(outside, { recursive: true, force: true }); rmSync(join(dataDir, 'agy-protected.txt'), { force: true }) }
leftovers()
process.on('exit', leftovers)
const lastSessions = () => [...frames].reverse().find((f) => f.type === 'sessions')
const row = (id) => lastSessions().sessions.find((x) => x.id === id)
const create = async () => { const m = frames.length; send({ type: 'new_session', project: 0 }); return (await until((f) => f.type === 'created', 30000, m)).session }
const begin = (session, text) => {
  const client_id = 'c' + Math.random().toString(36).slice(2)
  const from = frames.length
  send({ type: 'send', session, client_id, text })
  return { client_id, from, session }
}
const finish = async ({ client_id, from, session }, ms = 30000) => {
  await until((f) => f.type === 'event' && f.event.kind === 'turn_end' && f.event.body?.clientId === client_id, ms, from)
  await sleep(150)
  const evs = frames.slice(from).filter((f) => f.type === 'event' && f.session === session).map((f) => f.event)
  const answer = evs.filter((e) => e.kind === 'assistant' || e.kind === 'message').map((e) => e.body?.text || '').join('')
  return { evs, answer, from }
}
const turn = (session, text, ms) => finish(begin(session, text), ms)

await until((f) => f.type === 'sessions')
check(lastSessions().agyAvailable === true, 'agy is offered (found through LABDESK_AGY_CLI)')

// a session made before the switch keeps the main agent
const old = await create()
send({ type: 'open', session: old })
const o1 = await turn(old, 'hello old session')
check(!/agy-fake/.test(o1.answer) && o1.evs.some((e) => e.kind === 'turn_end'), 'old session answered by the main agent')

// choose agy; a new session runs on agy with labdesk's guide, its MCP server and "default" mode
send({ type: 'set_agent', agent: 'agy' })
await until((f) => f.type === 'sessions' && f.agentChoice === 'agy', 10000, frames.length - 1).catch(() => {})
check(lastSessions().agentChoice === 'agy', 'agent choice saved: agy')
// 2026-12-03: agy's Gemini list comes at once, before any agy message; the main list is the
// helpers' agent's (pi here: the fake pi offers opus, the main agent does not)
{
  const pre = await until((f) => f.type === 'sessions' && (f.agyModels || []).length > 0, 30000, frames.length - 1).catch(() => null)
  check(!!pre && pre.agyModels.every((m) => m.value.startsWith('gemini-')), 'agy list without a first message: ' + (pre?.agyModels || []).map((m) => m.value).join(','))
  const m0 = frames.length
  send({ type: 'models' })
  const ml = await until((f) => f.type === 'models', 60000, m0).catch(() => null)
  const v = (ml?.options || []).map((o) => o.value)
  check(v.includes('anthropic/claude-opus-5-5') && !v.some((x) => x.startsWith('gemini-')), 'main list with agy chosen is pi list: ' + v.join(','))
}
const s = await create()
send({ type: 'open', session: s })
let t = await turn(s, 'hello agy')
check(/agy-fake\[model=gemini-4-neon thought=\w+ mode=default guide=yes mcp=labdesk\]/.test(t.answer), 'first answer: Gemini model, default mode, guide, labdesk MCP: ' + t.answer.slice(0, 110))
await sleep(300)
check(row(s)?.agent === 'agy', 'new session stored with agent agy: ' + row(s)?.agent)
const starts = readFileSync(agyLog, 'utf8').trim().split('\n').map((l) => JSON.parse(l)).filter((e) => e.args)
check(starts.length >= 1 && starts.every((e) => e.args.join(' ') === 'acp --app-data-dir labdesk-agy --process-per-session --disable-telemetry'), 'agy start arguments: ' + JSON.stringify(starts[0]?.args))
await sleep(300)
const am = lastSessions().agyModels || []
check(am.length === 2 && am.every((m) => m.value.startsWith('gemini-')), 'agy model list: Gemini only: ' + am.map((m) => m.value).join(','))
check(row(s)?.model === 'gemini-4-neon' || row(s)?.model == null, 'session model is agy\'s: ' + row(s)?.model)
const usage = [...frames.slice(t.from)].reverse().find((f) => f.type === 'usage' && f.session === s)
check(!!usage && usage.update.used > 0 && usage.update.size > 0 && !usage.update.cost, 'usage: tokens, no cost')

{
  const cmds = [...frames].reverse().find((f) => f.type === 'commands' && f.session === s)
  check(cmds && cmds.commands.map((c) => c.name).join(',') === 'compact,my-skill', 'agy slash commands: compact and its skills, no Antigravity-only ones: ' + JSON.stringify(cmds?.commands?.map((c) => c.name)))
}

// models: a Gemini model is taken (and becomes agy's default); another model is refused
{
  const m = frames.length
  send({ type: 'set_model', session: s, model: 'claude-opus-5-5' })
  const err = await until((f) => f.type === 'error' && /알 수 없는 모델/.test(f.error || ''), 5000, m).catch(() => null)
  check(!!err, 'a non-Gemini model is refused in an agy session')
  send({ type: 'set_model', session: s, model: 'gemini-4-hydrogen' })
  await sleep(500)
  t = await turn(s, 'which model')
  check(/model=gemini-4-hydrogen/.test(t.answer) && lastSessions().agyModel === 'gemini-4-hydrogen', 'Gemini model switched and kept as agy default: ' + t.answer.slice(0, 60))
}

// thinking level maps to agy's levels
send({ type: 'set_options', session: s, options: { effort: 'max' } })
await sleep(500)
t = await turn(s, 'think hard')
check(/thought=xhigh/.test(t.answer), 'effort max -> agy xhigh: ' + t.answer.slice(0, 70))
send({ type: 'set_options', session: s, options: { effort: 'low' } })
await sleep(500)
t = await turn(s, 'think less')
check(/thought=low/.test(t.answer), 'effort low -> agy low')

// writes: inside without a card; outside refused before it happens (guard note)
t = await turn(s, '[agy-write agy-in.txt]')
check(existsSync(join(proj, 'agy-in.txt')) && /wrote agy-in.txt/.test(t.answer) && !frames.slice(t.from).some((f) => f.type === 'permission'), 'write inside: done without a card')
const out = join(outside, 'x.txt')
t = await turn(s, `[agy-write ${out}]`)
const note = t.evs.find((e) => e.kind === 'system' && e.body?.source === 'guard')
check(!existsSync(out) && /denied/.test(t.answer) && /바뀌지 않았습니다/.test(note?.body?.text || ''), 'write outside: refused before writing: ' + (note?.body?.text || '').slice(0, 50))
// a write agy asks about inside an allowed folder: allowed without a card (the path form agy uses)
{
  const allowed = outside + '-allowed'
  rmSync(allowed, { recursive: true, force: true })
  mkdirSync(allowed, { recursive: true })
  send({ type: 'add_allowed_folder', path: allowed })
  await sleep(500)
  t = await turn(s, `[agy-write ${join(allowed, 'ok.txt')}]`)
  check(existsSync(join(allowed, 'ok.txt')) && /wrote/.test(t.answer) && !frames.slice(t.from).some((f) => f.type === 'permission'), 'write in an allowed folder (agy asks): allowed without a card')
  rmSync(allowed, { recursive: true, force: true })
}
// agy's own plans (~/.gemini/labdesk-agy/brain) are allowed; its settings there stay protected
{
  const agyDir = join(process.env.USERPROFILE, '.gemini', 'labdesk-agy')
  const brain = join(agyDir, 'brain', 'labdesk-test-' + Date.now())
  const settings = join(agyDir, 'labdesk-test-settings.json')
  t = await turn(s, `[agy-write ${join(brain, 'implementation_plan.md')}]`)
  check(existsSync(join(brain, 'implementation_plan.md')) && !frames.slice(t.from).some((f) => f.type === 'permission'), 'agy plan in its brain folder: allowed without a card')
  rmSync(brain, { recursive: true, force: true })
  t = await turn(s, `[agy-write ${settings}]`)
  check(!existsSync(settings) && /denied/.test(t.answer), 'agy settings folder outside brain: refused')
  rmSync(settings, { force: true })
}
// a write agy does not ask about (temp folder) into a protected folder: the turn stops
t = await turn(s, `[agy-write ${join(dataDir, 'agy-protected.txt')}]`)
const trip = t.evs.find((e) => e.kind === 'system' && e.body?.source === 'guard' && /멈췄습니다/.test(e.body?.text || ''))
check(!!trip, 'unasked write into the protected data folder stops the turn')

// a web or MCP request is allowed without a card
t = await turn(s, '[agy-fetch https://example.com]')
check(/fetched https:\/\/example.com/.test(t.answer) && !frames.slice(t.from).some((f) => f.type === 'permission'), 'web fetch: allowed without a card')

// commands: ordinary ones run quietly, dangerous ones get the card, project deny wins
t = await turn(s, '[agy-bash echo agy-shell-ok]')
check(/ran echo agy-shell-ok -> agy-shell-ok/.test(t.answer) && !frames.slice(t.from).some((f) => f.type === 'permission') && !t.evs.some((e) => e.kind === 'auto_approval'), 'ordinary command: ran without a card')
for (const [option, want] of [['deny', /command rm -rf build denied/], ['allow', /ran rm -rf build/]]) {
  const tr = begin(s, '[agy-bash rm -rf build]')
  const perm = await until((f) => f.type === 'permission' && f.session === s, 20000, tr.from).catch(() => null)
  check(!!perm && perm.toolCall?.kind === 'execute', 'dangerous command: card shown: ' + perm?.toolCall?.title)
  if (perm) send({ type: 'permission_reply', session: s, perm_id: perm.permId, option_id: option })
  t = await finish(tr)
  check(want.test(t.answer), 'dangerous command ' + option + ': ' + t.answer.slice(-40))
}
send({ type: 'set_project_settings', path: proj, settings: { approval: 'deny' } })
await sleep(500)
t = await turn(s, '[agy-bash echo denied-by-policy]')
check(/command echo denied-by-policy denied/.test(t.answer) && t.evs.some((e) => e.kind === 'auto_approval' && e.body?.decision === 'deny' && e.body?.command === 'echo denied-by-policy'), 'project deny policy wins')
send({ type: 'set_project_settings', path: proj, settings: { approval: 'ask' } })
await sleep(500)

// agy exits: the next message starts it again and resumes the session with its model
t = await turn(s, 'bye [agy-exit]')
await sleep(800)
t = await turn(s, 'back again')
check(/agy-fake\[model=gemini-4-hydrogen .*mode=default guide=yes/.test(t.answer), 'after agy restarts: resumed with model, mode and guide: ' + t.answer.slice(0, 90))

// a new agy session takes agy's last model
const s2 = await create()
send({ type: 'open', session: s2 })
t = await turn(s2, 'second')
check(/model=gemini-4-hydrogen/.test(t.answer), 'new agy session uses agy\'s last model')

// stage 2: an agy session's side chat runs on agy (its own process, Gemini, guide, default mode,
// no MCP), and every change it asks for is refused
{
  const startsBefore = readFileSync(agyLog, 'utf8').trim().split('\n').filter((l) => l.includes('"args"')).length
  let m = frames.length
  send({ type: 'side_open', session: s, request: 'sq1' })
  const op = await until((f) => f.type === 'side_opened' && f.request === 'sq1', 30000, m).catch(() => null)
  check(!!op?.side && !op.error && op.agent === 'agy', 'side chat opened on agy: ' + (op?.error || op?.side + ' ' + op?.agent))
  const startsAfter = readFileSync(agyLog, 'utf8').trim().split('\n').filter((l) => l.includes('"args"')).length
  check(startsAfter === startsBefore + 1, 'side chat: its own agy process')
  const sideOut = join(outside, 'side.txt')
  m = frames.length
  send({ type: 'side_ask', side: op?.side, request: 'sq2', text: `side hello [agy-write ${sideOut}] [agy-bash echo side-shell]` })
  const a1 = await until((f) => f.type === 'side_answer' && f.request === 'sq2', 30000, m).catch(() => null)
  check(/agy-fake\[model=gemini-4-hydrogen thought=\w+ mode=default guide=yes mcp=-\]/.test(a1?.text || ''), 'side chat on agy: session model, default mode, guide, no MCP: ' + (a1?.text || a1?.error || '').slice(0, 100))
  check(/denied/.test(a1?.text || '') && /command echo side-shell denied/.test(a1?.text || '') && !existsSync(sideOut) && !frames.slice(m).some((f) => f.type === 'permission'), 'side chat: write and command refused without a card')
  m = frames.length
  send({ type: 'side_ask', side: op?.side, request: 'sq3', text: 'which model now', model: 'gemini-4-neon' })
  const a2 = await until((f) => f.type === 'side_answer' && f.request === 'sq3', 30000, m).catch(() => null)
  check(/model=gemini-4-neon/.test(a2?.text || ''), 'side chat: Gemini model switched: ' + (a2?.text || a2?.error || '').slice(0, 60))
  // a change agy makes without asking (temp folder) stops the side answer; the path is in the
  // real temp folder, so the check holds wherever the test project lives
  const sideTemp = join(tmpdir(), 'labdesk-side-temp-' + Date.now() + '.txt')
  m = frames.length
  send({ type: 'side_ask', side: op?.side, request: 'sq6', text: `[agy-write ${sideTemp}] [agy-bash echo after]` })
  const a4 = await until((f) => f.type === 'side_answer' && f.request === 'sq6', 30000, m).catch(() => null)
  check(/파일을 바꿀 수 없어 여기서 멈췄습니다/.test(a4?.text || '') && !/ran echo after|command echo after/.test(a4?.text || ''), 'side chat: an unasked change stops the answer: ' + (a4?.text || a4?.error || '').slice(-60))
  rmSync(sideTemp, { force: true })
  send({ type: 'side_close', side: op?.side })
  // an OMP session's side chat stays on the helpers' agent
  m = frames.length
  send({ type: 'side_open', session: old, request: 'sq4' })
  const op2 = await until((f) => f.type === 'side_opened' && f.request === 'sq4', 30000, m).catch(() => null)
  m = frames.length
  send({ type: 'side_ask', side: op2?.side, request: 'sq5', text: 'hello from the old session' })
  const a3 = await until((f) => f.type === 'side_answer' && f.request === 'sq5', 30000, m).catch(() => null)
  check(!!a3?.text && !/agy-fake/.test(a3.text), 'main-agent session side chat: not on agy')
  send({ type: 'side_close', side: op2?.side })
}

// stage 4: agy's skills in the settings, its update button, the wiki keeper on agy
{
  let m = frames.length
  send({ type: 'send', session: s, client_id: 'hid1', text: '/swarm refactor everything' })
  const ack = await until((f) => f.type === 'ack' && f.clientId === 'hid1', 10000, m).catch(() => null)
  check(/Antigravity만의 기능/.test(ack?.error || ''), 'a typed Antigravity-only command is refused: ' + ack?.error)
  m = frames.length
  send({ type: 'skills', project: proj })
  const sk = await until((f) => f.type === 'skills', 40000, m).catch(() => null)
  check(!sk?.error && (sk?.skills || []).map((x) => x.name).join(',') === 'my-skill' && sk.skills[0].source === 'Antigravity', 'skills: agy\'s skills only (no commands): ' + JSON.stringify(sk?.error || sk?.skills))
  m = frames.length
  send({ type: 'update_agy' })
  const up = await until((f) => f.type === 'notice' && /Antigravity는 이미 최신입니다 \(9\.9\.0\)|업데이트했습니다|업데이트하지/.test(f.text || ''), 60000, m).catch(() => null)
  const updates = readFileSync(agyLog, 'utf8').trim().split('\n').filter((l) => l.includes('"update"')).length
  check(!!up && updates === 1, 'update button runs agy update once: ' + up?.text)
  // wiki keeper
  const wiki = proj + '/wiki', inbox = proj + '/inbox'
  mkdirSync(wiki + '/pages', { recursive: true }); mkdirSync(inbox + '/processed', { recursive: true })
  writeFileSync(wiki + '/index.md', '# 목차\n')
  // Item 4-62 stage 2: the keeper needs a wiki with its rules and tools.
  mkdirSync(wiki + '/tools', { recursive: true }); for (const f of ['WIKI_RULES.md', 'tools/check_wiki.py', 'tools/wiki_inbox.py']) writeFileSync(wiki + '/' + f, '# fixture\n')
  writeFileSync(inbox + '/a_T4.md', '# 사건 1\n')
  send({ type: 'set_wiki', dir: wiki, inbox })
  await sleep(800)
  m = frames.length
  send({ type: 'wiki_apply' })
  const k = await until((f) => f.type === 'wiki_keeper' || f.type === 'error', 30000, m).catch(() => null)
  check(k?.type === 'wiki_keeper', 'keeper session opened: ' + JSON.stringify(k).slice(0, 120))
  await sleep(500)
  check(row(k?.session)?.agent === 'agy' && /^gemini-/.test(row(k?.session)?.model || ''), 'the keeper runs on agy with a Gemini model: ' + row(k?.session)?.agent + ' ' + row(k?.session)?.model)
  send({ type: 'open', session: k?.session })
  const said = (f) => (f.type === 'event' && f.session === k?.session && f.event.kind === 'assistant' && /agy-fake\[/.test(f.event.body?.text || '')) ||
    (f.type === 'hello' && f.session?.id === k?.session && f.events.some((e) => e.kind === 'assistant' && /agy-fake\[/.test(e.body?.text || '')))
  let kt = await until(said, 30000, m).catch(() => null)
  if (!kt) { send({ type: 'open', session: k?.session }); kt = await until(said, 10000, m).catch(() => null) }
  check(!!kt && !frames.slice(m).some((f) => f.type === 'permission'), 'keeper turn answered by agy without cards')
  send({ type: 'set_wiki', dir: '', inbox: '' })
}

// the settings page offers Antigravity
{
  const require = createRequire(process.env.USERPROFILE + '/.labdesk/tools/hyperframes/package.json')
  const puppeteer = require('puppeteer-core')
  const browser = await puppeteer.launch({ executablePath: 'C:/Program Files/Google/Chrome/Application/chrome.exe', headless: true })
  const page = await browser.newPage()
  page.on('pageerror', (e) => { fails.push('pageerror ' + e.message); console.log('pageerror', e.message) })
  await page.goto(base + '/?token=' + token)
  await page.waitForSelector('#newProject')
  await sleep(1500)
  const ui = await page.evaluate(() => ({ row: !$('agentRow').hidden, agy: !$('agentAgy').hidden, value: $('agentSel').value, list: $('harnessList').innerText, upd: !$('agyUpdateRow').hidden, info: $('agyInfo').textContent }))
  check(ui.row && ui.agy && ui.value === 'agy' && /Antigravity 9\.9\.0 · 연결됨/.test(ui.list) && ui.upd && ui.info === 'Antigravity 9.9.0', 'settings: Antigravity offered and chosen: ' + JSON.stringify(ui).slice(0, 160))
  await browser.close()
}

send({ type: 'set_agent', agent: 'default' })
await sleep(300)
console.log(fails.length ? 'FAILED ' + fails.length : 'ALL OK')
ws.close()
process.exit(fails.length ? 1 : 0)
