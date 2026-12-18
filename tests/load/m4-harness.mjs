// Item 4-47: the harness list, the "찾기" button and installing a missing harness, with a fake
// harness folder (LABDESK_HARNESS_TEST=<projDir>-h: `<key>.installed` means installed; the install
// window is a hidden script that makes that file and logs "install <key>", "login <key>").
// The server runs as for m4-pi.mjs (fake pi in LABDESK_PI_CLI), with LABDESK_HARNESS_TEST set.
// Usage: node m4-harness.mjs <base> <token> <projDir> ...
import { existsSync, readFileSync, writeFileSync } from 'node:fs'
import { createRequire } from 'node:module'
const [base, token, proj] = process.argv.slice(2)
const H = proj + '-h'
const fails = []
const check = (ok, what) => { if (!ok) fails.push(what); console.log((ok ? 'ok   ' : 'FAIL ') + what) }
const sleep = (ms) => new Promise((r) => setTimeout(r, ms))
const frames = []
const ws = new WebSocket(base.replace(/^http/, 'ws') + '/ws', { headers: { cookie: `labdesk_token=${token}` } })
ws.onmessage = (m) => frames.push(JSON.parse(m.data))
await new Promise((r) => (ws.onopen = r))
const send = (o) => ws.send(JSON.stringify(o))
const until = async (pred, ms = 30000) => { const end = Date.now() + ms; while (Date.now() < end) { const f = frames.find(pred); if (f) return f; await sleep(50) } return null }
const mark = () => frames.length
const after = (m, p) => (f) => frames.indexOf(f) >= m && p(f)
const lastSessions = () => [...frames].reverse().find((f) => f.type === 'sessions')
const row = (key) => (lastSessions()?.harnesses || []).find((h) => h.key === key)

await until((f) => f.type === 'sessions')
await sleep(1500) // the first search at start
check(lastSessions().piAvailable === false && row('pi')?.installed === false && row('omp')?.installed === false, 'start: nothing installed, pi not offered: ' + JSON.stringify(lastSessions().harnesses))
check(lastSessions().harnesses.map((h) => h.key).join(',') === 'omp,pi,agy,codex,claude'
  && row('codex')?.installed === false && row('claude')?.installed === false,
  'fixed harness list with Codex and Claude Code missing: ' + JSON.stringify(lastSessions().harnesses))

// "찾기" finds a harness installed meanwhile (OMP here: installed, but not the main agent in tests)
writeFileSync(H + '/omp.installed', 'x')
let m = mark()
send({ type: 'find_harnesses' })
const n0 = await until(after(m, (f) => f.type === 'notice' && /하네스를 찾았습니다/.test(f.text || '')))
check(!!n0 && /OMP 깔림/.test(n0.text) && /pi 없음/.test(n0.text) && row('omp')?.installed === true, 'find: ' + n0?.text)

// pi is missing: choosing it is refused
m = mark()
send({ type: 'set_agent', agent: 'pi' })
const refused = await until(after(m, (f) => f.type === 'error' && /pi를 찾지 못했습니다/.test(f.error || '')), 5000)
check(!!refused, 'pi cannot be chosen before it is installed')

// install pi: the window runs the install, then the login; then labdesk finds and connects pi
m = mark()
send({ type: 'install_harness', key: 'pi' })
const opened = await until(after(m, (f) => f.type === 'notice' && /설치 창을 열었습니다/.test(f.text || '')))
const closed = await until(after(m, (f) => f.type === 'notice' && /설치 창이 닫혔습니다/.test(f.text || '')), 60000)
const log = existsSync(H + '/log.txt') ? readFileSync(H + '/log.txt', 'utf8').trim().split(/\r?\n/) : []
check(!!opened && !!closed && log.join('|') === 'install pi|login pi', 'install window: install, then login: ' + log.join(' | '))
check(lastSessions().piAvailable === true && row('pi')?.connected === true && /pi 연결됨/.test(closed?.text || ''), 'pi connected without a restart: ' + closed?.text)

// pi can now be chosen and answers
m = mark()
send({ type: 'set_agent', agent: 'pi' })
await until(after(m, (f) => f.type === 'sessions' && f.agentChoice === 'pi'), 10000)
m = mark()
send({ type: 'new_session', project: 0 })
const sid = (await until(after(m, (f) => f.type === 'created')))?.session
send({ type: 'open', session: sid })
await sleep(500)
m = mark()
send({ type: 'send', session: sid, client_id: 'h1', text: 'Reply with PONG.' })
await until(after(m, (f) => f.type === 'event' && f.event.kind === 'turn_end' && f.event.body?.clientId === 'h1'), 30000)
const answer = frames.slice(m).filter((f) => f.type === 'event' && f.session === sid && f.event.kind === 'assistant').map((f) => f.event.body?.text || '').join('')
check(/pi-fake\[/.test(answer), 'a new session runs on the newly connected pi: ' + answer.split('\n')[0])

// Codex's marker means installed, with no Codex process or account in this fixture.
m = mark()
send({ type: 'install_harness', key: 'codex' })
const codexOpened = await until(after(m, (f) => f.type === 'notice' && /Codex 설치 창을 열었습니다/.test(f.text || '')))
const codexClosed = await until(after(m, (f) => f.type === 'notice' && /Codex 설치 창이 닫혔습니다/.test(f.text || '')))
const codexLog = readFileSync(H + '/log.txt', 'utf8').trim().split(/\r?\n/)
check(!!codexOpened && !!codexClosed && existsSync(H + '/codex.installed') && codexLog.slice(-2).join('|') === 'install codex|login codex',
  'Codex fake install window: ' + codexLog.join(' | '))
check(row('codex')?.installed === true && row('codex')?.connected === false && /PC에서 codex login/.test(row('codex')?.note || ''),
  'Codex marker and sign-in note: ' + JSON.stringify(row('codex')))

m = mark()
send({ type: 'install_harness', key: 'claude' })
const claudeOpened = await until(after(m, (f) => f.type === 'notice' && /Claude Code 설치 창을 열었습니다/.test(f.text || '')))
const claudeClosed = await until(after(m, (f) => f.type === 'notice' && /Claude Code 설치 창이 닫혔습니다/.test(f.text || '')))
const claudeLog = readFileSync(H + '/log.txt', 'utf8').trim().split(/\r?\n/)
check(!!claudeOpened && !!claudeClosed && existsSync(H + '/claude.installed') && claudeLog.slice(-2).join('|') === 'install claude|login claude',
  'Claude Code fake install window: ' + claudeLog.join(' | '))
check(row('claude')?.installed === true && row('claude')?.connected === false && /PC에서 claude auth login/.test(row('claude')?.note || ''),
  'Claude Code marker and sign-in note: ' + JSON.stringify(row('claude')))

m = mark()
send({ type: 'install_harness', key: 'unknown' })
const unknown = await until(after(m, (f) => f.type === 'notice' && /알 수 없는 하네스/.test(f.text || '')), 5000)
check(!!unknown, 'a harness outside the fixed list is refused')

// the settings page shows the rows and the one button
// LABDESK_CHROME: another Chrome or Chromium (default: Chrome in Program Files), as ui-setup.mjs.
const require = createRequire((process.env.USERPROFILE || process.env.HOME) + '/.labdesk/tools/hyperframes/package.json')
const puppeteer = require('puppeteer-core')
const browser = await puppeteer.launch({ executablePath: process.env.LABDESK_CHROME || 'C:/Program Files/Google/Chrome/Application/chrome.exe', headless: true, args: ['--no-sandbox'] })
const page = await browser.newPage()
page.on('pageerror', (e) => { fails.push('pageerror ' + e.message); console.log('pageerror', e.message) })
await page.goto(base + '/?token=' + token)
await page.waitForSelector('#newProject')
await sleep(1500)
const ui = await page.evaluate(() => ({ text: $('harnessList').innerText, buttons: [...document.querySelectorAll('#harnessList button')].length, find: !!$('harnessFind') }))
check(/OMP · 깔림 \(주 에이전트가 아닙니다\)/.test(ui.text) && /pi( \S+)? · 연결됨/.test(ui.text) && /Antigravity · 없음/.test(ui.text)
  && /Codex · 깔림 \(로그인이 필요합니다 \(PC에서 codex login\)\)/.test(ui.text)
  && /Claude Code · 깔림 \(로그인이 필요합니다 \(PC에서 claude auth login\)\)/.test(ui.text)
  && ui.buttons === 1 && ui.find, 'settings rows: ' + ui.text.replace(/\n/g, ' | '))
await browser.close()

send({ type: 'set_agent', agent: 'default' })
await sleep(300)
console.log(fails.length ? 'FAILED ' + fails.length : 'ALL OK')
ws.close()
process.exit(fails.length ? 1 : 0)
