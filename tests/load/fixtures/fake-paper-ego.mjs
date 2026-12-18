// Item 4-61: stand-in for ego-browser. It never opens a browser or makes requests.
import { appendFileSync, writeFileSync } from 'node:fs'

if (process.argv[2] !== 'nodejs') throw new Error('expected nodejs')
let script = ''
for await (const chunk of process.stdin.setEncoding('utf8')) script += chunk
const read = (pattern) => JSON.parse(script.match(pattern)?.[1] ?? 'null')
const space = read(/(?:createTaskSpace|useTaskSpace)\((.*)\);/)
if (!space) throw new Error('missing task space')
if (script.includes('await task.finish({ keep: [] })')) {
  appendFileSync(process.env.LABDESK_FAKE_EGO_LOG, JSON.stringify({ finished: space }) + '\n')
} else {
  const out = read(/^const OUT = (.*);$/m)
  const url = read(/await page.goto\((.*)\);/)
  if (!out || new URL(url).hostname !== '127.0.0.1') throw new Error('expected loopback test URL')
  const bot = url.endsWith('/bot')
  const title = bot ? 'Verify you are human' : 'Sample research'
  const text = bot ? 'Just a moment' : 'The local browser fixture returned research text. '.repeat(12)
  appendFileSync(process.env.LABDESK_FAKE_EGO_LOG, JSON.stringify({ started: space, url }) + '\n')
  writeFileSync(out, JSON.stringify({ ok: true, title, text, url, html: '<html><body>' + text + '</body></html>' }))
}
