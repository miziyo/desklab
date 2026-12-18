// Reviewer-only: bash tests/load/run-ctxlimit.sh [port]. Do not use the installed app.
// Env: FAKE_ACP_USED_STEP=1000 FAKE_ACP_COMPACT_USED=60000,
// FAKE_ACP_CHUNKS=2 FAKE_ACP_CHUNK_MS=5 FAKE_ACP_MODELS=fake/a,fake/b.
// Usage: node tests/load/m4-ctxlimit.mjs <baseUrl> <token> <projectDir>
// Page functions and their Enter/blur bindings run in a small DOM stub, without dependencies.
import { createContext, runInContext } from 'node:vm'
const KO_TX = { tx: (s, ...v) => (Array.isArray(s) ? s.reduce((a, x, i) => a + String(v[i - 1]) + x) : s), sx: (t) => t } // the page's Korean text helpers (PR 11)

const [base, token, project] = process.argv.slice(2)
const failures = []
const check = (ok, what) => { if (!ok) failures.push(what); console.log((ok ? 'ok   ' : 'FAIL ') + what) }
const sleep = (ms) => new Promise((r) => setTimeout(r, ms))
const errorText = '컨텍스트 크기는 20k에서 2M 사이로 쓰세요'
const page = await (await fetch(base, { headers: { cookie: `labdesk_token=${token}` } })).text()
const elements = {}
for (const id of ['ctxLimitSel', 'projLimitSel', 'ctxLimitHint', 'projLimitHint', 'approvalSel', 'approvalHint', 'ctxExtWarn']) {
  const tag = page.match(new RegExp(`<([a-z]+)[^>]*\\bid="${id}"[^>]*>`))
  elements[id] = { value: '', dataset: {}, textContent: '', attributes: {}, tagName: tag?.[1], setAttribute(k, v) { this.attributes[k] = v } }
  if (id.endsWith('Hint')) elements[id].textContent = page.slice(tag.index + tag[0].length).split('</span>')[0]
}
const sent = []
const document = { activeElement: null }
const ctx = createContext({ ...KO_TX, $: (id) => elements[id], document, send: (v) => sent.push(v), project, showUsage() {}, showMeta() {} })
runInContext(`let projectSettings = {}, sessionOptions = {}, current = 'page-session', currentCwd = project, lastUsage = null, extendedOn = false;
  const APPROVAL_HINTS = { ask: '승인 안내' };`, ctx)
const start = page.indexOf('function fmtTokens(')
runInContext(page.slice(start, page.indexOf('let models =', start)), ctx)
for (const line of page.split('\n').filter((s) => /^bindContextLimit\('(ctx|proj)LimitSel'/.test(s))) runInContext(line, ctx)
runInContext('showProjectSettings()', ctx)
for (const [text, expected] of [
  ['40k', 40000], ['40K', 40000], ['1.2m', 1200000], ['1.2M', 1200000], ['250k', 250000],
  ['64000', 64000], ['64,000', 64000], [' 64 , 000 ', 64000], [' 1.2 M ', 1200000],
  ['20k', 20000], ['2M', 2000000], ['20.001k', 20001], ['1.000001M', 1000001], ['', null], ['  ', null],
]) {
  const parsed = ctx.parseContextLimit(text)
  check(parsed === expected, `page parses ${JSON.stringify(text)}: ${parsed}`)
}
for (const text of ['5k', '19,999', '2.000001M', '-40k', 'abc', '40kk', '64,00', '20.0001k', 'Infinity', '2e5']) {
  const parsed = ctx.parseContextLimit(text)
  check(parsed === undefined, `page rejects ${JSON.stringify(text)}: ${parsed}`)
}
for (const id of ['ctxLimitSel', 'projLimitSel']) {
  const input = elements[id], hint = elements[id === 'ctxLimitSel' ? 'ctxLimitHint' : 'projLimitHint']
  const normalHint = hint.textContent
  check(input.tagName === 'input' && !!input.onblur && !!input.onkeydown, `${id} text input with Enter/blur handlers: ${input.tagName}`)
  for (const [text, tokens, expected, via] of [['40k', 40000, '40k', 'Enter'], ['1.2M', 1200000, '1.2M', 'blur'], ['20.001k', 20001, '20.001k', 'Enter']]) {
    const n = sent.length
    input.value = text
    if (via === 'Enter') input.onkeydown({ key: 'Enter', preventDefault() {} })
    else input.onblur()
    const frame = sent.at(-1)
    const actual = frame?.options?.contextLimit ?? frame?.settings?.contextLimit
    check(sent.length === n + 1 && actual === tokens && input.value === expected, `${id} ${via} ${text}: sent=${actual}, displayed=${input.value}`)
    input.onblur()
    check(sent.length === n + 1, `${id} repeated blur sends once: ${sent.length - n}`)
  }
  for (const text of ['5k', 'bad']) {
    const n = sent.length
    input.value = text
    input.onblur()
    check(sent.length === n && hint.textContent === errorText && input.attributes['aria-invalid'] === 'true', `${id} invalid ${text}: sent=${sent.length - n}, hint=${hint.textContent}`)
  }
  input.value = ' '
  input.onblur()
  const frame = sent.at(-1)
  check((frame.options || frame.settings).contextLimit === null && input.value === '' && hint.textContent === normalHint, `${id} clear: ${JSON.stringify(frame)}, hint restored=${hint.textContent === normalHint}`)
}
runInContext('projectSettings = { contextLimit: 1200000 }; sessionOptions = { contextLimit: 40000 }; showProjectSettings()', ctx)
check(elements.ctxLimitSel.value === '40k' && elements.projLimitSel.value === '1.2M', `page stored sizes: ${elements.ctxLimitSel.value} / ${elements.projLimitSel.value}`)
runInContext('sessionOptions = {}; showProjectSettings()', ctx)
check(elements.ctxLimitSel.value === '' && elements.ctxLimitSel.placeholder === '프로젝트 설정 따름 (1.2M)' && elements.projLimitSel.placeholder === '기본 (1M)', `page inheritance placeholders: ${elements.ctxLimitSel.placeholder} / ${elements.projLimitSel.placeholder}`)
document.activeElement = elements.ctxLimitSel
elements.ctxLimitSel.value = '250'
runInContext('showProjectSettings()', ctx)
check(elements.ctxLimitSel.value === '250', `page keeps focused draft: ${elements.ctxLimitSel.value}`)

const frames = []
const ws = new WebSocket(base.replace(/^http/, 'ws') + '/ws', { headers: { cookie: `labdesk_token=${token}` } })
ws.onmessage = (m) => frames.push(JSON.parse(m.data))
await new Promise((res, rej) => { ws.onopen = res; ws.onerror = rej })
const send = (o) => ws.send(JSON.stringify(o))
const until = async (from, pred, ms = 20000) => {
  const end = Date.now() + ms
  while (Date.now() < end) { const f = frames.slice(from).find(pred); if (f) return f; await sleep(20) }
  throw new Error('timeout: ' + pred.toString())
}
const open = async (s) => { const m = frames.length; send({ type: 'open', session: s }); return until(m, (f) => f.type === 'hello' && f.session.id === s) }
const options = async (s, value) => {
  const m = frames.length
  send({ type: 'set_options', session: s, options: { contextLimit: value } })
  return until(m, (f) => f.type === 'options' && f.session === s)
}
const projectLimit = async (s, value) => {
  const m = frames.length
  send({ type: 'set_project_settings', path: project, settings: { contextLimit: value } })
  return until(m, (f) => f.type === 'project_settings' && f.session === s)
}
const compactEvent = (f) => f.type === 'event' && f.event.kind === 'system' && f.event.body.source === 'control' && f.event.body.text.startsWith('/compact')
const floorEvent = (f) => f.type === 'event' && f.event.kind === 'system' && f.event.body.text.startsWith('압축한 뒤에도')
const idle = (s, from) => until(from, (f) => f.type === 'status' && f.session === s && !f.busy)
const turn = async (s, id) => {
  const m = frames.length
  send({ type: 'send', session: s, client_id: id, text: id })
  const ended = await until(m, (f) => f.type === 'event' && f.event.kind === 'turn_end' && f.event.body.clientId === id)
  await idle(s, frames.indexOf(ended))
  return m
}
try {
  let m = frames.length
  send({ type: 'new_session', project: 0 })
  const s = (await until(m, (f) => f.type === 'created')).session
  await open(s)
  let f = await options(s, 40000)
  check(f.options.contextLimit === 40000, `set_options accepts 40k: ${f.options.contextLimit}`)
  for (const value of [5000, 2000001, 40000.5, '40k']) {
    m = frames.length
    send({ type: 'set_options', session: s, options: { contextLimit: value } })
    const err = await until(m, (f) => f.type === 'error')
    const h = await open(s)
    check(err.session === s && err.error === errorText && h.session.options.contextLimit === 40000, `set_options refuses ${value}: ${err.error}, kept=${h.session.options.contextLimit}`)
  }
  f = await projectLimit(s, 1200000)
  check(f.settings.contextLimit === 1200000, `project accepts 1.2M: ${f.settings.contextLimit}`)
  m = frames.length
  send({ type: 'set_project_settings', path: project, settings: { contextLimit: 5000, approval: 'deny' } })
  const err = await until(m, (f) => f.type === 'error')
  let h = await open(s)
  check(err.error === errorText && h.session.projectSettings.contextLimit === 1200000 && h.session.projectSettings.approval !== 'deny', `project refuses 5k without partial updates: ${err.error}, settings=${JSON.stringify(h.session.projectSettings)}`)
  f = await options(s, null)
  check(!('contextLimit' in f.options), `session null clears: ${JSON.stringify(f.options)}`)
  f = await projectLimit(s, null)
  check(!('contextLimit' in f.settings), `project null clears: ${JSON.stringify(f.settings)}`)

  // Seed usage without a warning, then a message triggers auto-compaction at the small limit.
  await options(s, 100000)
  m = frames.length
  send({ type: 'compact', session: s })
  const seed = await until(m, compactEvent)
  await idle(s, frames.indexOf(seed))
  await options(s, 40000)
  m = await turn(s, 'floor-first-auto-compact')
  const floor = await until(m, floorEvent)
  await idle(s, frames.indexOf(floor))
  const expected = '압축한 뒤에도 60k라서 정한 크기(40k)보다 작게 줄일 수 없습니다. 크기를 늘리세요.'
  check(floor.event.body.text === expected, `post-compact floor line: ${floor.event.body.text}`)
  const used = [...frames.slice(m)].reverse().find((f) => f.type === 'usage' && f.session === s)?.update.used
  check(used === 60000, `fake reports post-compaction floor: ${used}`)
  for (let i = 1; i <= 3; i++) await turn(s, `floor-wait-${i}`)
  h = await open(s)
  const autoCompacts = (h) => h.events.filter((e) => e.seq > seed.event.seq && compactEvent({ type: 'event', event: e }))
  let compacts = autoCompacts(h)
  let warnings = h.events.filter((e) => floorEvent({ type: 'event', event: e }))
  check(compacts.length === 1 && warnings.length === 1, `below 10% growth: compacts=${compacts.length}, floor lines=${warnings.length}`)

  // At exactly +4k (10% of 40k), auto-compaction may run again and records a new floor.
  m = await turn(s, 'floor-retry-4')
  const retry = await until(m, floorEvent)
  await idle(s, frames.indexOf(retry))
  h = await open(s)
  compacts = autoCompacts(h)
  warnings = h.events.filter((e) => floorEvent({ type: 'event', event: e }))
  check(compacts.length === 2 && warnings.length === 2, `at 10% growth retries once: compacts=${compacts.length}, floor lines=${warnings.length}`)

  await options(s, 50000)
  m = await turn(s, 'floor-new-limit')
  const changed = await until(m, floorEvent)
  await idle(s, frames.indexOf(changed))
  check(changed.event.body.text.includes('(50k)'), `changed limit retries immediately: ${changed.event.body.text}`)
  await turn(s, 'floor-new-limit-wait')
  h = await open(s)
  compacts = autoCompacts(h)
  warnings = h.events.filter((e) => floorEvent({ type: 'event', event: e }))
  check(compacts.length === 3 && warnings.length === 3, `new limit guard holds: compacts=${compacts.length}, floor lines=${warnings.length}`)
} finally {
  ws.close()
}
console.log(failures.length ? `FAIL (${failures.length})` : 'PASS')
process.exit(failures.length ? 1 : 0)
