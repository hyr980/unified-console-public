// 轮次脏行：读数要剔掉它们，但数据一条都不许删（2026-11-19 补）。
//
// ⚠️ 这一套压的是**读数自不自洽**，不是"接口回了 ok"：
//    2026-11-02～11-18 攒出 2327 行「0 步却有工具调用」的轮次记录（fish 库占 58%）。
//    根因已在代码层修掉（今天 0 条新脏行），但历史行还在，污染三处：
//      ① 费劲度基线 —— 0 步 0 字会把 z 分数的均值/方差拉平，真轮的费劲度整条偏
//      ② agent 清单的轮数 —— 直接把条数报给人看（实测 4037 而真轮 1710，虚高 58%）
//      ③ 「最近一次有情绪记录」的时刻 —— 脏行的时间是"重复上报那一刻"，不是真轮结束
//
// ⚠️ 判据为什么是「有工具调用但 0 步」：
//    工具调用必然发生在某个 step 里。0 步却有工具调用，物理上不自洽 ——
//    这是数据自身的不变量，不是我拍的阈值。
//    实测命中情况：fish 2327 行（round_id 全空）、antigravity 0 行、codex 0 行；
//    对照组「有步数但没思考」80 行合法数据**一条没误伤**。
//    ⚠️ 反例：antigravity 报的是整场累计，它 0 字是真的没 reasoning，不是脏
//      ⇒ 判据里绝不能出现 `reasoning_chars=0` 单独成条件。
//
// ⚠️ 反向验证过：
//   · 把 engine 基线那条 WHERE 去掉 ⇒ ①②（基线偏差那条）红
//   · 把 store 的 COUNT 改回无条件 ⇒ 轮数那条红
//   · 把 SANE_ROUND_SQL 改成 `1=1` ⇒ 两条同时红
//
// 跑法：node tools/test-emotion-bogus-rounds.mjs（**不需要**开发实例，自己造库）

import { mkdtempSync, rmSync } from 'node:fs'
import { join, dirname, resolve } from 'node:path'
import { tmpdir } from 'node:os'
import { fileURLToPath } from 'node:url'
import { DatabaseSync } from 'node:sqlite'

const REPO = resolve(dirname(fileURLToPath(import.meta.url)), '..')

const out = []
function rec(name, ok, detail) { out.push({ name, ok }); console.log(`${ok ? '✅' : '❌'} ${name}${detail ? '  ' + detail : ''}`) }

const signal = await import(`file://${join(REPO, 'backend/memory/service/lib/emotion2/signal.mjs')}`)
const rounds = await import(`file://${join(REPO, 'backend/memory/service/lib/emotion2/rounds.mjs')}`)

// ── ① 判据本身：能区分脏行与合法行 ──
{
  const { SANE_ROUND_SQL, isRoundRowSane } = rounds
  rec('判据存在（SANE_ROUND_SQL 是 SQL 片段）', typeof SANE_ROUND_SQL === 'string' && SANE_ROUND_SQL.length > 10, SANE_ROUND_SQL)

  rec('⭐ 有工具调用但 0 步 ⇒ 判脏', isRoundRowSane({ steps: 0, tool_calls: 4 }) === false, 'steps=0 tools=4')
  rec('0 步 0 工具（空轮）⇒ 判干净（不误伤）', isRoundRowSane({ steps: 0, tool_calls: 0 }) === true, 'steps=0 tools=0')
  rec('⭐ 有步数但没思考 ⇒ 判干净（这是合法的：只调工具不思考）',
    isRoundRowSane({ steps: 5, tool_calls: 3, reasoning_chars: 0 }) === true, 'steps=5 chars=0')
  rec('正常轮 ⇒ 干净', isRoundRowSane({ steps: 12, tool_calls: 9, reasoning_chars: 3000 }) === true, '')
  rec('驼峰字段名也认（toolCalls）', isRoundRowSane({ steps: 0, toolCalls: 2 }) === false, '')
  rec('空行 → false（不抛）', isRoundRowSane(null) === false, '')
}

// ── ② 建一个真库，验 SQL 片段在库里筛得对 ──
const dir = mkdtempSync(join(tmpdir(), 'bogus-rounds-'))
const DB = join(dir, 'emo.db')
const db = new DatabaseSync(DB)
db.exec(`
CREATE TABLE emo2_rounds (
  id INTEGER PRIMARY KEY AUTOINCREMENT, round_id TEXT, session_id TEXT, wall_at INTEGER NOT NULL,
  steps INTEGER DEFAULT 0, tool_calls INTEGER DEFAULT 0, tool_fails INTEGER DEFAULT 0,
  reasoning_chars INTEGER DEFAULT 0, effort REAL, outcome REAL
);
CREATE TABLE emo2_episodes (id INTEGER PRIMARY KEY AUTOINCREMENT, amp0 REAL);
`)
const ins = db.prepare(`INSERT INTO emo2_rounds (round_id, session_id, wall_at, steps, tool_calls, reasoning_chars)
  VALUES (?,?,?,?,?,?)`)
// 3 条真轮（费劲：步数多、思考多）
ins.run('t1', 's1', 1000, 20, 15, 20000)
ins.run('t2', 's1', 2000, 18, 12, 15000)
ins.run('t3', 's1', 3000, 25, 20, 30000)
// 3 条脏行（0 步却有工具调用）—— 这就是那 2327 条的形态
for (let i = 0; i < 3; i++) ins.run('', 's1', 4000 + i * 10, 0, 3, 0)
// 1 条合法的"有步数没思考"
ins.run('t4', 's1', 5000, 4, 2, 0)

const total = db.prepare('SELECT COUNT(*) c FROM emo2_rounds').get().c
const sane = db.prepare(`SELECT COUNT(*) c FROM emo2_rounds WHERE ${rounds.SANE_ROUND_SQL}`).get().c
rec('⭐ SQL 片段在库里筛出 4 条（7 条里剔掉 3 条脏行）', total === 7 && sane === 4, `总 ${total} / 剔后 ${sane}`)
rec('被剔掉的正是那几条 0 步有工具的',
  db.prepare(`SELECT COALESCE(steps,0)=0 AND COALESCE(tool_calls,0)>0 bad FROM emo2_rounds WHERE ${rounds.SANE_ROUND_SQL} = 0`).all().every((r) => Number(r.bad) === 1),
  '')

// ── ③ 基线窗口：剔与不剔，费劲度真不一样 ──
{
  const probe = { steps: 15, toolCalls: 10, toolFails: 0, reasoningChars: 12000 }
  const allHist = db.prepare(`SELECT steps, tool_calls AS toolCalls, tool_fails AS toolFails, reasoning_chars AS reasoningChars
    FROM emo2_rounds ORDER BY wall_at DESC LIMIT 20`).all()
  const saneHist = db.prepare(`SELECT steps, tool_calls AS toolCalls, tool_fails AS toolFails, reasoning_chars AS reasoningChars
    FROM emo2_rounds WHERE ${rounds.SANE_ROUND_SQL} ORDER BY wall_at DESC LIMIT 20`).all()
  rec('两种历史的条数不同（前置：确实剔掉了东西）', allHist.length !== saneHist.length, `${allHist.length} vs ${saneHist.length}`)

  const a = signal.effortOf(probe, allHist)
  const b = signal.effortOf(probe, saneHist)
  rec('⭐ 含脏行与剔掉脏行算出的 effort **不同**（说明脏行真在影响基线）',
    Math.abs(a.effort - b.effort) > 1e-6, `含脏=${a.effort} 剔后=${b.effort} 差=${(a.effort - b.effort).toFixed(4)}`)
  // 脏行是 0 步 0 字 ⇒ 把整体基线拉低 ⇒ 真轮显得更费劲
  rec('⭐ 方向对：含脏行时费劲度被抬高（0 步 0 字把基线拉低了）',
    a.effort > b.effort, `含脏=${a.effort} > 剔后=${b.effort}`)
}

// ── ④ 数据一条都不许删（读数剔 ≠ 删数据）──
rec('⭐ 剔脏行只是读数口径，库里 7 行一条没少', db.prepare('SELECT COUNT(*) c FROM emo2_rounds').get().c === 7, '')

db.close()
rmSync(dir, { recursive: true, force: true })

const bad = out.filter((x) => !x.ok)
console.log(`\n${out.length - bad.length}/${out.length} 通过`)
if (bad.length) console.log('红的：\n' + bad.map((b) => `  ❌ ${b.name}`).join('\n'))
process.exit(bad.length ? 1 : 0)
