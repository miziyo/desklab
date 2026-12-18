// Item 4-46 stage 6: pi sessions next to the main agent, on the fake pi (crates/server/pi/fake-pi.mjs,
// which runs labdesk's real pi extension). The server runs with LABDESK_PI_CLI=<fake-pi.mjs>,
// FAKE_PI_HOME=<piHome> and FAKE_ACP_MODELS="anthropic/claude-haiku-5-5,nosuch/model-x".
// Usage: node m4-pi.mjs <base> <token> <projDir> <piHome> <dataDir>
import { existsSync, readFileSync, rmSync } from 'node:fs'
import { dirname, join, resolve } from 'node:path'
const [base, token, proj, piHome, dataDir] = process.argv.slice(2)
const fails = []
const check = (ok, what) => { if (!ok) fails.push(what); console.log((ok ? 'ok   ' : 'FAIL ') + what) }
const sleep = (ms) => new Promise((r) => setTimeout(r, ms))
const norm = (p) => String(p).replace(/\//g, '\\').toLowerCase()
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
// A failing guard writes into these folders (outside Temp, next to the user's home): clear them
// before and after, so nothing stays behind.
const leftovers = () => [piHome, resolve(dirname(resolve(piHome)), 'labdesk-pi-test-outside')].forEach((d) => rmSync(d, { recursive: true, force: true }))
leftovers()
process.on('exit', leftovers)
const lastSessions = () => [...frames].reverse().find((f) => f.type === 'sessions')
const row = (id) => lastSessions().sessions.find((x) => x.id === id)
await until((f) => f.type === 'sessions')
check(lastSessions().piAvailable === true && lastSessions().agentChoice === 'default', 'pi is offered, default agent first')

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
const lastUsage = (s, from = 0) => [...frames.slice(from)].reverse().find((f) => f.type === 'usage' && f.session === s)

// a session made before the switch keeps the main agent
const old = await create()
send({ type: 'open', session: old })
const o1 = await turn(old, 'hello old session')
check(o1.evs.some((e) => e.kind === 'turn_end') && !/pi-fake/.test(o1.answer), 'old session answered by the main agent')

// choose pi; a new session runs on pi
send({ type: 'set_agent', agent: 'pi' })
await until((f) => f.type === 'sessions' && f.agentChoice === 'pi', 10000, frames.length - 1).catch(() => {})
check(lastSessions().agentChoice === 'pi', 'agent choice saved: pi')
const s = await create()
send({ type: 'open', session: s })
send({ type: 'set_model', session: s, model: 'anthropic/claude-haiku-5-5' })
await sleep(500)
let t = await turn(s, 'Reply with PONG.')
check(/pi-fake\[/.test(t.answer) && /PONG/.test(t.answer) && row(s)?.agent === 'pi', 'pi session answers on pi: ' + t.answer.split('\n')[0])
let u = lastUsage(s, t.from)
check(!!u && JSON.stringify(u).includes('0.0123'), 'usage and cost reported: ' + JSON.stringify(u).slice(0, 120))

// a model pi does not have is refused (by pi's own list, or by pi itself) and the session keeps its model
{
  const m = frames.length
  send({ type: 'set_model', session: s, model: 'nosuch/model-x' })
  const err = await until((f) => f.type === 'error' && f.session === s, 10000, m).catch(() => null)
  await sleep(300)
  check(!!err && /pi에는 이 모델이 없습니다|알 수 없는 모델/.test(err.error) && row(s)?.model === 'anthropic/claude-haiku-5-5', 'unknown model refused, model kept: ' + (err?.error || 'no error') + ' / ' + row(s)?.model)
}

// a write inside the project: no card, file made
rmSync(join(proj, 'pi-in.txt'), { force: true })
t = await turn(s, '[pi-write pi-in.txt]')
check(existsSync(join(proj, 'pi-in.txt')) && !frames.slice(t.from).some((f) => f.type === 'permission'), 'write inside: done without a card')

// a write outside every allowed folder: refused before it happens, guard note stored
// (next to piHome: outside Temp, which labdesk allows)
const outside = resolve(dirname(resolve(piHome)), 'labdesk-pi-test-outside', 'x.txt')
t = await turn(s, '[pi-write ' + outside + ']')
let note = t.evs.find((e) => e.kind === 'system' && /쓰기 감시/.test(e.body?.text || ''))
check(!existsSync(outside) && !!note && /바뀌지 않았습니다/.test(note?.body?.text || '') && /write failed/.test(t.answer), 'write outside: refused before writing, guard note: ' + (note?.body?.text || '').slice(0, 60))

// a ~ path is the home folder for pi's tools: refused too
const tilde = join(piHome, 'pi-tilde.txt')
t = await turn(s, '[pi-write ~/pi-tilde.txt]')
note = t.evs.find((e) => e.kind === 'system' && /쓰기 감시/.test(e.body?.text || ''))
check(!existsSync(tilde) && !existsSync(join(proj, '~', 'pi-tilde.txt')) && !!note && norm(note.body.text).includes(norm(piHome)), 'write to ~ path: refused as the home folder: ' + (note?.body?.text || '').split('\n')[1])

// stage 7: an ordinary shell command runs without a card (and without an "auto" note)
t = await turn(s, '[pi-bash echo labdesk-pi-shell]')
check(/bash ok: labdesk-pi-shell/.test(t.answer) && !frames.slice(t.from).some((f) => f.type === 'permission') && !t.evs.some((e) => e.kind === 'auto_approval'), 'ordinary shell command: ran without a card')

// a dangerous one gets the card; refused, then allowed (the fake runs only echo)
for (const [option, want] of [['reject_once', /bash failed: labdesk did not allow/], ['allow_once', /bash failed: fake pi runs only echo/]]) {
  const tr = begin(s, '[pi-bash rm -rf build]')
  const perm = await until((f) => f.type === 'permission' && f.session === s, 20000, tr.from).catch(() => null)
  check(!!perm && perm.toolCall?.kind === 'execute', 'dangerous shell: permission card shown: ' + perm?.toolCall?.title)
  if (perm) send({ type: 'permission_reply', session: s, perm_id: perm.permId, option_id: option })
  t = await finish(tr)
  check(want.test(t.answer), 'dangerous shell ' + option + ': ' + t.answer.split('\n').slice(1).join(' '))
}

// the project's "deny" policy still wins over the pi rule
{
  const m = frames.length
  send({ type: 'set_project_settings', path: proj, settings: { approval: 'deny' } })
  await sleep(500)
  t = await turn(s, '[pi-bash echo denied-by-policy]')
  check(/bash failed: labdesk did not allow/.test(t.answer) && t.evs.some((e) => e.kind === 'auto_approval' && e.body?.decision === 'deny'), 'project policy deny: the command is refused: ' + t.answer.split('\n').slice(1).join(' ') + ' | ' + t.evs.map((e) => e.kind).join(','))
  send({ type: 'set_project_settings', path: proj, settings: { approval: 'ask' } })
  await sleep(500)
}

// stage 7: pi sessions get labdesk's agent guide (session pi starts, not helpers)
{
  const starts = readFileSync(join(dataDir, 'pi', 'fake-pi.log'), 'utf8').trim().split('\n').map((l) => JSON.parse(l)).filter((e) => e.argv && !e.argv.includes('--no-session'))
  check(starts.length > 0 && starts.every((e) => e.argv.includes('--append-system-prompt') && /agent-guide\.md$/.test(e.argv[e.argv.indexOf('--append-system-prompt') + 1])), 'session pi gets the agent guide: ' + starts.length)
}

// stage 7: /goal works in a pi session (status here; the loop itself is in m4-pi-goal)
{
  const m = frames.length
  send({ type: 'goal', session: s, text: '/goal' })
  const refused = await until((f) => f.type === 'notice' && /OMP 세션에서만/.test(f.text || ''), 3000, m).catch(() => null)
  const status = await until((f) => f.type === 'event' && f.session === s && f.event.kind === 'goal', 10000, m).catch(() => null)
  check(!refused && !!status, '/goal answers in a pi session: ' + (status?.event?.body?.text || '').slice(0, 40))
}

// a provider error ends the answer with the error; a retried one does not
t = await turn(s, '[pi-error]')
check(/429 rate_limit_error/.test(t.answer), 'provider error shown at the end of the answer: ' + t.answer.replace(/\n/g, ' ').slice(-50))
t = await turn(s, '[pi-retry]')
check(!/overloaded_error/.test(t.answer) && /pi-fake\[/.test(t.answer), 'retried error not shown, answer kept')

// stop during a long answer
{
  const tr = begin(s, '[pi-long]')
  // the whole answer takes about 6 s
  await sleep(1500)
  const t0 = Date.now()
  send({ type: 'cancel', session: s })
  t = await finish(tr, 15000)
  const words = (t.answer.match(/긴 답/g) || []).length
  check(Date.now() - t0 < 5000 && words < 400, 'stop: the turn ends early (' + words + ' of 400 parts, ' + (Date.now() - t0) + ' ms)')
}

// /compact: pi compacts, the context use drops
t = await turn(s, '/compact')
u = lastUsage(s, t.from)
check(/압축했습니다/.test(t.answer) && u?.update?.used === 0, 'compact: ' + t.answer.trim() + ' / used ' + u?.update?.used)

// pi exits; the next prompt resumes the same pi session (session file)
t = await turn(s, '[pi-exit]')
const before = Number((t.answer.match(/prompts=(\d+)/) || [])[1])
await sleep(800)
t = await turn(s, 'after exit')
const after = Number((t.answer.match(/prompts=(\d+)/) || [])[1])
const starts = readFileSync(join(dataDir, 'pi', 'fake-pi.log'), 'utf8').trim().split('\n').map((l) => JSON.parse(l))
const resumed = starts.at(-1).argv.includes('--session')
check(after === before + 1 && resumed, 'pi restarted on its session file: prompts ' + before + ' -> ' + after + ', --session ' + resumed)

// a new pi session whose stored model pi lacks answers with pi's model and says so
{
  send({ type: 'set_model', session: old, model: 'nosuch/model-x' }) // becomes the default model
  await sleep(500)
  const s2 = await create()
  send({ type: 'open', session: s2 })
  const t2 = await turn(s2, 'Reply with PONG.')
  const n = t2.evs.find((e) => e.kind === 'system' && /pi에는 nosuch\/model-x 모델이 없어/.test(e.body?.text || ''))
  await sleep(300)
  check(!!n && row(s2)?.model && row(s2).model !== 'nosuch/model-x' && /PONG/.test(t2.answer), 'unknown stored model: pi answers with its own and says so: ' + (n?.body?.text || 'no note') + ' / ' + row(s2)?.model)
  send({ type: 'set_model', session: old, model: 'anthropic/claude-haiku-5-5' })
  await sleep(300)
}

// the old session still uses the main agent
send({ type: 'open', session: old })
const o2 = await turn(old, 'still the main agent?')
check(o2.evs.some((e) => e.kind === 'turn_end') && !/pi-fake/.test(o2.answer), 'old session still on the main agent')

send({ type: 'set_agent', agent: 'default' })
await sleep(300)
console.log(fails.length ? 'FAILED ' + fails.length : 'ALL OK')
process.exit(fails.length ? 1 : 0)
