// Item 4-51 stage 1 (browser): in an existing main-agent session, the model picker shows a Gemini
// group; picking a Gemini model moves the session to agy, the chip names the harness, and the
// earlier messages stay on screen.
// Run the server as for m4-agy.mjs (run-m4agy.sh). Usage: node ui-switch.mjs <base> <token> ...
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

// a main-agent session with one message
await page.evaluate(() => send({ type: 'new_session', project: 0 }))
await page.waitForFunction(() => typeof current === 'string' && current.length > 0 && ready, { timeout: 20000 })
await page.evaluate(() => sendText('hello before the switch'))
await page.waitForFunction(() => document.querySelectorAll('.msg.assistant').length > 0, { timeout: 30000 })
await sleep(500)
const s = await page.evaluate(() => current)
const chip0 = await page.evaluate(() => $('modelChip').textContent)
check(!/^agy ·/.test(chip0) && / · /.test(chip0), 'chip names the harness: ' + chip0)

// the picker shows a Gemini group (agy's list is read when the picker asks)
await page.evaluate(() => openModels('session'))
await page.waitForFunction(() => [...$('modelList').children].some((r) => /gemini-4/.test(r.textContent)), { timeout: 30000 }).catch(() => {})
const rows = await page.evaluate(() => [...$('modelList').children].map((r) => r.textContent.trim()))
check(rows.some((r) => r === 'Gemini (Antigravity)') && rows.some((r) => /gemini-4-neon/.test(r)), 'picker: Gemini group in a main-agent session: ' + rows.join(' | ').slice(0, 160))
check(/다른 하네스의 모델을 고르면/.test(await page.evaluate(() => $('modelNote').textContent)), 'picker says what picking another harness does')

// pick Gemini: the session moves to agy
await page.evaluate(() => [...$('modelList').children].find((r) => /gemini-4-neon/.test(r.textContent)).click())
await page.waitForFunction((id) => current === id && sessionAgent === 'agy' && ready, { timeout: 60000 }, s).catch(() => {})
await sleep(800)
const after = await page.evaluate(() => ({ agent: sessionAgent, chip: $('modelChip').textContent, text: $('thread') ? $('thread').innerText : document.body.innerText }))
check(after.agent === 'agy' && /^agy · /.test(after.chip), 'session is now agy: ' + after.agent + ' / ' + after.chip)
check(/hello before the switch/.test(after.text) && /🔁/.test(after.text), 'earlier message and the 🔁 line on screen')

// item 4-51 stage 2: the roster block in the settings; the listener's picker has the Gemini group
await page.evaluate(() => openSettings())
await sleep(800)
const roster = await page.evaluate(() => ({ shown: !$('rosterRow').hidden, listen: $('roleListen').textContent, work: $('roleGoalCand').textContent, review: $('roleGoalReview').textContent }))
check(roster.shown && (/ · /.test(roster.listen) || roster.listen === "기본 모델") && /자동/.test(roster.work) && /자동 \(다른 회사/.test(roster.review), 'settings: roster rows: ' + JSON.stringify(roster))
const keeper = await page.evaluate(() => ({ label: $('roleWikiKeeper').parentElement.textContent, text: $('roleWikiKeeper').textContent }))
check(keeper.label.includes('위키 담당') && /^자동 \(.+\) · 생각 /.test(keeper.text), 'settings: wiki keeper row: ' + JSON.stringify(keeper))
await page.evaluate(() => $('roleWikiKeeper').click())
await page.waitForFunction(() => [...$('modelList').children].some((r) => /gemini-4-neon/.test(r.textContent)), { timeout: 20000 }).catch(() => {})
const keeperPicker = await page.evaluate(() => ({ gemini: [...$('modelList').children].some((r) => r.textContent.trim() === 'Gemini (Antigravity)'), effort: !$('roleEffort').hidden, auto: !!$('wikiKeeperAuto'), selected: $('roleEffortSel').value }))
check(keeperPicker.gemini && keeperPicker.effort && keeperPicker.auto && keeperPicker.selected === '', 'wiki keeper picker: Gemini, effort, automatic model: ' + JSON.stringify(keeperPicker))
await page.evaluate(() => openModels('listen'))
await page.waitForFunction(() => [...$('modelList').children].some((r) => /gemini-4/.test(r.textContent)), { timeout: 20000 }).catch(() => {})
check(await page.evaluate(() => [...$('modelList').children].some((r) => r.textContent.trim() === 'Gemini (Antigravity)')), 'listener picker: Gemini group')
await page.evaluate(() => openModels('goalreview'))
await page.waitForFunction(() => [...$('modelList').children].some((r) => /gemini-4/.test(r.textContent)), { timeout: 20000 }).catch(() => {})
check(await page.evaluate(() => [...$('modelList').children].some((r) => r.textContent.trim() === 'Gemini (Antigravity)')), 'reviewer picker: Gemini group (stage 4)')

await page.evaluate(() => openModels('review'))
const reviewGroup = await page.evaluate(() => $('geminiHead')?.textContent)
check(reviewGroup === 'Gemini (Antigravity)', 'session review picker: Gemini group: ' + reviewGroup)
await page.evaluate(() => [...document.querySelectorAll('#geminiHead ~ .mrow .s')].find((r) => r.textContent === 'gemini-4-hydrogen')?.closest('.mrow').click())
await page.waitForFunction(() => sessionOptions.reviewModel === 'gemini-4-hydrogen', { timeout: 10000 }).catch(() => {})
const reviewPick = await page.evaluate(() => [sessionOptions.reviewModel, $('reviewModelBtn').textContent])
check(reviewPick[0] === 'gemini-4-hydrogen' && /^agy · /.test(reviewPick[1]), 'session review picker saves Gemini and labels agy: ' + JSON.stringify(reviewPick))
await browser.close()
console.log(failures.length ? 'FAILED ' + failures.length : 'ALL OK')
process.exit(failures.length ? 1 : 0)
