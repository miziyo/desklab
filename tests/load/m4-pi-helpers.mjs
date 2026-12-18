// Item 4-46 stage 6: labdesk's helpers (here the review) and side chats follow the agent choice and
// run on the fake pi; a failed pi call stops with an error and does not go to the main agent (the fake
// ACP agent, whose answers hold `echo[`; user 2026-12-03: OMP is not used now). Helpers use pi's own
// model list and, with no helper model chosen, its newest Sonnet. Run the server as for m4-pi.mjs, with FAKE_PI_CHUNK_MS=800 (a pi answer takes ~5 s).
// Usage: node m4-pi-helpers.mjs <base> <token> <projDir> <piHome> <dataDir> <serverLog>
import { existsSync, readFileSync } from 'node:fs'
import { join } from 'node:path'
const [base, token, , , dataDir, logPath] = process.argv.slice(2)
const fails = []
const check = (ok, what) => { if (!ok) fails.push(what); console.log((ok ? 'ok   ' : 'FAIL ') + what) }
const sleep = (ms) => new Promise((r) => setTimeout(r, ms))
const fallbacks = () => (readFileSync(logPath, 'utf8').match(/pi failed, asking the main agent instead/g) || []).length
const piStarts = () => readFileSync(join(dataDir, 'pi', 'fake-pi.log'), 'utf8').trim().split('\n').filter(Boolean).map((l) => JSON.parse(l))
const frames = []
let waiters = []
const ws = new WebSocket(base.replace(/^http/, 'ws') + '/ws', { headers: { cookie: `labdesk_token=${token}` } })
ws.onmessage = (m) => { const f = JSON.parse(m.data); frames.push(f); waiters = waiters.filter((w) => !w(f)) }
await new Promise((res, rej) => { ws.onopen = res; ws.onerror = rej })
const send = (o) => ws.send(JSON.stringify(o))
const until = (pred, ms = 60000, from = 0) => {
  const hit = frames.slice(from).find(pred)
  if (hit) return Promise.resolve(hit)
  return new Promise((res, rej) => { const t = setTimeout(() => rej(new Error('timeout: ' + pred.toString().slice(0, 120))), ms); waiters.push((f) => (pred(f) ? (clearTimeout(t), res(f), true) : false)) })
}
await until((f) => f.type === 'sessions')

// a session on the main (fake) agent; its turns are what the review reads
let m = frames.length
send({ type: 'new_session', project: 0 })
const s = (await until((f) => f.type === 'created', 30000, m)).session
send({ type: 'open', session: s })
const turn = async (text) => {
  const m = frames.length
  const client_id = 'c' + Math.random().toString(36).slice(2)
  send({ type: 'send', session: s, client_id, text })
  await until((f) => f.type === 'event' && f.event.kind === 'turn_end' && f.event.body?.clientId === client_id, 60000, m)
}
await turn('analyze the data')

send({ type: 'set_agent', agent: 'pi' })
await until((f) => f.type === 'sessions' && f.agentChoice === 'pi', 10000, frames.length - 1).catch(() => {})

const review = async () => {
  const m = frames.length
  const t0 = Date.now()
  send({ type: 'review', session: s })
  const f = await until((f) => (f.type === 'event' && f.session === s && (f.event.kind === 'review' || f.event.kind === 'system')) || (f.type === 'error' && f.session === s), 120000, m)
  await until((f) => f.type === 'review_status' && !f.running, 60000, m).catch(() => {})
  return { text: f.event?.body?.text || f.error || '', kind: f.event?.kind, ms: Date.now() - t0 }
}
const setReviewModel = async (model) => {
  const m = frames.length
  send({ type: 'set_options', session: s, options: { reviewModel: model } })
  await until((f) => f.type === 'options' && f.options.reviewModel === model, 10000, m)
}

// (a) the review runs on pi, as a helper: reading tools only, thinking "high", no session file
await setReviewModel('anthropic/claude-haiku-5-5')
let fb0 = fallbacks()
let r = await review()
const start = piStarts().at(-1)?.argv || []
check(r.kind === 'review' && /pi-fake\[thinking=high tools=read,grep,find,ls /.test(r.text) && fallbacks() === fb0, 'review ran on pi as a helper (' + r.ms + ' ms): ' + r.text.split('\n')[0])
check(start.includes('--no-session') && start.includes('-ns') && start.join(' ').includes('--tools read,grep,find,ls'), 'helper pi started without session file, skills or writing tools: ' + start.slice(4).join(' '))

// (a2) no helper model chosen: the report summary (a helper) runs on pi's newest Sonnet
m = frames.length
send({ type: 'report', session: s, request: 'rep1', summary: true })
const rep = await until((f) => f.type === 'report' && f.request === 'rep1', 120000, m)
const sum = rep.data?.summary || rep.data?.summaryError || rep.error || ''
check(/pi-fake\[[^\]]*model=anthropic\/claude-sonnet-5-5/.test(sum), 'helper default is the newest Sonnet: ' + sum.split('\n')[0])

// (b) a model pi does not know: an error, the main agent is not asked
await setReviewModel('nosuch/model-x')
fb0 = fallbacks()
r = await review()
check(r.kind !== 'review' && !!r.text && !r.text.includes('echo[') && fallbacks() === fb0, 'unknown model: error, no fallback: ' + r.text.slice(0, 80))

// (c) a provider error on pi: an error, not read as the review, the main agent is not asked
await setReviewModel('anthropic/claude-haiku-5-5')
await turn('[pi-error] check this')
fb0 = fallbacks()
r = await review()
check(r.kind !== 'review' && !r.text.includes('echo[') && fallbacks() === fb0, 'provider error: error, no fallback: ' + r.text.slice(0, 80))
await turn('analyze the data again')

// (c2) pi's own model list: the page's list comes from pi (the fake pi offers opus; the main agent
// does not) and is kept in models-pi.json
m = frames.length
send({ type: 'models' })
const ml = await until((f) => f.type === 'models', 60000, m)
const piList = (ml.options || []).map((o) => o.value)
check(piList.includes('anthropic/claude-opus-5-5') && !piList.includes('nosuch/model-x') && existsSync(join(dataDir, 'models-pi.json')), 'model list is pi\'s own, saved: ' + piList.join(','))


// (d) emergency stop during a pi review starts no main-agent helper
fb0 = fallbacks()
m = frames.length
const starts0 = piStarts().length
send({ type: 'review', session: s })
// stop while the pi helper is answering (its answer takes ~5 s)
const t0 = Date.now()
while (piStarts().length === starts0 && Date.now() - t0 < 20000) await sleep(100)
check(piStarts().length > starts0, 'emergency stop: a pi helper was running')
await sleep(1500)
send({ type: 'emergency_stop' })
await sleep(8000)
const mainAfterStop = frames.slice(m).some((f) => f.type === 'event' && f.event.kind === 'review' && (f.event.body.text || '').includes('echo['))
const piAfterStop = frames.slice(m).some((f) => f.type === 'event' && f.event.kind === 'review' && /pi-fake/.test(f.event.body.text || ''))
check(fallbacks() === fb0 && !mainAfterStop && !piAfterStop,'emergency stop: no fallback helper (' + frames.slice(m).filter((f) => f.type === 'event').map((f) => f.event.kind).join(',') + ')')

// (e) a side chat opens and answers on pi
m = frames.length
send({ type: 'side_open', session: s, request: 'r1', model: 'anthropic/claude-haiku-5-5' })
const so = await until((f) => f.type === 'side_opened' && f.request === 'r1', 60000, m)
check(!so.error && !!so.side, 'side chat opened: ' + (so.error || so.side))
if (so.side) {
  m = frames.length
  send({ type: 'side_ask', side: so.side, request: 'q1', text: 'Reply with PONG.' })
  const a = await until((f) => f.type === 'side_answer' && f.request === 'q1', 60000, m)
  check(/pi-fake\[thinking=high/.test(a.text || '') && /PONG/.test(a.text || ''), 'side chat answers on pi: ' + (a.text || a.error || '').split('\n')[0])
  send({ type: 'side_close', side: so.side })
}

// (f) stage 7: the skills screen lists pi's skills (the fake has one in the project's .pi/skills)
m = frames.length
send({ type: 'skills', project: null })
const sk = await until((f) => f.type === 'skills', 60000, m)
check(!sk.error && (sk.skills || []).some((x) => x.name === 'fake-skill' && /\.pi[\\/]skills[\\/]fake-skill$/.test(x.dir || '') && x.source === 'project'), 'skills screen lists pi skills: ' + JSON.stringify(sk.skills || sk.error).slice(0, 140))

// (g) stage 7: the pi update: a check finds the newer version (the fake reports 9.9.9); it is
// installed only when asked
m = frames.length
send({ type: 'check_pi_update' })
const n1 = await until((f) => f.type === 'notice' && /새 pi 판 9\.9\.9/.test(f.text || ''), 60000, m)
const updated = () => readFileSync(join(dataDir, 'pi', 'fake-pi.log'), 'utf8').includes('"update"')
check(!!n1 && !updated(), 'update check: the newer version is announced, nothing installed: ' + n1?.text)
m = frames.length
send({ type: 'check_pi_update', install: true })
const n2 = await until((f) => f.type === 'notice' && /pi/.test(f.text || '') && /업데이트(했|를 시도)/.test(f.text || ''), 60000, m)
check(!!n2 && updated(), 'install: pi update --self ran: ' + n2?.text)

send({ type: 'set_agent', agent: 'default' })
await sleep(300)
console.log(fails.length ? 'FAILED ' + fails.length : 'ALL OK')
process.exit(fails.length ? 1 : 0)
