// Item 4-62 stage 2 (browser): a new home folder shows a quiet page. With no session the page
// used to ask for the session list again on every answer, hundreds of times a second.
// Run the server as for m4-freshhome.mjs (run-freshhome.sh). Usage: node ui-freshhome.mjs <base> <token>
// LABDESK_CHROME: another Chrome or Chromium (default: Chrome in Program Files).
import { createRequire } from 'node:module'
const require = createRequire((process.env.USERPROFILE || process.env.HOME) + '/.labdesk/tools/hyperframes/package.json')
const puppeteer = require('puppeteer-core')
const [base, token] = process.argv.slice(2)
const sleep = (ms) => new Promise((r) => setTimeout(r, ms))
const failures = []
const check = (ok, what) => { if (!ok) failures.push(what); console.log((ok ? 'ok   ' : 'FAIL ') + what) }

const browser = await puppeteer.launch({ executablePath: process.env.LABDESK_CHROME || 'C:/Program Files/Google/Chrome/Application/chrome.exe', headless: true, args: ['--no-sandbox'] })
const page = await browser.newPage()
page.on('pageerror', (e) => { console.log('pageerror', e.message); failures.push('pageerror ' + e.message) })
await page.setViewport({ width: 1280, height: 900 })
// Count what the page sends on its socket.
const sent = {}
const cdp = await page.createCDPSession()
await cdp.send('Network.enable')
cdp.on('Network.webSocketFrameSent', (e) => { try { const t = JSON.parse(e.response.payloadData).type; sent[t] = (sent[t] || 0) + 1 } catch {} })
await page.goto(base + '/?token=' + token)
await page.waitForSelector('#newProject')
await sleep(5000)
check((sent.list || 0) <= 3, 'the page asks for the session list a few times, not in a loop: ' + JSON.stringify(sent))
check(await page.evaluate(() => $('setMenuBtn') && titleEl.textContent === '세션 없음'), 'no session: the title says so')
const alerts = await page.evaluate(() => [...document.querySelectorAll('.alert, .toast, .notice, .banner')].filter((e) => e.offsetParent).map((e) => e.textContent.trim()).filter(Boolean))
check(alerts.length === 0, 'no warning or notice on screen: ' + alerts.join(' | '))

// The memory tab: no start-day line, no wiki warning.
await page.evaluate(() => { $('setMenuBtn').click() })
await sleep(300)
await page.evaluate(() => [...document.querySelectorAll('button, [role=menuitem]')].find((b) => /모든 설정/.test(b.textContent))?.click())
await sleep(500)
await page.evaluate(() => [...document.querySelectorAll('#settingsDlg button')].find((b) => b.textContent.trim() === '기억')?.click())
await page.waitForFunction(() => /판단 모델/.test($('dreamStatus').textContent), { timeout: 10000 }).catch(() => {})
const dream = await page.evaluate(() => $('dreamStatus').textContent)
check(/판단 모델/.test(dream) && !/부터의 대화를 읽음/.test(dream), 'dreaming status has no start-day line: ' + dream)
const wiki = await page.evaluate(() => $('wikiState').textContent)
check(!/⚠/.test(wiki), 'wiki line has no warning: ' + wiki)
const settingsText = await page.evaluate(() => $('settingsDlg').innerText)
check(!/⚠/.test(settingsText), 'no ⚠ anywhere in the settings: ' + (settingsText.match(/.*⚠.*/) || [''])[0])

await browser.close()
console.log(failures.length ? `\n${failures.length} FAILED` : '\nALL OK')
process.exit(failures.length ? 1 : 0)
