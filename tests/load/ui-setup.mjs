// Item 4-62 stage 3 (browser): the setup screen on a new install. Run through run-setup.sh.
// Usage: node ui-setup.mjs <base> <token> <test root> <port>
// LABDESK_CHROME: another Chrome or Chromium (default: Chrome in Program Files).
import { createRequire } from 'node:module'
import fs from 'node:fs'
import path from 'node:path'
const require = createRequire((process.env.USERPROFILE || process.env.HOME) + '/.labdesk/tools/hyperframes/package.json')
const puppeteer = require('puppeteer-core')
const [base, token, root, port] = process.argv.slice(2)
const sleep = (ms) => new Promise((r) => setTimeout(r, ms))
const failures = []
const check = (ok, what) => { if (!ok) failures.push(what); console.log((ok ? 'ok   ' : 'FAIL ') + what) }
const shots = process.env.SETUP_SHOTS || ''

const browser = await puppeteer.launch({ executablePath: process.env.LABDESK_CHROME || 'C:/Program Files/Google/Chrome/Application/chrome.exe', headless: true, args: ['--no-sandbox'] })
const page = await browser.newPage()
page.on('pageerror', (e) => { console.log('pageerror', e.message); failures.push('pageerror ' + e.message) })
await page.setViewport({ width: 1280, height: 900 })
// Item 4-62 stage 4: a new install follows the browser language; this test reads the Korean screen.
await page.evaluateOnNewDocument(() => Object.defineProperty(navigator, 'language', { get: () => 'ko-KR' }))
await page.goto(base + '/?token=' + token)
await page.waitForFunction(() => !$('setupDlg').hidden, { timeout: 15000 }).catch(() => {})
check(await page.evaluate(() => !$('setupDlg').hidden), 'a new install opens the setup screen by itself')
const text = () => page.evaluate(() => $('setupDlg').innerText)
await page.waitForFunction(() => /로그인하세요/.test($('setupPhone').innerText), { timeout: 15000 }).catch(() => {})
const harness = await page.evaluate(() => $('setupHarness').innerText)
check(/Claude Code/.test(harness) && /Codex/.test(harness) && /pi/.test(harness), 'harnesses: Claude Code, Codex, pi: ' + harness.replace(/\n/g, ' | '))
check(!/Antigravity/.test(harness), 'Antigravity (not installed) is not offered')
check(await page.evaluate(() => [...$('setupHarness').querySelectorAll('button')].filter((b) => b.textContent === '설치').length >= 3), 'missing harnesses have an install button')
check(/로그인하세요/.test(await page.evaluate(() => $('setupPhone').innerText)), 'Tailscale not logged in: the screen says to log in')
if (shots) await page.screenshot({ path: path.join(shots, 'setup-1-login.png') })

const recheck = async (state, re, what) => {
  fs.writeFileSync(path.join(root, 'tailscale', 'state'), state)
  await page.evaluate(() => [...$('setupPhone').querySelectorAll('button')].find((b) => b.textContent === '다시 확인').click())
  await page.waitForFunction((src) => new RegExp(src).test($('setupPhone').innerText), { timeout: 15000 }, re.source).catch(() => {})
  check(re.test(await page.evaluate(() => $('setupPhone').innerText)), what)
}
await recheck('https', /HTTPS/, 'HTTPS off on the tailnet: the screen links the DNS page')
check(await page.evaluate(() => !!$('setupPhone').querySelector('a[href="https://login.tailscale.com/admin/dns"]')), 'the DNS page link is there')
await recheck('ready', /준비되었습니다/, 'ready: the phone button shows')
await page.evaluate(() => [...$('setupPhone').querySelectorAll('button')].find((b) => b.textContent === '휴대폰 접속 켜기').click())
await page.waitForFunction(() => !!$('setupPhone').querySelector('.qrbox svg'), { timeout: 20000 }).catch(() => {})
check(await page.evaluate(() => !!$('setupPhone').querySelector('.qrbox svg')), 'after the button: a QR code')
check(/https:\/\/pc\.example\.ts\.net\//.test(await page.evaluate(() => $('setupPhone').innerText)), 'the phone address is shown')
const log = fs.readFileSync(path.join(root, 'tailscale', 'log.txt'), 'utf8')
check(log.includes('serve --bg --https=443 http://127.0.0.1:' + port), 'tailscale serve points to this port: ' + (log.match(/serve --bg.*/) || [''])[0])
check(!/someone@example\.com/.test(await page.content()), 'the Tailscale login name is not on the page')
if (shots) await page.screenshot({ path: path.join(shots, 'setup-2-phone.png') })

// Start at logon (test folder).
await page.evaluate(() => $('setupAuto').click())
await sleep(800)
// Item 4-62 stage 5: each operating system has its own logon file and start script.
const win = process.platform === 'win32'
const vbs = path.join(root, 'startup', win ? 'labdesk.vbs' : process.platform === 'darwin' ? 'labdesk.plist' : 'labdesk.desktop')
const startName = win ? 'start.cmd' : 'start.sh'
check(fs.existsSync(vbs) && /--supervise/.test(fs.readFileSync(vbs, win ? 'utf16le' : 'utf8')), 'autostart on: the logon file runs the supervisor: ' + path.basename(vbs))
check(fs.existsSync(path.join(root, 'data', startName)), 'autostart on: ' + startName + ' written (none before)')
check(await page.evaluate(() => $('setupAuto').checked), 'the switch shows on')
await page.evaluate(() => $('setupAuto').click())
await sleep(800)
check(!fs.existsSync(vbs), 'autostart off: the logon file is gone')

// A project folder that already exists.
const other = path.join(root, 'other')
await page.evaluate((p) => { $('setupFolder').value = p; $('setupFolderAdd').click() }, other)
await page.waitForFunction(() => /other/.test($('setupProjects').innerText), { timeout: 10000 }).catch(() => {})
check(/other/.test(await page.evaluate(() => $('setupProjects').innerText)), 'an existing folder is added as a project: ' + await page.evaluate(() => $('setupProjects').innerText))

await page.evaluate(() => $('setupStart').click())
await sleep(800)
check(await page.evaluate(() => $('setupDlg').hidden), '시작하기 closes the screen')
const settings = JSON.parse(fs.readFileSync(path.join(root, 'data', 'settings.json'), 'utf8'))
check(settings.setupDone === true, 'setupDone saved')
await page.reload()
await page.waitForSelector('#newProject')
await sleep(1500)
check(await page.evaluate(() => $('setupDlg').hidden), 'after 시작하기 the screen does not come back')
// Settings can open it again.
await page.evaluate(() => { $('setupOpen').click() })
await sleep(800)
check(await page.evaluate(() => !$('setupDlg').hidden), 'settings > 시작 설정 다시 보기 opens it')
check(!/⚠/.test(await text()), 'no ⚠ on the setup screen')

await browser.close()
console.log(failures.length ? `\n${failures.length} FAILED` : '\nALL OK')
process.exit(failures.length ? 1 : 0)
