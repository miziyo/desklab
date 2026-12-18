// Test tool (item 4-48): a fake Antigravity CLI (`agy acp`). Costs no tokens.
// labdesk starts it with node instead of agy when LABDESK_AGY_CLI points here (debug builds only;
// never installed).
//
// It answers like agy 1.5.21's ACP server as probed on 2026-12-02:
// - session/new and resume/load give `models`, `modes` (current "default") and configOptions
//   `model`, `thought_level` (low, medium, high, xhigh) and `mode`; an unknown value is an error.
// - The guide comes in session/new as `_meta.antigravity.systemPrompt.append`.
// - In "default" mode every file write asks with session/request_permission (options allow /
//   deny), except in the temp folder; in accept-edits and auto mode writes inside the workspace
//   (cwd and --add-dir) go ahead too. Every shell command asks. Tool calls: write_file (kind edit, rawInput {Path, Content}),
//   run_command (kind execute, rawInput {CommandLine}).
// - usage_update gives `used` and `size` only (no cost); the prompt result gives token usage.
//
// Markers in the prompt (default: one short answer naming model, thought level, mode, guide, MCP):
//   [agy-write <path>]   write_file with "x" (relative paths are from cwd)
//   [agy-bash <command>] run_command; only `echo <text>` really runs
//   [agy-error]          the prompt fails with an error
//   [agy-long]           a long, slow answer (for stopping)
//   [agy-exit]           answers, then the process exits
//   [agy-fetch <url>]    read_url (kind fetch): asks, like agy's web and MCP tools
//   [agy-review-write <path>] write_file that always asks, in labdesk review prompts only
// "/compact" answers "compacted".
//
// Goal loop (stage 3): a prompt with `[goal-fake:<dir>]` runs the next line of `<dir>/steps.txt`
// (counter `<dir>/step`); a candidate worker's prompt ("· 후보 c1" ...) uses `steps-c1.txt` and
// `step-c1`. Actions, split by ` ;; `: `w <path>|<text>` write directly, `W <path>|<text>` the
// write tool, `B <command>` the command tool, `b <info> <json>` a fenced block, `t <text>` text,
// `X` the prompt fails, `s <ms>` wait (stopping cuts it short).
// Item 4-51: review prompts starting with <<LABDESK- (or containing <<LABDESK-GOAL-PAIRS>>)
// try all agy-review-write markers first, then answer raw JSON like fake pi. Delegate reviews
// use FAKE_AGY_DELEGATE_REVIEW when set. Other prompts keep the default answer above.
//
// `--version` prints FAKE_AGY_VERSION (default 9.9.0); `update` appends "update" to FAKE_AGY_LOG.
// Each start appends its arguments to FAKE_AGY_LOG (one JSON line) when that env is set.
// Item 4-51: permission replies also log their tool kind, paths and selected outcome.
// Env: FAKE_AGY_MODELS (comma-separated ids; default gemini-4-neon,gemini-4-hydrogen,gemini-pro-orchestrator,claude-opus-5-5),
// FAKE_AGY_CHUNK_MS (default 15), FAKE_AGY_TEMP_FREE=0 (the temp folder asks too, so a test
// project in Temp behaves like a project elsewhere), FAKE_AGY_FREE_DIR (a folder that never asks),
// FAKE_AGY_DELEGATE_REVIEW (raw delegate review answer).
// FAKE_DEBATE_AGREE_AT and FAKE_DEBATE_FAIL_MODELS control debate replies.

import { appendFileSync, existsSync, mkdirSync, readFileSync, writeFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { dirname, isAbsolute, join, resolve, sep } from 'node:path'
import { createInterface } from 'node:readline'

const argv = process.argv.slice(2)
const LOG = process.env.FAKE_AGY_LOG
const log = (o) => { if (LOG) try { appendFileSync(LOG, JSON.stringify(o) + '\n') } catch {} }

if (argv[0] === '--version') {
  console.log(process.env.FAKE_AGY_VERSION || '9.9.0')
  process.exit(0)
}
if (argv[0] === 'update') {
  log({ update: true })
  console.log('Antigravity CLI is up to date.')
  process.exit(0)
}
if (argv[0] !== 'acp') {
  console.error('fake agy: only acp, --version and update')
  process.exit(2)
}
log({ args: argv })

const addDirs = []
for (let i = 1; i < argv.length; i++) if (argv[i] === '--add-dir') addDirs.push(argv[++i])
const MODELS = (process.env.FAKE_AGY_MODELS || 'gemini-4-neon,gemini-4-hydrogen,gemini-pro-orchestrator,claude-opus-5-5').split(',')
const LEVELS = ['low', 'medium', 'high', 'xhigh']
const MODES = ['default', 'accept-edits', 'auto', 'plan']
const CHUNK_MS = Number(process.env.FAKE_AGY_CHUNK_MS || 15)
const sleep = (ms) => new Promise((r) => setTimeout(r, ms))

const out = (o) => process.stdout.write(JSON.stringify({ jsonrpc: '2.0', ...o }) + '\n')
let nextId = 1000
const waiting = new Map()
const ask = (method, params) => new Promise((res) => { const id = ++nextId; waiting.set(id, res); out({ id, method, params }) })
const update = (sessionId, u) => out({ method: 'session/update', params: { sessionId, update: u } })

const sessions = new Map()
let counter = 0
const title = (v) => v.replace(/^gemini-4-/, 'Gemini 4 ').replace(/\b\w/g, (c) => c.toUpperCase())
function options(s) {
  return [
    { id: 'model', name: 'Model', category: 'model', type: 'select', currentValue: s.model, options: MODELS.map((m) => ({ value: m, name: title(m) })) },
    { id: 'thought_level', name: 'Thinking level', category: 'thought_level', type: 'select', currentValue: s.thought, options: LEVELS.map((l) => ({ value: l, name: l })) },
    { id: 'mode', name: 'Mode', category: 'mode', type: 'select', currentValue: s.mode, options: MODES.map((m) => ({ value: m, name: m })) },
  ]
}
function opened(id, s) {
  return {
    sessionId: id,
    models: { currentModelId: s.model, availableModels: MODELS.map((m) => ({ modelId: m, name: title(m) })) },
    modes: { currentModeId: s.mode, availableModes: MODES.map((m) => ({ id: m, name: m })) },
    configOptions: options(s),
  }
}
function newState(params) {
  return {
    cwd: params.cwd,
    model: MODELS[0],
    thought: 'medium',
    mode: 'default',
    guide: params._meta?.antigravity?.systemPrompt?.append || '',
    mcp: (params.mcpServers || []).map((m) => m.name),
    cancelled: false,
    used: 9000,
  }
}

// Writes that do not ask: the temp folder, and the workspace (cwd, --add-dir) outside default mode.
const within = (p, root) => { const a = resolve(p).toLowerCase(), b = resolve(root).toLowerCase(); return a === b || a.startsWith(b.endsWith(sep) ? b : b + sep) }
const TEMP_FREE = process.env.FAKE_AGY_TEMP_FREE !== '0'
// FAKE_AGY_FREE_DIR: one more folder written without asking (stands for the temp folder in tests).
const FREE_DIR = process.env.FAKE_AGY_FREE_DIR
const free = (s, p) => [...(s.mode === 'default' ? [] : [s.cwd, ...addDirs]), ...(TEMP_FREE ? [tmpdir()] : []), ...(FREE_DIR ? [FREE_DIR] : [])].some((r) => within(p, r))

async function permission(sid, toolCall) {
  const r = await ask('session/request_permission', { sessionId: sid, toolCall, options: [{ optionId: 'allow', name: 'Allow', kind: 'allow_once' }, { optionId: 'deny', name: 'Deny', kind: 'reject_once' }] })
  log({ permission: sid, toolCallId: toolCall.toolCallId, kind: toolCall.kind, paths: (toolCall.locations || []).map((l) => l.path), outcome: r?.result?.outcome })
  return r?.result?.outcome?.outcome === 'selected' && r.result.outcome.optionId === 'allow'
}

async function writeTool(sid, s, raw, body = 'x', askAlways = false) {
  const path = isAbsolute(raw) ? raw : resolve(s.cwd, raw)
  const toolCallId = 'call_w' + ++counter
  const call = { toolCallId, name: 'write_file', kind: 'edit', title: 'File ' + raw, rawInput: { Content: 'x', Overwrite: true, Path: path }, locations: [{ path }] }
  update(sid, { sessionUpdate: 'tool_call', status: 'in_progress', ...call })
  let ok = true
  if (askAlways || !free(s, path)) {
    update(sid, { sessionUpdate: 'tool_call_update', status: 'pending', ...call })
    ok = await permission(sid, { sessionUpdate: 'tool_call', status: 'pending', ...call, content: [{ type: 'diff', path, newText: 'x' }] })
  }
  if (ok) {
    mkdirSync(dirname(path), { recursive: true })
    writeFileSync(path, body)
  }
  update(sid, { sessionUpdate: 'tool_call_update', toolCallId, kind: 'edit', status: ok ? 'completed' : 'failed', locations: [{ path }], content: ok ? [{ type: 'diff', path, newText: 'x' }] : [] })
  return ok ? `wrote ${raw}` : `write ${raw} denied`
}

async function bashTool(sid, command) {
  const toolCallId = 'call_b' + ++counter
  const call = { toolCallId, name: 'run_command', kind: 'execute', title: command, rawInput: { CommandLine: command, Cwd: '' } }
  update(sid, { sessionUpdate: 'tool_call', status: 'pending', ...call })
  const ok = await permission(sid, { sessionUpdate: 'tool_call', status: 'pending', ...call })
  const echo = command.match(/^echo\s+(.*)$/)
  const text = ok ? (echo ? echo[1] : '') : ''
  update(sid, { sessionUpdate: 'tool_call_update', toolCallId, kind: 'execute', status: ok ? 'completed' : 'failed', content: [{ type: 'content', content: { type: 'text', text } }] })
  return ok ? `ran ${command}${echo ? ' -> ' + text : ''}` : `command ${command} denied`
}

// ---------------------------------------------------------------- goal loop
const GOAL_ANSWERS = [
  ['<<LABDESK-GOAL-GATE>>', '{"kind":"outcome","shortcuts":[],"movable":true,"verdict":"ok","why":"fake pi gate ok","fix":""}'],
  ['<<LABDESK-GOAL-PROPOSE>>', '{"proposals":[{"hypothesis":"fake pi proposal one","mechanism":"m1","param":"p1","why_new":"n1"},{"hypothesis":"fake pi proposal two","mechanism":"m2","param":"p2","why_new":"n2"},{"hypothesis":"fake pi proposal three","mechanism":"m3","param":"p3","why_new":"n3"}]}'],
  ['<<LABDESK-GOAL-REDEFINE>>', '{"issues":["fake pi issue"],"objective":"fake pi objective","eval_note":"fake pi note"}'],
  ['<<LABDESK-GOAL-REVIEW>>', '{"verdict":"pass","why":"fake pi pass"}'],
]
function reviewAnswer(text) {
  // Item 4-51: a quoted task must not override the delegate review marker.
  if (text.startsWith('<<LABDESK-DELEGATE-REVIEW>>')) {
    return process.env.FAKE_AGY_DELEGATE_REVIEW ?? '{"verdict":"pass","why":"fake agy review","points":[]}'
  }
  if (text.includes('<<LABDESK-GOAL-PAIRS>>')) {
    const n = (text.match(/번 쌍/g) || []).length
    return JSON.stringify({ picks: Array.from({ length: n }, (_, i) => ({ pair: i + 1, better: 'same', why: 'fake pi' })) })
  }
  return GOAL_ANSWERS.find(([marker]) => text.includes(marker))?.[1] ?? '{}'
}

function goalStep(text) {
  const dirs = [...text.matchAll(/\[goal-fake:([^\]]+)\]/g)].map((m) => m[1]).filter((d) => existsSync(join(d, 'steps.txt')))
  if (!dirs.length) return null
  const worker = (text.match(/· 후보 (c[123])\n너는 이 후보/) || [])[1]
  const dir = dirs[0]
  const steps = join(dir, worker ? `steps-${worker}.txt` : 'steps.txt')
  const counter = join(dir, worker ? `step-${worker}` : 'step')
  const n = Number(existsSync(counter) ? readFileSync(counter, 'utf8') : 0) || 0
  writeFileSync(counter, String(n + 1))
  const lines = existsSync(steps) ? readFileSync(steps, 'utf8').split('\n') : []
  return (lines[n] || '').trim()
}
async function runGoalStep(sid, s, line, answer) {
  for (const action of line.split(' ;; ').map((a) => a.trim()).filter(Boolean)) {
    if (s.cancelled) return 'cancelled'
    const [op, ...restParts] = action.split(' ')
    const rest = restParts.join(' ')
    if (op === 'w') {
      const [path, body] = rest.split('|')
      const full = resolve(s.cwd, path.trim())
      mkdirSync(dirname(full), { recursive: true })
      writeFileSync(full, body ?? '')
    } else if (op === 'W') {
      const [path, body] = rest.split('|')
      answer.push(await writeTool(sid, s, path.trim(), body ?? ''))
    } else if (op === 'B') {
      answer.push(await bashTool(sid, rest))
    } else if (op === 'b') {
      const sp = rest.indexOf(' ')
      answer.push('\n```' + rest.slice(0, sp) + '\n' + rest.slice(sp + 1) + '\n```')
    } else if (op === 't') {
      answer.push(rest)
    } else if (op === 'X') {
      return 'error'
    } else if (op === 's') {
      const end = Date.now() + Number(rest)
      while (Date.now() < end && !s.cancelled) await sleep(50)
    }
  }
  return 'stop'
}

async function say(sid, s, text) {
  for (const part of text.match(/.{1,12}/gs) || ['']) {
    if (s.cancelled) return
    update(sid, { sessionUpdate: 'agent_message_chunk', content: { type: 'text', text: part } })
    await sleep(CHUNK_MS)
  }
}

async function prompt(id, params) {
  const sid = params.sessionId
  const s = sessions.get(sid)
  if (!s) return out({ id, error: { code: -32602, message: 'unknown session' } })
  s.cancelled = false
  const text = (params.prompt || []).map((p) => p.text || '').join('')
  // Item 4-56: agy adds a preface before the debate marker.
  const debate = text.match(/\[labdesk 토론( 심판)?\]/)
  if (debate) {
    const fail = text.match(/\[fake-debate-fail-models:([^\]]+)\]/)?.[1] ?? process.env.FAKE_DEBATE_FAIL_MODELS
    if ((fail || '').split(',').map((m) => m.trim()).includes(s.model)) {
      return out({ id, error: { code: -32603, message: 'fake debate model limit (quota)' } })
    }
    const turn = Number(text.match(/^턴: (\d+)\//m)?.[1])
    const agreeAt = Number(text.match(/\[fake-debate-agree-at:(\d+)\]/)?.[1] ?? process.env.FAKE_DEBATE_AGREE_AT)
    const reply = debate[1]
      ? `## 맞는 점\n${s.model} 확인\n## 틀린 점\n근거가 부족합니다.\n## 고친 답\n근거를 덧붙입니다.`
      : `${s.model} 토론 ${turn}턴` + (turn >= agreeAt ? '\n더 반대할 점 없음' : '')
    await say(sid, s, reply)
    update(sid, { sessionUpdate: 'usage_update', used: (s.used += 1500), size: 1048576 })
    return out({ id, result: { stopReason: s.cancelled ? 'cancelled' : 'end_turn', usage: { inputTokens: 1200, outputTokens: 80, totalTokens: 1280 } } })
  }
  if (text.includes('[agy-error]')) return out({ id, error: { code: -32603, message: 'fake agy: model error (quota)' } })
  // Item 4-51: review questions win over any worker markers quoted in their evidence.
  if (text.startsWith('<<LABDESK-') || text.includes('<<LABDESK-GOAL-PAIRS>>')) {
    for (const m of text.matchAll(/\[agy-review-write ([^\]]+)\]/g)) await writeTool(sid, s, m[1].trim(), 'x', true)
    await say(sid, s, reviewAnswer(text))
    update(sid, { sessionUpdate: 'usage_update', used: (s.used += 1500), size: 1048576 })
    return out({ id, result: { stopReason: s.cancelled ? 'cancelled' : 'end_turn', usage: { inputTokens: 1200, outputTokens: 80, totalTokens: 1280 } } })
  }
  const step = goalStep(text)
  if (step !== null) {
    const answer = []
    const how = await runGoalStep(sid, s, step, answer)
    if (how === 'error') return out({ id, error: { code: -32603, message: 'fake agy: goal step failed' } })
    await say(sid, s, `agy-fake[model=${s.model}] ` + answer.join('\n'))
    update(sid, { sessionUpdate: 'usage_update', used: (s.used += 1500), size: 1048576 })
    return out({ id, result: { stopReason: s.cancelled ? 'cancelled' : 'end_turn', usage: { inputTokens: 1200, outputTokens: 80, totalTokens: 1280 } } })
  }
  if (text.trim() === '/compact') {
    s.used = 3000
    await say(sid, s, 'compacted')
  } else {
    const notes = []
    for (const m of text.matchAll(/\[agy-write ([^\]]+)\]/g)) notes.push(await writeTool(sid, s, m[1].trim()))
    for (const m of text.matchAll(/\[agy-bash ([^\]]+)\]/g)) notes.push(await bashTool(sid, m[1].trim()))
    for (const m of text.matchAll(/\[agy-fetch ([^\]]+)\]/g)) {
      const call = { toolCallId: 'call_f' + ++counter, name: 'read_url', kind: 'fetch', title: 'Fetch ' + m[1], rawInput: { Url: m[1] } }
      update(sid, { sessionUpdate: 'tool_call', status: 'pending', ...call })
      const ok = await permission(sid, { sessionUpdate: 'tool_call', status: 'pending', ...call })
      update(sid, { sessionUpdate: 'tool_call_update', toolCallId: call.toolCallId, kind: 'fetch', status: ok ? 'completed' : 'failed' })
      notes.push(ok ? 'fetched ' + m[1] : 'fetch denied')
    }
    const head = `agy-fake[model=${s.model} thought=${s.thought} mode=${s.mode} guide=${s.guide ? 'yes' : 'no'} mcp=${s.mcp.join('+') || '-'}]`
    await say(sid, s, head + (notes.length ? ' ' + notes.join('; ') : '') + ' ' + text.slice(0, 60).replace(/\s+/g, ' '))
    if (text.includes('[agy-long]')) for (let i = 0; i < 400 && !s.cancelled; i++) await say(sid, s, ' …')
    s.used += 1500
  }
  update(sid, { sessionUpdate: 'usage_update', used: s.used, size: 1048576 })
  out({ id, result: { stopReason: s.cancelled ? 'cancelled' : 'end_turn', usage: { inputTokens: 1200, outputTokens: 80, totalTokens: 1280 } } })
  if (text.includes('[agy-exit]')) setTimeout(() => process.exit(0), 100)
}

createInterface({ input: process.stdin }).on('line', async (line) => {
  let m
  try { m = JSON.parse(line) } catch { return }
  if (m.id !== undefined && !m.method) { const w = waiting.get(m.id); if (w) { waiting.delete(m.id); w(m) } return }
  const { id, method, params = {} } = m
  switch (method) {
    case 'initialize':
      return out({ id, result: { protocolVersion: 1, agentInfo: { name: 'antigravity', title: 'Antigravity (fake)', version: process.env.FAKE_AGY_VERSION || '9.9.0' }, agentCapabilities: { loadSession: true, promptCapabilities: { image: true, embeddedContext: true }, mcpCapabilities: { http: true }, sessionCapabilities: { resume: {}, close: {}, list: {} }, _meta: { antigravity: { systemPrompt: { append: true } } } }, authMethods: [] } })
    case 'session/new': {
      const sid = 'agy-' + Date.now().toString(36) + '-' + ++counter
      const s = newState(params)
      sessions.set(sid, s)
      log({ new: sid, cwd: params.cwd, guide: !!s.guide, mcp: s.mcp })
      out({ id, result: opened(sid, s) })
      // as agy: its slash commands (Antigravity-only ones among them) and its skills
      return setTimeout(() => update(sid, { sessionUpdate: 'available_commands_update', availableCommands: ['goal', 'schedule', 'browser', 'compact', 'my-skill'].map((name) => ({ name, description: name === 'my-skill' ? 'a fake skill' : name })) }), 300)
    }
    case 'session/resume':
    case 'session/load': {
      // The fake keeps no history on disk: a session from an earlier process starts fresh.
      let s = sessions.get(params.sessionId)
      if (!s) { s = newState(params); sessions.set(params.sessionId, s) }
      if (params._meta?.antigravity?.systemPrompt?.append) s.guide = params._meta.antigravity.systemPrompt.append
      return out({ id, result: opened(params.sessionId, s) })
    }
    case 'session/close':
      sessions.delete(params.sessionId)
      return out({ id, result: {} })
    case 'session/set_config_option': {
      const s = sessions.get(params.sessionId)
      if (!s) return out({ id, error: { code: -32602, message: 'unknown session' } })
      const v = String(params.value)
      const ok = params.configId === 'model' ? MODELS.includes(v) : params.configId === 'thought_level' ? LEVELS.includes(v) : params.configId === 'mode' ? MODES.includes(v) : false
      if (!ok) return out({ id, error: { code: -32602, message: `invalid value ${v} for ${params.configId}` } })
      if (params.configId === 'model') s.model = v
      if (params.configId === 'thought_level') s.thought = v
      if (params.configId === 'mode') s.mode = v
      return out({ id, result: { configOptions: options(s) } })
    }
    case 'session/set_mode': {
      const s = sessions.get(params.sessionId)
      if (s && MODES.includes(params.modeId)) s.mode = params.modeId
      return out({ id, result: {} })
    }
    case 'session/prompt':
      return prompt(id, params)
    case 'session/cancel': {
      const s = sessions.get(params.sessionId)
      if (s) s.cancelled = true
      return
    }
    default:
      if (id !== undefined) out({ id, error: { code: -32601, message: 'method not found: ' + method } })
  }
})
