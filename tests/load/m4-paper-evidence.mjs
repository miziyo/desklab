// Item 4-61 stages 2–4. Run with node tests/load/m4-paper-evidence.mjs after cargo build.
// Owns its debug server, fake agent, project and data directory.
import { spawn } from 'node:child_process'
import { createHash, randomBytes } from 'node:crypto'
import { once } from 'node:events'
import { chmodSync, existsSync, mkdirSync, mkdtempSync, readFileSync, readdirSync, realpathSync, renameSync, rmSync, utimesSync, writeFileSync } from 'node:fs'
import { createServer as createTcpServer } from 'node:net'
import { createServer } from 'node:http'
import { dirname, join, resolve } from 'node:path'
import { fileURLToPath } from 'node:url'
import { crc32 } from 'node:zlib'

const target = fileURLToPath(new URL('../../target/', import.meta.url))
const suffix = process.platform === 'win32' ? '.exe' : ''
const bin = join(target, 'debug', 'labdesk' + suffix)
const fake = join(target, 'debug', 'fake-acp-agent' + suffix)
const fixture = mkdtempSync(join(target, 'm4-paper-evidence-'))
const data = join(fixture, 'data')
const project = join(fixture, 'project')
const profile = join(fixture, 'profile')
const log = join(fixture, 'push.jsonl')
const wiki = join(fixture, 'wiki')
const inbox = join(fixture, 'inbox')
for (const dir of [data, project, profile, wiki, inbox]) mkdirSync(dir)
mkdirSync(join(wiki, 'pages'))
writeFileSync(join(wiki, 'index.md'), '# Temporary research wiki\n')
// Item 4-62 stage 2: inbox events go only to a wiki with its rules and tools.
mkdirSync(join(wiki, 'tools'))
for (const f of ['WIKI_RULES.md', 'tools/check_wiki.py', 'tools/wiki_inbox.py']) writeFileSync(join(wiki, f), '# fixture\n')
writeFileSync(join(wiki, 'pages', 'catalog.md'), 'The LabFixtureRobot measurements were recorded earlier.\n')
writeFileSync(join(data, 'settings.json'), JSON.stringify({ fileHistory: false, memory: false, wiki: { dir: wiki, inbox } }))
const token = randomBytes(24).toString('hex')
const sleep = (ms) => new Promise((done) => setTimeout(done, ms))
const failures = []
const check = (ok, what) => {
  what = what.replaceAll(key, '<test key>')
  if (!ok) failures.push(what)
  console.log((ok ? 'ok   ' : 'FAIL ') + what)
}
const waitFor = async (read, what, ms = 15000) => {
  const deadline = Date.now() + ms
  do {
    const value = read()
    if (value) return value
    await sleep(20)
  } while (Date.now() < deadline)
  throw new Error('timeout waiting for ' + what)
}

const listener = createTcpServer()
await new Promise((done, fail) => listener.once('error', fail).listen(0, '127.0.0.1', done))
const port = listener.address().port
await new Promise((done) => listener.close(done))
const base = 'http://127.0.0.1:' + port
const key = 'local-fixture-' + randomBytes(16).toString('hex')
const digest = (data) => createHash('sha256').update(data).digest('hex')
const limitation = 'The central limitation is that the sensor observations all came from one laboratory.'
const reported = 'The reported mean absolute error was 0.41 cycles across twenty trials.'
const format = 'Submit each numbered figure with a separate caption and cite every figure in the main text.'
const htmlQuote = 'Models & baselines use “held-out” data — always record results.'
const marker = 'UNREPORTED-HOLDOUT-STDOUT-MARKER'
const guideText = format + '\n' + 'Local submission instructions describe references and main text. '.repeat(12)
const guides = join(data, 'journal-guides')
mkdirSync(guides)
writeFileSync(join(guides, 'local-journal.txt'), guideText)
writeFileSync(join(guides, 'local-journal.json'), JSON.stringify({
  url: 'http://127.0.0.1/guide', saved_at: '2026-12-13', sha256_text: digest(guideText),
}))
writeFileSync(join(data, 'elsevier-api-key.txt'), '\n' + key + '\n')
const ego = join(fixture, process.platform === 'win32' ? 'ego.cmd' : 'ego')
const egoLog = join(fixture, 'ego.jsonl')
const fakeEgo = fileURLToPath(new URL('./fixtures/fake-paper-ego.mjs', import.meta.url))
const shellQuote = (s) => "'" + s.replaceAll("'", "'\\''") + "'"
const launcher = (path, script) => {
  writeFileSync(path, process.platform === 'win32'
    ? '@"' + process.execPath + '" "' + script + '" %*\r\n'
    : '#!/bin/sh\nexec ' + shellQuote(process.execPath) + ' ' + shellQuote(script) + ' "$@"\n')
  if (process.platform !== 'win32') chmodSync(path, 0o755)
}
launcher(ego, fakeEgo)
// Git's Windows pdftotext can crash in the sandbox. Still exercise the actual file conversion call.
const converter = join(fixture, process.platform === 'win32' ? 'pdftotext.cmd' : 'pdftotext')
launcher(converter, fileURLToPath(new URL('./fixtures/fake-paper-pdftotext.mjs', import.meta.url)))
const pandoc = join(fixture, process.platform === 'win32' ? 'pandoc.cmd' : 'pandoc')
writeFileSync(pandoc, process.platform === 'win32' ? '@exit /b 0\r\n' : '#!/bin/sh\nexit 0\n')
if (process.platform !== 'win32') chmodSync(pandoc, 0o755)

// Generate a one-page PDF with a literal line-ending hyphen and a valid byte-offset xref.
const protocol = 'The protocol records all samples and compares the baseline with the experiment.'
function makePdf(protocolLines = 5) {
  const lines = ['The central limita-', 'tion is that the sensor observations all came from one laboratory.', reported,
    ...Array(protocolLines).fill(protocol)]
  const body = 'BT /F1 11 Tf 14 TL 50 740 Td\n' + lines.map((line) => '(' + line + ') Tj T*').join('\n') + '\nET\n'
  const objects = ['<< /Type /Catalog /Pages 2 0 R >>', '<< /Type /Pages /Count 1 /Kids [3 0 R] >>',
    '<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << /Font << /F1 4 0 R >> >> /Contents 5 0 R >>',
    '<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>',
    '<< /Length ' + body.length + ' >>\nstream\n' + body + 'endstream']
  let pdf = '%PDF-1.4\n'
  const offsets = []
  for (const object of objects) {
    offsets.push(pdf.length)
    pdf += offsets.length + ' 0 obj\n' + object + '\nendobj\n'
  }
  const xref = pdf.length
  pdf += 'xref\n0 6\n0000000000 65535 f \n'
  for (const offset of offsets) pdf += String(offset).padStart(10, '0') + ' 00000 n \n'
  return Buffer.from(pdf + 'trailer\n<< /Root 1 0 R /Size 6 >>\nstartxref\n' + xref + '\n%%EOF\n', 'ascii')
}

const pdf = makePdf()
const submissionPdf = makePdf(26)
const submissionWords = 1 + (limitation + ' ' + reported + ' ' + Array(26).fill(protocol).join(' ')).split(/\s+/).length

function makeDocx() {
  const name = Buffer.from('word/document.xml')
  const xml = Buffer.from('<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body/></w:document>')
  const local = Buffer.alloc(30)
  local.writeUInt32LE(0x04034b50)
  local.writeUInt16LE(20, 4)
  local.writeUInt32LE(crc32(xml), 14)
  local.writeUInt32LE(xml.length, 18)
  local.writeUInt32LE(xml.length, 22)
  local.writeUInt16LE(name.length, 26)
  const entry = Buffer.alloc(46)
  entry.writeUInt32LE(0x02014b50)
  entry.writeUInt16LE(20, 4)
  entry.writeUInt16LE(20, 6)
  entry.writeUInt32LE(crc32(xml), 16)
  entry.writeUInt32LE(xml.length, 20)
  entry.writeUInt32LE(xml.length, 24)
  entry.writeUInt16LE(name.length, 28)
  const end = Buffer.alloc(22)
  end.writeUInt32LE(0x06054b50)
  end.writeUInt16LE(1, 8)
  end.writeUInt16LE(1, 10)
  end.writeUInt32LE(entry.length + name.length, 12)
  end.writeUInt32LE(local.length + name.length + xml.length, 16)
  return Buffer.concat([local, name, xml, entry, name, end])
}
const hits = []
const http = createServer((req, res) => {
  const hasKey = req.headers['x-els-apikey'] === key
  hits.push({ path: req.url, hasKey, keyInUrl: req.url.includes(key), userAgent: req.headers['user-agent'] })
  if (req.url === '/pdf') {
    res.writeHead(200, { 'Content-Type': 'application/pdf' }).end(pdf)
  } else if (req.url === '/html') {
    res.writeHead(200, { 'Content-Type': 'text/html' }).end('<p>Models &amp; baselines use &ldquo;held-out&rdquo; data &mdash; always record results.</p>' +
      '<script>THIS_SCRIPT_MUST_DISAPPEAR</script><div>' + 'The protocol uses reproducible samples and measured quantities. '.repeat(12) + '</div>')
  } else if (['/blocked', '/bot', '/blocked-again'].includes(req.url)) {
    res.writeHead(403, { 'Content-Type': 'text/html' }).end('<p>Access denied</p>')
  } else if (req.url === '/thin') {
    res.writeHead(200, { 'Content-Type': 'text/plain' }).end('Two words')
  } else if (req.url === '/article') {
    res.writeHead(200, { 'Content-Type': 'text/plain' }).end(limitation + '\n' + reported + '\n' + 'A local source describes the experimental protocol and evaluation. '.repeat(10))
  } else if (req.url === '/content/article/doi/10.1016/local.fixture?httpAccept=text/plain' && hasKey) {
    res.writeHead(200, { 'Content-Type': 'text/plain' }).end('The fake Elsevier API returned the full local paper. '.repeat(12))
  } else {
    res.writeHead(404).end()
  }
})
const proxyAttempts = []
http.on('connect', (req, socket) => {
  proxyAttempts.push(req.url)
  socket.end('HTTP/1.1 502 Test has no outbound network\r\nConnection: close\r\n\r\n')
})
await new Promise((done, fail) => http.once('error', fail).listen(0, '127.0.0.1', done))
const local = 'http://127.0.0.1:' + http.address().port
const workerModel = 'anthropic/claude-haiku-5-5'
const reviewModel = 'openai-codex/gpt-6.2-sol'

let child, exited, output = ''
const sockets = new Set()
const received = []
const startServer = async () => {
  child = spawn(bin, ['--port', String(port), '--token', token, '--no-tailscale-auth',
    '--agent', fake, '--data-dir', data, '--project', project, '--model', workerModel], {
    stdio: ['ignore', 'pipe', 'pipe'], windowsHide: true,
    env: { ...Object.fromEntries(Object.entries(process.env).filter(([k]) => !/^(path|(http|https|all|no)_proxy)$/i.test(k))),
      PATH: fixture + (process.platform === 'win32' ? ';' : ':') + process.env.PATH,
      USERPROFILE: profile, LOCALAPPDATA: profile, APPDATA: profile,
      LABDESK_HARNESS_TEST: profile, LABDESK_HIDE_HARNESSES: 'pi,agy,codex,claude', LABDESK_NO_KEEPER: '1',
      LABDESK_PUSH_LOG: log, LABDESK_ELSEVIER_API: local,
      LABDESK_EGO_BROWSER: ego, LABDESK_FAKE_EGO_LOG: egoLog, LABDESK_PAPER_WAIT_MS: '2000',
      http_proxy: local, https_proxy: local, all_proxy: local, no_proxy: '127.0.0.1,localhost',
      FAKE_ACP_CHUNKS: '2', FAKE_ACP_CHUNK_MS: '5', FAKE_ACP_MODELS: [workerModel, reviewModel].join(',') },
  })
  exited = once(child, 'exit')
  exited.catch(() => {})
  for (const stream of [child.stdout, child.stderr]) {
    stream.on('data', (chunk) => { output += chunk })
  }
  await Promise.race([waitFor(() => output.includes('listening on'), 'server'), exited.then(() => {
    throw new Error('debug server exited before listening')
  })])
}
const stopServer = async () => {
  for (const ws of sockets) ws.close()
  sockets.clear()
  if (child && child.exitCode === null && child.signalCode === null) child.kill()
  if (exited) await exited.catch(() => {})
  output = ''
}

const event = (kind, pred = () => true) => (f) => f.type === 'event' && f.event.kind === kind && pred(f.event)
const paperStart = event('system', (e) => e.body.source === 'paper_run' && !e.body.end)
const paperEnd = event('system', (e) => e.body.source === 'paper_run' && e.body.end)
const step = event('user', (e) => e.clientId?.startsWith('prun-'))
const turnEnd = (id) => event('turn_end', (e) => e.body.clientId === id)
const answerHas = (phrase) => event('assistant', (e) => e.body.text?.includes(phrase))
const connect = async () => {
  const ws = new WebSocket(base.replace('http:', 'ws:') + '/ws', { headers: { cookie: `labdesk_token=${token}` } })
  sockets.add(ws)
  const frames = []
  ws.onmessage = (m) => {
    const frame = JSON.parse(m.data)
    frames.push(frame)
    if (frame.type === 'event' || frame.type === 'ack') received.push(frame)
  }
  await new Promise((done, fail) => {
    const timer = setTimeout(() => fail(new Error('websocket open timeout')), 5000)
    ws.onopen = () => { clearTimeout(timer); done() }
    ws.onerror = () => { clearTimeout(timer); fail(new Error('websocket failed')) }
  })
  const send = (f) => ws.send(JSON.stringify(f))
  const until = (pred, what, from = 0) => waitFor(() => frames.slice(from).find(pred), what)
  const open = (session) => {
    const from = frames.length
    send({ type: 'open', session })
    return until((f) => f.type === 'hello' && f.session.id === session, 'open ' + session, from)
  }
  const create = async () => {
    const from = frames.length
    send({ type: 'new_session', project: 0 })
    const { session } = await until((f) => f.type === 'created', 'new session', from)
    await open(session)
    return session
  }
  return { frames, send, until, open, create }
}
const user = (c, session, id, text) => c.send({ type: 'send', session, client_id: id, text })
const mcp = (name, args) => `m ${name} ${JSON.stringify(args)}`
const report = (note, fields = {}) => mcp('paper_step', { note, ...fields })
const scenario = (name, hours, steps) => {
  const dir = join(project, name)
  mkdirSync(dir)
  const text = `논문 끝까지 써 [goal-fake:${dir}]`
  writeFileSync(join(dir, 'steps.txt'), [mcp('start_paper_run', { text, hours }), ...steps].join('\n') + '\n')
  return { dir, text }
}
const statePath = (id) => join(data, 'paper-runs', id, 'state.json')
const readState = (id) => JSON.parse(readFileSync(statePath(id), 'utf8'))
const pushes = () => existsSync(log) ? readFileSync(log, 'utf8').trim().split('\n').filter(Boolean).map(JSON.parse) : []
const expectPush = async (session, from, kind) => {
  const expected = `🔬 자동 연구 끝: ${kind}`
  await waitFor(() => pushes().slice(from).some((p) => p.session === session && p.body === expected), expected)
  const seen = pushes().slice(from).filter((p) => p.session === session)
  check(seen.length === 1 && seen[0].tag === 'paper-run-' + session, 'one paper run push (' + JSON.stringify(seen) + ')')
}
const evidenceDir = (id) => join(dirname(statePath(id)), 'evidence')
const source = (args) => mcp('paper_source', args)
const judge = (id) => mcp('paper_judge', { criteria: id })
const claim = (kind, fields) => mcp('paper_claim', { action: 'add', kind, ...fields })
const remove = (row) => mcp('paper_claim', { action: 'delete', row })
const commands = (...actions) => actions.join(' ;; ')
const write = (path, text) => 'w ' + path + '|' + text
const paperCheck = mcp('paper_check', {})
const guide = claim('guide', { sentence: 'The journal requires separate numbered figure captions.', source: 's2', quote: format })
const submit = (manuscript, fields = {}) => mcp('paper_submit', {
  journal: 'Fixture Journal', guide: 's2', manuscript: 'package-fixture/' + manuscript,
  pdf: 'package-fixture/long.pdf', report: 'package-fixture/agent-report.md',
  figures: ['package-fixture/chart.png'], code: ['package-fixture/reproduce'], ...fields,
})
const submissionFolder = (id, n) => join(evidenceDir(id), 'submission', String(n))
const claimsTable = (id) => readFileSync(join(evidenceDir(id), 'claims-table.md'), 'utf8')
const criterion = (paths, fields = {}) => ({
  question: 'Can the estimate improve on the baseline?', claim: 'The held-out score is better than the baseline.',
  limitQuote: { source: 's1', text: limitation },
  reportedQuote: { source: 's1', text: reported },
  holdout: { name: 'fixture holdout', path: paths.holdout },
  command: 'node "' + paths.script + '" {holdout}', scripts: [paths.script],
  pass: [{ value: 'score', op: '<', than: 'baseline' }], ...fields,
})
const lock = (paths, fields) => mcp('paper_lock', criterion(paths, fields))
const dataCheck = (question, name, path, fields) => mcp('paper_data', { question, datasets: [{ name, path }], ...fields })
const result = (paths, criteria = 'q1', arg = '"' + paths.input + '"') => claim('result', {
  criteria, sentence: 'The reported estimate improves on the baseline.',
  command: 'node "' + paths.script + '" ' + arg, inputs: [paths.input],
  pass: [{ value: 'score', op: '<=', than: 1 }],
})
const goodScript = "if (process.env.LABDESK_SEED !== '0' || process.env.PYTHONHASHSEED !== '0' || !require('node:fs').existsSync(process.argv[2])) process.exit(2); console.log('score=1'); console.log('baseline=2')"
const fixtureFiles = (name, root = project) => {
  const dir = join(root, name + '-files')
  mkdirSync(dir)
  const paths = { script: join(dir, 'judge.cjs'), holdout: join(dir, 'holdout.csv'), input: join(dir, 'input.txt') }
  writeFileSync(paths.script, goodScript)
  writeFileSync(paths.holdout, 'locked holdout')
  utimesSync(paths.holdout, new Date(2020, 0, 1), new Date(2020, 0, 1))
  writeFileSync(paths.input, 'table input')
  return paths
}
const fileList = (dir) => readdirSync(dir, { withFileTypes: true }).flatMap((e) => {
  const path = join(dir, e.name)
  return e.isDirectory() ? fileList(path) : [path]
})
const replies = (frame, name) => frame.event.body.text.split('\n').filter((line) => line.startsWith('mcp ' + name + ' '))
const oneReply = (frame, name, phrase) => replies(frame, name).find((line) => line.includes(phrase))
const start = async (owner, session, name, steps) => {
  const { dir, text } = scenario(name, 1, steps)
  const from = owner.frames.length
  const before = pushes().length
  user(owner, session, name + '-start', text)
  const started = await owner.until(paperStart, name + ' start', from)
  return { id: started.event.body.run, from, before, dir, text }
}
const finish = async (owner, session, run, title) => {
  const frame = await owner.until((f) => paperEnd(f) && f.event.body.run === run.id, title, run.from)
  await expectPush(session, run.before, title)
  await owner.until((f) => f.type === 'status' && f.session === session && !f.busy, title + ' idle', owner.frames.indexOf(frame))
  return frame.event.body
}

try {
  await startServer()
  const owner = await connect()
  const session = await owner.create()
  owner.send({ type: 'set_model', session, model: workerModel })
  await owner.until((f) => f.type === 'model' && f.session === session && f.model === workerModel, 'worker model selected')
  const outside = scenario('outside', 1, [])
  writeFileSync(join(outside.dir, 'steps.txt'), paperCheck + '\n')
  user(owner, session, 'outside-check', outside.text)
  const denied = await owner.until(answerHas('자동 연구 단계에서만 쓸 수 있습니다.'), 'scope rejection')
  check(!!oneReply(denied, 'paper_check', 'error'), 'ordinary turn cannot check evidence (' + replies(denied, 'paper_check') + ')')

  const paths = fixtureFiles('first')
  const badScript = "console.log('" + marker + "'); console.log('42'); console.error('fixture error'); process.exit(1)"
  writeFileSync(paths.script, badScript)
  const pdfSource = source({ url: local + '/pdf' })
  const pdfCalls = [pdfSource, pdfSource]
  const first = await start(owner, session, 'first', [
    commands(...pdfCalls, source({ url: local + '/html' }), source({ url: local + '/blocked' }),
      source({ url: local + '/thin' }), source({ url: local + '/bot' }), source({ url: local + '/blocked-again' }), source({ doi: '10.1016/local.fixture' }),
      lock(paths, { limitQuote: { source: 's1', text: 'This quote was never present in the source document.' } }),
      report('원문 확인')),
    commands('s 1000', lock(paths), result(paths), judge('q1'), write(paths.script, goodScript), judge('q1'), judge('q1'),
      result(paths), claim('quote', { sentence: 'The source describes its model comparison.', source: 's2', quote: htmlQuote }),
      lock(paths), write(paths.holdout, 'changed holdout'), judge('q2'), paperCheck, report('보류 판정과 표 확인')),
    commands('s 1000', paperCheck, write(paths.input, 'changed table input'), paperCheck,
      claim('quote', { sentence: 'The original limitation is cited.', source: 's1', quote: limitation }),
      remove('c5'), report('성공 요청', { end: 'success' })),
  ])
  const firstStep = await owner.until(answerHas('mcp paper_lock '), 'source and bad quote replies', first.from)
  check(!!oneReply(firstStep, 'paper_lock', '원문에서 찾지 못했습니다'), 'incorrect quote refused (' + replies(firstStep, 'paper_lock') + ')')
  const evidence = evidenceDir(first.id)
  const noLock = readState(first.id)
  check(noLock.criteria.length === 0 && noLock.claims.length === 0 && !existsSync(join(evidence, 'criteria')),
    'incorrect quote wrote no criteria (' + noLock.criteria.length + ' criteria, ' + noLock.claims.length + ' rows)')
  const [pdfRecord, html, browser, thin, bot, blockedAgain, api] = noLock.sources
  const textFile = (id) => join(evidence, 'sources', id, 'text.txt')
  check(pdfRecord?.ok && pdfRecord.words > 50 && existsSync(textFile('s1')) && existsSync(join(evidence, 'sources', 's1', 'body.pdf')),
    'PDF converted (' + JSON.stringify(pdfRecord) + ')')
  const htmlText = readFileSync(textFile('s2'), 'utf8')
  check(html.ok && html.words > 50 && htmlText.includes(htmlQuote) && !htmlText.includes('THIS_SCRIPT_MUST_DISAPPEAR'),
    'HTML entities and hidden script (' + html.words + ' words, ' + htmlText.split('\n')[0] + ')')
  const browserRounds = readFileSync(egoLog, 'utf8').trim().split('\n').map(JSON.parse)
  check(browser.ok && browser.via === 'browser' && browser.attempts[0].status === 403 &&
    !bot.ok && bot.attempts.at(-1).note === '봇 확인 화면' &&
    browserRounds.filter((r) => r.started).every((r) => browserRounds.some((f) => f.finished === r.started)),
    'browser fallback and bot stop (' + JSON.stringify([browser.attempts, bot.attempts, browserRounds.length]) + ')')
  const opened = browserRounds.filter((r) => r.started).map((r) => r.url)
  check(opened.join() === [local + '/blocked', local + '/thin', local + '/bot'].join() && browserRounds.length === 6 &&
    !blockedAgain.ok && blockedAgain.attempts.at(-1).note === '봇 확인 화면 (이전 시도)' && noLock.botHosts.includes('127.0.0.1'),
    'same host opened no new browser round after a bot check (' + JSON.stringify([opened, blockedAgain.attempts]) + ')')
  check(thin.ok && thin.attempts[0].status === 200 && thin.attempts[0].note === '받은 글자가 너무 적습니다',
    'short 200 text reached browser fallback (' + JSON.stringify(thin.attempts) + ')')
  const apiHits = hits.filter((h) => h.path.startsWith('/content/article/doi/'))
  check(api.ok && api.via === 'elsevier-api' && apiHits.length === 1 && apiHits[0].hasKey && !apiHits[0].keyInUrl &&
    hits.filter((h) => h.hasKey).length === 1 && proxyAttempts.length === 0,
    'Elsevier header reached only the local API (' + JSON.stringify(apiHits) + ', outbound attempts ' + proxyAttempts.length + ')')
  const pdfHits = hits.filter((h) => h.path === '/pdf').length
  check(pdfHits === 1 && pdfRecord.attempts.length === 1 && hits.every((h) => h.userAgent?.startsWith('curl/')),
    'cached successful PDF and default curl user-agent (' + pdfHits + ' requests for ' + pdfCalls.length + ' calls)')
  check(replies(firstStep, 'paper_source').filter((r) => r.includes('"id":"s1"')).length === pdfCalls.length && noLock.sources.length === 7,
    'same input kept s1 (' + noLock.sources.length + ' records)')

  const secondStep = await owner.until(answerHas('보류 자료 바뀜'), 'judge and initial check', first.from)
  const judged = readState(first.id)
  const q1 = judged.criteria[0]
  const q2 = judged.criteria[1]
  const lockFile = JSON.parse(readFileSync(join(evidence, 'criteria', 'q1', 'criteria.json'), 'utf8'))
  check(q1.holdout.hash === digest('locked holdout') && q1.holdout.files === 1 && lockFile.status === 'locked' &&
    judged.claims[0].kind === 'criteria' && judged.claims[0].criteria === 'q1' &&
    q1.scriptHashes[paths.script] === digest(badScript),
    'locked holdout, script and criteria row (' + JSON.stringify([q1.holdout, judged.claims[0].id, lockFile.status]) + ')')
  check(q1.alreadyUsed.includes('작업 폴더에 있던 자료') && lockFile.alreadyUsed.join() === q1.alreadyUsed.join() &&
    judged.startDatasets.files.some((p) => p.endsWith('holdout.csv')) && !judged.startDatasets.files.some((p) => p.endsWith('input.txt')),
    'pre-run project data listed in state and lock file (' + JSON.stringify([q1.alreadyUsed, judged.startDatasets]) + ')')
  const judgeReplies = replies(secondStep, 'paper_judge')
  check(q1.attempts.length === 1 && q1.attempts[0].error.includes('fixture error') && q1.attempts[0].scriptHashes[paths.script] === digest(badScript) &&
    judgeReplies[0].includes('fixture error') && !judgeReplies.some((r) => r.includes(marker)),
    'no-value attempt saved hashes and returned only stderr (' + JSON.stringify(judgeReplies) + ')')
  check(q1.status === 'judged' && q1.judgment.pass && judged.passed && judged.judgedHoldouts.length === 1 &&
    judgeReplies[1].includes('통과') && judgeReplies[2].includes('이미 판정했습니다') &&
    q1.judgment.scriptHashes[paths.script] === digest(goodScript),
    'fixed script judged exactly once (' + JSON.stringify(q1.judgment.values) + ', ' + judgeReplies[2] + ')')
  check(judged.claims.some((r) => r.kind === 'result' && r.criteria === 'q1' && r.check?.ok) &&
    !!oneReply(secondStep, 'paper_claim', '결과 주장 행은 판정 전에만 더할 수 있습니다') &&
    q2.attempts[0].error === '보류 자료 바뀜' && !q2.judgment,
    'result added before judgment, locked afterward, and changed holdout refused (' + JSON.stringify([judged.claims.map((r) => r.id), q2.attempts]) + ')')
  check(judged.checkedVersion === judged.tableVersion && judged.claims.find((r) => r.id === 'c2')?.check?.inputHashes[paths.input] === digest('table input'),
    'paper_check saved table version and input hashes (' + judged.checkedVersion + '/' + judged.tableVersion + ')')
  writeFileSync(textFile('s2'), htmlText + ' tampered')
  const incomplete = await finish(owner, session, first, '미완')
  const checkedAgain = await owner.until(answerHas('원문 파일이 바뀌었습니다'), 'tampered source refused', first.from)
  check(!!oneReply(checkedAgain, 'paper_check', '원문 파일이 바뀌었습니다') && !readState(first.id).claims[2].check.ok,
    'quote recheck caught changed text (' + replies(checkedAgain, 'paper_check') + ')')
  check(replies(checkedAgain, 'paper_check').some((r) => r.includes('행을 더한 뒤 입력 파일이 바뀌었습니다 (1개)')) &&
    readState(first.id).claims.find((r) => r.id === 'c2')?.inputHashes?.[paths.input] === digest('table input'),
    'result row inputs fixed when added; a later change fails the check (' + replies(checkedAgain, 'paper_check').at(-1) + ')')
  check(incomplete.end === 'incomplete' && incomplete.blocked.filter((line) => line === '투고 지침 미확인').length === 1 &&
    incomplete.blocked.includes('인용구 대조 실패 1행') && incomplete.blocked.includes('주장-근거 표 검사 실패 1행') &&
    incomplete.blocked.includes('주장-근거 표 검사 안 함 (마지막 변경 뒤)') &&
    incomplete.text.includes('주장-근거 표: 남은 행 4, 지운 행 1') &&
    incomplete.text.includes('못 받은 원문 2개 (evidence/unfetched-sources.md)') &&
    readFileSync(join(evidence, 'unfetched-sources.md'), 'utf8').includes('browser 200 봇 확인 화면'),
    'success gate and end notice (' + JSON.stringify(incomplete.blocked) + ')')
  const searchFiles = [statePath(first.id), ...fileList(evidence)]
  const leakedFiles = searchFiles.filter((p) => readFileSync(p).includes(key))
  check(!leakedFiles.length && !output.includes(key), 'key absent from ' + searchFiles.length + ' state/evidence files and server log (leaks ' + leakedFiles.length + ')')

  const secondPaths = fixtureFiles('second', fixture)
  const packageDir = join(project, 'package-fixture')
  const tex = Buffer.from('\\documentclass{article}\n\\begin{document}Fixture manuscript.\\end{document}\n')
  const docx = makeDocx()
  const userReport = '# 연구 보고서\n' + '논문과 실험 근거, 학술지 선정 이유와 게재료를 기록합니다. '.repeat(12)
  const figure = Buffer.from('fixture figure bytes')
  const reproduction = 'console.log("fixture reproduction")\n'
  mkdirSync(join(packageDir, 'reproduce', 'nested'), { recursive: true })
  writeFileSync(join(packageDir, 'draft.tex'), tex)
  writeFileSync(join(packageDir, 'draft.docx'), docx)
  writeFileSync(join(packageDir, 'long.pdf'), submissionPdf)
  writeFileSync(join(packageDir, 'agent-report.md'), userReport)
  writeFileSync(join(packageDir, 'chart.png'), figure)
  writeFileSync(join(packageDir, 'reproduce', 'nested', 'run.cjs'), reproduction)
  const verifyPackage = (id, n, ext, manuscript, record) => {
    const folder = submissionFolder(id, n)
    const files = { ['manuscript.' + ext]: manuscript, 'manuscript.pdf': submissionPdf, 'report.md': userReport,
      'figures/chart.png': figure, 'code/reproduce/nested/run.cjs': reproduction }
    return Object.keys(record.files).length === 5 && fileList(folder).length === 5 && Object.entries(files).every(([path, bytes]) =>
      record.files[path] === digest(bytes) && digest(readFileSync(join(folder, path))) === record.files[path])
  }
  const sourceAndGuide = [source({ url: local + '/article' }), source({ guide: 'local-journal' })]
  const texSubmit = submit('draft.tex')
  const docxSubmit = submit('draft.docx')
  const second = await start(owner, session, 'second', [
    commands(...sourceAndGuide, texSubmit, report('지침 행 없음 확인')),
    commands('s 1200', lock(secondPaths), result(secondPaths, 'q1', '"{holdout}"'), guide, texSubmit, report('TeX 등록')),
    commands('s 1200', judge('q1'), docxSubmit, paperCheck, report('지침과 원고 확인', { end: 'success' })),
  ])
  const guideStep = await owner.until(step, 'saved guide prompt', second.from)
  check(guideStep.event.body.text.includes('저장된 투고 지침: local-journal'), 'step listed saved guides (' + guideStep.event.body.text.split('\n').at(-1) + ')')
  check(guideStep.event.body.text.includes('이 PC의 변환 도구: pandoc (docx)'),
    'step listed fake PATH converter (' + guideStep.event.body.text.split('\n').find((line) => line.includes('변환 도구')) + ')')
  const refusedPackage = await owner.until(answerHas('mcp paper_submit error:'), 'submission without guide row', second.from)
  check(!!oneReply(refusedPackage, 'paper_submit', '투고 지침 인용구 행이 없습니다 (paper_claim kind guide)') &&
    !readState(second.id).submission && !existsSync(submissionFolder(second.id, 1)),
    'missing guide row left no submission (' + replies(refusedPackage, 'paper_submit') + ')')
  const texReply = await owner.until(answerHas('mcp paper_submit ok:'), 'TeX registered before judgment', second.from)
  const texRecord = readState(second.id).submission
  check(texRecord?.n === 1 && texRecord.journal === 'Fixture Journal' && texRecord.guide === 's2' && texRecord.at > 0 &&
    !readState(second.id).passed && verifyPackage(second.id, 1, 'tex', tex, texRecord) &&
    !!oneReply(texReply, 'paper_submit', `PDF ${submissionWords}단어`) && !!oneReply(texReply, 'paper_submit', `파일 5개`),
    'TeX package saved matching copies and SHA-256 (' + replies(texReply, 'paper_submit') + ')')
  const success = await finish(owner, session, second, '성공')
  const successful = readState(second.id)
  const docxReply = await owner.until(answerHas(submissionFolder(second.id, 2)), 'DOCX reply after judgment', second.from)
  check(successful.submission?.n === 2 && verifyPackage(second.id, 2, 'docx', docx, successful.submission) &&
    verifyPackage(second.id, 1, 'tex', tex, texRecord) && !!oneReply(docxReply, 'paper_submit', `PDF ${submissionWords}단어`),
    'DOCX registered as version two and kept version one (' + replies(docxReply, 'paper_submit') + ')')
  check(success.end === 'success' && successful.checkedVersion === successful.tableVersion &&
    successful.sources[1].savedAt === '2026-12-13' && successful.claims.some((row) => row.kind === 'guide' && row.check.ok) &&
    success.text.includes('투고 후보: ' + submissionFolder(second.id, 2)) && success.text.includes('주장-근거 표 파일: evidence/claims-table.md') &&
    successful.claims.every((row) => claimsTable(second.id).includes('| ' + row.id + ' |')),
    'verified guide and package allowed success with claim table (' + JSON.stringify([successful.end, successful.sources[1].savedAt, successful.checkedVersion]) + ')')
  check(successful.claims.some((row) => row.kind === 'result' && row.command.includes('{holdout}') && row.check?.ok),
    'result row command filled {holdout} with the locked holdout')

  const readyForCheck = [...sourceAndGuide, lock(secondPaths), judge('q1'), guide, paperCheck]
  const missingManuscript = await start(owner, session, 'missing-manuscript', [
    commands(...readyForCheck, report('원고 없이 성공 요청', { end: 'success' })),
  ])
  const missingEnd = await finish(owner, session, missingManuscript, '미완')
  check(missingEnd.blocked.join() === '원고 등록 없음' && missingEnd.text.includes('주장-근거 표 파일:') &&
    claimsTable(missingManuscript.id).startsWith('# 🔬 자동 연구 끝: 미완'),
    'passing judgment and guide still require a package (' + JSON.stringify(missingEnd.blocked) + ')')

  const tamper = await start(owner, session, 'tampered-manuscript', [
    commands(...readyForCheck, texSubmit, report('원고 복사 완료')),
    commands('s 1400', report('투고 후보 확인', { end: 'success' })),
  ])
  await owner.until(answerHas('mcp paper_submit ok:'), 'package before tampering', tamper.from)
  const draft = submissionFolder(tamper.id, 1)
  writeFileSync(join(draft, 'manuscript.tex'), 'changed packaged file')
  const tamperedEnd = await finish(owner, session, tamper, '미완')
  check(tamperedEnd.blocked.join() === '투고 후보 파일 바뀜 1개' && tamperedEnd.text.includes('초안: ' + draft),
    'one modified copy blocked success (' + JSON.stringify(tamperedEnd.blocked) + ')')

  const wikiListing = () => JSON.stringify(fileList(wiki).sort().map((path) => [path, digest(readFileSync(path))]))
  const wikiBefore = wikiListing()
  const loopPaths = fixtureFiles('loop', fixture)
  const leakyScript = goodScript + '\n// PAPER-TEST-LEAK'
  writeFileSync(loopPaths.script, leakyScript)
  const generated = { ...loopPaths, holdout: join(project, 'generated-samples.csv') }
  const loop = await start(owner, session, 'research-loop', [
    commands(source({ url: local + '/article' }),
      dataCheck('Is the missing data usable?', 'missing sample', 'missing.csv'),
      dataCheck('Can the robot estimate improve?', 'robot observations', loopPaths.holdout),
      lock(loopPaths, { holdout: { name: 'labfixturerobot', path: loopPaths.holdout } }), judge('q1'), report('누출 확인')),
    commands('s 1000', write(loopPaths.script, goodScript), judge('q1'), write(generated.holdout, 'new samples'),
      lock(generated), report('실패 기록', { end: 'failed' })),
  ])
  const leakReply = await owner.until(answerHas('누출 있음:'), 'leak attempt', loop.from)
  const leaked = readState(loop.id)
  const [missing, available] = leaked.questions
  check(missing.outcome.startsWith('dropped: 자료 없음:') && missing.datasets[0].exists === false && available.outcome === '누출 있음: fixture fits on the holdout' &&
    available.datasets[0].files === 1 && available.datasets[0].bytes === Buffer.byteLength('locked holdout') &&
    leaked.gateDatasets.some((d) => d.name === 'robot observations' && d.path === realpathSync(loopPaths.holdout)) &&
    !!oneReply(leakReply, 'paper_data', '"outcome":"data-ok"'),
    'data gate records missing and existing data (' + JSON.stringify([leaked.questions, leaked.gateDatasets]) + ')')
  const leaky = leaked.criteria[0]
  check(leaky.question === 'g2' && leaky.alreadyUsed.join() === '연구 위키에 있는 자료' && !leaky.judgment &&
    leaky.attempts[0].error.startsWith('누출 있음:') && !!oneReply(leakReply, 'paper_judge', '누출 있음:'),
    'wiki reuse flagged and leak recorded without judgment (' + JSON.stringify([leaky.alreadyUsed, leaky.attempts]) + ')')
  const reportPath = join(dirname(statePath(loop.id)), 'failure-report.md')
  writeFileSync(reportPath, '# Fixture report\n')
  const failed = await finish(owner, session, loop, '실패')
  const failedState = readState(loop.id)
  const repaired = failedState.criteria[0]
  check(repaired.judgment?.pass && repaired.judgment.provisional && repaired.reviews.length === 2 &&
    repaired.reviews[0].verdict === 'leak' && repaired.reviews[0].scriptHashes[loopPaths.script] === digest(leakyScript) &&
    repaired.reviews[1].verdict === 'clean' && repaired.reviews[1].model === reviewModel &&
    repaired.reviews[1].scriptHashes[loopPaths.script] === digest(goodScript) && failedState.questions[1].outcome.startsWith('judged pass:'),
    'script repair triggered a new independent review before judgment (' + JSON.stringify(repaired.reviews) + ')')
  check(failedState.criteria[1].newDuringRun === true && !failedState.criteria[1].alreadyUsed.length,
    'newly created holdout recorded, not counted as reuse (' + JSON.stringify([failedState.criteria[1].newDuringRun, failedState.criteria[1].alreadyUsed]) + ')')
  const questionsPath = join(evidenceDir(loop.id), 'questions.md')
  const questions = readFileSync(questionsPath, 'utf8')
  const events = readdirSync(inbox)
  const inboxEvent = events.length === 1 ? readFileSync(join(inbox, events[0]), 'utf8') : ''
  check(questions.includes('## 질문 g1') && questions.includes('Is the missing data usable?') && questions.includes('## 질문 g2') &&
    questions.includes('Can the robot estimate improve?') && questions.includes('## 기준 q1') && questions.includes(reviewModel) &&
    events.length === 1 && events[0].includes(`_labdesk_paper_run_${loop.id.slice(0, 8)}_T6_`) &&
    inboxEvent.startsWith('# 위키 받은편지함 사건\n') && inboxEvent.includes('사건 종류: T6') &&
    inboxEvent.includes(questionsPath) && inboxEvent.includes(reportPath) && wikiBefore === wikiListing() &&
    failed.text.includes('위키 사건: ' + events[0]),
    'failure wrote the server record and one T6 event (' + JSON.stringify([events, failed.text.split('\n').at(-1)]) + ')')

  const provisionalPaths = fixtureFiles('provisional', fixture)
  writeFileSync(provisionalPaths.script, goodScript + '\n// PAPER-TEST-GARBAGE')
  // A newly arranged external folder can hold old data without tripping the mtime rule.
  const fresh = join(fixture, 'fresh-evaluation-folder')
  const previous = provisionalPaths.holdout
  provisionalPaths.holdout = join(fresh, 'trial.csv')
  const provisionalRun = await start(owner, session, 'missing-review', [
    commands('s 1000', source({ url: local + '/article' }), source({ guide: 'local-journal' }),
      lock(provisionalPaths), result(provisionalPaths, 'q1', '"{holdout}"'), judge('q1'),
      guide, texSubmit, paperCheck, report('검토 응답 없음', { end: 'success' })),
  ])
  mkdirSync(fresh)
  renameSync(previous, provisionalPaths.holdout)
  const provisionalEnd = await finish(owner, session, provisionalRun, '성공 (잠정)')
  const provisionalState = readState(provisionalRun.id)
  const provisionalCriteria = provisionalState.criteria[0]
  check(provisionalCriteria.alreadyUsed.length === 0 && provisionalCriteria.reviews[0].error &&
    provisionalCriteria.judgment.pass && provisionalCriteria.judgment.provisional && provisionalCriteria.judgment.reviewMissing &&
    provisionalState.claims[0].check.provisional && provisionalState.provisional && provisionalEnd.end === 'success' &&
    provisionalEnd.text.split('\n')[0] === '🔬 자동 연구 끝: 성공 (잠정)' && claimsTable(provisionalRun.id).startsWith('# 🔬 자동 연구 끝: 성공 (잠정)') &&
    provisionalEnd.blocked.filter((reason) => reason === '자료 흐름 검토 없음').length === 1 &&
    !existsSync(join(evidenceDir(provisionalRun.id), 'questions.md')) && readdirSync(inbox).length === events.length,
    'garbage review produced one provisional success notice and push (' + JSON.stringify([provisionalEnd.blocked, provisionalCriteria.reviews]) + ')')

  const guard = await start(owner, session, 'write-guard', ['s 1000', 's 1000'])
  const forbidden = join(evidenceDir(guard.id), 'x.txt')
  writeFileSync(join(guard.dir, 'steps.txt'), [mcp('start_paper_run', { text: guard.text }), 's 400',
    commands('g ' + join(dirname(statePath(guard.id)), 'notes.md'), 'g ' + forbidden, 's 400')].join('\n') + '\n')
  const guarded = await owner.until(event('system', (e) => e.body.source === 'guard' && e.body.path === forbidden), 'evidence write blocked', guard.from)
  const guardEnd = await finish(owner, session, guard, '중단')
  check(guardEnd.end === 'stopped' && !existsSync(forbidden) && claimsTable(guard.id).startsWith('# 🔬 자동 연구 끝: 중단'),
    'write guard rejected evidence path and stop wrote the table (' + guarded.event.body.path + ', ' + guardEnd.end + ')')

  const slow = (paths, ms) => {
    const ready = paths.script + '.started'
    const done = paths.script + '.done'
    const pulse = paths.script + '.pulse'
    writeFileSync(paths.script, "const fs = require('node:fs'); fs.writeFileSync(" + JSON.stringify(ready) +
      ", String(process.pid)); const heartbeat = setInterval(() => fs.writeFileSync(" + JSON.stringify(pulse) +
      ", String(Date.now())), 100); setTimeout(() => { clearInterval(heartbeat); fs.writeFileSync(" + JSON.stringify(done) +
      ", 'done'); " + goodScript + ' }, ' + ms + ')')
    return { ready, done, pulse }
  }

  for (let i = events.length; i < 5; i++) writeFileSync(join(inbox, `waiting-${i}.md`), '# Fixture event\n')
  const fullInbox = readdirSync(inbox).sort().join()
  const longPaths = fixtureFiles('long')
  const longFiles = slow(longPaths, 5000)
  const long = await start(owner, session, 'long', [
    // The pause leaves the second call's 2-second wait ending near 8 s, well after the 5-second
    // script (a 1.8 s pause ended near 6 s and failed under the load of the full suite).
    commands(source({ url: local + '/article' }), lock(longPaths), judge('q1'), source({ url: local + '/html' }), 's 4000',
      judge('q1'), report('긴 판정', { end: 'failed' })),
  ])
  const longReply = await owner.until(answerHas('같은 인수로 다시 부르세요'), 'long judge returned progress', long.from)
  const longEnd = await finish(owner, session, long, '실패')
  const longJudge = replies(longReply, 'paper_judge')
  check(!!oneReply(longReply, 'paper_source', '다른 근거 작업이 진행 중입니다') && hits.filter((hit) => hit.path === '/html').length === 1,
    'different evidence request refused while job active (' + replies(longReply, 'paper_source').at(-1) + ')')
  check(longJudge.length === 2 && longJudge[0].includes('같은 인수로 다시 부르세요') && longJudge[1].includes('통과') &&
    existsSync(longFiles.done) && readState(long.id).criteria[0].attempts.length === 0 && longEnd.end === 'failed',
    'same call joined five-second judge (' + JSON.stringify(longJudge) + ')')
  check(longEnd.blocked.includes('위키 받은편지함이 가득 차 실패 기록을 보내지 못했습니다') &&
    readdirSync(inbox).sort().join() === fullInbox && existsSync(join(evidenceDir(long.id), 'questions.md')),
    'full inbox kept the local failure record and skipped the event (' + JSON.stringify(longEnd.blocked) + ')')

  const stopPaths = fixtureFiles('stop')
  const stopFiles = slow(stopPaths, 60000)
  const stopped = await start(owner, session, 'long-stop', [
    commands(source({ url: local + '/article' }), lock(stopPaths), judge('q1')),
  ])
  const pid = await waitFor(() => existsSync(stopFiles.ready) && Number(readFileSync(stopFiles.ready, 'utf8')), 'judgment child PID')
  await waitFor(() => existsSync(stopFiles.pulse) && Number(readFileSync(stopFiles.pulse, 'utf8')), 'judgment heartbeat')
  user(owner, session, 'stop-judging', '중단')
  const stoppedEnd = await finish(owner, session, stopped, '중단')
  const gone = () => {
    try { process.kill(pid, 0); return false } catch (e) { return e.code === 'ESRCH' }
  }
  const processStopped = await waitFor(() => {
    if (gone()) return 'process exited'
    if (Date.now() - Number(readFileSync(stopFiles.pulse, 'utf8')) > 1200) return 'heartbeat stopped'
  }, 'judgment process to stop')
  const final = readState(stopped.id)
  const notices = owner.frames.slice(stopped.from).filter((f) => paperEnd(f) && f.event.body.run === stopped.id)
  check(stoppedEnd.end === 'stopped' && notices.length === 1 && !existsSync(stopFiles.done) && !final.criteria[0].judgment,
    'stop killed judgment with one end notice (' + JSON.stringify({ process: processStopped, notices: notices.length, completed: existsSync(stopFiles.done) }) + ')')
} catch (e) {
  check(false, e.message.replaceAll(key, '<test key>'))
  console.error(received.filter((f) => event('assistant')(f)).slice(-5)
    .flatMap((f) => f.event.body.text.split('\n').filter((line) => line.startsWith('mcp ')))
    .map((line) => line.replaceAll(key, '<test key>')).join('\n'))
  console.error(output.replaceAll(token, '<test token>').replaceAll(key, '<test key>').trimEnd().split(/\r?\n/).slice(-12).join('\n'))
} finally {
  await stopServer()
  await new Promise((done) => http.close(done))
  if (dirname(resolve(fixture)) === resolve(target)) rmSync(fixture, { recursive: true, force: true, maxRetries: 3 })
}
console.log(failures.length ? 'FAIL (' + failures.length + ')' : 'ALL OK')
process.exitCode = failures.length ? 1 : 0
