// Checks the Markdown renderer embedded in crates/core/web/index.html.
// Usage: node tests/web/md-check.mjs
import { readFileSync } from 'node:fs'

const html = readFileSync(new URL('../../crates/core/web/index.html', import.meta.url), 'utf8')
const js = html.slice(html.indexOf('// ---- minimal Markdown renderer'), html.indexOf('const newId = () =>'))
const md = new Function(js + '; return md;')()

const cases = [
  ['# 제목', '<h1>제목</h1>'],
  ['**굵게** `a<b>`', '<p><strong>굵게</strong> <code>a&lt;b&gt;</code></p>'],
  ['| 항목 | 값 |\n|---|---|\n| a | **1** |', '<table><thead><tr><th>항목</th><th>값</th></tr></thead><tbody><tr><td>a</td><td><strong>1</strong></td></tr></tbody></table>'],
  ['- 하나\n- 둘', '<ul><li>하나</li><li>둘</li></ul>'],
  ['1. 첫째\n2. 둘째', '<ol><li>첫째</li><li>둘째</li></ol>'],
  ['```py\nprint("<hi>")\n```', '<pre><code>print(&quot;&lt;hi&gt;&quot;)</code></pre>'],
  ['> 인용', '<blockquote><p>인용</p></blockquote>'],
  ['[ok](https://example.com)', '<a href="https://example.com" target="_blank" rel="noopener noreferrer">ok</a>'],
]
const mustNotContain = [
  ['<script>alert(1)</script>', '<script'],
  ['<img src=x onerror=alert(1)>', '<img'],
  ['[bad](javascript:alert(1))', 'href="javascript'],
  ['| <b>x</b> |\n|---|\n| y |', '<b>'],
]
let failed = 0
for (const [input, want] of cases) {
  const got = md(input)
  if (!got.includes(want)) { failed++; console.log('FAIL', JSON.stringify(input), '\n  got ', got, '\n  want', want) }
}
for (const [input, bad] of mustNotContain) {
  const got = md(input)
  if (got.includes(bad)) { failed++; console.log('FAIL (unsafe)', JSON.stringify(input), '->', got) }
}
console.log(failed ? `${failed} failed` : `all ${cases.length + mustNotContain.length} passed`)
process.exit(failed ? 1 : 0)
