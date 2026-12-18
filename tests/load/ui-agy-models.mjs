// 2026-12-03 bug: after choosing Antigravity, a new agy session's model picker showed no Gemini
// models until the first message. Now labdesk reads agy's list when agy is chosen (or the picker
// asks), and the picker shows it before any message.
// Run the server as for m4-agy.mjs (run-m4agy.sh). Usage: node ui-agy-models.mjs <base> <token> ...
import { createRequire } from 'node:module'
const require = createRequire(process.env.USERPROFILE + '/.labdesk/tools/hyperframes/package.json')
const puppeteer = require('puppeteer-core')
const [base, token] = process.argv.slice(2)
const sleep = (ms) => new Promise((r) => setTimeout(r, ms))
const failures = []
const check = (ok, what) => { if (!ok) failures.push(what); console.log((ok ? 'ok   ' : 'FAIL ') + what) }

const browser = await puppeteer.launch({ executablePath: 'C:/Program Files/Google/Chrome/Application/chrome.exe', headless: true })
const page = await browser.newPage()
page.on('pageerror', (e) => { console.log('pageerror', e.message); failures.push('pageerror ' + e.message) })
await page.setViewport({ width: 1280, height: 900 })
await page.goto(base + '/?token=' + token)
await page.waitForSelector('#newProject')
await sleep(1500)

// choose agy and open a new session right away (agy's list is not known yet on a fresh data dir)
await page.evaluate(() => send({ type: 'set_agent', agent: 'agy' }))
await page.waitForFunction(() => $('agentSel').value === 'agy', { timeout: 10000 })
await page.evaluate(() => send({ type: 'new_session', project: 0 }))
await page.waitForFunction(() => typeof current === 'string' && current.length > 0 && ready, { timeout: 20000 })
await sleep(300)
check((await page.evaluate(() => sessionAgent)) === 'agy', 'new session is an agy session')

// the picker, before any message: Gemini models appear (no "first message" note)
let sent = 0
page.on('console', () => {})
await page.evaluate(() => { const orig = window.send; window.__modelsAsked = 0; window.send = (o) => { if (o.type === 'models') window.__modelsAsked++; return orig(o) } })
await page.evaluate(() => openModels('session'))
await page.waitForFunction(() => [...document.querySelectorAll('#modelList .mrow, #modelList > *')].some((r) => /gemini/i.test(r.textContent)), { timeout: 30000 }).catch(() => {})
const shown = await page.evaluate(() => ({ rows: [...$('modelList').children].map((r) => r.textContent.trim()).filter(Boolean), note: $('modelNote').textContent }))
check(shown.rows.some((r) => /gemini/i.test(r)) && !/첫 메시지/.test(shown.note), 'picker shows Gemini models before any message: ' + shown.rows.join(' | ').slice(0, 120) + ' / ' + shown.note)
sent = await page.evaluate(() => window.__modelsAsked)
check(sent <= 2, 'the picker asked for the list a bounded number of times: ' + sent)

await page.evaluate(() => send({ type: 'set_agent', agent: 'default' }))
await sleep(300)
await browser.close()
console.log(failures.length ? 'FAILED ' + failures.length : 'ALL OK')
process.exit(failures.length ? 1 : 0)
