// Item 4-62 stage 6 (browser): Settings › General finds a new release, refuses a bad hash, then
// installs and labdesk starts again under the supervisor. Run through run-update.sh.
// Usage: node ui-update.mjs <base> <token> <test root> <asset name> <program file name>
// LABDESK_CHROME: another Chrome or Chromium (default: Chrome in Program Files).
import { createRequire } from 'node:module'
import fs from 'node:fs'
import path from 'node:path'
import crypto from 'node:crypto'
const require = createRequire((process.env.USERPROFILE || process.env.HOME) + '/.labdesk/tools/hyperframes/package.json')
const puppeteer = require('puppeteer-core')
const [base, token, root, asset, program] = process.argv.slice(2)
const sleep = (ms) => new Promise((r) => setTimeout(r, ms))
const failures = []
const check = (ok, what) => { if (!ok) failures.push(what); console.log((ok ? 'ok   ' : 'FAIL ') + what) }
const marker = 'labdesk-update-test-marker'
const bin = path.join(root, 'bin', program)
const hasMarker = () => fs.readFileSync(bin).subarray(-64).toString('latin1').includes(marker)

const browser = await puppeteer.launch({ executablePath: process.env.LABDESK_CHROME || 'C:/Program Files/Google/Chrome/Application/chrome.exe', headless: true, args: ['--no-sandbox'] })
const page = await browser.newPage()
page.on('pageerror', (e) => { console.log('pageerror', e.message); failures.push('pageerror ' + e.message) })
const toasts = []
await page.exposeFunction('noteToast', (t) => toasts.push(t))
await page.evaluateOnNewDocument(() => {
  new MutationObserver(() => { const t = document.querySelector('.toast'); if (t && t.textContent !== window.__lastToast) { window.__lastToast = t.textContent; window.noteToast(t.textContent) } })
    .observe(document, { childList: true, subtree: true, characterData: true })
})
await page.goto(base + '/?token=' + token)
await page.waitForFunction(() => $('selfInfo').textContent.startsWith('labdesk'), { timeout: 15000 }).catch(() => {})
await page.evaluate(() => openSettings('general'))
const info = () => page.evaluate(() => $('selfInfo').textContent)
const button = () => page.evaluate(() => $('selfCheck').textContent)
check(/^labdesk 0\.0\.9 · 아직 확인 안 함/.test(await info()), 'before a check: version and not checked: ' + await info())
check(await button() === '지금 확인', 'the button says 지금 확인: ' + await button())

// 0. No release yet (GitHub answers 404): said plainly, nothing offered.
const tagFile = path.join(root, 'gh', 'tag')
const tag = fs.readFileSync(tagFile, 'utf8'); fs.rmSync(tagFile)
await page.evaluate(() => $('selfCheck').click())
await page.waitForFunction(() => /릴리스가 없습니다/.test(window.__lastToast || ''), { timeout: 15000 }).catch(() => {})
check(toasts.some((t) => /아직 공개된 labdesk 릴리스가 없습니다/.test(t)), 'no release yet: ' + toasts.join(' | '))
check(await button() === '지금 확인', 'no release: the button still only checks')
fs.writeFileSync(tagFile, tag)
toasts.length = 0

// 1. Check now: the new release is shown, with its page and the update button.
await page.evaluate(() => $('selfCheck').click())
await page.waitForFunction(() => $('selfCheck').textContent === '업데이트', { timeout: 15000 }).catch(() => {})
check(/새 판 v0\.2\.0 · 마지막 확인 방금/.test(await info()), 'after the check: the new version: ' + await info())
check(await button() === '업데이트', 'the button now installs: ' + await button())
const notes = await page.evaluate(() => !$('selfNotes').hidden && $('selfNotes').href)
check(notes === 'https://github.com/example/desklab/releases/tag/v0.2.0', 'the release page link: ' + notes)
await sleep(500)
check(toasts.filter((t) => /labdesk 새 판 v0\.2\.0/.test(t)).length === 1, 'one toast tells about the new version: ' + toasts.join(' | '))
const reqs = () => fs.readFileSync(path.join(root, 'gh', 'requests.txt'), 'utf8')
check(/GET \/repos\/example\/desklab\/releases\/latest labdesk/.test(reqs()), 'asked releases/latest with its own User-Agent')

// 2. A wrong hash: nothing is swapped.
toasts.length = 0
await page.evaluate(() => $('selfCheck').click())
await page.waitForFunction(() => /해시가 맞지 않습니다/.test(window.__lastToast || ''), { timeout: 20000 }).catch(() => {})
check(toasts.some((t) => /해시가 맞지 않습니다/.test(t)), 'a wrong hash is refused: ' + toasts.join(' | '))
check(!hasMarker() && !fs.existsSync(bin + '.old'), 'the program is unchanged after the refusal')
check(!fs.existsSync(path.join(root, 'data', 'update')), 'the refused download was removed')
await page.waitForFunction(() => $('selfCheck').textContent === '업데이트' && !$('selfCheck').disabled, { timeout: 5000 }).catch(() => {})
check(await button() === '업데이트', 'the button is free again: ' + await button())

// 3. The right hash: installed, labdesk starts again, the page reconnects.
const sum = crypto.createHash('sha256').update(fs.readFileSync(path.join(root, 'gh', 'assets', asset))).digest('hex')
fs.writeFileSync(path.join(root, 'gh', 'assets', 'SHA256SUMS.txt'), `${sum}  ${asset}\n`)
// 3a. The downloaded program runs but is another version than the release says: refused.
toasts.length = 0
await page.evaluate(() => $('selfCheck').click())
await page.waitForFunction(() => /판 번호가 릴리스와 다릅니다/.test(window.__lastToast || ''), { timeout: 30000 }).catch(() => {})
check(toasts.some((t) => /판 번호가 릴리스와 다릅니다 \(labdesk 0\.1\.0\)/.test(t)), 'the new program is run first; another version is refused: ' + toasts.join(' | '))
check(!hasMarker(), 'the program is unchanged after that refusal')
// 3b. The release that matches its program.
fs.writeFileSync(tagFile, 'v0.1.0')
await page.waitForFunction(() => !$('selfCheck').disabled, { timeout: 5000 }).catch(() => {})
await page.evaluate(() => send({ type: 'self_update', install: false }))
await page.waitForFunction(() => /새 판 v0\.1\.0/.test($('selfInfo').textContent), { timeout: 15000 }).catch(() => {})
check(/새 판 v0\.1\.0/.test(await info()), 'checked again: ' + await info())
toasts.length = 0
await page.evaluate(() => $('selfCheck').click())
await page.waitForFunction(() => /설치했습니다/.test(window.__lastToast || ''), { timeout: 30000 }).catch(() => {})
check(toasts.some((t) => /labdesk v0\.1\.0을\(를\) 설치했습니다/.test(t)), 'installed and starting again: ' + toasts.join(' | '))
check(/GET \/download\//.test(reqs()), 'the zip was downloaded')
// The server goes away and comes back (a new check time 0 = not checked yet).
await page.waitForFunction(() => /아직 확인 안 함/.test($('selfInfo').textContent), { timeout: 40000, polling: 300 }).catch(() => {})
check(/아직 확인 안 함/.test(await info()), 'the page is connected to the started-again server: ' + await info())
check(hasMarker(), 'the program file is the release one')
await sleep(500)
// On Windows the supervisor itself still runs from the renamed file, so that one stays until a later start.
if (process.platform === 'win32' && !process.env.DIRECT) check(fs.existsSync(bin + '.old'), 'the old program stays while the supervisor runs from it')
else check(!fs.existsSync(bin + '.old'), 'the old program was removed at the start')
// On Linux a renamed running program can be removed, so also see that the new file is the one that runs.
if (process.platform === 'linux') {
  const real = fs.realpathSync(bin)
  check(fs.readdirSync('/proc').some((p) => { try { return /^\d+$/.test(p) && fs.readlinkSync(`/proc/${p}/exe`) === real } catch { return false } }), 'the running program is the release one')
}
if (process.env.DIRECT) {
  check(!fs.existsSync(path.join(root, 'data', 'watchdog.json')), 'no supervisor: the new program was started by the old one')
} else {
  const wd = JSON.parse(fs.readFileSync(path.join(root, 'data', 'watchdog.json'), 'utf8'))
  const last = (wd.restarts || []).at(-1) || {}
  check(last.update === true && last.code === 75, 'the supervisor logged an update restart, not a crash: ' + JSON.stringify(last))
}
check(!fs.existsSync(path.join(root, 'data', 'update')), 'the download folder was removed')
check(await page.evaluate(() => $('selfCheck').textContent === '지금 확인' && !$('selfCheck').disabled), 'the button is 지금 확인 again')
await browser.close()
console.log(failures.length ? `${failures.length} failed` : 'all passed')
process.exit(failures.length ? 1 : 0)
