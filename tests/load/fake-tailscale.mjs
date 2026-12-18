// Item 4-62 stage 3: a fake `tailscale` for the setup screen test (LABDESK_TAILSCALE_TEST).
// FAKE_TAILSCALE_DIR holds `state` (login | https | ready), `serve.json` and `log.txt`.
// Names are made up: pc.example.ts.net, someone@example.com.
import fs from 'node:fs'
import path from 'node:path'
const dir = process.env.FAKE_TAILSCALE_DIR
const args = process.argv.slice(2)
fs.appendFileSync(path.join(dir, 'log.txt'), args.join(' ') + '\n')
const state = (() => { try { return fs.readFileSync(path.join(dir, 'state'), 'utf8').trim() } catch { return 'login' } })()
const servePath = path.join(dir, 'serve.json')
const dns = 'pc.example.ts.net'
if (args[0] === 'status') {
  if (state === 'login') { console.log(JSON.stringify({ BackendState: 'NeedsLogin', Self: { DNSName: '' } })); process.exit(0) }
  console.log(JSON.stringify({
    BackendState: 'Running',
    Self: { DNSName: dns + '.', UserID: 7, Tags: [] },
    User: { 7: { LoginName: 'someone@example.com' } },
    CertDomains: state === 'https' ? null : [dns],
  }))
} else if (args[0] === 'serve' && args[1] === 'status') {
  console.log(fs.existsSync(servePath) ? fs.readFileSync(servePath, 'utf8') : '{}')
} else if (args[0] === 'serve') {
  const target = args[args.length - 1]
  fs.writeFileSync(servePath, JSON.stringify({ TCP: { 443: { HTTPS: true } }, Web: { [dns + ':443']: { Handlers: { '/': { Proxy: target } } } } }))
  console.log('Available within your tailnet: https://' + dns + '/')
} else {
  console.error('fake tailscale: unknown command ' + args.join(' '))
  process.exit(1)
}
