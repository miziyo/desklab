// Full-text search, against a running labdesk server with the fake ACP agent.
// Usage: node m3-search.mjs <baseUrl> <token>
const [base, token] = process.argv.slice(2)
const sleep = (ms) => new Promise((r) => setTimeout(r, ms))
const failures = []
const check = (ok, what) => { if (!ok) failures.push(what); console.log((ok ? 'ok   ' : 'FAIL ') + what) }
const frames = []
const ws = new WebSocket(base.replace(/^http/, 'ws') + '/ws', { headers: { cookie: `labdesk_token=${token}` } })
ws.onmessage = (m) => frames.push(JSON.parse(m.data))
await new Promise((r) => (ws.onopen = r))
const send = (o) => ws.send(JSON.stringify(o))
const until = async (pred, ms = 20000) => { const end = Date.now() + ms; while (Date.now() < end) { const f = frames.find(pred); if (f) return f; await sleep(20) } return null }
const mark = () => frames.length
const after = (m, p) => (f) => frames.indexOf(f) >= m && p(f)
const search = async (query) => {
  const m = mark()
  const t = Date.now()
  send({ type: 'search', query })
  const f = await until(after(m, (x) => x.type === 'search_results' && x.query === query))
  return { hits: f?.hits ?? null, ms: Date.now() - t }
}

const word = 'ZQX' + Date.now().toString(36)
let m = mark()
send({ type: 'new_session', project: 0 })
const sid = (await until(after(m, (f) => f.type === 'created'))).session
send({ type: 'open', session: sid })
await until((f) => f.type === 'hello' && f.session.id === sid)
m = mark()
send({ type: 'send', session: sid, client_id: 's1', text: `검색 시험 ${word} 한국어로 답하세요` })
const userEv = await until(after(m, (f) => f.type === 'event' && f.event.kind === 'user' && f.event.clientId === 's1'))
await until(after(m, (f) => f.type === 'event' && f.event.kind === 'turn_end'))

let r = await search(word.toLowerCase())
// The fake agent echoes the message, so the answer matches too.
const mine = r.hits?.find((h) => h.kind === 'user')
check(r.hits?.length === 2 && r.hits.every((h) => h.session === sid) && mine?.seq === userEv.event.seq, `new message found, case-insensitive (${r.ms} ms)`)
check(mine?.snippet.includes(word) && r.hits[0].kind === 'assistant', 'hit has kind and snippet, newest first')
r = await search(`한국어 ${word}`)
check(r.hits?.length === 2 && r.hits.every((h) => h.session === sid), 'two terms: both must match')
r = await search(`한국어 nomatch${word}`)
check(r.hits?.length === 0, 'two terms: one missing gives nothing')
r = await search('국어')
check(r.hits?.some((h) => h.session === sid), 'two-character Korean term')
r = await search('   ')
check(r.hits?.length === 0, 'blank query: no hits')
r = await search('e')
check(Array.isArray(r.hits) && r.hits.length <= 50, `one-letter query: capped at 50 (${r.hits?.length}, ${r.ms} ms)`)

ws.close()
console.log(failures.length ? `FAIL (${failures.length})` : 'PASS')
process.exit(failures.length ? 1 : 0)
