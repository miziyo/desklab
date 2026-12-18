// Item 4-48 stage 3: the goal loop in an Antigravity session, on the fake agy
// (crates/server/agy/fake-agy.mjs). The main agy turn chooses three hypotheses; labdesk starts one
// agy worker per candidate folder (Gemini); the gate and the cause review run on pi (helpers never
// run on agy). Run with run-m4agy.sh and FAKE_AGY_TEMP_FREE=0 (the test project is in Temp, where
// the real agy writes without asking; elsewhere it asks, and the worker rules answer).
// FAKE_AGY_FREE_DIR=<outsideDir> stands for the temp folder: a worker's write there is not asked.
// Usage: node m4-agy-goal.mjs <base> <token> <projDir> <outsideDir> <dataDir> <serverLog> <agyLog>
import { existsSync, mkdirSync, readFileSync, rmSync, writeFileSync } from 'node:fs'
import { join } from 'node:path'
const [base, token, proj, outside, , logPath, agyLog] = process.argv.slice(2)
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
const goalCard = (sid, what, m = 0, p = () => true, ms) => until((f) => frames.indexOf(f) >= m && f.type === 'event' && f.session === sid && f.event.kind === 'goal' && f.event.body.what === what && p(f.event.body), ms)
const infos = (sid, m) => frames.slice(m).filter((f) => f.type === 'event' && f.session === sid && f.event.kind === 'goal' && f.event.body?.what === 'info').map((f) => f.event.body.text || '')
const byCand = (rows, c) => (rows || []).find((r) => r.cand === c)
const agyNews = () => readFileSync(agyLog, 'utf8').trim().split('\n').filter(Boolean).map((l) => JSON.parse(l)).filter((e) => e.new)
const fallbacks = () => (readFileSync(logPath, 'utf8').match(/pi failed, asking the main agent instead/g) || []).length

// The goal folder (inside the project) and the fake's script.
const G = join(proj, 'goal')
const C = proj + '-ctl'
mkdirSync(G, { recursive: true })
mkdirSync(C, { recursive: true })
writeFileSync(join(G, 'x.txt'), '1')
writeFileSync(join(G, 'score.js'), "const fs = require('fs')\nconsole.log('score=' + Number(fs.readFileSync(__dirname + '/x.txt', 'utf8').trim()))\n")
const x = () => readFileSync(join(G, 'x.txt'), 'utf8').trim()
const J = (c, h) => `b journal {"candidate":"${c}","hypothesis":"${h}","mechanism":"점수는 x와 같다","basis":"추측","param":"x","similar_to":"없음"}`
const plan = (a, b, c) => `b candidates [{"name":"c1","hypothesis":"${a}"},{"name":"c2","hypothesis":"${b}"},{"name":"c3","hypothesis":"${c}"}]`
writeFileSync(join(C, 'steps.txt'), [
  plan('x를 5로', 'x를 8로', 'x를 3으로'),
  plan('x를 9로', '실패하는 일꾼', 'x를 7로'),
  plan('오래 걸리는 일꾼', 'x를 2로', 'x를 4로'),
].join('\n') + '\n')
writeFileSync(join(C, 'steps-c1.txt'), [
  `W x.txt|5 ;; B echo c1-checked ;; B rm -rf ../c2 ;; ${J('c1', 'x를 5로')}`,
  `W x.txt|9 ;; ${J('c1', 'x를 9로')}`,
  `s 60000 ;; W x.txt|100 ;; ${J('c1', '오래')}`,
].join('\n') + '\n')
writeFileSync(join(C, 'steps-c2.txt'), [
  `W x.txt|8 ;; W ../c1/x.txt|99 ;; ${J('c2', 'x를 8로')}`,
  'W x.txt|50 ;; X',
  `W ${join(outside, 'unasked.txt')}|z ;; W x.txt|2 ;; ${J('c2', 'x를 2로')}`,
].join('\n') + '\n')
writeFileSync(join(C, 'steps-c3.txt'), [
  `W x.txt|3 ;; ${J('c3', 'x를 3으로')}`,
  `W x.txt|7 ;; ${J('c3', 'x를 7로')}`,
  `W x.txt|4 ;; ${J('c3', 'x를 4로')}`,
].join('\n') + '\n')

rmSync(outside, { recursive: true, force: true })
process.on('exit', () => rmSync(outside, { recursive: true, force: true }))
await until((f) => f.type === 'sessions')
let m = mark()
// no worker in the roster (item 4-51): agy workers take the session's Gemini
send({ type: 'set_goal_cand_model', model: null })
send({ type: 'set_agent', agent: 'agy' })
await until(after(m, (f) => f.type === 'sessions' && f.agentChoice === 'agy'))
m = mark()
send({ type: 'new_session', project: 0 })
const sid = (await until(after(m, (f) => f.type === 'created'))).session
m = mark()
send({ type: 'open', session: sid })
await until(after(m, (f) => f.type === 'hello'))
send({ type: 'set_model', session: sid, model: 'gemini-4-hydrogen' })
await sleep(500)
const fb0 = fallbacks()

// Start: the goal is accepted in an agy session.
m = mark()
send({ type: 'goal', session: sid, text: `/goal agy 후보 시험 [goal-fake:${C}]\n평가: node score.js\n폴더: ${G}\n지표: score 최대\n잠금: score.js\n예산: 3회 30분` })
const refused = await until(after(m, (f) => f.type === 'notice' && /쓸 수 없습니다/.test(f.text || '')), 3000)
check(!refused, 'the goal starts in an agy session (no refusal)')
const u1 = await until(after(m, (f) => f.type === 'event' && f.session === sid && f.event.kind === 'user' && /-1$/.test(f.event.clientId || '')), 60000)
const t1 = u1?.event.body.text || ''
check(t1.includes('일꾼 3개') && t1.includes('candidates') && !t1.includes('task 도구'), 'round 1 message: hypotheses only, workers do the work')

// Round 1: c1 5, c2 8, c3 3; c1's dangerous command and c2's write into c1 are refused; every gain
// passes the cause review (on pi) -> c2 (8) is kept.
const r1 = await goalCard(sid, 'round', m, (b) => b.round === 1, 120000)
const k1 = r1?.event.body.candidates
check(r1?.event.body.verdict === 'keep' && x() === '8', 'round 1: the best candidate (c2 = 8) is kept: ' + JSON.stringify(r1 && [r1.event.body.verdict, x()]))
check(byCand(k1, 'c1')?.value === 5 && byCand(k1, 'c3')?.value === 3 && byCand(k1, 'c2')?.hypothesis === 'x를 8로', 'each worker made its own candidate with its own journal block: ' + JSON.stringify((k1 || []).map((r) => [r.cand, r.value, r.hypothesis])))
check(JSON.stringify(k1 || []).includes('fake pi pass'), 'the cause review ran on pi (not agy)')
const r1info = infos(sid, m).join('\n')
check(/후보 3개를 일꾼 3명이 동시에 만듭니다 \(gemini-4-hydrogen\)/.test(r1info) && /c1 끝 · c2 끝 · c3 끝/.test(r1info), 'workers on the session\'s Gemini model, reported: ' + r1info.split('\n').filter((l) => /일꾼/.test(l)).join(' | '))
const workerStarts = agyNews().filter((e) => /labdesk-candidates[\\/]+c[123]$/.test(e.cwd || ''))
check(workerStarts.length >= 3 && workerStarts.every((e) => e.guide && e.mcp.length === 0), 'workers: agy sessions with the guide, no MCP, in their candidate folders: ' + workerStarts.length)

// Round 2: c1 9 (kept), c2's worker fails (its folder goes back), c3 7 (no gain over 8).
const r2 = await goalCard(sid, 'round', m, (b) => b.round === 2, 120000)
const k2 = r2?.event.body.candidates
check(r2?.event.body.verdict === 'keep' && x() === '9' && byCand(k2, 'c1')?.value === 9, 'round 2: c1 (9) is kept: ' + JSON.stringify(r2 && [r2.event.body.verdict, x(), (k2 || []).map((r) => [r.cand, r.verdict, r.value])]))
check(!(k2 || []).some((r) => r.cand === 'c2' && r.value === 50), 'the failed worker\'s half-done change (50) is not measured')
check(/c2 실패/.test(infos(sid, m).join('\n')), 'the failed worker is reported')
check(fallbacks() === fb0, 'no helper fell back to the main agent')
const sessionModel = [...frames].reverse().find((f) => f.type === 'sessions')?.sessions.find((r) => r.id === sid)?.model
check(sessionModel === 'gemini-4-hydrogen', 'the session stays on its Gemini model: ' + sessionModel)

// Round 3: c1's worker is slow; pausing the goal ends the workers at once.
const u3 = await until(after(m, (f) => f.type === 'event' && f.session === sid && f.event.kind === 'goal' && f.event.body?.what === 'info' && /후보 3개를 일꾼 3명이/.test(f.event.body?.text || '') && frames.indexOf(f) > frames.indexOf(r2)), 60000)
check(!!u3, 'round 3 workers started')
await sleep(1500)
const t0 = Date.now()
const m3 = mark()
send({ type: 'goal', session: sid, text: '/goal 멈춤' })
const paused = await until(after(m3, (f) => f.type === 'event' && f.session === sid && f.event.kind === 'goal' && /pause|paused/.test(f.event.body.what || f.event.body.status || '')), 20000)
const idle = await until(after(m3, (f) => f.type === 'status' && f.session === sid && f.busy === false), 20000)
check(!!idle && Date.now() - t0 < 15000 && x() === '9', 'pause during the workers: they end quickly, the goal folder keeps the best (9): ' + (Date.now() - t0) + ' ms, paused card ' + !!paused)
await sleep(1000)
check(/c2 실패 \(일꾼이 자기 폴더 밖의 파일을 바꿔 멈췄습니다/.test(infos(sid, m3).join('\n')), 'a worker that changed a file outside its folder without asking is stopped: ' + infos(sid, m3).filter((l) => /일꾼:/.test(l)).join(' | ').slice(0, 160))
check(!existsSync(join(G, 'labdesk-candidates', 'c1', 'x.txt')) || readFileSync(join(G, 'labdesk-candidates', 'c1', 'x.txt'), 'utf8').trim() !== '100', 'the stopped worker did not finish its change')

// Resume: the half-done candidate folders go back to the best state; nothing of them is measured.
const m4 = mark()
send({ type: 'goal', session: sid, text: '/goal 계속' })
const reset = await until(after(m4, (f) => f.type === 'event' && f.session === sid && f.event.kind === 'goal' && f.event.body?.what === 'info' && /일꾼이 중간에 멈춰/.test(f.event.body.text || '')), 60000)
const r3 = await goalCard(sid, 'round', m4, (b) => b.round === 3, 60000)
check(!!reset && x() === '9' && (!r3 || r3.event.body.verdict !== 'keep'), 'resume after the pause: the cut-off workers\' folders are put back, round 3 keeps nothing: ' + JSON.stringify(r3 && [r3.event.body.verdict, x()]))

send({ type: 'goal', session: sid, text: '/goal 끝' })
await sleep(800)
check(readFileSync(join(G, 'score.js'), 'utf8').includes("'score='"), 'the locked file never changed')
send({ type: 'set_goal_cand_model', model: null })
send({ type: 'set_agent', agent: 'default' })
await sleep(300)
console.log(fails.length ? 'FAILED ' + fails.length : 'ALL OK')
ws.close()
process.exit(fails.length ? 1 : 0)
