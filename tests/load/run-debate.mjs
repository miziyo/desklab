// Isolated fake pi/agy runner. Usage: node tests/load/run-debate.mjs [m4-debate|ui-debate]
// Build the debug binaries first with cargo build --bins.
import { fork, spawn } from 'node:child_process'
import { once } from 'node:events'
import { closeSync, copyFileSync, mkdirSync, mkdtempSync, openSync } from 'node:fs'
import { createServer } from 'node:net'
import { delimiter, dirname, join } from 'node:path'
import { setTimeout as sleep } from 'node:timers/promises'
import { fileURLToPath } from 'node:url'

const test = process.argv[2] ?? 'm4-debate'
if (!['m4-debate', 'ui-debate'].includes(test)) throw new Error('expected m4-debate or ui-debate')
const repo = fileURLToPath(new URL('../../', import.meta.url))
const suffix = process.platform === 'win32' ? '.exe' : ''
const root = mkdtempSync(join(repo, 'target', test + '.'))
const dir = (name) => { const path = join(root, name); mkdirSync(path); return path }
const project = dir('project')
const outside = dir('outside')
const data = dir('data')
const profile = dir('profile')
const temp = dir('temp')
const labdesk = join(root, 'labdesk' + suffix)
const omp = join(root, 'omp' + suffix)
const serverLog = join(root, 'server.log')
const agyLog = join(root, 'agy.log')
for (const [source, dest] of [['labdesk', labdesk], ['labdesk-pi', join(root, 'labdesk-pi' + suffix)], ['fake-acp-agent', omp]]) {
  copyFileSync(join(repo, 'target', 'debug', source + suffix), dest)
}
const env = {
  ...process.env,
  PATH: [dirname(process.execPath), ...(suffix ? [join(process.env.SystemRoot, 'System32')] : ['/usr/bin', '/bin'])].join(delimiter),
  // The UI test loads puppeteer-core from the real home, like the other UI tests (read only).
  LABDESK_REAL_HOME: process.env.LABDESK_REAL_HOME ?? process.env.USERPROFILE ?? process.env.HOME,
  USERPROFILE: profile, APPDATA: profile, LOCALAPPDATA: profile, TEMP: temp, TMP: temp, TMPDIR: temp,
  LABDESK_TOOLS: dir('tools'), LABDESK_DEBATE_RETRY_MS: '750',
  LABDESK_PI_CLI: join(repo, 'crates/server/pi/fake-pi.mjs'), FAKE_PI_HOME: profile,
  LABDESK_AGY_CLI: join(repo, 'crates/server/agy/fake-agy.mjs'), FAKE_AGY_LOG: agyLog,
  FAKE_PI_MODELS: 'anthropic/claude-haiku-5-5,anthropic/claude-sonnet-5-5,anthropic/claude-opus-5-5,openai-codex/gpt-6.2-sol',
  FAKE_PI_CHUNK_MS: test === 'ui-debate' ? '150' : '50',
  FAKE_AGY_CHUNK_MS: test === 'ui-debate' ? '150' : '50',
}
const portProbe = createServer().listen(0, '127.0.0.1')
await once(portProbe, 'listening')
const { port } = portProbe.address()
await new Promise((resolve, reject) => portProbe.close((error) => error ? reject(error) : resolve()))
const base = 'http://127.0.0.1:' + port
const token = 'labdesk-isolated-debate-test'
let server
let exited
async function start() {
  const log = openSync(serverLog, 'a')
  try {
    server = spawn(labdesk, [
      '--port', String(port), '--project', project, '--data-dir', data, '--agent', omp,
      '--model', 'anthropic/claude-sonnet-5-5', '--no-tailscale-auth', '--token', token,
    ], { cwd: root, env, stdio: ['ignore', log, log], windowsHide: true })
    exited = once(server, 'exit').then(([code]) => code, (error) => error)
  } finally {
    closeSync(log)
  }
  for (let i = 0; i < 100; ++i) {
    const ready = await Promise.race([
      exited.then((code) => { throw new Error('labdesk exited: ' + code) }),
      fetch(base, { signal: AbortSignal.timeout(500), headers: { cookie: 'labdesk_token=' + token } })
        .then((response) => { response.body?.cancel(); return response.ok }, () => false),
    ])
    if (ready) return
    await sleep(100)
  }
  throw new Error('labdesk did not start; see ' + serverLog)
}
async function stop() {
  if (!server) return
  server.kill('SIGKILL')
  await exited
  server = null
}

try {
  await start()
  const child = fork(join(repo, 'tests', 'load', test + '.mjs'), [base, token, project, outside, data, serverLog, agyLog], {
    cwd: repo, env,
  })
  child.on('message', async (message) => {
    if (message !== 'restart') return
    try {
      await stop()
      await start()
      if (child.connected) child.send(null)
    } catch (e) {
      if (child.connected) child.send(String(e))
    }
  })
  const [code] = await once(child, 'exit')
  process.exitCode = code ?? 1
} finally {
  await stop()
  console.log('Test artifacts: ' + root)
}
