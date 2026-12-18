// Research film end to end, with the real OMP agent and the film tools.
// Usage: node m3-film.mjs <baseUrl> <token> <ffprobe.exe>
// Start the server with real `omp acp` and --model anthropic/claude-haiku-4-5. The film tools
// must be in %USERPROFILE%\.labdesk\tools (see the notes). Takes several minutes.
import { execFileSync } from 'node:child_process'
import { readdirSync } from 'node:fs'
import { dirname } from 'node:path'
const [base, token, ffprobe] = process.argv.slice(2)
const sleep = (ms) => new Promise((r) => setTimeout(r, ms))
const failures = []
const check = (ok, what) => { if (!ok) failures.push(what); console.log((ok ? 'ok   ' : 'FAIL ') + what) }
const frames = []
const ws = new WebSocket(base.replace(/^http/, 'ws') + '/ws', { headers: { cookie: `labdesk_token=${token}` } })
ws.onmessage = (m) => frames.push(JSON.parse(m.data))
await new Promise((r) => (ws.onopen = r))
const send = (o) => ws.send(JSON.stringify(o))
const until = async (pred, ms = 600000) => { const end = Date.now() + ms; while (Date.now() < end) { const f = frames.find(pred); if (f) return f; await sleep(100) } return null }
const mark = () => frames.length
const after = (m, p) => (f) => frames.indexOf(f) >= m && p(f)
// Chrome started by the renderer (its profile folder is puppeteer_dev_chrome_profile-*).
const headlessChrome = () => {
  const out = execFileSync('powershell', ['-NoProfile', '-Command', "(Get-CimInstance Win32_Process -Filter \"Name='chrome.exe'\" | Where-Object { $_.CommandLine -match 'puppeteer_dev_chrome' } | Measure-Object).Count"]).toString().trim()
  return Number(out)
}

const list = await until((f) => f.type === 'sessions')
check(list?.film?.available === true, `film tools found (${JSON.stringify(list?.film)})`)

let m = mark()
send({ type: 'new_session', project: 0 })
const sid = (await until(after(m, (f) => f.type === 'created'))).session
send({ type: 'open', session: sid })
await until((f) => f.type === 'hello' && f.session.id === sid)

// A small analysis to explain
m = mark()
send({ type: 'send', session: sid, client_id: 'a1', text: 'With the eval tool (Python, numpy and matplotlib; scipy if available): make two groups of 50 values with numpy seed 1, control ~ N(10, 2) and treated ~ N(12, 2). Report both means, the difference in percent, and a t-test p value. Show a box plot of both groups (plt.show()). Then summarize the result in three sentences.' })
const t1 = await until(after(m, (f) => f.type === 'event' && f.event.kind === 'turn_end' && f.event.body.clientId === 'a1'))
check(t1?.event.body.stopReason === 'end_turn', 'analysis turn ended')

// 1) Film in Korean and English
m = mark()
const chromeBefore = headlessChrome()
send({ type: 'make_film', session: sid, langs: ['ko', 'en'], voice: 'F1' })
const stages = new Set()
const film = await until(after(m, (f) => {
  if (f.type === 'film_status' && f.text) stages.add(f.text.replace(/\d+%$/, '').replace(/\(.*\)/, '').trim())
  return f.type === 'event' && (f.event.kind === 'film' || (f.event.kind === 'system' && f.event.body.source === 'film'))
}), 1200000)
console.log('     stages: ' + [...stages].join(' / '))
check(film?.event.kind === 'film', `film made (${film ? JSON.stringify(film.event.body).slice(0, 300) : 'timeout'})`)
const body = film?.event.body || {}
check((body.outputs || []).length === 2, 'two videos (ko, en)')
for (const o of body.outputs || []) {
  const url = `${base}/film/${sid}/${body.stamp}/${o.file}`
  const r = await fetch(url, { headers: { cookie: `labdesk_token=${token}`, range: 'bytes=0-99' } })
  check(r.status === 206 && r.headers.get('content-range')?.startsWith('bytes 0-99/') && (await r.arrayBuffer()).byteLength === 100, `${o.file}: range request (${r.status} ${r.headers.get('content-range')})`)
  const path = `${body.folder}\\${o.file}`
  const probe = execFileSync(ffprobe, ['-v', 'error', '-show_entries', 'stream=codec_type:format=duration', '-of', 'json', path]).toString()
  const info = JSON.parse(probe)
  const kinds = info.streams.map((s) => s.codec_type).sort().join(',')
  check(kinds === 'audio,video' && Math.abs(Number(info.format.duration) - o.seconds) < 1.5, `${o.file}: ${kinds}, ${Number(info.format.duration).toFixed(1)} s (planned ${o.seconds} s)`)
}
const anon = await fetch(`${base}/film/${sid}/${body.stamp}/film-ko.mp4`)
check(anon.status === 401, `no login: ${anon.status}`)
const bad = await fetch(`${base}/film/${sid}/${body.stamp}/index.html`, { headers: { cookie: `labdesk_token=${token}` } })
check(bad.status === 404, `other files refused (${bad.status})`)
check(headlessChrome() === chromeBefore, 'no headless Chrome left after the film')

// 2) Cancel during rendering leaves no Chrome behind
m = mark()
const foldersBefore = body.folder ? readdirSync(dirname(body.folder)).sort().join(', ') : ''
send({ type: 'make_film', session: sid, langs: ['ko'], voice: 'M1' })
// Wait until frames are being captured (a percentage), so Chrome is up.
await until(after(m, (f) => f.type === 'film_status' && /렌더링.*\d+%/.test(f.text || '')), 900000)
// Chrome starts at the capture stage, after compiling: wait until it is up.
let during = 0
for (let i = 0; i < 120 && during === 0; i++) { await sleep(500); during = headlessChrome() }
check(during > 0, `renderer Chrome running before cancel (${during})`)
send({ type: 'cancel_film' })
const stopped = await until(after(m, (f) => f.type === 'event' && f.event.kind === 'system' && f.event.body.source === 'film'), 120000)
check(!!stopped && stopped.event.body.text.includes('중지'), `cancel reported (${stopped?.event.body.text})`)
await sleep(3000)
const left = body.folder ? readdirSync(dirname(body.folder)).sort().join(', ') : ''
check(left === foldersBefore, `stopped film folder removed (before: ${foldersBefore}; after: ${left})`)
check(headlessChrome() === chromeBefore, `Chrome processes gone after cancel (during ${during}, now ${headlessChrome()}, before ${chromeBefore})`)

ws.close()
console.log(failures.length ? `FAIL (${failures.length})` : 'PASS')
process.exit(failures.length ? 1 : 0)
