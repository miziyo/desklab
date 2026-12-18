// Item 4-62 stage 2: a new home folder (an empty --data-dir) shows no warning, no card, and runs
// no night work. The night runs are forced (LABDESK_DRIVE_TICK_NOW: the first check of the
// 5-minute loop, about a minute after start), and a fake Drive with a research folder is there
// (LABDESK_DRIVE_TEST), so only the missing wiki keeps them off.
// Usage: node m4-freshhome.mjs <base> <token> <data> <drive> <logDir>
import { existsSync, readdirSync } from 'node:fs'
const [base, token, data, drive, logDir] = process.argv.slice(2)
const fails = []
const check = (ok, what) => { if (!ok) fails.push(what); console.log((ok ? 'ok   ' : 'FAIL ') + what) }
const sleep = (ms) => new Promise((r) => setTimeout(r, ms))
const started = Date.now()
const frames = []
const ws = new WebSocket(base.replace(/^http/, 'ws') + '/ws', { headers: { cookie: `labdesk_token=${token}` } })
ws.onmessage = (m) => frames.push(JSON.parse(m.data))
await new Promise((r) => (ws.onopen = r))
const send = (o) => ws.send(JSON.stringify(o))
const until = async (pred, ms = 30000) => { const end = Date.now() + ms; while (Date.now() < end) { const f = frames.find(pred); if (f) return f; await sleep(50) } return null }
const ask = async (type) => { const m = frames.length; send({ type }); return until((f) => frames.indexOf(f) >= m && f.type === type) }

const s = await until((f) => f.type === 'sessions')
check(Array.isArray(s?.sessions) && s.sessions.length === 0, 'no sessions: ' + s?.sessions?.length)

const look = async (when) => {
  const d = await ask('dream')
  check(d && !d.wiki?.dir && !d.wiki?.inbox, when + ': no wiki, no inbox: ' + JSON.stringify(d?.wiki))
  check(d?.driveTidy?.found === false && !d.driveTidy.lastRun, when + ': the Drive tidy is hidden and never ran: ' + JSON.stringify({ found: d?.driveTidy?.found, lastRun: d?.driveTidy?.lastRun }))
  check(!d?.wikiIngest?.lastRun && !d?.wikiCheck?.lastRun && !d?.wikiTidy?.lastRun, when + ': no wiki night run: ' + JSON.stringify([d?.wikiIngest?.lastRun, d?.wikiCheck?.lastRun, d?.wikiTidy?.lastRun]))
  check(!d?.lastRun && d?.unread === 0 && !d?.pendingMemory && !d?.pendingWiki, when + ': no dreaming, nothing waiting: ' + JSON.stringify({ last: !!d?.lastRun, unread: d?.unread }))
  check(d?.sinceSkips === false, when + ': no start-day line (nothing older to leave out): ' + d?.sinceSkips)
  const o = await ask('offsite')
  check(o && !o.dir && !o.status?.copiedAt && !o.status?.copyError, when + ': the Drive backup has no folder and did nothing: ' + JSON.stringify({ dir: o?.dir, status: o?.status }))
}
await look('at start')

// Past the first check of the 5-minute loop (60 s after start) and its night runs.
const wait = 95000 - (Date.now() - started)
if (wait > 0) await sleep(wait)
await look('after the first check')

const shown = frames.filter((f) => ['alert', 'notice', 'error'].includes(f.type))
check(shown.length === 0, 'no alert, notice or error frame: ' + JSON.stringify(shown).slice(0, 300))
const asked = readdirSync(logDir)
check(asked.length === 0, 'the helper agent got no night question: ' + asked.join(','))
const made = ['drive-tidy.json', 'drive-moves.jsonl', 'wiki-ingest.json', 'wiki-check.json', 'wiki-check-findings.jsonl', 'wiki-tidy.json', 'offsite.json'].filter((n) => existsSync(data + '/' + n))
check(made.length === 0, 'no night-work state file in the data folder: ' + made.join(','))
check(existsSync(drive + '/연구/a.pdf') && existsSync(drive + '/research note.pdf'), 'the fake Drive is untouched')

ws.close()
console.log(fails.length ? `\n${fails.length} FAILED` : '\nALL OK')
process.exit(fails.length ? 1 : 0)
