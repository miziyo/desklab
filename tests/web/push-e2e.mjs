// Manual end-to-end check: a throwaway headless Chrome profile subscribes through the real
// push service (FCM), and labdesk sends the test, turn-end and approval notifications.
// Start labdesk with the fake agent and --token-login --token <token>, then run:
//   node tests/web/push-e2e.mjs "C:/Program Files/Google/Chrome/Application/chrome.exe" <emptyTempDir> http://127.0.0.1:<port> <token>
// Expect: test 201 and shown; done-A and perm-A shown; nothing for session B (on screen).
import { spawn } from 'node:child_process'
const [chrome, profile, base, token] = process.argv.slice(2)
const sleep = (ms) => new Promise((r) => setTimeout(r, ms))
const port = 9333
const proc = spawn(chrome, ['--headless=new', `--user-data-dir=${profile}`, `--remote-debugging-port=${port}`, '--no-first-run', '--no-default-browser-check', 'about:blank'], { stdio: 'ignore' })
const out = {}
try {
  let ver
  for (let i = 0; i < 50 && !ver; i++) { try { ver = await (await fetch(`http://127.0.0.1:${port}/json/version`)).json() } catch { await sleep(200) } }
  const ws = new WebSocket(ver.webSocketDebuggerUrl)
  await new Promise((r) => (ws.onopen = r))
  let id = 0
  const pending = new Map()
  ws.onmessage = (m) => { const d = JSON.parse(m.data); if (d.id && pending.has(d.id)) { pending.get(d.id)(d); pending.delete(d.id) } }
  const cdp = (method, params = {}, sessionId) => new Promise((r) => { const i = ++id; pending.set(i, r); ws.send(JSON.stringify({ id: i, method, params, sessionId })) })
  const origin = new URL(base).origin
  out.grant = (await cdp('Browser.grantPermissions', { origin, permissions: ['notifications'] })).error?.message ?? 'ok'
  const { result: { targetId } } = await cdp('Target.createTarget', { url: `${base}/?token=${token}` })
  const { result: { sessionId } } = await cdp('Target.attachToTarget', { targetId, flatten: true })
  const ev = async (expr) => {
    const r = await cdp('Runtime.evaluate', { expression: expr, awaitPromise: true, returnByValue: true }, sessionId)
    return r.result?.result?.value ?? r.result?.exceptionDetails?.exception?.description ?? r.error
  }
  await sleep(2500)
  out.page = await ev(`(async () => { send({ type: 'new_session', project: 0 }); await new Promise(r => setTimeout(r, 1500)); openOpts(); await new Promise(r => setTimeout(r, 800)); return { key: !!pushKey, perm: Notification.permission, msg: pushMsg.textContent } })()`)
  out.enable = await ev(`(async () => { await enablePush(); await new Promise(r => setTimeout(r, 2500)); return { msg: pushMsg.textContent, devices: pushDevices.map(d => d.label + ' ' + new URL(d.endpoint).host) } })()`)
  out.test = await ev(`(async () => {
    const notes = []; const orig = ws.onmessage;
    ws.addEventListener('message', (m) => { const f = JSON.parse(m.data); if (f.type === 'notice') notes.push(f.text) });
    send({ type: 'push_test' });
    for (let i = 0; i < 100 && !notes.some(t => t.startsWith('시험 알림 결과')); i++) await new Promise(r => setTimeout(r, 200));
    await new Promise(r => setTimeout(r, 3000));
    const reg = await navigator.serviceWorker.getRegistration('/');
    const shown = (await reg.getNotifications()).map(n => n.title + ' | ' + n.body + ' | ' + n.tag);
    return { notes, shown };
  })()`)
  out.auto = await ev(`(async () => {
    const a = current;
    send({ type: 'new_session', project: 0 }); await new Promise(r => setTimeout(r, 1000));
    const b = sessionList.find(x => x.id !== a).id;
    openSession(b); await new Promise(r => setTimeout(r, 800));
    // Turn in A while B is on screen: notify. Turn in B while B is on screen: no notification.
    send({ type: 'send', session: a, client_id: 'pa', text: 'hello A' });
    send({ type: 'send', session: b, client_id: 'pb', text: 'hello B' });
    await new Promise(r => setTimeout(r, 6000));
    send({ type: 'send', session: a, client_id: 'pp', text: '[perm] need approval' });
    await new Promise(r => setTimeout(r, 6000));
    const reg = await navigator.serviceWorker.getRegistration('/');
    const name = (t) => t.startsWith('done-' + a) ? 'done-A' : t.startsWith('done-' + b) ? 'done-B' : t.startsWith('perm-' + a) ? 'perm-A' : t;
    const shown = (await reg.getNotifications()).map(n => n.body + ' | ' + name(n.tag));
    return { shown, visible: document.visibilityState, focused: document.hasFocus() };
  })()`)
  out.disable = await ev(`(async () => { await disablePush(); await new Promise(r => setTimeout(r, 1500)); return { msg: pushMsg.textContent, devices: pushDevices.length } })()`)
} finally {
  proc.kill()
}
console.log(JSON.stringify(out, null, 2))
process.exit(0)
