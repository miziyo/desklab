// Item 4-51 stage 1: a model of another harness moves an existing session there. The screen keeps
// its history; the new agent gets the earlier conversation and a record of the tools used as a
// hand-over on its first turn. Busy sessions are refused.
// Run the server as for m4-agy.mjs (run-m4agy.sh: fake main agent, fake pi, fake agy).
// Usage: node m4-switch.mjs <base> <token> <projDir> <outsideDir> <dataDir> <serverLog> <agyLog>
import { DatabaseSync } from 'node:sqlite'
import { join } from 'node:path'
const [base, token, , , dataDir] = process.argv.slice(2)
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
  return { evs, answer: evs.filter((e) => e.kind === 'assistant' || e.kind === 'message').map((e) => e.body?.text || '').join('') }
}
const turn = (session, text, ms) => finish(begin(session, text), ms)
const db = () => new DatabaseSync(join(dataDir, 'labdesk.db'), { readOnly: true })
const options = (id) => { const d = db(); try { return JSON.parse(d.prepare('SELECT options FROM sessions WHERE id = ?').get(id)?.options || '{}') } finally { d.close() } }
const events = (id, kind) => { const d = db(); try { return d.prepare('SELECT seq, body FROM events WHERE session_id = ? AND kind = ? ORDER BY seq').all(id, kind).map((r) => ({ seq: r.seq, body: JSON.parse(r.body) })) } finally { d.close() } }
// set_model and wait for the switch's end: a notice with 🔁, or an error for the session
const pick = async (s, model) => {
  const m = frames.length
  send({ type: 'set_model', session: s, model })
  return until((f) => (f.type === 'notice' && /🔁/.test(f.text || '')) || (f.type === 'error' && f.session === s) || (f.type === 'model' && f.session === s), 60000, m)
}

await until((f) => f.type === 'sessions')
// agy's list is read when asked (no agy session needed)
send({ type: 'models', agy: true })
await until((f) => f.type === 'sessions' && (f.agyModels || []).length > 0, 30000).catch(() => null)
check((lastSessions().agyModels || []).length > 0, 'agy list known before any agy session')

// a main-agent session with a tool call and two messages
const s = await create()
send({ type: 'open', session: s })
await turn(s, 'first question about the data [tools]')
await turn(s, 'second question: the mean is 4.2')
const agent0 = row(s)?.agent
check(agent0 && agent0 !== 'agy' && agent0 !== 'pi', 'starts on the main agent: ' + agent0)

// pick a Gemini model: the session moves to agy
let r = await pick(s, 'gemini-4-neon')
await sleep(500)
check(r.type === 'notice' && /→ Antigravity/.test(r.text) && /앞 대화 \d+개/.test(r.text), 'moved to agy: ' + (r.text || r.error))
check(row(s)?.agent === 'agy' && row(s)?.model === 'gemini-4-neon', 'row now agy with the Gemini model: ' + row(s)?.agent + ' / ' + row(s)?.model)
const ho = events(s, 'handoff').at(-1)?.body || {}
check(ho.mode === 'switch' && /first question/.test(ho.text || '') && /도구 기록 요약/.test(ho.text || '') && /data\.csv/.test(ho.text || ''), 'hand-over: conversation and tool record: ' + (ho.text || '').slice(0, 80).replace(/\n/g, ' '))
check(events(s, 'system').some((e) => e.body.source === 'switch' && /🔁/.test(e.body.text)), 'a 🔁 line is kept in the conversation')
check(events(s, 'user').length === 2, 'the earlier messages stay on screen: ' + events(s, 'user').length)
send({ type: 'open', session: s })
let t = await turn(s, 'continue on Gemini')
check(/agy-fake\[model=gemini-4-neon/.test(t.answer) && options(s).handoff !== true, 'first agy turn took the hand-over (flag cleared): ' + t.answer.slice(0, 60))
t = await turn(s, 'once more')
check(/agy-fake/.test(t.answer), 'agy keeps answering: ' + t.answer.slice(0, 60))

// a model the main agent runs: back to the main agent (the hand-over now includes the agy part)
r = await pick(s, 'anthropic/claude-haiku-5-5')
await sleep(500)
check(r.type === 'notice' && /Antigravity →/.test(r.text) && row(s)?.agent === agent0, 'back to the main agent: ' + (r.text || r.error) + ' / ' + row(s)?.agent)
const ho2 = events(s, 'handoff').at(-1)?.body || {}
check(/\[앱\] 🔁 .*→ Antigravity/.test(ho2.text || ''), 'second hand-over marks where the harness changed: ' + ((ho2.text || '').match(/\[앱\] 🔁[^\n]*/) || [''])[0])
send({ type: 'open', session: s })
t = await turn(s, 'back on the main agent')
check(/echo\[/.test(t.answer) && /labdesk 이어받기/.test(t.answer) && /agy-fake/.test(t.answer), 'main agent answers with the hand-over (incl. the agy part): ' + t.answer.slice(0, 60))

// Item 4-51: two switches without a turn must replace the pending hand-over.
const beforeQuickSwitches = events(s, 'handoff').length
const conversationMessages = events(s, 'user').length + events(s, 'assistant').length + events(s, 'message').length
r = await pick(s, 'gemini-4-neon')
await sleep(500)
const firstHandedMessages = Number((r.text || '').match(/앞 대화 (\d+)개를 넘김/)?.[1] || 0)
check(r.type === 'notice' && row(s)?.agent === 'agy' && firstHandedMessages === conversationMessages, 'first switch counts only user and agent messages: ' + firstHandedMessages + ' / expected: ' + conversationMessages + ' / ' + (r.text || r.error))
r = await pick(s, 'anthropic/claude-haiku-5-5')
await sleep(500)
const handedMessages = Number((r.text || '').match(/앞 대화 (\d+)개를 넘김/)?.[1] || 0)
check(r.type === 'notice' && /🔁 Antigravity →/.test(r.text) && handedMessages > 0 && row(s)?.agent === agent0, 'second switch without a turn hands over messages: ' + (r.text || r.error) + ' / ' + row(s)?.agent)
check(handedMessages === firstHandedMessages && handedMessages === conversationMessages, 'two switches without a turn keep the same message count: ' + firstHandedMessages + ' / ' + handedMessages + ' / expected: ' + conversationMessages)
const quickHandoffs = events(s, 'handoff')
const ho3 = quickHandoffs.at(-1)?.body || {}
check(quickHandoffs.length === beforeQuickSwitches + 2 && ho3.mode === 'switch' && ho3.fromAgent === 'Antigravity' && ho3.toAgent === ho.fromAgent && !!ho3.toAgent, 'newest hand-over has the current agents: ' + ho3.fromAgent + ' → ' + ho3.toAgent + ' / events: ' + quickHandoffs.length)
check(/first question/.test(ho3.text || '') && /\[앱\] 🔁/.test(ho3.text || '') && ho3.messages === handedMessages, 'newest hand-over keeps messages and switch notes, counts only messages: ' + ho3.messages + ' / ' + handedMessages)
check(options(s).handoff === true, 'hand-over stays pending after two switches: ' + options(s).handoff)
send({ type: 'open', session: s })
t = await turn(s, 'continue after two switches without a turn')
check(/echo\[/.test(t.answer) && /labdesk 이어받기/.test(t.answer) && t.answer.includes('Antigravity에서 ' + ho.fromAgent + '(으)로 바꿨습니다') && /first question/.test(t.answer) && options(s).handoff !== true, 'main agent uses the newest hand-over and clears the flag: ' + t.answer.slice(0, 60))

// a model of the same harness: no move, just the model
const nMoves = events(s, 'handoff').length
r = await pick(s, 'anthropic/claude-sonnet-5-5')
await sleep(300)
check(r.type === 'model' && row(s)?.agent === agent0 && events(s, 'handoff').length === nMoves, 'same-harness model: no move: ' + r.type)

// Item 4-51: switch notes alone do not make a conversation to hand over.
const empty = await create()
for (const model of ['gemini-4-neon', 'anthropic/claude-haiku-5-5']) {
  r = await pick(empty, model)
  await sleep(500)
  check(r.type === 'notice' && /앞 대화 0개를 넘김/.test(r.text) && events(empty, 'handoff').length === 0 && options(empty).handoff !== true, 'no hand-over without user or agent messages: ' + (r.text || r.error) + ' / events: ' + events(empty, 'handoff').length)
}
send({ type: 'open', session: s })

// pi chosen: a model only pi offers (opus) moves the session to pi
send({ type: 'set_agent', agent: 'pi' })
await until((f) => f.type === 'sessions' && f.agentChoice === 'pi', 10000, frames.length - 1).catch(() => {})
send({ type: 'models' })
await until((f) => f.type === 'models', 60000, frames.length - 1).catch(() => {})
r = await pick(s, 'anthropic/claude-opus-5-5')
await sleep(500)
check(r.type === 'notice' && /→ pi/.test(r.text) && row(s)?.agent === 'pi', 'moved to pi: ' + (r.text || r.error) + ' / ' + row(s)?.agent)
send({ type: 'open', session: s })

// busy: refused, nothing changes
const long = begin(s, 'a long answer [pi-long]')
await sleep(1500)
r = await pick(s, 'gemini-4-neon')
check(r.type === 'error' && /작업 중/.test(r.error) && row(s)?.agent === 'pi', 'refused while working: ' + (r.error || r.text))
send({ type: 'cancel', session: s })
await finish(long, 60000).catch(() => {})

send({ type: 'set_agent', agent: 'default' })
await sleep(300)
console.log(fails.length ? 'FAILED ' + fails.length : 'ALL OK')
process.exit(fails.length ? 1 : 0)
