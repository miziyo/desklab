// Item 4-52: test app-server. Approval markers simulate tools without executing commands.
import { appendFileSync, existsSync, lstatSync, mkdirSync, readFileSync, realpathSync, writeFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { dirname, isAbsolute, join, relative, resolve, sep } from 'node:path'
import { randomUUID } from 'node:crypto'
import { createInterface } from 'node:readline'

const loggedIn = process.env.FAKE_CODEX_LOGGED_OUT !== '1'
const updateDir = process.env.FAKE_CODEX_UPDATE_DIR
const updated = updateDir && join(updateDir, 'codex.updated')
const version = process.env.FAKE_CODEX_VERSION ?? '0.0.0-fake'
const cmd = process.argv[2]
if (cmd === '--version') {
  const count = updated && existsSync(updated) ? Number(readFileSync(updated, 'utf8')) : 0
  const bumped = count ? version.replace(/^(\d+\.\d+\.)(\d+)/, (_, prefix, patch) => prefix + (Number(patch) + count)) : version
  console.log('codex-cli ' + bumped)
  process.exit(0)
}
if (cmd === 'update') {
  if (!updated) throw new Error('FAKE_CODEX_UPDATE_DIR is required for update')
  mkdirSync(updateDir, { recursive: true })
  const count = existsSync(updated) ? Number(readFileSync(updated, 'utf8')) : 0
  writeFileSync(updated, String(count + 1))
  process.exit(0)
}
if (cmd === 'login' && process.argv[3] === 'status') {
  console.log(loggedIn ? 'Logged in using ChatGPT' : 'Not logged in')
  process.exit(loggedIn ? 0 : 1)
}
if (cmd !== 'app-server') throw new Error('Unknown fake Codex command ' + cmd)

const dir = join(process.env.LABDESK_DATA_DIR, 'codex', 'fake-threads')
const log = process.env.FAKE_CODEX_LOG
const helper = process.env.LABDESK_CODEX_HELPER
const chunkMs = Number(process.env.FAKE_CODEX_CHUNK_MS ?? 5)
const models = (process.env.FAKE_CODEX_MODELS ?? 'gpt-6.2-sol,gpt-6.2-astra,gpt-6-luna').split(',')
  .map((id, i) => ({ id, displayName: id, description: 'Fake Codex model', hidden: false, isDefault: i === 0,
    defaultReasoningEffort: 'medium',
    supportedReasoningEfforts: ['low', 'medium', 'high', 'xhigh', 'max'].map((reasoningEffort) => ({ reasoningEffort })) }))
mkdirSync(dir, { recursive: true })

const threads = new Map()
const running = new Map()
const approvals = new Map()
const send = (o) => process.stdout.write(JSON.stringify(o) + '\n')
const reply = (id, result) => send({ id, result })
const fail = (id, message) => send({ id, error: { code: -32000, message } })
const event = (method, params) => send({ method, params })
const sleep = (ms) => new Promise((done) => setTimeout(done, ms))
const record = (msg) => {
  if (log) appendFileSync(log, JSON.stringify({ pid: process.pid, bridgePid: process.ppid, helper, ...msg }) + '\n')
}
const save = (thread) => {
  if (!thread.ephemeral) writeFileSync(join(dir, thread.id + '.json'), JSON.stringify(thread))
}

const itemEvent = (turn, method, item) => event(method, { threadId: turn.threadId, turnId: turn.id, item })
function finish(turn, status, error = null) {
  if (running.get(turn.threadId) !== turn) return
  running.delete(turn.threadId)
  for (const [id, approval] of approvals) {
    if (approval.turn === turn) {
      approvals.delete(id)
      approval.done({ decision: 'cancel' })
    }
  }
  event('turn/completed', { threadId: turn.threadId, turn: { id: turn.id, status, error } })
}

function approve(turn, method, itemId, details) {
  const id = 'approval-' + randomUUID()
  return new Promise((done) => {
    approvals.set(id, { turn, done })
    send({ id, method, params: { threadId: turn.threadId, turnId: turn.id, itemId, ...details } })
  })
}

function inside(path, root) {
  const rel = relative(root, path)
  return rel === '' || (!isAbsolute(rel) && rel !== '..' && !rel.startsWith('..' + sep))
}

function realLocation(path) {
  try { return realpathSync(path) } catch (e) {
    if (e.code !== 'ENOENT' || dirname(path) === path || lstatSync(path, { throwIfNoEntry: false })) throw e
    return join(realLocation(dirname(path)), relative(dirname(path), path))
  }
}

const helperAnswers = [
  ['<<LABDESK-DELEGATE-REVIEW>>', { verdict: 'pass', why: 'fake codex pass', points: [] }],
  ['<<LABDESK-GOAL-GATE>>', { kind: 'outcome', shortcuts: [], movable: true, verdict: 'ok', why: 'fake codex gate ok', fix: '' }],
  ['<<LABDESK-GOAL-PROPOSE>>', { proposals: [1, 2, 3].map((n) => ({ hypothesis: `fake codex proposal ${n}`,
    mechanism: `m${n}`, param: `p${n}`, why_new: `n${n}` })) }],
  ['<<LABDESK-GOAL-REDEFINE>>', { issues: ['fake codex issue'], objective: 'fake codex objective', eval_note: 'fake codex note' }],
  ['<<LABDESK-GOAL-REVIEW>>', { verdict: 'pass', why: 'fake codex pass' }],
  ['<<LABDESK-DREAM-EXTRACT>>', { memories: [], wiki: [] }],
  ['<<LABDESK-DREAM-JUDGE>>', { ops: [] }],
  ['<<LABDESK-DRIVE-TIDY>>', { items: [] }],
]

function helperAnswer(text, model) {
  if (text.startsWith('[labdesk 토론 심판]')) {
    return `codex-fake ${model}\n## 맞는 점\n확인했습니다.\n## 틀린 점\n근거가 부족합니다.\n## 고친 답\n근거를 덧붙입니다.`
  }
  if (text.startsWith('[labdesk 토론]')) {
    const turn = Number(text.match(/^턴: (\d+)\//m)?.[1])
    const agreeAt = Number(text.match(/\[fake-debate-agree-at:(\d+)\]/)?.[1] ?? process.env.FAKE_DEBATE_AGREE_AT)
    return `codex-fake ${model} 토론 ${turn}턴` + (turn >= agreeAt ? '\n더 반대할 점 없음.' : '')
  }
  const answer = helperAnswers.find(([key]) => text.startsWith(key))
  if (answer) return JSON.stringify(answer[1])
  if (text.includes('<<LABDESK-GOAL-PAIRS>>')) {
    const n = (text.match(/번 쌍/g) || []).length
    return JSON.stringify({ picks: Array.from({ length: n }, (_, i) => ({ pair: i + 1, better: 'same', why: 'fake codex' })) })
  }
  if (text.startsWith('Rewrite the user\'s input')) {
    return 'codex-fake ' + (text.match(/\n<input>\n([\s\S]*)\n<\/input>$/)?.[1] ?? '')
  }
  if (text.includes('\n<transcript>\n')) return '판정: 문제 없음\nfake codex pass'
  return null
}

// Item 4-52: share fake pi's script format for a main turn and its candidate workers.
function goalStep(text) {
  const dir = [...text.matchAll(/\[goal-fake:([^\]]+)\]/g)].map((m) => m[1]).find((d) => existsSync(join(d, 'steps.txt')))
  if (!dir) return null
  const worker = text.match(/· 후보 (c[123])\n너는 이 후보/)?.[1]
  const steps = join(dir, worker ? `steps-${worker}.txt` : 'steps.txt')
  const counter = join(dir, worker ? `step-${worker}` : 'step')
  const n = Number(existsSync(counter) ? readFileSync(counter, 'utf8') : 0) || 0
  writeFileSync(counter, String(n + 1))
  const lines = existsSync(steps) ? readFileSync(steps, 'utf8').split('\n') : []
  return (lines[n] || '').split(' ;; ').map((line) => line.trim())
}

async function run(turn, thread, params) {
  const text = params.input.filter((v) => v.type === 'text').map((v) => v.text).join('\n')
  if (helper === 'read' && text.includes('[fake-codex-review-fail]')) {
    return finish(turn, 'failed', { message: 'fake Codex review failure' })
  }
  const plan = params.sandboxPolicy?.type === 'readOnly'
  const answer = ['tools-off', 'read'].includes(helper) ? helperAnswer(text, thread.model) : null
  const canWrite = (path) => {
    if (params.sandboxPolicy?.type === 'dangerFullAccess') return true
    const target = realLocation(path)
    return inside(target, realpathSync(thread.cwd)) ||
      (!params.sandboxPolicy?.excludeTmpdirEnvVar && inside(target, realpathSync(tmpdir())))
  }
  const rules = join(thread.cwd, 'WIKI_RULES.md')
  const keeper = !helper && /^📚 \[labdesk 위키 반영\]/m.test(text) && existsSync(rules)
    ? readFileSync(rules, 'utf8').match(/^<!-- fake-codex-keeper -->\r?\n([\s\S]*)/)?.[1].split(/\r?\n/) : null
  const steps = !helper || helper === 'work' ? goalStep(text) : null
  const lines = answer !== null || helper === 'tools-off' ? [] : keeper ?? steps ?? text.split(/\r?\n/)
  let used = 900
  let marker = ''
  for (const line of lines) {
    const block = steps && line.match(/^b (\S+) (.+)$/)
    if (block) {
      marker += '\n```' + block[1] + '\n' + block[2] + '\n```\n'
      continue
    }
    if (keeper && /^usage: \d+$/.test(line)) used = Number(line.slice(7))
    const escalation = line.match(/^escalate: (.+)$/)?.[1]
    const shellPath = line.match(/^shellwrite: (.+)$/)?.[1]
    const command = shellPath ? "Set-Content -LiteralPath '" + shellPath.replaceAll("'", "''") + "' -Value 'fake Codex shell'"
      : escalation ?? line.match(/^run: (.+)$/)?.[1]
    const scriptedWrite = steps && line.match(/^W ([^|]+)\|(.*)$/)
    const path = scriptedWrite?.[1] ?? line.match(/^write: (.+)$/)?.[1]
    const error = line.match(/^fail: (.+)$/)?.[1]
    if (error) {
      event('error', { threadId: thread.id, turnId: turn.id, willRetry: false, error: { message: error } })
      return finish(turn, 'failed', { message: error })
    }
    if (command) {
      const item = { id: randomUUID(), type: 'commandExecution', command, cwd: thread.cwd, status: 'inProgress' }
      itemEvent(turn, 'item/started', item)
      const details = { command, cwd: thread.cwd }
      if (escalation) details.reason = `May I run ${command} outside the sandbox?`
      const allowed = !plan && (await approve(turn, 'item/commandExecution/requestApproval', item.id, details)).decision === 'accept'
      if (running.get(thread.id) !== turn) return
      if (allowed && shellPath) {
        const file = resolve(thread.cwd, shellPath)
        if (!canWrite(file)) {
          itemEvent(turn, 'item/completed', { ...item, status: 'failed', aggregatedOutput: 'Access denied', exitCode: 1 })
          marker += '\nshell write blocked by workspace sandbox'
          continue
        }
        mkdirSync(dirname(file), { recursive: true })
        writeFileSync(file, 'fake Codex shell\n')
      }
      itemEvent(turn, 'item/completed', { ...item, status: allowed ? 'completed' : 'declined',
        aggregatedOutput: allowed ? 'fake output' : 'declined', exitCode: allowed ? 0 : null })
      if (escalation) {
        const result = allowed ? 'escalated ran' : 'escalation declined'
        record({ method: 'fake/escalation', params: { threadId: turn.threadId, command, result } })
        marker += '\n' + result + ': ' + command
      } else {
        marker += allowed ? '\nran ' + command + ' -> fake output' : '\ncommand declined'
      }
    }
    if (path) {
      const file = resolve(thread.cwd, path)
      const item = { id: randomUUID(), type: 'fileChange', status: 'inProgress', changes: [{ path: file, kind: { type: 'add' }, diff: '+fake Codex' }] }
      // Send the approval first to exercise matching the paths by item ID.
      const permission = plan ? Promise.resolve({ decision: 'decline' }) : approve(turn, 'item/fileChange/requestApproval', item.id, { grantRoot: null })
      itemEvent(turn, 'item/started', item)
      const allowed = (await permission).decision === 'accept'
      if (running.get(thread.id) !== turn) return
      if (allowed) {
        if (!canWrite(file)) {
          itemEvent(turn, 'item/completed', { ...item, status: 'failed' })
          return finish(turn, 'failed', { message: 'Access denied by workspace sandbox' })
        }
        mkdirSync(dirname(file), { recursive: true })
        writeFileSync(file, scriptedWrite?.[2] ?? 'fake Codex\n')
      }
      itemEvent(turn, 'item/completed', { ...item, status: allowed ? 'completed' : 'declined' })
      marker += allowed ? '\nwrote ' + path : '\nwrite declined'
    }
  }
  const reason = { id: randomUUID(), type: 'reasoning', summary: ['fake reasoning'] }
  itemEvent(turn, 'item/started', reason)
  event('item/reasoning/summaryTextDelta', { threadId: thread.id, turnId: turn.id, itemId: reason.id, summaryIndex: 0, delta: reason.summary[0] })
  itemEvent(turn, 'item/completed', reason)
  // Do not echo the round's example blocks before the scripted blocks.
  const item = { id: randomUUID(), type: 'agentMessage', text: answer ?? (keeper ? marker + '\nWIKI_RESULT: ok'
    : 'codex-fake ' + thread.model + ':' + (steps ? '' : ' ' + text) + marker) }
  const slow = /\bslow\b/.test(text)
  if (slow) item.text += ' ' + 'still running '.repeat(150)
  itemEvent(turn, 'item/started', { ...item, text: '' })
  for (const delta of item.text.match(/[\s\S]{1,32}/g) || []) {
    await sleep(slow ? Math.max(chunkMs, 75) : chunkMs)
    if (running.get(thread.id) !== turn) return
    event('item/agentMessage/delta', { threadId: thread.id, turnId: turn.id, itemId: item.id, delta })
  }
  itemEvent(turn, 'item/completed', item)
  event('thread/tokenUsage/updated', { threadId: thread.id, turnId: turn.id,
    tokenUsage: { last: { totalTokens: used }, modelContextWindow: Math.max(120000, used + 10000) } })
  finish(turn, 'completed')
}

function request({ id, method, params: p = {} }) {
  switch (method) {
    case 'initialize': return reply(id, { userAgent: 'fake-codex' })
    case 'initialized': return
    case 'account/read': return reply(id, { account: loggedIn ? { type: 'chatgpt' } : null, requiresOpenaiAuth: true })
    case 'model/list': return reply(id, { data: models, nextCursor: null })
    case 'skills/list': return reply(id, { data: p.cwds.map((cwd) => ({
      cwd, errors: [], skills: [
        { name: 'fake-skill', description: 'Full fake skill description', shortDescription: 'Short fake skill',
          interface: { shortDescription: 'Fake project skill' }, path: join(cwd, '.agents', 'skills', 'fake-skill', 'SKILL.md'),
          enabled: true, scope: 'repo' },
        { name: 'disabled-skill', description: 'Disabled', path: join(cwd, 'disabled', 'SKILL.md'), enabled: false, scope: 'user' },
      ],
    })) })
    case 'config/read': return reply(id, { config: { mcp_servers: { matlab: { command: 'matlab' } } } })
    case 'mcpServerStatus/list': return reply(id, { data: ['matlab', 'codex_apps'].map((name) => ({ name })), nextCursor: null })
    case 'thread/start':
    case 'thread/resume': {
      if (!loggedIn) return fail(id, 'Codex is signed out')
      const resume = method === 'thread/resume'
      if (resume && !/^[0-9a-f-]+$/i.test(p.threadId)) return fail(id, 'Invalid thread ID')
      if (!resume && Object.hasOwn(p.config?.mcp_servers ?? {}, 'codex_apps')) {
        return fail(id, 'failed to load configuration: invalid transport in `mcp_servers.codex_apps`')
      }
      const thread = resume ? JSON.parse(readFileSync(join(dir, p.threadId + '.json'), 'utf8'))
        : { id: randomUUID(), ephemeral: p.ephemeral === true }
      thread.cwd = p.cwd || thread.cwd
      thread.model = p.model || thread.model || models[0].id
      if (!models.some((m) => m.id === thread.model)) return fail(id, 'Unknown model ' + thread.model)
      threads.set(thread.id, thread)
      save(thread)
      return reply(id, { thread, model: thread.model })
    }
    case 'thread/unsubscribe':
      threads.delete(p.threadId)
      return reply(id, { status: 'unsubscribed' })
    case 'turn/start':
    case 'thread/compact/start': {
      const thread = threads.get(p.threadId)
      if (!loggedIn || !thread) return fail(id, !loggedIn ? 'Codex is signed out' : 'Unknown thread')
      if (running.has(p.threadId)) return fail(id, 'Thread is busy')
      if (p.model && !models.some((m) => m.id === p.model)) return fail(id, 'Unknown model ' + p.model)
      if (p.model) thread.model = p.model
      save(thread)
      const turn = { threadId: p.threadId, id: randomUUID() }
      running.set(p.threadId, turn)
      const wireTurn = { id: turn.id, status: 'inProgress', error: null }
      const compact = method === 'thread/compact/start'
      reply(id, compact ? {} : { turn: wireTurn })
      event('turn/started', { threadId: p.threadId, turn: wireTurn })
      if (compact) {
        event('thread/compacted', { threadId: p.threadId, turnId: turn.id })
        finish(turn, 'completed')
      } else {
        for (const skill of p.input?.filter((item) => item.type === 'skill') ?? []) {
          record({ method: 'fake/skill', params: { threadId: p.threadId, ...skill } })
        }
        run(turn, thread, p).catch((e) => finish(turn, 'failed', { message: e.message }))
      }
      return
    }
    case 'turn/interrupt': {
      const turn = running.get(p.threadId)
      reply(id, {})
      if (turn?.id === p.turnId) finish(turn, 'interrupted')
      return
    }
    default: return fail(id, 'Unknown method ' + method)
  }
}

createInterface({ input: process.stdin }).on('line', (line) => {
  let msg
  try {
    msg = JSON.parse(line)
    // The raw thread and turn params include config, sandbox, approval policy and effort.
    record(msg)
    if (msg.method) request(msg)
    else if (approvals.has(msg.id)) {
      const approval = approvals.get(msg.id)
      approvals.delete(msg.id)
      approval.done(msg.result || { decision: 'cancel' })
    }
  } catch (e) {
    if (msg?.id != null) fail(msg.id, e.message)
  }
})
