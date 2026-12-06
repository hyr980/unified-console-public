// Marvis 任务队列（2026-11-03）：后端把待提炼条目打成任务包写进 inbox，
// 执行方（Marvis）定时取、处理完写 outbox／done；DSH 侧验收。
//
// 为什么这么设计（用户 2026-11-03 定）：
//   - 派活全自动：我写文件进 inbox 不需要人工审批，不用用户复制粘贴。
//   - 出活有提醒：后端写完任务 → 注入块里出现一条纸条，我下次开机就知道该验收。
//   - 执行方只做机械动作（去重/拆段/归类），抽象提炼仍归我 —— 它「信文档不信事实」，不能让它写结论。
//
// 目录约定见 <DSH_DATA_HOME>/marvis/README.md（那是**双方共享**的约定，它也会读）。
import { existsSync, mkdirSync, readdirSync, readFileSync, writeFileSync, statSync } from 'node:fs'
import { join } from 'node:path'
// 称呼正本：与办公室后端读同一个 address.json（见 shared/address.mjs）
import { addressTemplate } from '../../../../shared/address.mjs'

// 数据根：环境变量优先，默认 ~/dsh-data（不写死盘符）
const DATA_HOME = process.env.DSH_DATA_HOME || join(process.env.USERPROFILE || process.env.HOME || '.', 'dsh-data')
export const MARVIS_ROOT = process.env.MARVIS_ROOT || join(DATA_HOME, 'marvis')
const DIRS = ['inbox', 'outbox', 'done', 'verify', 'sent']

function ensureRoot(root) {
  for (const d of DIRS) mkdirSync(join(root, d), { recursive: true })
}

const pad = (n) => String(n).padStart(2, '0')
function today() {
  const d = new Date()
  return `${d.getFullYear()}-${pad(d.getMonth() + 1)}-${pad(d.getDate())}`
}

function nextSeq(dir) {
  if (!existsSync(dir)) return 1
  let max = 0
  for (const f of readdirSync(dir)) {
    const m = f.match(/-(\d{3})\.(task\.md|jsonl)$/)
    if (m) max = Math.max(max, Number(m[1]))
  }
  return max + 1
}

/**
 * 把待提炼条目打成一个任务包。
 * @param {*} db mem.db 连接
 * @param {{limit?:number, category?:string, root?:string, dryRun?:boolean}} opts
 */
export function packQueued(db, opts = {}) {
  const root = opts.root || MARVIS_ROOT
  const limit = Math.max(1, Math.min(Number(opts.limit || 200), 400))
  const category = opts.category || null

  // ⚠️ 2026-11-03 修正（用户纠正）：目标**不是**「待提炼」（buffer/hot 静态层），
  //    而是**竞争档里格式没统一的条目** —— 带 markdown 壳、超长、多段。
  //    粗口径实测：2459 条里 1711 条命中（带 `- **`／`## `／>400 字／含换行）。
  const where = [
    "i.status = 'active'",
    'i.event_kind IS NOT NULL',
    "(i.body LIKE '%- **%' OR i.body LIKE '%## %' OR length(i.body) > 400 OR instr(i.body, char(10)) > 0)",
  ]
  const args = []
  if (category) { where.push('i.category = ?'); args.push(category) }

  const rows = db.prepare(`
    SELECT i.id, i.category, COALESCE(i.body,'') AS body
    FROM items i
    WHERE ${where.join(' AND ')}
    ORDER BY i.category, i.id
    LIMIT ?`).all(...args, limit)

  if (!rows.length) return { ok: false, count: 0, error: category ? `「${category}」没有待提炼的条目` : '没有待提炼的条目' }

  const name = `${today()}-${String(nextSeq(join(root, 'inbox'))).padStart(3, '0')}`
  const payload = rows.map((r) => ({
    srcId: r.id,
    category: r.category,
    chars: r.body.length,
    body: r.body,
  }))
  const jsonl = payload.map((x) => JSON.stringify(x)).join('\n') + '\n'

  const cats = [...new Set(rows.map((r) => r.category))]
  const md = [
    `# 任务 ${name}`,
    '',
    `- 条数：**${rows.length}**`,
    `- 类目：${cats.join('、')}`,
    `- 数据：同目录 \`${name}.jsonl\`（一行一条，字段 srcId / category / chars / body）`,
    '',
    '## 你在处理什么',
    '',
    '这些是我的**长期记忆条目**，从旧库迁移过来的，很多是"整页文档被塞成一条"的样子：',
    '带 `## 标题`、带 `- **字段**：` 的 markdown 壳、或者一条里塞了三五件事。',
    '我要把它们变成**一条只说一件事**的短条目，将来靠「工作区＋类别」两个键就能捞出来用。',
    '',
    '## 每条要做的事',
    '',
    '判断这条该怎么处理，四选一：',
    '',
    '| action | 什么时候用 | 要不要 body |',
    '|---|---|---|',
    '| `keep` | 这条本来就只讲一件事，格式也还行 | **要**，正文原样抄一遍（可去多余空行） |',
    '| `split` | 一条里装了**两件以上**独立的事 | **要**，每段一行，**按原文顺序** |',
    '| `drop` | 纯占位（`待补`／`TODO` 空壳）／与另一条完全重复 | **不给** |',
    '| `review` | 拿不准 | 不给，另写说明 |',
    '',
    '## 拆段的具体要求',
    '',
    '1. **按"一件事"切**，不是按段落长度切。一段讲 A 的坑、一段讲 A 的修法 —— 这是两件事，拆。',
    '2. 每段**必须能独立看懂**：保留它需要的上下文（比如"这个服务"要先说清是哪个服务）。',
    '3. 拆完各段**按原文顺序**拼接起来，**去掉空白后必须等于原正文**。这是硬校验，我会逐字比对。',
    '4. 每个段的 `kind` 可以不同（原来一条里既有 fact 又有 pitfall 是正常的）。',
    '5. 段数别贪多：超过 8 段基本说明你在按小节机械切，那还不如 keep。',
    '',
    '## kind 怎么判（六选一，受控枚举）',
    '',
    '- `rule` 规则 —— 「下次照着做」：做法、纪律、口径、参数取值',
    '- `pitfall` 坑 —— 「下次别这么做」：症状、踩到的错、错误做法',
    '- `fact` 事实 —— 「下次要去查」：环境事实、路径、版本、端口、别人的身份',
    '- `todo` 待办 —— 「下次接着做」：还没做完的事',
    '- `work` 干活 —— 只留个痕：某天做了什么',
    addressTemplate('- `said` 他说过的话 —— {user}确实说过的原话（**必须能在正文里找到引号内容**，别自己编）'),
    '',
    '⚠️ 最容易判错的两个：**做法/判据**别写成 `fact`（那是 `rule`）；**"我踩了个坑"**别写成 `rule`（那是 `pitfall`）。',
    '',
    '## workspace 怎么填',
    '',
    '**只能从正文里明确出现的路径推**（如 `d:/projects/xxx`、`~/work/yyy`）。',
    '推不出、或者这条明显是跨项目通用的经验 ⇒ 填 `通用`。',
    '**不许猜**：正文里一个路径都没有、又看不出属于哪个项目 ⇒ `review`。',
    '',
    '## 交回格式（一行一条 JSON，别加任何解释文字）',
    '',
    '```json',
    '{"srcId": 123, "action": "keep",  "kind": "pitfall", "workspace": "d:/workspace", "body": "……"}',
    '{"srcId": 456, "action": "split", "kind": "fact",    "workspace": "通用",         "body": "第一段……"}',
    '{"srcId": 456, "action": "split", "kind": "rule",    "workspace": "通用",         "body": "第二段……"}',
    '{"srcId": 789, "action": "drop"}',
    '{"srcId": 999, "action": "review", "reason": "正文没有任何路径，判不出属于哪个项目"}',
    '```',
    '',
    '写到 `../outbox/' + name + '.jsonl`（或 `../done/` 下同名）。review 的另写 `' + name + '.review.md`。',
    '**同一个 srcId 只许一种 action**（混着来我会整批拒收）。',
    '',
    '## 四条红线（违反任一条整批作废）',
    '',
    '1. **不许改原文**：结论、数字、路径、命令、报错原文，一个字都不能动。删掉多余的 `## 标题`／`- **字段**：` 这类 markdown 壳可以。',
    '2. **不许补写**：原文没说的话不要替我说。宁可不拆，也不许"我觉得这里应该还有一句"。',
    '3. **拿不准就 `review`** —— 判错一条的代价，比留十个人工复查的大。',
    '4. **不要动 `drop` 之外的东西**：这是只读输入＋写结果的活，别改 inbox 里的文件。',
    '',
  ].join('\n')

  if (opts.dryRun === true) {
    return { ok: true, dryRun: true, count: rows.length, chars: jsonl.length, wouldName: name, categories: cats }
  }

  ensureRoot(root)
  writeFileSync(join(root, 'inbox', `${name}.jsonl`), jsonl, 'utf8')
  writeFileSync(join(root, 'inbox', `${name}.task.md`), md, 'utf8')
  // sent：已派任务存档（我这边验收后还会留一份，sent 只是发出即存）
  writeFileSync(join(root, 'sent', `${name}.jsonl`), jsonl, 'utf8')
  writeFileSync(join(root, 'sent', `${name}.task.md`), md, 'utf8')

  return { ok: true, batch: name, count: rows.length, chars: jsonl.length, categories: cats, root }
}

/** 队列状态：inbox 里几个任务、outbox/done 里几批结果没过验收 */
export function queueStatus(root = MARVIS_ROOT) {
  const list = (d) => {
    const p = join(root, d)
    if (!existsSync(p)) return []
    return readdirSync(p).filter((f) => !f.startsWith('.')).map((f) => {
      const st = statSync(join(p, f))
      return { file: f, mtime: st.mtimeMs, size: st.size }
    })
  }
  const pendingBatches = list('inbox').filter((f) => f.file.endsWith('.task.md')).map((f) => f.file.replace(/\.task\.md$/, ''))
  const doneBatches = new Set([
    ...list('outbox').map((f) => f.file.replace(/\.(jsonl|md)$/, '')),
    ...list('done').map((f) => f.file.replace(/\.(jsonl|md)$/, '')),
  ])
  const verified = new Set(list('verify').map((f) => f.file.replace(/\.(md|json)$/, '')))
  const unverified = [...doneBatches].filter((b) => !verified.has(b))

  return {
    ok: true,
    root,
    inbox: { batches: pendingBatches, count: pendingBatches.length },
    outbox: { count: list('outbox').length, items: list('outbox').slice(-5) },
    done: { count: list('done').length },
    unverified,                       // 交了但还没验收的批次
    unverifiedCount: unverified.length,
  }
}

/** 读回一批结果（给验收用） */
export function readResult(batch, root = MARVIS_ROOT) {
  for (const d of ['outbox', 'done']) {
    const p = join(root, d, `${batch}.jsonl`)
    if (existsSync(p)) {
      const lines = readFileSync(p, 'utf8').split('\n').filter((l) => l.trim())
      return { ok: true, batch, dir: d, rows: lines.map((l) => { try { return JSON.parse(l) } catch { return null } }).filter(Boolean) }
    }
  }
  return { ok: false, batch, error: '这批结果还没交回（outbox 和 done 都没有）' }
}
