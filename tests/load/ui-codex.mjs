// Item 4-52 stage 4. Use the same fake-only server as m4-codex-only, after discovery.
// Usage: node ui-codex.mjs <base> <token>
import { createRequire } from 'node:module'

const require = createRequire((process.env.LABDESK_REAL_HOME ?? process.env.USERPROFILE) + '/.labdesk/tools/hyperframes/package.json')
const puppeteer = require('puppeteer-core')
const [base, token] = process.argv.slice(2)
const fails = []
const check = (ok, what) => { if (!ok) fails.push(what); console.log((ok ? 'ok   ' : 'FAIL ') + what) }
const browser = await puppeteer.launch({
  executablePath: process.env.LABDESK_TEST_CHROME ?? 'C:/Program Files/Google/Chrome/Application/chrome.exe',
  headless: true,
  env: { ...process.env, ...(process.env.LABDESK_REAL_HOME && {
    USERPROFILE: process.env.LABDESK_REAL_HOME, APPDATA: process.env.LABDESK_REAL_HOME + '/AppData/Roaming',
    LOCALAPPDATA: process.env.LABDESK_REAL_HOME + '/AppData/Local',
  }) },
})
try {
  const page = await browser.newPage()
  page.on('pageerror', (error) => check(false, 'pageerror ' + error.message))
  await page.goto(base + '/?token=' + encodeURIComponent(token))
  await page.waitForFunction(() => !document.getElementById('codexUpdateRow').hidden
    && document.getElementById('codexInfo').textContent.startsWith('codex-cli '))
  const before = await page.evaluate(() => {
    openSettings('agent')
    return { rows: $('harnessList').textContent, version: $('codexInfo').textContent,
      update: $('codexUpdate').getClientRects().length, installs: $('harnessList').querySelectorAll('button').length }
  })
  check(/Codex codex-cli .* · 연결됨/.test(before.rows) && before.installs === 4 && before.update === 1,
    'settings show connected Codex, its update button and four missing harnesses: ' + JSON.stringify(before))
  await page.click('#codexUpdate')
  await page.waitForFunction((v) => $('codexInfo').textContent !== v, { timeout: 30000 }, before.version)
  check(true, 'version changed after clicking update: ' + await page.$eval('#codexInfo', (el) => el.textContent))

  const prior = await page.evaluate(() => {
    closeDialog('settingsDlg')
    send({ type: 'new_session', project: 0 })
    return current
  })
  await page.waitForFunction((old) => ready && current && current !== old, {}, prior)
  await page.evaluate(() => send({ type: 'send', session: current, client_id: crypto.randomUUID(), text: 'Codex-only browser answer' }))
  await page.waitForFunction(() => !busy && document.querySelector('#thread .msg.assistant .arow')
    && document.getElementById('thread').textContent.includes('codex-fake'), { timeout: 30000 })
  const shown = await page.evaluate(() => [...document.querySelectorAll('#thread .debate-start, #thread .debate-pick')]
    .filter((b) => b.getClientRects().length).map((b) => b.textContent))
  check(shown.length === 0, 'visible debate controls on the completed Codex answer: ' + JSON.stringify(shown))

  await page.evaluate(() => {
    input.value = '/fake'
    input.setSelectionRange(input.value.length, input.value.length)
    input.dispatchEvent(new Event('input', { bubbles: true }))
  })
  await page.waitForSelector('.slash button', { visible: true })
  const menu = await page.$eval('.slash', (el) => el.innerText)
  check(menu.includes('/fake-skill') && menu.includes('Fake project skill') && !menu.includes('disabled-skill'),
    'Codex slash menu lists the enabled skill: ' + menu.replace(/\n/g, ' | '))

  // Codex names files with its own directive; the answer shows a file link instead of the raw text.
  const cited = await page.evaluate(() => {
    const box = document.createElement('div')
    box.innerHTML = md('완성했습니다.\n\n:codex-file-citation{path="C:/Users/x/보고서 v5.pptx" purpose="output"}\n\n| a |\n|---|\n| :codex-file-citation{path="D:/d/run.csv" purpose="source"} |')
    return { links: [...box.querySelectorAll('a.flink')].map((a) => [a.dataset.fpath, a.textContent]), raw: box.textContent.includes('codex-file-citation') }
  })
  check(cited.links.length === 2 && cited.links[0][0] === 'C:/Users/x/보고서 v5.pptx' && cited.links[0][1] === '📄 보고서 v5.pptx'
    && cited.links[1][0] === 'D:/d/run.csv' && !cited.raw, 'Codex file citations become file links: ' + JSON.stringify(cited))
} catch (e) {
  check(false, String(e?.stack || e))
} finally {
  await browser.close()
}
console.log(fails.length ? 'FAILED ' + fails.length : 'ALL OK')
process.exitCode = fails.length ? 1 : 0
