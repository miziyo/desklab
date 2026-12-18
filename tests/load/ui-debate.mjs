// Item 4-56 (browser): debate a finished pi answer, remember the turn count, and stop a debate.
// Run: node tests/load/run-debate.mjs ui-debate
// Usage: node ui-debate.mjs <base> <token> <projDir> <outsideDir> <dataDir> <serverLog> <agyLog>
import { createRequire } from 'node:module'
const require = createRequire((process.env.LABDESK_REAL_HOME ?? process.env.USERPROFILE) + '/.labdesk/tools/hyperframes/package.json')
const puppeteer = require('puppeteer-core')
const [base, token] = process.argv.slice(2)
const failures = []
const check = (ok, what) => { if (!ok) failures.push(what); console.log((ok ? 'ok   ' : 'FAIL ') + what) }

const browser = await puppeteer.launch({ executablePath: process.env.LABDESK_TEST_CHROME ?? 'C:/Program Files/Google/Chrome/Application/chrome.exe', headless: true,
  // The isolated runner points the home folders at a test profile; Chrome itself needs the real ones.
  env: { ...process.env, ...(process.env.LABDESK_REAL_HOME && {
    USERPROFILE: process.env.LABDESK_REAL_HOME, APPDATA: process.env.LABDESK_REAL_HOME + '/AppData/Roaming',
    LOCALAPPDATA: process.env.LABDESK_REAL_HOME + '/AppData/Local',
  }) } })
// The same small page API as before; clicks go through the DOM like the earlier version of this test.
const tab = await browser.newPage()
tab.on('pageerror', (e) => check(false, 'pageerror ' + e.message))
const page = {
  setViewport: (v) => tab.setViewport(v),
  goto: (url) => tab.goto(url),
  reload: () => tab.reload(),
  evaluate: (fn, ...args) => tab.evaluate(fn, ...args),
  waitFor: (fn, options = {}, ...args) => tab.waitForFunction(fn, { timeout: 15000, ...options }, ...args),
  waitForSelector: (selector, options = {}) => tab.waitForSelector(selector, { timeout: 15000, ...options }),
  read: (selector, fn) => tab.$eval(selector, fn),
  click: (selector) => tab.$eval(selector, (n) => n.click()),
  hover: (selector) => tab.hover(selector),
  escape: () => tab.keyboard.press('Escape'),
  close: () => browser.close(),
}
try {
  await page.setViewport({ width: 1280, height: 900 })
  await page.goto(base + '/?token=' + encodeURIComponent(token))
  await page.waitFor(() => typeof ws !== 'undefined' && ws?.readyState === WebSocket.OPEN)
  await page.evaluate(() => send({ type: 'models', agy: true }))
  await page.waitFor(() => agyModels?.some((m) => m.value === 'gemini-4-neon'), { timeout: 30000 })
  await page.evaluate(() => send({ type: 'set_agent', agent: 'pi' }))
  await page.waitFor(() => piChosen, { timeout: 20000 })
  await page.evaluate(() => send({ type: 'models' }))
  await page.waitFor(() => models?.some((m) => m.value === 'openai-codex/gpt-6.2-sol'), { timeout: 30000 })
  await page.evaluate(() => send({ type: 'set_listen_model', model: 'anthropic/claude-sonnet-5-5' }))
  await page.waitFor(() => listenModel === 'anthropic/claude-sonnet-5-5')
  const before = await page.evaluate(() => current)
  await page.evaluate(() => send({ type: 'new_session', project: 0 }))
  await page.waitFor((prev) => ready && current && current !== prev && sessionAgent === 'pi', { timeout: 20000 }, before)
  const session = await page.evaluate(() => current)

  const ask = async (text, count) => {
    await page.evaluate((prompt) => sendText(prompt), text)
    await page.waitFor((n) => !busy && document.querySelectorAll('#thread .debate-start').length === n, { timeout: 60000 }, count)
  }
  await ask('토론할 첫 답변', 1)
  await ask('그 다음 답변', 2)
  const seq = await page.read('#thread .debate-start', (b) => b.closest('.msg.assistant').dataset.seq)
  const answer = `#thread .msg.assistant[data-seq="${seq}"]`
  const pick = answer + ' .debate-pick'
  const start = answer + ' .debate-start'
  const result = `#thread .card.debate[data-answer-seq="${seq}"]`
  const liveCard = result + ':has(.debate-stop)'
  const text = await page.read(start, (b) => [b.textContent, b.nextElementSibling.textContent])
  check(text.join(' ') === '토론 ▾', 'debate button and menu under a finished answer: ' + text.join(' '))

  await page.click(pick)
  await page.waitForSelector('#debateMenu', { visible: true })
  const menu = await page.read('#debateMenu', (n) => [...n.querySelectorAll('button')].map((b) => [b.textContent, b.getAttribute('aria-pressed')]))
  check(menu.map(([label]) => label).join(',') === '1턴,2턴,3턴,4턴,5턴,6턴'
    && menu[3][1] === 'true', 'menu offers 1–6 turns with 4 selected: ' + JSON.stringify(menu))
  await page.click('#debateMenu [data-turns="2"]')
  await page.reload()
  await page.waitFor(() => typeof ready !== 'undefined' && ready, { timeout: 20000 })
  await page.waitFor((id) => current === id, { timeout: 20000 }, session)
  await page.waitForSelector(pick, { visible: true })
  await page.click(pick)
  await page.waitForSelector('#debateMenu', { visible: true })
  const saved = await page.read('#debateMenu [aria-pressed="true"]', (b) => [b.textContent, localStorage.getItem('debateTurns')])
  check(saved.join(' ') === '2턴 2', '2 turns remembered after reload: ' + saved.join(' '))
  await page.escape()

  await page.click(start)
  await page.waitForSelector(liveCard, { visible: true, timeout: 20000 })
  const progress = await page.read(liveCard, (n) => {
    window.testDebateCard = n
    return {
      text: n.querySelector('.debate-title').textContent,
      stop: n.querySelector('.head .debate-stop').textContent,
      anchor: n.previousElementSibling?.dataset.seq,
      fold: n.querySelector('details').open,
    }
  })
  check(/^토론 중 · [0-2]\/2턴 ·$/.test(progress.text) && progress.stop === '중지' && progress.anchor === seq && !progress.fold,
    'live card below the answer with progress, stop and a closed fold: ' + JSON.stringify(progress))
  await page.waitForSelector(result + '[data-seq]', { visible: true, timeout: 90000 })
  const reused = await page.evaluate((selector) => document.querySelectorAll(selector).length === 1
    && document.querySelector(selector) === window.testDebateCard, result)
  check(reused, 'the conclusion updates the live card in place: ' + reused)
  const card = await page.read(result, (n) => ({
    head: n.querySelector('.head').textContent,
    headings: [...n.querySelectorAll('.debate-conclusion h2')].filter((h) => h.getClientRects().length).map((h) => h.textContent),
    fold: n.querySelector('details').open,
    summary: n.querySelector('summary').textContent,
    anchor: n.previousElementSibling?.dataset.seq,
    resume: !!n.querySelector('.debate-resume'),
  }))
  check(card.head === '토론 결론' && card.headings.join(',') === '맞는 점,틀린 점,고친 답'
    && !card.fold && card.summary === '토론 과정 (2턴 · 참여 3명)' && card.anchor === seq && !card.resume,
    'conclusion below the selected answer with the debate closed: ' + JSON.stringify(card))
  const paragraph = result + ' .debate-conclusion p'
  await page.hover(paragraph)
  const quote = await page.read(paragraph, (p) => p.querySelector('.paraask')?.textContent)
  check(quote === '↳ 이 문단에 답', 'hovering a conclusion paragraph shows its quote button: ' + quote)

  await page.setViewport({ width: 390, height: 844 })
  await page.click(pick)
  await page.waitForSelector('#debateMenu', { visible: true })
  await page.click('#debateMenu [data-turns="6"]')
  await page.click(start)
  await page.waitForSelector(liveCard + ' .debate-round[data-turn="1"]', { timeout: 20000 })
  const first = await page.read(liveCard, (n) => ({
    fold: n.querySelector('details').open,
    statements: n.querySelectorAll('[data-turn="1"] .debate-statement').length,
    progress: n.querySelector('.debate-title').textContent,
  }))
  check(!first.fold && first.statements === 3 && /^토론 중 · [1-6]\/6턴 ·$/.test(first.progress),
    'the closed fold gains all first-turn statements while running: ' + JSON.stringify(first))
  await page.click(liveCard + ' summary')
  await page.waitForSelector(liveCard + ' .debate-round[data-turn="2"]', { visible: true, timeout: 20000 })
  const opened = await page.read(liveCard + ' details', (n) => n.open)
  check(opened, 'new statements leave an opened fold open: ' + opened)

  await page.reload()
  await page.waitFor((id) => typeof ready !== 'undefined' && ready && current === id, { timeout: 20000 }, session)
  await page.waitForSelector(liveCard, { visible: true, timeout: 20000 })
  const restored = await page.read(liveCard, (n) => {
    window.testDebateCard = n
    return {
      text: n.querySelector('.debate-title').textContent,
      rounds: n.querySelectorAll('.debate-round').length,
      statements: n.querySelectorAll('[data-turn="1"] .debate-statement').length,
    }
  })
  check(/^토론 중 · [2-6]\/6턴 ·$/.test(restored.text) && restored.rounds >= 2 && restored.statements === 3,
    'phone reload restores the live card and its turns: ' + JSON.stringify(restored))
  await page.click(liveCard + ' .debate-stop')
  await page.waitForSelector(liveCard, { hidden: true, timeout: 20000 })
  const stopped = await page.evaluate((selector) => {
    const n = window.testDebateCard
    const button = n.querySelector('.debate-resume')
    return {
      count: document.querySelectorAll(selector).length,
      saved: n.isConnected && !!n.dataset.seq,
      head: n.querySelector('.debate-title').textContent,
      conclusion: !!n.querySelector('.debate-conclusion'),
      rounds: n.querySelectorAll('.debate-round').length,
      seq: n.dataset.seq,
      first: n.querySelector('[data-turn="1"]').textContent,
      resume: button?.getClientRects().length && button.textContent,
    }
  }, result)
  check(stopped.saved && stopped.count === 2 && stopped.head === '토론 중지됨' && !stopped.conclusion && stopped.rounds >= restored.rounds,
    'stop updates the same card and keeps the completed turns: ' + JSON.stringify(stopped))

  const old = result + '[data-seq="' + stopped.seq + '"]'
  check(stopped.resume === '이어서 토론', 'only the unfinished saved card has a visible resume button: ' + stopped.resume)
  const zero = await page.evaluate(() => {
    const n = debateNode(-1)
    finishDebateCard(n, { seq: -1, body: { interrupted: true, turns: [], turnsUsed: 0 } })
    return [n.querySelector('.debate-title').textContent, !!n.querySelector('.debate-resume')]
  })
  check(zero[0] === '토론 끊김' && !zero[1], 'interrupted card with no turns has no button: ' + JSON.stringify(zero))

  await page.evaluate(() => {
    const original = ws.send.bind(ws)
    ws.send = (text) => {
      const msg = JSON.parse(text)
      if (msg.type === 'resume_debate') window.testResumeRequest = msg
      return original(text)
    }
  })
  await page.click(old + ' .debate-resume')
  await page.waitForSelector(liveCard + ' [data-turn="1"]', { timeout: 20000 })
  const running = await page.evaluate((selector, oldCard) => ({
    request: window.testResumeRequest,
    first: document.querySelector(selector + ' [data-turn="1"]').textContent,
    resumeVisible: [...document.querySelectorAll('.debate-resume')].some((b) => b.getClientRects().length),
    oldShown: !!document.querySelector(oldCard)?.getClientRects().length,
  }), liveCard, old)
  check(running.request?.session === session && running.request.seq === Number(stopped.seq)
    && running.first === stopped.first && !running.resumeVisible,
  'resume sends the saved seq, restores turn 1 and hides resume buttons while running: ' + JSON.stringify([running.request, running.resumeVisible]))
  check(!running.oldShown, 'the old card is hidden while its resume runs')

  // The old card is only hidden while the resume runs; wait until the result removes it.
  await page.waitFor((selector) => !document.querySelector(selector), { timeout: 90000 }, old)
  const replacement = await page.evaluate((selector) => [...document.querySelectorAll(selector)].map((n) => ({
    seq: n.dataset.seq, conclusion: !!n.querySelector('.debate-conclusion'), resume: !!n.querySelector('.debate-resume'),
  })), result)
  check(replacement.length === 2 && replacement.every((n) => n.seq && n.seq !== stopped.seq && n.conclusion && !n.resume),
    'finished resume replaces the old card with a conclusion: ' + JSON.stringify(replacement))
  await page.reload()
  await page.waitFor((id) => typeof ready !== 'undefined' && ready && current === id, { timeout: 20000 }, session)
  const history = await page.evaluate((selector, oldSelector, oldSeq, answerSeq) => {
    const event = (seq, resumes) => ({ kind: 'debate', seq, body: { answerSeq, turns: [], turnsUsed: 0, resumes } })
    prependOlder([event(oldSeq)], hasMore)
    const before = [document.querySelectorAll(selector).length, !!document.querySelector(oldSelector)]
    prependOlder([event(-2), event(-1, -2)], hasMore)
    return [...before, !!document.querySelector(selector + '[data-seq="-2"]'), !!document.querySelector(selector + '[data-seq="-1"]')]
  }, result, old, Number(stopped.seq), Number(seq))
  check(history[0] === 2 && !history[1] && !history[2] && history[3],
    'history hides replaced cards across pages and within one page: ' + JSON.stringify(history))
} catch (e) {
  check(false, String(e?.stack || e))
} finally {
  await page.close()
}
console.log(failures.length ? 'FAILED ' + failures.length : 'ALL OK')
process.exitCode = failures.length ? 1 : 0
