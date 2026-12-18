// Item 4-56: a debate on a finished pi answer, with a read-only agy Gemini participant.
// Run: node tests/load/run-debate.mjs m4-debate
// The early stop and failed models use fake-only markers in their own questions.
// Usage: node m4-debate.mjs <base> <token> <projDir> <outsideDir> <dataDir> <serverLog> <agyLog>
import { readFileSync } from 'node:fs'
import { join } from 'node:path'

const [base, token, proj, , dataDir] = process.argv.slice(2)
const model = 'anthropic/claude-sonnet-5-5'
const opus = 'anthropic/claude-opus-5-5'
const sol = 'openai-codex/gpt-6.2-sol'
const gemini = 'gemini-4-neon'
const models = [opus, sol, gemini]
const tag = Date.now().toString(36)
const fails = []
const check = (ok, what) => { if (!ok) fails.push(what); console.log((ok ? 'ok   ' : 'FAIL ') + what) }
const sleep = (ms) => new Promise((r) => setTimeout(r, ms))
const frames = []
let ws
const connect = () => new Promise((resolve, reject) => {
  ws = new WebSocket(base.replace(/^http/, 'ws') + '/ws', { headers: { cookie: `labdesk_token=${token}` } })
  const timer = setTimeout(() => reject(new Error('websocket open timeout')), 10000)
  ws.onopen = () => { clearTimeout(timer); resolve() }
  ws.onerror = (e) => { clearTimeout(timer); reject(e) }
  ws.onmessage = (m) => frames.push(JSON.parse(m.data))
})
const restart = () => new Promise((resolve, reject) => {
  if (!process.send) return reject(new Error('use tests/load/run-debate.mjs for the restart case'))
  process.once('message', (error) => error ? reject(new Error(error)) : resolve())
  process.send('restart')
})
const send = (o) => ws.send(JSON.stringify(o))
const need = async (pred, ms = 15000, from = 0) => {
  const end = Date.now() + ms
  while (Date.now() < end) {
    const hit = frames.slice(from).find(pred)
    if (hit) return hit
    await sleep(25)
  }
  throw new Error('timeout: ' + pred.toString().slice(0, 160))
}
let session
const event = (kind) => (f) => f.type === 'event' && f.session === session && f.event.kind === kind
const status = (running) => (f) => f.type === 'debate_status' && f.session === session && f.running === running
const debateTurn = (f) => f.type === 'debate_turn' && f.session === session
const error = (f) => f.type === 'error' && f.session === session
const hello = () => {
  const from = frames.length
  send({ type: 'open', session })
  return need((f) => f.type === 'hello' && f.session.id === session, 15000, from)
}
const ask = async (name, text) => {
  const client_id = `c-debate-${tag}-${name}`
  const from = frames.length
  send({ type: 'send', session, client_id, text })
  const end = await need((f) => event('turn_end')(f) && f.event.body.clientId === client_id, 60000, from)
  await need((f) => f.type === 'status' && f.session === session && !f.busy, 15000, frames.indexOf(end) + 1)
  const events = frames.slice(from, frames.indexOf(end)).filter((f) => f.type === 'event' && f.session === session).map((f) => f.event)
  const answer = events.findLast((e) => e.kind === 'assistant')
  if (!answer) throw new Error('no assistant event for ' + name)
  return { answer, tool: events.find((e) => e.kind === 'tool_call') }
}
const headings = (text) => ['맞는 점', '틀린 점', '고친 답'].every((h) => text?.split('\n').includes('## ' + h))
const piPrompts = () => readFileSync(join(dataDir, 'pi', 'fake-pi-prompts.log'), 'utf8').trim().split('\n').map((line) => JSON.parse(line))
const judgeAttempts = (marker) => piPrompts().filter((p) => p.prompt.startsWith('[labdesk 토론 심판]') && p.prompt.includes(marker)).length
const debate = async (fields, expectedTurns) => {
  const from = frames.length
  send({ type: 'debate', session, ...fields })
  const start = await need((f) => status(true)(f) || error(f), 15000, from)
  if (error(start)) throw new Error(start.error)
  const done = await need(status(false), 90000, from)
  const seen = frames.slice(from, frames.indexOf(done) + 1)
  const result = seen.filter(event('debate'))
  check(result.length === 1, 'one debate event: ' + result.length)
  const body = result[0]?.event.body
  if (!body) throw new Error('no conclusion: ' + JSON.stringify(seen.filter(event('system')).map((f) => f.event.body)))
  const rounds = seen.filter(debateTurn)
  check(start.of === body.turnsAsked && start.answerSeq === body.answerSeq && start.turn === 0
    && done.of === body.turnsAsked && done.turn === expectedTurns && rounds.length === expectedTurns
    && rounds.every((f, i) => f.turn === i + 1 && f.answerSeq === body.answerSeq && f.of === body.turnsAsked
      && seen.indexOf(f) < seen.indexOf(result[0]) && JSON.stringify(f.statements) === JSON.stringify(body.turns[i])),
  'completed turns arrive once with all statements before the saved event: ' + JSON.stringify(rounds.map((f) => [f.turn, f.statements.length])))
  check(body.turnsUsed === expectedTurns && body.turns.length === expectedTurns && headings(body.conclusion),
    'turns and three conclusion headings: ' + JSON.stringify([body.turnsUsed, body.turns.length, body.conclusion]))
  return body
}

try {
  await connect()
  await need((f) => f.type === 'sessions')
  let from = frames.length
  send({ type: 'models', agy: true })
  await need((f) => f.type === 'sessions' && f.agyModels?.some((m) => m.value === gemini), 30000, from)
  from = frames.length
  send({ type: 'set_agent', agent: 'pi' })
  await need((f) => f.type === 'sessions' && f.agentChoice === 'pi', 15000, from)
  from = frames.length
  send({ type: 'models' })
  await need((f) => f.type === 'models' && [model, opus, sol].every((id) => f.options?.some((m) => m.value === id)), 30000, from)
  from = frames.length
  send({ type: 'set_listen_model', model })
  await need((f) => f.type === 'sessions' && f.listenModel === model, 15000, from)
  from = frames.length
  send({ type: 'new_session', path: proj, title: '토론 시험 ' + tag })
  session = (await need((f) => f.type === 'created', 15000, from)).session
  const initial = await hello()
  check(initial.debating === false && initial.session.model === model, 'idle Claude session: ' + JSON.stringify([initial.debating, initial.session.model]))

  const original = await ask('original', `첫 질문 ${tag} [pi-bash echo debate-tool-${tag}]`)
  const early = await ask('early', '일찍 끝내기 [fake-debate-agree-at:2]')
  const drop = await ask('drop', `참여자 실패 [fake-debate-fail-models:${gemini}]`)
  const judgeFail = await ask('judge', '심판 실패 ' + tag + ' [fake-debate-judge-fail]')
  const onceMarker = `[fake-debate-judge-once:${tag}]`
  const judgeOnce = await ask('judge-once', '심판 한 번 실패 ' + onceMarker)
  const shortageMarker = `[fake-debate-shortage-once:${tag}]`
  const shortage = await ask('shortage', '참여자 한 번 실패 ' + shortageMarker)
  const interrupted = await ask('interrupted', '재시작 시험 [fake-debate-slow-turn-2]')
  from = frames.length
  send({ type: 'set_options', session, options: { autoReview: true, autoFix: true } })
  await need((f) => f.type === 'options' && f.session === session && f.options?.autoReview, 15000, from)
  from = frames.length
  const latest = await ask('latest', '마지막 질문 ' + tag)
  await need((f) => f.type === 'review_status' && f.session === session && !f.running, 90000, from)
  const beforeDebates = frames.length

  if (!original.tool) throw new Error('no tool call in original answer')
  const normal = await debate({ seq: original.tool.seq }, 4)
  check(normal.answerSeq === original.answer.seq && normal.turnsAsked === 4 && normal.stoppedEarly === false,
    'tool seq resolves to the original answer with the default 4 turns: ' + JSON.stringify([normal.answerSeq, original.answer.seq, normal.turnsAsked, normal.stoppedEarly]))
  check(normal.participants.map((p) => p.model).join(',') === models.join(',') && normal.dropped.length === 0
    && normal.turns.every((turn, i) => turn.map((p) => p.model).join(',') === models.join(',')
      && turn.every((p) => p.text.includes(p.model + ' 토론 ' + (i + 1) + '턴'))),
  '4 turns with Claude, GPT and Gemini: ' + JSON.stringify(normal.turns.map((turn) => turn.map((p) => p.model))))
  check(normal.judge === sol, 'other-company judge: ' + normal.judge)

  const logs = piPrompts()
  const originalPrompts = logs.filter((p) => p.prompt.includes('[labdesk 토론]') && p.prompt.includes('첫 질문 ' + tag))
  check(originalPrompts.length === 8 && originalPrompts.every((p) => p.prompt.includes('## 도구 결과')
    && p.prompt.includes('debate-tool-' + tag) && p.prompt.includes('## 에이전트') && !p.prompt.includes('마지막 질문 ' + tag)),
  'whole selected turn in pi prompts: ' + originalPrompts.length)
  const third = originalPrompts.find((p) => p.model === sol && p.prompt.includes('턴: 3/4'))?.prompt.split('</transcript>')[1] || ''
  check(third.includes('## 내 이전 의견') && third.includes('## 의견 A') && third.includes('## 의견 C')
    && !third.includes('## 의견 B') && !models.some((id) => third.includes(id))
    && (third.match(/토론 2턴/g) || []).length === 3 && !third.includes('토론 1턴'),
  'only the prior turn with anonymous peers and a separate own statement: ' + JSON.stringify(third.trim()))
  const judgeHistory = logs.find((p) => p.prompt.includes('[labdesk 토론 심판]') && p.prompt.includes('첫 질문 ' + tag))
    ?.prompt.split('</transcript>')[1] || ''
  check((judgeHistory.match(/^## 의견 [ABC]$/gm) || []).length === 12
    && [1, 2, 3, 4].every((turn) => judgeHistory.includes('\n턴 ' + turn + '\n'))
    && !models.some((id) => judgeHistory.includes(id)),
  'judge gets four anonymous turns: ' + JSON.stringify(judgeHistory.match(/^턴 \d$/gm)))

  const agreed = await debate({ seq: early.answer.seq }, 2)
  const agreement = agreed.turns.at(-1).map((p) => p.text.trimEnd().split('\n').at(-1))
  check(agreed.turnsAsked === 4 && agreed.stoppedEarly === true && agreement.includes('더 반대할 점 없음.')
    && agreement.every((line) => /^더 반대할 점 없음\.?$/.test(line)),
  'all participants agree at turn 2, including a final period: ' + JSON.stringify([agreed.turnsUsed, agreement]))
  for (const [asked, count] of [[0, 1], [7, 6]]) {
    const clamped = await debate({ turns: asked }, count)
    check(clamped.answerSeq === latest.answer.seq && clamped.turnsAsked === count && !clamped.stoppedEarly,
      `clamp ${asked} and use latest answer: ` + JSON.stringify([clamped.turnsAsked, clamped.answerSeq, latest.answer.seq]))
  }
  const dropped = await debate({ seq: drop.answer.seq }, 4)
  check(dropped.dropped.length === 1 && dropped.dropped[0].label === 'C' && dropped.dropped[0].model === gemini
    && dropped.dropped[0].error && dropped.turns.every((turn) => turn.map((p) => p.model).join(',') === [opus, sol].join(',')),
  'Gemini failure leaves Claude and GPT: ' + JSON.stringify(dropped.dropped))

  const recovered = await debate({ seq: judgeOnce.answer.seq, turns: 1 }, 1)
  const recoveredAttempts = judgeAttempts(onceMarker)
  check(!recovered.judgeError && recoveredAttempts === 2,
    'the judge succeeds on its one retry: ' + JSON.stringify([recovered.judgeError, recoveredAttempts]))
  const restoredSpeakers = await debate({ seq: shortage.answer.seq, turns: 1 }, 1)
  const shortageAttempts = piPrompts().filter((p) => p.prompt.startsWith('[labdesk 토론]') && p.prompt.includes(shortageMarker)).length
  check(restoredSpeakers.turns[0].map((p) => p.model).join(',') === models.join(',') && shortageAttempts === 4,
    'a turn-1 shortage retries all the original participants: ' + JSON.stringify([restoredSpeakers.turns[0].map((p) => p.model), shortageAttempts]))

  // Item 3-3: the menu offers a model pool; picks with efforts replace the automatic choice, a gone model is skipped.
  const pool = frames.filter((f) => f.type === 'sessions').at(-1)?.debateModels || []
  check(models.every((m) => pool.includes(m)), 'debate menu pool: ' + JSON.stringify(pool))
  const logged = piPrompts().length
  const picked = await debate({ seq: latest.answer.seq, turns: 1,
    participants: [{ model: sol, effort: 'max' }, { model: 'gone/model' }, { model: opus, effort: 'low' }],
    judge: { model: opus, effort: 'medium' } }, 1)
  const pickedLog = piPrompts().slice(logged)
  const turnLog = pickedLog.filter((p) => p.prompt.startsWith('[labdesk 토론]'))
  const judgeLog = pickedLog.filter((p) => p.prompt.startsWith('[labdesk 토론 심판]'))
  check(JSON.stringify(picked.participants.map((p) => [p.label, p.model, p.effort])) === JSON.stringify([['A', sol, 'max'], ['B', opus, 'low']])
    && picked.judge === opus && picked.judgeEffort === 'medium' && picked.turns[0].map((p) => p.model).join(',') === [sol, opus].join(','),
  'picked participants, efforts and judge: ' + JSON.stringify([picked.participants, picked.judge, picked.judgeEffort]))
  check(turnLog.length === 2 && turnLog.some((p) => p.model === sol && p.thinking === 'xhigh') && turnLog.some((p) => p.model === opus && p.thinking === 'low')
    && judgeLog.length === 1 && judgeLog[0].model === opus && judgeLog[0].thinking === 'medium',
  'picked efforts reach the helpers: ' + JSON.stringify(pickedLog.map((p) => [p.prompt.slice(0, 14), p.model, p.thinking])))
  const fallback = await debate({ seq: latest.answer.seq, turns: 1, participants: [{ model: sol }, { model: 'gone/model' }] }, 1)
  check(fallback.participants.map((p) => p.model).join(',') === models.join(',') && !fallback.judgeEffort,
    'one valid pick falls back to the automatic participants: ' + JSON.stringify(fallback.participants))

  from = frames.length
  send({ type: 'debate', session, seq: judgeFail.answer.seq, turns: 1 })
  const failed = await need(status(false), 90000, from)
  const judgeFrames = frames.slice(from, frames.indexOf(failed) + 1)
  const judged = judgeFrames.find(event('debate'))?.event.body
  const note = judgeFrames.find((f) => event('system')(f) && f.event.body.text.startsWith('토론하지 못했습니다: '))
  const failedAttempts = judgeAttempts('심판 실패 ' + tag)
  check(judged?.conclusion === null && judged.turnsUsed === 1 && judged.turns[0].length === 3
    && judgeFrames.filter(event('debate')).length === 1 && failedAttempts === 2
    && judged.judgeError?.includes('429') && note?.event.body.text === '토론하지 못했습니다: ' + judged.judgeError,
  'two judge failures keep the first turn and show the reason: ' + JSON.stringify([failedAttempts, judged?.turnsUsed, judged?.judgeError]))

  from = frames.length
  send({ type: 'debate', session, seq: Number.MAX_SAFE_INTEGER })
  const missing = await need(error, 15000, from)
  check(/답변/.test(missing.error), 'missing answer declined: ' + missing.error)

  const stopFrom = frames.length
  send({ type: 'debate', session, turns: 6 })
  await need(status(true), 15000, stopFrom)
  send({ type: 'debate', session, turns: 1 })
  const duplicate = await need(error, 15000, stopFrom)
  check(/이미 토론/.test(duplicate.error), 'second debate declined: ' + duplicate.error)
  const first = await need((f) => debateTurn(f) && f.turn === 1, 90000, stopFrom)
  const open = await hello()
  check(open.debating === true && open.debateOf === 6 && open.debateAnswerSeq === latest.answer.seq
    && open.debateTurn === open.debateTurns?.length && JSON.stringify(open.debateTurns?.[0]) === JSON.stringify(first.statements),
  'open session restores the answer and completed turns: ' + JSON.stringify([open.debateAnswerSeq, open.debateTurn, open.debateTurns?.length]))
  send({ type: 'stop_debate', session })
  const stopped = await need(status(false), 15000, stopFrom)
  const closed = await hello()
  const afterStop = frames.slice(stopFrom, frames.indexOf(stopped) + 1)
  const expected = [...(open.debateTurns || [])]
  for (const f of afterStop.filter(debateTurn)) expected[f.turn - 1] = f.statements
  const saved = afterStop.filter(event('debate')).map((f) => f.event)
  const partial = saved[0]?.body
  check(!closed.debating && saved.length === 1 && partial?.answerSeq === latest.answer.seq
    && partial.stopped === true && partial.conclusion === null && partial.turnsUsed === stopped.turn
    && partial.turnsUsed > 0 && JSON.stringify(partial.turns) === JSON.stringify(expected)
    && closed.events.some((e) => e.kind === 'debate' && e.seq === saved[0].seq && e.body.stopped),
  'stop keeps the published turns as a saved debate: ' + JSON.stringify([stopped.turn, saved.length, partial?.stopped, partial?.conclusion]))

  from = frames.length
  send({ type: 'resume_debate', session, seq: saved[0].seq })
  const resumedStart = await need(status(true), 15000, from)
  check(resumedStart.turn === partial.turnsUsed && JSON.stringify(resumedStart.turns) === JSON.stringify(partial.turns),
    'resuming starts with the saved turns in the live frame: ' + JSON.stringify([resumedStart.turn, resumedStart.turns?.length]))
  const runningFrom = frames.length
  send({ type: 'resume_debate', session, seq: saved[0].seq })
  const runningError = await need(error, 15000, runningFrom)
  check(/이미 토론/.test(runningError.error), 'resume refused while a debate runs: ' + runningError.error)
  const resumedDone = await need(status(false), 90000, from)
  const resumedFrames = frames.slice(from, frames.indexOf(resumedDone) + 1)
  const resumed = resumedFrames.find(event('debate'))?.event
  check(resumed?.body.resumes === saved[0].seq && headings(resumed.body.conclusion)
    && JSON.stringify(resumed.body.turns.slice(0, partial.turnsUsed)) === JSON.stringify(partial.turns)
    && resumedFrames.filter(debateTurn).every((f) => f.turn > partial.turnsUsed),
  'button resume keeps saved statements and concludes once: ' + JSON.stringify([resumed?.body.resumes, resumed?.body.turnsUsed]))
  for (const [label, seq] of [['concluded', resumed.seq], ['unknown', Number.MAX_SAFE_INTEGER], ['superseded', saved[0].seq]]) {
    const refusalFrom = frames.length
    send({ type: 'resume_debate', session, seq })
    const refusal = await need(error, 15000, refusalFrom)
    check(/기록/.test(refusal.error), label + ' resume declined: ' + refusal.error)
  }

  from = frames.length
  send({ type: 'debate', session, turns: 6 })
  send({ type: 'stop_debate', session })
  const stoppedBeforeTurn = await need(status(false), 15000, from)
  const immediate = frames.slice(from, frames.indexOf(stoppedBeforeTurn) + 1)
  check(stoppedBeforeTurn.turn === 0 && immediate.some(status(true)) && !immediate.some(debateTurn) && !immediate.some(event('debate')),
    'stop before turn 1 saves nothing: ' + JSON.stringify([stoppedBeforeTurn.turn, immediate.filter(event('debate')).length]))
  const sideEffects = frames.slice(beforeDebates).filter((f) => f.session === session && (
    f.type === 'review_status' || (f.type === 'status' && f.busy)
    || ['user', 'assistant', 'turn_end', 'review'].some((kind) => event(kind)(f))))
  check(!sideEffects.length, 'debates started no agent turn or review: ' + sideEffects.length)

  from = frames.length
  send({ type: 'debate', session, seq: interrupted.answer.seq, turns: 2 })
  const beforeCrash = await need((f) => debateTurn(f) && f.turn === 1, 90000, from)
  await restart()
  ws.close()
  from = frames.length
  await connect()
  const afterRestart = await hello()
  const durable = afterRestart.events.find((e) => e.kind === 'debate' && e.body.answerSeq === interrupted.answer.seq)
  const afterCrash = durable || (await need(event('debate'), 90000, from)).event
  check((afterRestart.debating || !!durable) && afterCrash.body.answerSeq === interrupted.answer.seq
    && headings(afterCrash.body.conclusion) && afterCrash.body.turnsUsed === 2
    && JSON.stringify(afterCrash.body.turns[0]) === JSON.stringify(beforeCrash.statements),
  'startup resumes after the saved first turn and concludes: ' + JSON.stringify([afterRestart.debating, afterCrash.body.turnsUsed]))
  const firstAttempts = piPrompts().filter((p) => p.prompt.startsWith('[labdesk 토론]')
    && p.prompt.includes('[fake-debate-slow-turn-2]') && p.prompt.includes('턴: 1/2')).length
  check(firstAttempts === 2, 'startup did not ask either pi participant to redo turn 1: ' + firstAttempts)
} catch (e) {
  check(false, String(e?.stack || e))
} finally {
  if (ws?.readyState === WebSocket.OPEN) {
    if (session) send({ type: 'stop_debate', session })
    send({ type: 'set_agent', agent: 'default' })
    ws.close()
  }
}
console.log(fails.length ? 'FAILED ' + fails.length : 'ALL OK')
process.exitCode = fails.length ? 1 : 0
