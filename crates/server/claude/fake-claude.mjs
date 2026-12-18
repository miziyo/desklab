// Item 4-60: the Claude Code stream-json shapes used by labdesk-claude.
import { randomUUID } from 'node:crypto'
import { appendFileSync, existsSync, mkdirSync, readFileSync, writeFileSync } from 'node:fs'
import { join } from 'node:path'
import { createInterface } from 'node:readline'
import { setTimeout as sleep } from 'node:timers/promises'

const argv = process.argv.slice(2)
const arg = (name) => argv.includes(name) ? argv[argv.indexOf(name) + 1] : undefined
const helper = process.env.LABDESK_CLAUDE_HELPER
const log = (value) => {
  if (process.env.FAKE_CLAUDE_LOG) appendFileSync(process.env.FAKE_CLAUDE_LOG,
    JSON.stringify({ ...value, pid: process.pid, bridgePid: process.ppid, helper }) + '\n')
}
const send = (value) => process.stdout.write(JSON.stringify(value) + '\n')
const loggedIn = process.env.FAKE_CLAUDE_LOGGED_OUT !== '1'
const sessionId = arg('--session-id') || arg('--resume') || randomUUID()
const updateDir = process.env.FAKE_CLAUDE_UPDATE_DIR
const updateMarker = updateDir && join(updateDir, 'claude.updated')
const updateCount = () => updateMarker && existsSync(updateMarker) ? Number(readFileSync(updateMarker, 'utf8')) : 0
const permitted = [
  { name: 'compact', description: 'Compact the conversation', builtin: true },
  { name: 'model', description: 'Change the model', builtin: true },
  { name: 'clear', description: 'Clear the conversation', aliases: ['reset'], builtin: true },
  { name: 'code-review', description: 'Review code', builtin: true },
  { name: 'fake-skill', description: 'Example skill', argumentHint: '[topic]' },
  { name: 'plugin:skill', description: 'Example plugin skill' },
]
const models = (process.env.FAKE_CLAUDE_MODELS || 'opus:claude-opus-5-5,sonnet:claude-sonnet-5-5,haiku:claude-haiku-5-5')
  .split(',').filter(Boolean).map((entry) => {
    const [value, resolvedModel = value] = entry.trim().split(':')
    return { value, resolvedModel, displayName: value[0].toUpperCase() + value.slice(1),
      description: 'Fake ' + resolvedModel, supportedEffortLevels: ['low', 'medium', 'high', 'xhigh', 'max'] }
  })
const defaultModel = models[0]
const contextStep = Number(process.env.FAKE_CLAUDE_CONTEXT_STEP || 1000)
const contextWindow = 1000000
const catalog = [{ ...defaultModel, value: 'default' }, ...models]
const resolveModel = (value) => catalog.find((m) => m.value === value || m.resolvedModel === value)?.resolvedModel
let model = resolveModel(arg('--model') || 'default')
let mode = arg('--permission-mode') || 'default'
const settings = arg('--settings') ? JSON.parse(readFileSync(arg('--settings'), 'utf8')) : null
const mcp = arg('--mcp-config') ? JSON.parse(readFileSync(arg('--mcp-config'), 'utf8')) : null
const configuredTools = arg('--tools')?.split(',').filter(Boolean)
const commands = argv.includes('--disable-slash-commands') ? [] : permitted
const helperAnswers = [
  ['<<LABDESK-DELEGATE-REVIEW>>', { verdict: 'pass', why: 'fake claude pass', points: [] }],
  ['<<LABDESK-GOAL-REVIEW>>', { verdict: 'pass', why: 'fake claude pass' }],
  ['<<LABDESK-GOAL-GATE>>', { kind: 'outcome', shortcuts: [], movable: true, verdict: 'ok', why: 'fake claude gate ok', fix: '' }],
  ['<<LABDESK-GOAL-PROPOSE>>', { proposals: [1, 2, 3].map((n) => ({ hypothesis: `fake claude proposal ${n}`,
    mechanism: `m${n}`, param: `p${n}`, why_new: `n${n}` })) }],
  ['<<LABDESK-GOAL-REDEFINE>>', { issues: ['fake claude issue'], objective: 'fake claude objective', eval_note: 'fake claude note' }],
  ['<<LABDESK-DREAM-EXTRACT>>', { memories: [], wiki: [] }],
  ['<<LABDESK-DREAM-JUDGE>>', { ops: [] }],
  ['<<LABDESK-DRIVE-TIDY>>', { items: [] }],
  ['<<LABDESK-WIKI-CHECK>>', { issues: [] }],
  ['<<LABDESK-WIKI-INGEST>>', { value: 'low', page: '', facts: [], why: 'fake claude low' }],
  ['<<LABDESK-WIKI-TIDY>>', { merge: [], index: [] }],
]
const redactHeaders = (key, value) => key === 'headers' && value && typeof value === 'object'
  ? Object.fromEntries(Object.keys(value).map((header) => [header, '<hidden>'])) : value
log({ type: 'start', argv, cwd: process.cwd(), settings, mcp: mcp ? JSON.parse(JSON.stringify(mcp, redactHeaders)) : null,
  guide: !!arg('--append-system-prompt-file') && existsSync(arg('--append-system-prompt-file')),
  backgroundDisabled: process.env.CLAUDE_CODE_DISABLE_BACKGROUND_TASKS === '1' })

if (argv[0] === '--version') {
  const version = process.env.FAKE_CLAUDE_VERSION || '0.0.0-fake'
  console.log(`${version}${updateCount() ? '+' + updateCount() : ''} (Claude Code)`)
} else if (argv[0] === 'update') {
  if (!updateMarker) throw new Error('FAKE_CLAUDE_UPDATE_DIR is required')
  mkdirSync(updateDir, { recursive: true })
  writeFileSync(updateMarker, String(updateCount() + 1))
  console.log('Fake Claude Code updated')
} else if (argv[0] === 'auth' && argv[1] === 'status') {
  send({ loggedIn, authMethod: loggedIn ? 'claude.ai' : 'none', email: loggedIn ? 'fixture@example.invalid' : undefined })
  process.exitCode = loggedIn ? 0 : 1
} else {
  await interactive()
}

function helperAnswer(text, model) {
  if (text.startsWith('[labdesk 토론 심판]')) {
    return `claude-fake ${model}\n## 맞는 점\n확인했습니다.\n## 틀린 점\n근거가 부족합니다.\n## 고친 답\n근거를 덧붙입니다.`
  }
  if (text.startsWith('[labdesk 토론]')) {
    const turn = Number(text.match(/^턴: (\d+)\//m)?.[1])
    const agreeAt = Number(text.match(/\[fake-debate-agree-at:(\d+)\]/)?.[1] ?? process.env.FAKE_DEBATE_AGREE_AT)
    return `claude-fake ${model} 토론 ${turn}턴` + (turn >= agreeAt ? '\n더 반대할 점 없음.' : '')
  }
  const reply = helperAnswers.find(([marker]) => text.startsWith(marker))
  if (reply) return JSON.stringify(reply[1])
  if (text.includes('<<LABDESK-GOAL-PAIRS>>')) {
    const n = (text.match(/번 쌍/g) || []).length
    return JSON.stringify({ picks: Array.from({ length: n }, (_, i) => ({ pair: i + 1, better: 'same', why: 'fake claude' })) })
  }
  if (text.startsWith("Rewrite the user's input")) {
    return 'claude-fake ' + (text.match(/\n<input>\n([\s\S]*)\n<\/input>$/)?.[1] ?? '')
  }
  if (text.includes('\n<transcript>\n')) return '판정: 문제 없음\nfake claude pass'
  return null
}

// Item 4-60: use the same goal fixture files and actions as fake pi and Codex.
function goalStep(text) {
  const dir = [...text.matchAll(/\[goal-fake:([^\]]+)\]/g)].map((m) => m[1]).find((d) => existsSync(join(d, 'steps.txt')))
  if (!dir) return null
  const worker = text.match(/· 후보 (c[123])\n너는 이 후보/)?.[1]
  const steps = join(dir, worker ? `steps-${worker}.txt` : 'steps.txt')
  const counter = join(dir, worker ? `step-${worker}` : 'step')
  const n = Number(existsSync(counter) ? readFileSync(counter, 'utf8') : 0) || 0
  writeFileSync(counter, String(n + 1))
  const line = existsSync(steps) ? readFileSync(steps, 'utf8').split('\n')[n] : ''
  return (line || '').split(' ;; ').map((action) => action.trim())
}

function tokenUsage(used) {
  const part = Math.floor(used / 4)
  return { input_tokens: part, cache_creation_input_tokens: part, cache_read_input_tokens: used - 3 * part, output_tokens: part }
}

async function interactive() {
  const directory = join(process.env.LABDESK_DATA_DIR || process.cwd(), 'claude', 'fake-sessions')
  const file = arg('--session-id') || arg('--resume') ? join(directory, sessionId + '.json') : null
  if (!model || arg('--resume') && !existsSync(file) || arg('--session-id') && existsSync(file)) {
    send({ type: 'result', subtype: 'error_during_execution', is_error: true, result: 'No conversation found or session ID is already in use', session_id: sessionId })
    process.exitCode = 1
    return
  }
  const saved = file && existsSync(file) ? JSON.parse(readFileSync(file, 'utf8')) : {}
  let { previous, context = 0 } = saved
  let active
  const pending = new Map()
  const stream = (event) => send({ type: 'stream_event', parent_tool_use_id: null, session_id: sessionId, event })
  const assistant = (id, block, error) => {
    const usage = tokenUsage(block.type === 'tool_use' ? Math.max(0, context - 4) : context)
    active.calls.set(id, usage)
    send({ type: 'assistant', parent_tool_use_id: null, session_id: sessionId,
      message: { id, role: 'assistant', model, content: [block], usage }, error })
  }
  const user = (content, isReplay = false) => send({ type: 'user', session_id: sessionId, parent_tool_use_id: null,
    message: { role: 'user', content }, isReplay })
  const result = (text, error = false, aborted = false) => {
    const usage = tokenUsage(0)
    for (const call of active.calls.values()) {
      for (const key of Object.keys(usage)) usage[key] += call[key]
    }
    send({ type: 'result', subtype: error ? 'error_during_execution' : 'success', is_error: error, result: text,
      session_id: sessionId, usage, modelUsage: { [model]: { contextWindow } }, total_cost_usd: 0,
      permission_denials: [], ...(aborted ? { terminal_reason: 'aborted_streaming' } : {}) })
  }
  const control = (request_id, response, subtype = 'success') =>
    send({ type: 'control_response', response: { subtype, request_id, response } })

  function permission(name, input, tool_use_id, turn) {
    const request_id = randomUUID()
    return new Promise((resolve) => {
      pending.set(request_id, { resolve, turn })
      send({ type: 'control_request', request_id, request: {
        subtype: 'can_use_tool', tool_name: name, display_name: name, input, tool_use_id,
        description: input.file_path || input.command || name, permission_suggestions: [],
        ...(name.startsWith('mcp__') ? { mcp_server: { name: name.split('__')[1], source: 'dynamic' } } : {}),
      } })
    })
  }

  async function tool(turn, name, input, allowed) {
    const mcpServer = name.startsWith('mcp__') ? name.split('__')[1] : null
    if (configuredTools && !configuredTools.includes(name) && !Object.hasOwn(mcp?.mcpServers || {}, mcpServer)) {
      return 'unavailable tool: ' + name
    }
    const message = 'msg_' + randomUUID()
    const id = 'toolu_' + randomUUID()
    stream({ type: 'content_block_start', index: 0, content_block: { type: 'tool_use', id, name, input: {} } })
    stream({ type: 'content_block_delta', index: 0, delta: { type: 'input_json_delta', partial_json: JSON.stringify(input) } })
    assistant(message, { type: 'tool_use', id, name, input })
    stream({ type: 'content_block_stop', index: 0 })
    const response = await permission(name, input, id, turn)
    if (turn.interrupted) return ''
    stream({ type: 'message_stop' })
    const ok = response?.behavior === 'allow'
    log({ type: 'permission', name, input, allowed: ok })
    const output = ok ? allowed(response.updatedInput || input) : 'denied: ' + (response?.message || name)
    user([{ type: 'tool_result', tool_use_id: id, is_error: !ok, content: [{ type: 'text', text: output }] }])
    return output
  }

  async function answer(text, turn) {
    const servers = Object.keys(mcp?.mcpServers || {}).map((name) => ({ name, status: 'connected', source: 'dynamic' }))
    const init = { type: 'system', subtype: 'init', session_id: sessionId, tools: configuredTools ?? ['Bash', 'Write', 'Read'],
      mcp_servers: servers, model, permissionMode: mode, slash_commands: commands.map((c) => c.name),
      skills: helper ? [] : ['fake-skill'], plugins: [] }
    send(init)
    log(init)
    if (!loggedIn) {
      const message = 'Failed to authenticate: OAuth session expired'
      assistant('msg_' + randomUUID(), { type: 'text', text: message }, 'authentication_failed')
      result(message, true)
      return
    }
    const past = previous
    previous = text
    const compact = text.trim() === '/compact'
    const beforeCompact = context
    context = compact ? 10 : context + contextStep
    if (file && !argv.includes('--no-session-persistence')) {
      mkdirSync(directory, { recursive: true })
      writeFileSync(file, JSON.stringify({ previous, context }))
    }
    if (compact) {
      send({ type: 'system', subtype: 'compact_boundary', session_id: sessionId,
        compact_metadata: { pre_tokens: beforeCompact, post_tokens: context } })
      assistant('msg_' + randomUUID(), { type: 'thinking', thinking: '' })
      user('Fake compaction summary')
      user('<local-command-stdout>Compacted </local-command-stdout>', true)
      result('')
      return
    }
    if (helper === 'read' && text.includes('[fake-claude-review-fail]')) {
      result('fake Claude Code review failure', true)
      return
    }
    const reply = helper && helperAnswer(text, model)
    const rules = join(process.cwd(), 'WIKI_RULES.md')
    const keeper = !helper && /^📚 \[labdesk 위키 반영\]/m.test(text) && existsSync(rules)
      ? readFileSync(rules, 'utf8').match(/^<!-- fake-claude-keeper -->\r?\n([\s\S]*)/)?.[1].split(/\r?\n/) : null
    const steps = !reply && (!helper || helper === 'work') ? goalStep(text) : null
    const lines = keeper ?? steps ?? text.split(/\r?\n/)
    const markers = lines.map((line) => {
      if (steps) {
        const block = line.match(/^b (\S+) (.+)$/)
        if (block) return ['block', block[1], block[2]]
        const write = line.match(/^W ([^|]+)\|(.*)$/)
        if (write) return ['write', write[1], write[2]]
        const bash = line.match(/^B (.+)$/)
        if (bash) return ['run', bash[1]]
      }
      return line.match(/^\s*(run|write|shellwrite|mcp|user|connector|ask|fail):[ \t]*(.*)$/)?.slice(1)
    }).filter(Boolean)
    const details = []
    // Review prompts quote worker requests. Answer the review before interpreting any markers.
    for (const [action, raw, body] of reply ? [] : helper === 'work' || keeper || steps ? markers : markers.slice(-1)) {
      if (turn.interrupted) break
      const payload = raw.trim()
      switch (action) {
        case 'block':
          details.push('\n```' + payload + '\n' + body + '\n```\n')
          break
        case 'run':
          details.push(await tool(turn, 'Bash', { command: payload }, (input) => 'ran ' + input.command))
          break
        case 'write':
          details.push(await tool(turn, 'Write', { file_path: payload, content: body ?? 'written by fake Claude Code\n' }, (input) => {
            writeFileSync(input.file_path, input.content)
            return 'wrote ' + input.file_path
          }))
          break
        case 'shellwrite':
          details.push(await tool(turn, 'Bash', { command: `echo fake > ${JSON.stringify(payload)}` }, () => {
            writeFileSync(payload, 'written by fake Claude Code shell\n')
            return 'shell wrote ' + payload
          }))
          break
        case 'mcp':
          details.push(await tool(turn, 'mcp__labdesk__' + payload, {}, () => 'labdesk MCP allowed'))
          break
        case 'user':
          details.push(await tool(turn, 'mcp__matlab__' + payload, { fixture: true }, () => 'user MCP allowed'))
          break
        case 'connector':
          details.push(await tool(turn, 'mcp__claude_ai_Gmail__' + payload, { fixture: true }, () => 'connector allowed'))
          break
        case 'ask':
          details.push(await tool(turn, 'AskUserQuestion', { questions: [{ question: '예시 질문' }] }, () => 'question allowed'))
          break
        case 'fail':
          result(payload, true)
          return
      }
    }
    const slow = /\bslow\b/.test(text)
    const output = reply || ('claude-fake ' + model + ': ' + (steps || keeper ? details : [text, ...details]).join('\n')
      + (keeper ? '\nWIKI_RESULT: ok' : '')
      + (text.includes('recall previous') && past ? '\nPrevious: ' + past : '') + (slow ? ' slow response'.repeat(80) : ''))
    const message = 'msg_' + randomUUID()
    if (!turn.interrupted) {
      // The real CLI can emit separate full assistant lines for thinking and text.
      stream({ type: 'content_block_start', index: 0, content_block: { type: 'thinking', thinking: '' } })
      assistant(message, { type: 'thinking', thinking: '' })
      stream({ type: 'content_block_stop', index: 0 })
      stream({ type: 'content_block_start', index: 1, content_block: { type: 'text', text: '' } })
      if (!text.includes('full response only')) {
        const delay = Number(process.env.FAKE_CLAUDE_CHUNK_MS || (slow ? 30 : 0))
        for (const piece of Array.from(output.matchAll(/[\s\S]{1,20}/gu), (m) => m[0])) {
          if (delay) await sleep(delay)
          if (turn.interrupted) break
          stream({ type: 'content_block_delta', index: 1, delta: { type: 'text_delta', text: piece } })
        }
      }
    }
    if (turn.interrupted) {
      user('[Request interrupted by user]')
      result('', true, true)
    } else {
      assistant(message, { type: 'text', text: output })
      stream({ type: 'content_block_stop', index: 1 })
      stream({ type: 'message_stop' })
      result(output)
    }
  }

  for await (const line of createInterface({ input: process.stdin, crlfDelay: Infinity })) {
    let message
    try { message = JSON.parse(line) } catch { log({ type: 'malformed' }); continue }
    log(message)
    if (message.type === 'control_request') {
      const { request_id: id, request } = message
      if (request.subtype === 'initialize') {
        control(id, { commands, agents: [], models: catalog, account: { tokenSource: loggedIn ? 'oauth' : 'none', email: 'fixture@example.invalid' },
          claude_code_version: '2.1.316', current_permission_mode: mode })
      } else if (request.subtype === 'set_model') {
        const requested = resolveModel(request.model)
        if (requested) {
          model = requested
          control(id, { model })
          user('<local-command-stdout>Set model to ' + model + '</local-command-stdout>', true)
        } else control(id, { error: 'unknown model' }, 'error')
      } else if (request.subtype === 'set_permission_mode') {
        mode = request.mode
        control(id, { mode })
      } else if (request.subtype === 'interrupt') {
        if (active) active.interrupted = true
        control(id, { still_queued: [] })
        for (const [key, waiter] of pending) {
          if (waiter.turn !== active) continue
          pending.delete(key)
          waiter.resolve(null)
        }
      }
    } else if (message.type === 'control_response') {
      const waiter = pending.get(message.response.request_id)
      pending.delete(message.response.request_id)
      waiter?.resolve(message.response.response)
    } else if (message.type === 'user' && !active) {
      active = { interrupted: false, calls: new Map() }
      void answer(message.message.content, active).catch((err) => result(err.message, true)).finally(() => { active = null })
    }
  }
}
