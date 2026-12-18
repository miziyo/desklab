// Thread 2026-12-17 (simulation harness): solver log lines for the agent, KPIs with design limits,
// the physics check gate and the run records, in an OMP goal loop on the fake agent.
// Run with run-simrun.sh.
// Usage: node m4-simrun.mjs <base> <token> <projDir>
import { existsSync, mkdirSync, readFileSync, writeFileSync } from 'node:fs'
import { join } from 'node:path'
const [base, token, proj] = process.argv.slice(2)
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
const roundMsg = (sid, m, n) => until(after(m, (f) => f.type === 'event' && f.session === sid && f.event.kind === 'user' && new RegExp('-' + n + '$').test(f.event.clientId || '')), 90000)

// A fake solver: x.txt is the design; "crash" fails like Fluent (exit 2, the cause only in the
// .trn log). T_max = 10 x, score = x. The check catches an energy imbalance (unbalanced.txt) and
// the two broken cases; the reference case passes.
function setup(G) {
  mkdirSync(join(G, 'case'), { recursive: true })
  writeFileSync(join(G, 'x.txt'), '1')
  writeFileSync(join(G, 'sim.js'), [
    "const fs = require('fs'), d = __dirname, x = fs.readFileSync(d + '/x.txt', 'utf8').trim()",
    "if (x === 'crash') { fs.writeFileSync(d + '/case/solve.trn', 'iter 1 residual 1e-2\\nError: floating point exception\\nDivergence detected in AMG solver: x-momentum\\n'); console.log('solver started'); process.exit(2) }",
    "fs.writeFileSync(d + '/case/solve.trn', 'iter 1 residual 1e-6\\n')",
    "const v = Number(x)",
    "console.log('T_max=' + v * 10)",
    "console.log('dV=0.1')",
    "console.log('score=' + v)",
  ].join('\n') + '\n')
  writeFileSync(join(G, 'check.js'), [
    "const fs = require('fs'), c = process.argv[2] || ''",
    "const bad = c === 'flip' || c === 'hot' || (c === '' && fs.existsSync(__dirname + '/unbalanced.txt'))",
    "console.log(JSON.stringify({ name: 'charge', value: 0.1, limit: 1, ok: true }))",
    "console.log(JSON.stringify({ name: 'energy', value: bad ? 7 : 0.2, limit: 1, ok: !bad }))",
    // Like many check scripts, a failed check ends with code 1: its lines must still count.
    "process.exitCode = bad ? 1 : 0",
  ].join('\n') + '\n')
}
const J = (h, c) => `b journal {${c ? `"candidate":"${c}",` : ''}"hypothesis":"${h}","mechanism":"점수는 x와 같다","basis":"추측","param":"x","similar_to":"없음"}`

await until((f) => f.type === 'sessions')
let m = mark()
send({ type: 'new_session', project: 0 })
const sid = (await until(after(m, (f) => f.type === 'created'))).session
m = mark()
send({ type: 'open', session: sid })
await until(after(m, (f) => f.type === 'hello'))
await sleep(300)

// --- Goal 1: every part, with the gate turned on by its three tests ---------------------------
const G = join(proj, 'sim')
const C = proj + '-ctl'
setup(G)
mkdirSync(C, { recursive: true })
const cand = (n) => join(G, 'labdesk-candidates', n)
writeFileSync(join(C, 'steps.txt'), [
  `w ${join(G, 'x.txt')}|crash ;; ${J('x를 크래시로')}`,
  `w ${join(G, 'x.txt')}|5 ;; ${J('x를 5로')}`,
  `w ${join(cand('c1'), 'x.txt')}|4 ;; w ${join(cand('c1'), 'unbalanced.txt')}|1 ;; ${J('x를 4로', 'c1')}`,
  `w ${join(cand('c1'), 'x.txt')}|3 ;; ${J('x를 3으로', 'c1')}`,
].join('\n') + '\n')
m = mark()
send({ type: 'goal', session: sid, text: [
  `/goal 시뮬레이션 하네스 시험 [goal-fake:${C}]`,
  '평가: node sim.js', `폴더: ${G}`, '지표: score 최대', '잠금: check.js', '예산: 4회 30분',
  '로그: *.trn', "버전: node -e \"console.log('fakesolver 1.2')\"", 'KPI: T_max<=45 C, dV',
  '검사: node check.js {case}', '망가진 사례: flip, hot', '정답 사례: ref1',
].join('\n') })
const gate = await goalCard(sid, 'checks', m, () => true, 60000)
check(gate?.event.body.state === 'on', 'gate: on after its three tests: ' + JSON.stringify(gate?.event.body.lines))
check((gate?.event.body.lines || []).some((l) => /망가진 사례 2개 중 2개/.test(l)) && (gate?.event.body.lines || []).some((l) => /검증된 사례 1개 중 1개/.test(l)), 'gate lines name the broken and reference cases')
const u1 = await roundMsg(sid, m, 1)
check(existsSync(join(G, 'labdesk-runs', 'b0', 'manifest.json')), 'baseline run record written')
const b0 = existsSync(join(G, 'labdesk-runs', 'b0', 'manifest.json')) ? JSON.parse(readFileSync(join(G, 'labdesk-runs', 'b0', 'manifest.json'), 'utf8')) : {}
check(b0.solverVersion === 'fakesolver 1.2' && b0.candidates?.[0]?.kpis?.[0]?.value === 10, 'baseline record: solver version and KPI: ' + JSON.stringify([b0.solverVersion, b0.candidates?.[0]?.kpis]))
check(/T_max ≤ 45 C/.test(u1?.event.body.text || '') && /물리 검사 게이트가 켜져 있다/.test(u1?.event.body.text || ''), 'round message lists the KPI limit and the gate')

// Round 1: the solver crashes; the next message carries its log lines, not just the exit code.
const r1 = await goalCard(sid, 'round', m, (b) => b.round === 1, 90000)
check(r1?.event.body.verdict === 'evalfail', 'round 1: evaluation failed: ' + r1?.event.body.verdict)
const u2 = await roundMsg(sid, m, 2)
const t2 = u2?.event.body.text || ''
check(/평가 로그 요약/.test(t2) && /\[case\/solve\.trn:2\] Error: floating point exception/.test(t2) && /Divergence detected/.test(t2), 'round 2 message: the solver log lines: ' + (t2.match(/평가 로그 요약[\s\S]{0,300}/) || [''])[0])

// Round 2: score 5 but T_max 50 > 45: not kept, put aside.
const r2 = await goalCard(sid, 'round', m, (b) => b.round === 2, 90000)
check(r2?.event.body.verdict === 'limit' && readFileSync(join(G, 'x.txt'), 'utf8').trim() === '1', 'round 2: design limit broken -> reverted: ' + JSON.stringify([r2?.event.body.verdict, r2?.event.body.why]))
check(existsSync(join(G, 'labdesk-candidates', 'r2-check', 'x.txt')) && readFileSync(join(G, 'labdesk-candidates', 'r2-check', 'x.txt'), 'utf8').trim() === '5', 'round 2 files kept aside')

// Round 3 (a candidate): score 4, T_max 40, but the energy check fails: the gate rejects it.
const r3 = await goalCard(sid, 'round', m, (b) => b.round === 3, 90000)
const c3 = (r3?.event.body.candidates || []).find((r) => r.cand === 'c1') || r3?.event.body.journal
check(c3?.verdict === 'checkfail' && readFileSync(join(G, 'x.txt'), 'utf8').trim() === '1' && !existsSync(join(G, 'unbalanced.txt')), 'round 3: physics gate rejects the candidate: ' + JSON.stringify([c3?.verdict, c3?.review?.why]))
check(existsSync(join(G, 'labdesk-candidates', 'r3-c1-check', 'unbalanced.txt')), 'round 3 candidate kept aside')

// Round 4 (a candidate): score 3 passes the limit and the gate: kept.
const r4 = await goalCard(sid, 'round', m, (b) => b.round === 4, 90000)
check(r4?.event.body.verdict === 'keep' && readFileSync(join(G, 'x.txt'), 'utf8').trim() === '3', 'round 4: kept: ' + r4?.event.body.verdict)
const man = existsSync(join(G, 'labdesk-runs', 'r4', 'manifest.json')) ? JSON.parse(readFileSync(join(G, 'labdesk-runs', 'r4', 'manifest.json'), 'utf8')) : {}
const mc = (man.candidates || []).find((c) => c.candidate === 'c1') || {}
check(man.round === 4 && man.gate === 'on' && man.solverVersion === 'fakesolver 1.2' && 'gitCommit' in man && mc.verdict === 'keep' && mc.kpis?.[0]?.value === 30 && mc.evalSecs > 0 && mc.checks?.length === 2, 'round 4 record: ' + JSON.stringify(man).slice(0, 400))
for (const n of [1, 2, 3]) check(existsSync(join(G, 'labdesk-runs', 'r' + n, 'manifest.json')), `round ${n} record written`)
const jf = existsSync(join(G, 'labdesk-journal.md')) ? readFileSync(join(G, 'labdesk-journal.md'), 'utf8') : ''
check(/설계 제약 어김/.test(jf) && /물리 검사 실패/.test(jf), 'journal names the limit and the gate')
await sleep(1500)
send({ type: 'goal', session: sid, text: '/goal 끝' })
await sleep(1500)

// --- Goal 2: no broken cases -> the gate only warns; the gain is kept with a warning ------------
const G2 = join(proj, 'sim2')
const C2 = proj + '-ctl2'
setup(G2)
mkdirSync(C2, { recursive: true })
writeFileSync(join(C2, 'steps.txt'), `w ${join(G2, 'x.txt')}|2 ;; w ${join(G2, 'unbalanced.txt')}|1 ;; ${J('x를 2로')}\n`)
m = mark()
send({ type: 'goal', session: sid, text: [
  `/goal 경고만 하는 검사 시험 [goal-fake:${C2}]`,
  '평가: node sim.js', `폴더: ${G2}`, '지표: score 최대', '잠금: check.js', '예산: 1회 30분', '검사: node check.js {case}',
].join('\n') })
const gate2 = await goalCard(sid, 'checks', m, () => true, 60000)
check(gate2?.event.body.state === 'warn' && (gate2?.event.body.lines || []).some((l) => /❌ 망가진 사례 0개/.test(l)), 'goal 2: gate warns only: ' + JSON.stringify(gate2?.event.body.lines))
const q1 = await goalCard(sid, 'round', m, (b) => b.round === 1, 90000)
const extra = JSON.stringify(q1?.event.body.journal?.extra || [])
check(q1?.event.body.verdict === 'keep' && /물리 검사 경고/.test(extra) && q1?.event.body.journal?.checkWarn === true, 'goal 2: kept with a check warning: ' + JSON.stringify([q1?.event.body.verdict, extra]))
send({ type: 'goal', session: sid, text: '/goal 끝' })
await sleep(800)

// --- Goal 3 (optional): the PyBaMM example tool of tools/sim/pybamm in the loop --------------
// Set PYBAMM_PY to a Python with pybamm installed.
const py = process.env.PYBAMM_PY
if (py) {
  const G3 = join(proj, 'pybamm')
  const C3 = proj + '-ctl3'
  const tool = join(import.meta.dirname, '..', '..', 'tools', 'sim', 'pybamm')
  mkdirSync(G3, { recursive: true })
  mkdirSync(C3, { recursive: true })
  for (const f of ['run_pybamm.py', 'check_pybamm.py']) writeFileSync(join(G3, f), readFileSync(join(tool, f)))
  writeFileSync(join(G3, 'params.json'), '{ "c_rate": 1.0, "h": 10.0 }')
  writeFileSync(join(C3, 'steps.txt'), `w ${join(G3, 'params.json')}|{ "c_rate": 0.5, "h": 10.0 } ;; ${J('방전율을 0.5C로')}\n`)
  m = mark()
  send({ type: 'goal', session: sid, text: [
    `/goal 1C 방전 에너지 최대 [goal-fake:${C3}]`,
    `평가: "${py}" run_pybamm.py`, `폴더: ${G3}`, '지표: energy_Wh 최대', '잠금: run_pybamm.py, check_pybamm.py', '예산: 1회 30분',
    '로그: pybamm_run.log', `버전: "${py}" -c "import pybamm; print('pybamm', pybamm.__version__)"`, 'KPI: T_max<=40 C, dV, capacity_Ah, calc_s',
    `검사: "${py}" check_pybamm.py {case}`, '망가진 사례: flip_current, double_heat, time_scale',
  ].join('\n') })
  const g3 = await goalCard(sid, 'checks', m, () => true, 120000)
  check(g3?.event.body.state === 'on', 'pybamm: gate on: ' + JSON.stringify(g3?.event.body.lines))
  const p1 = await goalCard(sid, 'round', m, (b) => b.round === 1, 180000)
  check(p1?.event.body.verdict === 'keep', 'pybamm: 0.5C gives more energy, kept: ' + JSON.stringify([p1?.event.body.verdict, p1?.event.body.value, p1?.event.body.journal?.kpis]))
  const pm = existsSync(join(G3, 'labdesk-runs', 'r1', 'manifest.json')) ? JSON.parse(readFileSync(join(G3, 'labdesk-runs', 'r1', 'manifest.json'), 'utf8')) : {}
  check(/^pybamm /.test(pm.solverVersion || '') && pm.candidates?.[0]?.checks?.length === 2, 'pybamm: run record with version and checks: ' + pm.solverVersion)
  send({ type: 'goal', session: sid, text: '/goal 끝' })
  await sleep(800)
}

console.log(fails.length ? 'FAILED ' + fails.length : 'ALL OK')
ws.close()
process.exit(fails.length ? 1 : 0)
