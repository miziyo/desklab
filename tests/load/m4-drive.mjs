// Item 4-49 stage 1: the Drive tidy on a fake Drive (LABDESK_DRIVE_TEST), with the night run
// forced (LABDESK_DRIVE_TICK_NOW: the first check of the 5-minute loop, about a minute after start).
// The fake agent sorts by keywords (배터리/battery/cell: research, 애매: unclear, else not;
// "새폴더": a new numbered folder, "나쁜경로": a bad folder name).
// Usage: node m4-drive.mjs <base> <token> <drive> <wiki> <inbox> <data> <tidyLog>
import { existsSync, mkdirSync, readFileSync, readdirSync } from 'node:fs'
const [base, token, drive, wiki, inbox, data, tidyLog] = process.argv.slice(2)
const R = drive + '/배터리_연구_통합자료_2026'
const fails = []
const check = (ok, what) => { if (!ok) fails.push(what); console.log((ok ? 'ok   ' : 'FAIL ') + what) }
const sleep = (ms) => new Promise((r) => setTimeout(r, ms))
const frames = []
const ws = new WebSocket(base.replace(/^http/, 'ws') + '/ws', { headers: { cookie: `labdesk_token=${token}` } })
ws.onmessage = (m) => frames.push(JSON.parse(m.data))
await new Promise((r) => (ws.onopen = r))
const send = (o) => ws.send(JSON.stringify(o))
const until = async (pred, ms = 30000) => { const end = Date.now() + ms; while (Date.now() < end) { const f = frames.find(pred); if (f) return f; await sleep(50) } return null }
const mark = () => frames.length
const after = (m, p) => (f) => frames.indexOf(f) >= m && p(f)
const tidy = async () => { const m = mark(); send({ type: 'dream' }); return (await until(after(m, (f) => f.type === 'dream')))?.driveTidy }
const notice = async (msg, re) => { const m = mark(); send(msg); return (await until(after(m, (f) => f.type === 'notice' && re.test(f.text || '')), 20000))?.text }
const at = (p) => existsSync(p)

await until((f) => f.type === 'sessions')
// Item 4-62 stage 2: without a wiki the Drive tidy stays off (no row, no start).
let d = await tidy()
check(d?.found === false, 'no wiki yet: the Drive tidy is hidden: ' + JSON.stringify({ found: d?.found }))
let t0 = await notice({ type: 'drive_tidy_start' }, /드라이브 정리/)
check(/연구 위키를 연결해야/.test(t0 || ''), 'no wiki yet: start is refused: ' + t0)
send({ type: 'set_wiki', dir: wiki, inbox })
d = await tidy()
check(d?.found === true && !d.lastRun && d.started === false, 'found the fake Drive, nothing run yet: ' + JSON.stringify(d))

// The night run (forced) comes with the first check of the 5-minute loop.
const end = Date.now() + 150000
while (Date.now() < end && !(d?.lastRun > 0 && !d.busy)) { await sleep(3000); d = await tidy() }
check(d?.lastRun > 0 && !d.lastError, 'the night run ran: ' + JSON.stringify({ lastRun: d?.lastRun, err: d?.lastError }))
check(d.research.endsWith('배터리_연구_통합자료_2026'), 'research folder: the one named 연구: ' + d.research)
check(d.started === false && d.plannedCount === 8 && d.unsureCount === 1 && d.kept === 2 && d.moved === 0, 'preview: 8 to move, 1 unclear, 2 kept, nothing moved: ' + JSON.stringify({ p: d.plannedCount, u: d.unsureCount, k: d.kept, m: d.moved }))
check(at(drive + '/배터리 열 시험.pdf') && at(drive + '/run_001_battery.csv') && at(drive + '/P45A 배터리 셀'), 'preview moved no file')
const group = d.planned.find((e) => e.entry === 'run_#_battery.csv')
check(group?.count === 3, 'three files with one name pattern are one entry: ' + JSON.stringify(group))
const bad = d.planned.find((e) => e.entry === 'battery 나쁜경로.pdf')
const fresh = d.planned.find((e) => e.entry === 'battery_cell_새폴더.pdf')
check(bad?.target === '99_드라이브정리_미분류' && fresh?.target === '40_새_묶음', 'targets: a bad one falls back, a new numbered one is kept: ' + bad?.target + ' / ' + fresh?.target)
const asked = existsSync(tidyLog) ? readFileSync(tidyLog, 'utf8') : ''
check(/<<LABDESK-DRIVE-TIDY>>/.test(asked) && /파일 묶음 3개/.test(asked) && /- 01_데이터셋_원본/.test(asked) && !/labdesk-backup|바로가기|desktop\.ini|통합자료|프로젝트 폴더/.test(asked), 'the question: groups, subfolders, skipped items (and a folder holding a labdesk project) left out')

// The user's choices: the unclear one is research; one planned is not.
let t = await notice({ type: 'drive_tidy_decide', entry: '애매한 메모.txt', research: true }, /애매한 메모/)
check(/옮길 것에 넣었습니다/.test(t || ''), 'unclear → research (preview: planned): ' + t)
t = await notice({ type: 'drive_tidy_decide', entry: 'battery 제외할 것.pdf', research: false }, /제외할 것/)
check(/그대로 둡니다/.test(t || ''), 'planned → not: ' + t)
t = await notice({ type: 'drive_tidy_decide', entry: '게임 설정.txt', research: true }, /고를 항목이 아닙니다|게임 설정/)
check(/고를 항목이 아닙니다/.test(t || ''), 'a kept item cannot be chosen: ' + t)
d = await tidy()
check(d.plannedCount === 8 && d.unsureCount === 0 && d.kept === 3, 'after the choices: 8 planned, none unclear: ' + JSON.stringify({ p: d.plannedCount, u: d.unsureCount, k: d.kept }))

// Start moving.
t = await notice({ type: 'drive_tidy_start' }, /드라이브 정리를 시작했습니다|드라이브/)
t = t && /시작했습니다/.test(t) ? t : (await until((f) => f.type === 'notice' && /드라이브 정리를 시작했습니다/.test(f.text || ''), 20000))?.text
check(/8개를 연구 폴더로 옮김/.test(t || ''), 'start: 8 moved: ' + t)
check(!at(drive + '/배터리 열 시험.pdf') && readFileSync(R + '/01_데이터셋_원본/배터리 열 시험.pdf', 'utf8').trim() === 'old' && readFileSync(R + '/01_데이터셋_원본/배터리 열 시험 (2).pdf', 'utf8').trim() === 'new', 'a name clash keeps both files ("(2)")')
check(at(R + '/40_새_묶음/battery_cell_새폴더.pdf') && at(R + '/99_드라이브정리_미분류/battery 나쁜경로.pdf') && at(R + '/01_데이터셋_원본/P45A 배터리 셀/cell.csv') && at(R + '/01_데이터셋_원본/애매한 메모.txt'), 'moved into their folders (new, fallback, folder, unclear)')
check(at(drive + '/battery 제외할 것.pdf') && at(drive + '/게임 설정.txt') && at(drive + '/게임 모드/a.json') && at(drive + '/labdesk-backup/b.tar') && at(drive + '/바로가기.lnk') && at(drive + '/배터리 프로젝트 폴더/sub'), 'the rest stays (the project folder too)')
const log = readFileSync(data + '/drive-moves.jsonl', 'utf8').trim().split('\n').map((l) => JSON.parse(l))
check(log.length === 8 && log.every((r) => r.kind === 'move' && r.from && r.to), 'the move log has 8 lines')
const events = readdirSync(inbox).filter((n) => /drive_tidy_T4/.test(n))
const ev = events.length ? readFileSync(inbox + '/' + events[0], 'utf8') : ''
const srcPath = /원자료 경로: (.+)/.exec(ev)?.[1]?.trim()
check(events.length === 1 && /8개를 연구 폴더로 옮겼다/.test(ev) && srcPath && /배터리 열 시험 \(2\)\.pdf/.test(readFileSync(srcPath, 'utf8')), 'the wiki inbox has one T4 event with the move list: ' + events.join(','))
d = await tidy()
check(d.started && d.moved === 8 && d.movedList.some((e) => e.entry === 'run_#_battery.csv' && e.count === 3), 'status: 8 moved, the group is one line')

// Undo one entry (a group), then all.
t = await notice({ type: 'drive_tidy_undo', entry: 'run_#_battery.csv' }, /되돌렸습니다|되돌릴/)
check(/3개를 원래 자리로 되돌렸습니다/.test(t || '') && at(drive + '/run_002_battery.csv') && !at(R + '/01_데이터셋_원본/run_002_battery.csv'), 'undo a group: ' + t)
t = await notice({ type: 'drive_tidy_undo' }, /되돌렸습니다|되돌릴/)
check(/5개를 원래 자리로 되돌렸습니다/.test(t || '') && at(drive + '/배터리 열 시험.pdf') && readFileSync(drive + '/배터리 열 시험.pdf', 'utf8').trim() === 'new' && at(R + '/01_데이터셋_원본/배터리 열 시험.pdf') && at(drive + '/P45A 배터리 셀/cell.csv'), 'undo all: ' + t)
d = await tidy()
check(d.moved === 0 && readdirSync(inbox).filter((n) => /drive_tidy_T4/.test(n)).length === 3, 'after undo: nothing moved; the wiki heard of each undo')
t = await notice({ type: 'drive_tidy_undo' }, /되돌릴 항목이 없습니다|되돌렸습니다/)
check(/되돌릴 항목이 없습니다/.test(t || ''), 'nothing left to undo: ' + t)

// Item 4-62 stage 2: an empty folder chosen as the wiki gets the starter (rules, tools, an inbox
// beside it); the Drive tidy stays on with it.
const starter = data + '/starter-wiki'
mkdirSync(starter, { recursive: true })
let m0 = mark()
send({ type: 'set_wiki', dir: starter, inbox: '' })
let sf = await until(after(m0, (x) => x.type === 'dream' || x.type === 'error'))
const sw = sf?.wiki || {}
check(sf?.type === 'dream' && sw.dirOk && sw.full && sw.inboxOk && /starter-wiki_inbox$/.test(sw.inbox || '') && at(starter + '/WIKI_RULES.md') && at(starter + '/tools/check_wiki.py') && at(starter + '/.wiki_local.json'),
  'empty folder: starter wiki made, with an inbox beside it: ' + JSON.stringify({ type: sf?.type, err: sf?.error, sw }))
check(sf?.driveTidy?.found === true, 'the Drive tidy stays on with the starter wiki: ' + sf?.driveTidy?.found)
m0 = mark()
send({ type: 'set_wiki', dir: drive + '/게임 모드', inbox: '' })
sf = await until(after(m0, (x) => x.type === 'dream' || x.type === 'error'))
check(sf?.type === 'error' && /index\.md/.test(sf.error || '') && !at(drive + '/게임 모드/WIKI_RULES.md'), 'a folder with files gets no starter: ' + sf?.error)

ws.close()
console.log(fails.length ? `\n${fails.length} FAILED` : '\nall passed')
process.exit(fails.length ? 1 : 0)
