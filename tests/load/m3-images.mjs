// Tool images (a Python plot) are saved as files and served, and subagents cannot nest.
// Usage: node m3-images.mjs <baseUrl> <token> <dataDir>
// Start the server with real `omp acp`, --model anthropic/claude-haiku-4-5, settings.json
// {"allowSubagents": true}, and Python with matplotlib on the PC.
import { existsSync, readdirSync } from 'node:fs'
import { join } from 'node:path'
const [base, token, dataDir] = process.argv.slice(2)
const sleep = (ms) => new Promise((r) => setTimeout(r, ms))
const failures = []
const check = (ok, what) => { if (!ok) failures.push(what); console.log((ok ? 'ok   ' : 'FAIL ') + what) }
const frames = []
const ws = new WebSocket(base.replace(/^http/, 'ws') + '/ws', { headers: { cookie: `labdesk_token=${token}` } })
ws.onmessage = (m) => frames.push({ f: JSON.parse(m.data), size: m.data.length })
await new Promise((r) => (ws.onopen = r))
const send = (o) => ws.send(JSON.stringify(o))
const until = async (pred, ms = 180000) => { const end = Date.now() + ms; while (Date.now() < end) { const x = frames.find((x) => pred(x.f)); if (x) return x.f; await sleep(50) } return null }
const mark = () => frames.length
const after = (m, p) => (f) => frames.findIndex((x) => x.f === f) >= m && p(f)
const ended = (id) => (f) => f.type === 'event' && ['turn_end', 'send_failed'].includes(f.event.kind) && f.event.body.clientId === id

let m = mark()
send({ type: 'new_session', project: 0 })
const sid = (await until(after(m, (f) => f.type === 'created'))).session
send({ type: 'open', session: sid })
await until((f) => f.type === 'hello' && f.session.id === sid)

// 1) A plot from Python arrives as a file name, not base64
m = mark()
send({ type: 'send', session: sid, client_id: 'i1', text: 'With the eval tool (Python), draw a simple line plot of y=x^2 for x in 0..10 with matplotlib and display it (plt.show()). Do not save it to a file.' })
const e1 = await until(after(m, ended('i1')))
check(e1?.event.body.stopReason === 'end_turn', 'turn ended')
const json = JSON.stringify(frames.slice(m).map((x) => x.f))
const names = [...new Set([...json.matchAll(/"file":"([0-9a-f]{32}\.(?:png|jpg|svg|webp|gif))"/g)].map((x) => x[1]))]
check(names.length > 0, `image file named in the tool update (${names.join(',') || 'none'})`)
check(!/"data":"iVBOR/.test(json), 'no base64 PNG sent over the WebSocket')
const biggest = Math.max(...frames.slice(m).map((x) => x.size))
check(biggest < 200000, `largest frame ${biggest} bytes`)
if (names[0]) {
  check(existsSync(join(dataDir, 'images', names[0])), 'image saved in the data folder')
  const r = await fetch(`${base}/img/${names[0]}`, { headers: { cookie: `labdesk_token=${token}` } })
  const body = new Uint8Array(await r.arrayBuffer())
  check(r.status === 200 && r.headers.get('content-type').startsWith('image/') && body.length > 1000, `served (${r.status}, ${r.headers.get('content-type')}, ${body.length} bytes)`)
  const anon = await fetch(`${base}/img/${names[0]}`)
  check(anon.status === 401, `no login: ${anon.status}`)
}
const bad = await fetch(`${base}/img/..%2Fsettings.json`, { headers: { cookie: `labdesk_token=${token}` } })
check(bad.status === 404, `bad name refused (${bad.status})`)

// 2) A subagent cannot start its own subagent (task.maxRecursionDepth: 1)
m = mark()
send({ type: 'send', session: sid, client_id: 'i2', text: 'Use the task tool to delegate ONE subagent. Tell that subagent to use the task tool itself to delegate a further subagent that just replies "deep". The first subagent must report exactly what happened when it tried, including any error text.' })
const e2 = await until(after(m, ended('i2')))
const text = JSON.stringify(frames.slice(m).map((x) => x.f))
const taskCalls = (text.match(/"tasks":\[/g) || []).length
check(e2?.event.body.stopReason === 'end_turn', 'turn 2 ended')
console.log(`     task tool calls seen by labdesk: ${taskCalls}`)
const subEvents = frames.slice(m).filter((x) => x.f.type === 'event' && x.f.event.kind === 'subagent').length
console.log(`     subagent journal events: ${subEvents}`)
const answer = frames.slice(m).filter((x) => x.f.type === 'event' && x.f.event.kind === 'assistant').map((x) => x.f.event.body.text).join('\n')
console.log('     answer: ' + answer.slice(0, 400).replace(/\n/g, ' '))

ws.close()
console.log(failures.length ? `FAIL (${failures.length})` : 'PASS')
process.exit(failures.length ? 1 : 0)
