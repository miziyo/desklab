// File history: record, diff, restore, undo, conflict and busy refusals.
// Usage: node m3-files.mjs <baseUrl> <token> <projectDir>
// Start the server with the fake agent and FAKE_ACP_CHUNKS=50 FAKE_ACP_CHUNK_MS=20 (1 s turns).
// The test changes files in <projectDir> while a turn runs, as an agent would.
import { existsSync, readFileSync, rmSync, writeFileSync } from 'node:fs'
import { join } from 'node:path'

const [base, token, project] = process.argv.slice(2)
const sleep = (ms) => new Promise((r) => setTimeout(r, ms))
const failures = []
const check = (ok, what) => { if (!ok) failures.push(what); console.log((ok ? 'ok   ' : 'FAIL ') + what) }
const frames = []
const ws = new WebSocket(base.replace(/^http/, 'ws') + '/ws', { headers: { cookie: `labdesk_token=${token}` } })
ws.onmessage = (m) => frames.push(JSON.parse(m.data))
await new Promise((r) => (ws.onopen = r))
const send = (o) => ws.send(JSON.stringify(o))
const until = async (pred, ms = 20000) => { const end = Date.now() + ms; while (Date.now() < end) { const f = frames.find(pred); if (f) return f; await sleep(10) } return null }
const mark = () => frames.length
const after = (m, p) => (f) => frames.indexOf(f) >= m && p(f)
const P = (n) => join(project, n)

for (const n of ['a.txt', 'b.txt', 'new.txt']) rmSync(P(n), { force: true })
writeFileSync(P('a.txt'), 'one\r\ntwo\r\n')
writeFileSync(P('b.txt'), 'keep me\n')

let m = mark()
send({ type: 'new_session', project: 0 })
const sid = (await until(after(m, (f) => f.type === 'created'))).session
send({ type: 'open', session: sid })
await until((f) => f.type === 'hello' && f.session.id === sid)

// 1) A turn "changes" files: modify a.txt, delete b.txt, add new.txt
m = mark()
send({ type: 'send', session: sid, client_id: 'f1', text: 'work' })
await until(after(m, (f) => f.type === 'chunk' && f.session === sid))
writeFileSync(P('a.txt'), 'one\r\nTWO\r\n')
rmSync(P('b.txt'))
writeFileSync(P('new.txt'), 'fresh\n')
const card = await until(after(m, (f) => f.type === 'event' && f.event.kind === 'file_changes'))
const body = card?.event.body
const files = Object.fromEntries((body?.files || []).map((f) => [f.path, f.status]))
check(files['a.txt'] === 'M' && files['b.txt'] === 'D' && files['new.txt'] === 'A' && body.total === 3, `turn recorded: ${JSON.stringify(files)}`)
check(body?.overlapped === false, 'not overlapped')

// 2) Diff of one file
m = mark()
send({ type: 'file_diff', session: sid, before: body.before, after: body.after, path: 'a.txt' })
const d = await until(after(m, (f) => f.type === 'file_diff'))
check(d?.text.includes('-two\r\n') && d.text.includes('+TWO\r\n'), 'diff keeps CRLF')

// 3) Busy refusal: a turn is running in this folder
m = mark()
send({ type: 'send', session: sid, client_id: 'f2', text: 'busy' })
await until(after(m, (f) => f.type === 'chunk' && f.session === sid))
send({ type: 'restore_files', session: sid, before: body.before, after: body.after, paths: ['a.txt'] })
const busyErr = await until(after(m, (f) => f.type === 'error'))
check(!!busyErr && busyErr.error.includes('작업 중'), 'restore refused while a turn runs')
await until(after(m, (f) => f.type === 'event' && f.event.kind === 'turn_end' && f.event.body.clientId === 'f2'))
await sleep(300)

// 4) Restore the whole turn
m = mark()
send({ type: 'restore_files', session: sid, before: body.before, after: body.after, paths: ['a.txt', 'b.txt', 'new.txt'] })
const rcard = await until(after(m, (f) => f.type === 'event' && f.event.kind === 'file_changes' && f.event.body.restore))
check(readFileSync(P('a.txt'), 'utf8') === 'one\r\ntwo\r\n' && readFileSync(P('b.txt'), 'utf8') === 'keep me\n' && !existsSync(P('new.txt')), 'restore: files as before the turn')
check(rcard?.event.body.total === 3, 'restore card stored')

// 5) Undo the restore from its own card
m = mark()
const rb = rcard.event.body
send({ type: 'restore_files', session: sid, before: rb.before, after: rb.after, paths: rb.files.map((f) => f.path) })
await until(after(m, (f) => f.type === 'event' && f.event.kind === 'file_changes' && f.event.body.restore))
check(readFileSync(P('a.txt'), 'utf8') === 'one\r\nTWO\r\n' && !existsSync(P('b.txt')) && existsSync(P('new.txt')), 'undo restore: turn result back')

// 6) Conflict: a file changed by hand after the turn is never overwritten
writeFileSync(P('a.txt'), 'hand edit\n')
m = mark()
send({ type: 'restore_files', session: sid, before: body.before, after: body.after, paths: ['a.txt', 'new.txt'] })
const conflict = await until(after(m, (f) => f.type === 'error'))
check(!!conflict && conflict.error.includes('a.txt'), 'conflict names the file')
check(readFileSync(P('a.txt'), 'utf8') === 'hand edit\n' && existsSync(P('new.txt')), 'conflict: nothing changed')

// 7) Bad path refused
m = mark()
send({ type: 'restore_files', session: sid, before: body.before, after: body.after, paths: ['../outside.txt'] })
check(!!(await until(after(m, (f) => f.type === 'error'))), 'path outside the project refused')

for (const n of ['a.txt', 'b.txt', 'new.txt']) rmSync(P(n), { force: true })
ws.close()
console.log(failures.length ? `FAIL (${failures.length})` : 'PASS')
process.exit(failures.length ? 1 : 0)
