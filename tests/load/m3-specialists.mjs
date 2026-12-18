// Specialists editor (OMP subagent files in <project>/.omp/agents) and the subagent switch.
// Usage: node m3-specialists.mjs <baseUrl> <token> <projectDir> <dataDir>
import { existsSync, readFileSync, writeFileSync, mkdirSync } from 'node:fs'
import { join } from 'node:path'
const [base, token, project, dataDir] = process.argv.slice(2)
const sleep = (ms) => new Promise((r) => setTimeout(r, ms))
const failures = []
const check = (ok, what) => { if (!ok) failures.push(what); console.log((ok ? 'ok   ' : 'FAIL ') + what) }
const frames = []
const ws = new WebSocket(base.replace(/^http/, 'ws') + '/ws', { headers: { cookie: `labdesk_token=${token}` } })
ws.onmessage = (m) => frames.push(JSON.parse(m.data))
await new Promise((r) => (ws.onopen = r))
const send = (o) => ws.send(JSON.stringify(o))
const until = async (pred, ms = 10000) => { const end = Date.now() + ms; while (Date.now() < end) { const f = frames.find(pred); if (f) return f; await sleep(10) } return null }
const mark = () => frames.length
const after = (m, p) => (f) => frames.indexOf(f) >= m && p(f)
const dir = join(project, '.omp', 'agents')

const first = await until((f) => f.type === 'sessions')
check(first.allowSubagents === false, 'subagents off by default')
check(!readFileSync(join(dataDir, 'omp-overlay.yml'), 'utf8').includes('task: allow'), 'overlay does not allow task')

let m = mark()
send({ type: 'new_session', project: 0 })
const sid = (await until(after(m, (f) => f.type === 'created'))).session

m = mark()
send({ type: 'list_specialists', session: sid })
let list = await until(after(m, (f) => f.type === 'specialists'))
check(list?.items.length === 0, 'empty list')

const text = '---\r\nname: data-checker\r\ndescription: "Checks data: units and ranges"\r\ntools: read, grep\r\n---\r\nCheck every column.\r\n'
m = mark()
send({ type: 'save_specialist', session: sid, file: 'data-checker', text })
check(!!(await until(after(m, (f) => f.type === 'notice' && f.text.includes('data-checker.md')))), 'saved')
list = await until(after(m, (f) => f.type === 'specialists'))
check(list?.items[0]?.name === 'data-checker' && list.items[0].description === 'Checks data: units and ranges', 'listed with name and description')
check(readFileSync(join(dir, 'data-checker.md'), 'utf8') === text.replace(/\r\n/g, '\n'), 'file written with \\n line ends')

m = mark()
send({ type: 'get_specialist', session: sid, file: 'data-checker.md' })
const got = await until(after(m, (f) => f.type === 'specialist'))
check(got?.text.startsWith('---\nname: data-checker') && !got.error, 'read back')

for (const [label, file, body] of [['bad name', '../x', text], ['upper case', 'Bad', text], ['no front matter', 'plain', 'just text'], ['no description', 'nodesc', '---\nname: nodesc\n---\nbody']]) {
  m = mark()
  send({ type: 'save_specialist', session: sid, file, text: body })
  check(!!(await until(after(m, (f) => f.type === 'error'), 3000)), `refused: ${label}`)
}
check(!existsSync(join(project, '.omp', 'x.md')) && !existsSync(join(dir, 'plain.md')), 'nothing written for refused saves')

// A file that is not UTF-8 is never replaced
mkdirSync(dir, { recursive: true })
writeFileSync(join(dir, 'legacy.md'), Buffer.from([0xc7, 0xd1, 0xff]))
m = mark()
send({ type: 'get_specialist', session: sid, file: 'legacy.md' })
const bad = await until(after(m, (f) => f.type === 'specialist'))
check(typeof bad?.error === 'string', 'unreadable file: error shown')
m = mark()
send({ type: 'save_specialist', session: sid, file: 'legacy', text })
check(!!(await until(after(m, (f) => f.type === 'error'))) && readFileSync(join(dir, 'legacy.md')).length === 3, 'unreadable file not replaced')

m = mark()
send({ type: 'delete_specialist', session: sid, file: 'data-checker.md' })
list = await until(after(m, (f) => f.type === 'specialists'))
check(!existsSync(join(dir, 'data-checker.md')) && !list.items.some((i) => i.file === 'data-checker.md'), 'deleted')

// Switch on: overlay allows the task tool
m = mark()
send({ type: 'set_allow_subagents', on: true })
await until(after(m, (f) => f.type === 'sessions' && f.allowSubagents === true))
check(readFileSync(join(dataDir, 'omp-overlay.yml'), 'utf8').includes('    task: allow'), 'switch on: overlay allows task')
m = mark()
send({ type: 'set_allow_subagents', on: false })
await until(after(m, (f) => f.type === 'sessions' && f.allowSubagents === false))
check(!readFileSync(join(dataDir, 'omp-overlay.yml'), 'utf8').includes('task: allow'), 'switch off again')

ws.close()
console.log(failures.length ? `FAIL (${failures.length})` : 'PASS')
process.exit(failures.length ? 1 : 0)
