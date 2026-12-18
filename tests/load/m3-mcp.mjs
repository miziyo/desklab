// External MCP server list, against a running labdesk server (fake agent is fine).
// Usage: node m3-mcp.mjs <baseUrl> <token>
const [base, token] = process.argv.slice(2)
const sleep = (ms) => new Promise((r) => setTimeout(r, ms))
const failures = []
const check = (ok, what) => { if (!ok) failures.push(what); console.log((ok ? 'ok   ' : 'FAIL ') + what) }
const frames = []
const ws = new WebSocket(base.replace(/^http/, 'ws') + '/ws', { headers: { cookie: `labdesk_token=${token}` } })
ws.onmessage = (m) => frames.push(JSON.parse(m.data))
await new Promise((r) => (ws.onopen = r))
const send = (o) => ws.send(JSON.stringify(o))
const until = async (pred, ms = 10000) => { const end = Date.now() + ms; while (Date.now() < end) { const f = frames.find(pred); if (f) return f; await sleep(20) } return null }
const after = (m, p) => (f) => frames.indexOf(f) >= m && p(f)
await until((f) => f.type === 'sessions')
let m = frames.length

send({ type: 'add_mcp_server', name: 'docs', target: 'https://example.com/mcp', secret: 'Authorization: Bearer SECRET123' })
let f = await until(after(m, (x) => x.type === 'sessions' && (x.mcpServers || []).some((s) => s.name === 'docs')))
check(!!f, 'http server added and listed')
check(f && !JSON.stringify(frames).includes('SECRET123'), 'key value never sent to the browser')
check(f?.mcpServers.find((s) => s.name === 'docs').headers[0] === 'Authorization', 'key name shown')

m = frames.length
send({ type: 'add_mcp_server', name: 'files', target: 'node "C:\\tools\\my server.js" --root D:\\data' })
f = await until(after(m, (x) => x.type === 'sessions' && (x.mcpServers || []).some((s) => s.name === 'files')))
const files = f?.mcpServers.find((s) => s.name === 'files')
check(files?.command === 'node' && files.args.join('|') === 'C:\\tools\\my server.js|--root|D:\\data', 'command server: quotes group words, backslashes kept')

for (const [label, msg] of [['bad name', { name: 'a b', target: 'https://x' }], ['empty target', { name: 'x', target: ' ' }], ['bad header', { name: 'x', target: 'https://x', secret: 'nocolon' }]]) {
  m = frames.length
  send({ type: 'add_mcp_server', ...msg })
  check(!!(await until(after(m, (x) => x.type === 'error'), 3000)), `refused: ${label}`)
}

m = frames.length
send({ type: 'remove_mcp_server', name: 'docs' })
send({ type: 'remove_mcp_server', name: 'files' })
check(!!(await until(after(m, (x) => x.type === 'sessions' && (x.mcpServers || []).length === 0))), 'removed')

ws.close()
console.log(failures.length ? `FAIL (${failures.length})` : 'PASS')
process.exit(failures.length ? 1 : 0)
