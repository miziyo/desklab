// Item 4-62 stage 6: a fake GitHub for labdesk's update check (run-update.sh).
// Usage: node fake-github.mjs <port> <folder>. Serves /repos/<owner>/<repo>/releases/latest with
// the newest version written in <folder>/tag (missing: 404), and the files in <folder>/assets.
// <folder>/requests.txt gets one line per request.
import http from 'node:http'
import fs from 'node:fs'
import path from 'node:path'
const [port, dir] = process.argv.slice(2)
const base = `http://127.0.0.1:${port}`
http.createServer((req, res) => {
  fs.appendFileSync(path.join(dir, 'requests.txt'), `${req.method} ${req.url} ${req.headers['user-agent'] || ''}\n`)
  const url = new URL(req.url, base)
  if (/^\/repos\/[^/]+\/[^/]+\/releases\/latest$/.test(url.pathname)) {
    const tagFile = path.join(dir, 'tag')
    if (!fs.existsSync(tagFile)) { res.writeHead(404); return res.end('{"message":"Not Found"}') }
    const tag = fs.readFileSync(tagFile, 'utf8').trim()
    const assets = fs.readdirSync(path.join(dir, 'assets')).map((name) => ({ name, browser_download_url: `${base}/download/${encodeURIComponent(name)}` }))
    res.writeHead(200, { 'content-type': 'application/json' })
    return res.end(JSON.stringify({ tag_name: tag, html_url: `https://github.com/example/desklab/releases/tag/${tag}`, assets }))
  }
  const m = url.pathname.match(/^\/download\/(.+)$/)
  if (m) {
    const file = path.join(dir, 'assets', path.basename(decodeURIComponent(m[1])))
    if (fs.existsSync(file)) { res.writeHead(200); return res.end(fs.readFileSync(file)) }
  }
  res.writeHead(404); res.end()
}).listen(Number(port), '127.0.0.1')
