// Item 4-61: read the text operators in the load test's deliberately simple PDF.
import { readFileSync, writeFileSync } from 'node:fs'

const [encodingFlag, encoding, input, output] = process.argv.slice(2)
if (encodingFlag !== '-enc' || encoding !== 'UTF-8' || !input || !output) throw new Error('bad pdftotext arguments')
const pdf = readFileSync(input, 'ascii')
const stream = pdf.match(/\nstream\n(BT[\s\S]+?ET)\nendstream/)
if (!pdf.startsWith('%PDF-') || !stream) throw new Error('expected the generated PDF')
const lines = [...stream[1].matchAll(/\(([^()]*)\) Tj T\*/g)].map((match) => match[1])
if (!lines.length) throw new Error('missing fixture text')
writeFileSync(output, lines.join('\n') + '\n', 'utf8')
