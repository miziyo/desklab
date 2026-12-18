// 2026-12-03 bug: a saved "agy" choice was dropped at every restart (only "pi" was read back).
// Step "set": choose agy. Step "check": after a restart, the choice is still agy.
// Usage: node m4-agy-restart.mjs <base> <token> <set|check>
const [base, token, step] = process.argv.slice(2)
const ws = new WebSocket(base.replace(/^http/, 'ws') + '/ws', { headers: { cookie: `labdesk_token=${token}` } })
const done = (ok, what) => { console.log((ok ? 'ok   ' : 'FAIL ') + what); process.exit(ok ? 0 : 1) }
setTimeout(() => done(false, step + ': timeout'), 20000)
let first = true
ws.onmessage = (m) => {
  const f = JSON.parse(m.data)
  if (f.type !== 'sessions') return
  if (step === 'set') {
    if (first) { first = false; ws.send(JSON.stringify({ type: 'set_agent', agent: 'agy' })); return }
    if (f.agentChoice === 'agy') done(true, 'agy chosen')
  } else {
    done(f.agentChoice === 'agy' && f.agyAvailable, 'after a restart the choice is still agy: ' + f.agentChoice)
  }
}
