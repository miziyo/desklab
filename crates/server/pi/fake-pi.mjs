// Test tool (item 4-46 stage 6): a fake pi coding agent in RPC mode. Costs no tokens.
// labdesk-pi starts it instead of pi when LABDESK_PI_CLI points here (tests only; never installed).
//
// It speaks pi 1.7.0's RPC (JSON lines on stdio; see pi's dist/modes/rpc/rpc-mode.js) and loads the
// extensions given with `-e` for real, so labdesk's extension (labdesk-ext.ts) runs as it does in pi:
// its tool_call hook asks labdesk before every tool that is not read-only, through an
// `extension_ui_request` confirm dialog. Order per tool call, as pi's agent loop:
// tool_execution_start, the hook, the tool, tool_execution_end.
//
// Markers in the prompt choose what the fake model does (default: one short answer):
//   [pi-write <path>]     the write tool writes "x" to <path> (pi's path rules: @, ~, file://)
//   [pi-bash <command>]   the bash tool; only `echo <text>` is run (it prints <text>)
//   [pi-mcp <tool> <json>] calls a tool of the MCP server named "labdesk" (mcp__labdesk__<tool>)
//   [pi-error]            the answer ends with a provider error (stopReason "error")
//   [pi-retry]            a provider error, then pi's automatic retry, then a normal answer
//   [pi-long]             a long, slow answer (for stopping)
//   [pi-exit]             answers, then the process exits (the next prompt resumes the session)
// The default answer names the thinking level and the active tools: `pi-fake[thinking=.. tools=..]`.
//
// Goal loop (stage 7): a prompt with `[goal-fake:<dir>]` runs the next line of `<dir>/steps.txt`
// (counter `<dir>/step`); a candidate worker's prompt ("· 후보 c1" ...) uses `steps-c1.txt` and
// `step-c1`, so the three workers do not share a counter. Actions, split by ` ;; `:
//   w <path>|<text>   write a file directly (not through a tool)
//   W <path>|<text>   the write tool (asks labdesk through the extension)
//   B <command>       the bash tool (asks labdesk); only `echo` really runs
//   b <info> <json>   a fenced block (```info) at the end of the answer
//   t <text>          text at the end
//   X                 the answer ends with a provider error
//   s <ms>            wait (stopping cuts it short)
// labdesk's helper questions get fixed JSON answers: <<LABDESK-GOAL-REVIEW>> (or the next line of
// $FAKE_PI_REVIEW_FILE, counter `<file>.pos`), -GATE>>, -PROPOSE>>, -REDEFINE>>, -PAIRS>>.
//
// Sessions are kept in $LABDESK_DATA_DIR/pi/fake-sessions/<id>.json (`--session <id>` resumes one),
// unless `--no-session`. Each start is logged to $LABDESK_DATA_DIR/pi/fake-pi.log (one JSON line).
// Item 4-53: fake-pi-prompts.log beside it records { prompt, thinking, model, tools, pid },
// including JSON reviews. The separate file preserves tests that read the last process start.
// Env: FAKE_PI_MODELS (comma-separated provider/id, default three Anthropic models),
// FAKE_PI_HOME (the home folder the extension sees, so tests never touch the real one),
// FAKE_PI_CHUNK_MS (default 15), FAKE_PI_FAIL_MODELS (prompts on these models fail). `fake-pi.mjs update --self` logs the update and exits.
// FAKE_PI_DELEGATE_REVIEW: JSON answer for <<LABDESK-DELEGATE-REVIEW>> (default: pass).
// FAKE_DEBATE_AGREE_AT and FAKE_DEBATE_FAIL_MODELS control debate replies.

import { appendFileSync, existsSync, mkdirSync, readFileSync, writeFileSync } from 'node:fs'
import { homedir, tmpdir } from 'node:os'
import { dirname, join, resolve } from 'node:path'
import { createInterface } from 'node:readline'
import { fileURLToPath, pathToFileURL } from 'node:url'

if (process.env.FAKE_PI_HOME) {
  process.env.USERPROFILE = process.env.FAKE_PI_HOME
  process.env.HOME = process.env.FAKE_PI_HOME
}

const argv = process.argv.slice(2)
if (argv[0] === 'update') {
  try {
    appendFileSync(join(process.env.LABDESK_DATA_DIR || tmpdir(), 'pi', 'fake-pi.log'), JSON.stringify({ update: argv.slice(1) }) + '\n')
  } catch {}
  console.log('fake pi: already up to date')
  process.exit(0)
}
const flag = (name) => argv.includes(name)
const value = (name) => {
  const i = argv.indexOf(name)
  return i >= 0 ? argv[i + 1] : undefined
}
const extensions = argv.flatMap((a, i) => (argv[i - 1] === '-e' ? [a] : []))

const dataDir = join(process.env.LABDESK_DATA_DIR || tmpdir(), 'pi')
const sessionDir = join(dataDir, 'fake-sessions')
mkdirSync(sessionDir, { recursive: true })
try {
  appendFileSync(join(dataDir, 'fake-pi.log'), JSON.stringify({ argv, cwd: process.cwd(), pid: process.pid }) + '\n')
} catch {}

const MODELS = (process.env.FAKE_PI_MODELS || 'anthropic/claude-haiku-5-5,anthropic/claude-sonnet-5-5,anthropic/claude-opus-5-5')
  .split(',')
  .map((m) => m.trim())
  .filter((m) => m.includes('/'))
  .map((m) => {
    const [provider, ...rest] = m.split('/')
    const id = rest.join('/')
    return { provider, id, name: 'Fake ' + id, contextWindow: 200000 }
  })
const LEVELS = ['off', 'minimal', 'low', 'medium', 'high', 'xhigh']
const DEFAULT_THINKING = 'xhigh'
const CHUNK_MS = Number(process.env.FAKE_PI_CHUNK_MS || 15)
const ALL_TOOLS = ['read', 'bash', 'edit', 'write', 'grep', 'find', 'ls']
const sleep = (ms) => new Promise((r) => setTimeout(r, ms))

// ---------------------------------------------------------------- session state
const persist = !flag('--no-session')
let session = null
const wanted = value('--session')
if (wanted && persist) {
  try {
    session = JSON.parse(readFileSync(join(sessionDir, wanted + '.json'), 'utf8'))
  } catch {
    session = null // pi makes a new session; labdesk-pi sees the other id and gives up
  }
}
if (!session) {
  session = { id: crypto.randomUUID(), model: null, thinking: DEFAULT_THINKING, cost: 0, tokens: 0, prompts: 0 }
}
const findModel = (provider, id) => MODELS.find((m) => m.provider === provider && m.id === id)
let model = (session.model && findModel(...session.model.split(/\/(.*)/s))) || MODELS[0]
if (value('--provider') && value('--model')) {
  const m = findModel(value('--provider'), value('--model'))
  if (m) model = m
  else process.stderr.write(`fake pi: no model ${value('--provider')}/${value('--model')}\n`)
}
if (value('--thinking') && LEVELS.includes(value('--thinking'))) session.thinking = value('--thinking')
let activeTools = value('--tools') ? value('--tools').split(',') : [...ALL_TOOLS]
const save = () => {
  session.model = model.provider + '/' + model.id
  if (persist) writeFileSync(join(sessionDir, session.id + '.json'), JSON.stringify(session))
}
save()

// ---------------------------------------------------------------- output
const out = (o) => process.stdout.write(JSON.stringify(o) + '\n')
const ok = (id, command, data) => out(data === undefined ? { id, type: 'response', command, success: true } : { id, type: 'response', command, success: true, data })
const fail = (id, command, error) => out({ id, type: 'response', command, success: false, error })

// ---------------------------------------------------------------- extensions
const pendingUi = new Map()
const ui = {
  confirm: (title, message) =>
    new Promise((res) => {
      const id = crypto.randomUUID()
      pendingUi.set(id, (r) => res('cancelled' in r && r.cancelled ? false : !!r.confirmed))
      out({ type: 'extension_ui_request', id, method: 'confirm', title, message })
    }),
  notify: (message, type) => out({ type: 'extension_ui_request', id: crypto.randomUUID(), method: 'notify', message, notifyType: type }),
}
const commands = new Map()
const hooks = []
const mcpServers = {}
const api = {
  registerMcpServer: (name, config) => {
    mcpServers[name] = config
  },
  registerCommand: (name, spec) => commands.set(name, spec),
  getActiveTools: () => [...activeTools],
  setActiveTools: (list) => {
    activeTools = [...list]
  },
  on: (event, fn) => {
    if (event === 'tool_call') hooks.push(fn)
  },
}
for (const e of extensions) {
  if (e.startsWith('builtin:')) continue // pi's MCP support: registerMcpServer above
  try {
    const mod = await import(pathToFileURL(resolve(e)).href)
    await mod.default(api)
  } catch (err) {
    // Stop instead of running without the hook (which would allow every tool): labdesk-pi then
    // reports "pi stopped" and the tests fail at once, with this reason in fake-pi.log.
    try {
      appendFileSync(join(dataDir, 'fake-pi.log'), JSON.stringify({ extensionFailed: e, error: String(err) }) + '\n')
    } catch {}
    process.stderr.write(`fake pi: extension ${e} failed: ${err}\n`)
    process.exit(1)
  }
}

// pi's normalizePath (utils/paths.js) for the tools themselves.
function toolPath(input) {
  let p = String(input)
  if (p.startsWith('@')) p = p.slice(1)
  if (p === '~') return homedir()
  if (p.startsWith('~/') || p.startsWith('~\\')) return join(homedir(), p.slice(2))
  if (p.startsWith('file://')) return fileURLToPath(p)
  return resolve(process.cwd(), p)
}

// ---------------------------------------------------------------- a run
let run = null // { aborted: bool }
let toolSeq = 0

function emitText(text) {
  out({ type: 'message_update', assistantMessageEvent: { type: 'text_delta', contentIndex: 0, delta: text } })
}
function endMessage(stopReason, errorMessage) {
  const message = { role: 'assistant', stopReason, content: [] }
  if (errorMessage) message.errorMessage = errorMessage
  out({ type: 'message_end', message })
}
async function stream(text, pieces) {
  const step = Math.max(1, Math.ceil(text.length / pieces))
  for (let i = 0; i < text.length; i += step) {
    if (run.aborted) return false
    emitText(text.slice(i, i + step))
    await sleep(CHUNK_MS)
  }
  return !run.aborted
}

async function tool(name, args, execute) {
  const toolCallId = 'fake-tool-' + ++toolSeq
  out({ type: 'tool_execution_start', toolCallId, toolName: name, args })
  let result
  let isError = false
  if (!activeTools.includes(name) && !name.startsWith('mcp__')) {
    result = 'Tool ' + name + ' is not available'
    isError = true
  } else {
    let blocked = null
    for (const h of hooks) {
      const r = await h({ toolName: name, toolCallId, input: args }, { cwd: process.cwd(), ui })
      if (r && r.block) {
        blocked = r.reason || 'Tool execution was blocked'
        break
      }
    }
    if (run.aborted) {
      result = 'Operation aborted'
      isError = true
    } else if (blocked) {
      result = blocked
      isError = true
    } else {
      try {
        result = await execute()
      } catch (e) {
        result = String(e && e.message ? e.message : e)
        isError = true
      }
    }
  }
  out({ type: 'tool_execution_end', toolCallId, toolName: name, result: { content: [{ type: 'text', text: result }], details: {} }, isError })
  return { result, isError }
}

async function mcpCall(toolName, args) {
  const server = mcpServers.labdesk
  if (!server || !server.url) throw new Error('no labdesk MCP server')
  const r = await fetch(server.url, {
    method: 'POST',
    headers: { 'content-type': 'application/json', ...(server.headers || {}) },
    body: JSON.stringify({ jsonrpc: '2.0', id: 1, method: 'tools/call', params: { name: toolName, arguments: args } }),
  })
  const v = await r.json()
  const text = v?.result?.content?.[0]?.text || v?.error?.message || ''
  if (v?.result?.isError || v?.error) throw new Error(text)
  return text
}

// ---------------------------------------------------------------- goal loop
const GOAL_ANSWERS = [
  ['<<LABDESK-GOAL-GATE>>', '{"kind":"outcome","shortcuts":[],"movable":true,"verdict":"ok","why":"fake pi gate ok","fix":""}'],
  ['<<LABDESK-GOAL-PROPOSE>>', '{"proposals":[{"hypothesis":"fake pi proposal one","mechanism":"m1","param":"p1","why_new":"n1"},{"hypothesis":"fake pi proposal two","mechanism":"m2","param":"p2","why_new":"n2"},{"hypothesis":"fake pi proposal three","mechanism":"m3","param":"p3","why_new":"n3"}]}'],
  ['<<LABDESK-GOAL-REDEFINE>>', '{"issues":["fake pi issue"],"objective":"fake pi objective","eval_note":"fake pi note"}'],
  ['<<LABDESK-GOAL-REVIEW>>', '{"verdict":"pass","why":"fake pi pass"}'],
]
function goalHelperAnswer(text) {
  // Item 4-51: this marker wins over any quoted worker task in the review prompt.
  if (text.startsWith('<<LABDESK-DELEGATE-REVIEW>>')) {
    return process.env.FAKE_PI_DELEGATE_REVIEW ?? '{"verdict":"pass","why":"fake pi review","points":[]}'
  }
  if (text.includes('<<LABDESK-GOAL-PAIRS>>')) {
    const n = (text.match(/번 쌍/g) || []).length
    return JSON.stringify({ picks: Array.from({ length: n }, (_, i) => ({ pair: i + 1, better: 'same', why: 'fake pi' })) })
  }
  const hit = GOAL_ANSWERS.find(([marker]) => text.includes(marker))
  if (!hit) return null
  const file = process.env.FAKE_PI_REVIEW_FILE
  if (hit[0] === '<<LABDESK-GOAL-REVIEW>>' && file) {
    const pos = Number(existsSync(file + '.pos') ? readFileSync(file + '.pos', 'utf8') : 0) || 0
    writeFileSync(file + '.pos', String(pos + 1))
    const line = (readFileSync(file, 'utf8').split('\n')[pos] || '').trim()
    if (line && line !== '-') return line
  }
  return hit[1]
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
async function runGoalStep(line, answer) {
  for (const action of line.split(' ;; ').map((a) => a.trim()).filter(Boolean)) {
    if (run.aborted) return 'aborted'
    const [op, ...restParts] = action.split(' ')
    const rest = restParts.join(' ')
    if (op === 'w') {
      const [path, body] = rest.split('|')
      mkdirSync(dirname(resolve(path.trim())), { recursive: true })
      writeFileSync(resolve(path.trim()), body ?? '')
    } else if (op === 'W') {
      const [path, body] = rest.split('|')
      const r = await tool('write', { path: path.trim(), content: body ?? '' }, async () => {
        const full = toolPath(path.trim())
        mkdirSync(dirname(full), { recursive: true })
        writeFileSync(full, body ?? '')
        return 'Successfully wrote ' + path.trim()
      })
      answer.push('write ' + path.trim() + (r.isError ? ' failed: ' : ' ok: ') + r.result)
    } else if (op === 'B') {
      const r = await tool('bash', { command: rest }, async () => {
        const echo = rest.match(/^echo (.*)$/)
        return echo ? echo[1] + '\n' : 'fake pi ran: ' + rest + '\n'
      })
      answer.push('bash ' + (r.isError ? 'failed: ' : 'ok: ') + r.result.trim())
    } else if (op === 'b') {
      const sp = rest.indexOf(' ')
      answer.push('\n```' + rest.slice(0, sp) + '\n' + rest.slice(sp + 1) + '\n```')
    } else if (op === 't') {
      answer.push(rest)
    } else if (op === 'X') {
      return 'error'
    } else if (op === 's') {
      const end = Date.now() + Number(rest)
      while (Date.now() < end && !run.aborted) await sleep(50)
    }
  }
  return 'stop'
}

// Item 4-51: MCP task strings can contain brackets and other fake markers. Those belong
// to the worker, so remove whole MCP calls before scanning this turn's own actions.
function mcpMarkers(text) {
  const out = []
  const pattern = /\[pi-mcp ([^\s\]]+)\s*/g
  for (let match; (match = pattern.exec(text));) {
    const start = pattern.lastIndex
    let end = start
    if (text[start] === '{') {
      let depth = 0, quoted = false, escaped = false
      for (; end < text.length; end++) {
        const c = text[end]
        if (quoted) {
          if (escaped) escaped = false
          else if (c === '\\') escaped = true
          else if (c === '"') quoted = false
        } else if (c === '"') quoted = true
        else if (c === '{') depth++
        else if (c === '}' && --depth === 0) { end++; break }
      }
    }
    if (text[end] !== ']') continue
    let args = {}
    try { args = JSON.parse(text.slice(start, end) || '{}') } catch {}
    out.push({ start: match.index, end: end + 1, name: match[1], args })
    pattern.lastIndex = end + 1
  }
  return out
}

async function runPrompt(text) {
  try {
    appendFileSync(join(dataDir, 'fake-pi-prompts.log'), JSON.stringify({ prompt: text, thinking: session.thinking, model: model.provider + '/' + model.id, tools: activeTools, pid: process.pid }) + '\n')
  } catch {}
  out({ type: 'agent_start' })
  const answer = []
  let exitAfter = false
  try {
    // Item 4-56: the quoted transcript can contain other helper markers.
    const debate = text.match(/\[labdesk 토론( 심판)?\]/)
    if (debate) {
      const id = model.provider + '/' + model.id
      const turn = Number(text.match(/^턴: (\d+)\//m)?.[1])
      const fail = text.match(/\[fake-debate-fail-models:([^\]]+)\]/)?.[1] ?? process.env.FAKE_DEBATE_FAIL_MODELS
      // Item 4-59: a helper is a fresh process, so keep the one-shot marker on disk.
      const once = debate[1] ? text.match(/\[fake-debate-judge-once:([\w-]+)\]/)?.[1]
        : turn === 1 && text.match(/\[fake-debate-shortage-once:([\w-]+)\]/)?.[1]
      let failOnce = false
      if (once) {
        try {
          const kind = debate[1] ? 'judge' : 'participant'
          writeFileSync(join(dataDir, 'debate-failed-' + kind + '-' + once + '-' + model.id), '', { flag: 'wx' })
          failOnce = true
        } catch (e) { if (e.code !== 'EEXIST') throw e }
      }
      if (failOnce || (debate[1] && text.includes('[fake-debate-judge-fail]')) || (fail || '').split(',').map((m) => m.trim()).includes(id)) {
        endMessage('error', '429 rate_limit_error: fake debate model limit')
        return
      }
      if (turn === 2 && text.includes('[fake-debate-slow-turn-2]')) await new Promise((resolve) => setTimeout(resolve, 3000))
      const agreeAt = Number(text.match(/\[fake-debate-agree-at:(\d+)\]/)?.[1] ?? process.env.FAKE_DEBATE_AGREE_AT)
      const reply = debate[1]
        ? `## 맞는 점\n${id} 확인\n## 틀린 점\n근거가 부족합니다.\n## 고친 답\n근거를 덧붙입니다.`
        : `${id} 토론 ${turn}턴` + (turn >= agreeAt ? '\n더 반대할 점 없음.' : '')
      const done = await stream(reply, 3)
      endMessage(done ? 'stop' : 'aborted')
      return
    }
    // FAKE_PI_FAIL_MODELS (comma-separated provider/id): every prompt on these models fails (a limit).
    if ((process.env.FAKE_PI_FAIL_MODELS || '').split(',').includes(model.provider + '/' + model.id)) {
      endMessage('error', '429 rate_limit_error: fake pi model limit')
      return
    }
    const helper = goalHelperAnswer(text)
    if (helper !== null) {
      const done = await stream(helper, 3)
      endMessage(done ? 'stop' : 'aborted')
      return
    }
    const step = goalStep(text)
    if (step !== null) {
      const how = await runGoalStep(step, answer)
      if (how === 'error') {
        endMessage('error', '529 overloaded_error: fake pi worker failed')
        return
      }
      const done = how === 'stop' && (await stream(['pi-fake goal step', ...answer].join('\n'), 4))
      endMessage(done ? 'stop' : 'aborted')
      return
    }
    const calls = text.includes('🛠 [labdesk 일 맡기기 결과]') ? [] : mcpMarkers(text)
    let actions = text
    for (const call of [...calls].reverse()) actions = actions.slice(0, call.start) + actions.slice(call.end)
    // A listener reports this labdesk message; its quoted task is never another tool call.
    if (text.includes('🛠 [labdesk 일 맡기기 결과]')) actions = ''
    for (const m of actions.matchAll(/\[pi-write ([^\]]+)\]/g)) {
      const path = m[1].trim()
      const r = await tool('write', { path, content: 'x' }, async () => {
        const full = toolPath(path)
        mkdirSync(dirname(full), { recursive: true })
        writeFileSync(full, 'x')
        return 'Successfully wrote 1 bytes to ' + path
      })
      answer.push('write ' + (r.isError ? 'failed: ' : 'ok: ') + r.result)
    }
    for (const m of actions.matchAll(/\[pi-bash ([^\]]+)\]/g)) {
      const command = m[1].trim()
      const r = await tool('bash', { command }, async () => {
        const echo = command.match(/^echo (.*)$/)
        if (!echo) throw new Error('fake pi runs only echo')
        return echo[1] + '\n'
      })
      answer.push('bash ' + (r.isError ? 'failed: ' : 'ok: ') + r.result.trim())
    }
    for (const { name, args } of calls) {
      const r = await tool('mcp__labdesk__' + name, args, () => mcpCall(name, args))
      answer.push('mcp ' + (r.isError ? 'failed: ' : 'ok: ') + r.result)
    }
    if (actions.includes('[pi-error]')) {
      await stream('부분 답 ', 2)
      endMessage('error', '429 rate_limit_error: fake pi is rate limited')
      return
    }
    if (actions.includes('[pi-retry]')) {
      endMessage('error', '529 overloaded_error: fake pi overloaded')
      out({ type: 'auto_retry_start', attempt: 1, maxAttempts: 3, delayMs: 50, errorMessage: '529 overloaded_error' })
      await sleep(50)
      out({ type: 'auto_retry_end', success: true, attempt: 1 })
    }
    if (actions.includes('[pi-long]')) {
      const done = await stream('긴 답 '.repeat(400), 400)
      endMessage(done ? 'stop' : 'aborted')
      return
    }
    exitAfter = actions.includes('[pi-exit]')
    const head = `pi-fake[thinking=${session.thinking} tools=${activeTools.join(',')} model=${model.provider}/${model.id} prompts=${session.prompts + 1}]`
    const body = [head, ...answer].join('\n')
    const done = await stream(body + (/PONG/.test(text) ? '\nPONG' : ''), 6)
    endMessage(done ? 'stop' : 'aborted')
  } finally {
    session.prompts += 1
    session.cost = Math.round((session.cost + 0.0123) * 1e6) / 1e6
    session.tokens += 1000
    save()
    const aborted = run.aborted
    run = null
    out({ type: 'agent_end' })
    out({ type: 'agent_settled', aborted })
    if (exitAfter) setTimeout(() => process.exit(0), 50)
  }
}

// ---------------------------------------------------------------- commands
async function handle(c) {
  const { id, type } = c
  switch (type) {
    case 'prompt': {
      const msg = String(c.message || '')
      const cmd = msg.match(/^\/(\S+)\s*(.*)$/s)
      if (cmd && commands.has(cmd[1])) {
        await commands.get(cmd[1]).handler(cmd[2])
        return ok(id, 'prompt', { disposition: 'handled' })
      }
      if (run) return ok(id, 'prompt', { disposition: 'queued' })
      run = { aborted: false }
      ok(id, 'prompt', { disposition: 'started' })
      void runPrompt(msg)
      return
    }
    case 'abort':
      if (run) run.aborted = true
      for (const [uid, resolveUi] of pendingUi) {
        pendingUi.delete(uid)
        resolveUi({ cancelled: true })
      }
      return ok(id, 'abort')
    case 'get_state':
      return ok(id, 'get_state', {
        model,
        thinkingLevel: session.thinking,
        isStreaming: !!run,
        isCompacting: false,
        sessionFile: persist ? join(sessionDir, session.id + '.json') : undefined,
        sessionId: session.id,
        messageCount: session.prompts * 2,
        pendingMessageCount: 0,
      })
    case 'get_available_models':
      return ok(id, 'get_available_models', { models: MODELS })
    case 'set_model': {
      const m = findModel(c.provider, c.modelId)
      if (!m) return fail(id, 'set_model', `Model not found: ${c.provider}/${c.modelId}`)
      model = m
      session.thinking = DEFAULT_THINKING // pi resets the level on a model change
      save()
      return ok(id, 'set_model', m)
    }
    case 'set_thinking_level':
      if (LEVELS.includes(c.level)) session.thinking = c.level
      save()
      return ok(id, 'set_thinking_level')
    case 'get_available_thinking_levels':
      return ok(id, 'get_available_thinking_levels', { levels: LEVELS })
    case 'get_commands':
      return ok(id, 'get_commands', {
        commands: [
          ...[...commands].map(([name, spec]) => ({ name, description: spec.description || '', source: 'extension' })),
          { name: 'skill:fake-skill', description: 'a fake skill', source: 'skill', sourceInfo: { path: join(process.cwd(), '.pi', 'skills', 'fake-skill', 'SKILL.md'), scope: 'project' } },
        ],
      })
    case 'compact':
      session.tokens = 0
      save()
      return ok(id, 'compact', { summary: 'fake summary', tokensBefore: 1000 })
    case 'get_session_stats':
      return ok(id, 'get_session_stats', {
        sessionId: session.id,
        cost: session.cost,
        contextUsage: { tokens: session.tokens, contextWindow: model.contextWindow },
      })
    default:
      return fail(id, type, `Unknown command: ${type}`)
  }
}

const rl = createInterface({ input: process.stdin })
rl.on('line', (line) => {
  let c
  try {
    c = JSON.parse(line)
  } catch (e) {
    return fail(undefined, 'parse', 'Failed to parse command: ' + e)
  }
  if (c && c.type === 'extension_ui_response') {
    const resolveUi = pendingUi.get(c.id)
    if (resolveUi) {
      pendingUi.delete(c.id)
      resolveUi(c)
    }
    return
  }
  handle(c).catch((e) => fail(c.id, c.type, String(e)))
})
rl.on('close', () => {
  save()
  process.exit(0)
})
