// Items 4-51/4-53: the wiki keeper's own model, harness and effort, independent of night readers.
// Reviewer-only. Use an empty, dedicated run-m4agy.sh fixture with LABDESK_NO_KEEPER=1.
// FAKE_PI_MODELS="anthropic/claude-haiku-5-5,anthropic/claude-sonnet-5-5,anthropic/claude-opus-5-5" \
// FAKE_AGY_TEMP_FREE=0 FAKE_AGY_FREE_DIR="$USERPROFILE/labdesk-agy-test-outside" \
// sh run-m4agy.sh m4-wikirole node --no-warnings tests/load/m4-wikirole.mjs
// Usage: node m4-wikirole.mjs <base> <token> <projDir> <outsideDir> <dataDir> <serverLog> <agyLog>
// The scratchpad launcher referenced by the task was absent when this test was written.
// Arguments follow m4-roster/m4-effort; this test creates its own wiki and inbox under projDir.
import { existsSync, mkdirSync, readFileSync, writeFileSync } from 'node:fs'
import { join } from 'node:path'

const [base, token, proj, , dataDir] = process.argv.slice(2)
const fails = []
const check = (ok, what) => { if (!ok) fails.push(what); console.log((ok ? 'ok   ' : 'FAIL ') + what) }
const sleep = (ms) => new Promise((r) => setTimeout(r, ms))
const tag = Date.now().toString(36) + '-' + Math.random().toString(36).slice(2, 8)
const wiki = join(proj, 'wikirole-' + tag), inbox = join(wiki, 'inbox')
const claude = 'anthropic/claude-opus-5-5', gemini = 'gemini-4-neon'
const settingsPath = join(dataDir, 'settings.json')
const saved = existsSync(settingsPath) ? JSON.parse(readFileSync(settingsPath, 'utf8')) : {}
const changedKeys = ['agent', 'agyModel', 'wikiKeeperModel', 'wikiKeeperEffort', 'wiki', 'projects']
const frames = [], ended = new Map()
let ws, original, changed = false
const send = (o) => ws.send(JSON.stringify(o))
const need = async (pred, ms = 30000, from = 0) => {
  const end = Date.now() + ms
  while (Date.now() < end) {
    const hit = frames.slice(from).find(pred)
    if (hit) return hit
    await sleep(50)
  }
  throw new Error('timeout: ' + pred.toString().slice(0, 180))
}
const last = () => [...frames].reverse().find((f) => f.type === 'sessions')
const setting = async (message, pred) => {
  const from = frames.length
  send(message)
  return need((f) => f.type === 'sessions' && pred(f), 30000, from)
}
const open = async (id) => {
  const from = frames.length
  send({ type: 'open', session: id })
  return need((f) => f.type === 'hello' && f.session?.id === id, 15000, from)
}
const wikiSetting = async (dir, box) => {
  const from = frames.length
  send({ type: 'set_wiki', dir, inbox: box })
  await need((f) => f.type === 'dream' && f.wiki?.dir === (dir || null), 30000, from)
}
const piPrompts = () => {
  const path = join(dataDir, 'pi', 'fake-pi-prompts.log')
  return existsSync(path) ? readFileSync(path, 'utf8').trim().split('\n').filter(Boolean).map((l) => JSON.parse(l)) : []
}
async function batch(label) {
  // Fakes leave the inbox alone; a manual batch lifts the no-progress pause each time.
  const from = frames.length
  send({ type: 'wiki_apply' })
  const reply = await need((f) => f.type === 'wiki_keeper' || f.type === 'error', 30000, from)
  if (reply.type === 'error') throw new Error(label + ': ' + reply.error)
  const id = reply.session, previous = ended.get(id) || 0, deadline = Date.now() + 60000
  while (Date.now() < deadline) {
    const hello = await open(id)
    const terminal = hello.events.filter((e) => ['turn_end', 'send_failed'].includes(e.kind) && e.seq > previous)
    if (!hello.busy && terminal.length) {
      ended.set(id, Math.max(...terminal.map((e) => e.seq)))
      check(hello.session.options.wikiKeeper === true, label + ': keeper=' + id)
      return hello
    }
    await sleep(100)
  }
  throw new Error(label + ': keeper did not finish within 60 seconds: ' + id)
}
async function retired(id, label) {
  const old = await open(id)
  check(old.session.title === '📚 위키 반영 (이전)' && old.session.options.wikiKeeper === false && old.session.options.wikiKeeperRetired === true,
    label + ': retired=' + JSON.stringify([old.session.title, old.session.options]))
}

try {
  ws = new WebSocket(base.replace(/^http/, 'ws') + '/ws', { headers: { cookie: `labdesk_token=${token}` } })
  ws.onmessage = (m) => frames.push(JSON.parse(m.data))
  await new Promise((resolve, reject) => {
    const timer = setTimeout(() => reject(new Error('websocket open timeout')), 10000)
    ws.onopen = () => { clearTimeout(timer); resolve() }
    ws.onerror = (e) => { clearTimeout(timer); reject(e) }
  })
  original = await need((f) => f.type === 'sessions')
  if (original.sessions?.length) throw new Error('m4-wikirole requires an empty, dedicated launcher fixture')
  if (!original.agyAvailable || !original.piAvailable) throw new Error('m4-wikirole requires fake agy and pi')
  changed = true
  // Read agy's list before model selection, as m4-roster does.
  await setting({ type: 'models', agy: true }, (f) => f.agyModels?.some((m) => m.value === gemini))
  await setting({ type: 'set_listen_model', model: gemini }, (f) => f.agentChoice === 'agy' && f.agyModel === gemini)
  await setting({ type: 'set_wiki_keeper_model', model: null }, (f) => f.wikiKeeperModel === null)
  await setting({ type: 'set_wiki_keeper_effort', effort: null }, (f) => f.wikiKeeperEffort === null)
  mkdirSync(inbox, { recursive: true })
  writeFileSync(join(wiki, 'index.md'), '# 위키 담당 시험 ' + tag + '\n')
  writeFileSync(join(wiki, 'WIKI_RULES.md'), '# 시험 규칙\n보고만 하고 파일은 바꾸지 마세요.\n')
  // Item 4-62 stage 2: the keeper needs the wiki's tools too.
  mkdirSync(join(wiki, 'tools'), { recursive: true }); for (const f of ['check_wiki.py', 'wiki_inbox.py']) writeFileSync(join(wiki, 'tools', f), '# fixture\n')
  writeFileSync(join(inbox, 'event-' + tag + '.md'), '# T3 시험 사건\n출처: 위키 담당 모델 시험\n')
  await wikiSetting(wiki, inbox)

  let current = await batch('default')
  check(current.session.agent === 'agy' && current.session.model === last().agyModel && !Object.hasOwn(current.session.options, 'effort'),
    'default uses keeper_agent/default_model_for, no effort override: ' + JSON.stringify(current.session))
  const defaultKeeper = current.session.id
  const readers = JSON.stringify(last().modelRoles)
  let f = await setting({ type: 'set_wiki_keeper_model', model: claude }, (f) => f.wikiKeeperModel === claude)
  check(f.agentChoice === 'agy' && f.wikiKeeperModel === claude, 'keeper pick leaves listener on agy; frame model=' + f.wikiKeeperModel)
  current = await batch('Claude')
  check(current.session.id !== defaultKeeper && current.session.agent === 'pi' && current.session.model === claude,
    'Claude runs on fresh pi keeper: ' + JSON.stringify([current.session.id, current.session.agent, current.session.model]))
  await retired(defaultKeeper, 'default → Claude')
  const claudeKeeper = current.session.id

  await setting({ type: 'set_wiki_keeper_effort', effort: 'low' }, (f) => f.wikiKeeperEffort === 'low')
  const promptsBefore = piPrompts().length
  current = await batch('effort only')
  const prompts = piPrompts().slice(promptsBefore).filter((p) => p.prompt?.includes('[labdesk 위키 반영]'))
  check(current.session.id !== claudeKeeper && current.session.options.effort === 'low' && prompts.length > 0 && prompts.every((p) => p.thinking === 'low' && p.model === claude),
    'effort-only pick reaches new options and fake pi: ' + JSON.stringify([current.session.options, prompts.map((p) => [p.model, p.thinking])]))
  await retired(claudeKeeper, 'effort change')
  const lowKeeper = current.session.id

  await setting({ type: 'set_wiki_keeper_model', model: gemini }, (f) => f.wikiKeeperModel === gemini)
  current = await batch('Gemini low')
  check(current.session.id !== lowKeeper && current.session.agent === 'agy' && current.session.model === gemini && current.session.options.effort === 'low',
    'Gemini runs on fresh agy with effort low: ' + JSON.stringify(current.session))
  check(current.events.some((e) => e.kind === 'assistant' && /agy-fake\[model=gemini-4-neon thought=low/.test(e.body?.text || '')),
    'fake agy saw Gemini low: ' + current.events.filter((e) => e.kind === 'assistant').map((e) => e.body?.text).join(' ').slice(0, 180))
  await retired(lowKeeper, 'Claude → Gemini')

  let from = frames.length
  send({ type: 'set_wiki_keeper_effort', effort: 'invalid-' + tag })
  const refused = await need((f) => f.type === 'error', 15000, from)
  check(/알 수 없는 생각 수준/.test(refused.error) && last().wikiKeeperEffort === 'low', 'invalid effort refused, saved low remains: ' + refused.error)
  const geminiKeeper = current.session.id
  await setting({ type: 'set_wiki_keeper_model', model: 'auto' }, (f) => f.wikiKeeperModel === null)
  f = await setting({ type: 'set_wiki_keeper_effort', effort: '' }, (f) => f.wikiKeeperEffort === null)
  check(f.wikiKeeperModel === null && f.wikiKeeperEffort === null, 'cleared frame picks=' + JSON.stringify([f.wikiKeeperModel, f.wikiKeeperEffort]))
  current = await batch('cleared defaults')
  check(current.session.id !== geminiKeeper && current.session.agent === 'agy' && current.session.model === f.agyModel && !Object.hasOwn(current.session.options, 'effort'),
    'clear restores default harness/model and removes effort override: ' + JSON.stringify(current.session))
  await retired(geminiKeeper, 'clear effort')
  check(JSON.stringify(last().modelRoles) === readers, 'night-reader model roles unchanged: ' + JSON.stringify(last().modelRoles))

  // A stored model is a real request even if the harness no longer lists it.
  const missing = 'anthropic/claude-missing-' + tag
  await setting({ type: 'set_wiki_keeper_model', model: missing }, (f) => f.wikiKeeperModel === missing)
  const beforeRefused = piPrompts().length
  current = await batch('refused model')
  check(current.session.model === missing && current.events.some((e) => e.kind === 'system' && /모델이 없어 멈췄습니다/.test(e.body?.text || '')) && piPrompts().length === beforeRefused,
    'refused pi model stops without fallback/prompt: ' + JSON.stringify([current.session.model, piPrompts().length - beforeRefused]))
  check(current.events.some((e) => e.kind === 'system' && /자동 위키 반영을 멈췄습니다/.test(e.body?.text || '')), 'refused model pauses wiki batches')
  console.log('SKIP Gemini without agy: this launcher provides agy for all sessions; no runtime removal API')
} catch (e) {
  check(false, String(e?.stack || e))
} finally {
  if (changed && ws?.readyState === WebSocket.OPEN) {
    try {
      await setting({ type: 'set_wiki_keeper_model', model: original.wikiKeeperModel || null }, (f) => (f.wikiKeeperModel || null) === (original.wikiKeeperModel || null))
      await setting({ type: 'set_wiki_keeper_effort', effort: original.wikiKeeperEffort || null }, (f) => (f.wikiKeeperEffort || null) === (original.wikiKeeperEffort || null))
      await wikiSetting(saved.wiki?.dir || '', saved.wiki?.inbox || '')
      await setting({ type: 'set_agent', agent: original.agentChoice || 'default' }, (f) => f.agentChoice === (original.agentChoice || 'default'))
    } catch (e) { check(false, 'cleanup: ' + String(e?.stack || e)) }
  }
  ws?.close()
  if (changed) {
    // As in m4-effort: restore absent keys too, for the disposable server the launcher stops.
    const settings = JSON.parse(readFileSync(settingsPath, 'utf8'))
    for (const key of changedKeys) {
      if (Object.hasOwn(saved, key)) settings[key] = saved[key]
      else delete settings[key]
    }
    writeFileSync(settingsPath, JSON.stringify(settings))
    const restored = JSON.parse(readFileSync(settingsPath, 'utf8'))
    check(changedKeys.every((key) => JSON.stringify(restored[key]) === JSON.stringify(saved[key])), 'restored settings: ' + changedKeys.join(','))
  }
}
console.log(fails.length ? 'FAILED ' + fails.length : 'ALL OK')
process.exitCode = fails.length ? 1 : 0
