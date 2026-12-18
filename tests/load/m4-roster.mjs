// Item 4-51 stage 2: the roster (listener, worker, reviewer).
// - the listener sets the new-session model; a Gemini listener makes agy the choice, a Claude one
//   brings it back to pi
// - a Gemini reviewer is accepted when agy is installed (stage 4)
// - the automatic reviewer is another company than the work; when it fails (here: GPT is "rate
//   limited" on the fake pi) the session review and the goal loop fall back
// - a Gemini worker in a pi session: labdesk's candidate workers run on agy; the goal reviews go
//   to Claude Opus (another company)
// Run with run-m4agy.sh and FAKE_AGY_TEMP_FREE=0 FAKE_AGY_FREE_DIR=<outsideDir>
// FAKE_PI_MODELS=<claude models + openai-codex/gpt-6.2-sol> FAKE_PI_FAIL_MODELS=openai-codex/gpt-6.2-sol.
// Usage: node m4-roster.mjs <base> <token> <projDir> <outsideDir> <dataDir> <serverLog> <agyLog>
import { mkdirSync, readFileSync, rmSync, writeFileSync } from 'node:fs'
import { join } from 'node:path'
const [base, token, proj, outside, , , agyLog] = process.argv.slice(2)
const fails = []
const check = (ok, what) => { if (!ok) fails.push(what); console.log((ok ? 'ok   ' : 'FAIL ') + what) }
const sleep = (ms) => new Promise((r) => setTimeout(r, ms))
const frames = []
const ws = new WebSocket(base.replace(/^http/, 'ws') + '/ws', { headers: { cookie: `labdesk_token=${token}` } })
ws.onmessage = (m) => frames.push(JSON.parse(m.data))
await new Promise((r) => (ws.onopen = r))
const send = (o) => ws.send(JSON.stringify(o))
const until = async (pred, ms = 60000) => { const end = Date.now() + ms; while (Date.now() < end) { const f = frames.find(pred); if (f) return f; await sleep(50) } return null }
const mark = () => frames.length
const after = (m, p) => (f) => frames.indexOf(f) >= m && p(f)
const last = () => [...frames].reverse().find((f) => f.type === 'sessions')
const goalCard = (sid, what, m = 0, p = () => true, ms) => until((f) => frames.indexOf(f) >= m && f.type === 'event' && f.session === sid && f.event.kind === 'goal' && f.event.body.what === what && p(f.event.body), ms)
const infos = (sid, m) => frames.slice(m).filter((f) => f.type === 'event' && f.session === sid && f.event.kind === 'goal' && f.event.body?.what === 'info').map((f) => f.event.body.text || '')
const agyNews = () => readFileSync(agyLog, 'utf8').trim().split('\n').filter(Boolean).map((l) => JSON.parse(l)).filter((e) => e.new)
const GPT = 'openai-codex/gpt-6.2-sol'

// goal folder and the fakes' script (two rounds)
const G = join(proj, 'goal')
const C = proj + '-ctl'
mkdirSync(G, { recursive: true })
mkdirSync(C, { recursive: true })
writeFileSync(join(G, 'x.txt'), '1')
writeFileSync(join(G, 'score.js'), "const fs = require('fs')\nconsole.log('score=' + Number(fs.readFileSync(__dirname + '/x.txt', 'utf8').trim()))\n")
const x = () => readFileSync(join(G, 'x.txt'), 'utf8').trim()
const J = (c, h) => `b journal {"candidate":"${c}","hypothesis":"${h}","mechanism":"점수는 x와 같다","basis":"추측","param":"x","similar_to":"없음"}`
const plan = (a, b, c) => `b candidates [{"name":"c1","hypothesis":"${a}"},{"name":"c2","hypothesis":"${b}"},{"name":"c3","hypothesis":"${c}"}]`
writeFileSync(join(C, 'steps.txt'), [plan('x를 5로', 'x를 8로', 'x를 3으로'), plan('x를 9로', 'x를 2로', 'x를 4로'), plan('x를 11로', 'x를 1로', 'x를 6으로')].join('\n') + '\n')
for (const [c, a, b, d] of [['c1', 5, 9, 11], ['c2', 8, 2, 1], ['c3', 3, 4, 6]]) {
  writeFileSync(join(C, `steps-${c}.txt`), [a, b, d].map((v) => `W x.txt|${v} ;; ${J(c, 'x를 ' + v + '로')}`).join('\n') + '\n')
}
rmSync(outside, { recursive: true, force: true })
process.on('exit', () => rmSync(outside, { recursive: true, force: true }))

await until((f) => f.type === 'sessions')
send({ type: 'models', agy: true })
await until((f) => f.type === 'sessions' && (f.agyModels || []).length > 0, 30000)
let m = mark()
send({ type: 'set_agent', agent: 'pi' })
await until(after(m, (f) => f.type === 'sessions' && f.agentChoice === 'pi'))
m = mark()
send({ type: 'models' })
await until(after(m, (f) => f.type === 'models'))

// listener
m = mark()
send({ type: 'set_listen_model', model: 'gemini-4-neon' })
let s1 = await until(after(m, (f) => f.type === 'sessions' && f.agentChoice === 'agy'), 10000)
check(s1?.listenModel === 'gemini-4-neon', 'Gemini listener: agy chosen, listener ' + s1?.listenModel)
m = mark()
send({ type: 'set_listen_model', model: 'anthropic/claude-sonnet-5-5' })
s1 = await until(after(m, (f) => f.type === 'sessions' && f.agentChoice === 'pi'), 10000)
check(s1?.listenModel === 'anthropic/claude-sonnet-5-5', 'Claude listener: back to pi, listener ' + s1?.listenModel)
check(last()?.autoReviewer === GPT, 'automatic reviewer for Claude work is GPT: ' + last()?.autoReviewer)

// a Gemini reviewer is accepted (stage 4); clear it for the automatic reviewer checks below
m = mark()
send({ type: 'set_goal_review_model', model: 'gemini-4-neon' })
const accepted = await until(after(m, (f) => f.type === 'sessions' && f.goalReviewModel === 'gemini-4-neon'), 5000)
check(accepted?.goalReviewModel === 'gemini-4-neon', 'Gemini reviewer accepted: ' + accepted?.goalReviewModel)
m = mark()
send({ type: 'set_goal_review_model', model: null })
await until(after(m, (f) => f.type === 'sessions' && !f.goalReviewModel), 5000)

// a pi session; its review: the automatic GPT reviewer fails, the session's model reviews
m = mark()
send({ type: 'new_session', project: 0 })
const sid = (await until(after(m, (f) => f.type === 'created'))).session
m = mark()
send({ type: 'open', session: sid })
await until(after(m, (f) => f.type === 'hello'))
send({ type: 'set_model', session: sid, model: 'anthropic/claude-sonnet-5-5' })
await sleep(500)
check(last().sessions.find((x) => x.id === sid)?.agent === 'pi', 'new session on pi (the listener\'s harness)')
m = mark()
const cid = 'c' + Date.now()
send({ type: 'send', session: sid, client_id: cid, text: 'hello for the review' })
await until(after(m, (f) => f.type === 'event' && f.event.kind === 'turn_end' && f.event.body?.clientId === cid))
m = mark()
send({ type: 'review', session: sid })
const rv = await until(after(m, (f) => f.type === 'event' && f.session === sid && (f.event.kind === 'review' || f.event.kind === 'system')), 120000)
check(rv?.event.kind === 'review' && rv.event.body.model === 'anthropic/claude-sonnet-5-5', 'session review: GPT failed, the session model reviewed: ' + JSON.stringify([rv?.event.kind, rv?.event.body.model, (rv?.event.body.text || '').slice(0, 60)]))

// the goal loop with a Gemini worker in this pi session
m = mark()
send({ type: 'set_goal_cand_model', model: 'gemini-4-neon' })
await until(after(m, (f) => f.type === 'sessions' && f.goalCandModel === 'gemini-4-neon'), 10000)
check(/claude-opus-5-5/.test(last()?.autoReviewer || ''), 'automatic reviewer for Gemini work is Claude Opus: ' + last()?.autoReviewer)
const news0 = agyNews().length
m = mark()
send({ type: 'goal', session: sid, text: `/goal 명단 시험 [goal-fake:${C}]\n평가: node score.js\n폴더: ${G}\n지표: score 최대\n잠금: score.js\n예산: 3회 30분` })
const r1 = await goalCard(sid, 'round', m, (b) => b.round === 1, 180000)
const workers = agyNews().slice(news0).filter((e) => /labdesk-candidates[\\/]+c[123]$/.test(e.cwd || ''))
check(workers.length >= 3, 'round 1: the candidates ran on agy workers in the pi session: ' + workers.length)
check(r1?.event.body.verdict === 'keep' && x() === '8', 'round 1: c2 (8) kept: ' + JSON.stringify(r1 && [r1.event.body.verdict, x()]))
check(/claude-opus-5-5/.test(JSON.stringify(r1?.event.body.candidates || [])) && !/gpt-6\.2-sol/.test(JSON.stringify(r1?.event.body.candidates || [])), 'round 1 reviews by Claude Opus (another company than Gemini)')
check(/\(gemini-4-neon\)/.test(infos(sid, m).join('\n')), 'workers announced with the Gemini model')

// the worker is Claude now (round 2 may already be prepared; round 3 takes it at the latest):
// the automatic GPT reviewer fails -> the loop falls back, one line in the chat
send({ type: 'set_goal_cand_model', model: 'anthropic/claude-haiku-5-5' })
const r3 = await goalCard(sid, 'round', m, (b) => b.round === 3, 240000)
const info2 = infos(sid, m).join('\n')
check(/🔁 다른 회사 검토자 openai-codex\/gpt-6\.2-sol 실패/.test(info2), 'the GPT reviewer failed, one line in the chat: ' + (info2.match(/🔁[^\n]*/) || [''])[0])
check(/\(claude-haiku-5-5\)/.test(info2), 'later workers announced with the Claude worker')
check(r3?.event.body.verdict === 'keep' && x() === '11', 'round 3: c1 (11) kept after the fallback reviews: ' + JSON.stringify(r3 && [r3.event.body.verdict, x()]))

send({ type: 'set_goal_cand_model', model: null })
send({ type: 'set_agent', agent: 'default' })
await sleep(500)
console.log(fails.length ? 'FAILED ' + fails.length : 'ALL OK')
process.exit(fails.length ? 1 : 0)
