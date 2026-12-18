// Item 4-62 stage 4 (browser): the screen in English or Korean.
// Run by run-lang.sh. Usage: node ui-lang.mjs <base> <token>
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
await page.setViewport({ width: 1400, height: 1000 })
let dictLoads = 0
page.on('request', (r) => { if (r.url().includes('/i18n/en.js')) dictLoads++ })

/** Korean text on screen outside the user's and agents' text (and the two-language picker). */
const leftovers = () => page.evaluate(() => {
  const out = new Set()
  const skip = 'script,style,.assistant,.uwrap,.user,.md,.langSel,.slash'
  // Folder paths are the user's own names (a synced drive may be "내 드라이브"): not text to translate.
  const noPath = (s) => s.replace(/[A-Za-z]:\\[^"'()\n]*/g, '').replace(/(^|\s)(~|\/[^\s/]+)\/[^"'()\n]*/g, '')
  const w = document.createTreeWalker(document.body, NodeFilter.SHOW_TEXT)
  for (let n; (n = w.nextNode());) {
    const e = n.parentElement
    if (!/[가-힣]/.test(noPath(n.nodeValue)) || !e || e.closest(skip) || !e.checkVisibility()) continue
    if (/Language · 언어|Auto \(browser\) · 자동|한국어/.test(n.nodeValue)) continue
    out.add(n.nodeValue.trim().slice(0, 100))
  }
  for (const a of ['title', 'placeholder', 'aria-label']) {
    document.querySelectorAll('[' + a + ']').forEach((e) => { const v = e.getAttribute(a); if (/[가-힣]/.test(noPath(v)) && e.checkVisibility() && !e.closest(skip)) out.add(a + ': ' + v.slice(0, 100)) })
  }
  return [...out]
})
const noKorean = async (where) => { const l = await leftovers(); check(l.length === 0, where + ': no Korean on screen: ' + JSON.stringify(l)) }

// 1. Token login (tests, existing installs) with no saved choice: Korean, no dictionary.
await page.goto(base + '/?token=' + token)
await page.waitForFunction(() => document.documentElement.lang === 'ko' && $('setMenuBtn'), { timeout: 15000 }).catch(() => {})
check(await page.evaluate(() => LANG === 'ko' && !I18N), 'no saved choice: Korean screen')
check(await page.evaluate(() => $('setMenuBtn').textContent.includes('설정')), 'Korean text as written: ' + await page.evaluate(() => $('setMenuBtn').textContent))
check(dictLoads === 0, 'Korean page does not load the dictionary: ' + dictLoads)

// 2. Choose English in the settings: saved on the server, the page reloads in English.
await page.evaluate(() => openSettings('general'))
const nav = page.waitForNavigation({ timeout: 15000 }).catch(() => null)
await page.select('#langSel', 'en')
await nav
await page.waitForFunction(() => typeof LANG !== 'undefined' && $('setMenuBtn'), { timeout: 15000 }).catch(() => {})
check(await page.evaluate(() => LANG === 'en' && !!I18N), 'after choosing English: English screen')
check(dictLoads >= 1, 'English page loads the dictionary: ' + dictLoads)
check(await page.evaluate(() => document.documentElement.lang) === 'en', 'html lang is en')
await sleep(1000)
await noKorean('start screen')
for (const tab of ['general', 'safety', 'agent', 'notify', 'memory', 'storage']) {
  await page.evaluate((t) => openSettings(t), tab)
  await sleep(700)
  await noKorean('settings › ' + tab)
}
check(await page.evaluate(() => $('langSel').value) === 'en', 'the picker shows English')
await page.evaluate(() => closeDialog('settingsDlg'))
await page.evaluate(() => $('setMenuBtn').click()); await sleep(300)
await noKorean('settings menu')
await page.keyboard.press('Escape')

// 3. A session with one turn: labels, menus and server notices in English; agent text as it is.
await page.evaluate(() => [...document.querySelectorAll('button')].find((b) => /new session/i.test(b.title)).click())
await sleep(1500)
await noKorean('new session')
await page.type('#input', 'hello there')
await page.keyboard.down('Control'); await page.keyboard.press('Enter'); await page.keyboard.up('Control')
await page.waitForFunction(() => /chunk 9/.test(document.querySelector('.assistant')?.textContent || ''), { timeout: 20000 }).catch(() => {})
await sleep(1000)
await noKorean('after a turn')
check(await page.evaluate(() => /[가-힣]/.test(document.querySelector('.assistant')?.textContent || '')), 'the agent text stays as the agent wrote it (Korean memory note)')
await page.evaluate(() => $('moreBtn').click()); await sleep(300)
await noKorean('more menu')
await page.keyboard.press('Escape')
await page.evaluate(() => $('sessMenuBtn').click()); await sleep(500)
await noKorean('session settings')
await page.keyboard.press('Escape')

// 4. Server text: whole lines and lines with a changing part; agent lines stay.
const sx = await page.evaluate(() => [sx('세션이 지워졌습니다'), sx('에이전트를 시작하지 못했습니다: 오류 X'), sx('대상: 에이전트를 시작하지 못했습니다: x'), sx('에이전트가 쓴 한국어 문장'), tx`${3}개 · 프로젝트 폴더: ${'D:/a'}`])
check(sx[0] === 'The session was deleted', 'server line: ' + sx[0])
check(sx[1] === 'Could not start the agent: 오류 X', 'server line with a changing part: ' + sx[1])
check(sx[2] === 'Target: Could not start the agent: x', 'nested server line: ' + sx[2])
check(sx[3] === '에이전트가 쓴 한국어 문장', 'unknown text stays: ' + sx[3])
check(sx[4] === '3개 · 프로젝트 폴더: D:/a' || sx[4] === '3 · project folder: D:/a', 'page template: ' + sx[4])

// 5. Back to Korean.
await page.evaluate(() => openSettings('general'))
const nav2 = page.waitForNavigation({ timeout: 15000 }).catch(() => null)
await page.select('#langSel', 'ko')
await nav2
await page.waitForFunction(() => typeof LANG !== 'undefined', { timeout: 15000 }).catch(() => {})
check(await page.evaluate(() => LANG === 'ko'), 'back to Korean')

await browser.close()
console.log(failures.length ? '\n' + failures.length + ' FAILED' : '\nALL OK')
process.exit(failures.length ? 1 : 0)
