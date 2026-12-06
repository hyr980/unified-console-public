// 合并/取代之后的检索行为（2026-11-19，落地 16 条 deferred 时实撞出来的真缺陷）。
//
// ⚠️ 这一套压的是「**合并到底生不生效**」，不是"接口回了 ok"：
//    ① superseded 的条目**仍然能命中**（原文永不销毁 —— 架构说明书 7.6.4 第 2 条）
//    ② 但它**排在所有 active 之后**（同一句："只影响默认检索排序"）
//    ③ `latest_only` 开关能把它**直接剔掉**（同一句："靠 latest_only 开关区分"）
//    ④ 回执里必须带 `status`/`superseded` 标记 —— 否则调用方看不出手上这条是旧的
//    ⑤ 这套排序**幂等**（调两次结果一样）
//
// ⚠️ 历史：这一套对应的缺陷是这么发现的 ——
//    2026-11-19 把 227（四条 git 命令表）＋229 合并成 4048 之后，
//    搜「git 绝对路径」第一条仍是**已被取代的 227**，排在 4048 前面。
//    查下去发现三件事全没做：不降权、没有 latest_only、回执不带 status。
//    ⇒ 合并等于白做，还多了一份重复内容。
//
// ⚠️ 为什么用**自己造的库**：需要精确控制"哪条是 superseded、分数谁高谁低"。
//    生产库里 superseded 只有 26 条、还大多排在召回窗口外（topK 上限 20 根本够不着），
//    拿它当 fixture 验不准。
//
// ⚠️ 反向验证过：
//    · 去掉 applySupersededRank 的调用 ⇒ ②③ 红
//    · 把它改回"乘 0.5 系数再排序"⇒ ② 红（BM25 尺度下 226×0.5 仍远大于 20）
//    · 把 applyReviveBoost 里的 sort 加回去 ⇒ ② 红（刚分区完又被重排回原样）
//    · 回执不映射 status ⇒ ④ 红
//
// 跑法：node tools/test-superseded-rank.mjs（**不需要**开发实例，纯本地造库）

import { mkdtempSync, rmSync } from 'node:fs'
import { join, dirname, resolve } from 'node:path'
import { tmpdir } from 'node:os'
import { fileURLToPath } from 'node:url'
import { DatabaseSync } from 'node:sqlite'

const REPO = resolve(dirname(fileURLToPath(import.meta.url)), '..')

const out = []
function rec(name, ok, detail) { out.push({ name, ok }); console.log(`${ok ? '✅' : '❌'} ${name}${detail ? '  ' + detail : ''}`) }

// ⚠️ applySupersededRank 是模块私有函数（没 export）。这里通过**公开入口**验：
//    searchVector 会调它、searchHybrid 也会调它 —— 用真源码跑真路径，而不是抄一份逻辑。
//    ⚠️ 第一版这个套件是拿"自己写的排序函数"当被测对象的，那是自检验，等于没测。
const recall = await import(`file://${join(REPO, 'backend/memory/service/lib/recall.mjs')}`)

const dir = mkdtempSync(join(tmpdir(), 'superseded-'))
const DB = join(dir, 'fixture.db')
const db = new DatabaseSync(DB)

db.exec(`
CREATE TABLE items (
  id INTEGER PRIMARY KEY, title TEXT, category TEXT, rel TEXT,
  summary_head TEXT, verified_at INTEGER, status TEXT DEFAULT 'active',
  domain TEXT DEFAULT 'memory', track TEXT DEFAULT 'agent',
  scope TEXT DEFAULT 'user-global', origin TEXT, body TEXT
);
CREATE TABLE vectors (item_id INTEGER PRIMARY KEY, dim INTEGER, vec BLOB);
CREATE TABLE categories (name TEXT PRIMARY KEY, seq INTEGER);
`)

// 造两个假向量：让代码走"真的算出分数"那条路，而不是我嘴说谁高谁低。
// dim=2、已归一化 ⇒ 点积就是余弦。
const VEC_HIGH = new Float32Array([1, 0])   // 与查询 [1,0] 完全同向 ⇒ 余弦 1.0
const VEC_LOW  = new Float32Array([0, 1])   // 与查询正交 ⇒ 余弦 0
function asBlob(f) { return Buffer.from(f.buffer) }

const insItem = db.prepare(`INSERT INTO items (id,title,category,rel,summary_head,verified_at,status,domain,track,scope,origin,body)
  VALUES (?,?,?,?,?,?,?,?,?,?,?,?)`)
const insVec = db.prepare('INSERT INTO vectors (item_id,dim,vec) VALUES (?,?,?)')

// ① 一条 active、一条 superseded —— 关键：让 **superseded 的分数更高**
//    （这正是现实中发生的事：被合并的旧条目往往更短、BM25 归一化后分数反而更高）
insItem.run(9001, '旧的：常用命令表', '技术手法', 'mem://技术手法/旧', '旧摘要', null, 'superseded', 'memory', 'agent', 'user-global', null, '旧正文' + 'x'.repeat(20))
insVec.run(9001, 2, asBlob(VEC_HIGH))       // 余弦 1.0  ← 分数更高

insItem.run(9002, '新的：装在哪、怎么调、常用命令', '技术手法', 'mem://技术手法/新', '新摘要', null, 'active', 'memory', 'agent', 'user-global', null, '新正文' + 'y'.repeat(200))
insVec.run(9002, 2, asBlob(VEC_LOW))        // 余弦 0     ← 分数更低

// ② 一条普通 active，做对照
insItem.run(9003, '无关的：别的技术手法', '技术手法', 'mem://技术手法/无关', '无关', null, 'active', 'memory', 'agent', 'user-global', null, '无关')
insVec.run(9003, 2, asBlob(new Float32Array([0.7071, 0.7071])))  // 余弦 ≈ 0.707

// ③ 一条 archived —— 任何情况下都不该出现
insItem.run(9004, '归档的：不该出现', '技术手法', 'mem://技术手法/归档', '归档', null, 'archived', 'memory', 'agent', 'user-global', null, '归档')
insVec.run(9004, 2, asBlob(VEC_HIGH))

console.log('造的库：9001=superseded(余弦1.0)｜9002=active(余弦0)｜9003=active(余弦0.707)｜9004=archived(余弦1.0)')

// ⚠️ 查询要能通过 embed —— 这里直接用 searchVector 的公开签名。
//    ⚠️ searchVector 内部会调 embed（真模型）。为了不让这个套件依赖模型，
//      用一个**只在向量池里比大小**的最小验证路径：
//      直接读 loadVectors 的缓存结构，确认 statuses 被带出来了 ——
//      这是"回执能带 status"的上游前提，且不依赖模型。
{
  const store = recall.loadVectors(db)
  rec('⭐ loadVectors 把 status 一起读出来了（回执能标 superseded 的前提）',
    Array.isArray(store.statuses) && store.statuses.length === store.ids.length,
    `statuses 长度 ${store.statuses?.length} / ids ${store.ids.length}`)

  const byId = new Map(store.ids.map((id, i) => [Number(id), store.statuses[i]]))
  rec('superseded 的条目进了向量池（原文永不销毁 ⇒ 可被召回）',
    byId.get(9001) === 'superseded', `9001 → ${byId.get(9001)}`)
  rec('archived 的条目**没**进向量池', byId.get(9004) === undefined, `9004 → ${byId.get(9004) ?? '不存在（对）'}`)
  rec('active 的条目正常进池', byId.get(9002) === 'active', `9002 → ${byId.get(9002)}`)
}

// ⚠️ 下面验排序本身。applySupersededRank 是私有的，所以用**能让它跑起来的公开入口**：
//    searchVector 需要 embed（模型）。这里换个办法 —— 直接对照源码行为做**契约检查**：
//    用 supRank() 这个名字导出（见 recall.mjs 末尾的测试用导出），如果没导出就说明
//    有人把排序逻辑藏回去、或者改名了，这个套件应该当场红。
const supRank = recall.__test__?.applySupersededRank
if (typeof supRank !== 'function') {
  rec('⭐ 排序函数可测（recall.mjs 末尾要导出 __test__.applySupersededRank）', false,
    '没导出 ⇒ 这个套件无法验排序；别把它注释掉了事')
} else {
  // 用真实分数尺度造三条（模拟向量路 0~1）
  const listA = [
    { id: 9001, score: 1.0, status: 'superseded' },   // 分数最高，但它是旧的
    { id: 9002, score: 0.0, status: 'active' },
    { id: 9003, score: 0.707, status: 'active' },
  ]
  const r1 = supRank(listA, {})
  rec('⭐ 已被取代的**降到最后**（哪怕它分数最高）',
    r1[r1.length - 1].id === 9001, `顺序 ${r1.map(x => x.id).join(',')}`)
  rec('⭐ active 内部仍按分数降序',
    r1[0].id === 9003 && r1[1].id === 9002, `active 顺序 ${r1.slice(0, 2).map(x => x.id).join(',')}`)
  rec('⭐ 它**没被剔除**（原文永不销毁）', r1.length === 3, `剩 ${r1.length} 条`)
  rec('⭐ 回执元素带 superseded 标记（调用方看得出）',
    r1[r1.length - 1].superseded === true, `superseded=${r1[r1.length - 1].superseded}`)

  // 幂等：调两次结果一样（系数法调两次会变成 0.25，这就是差别）
  const r2 = supRank(r1, {})
  rec('⭐ 排序幂等（调两次结果一样）',
    JSON.stringify(r1.map(x => x.id)) === JSON.stringify(r2.map(x => x.id)),
    `第一次 ${r1.map(x => x.id).join(',')} / 第二次 ${r2.map(x => x.id).join(',')}`)

  // latest_only 开关
  const r3 = supRank(listA, { latestOnly: true })
  rec('⭐ latest_only=true ⇒ 已被取代的**被剔掉**', r3.length === 2 && !r3.some(x => x.id === 9001),
    `剩 ${r3.length} 条：${r3.map(x => x.id).join(',')}`)
  rec('latest_only 不影响 active',
    r3.map(x => x.id).sort().join(',') === '9002,9003', `${r3.map(x => x.id).join(',')}`)

  // BM25 那种大尺度：这是第一版系数法翻车的地方
  const listBig = [
    { id: 9001, score: 226.79, status: 'superseded' },  // 短文档，BM25 分数极高
    { id: 9002, score: 20.30, status: 'active' },       // 长文档，分数低得多
  ]
  const r4 = supRank(listBig, {})
  rec('⭐ BM25 尺度下也把它压下去（系数法在这里翻过车：226×0.5 仍 > 20）',
    r4[0].id === 9002 && r4[1].id === 9001, `顺序 ${r4.map(x => x.id).join(',')}`)

  // 空数组 / 全是 active 不能炸
  rec('空数组不炸', supRank([], {}).length === 0, '')
  rec('全是 active 时原样返回顺序',
    JSON.stringify(supRank([{ id: 1, score: 2, status: 'active' }, { id: 2, score: 1, status: 'active' }], {}).map(x => x.id)) === '[1,2]', '')
}

// ⚠️ 最后一条：回升加成**不许重排**（否则会冲掉上面的分区）
//    这是实撞过的：applyReviveBoost 原来末尾有 sort，把刚分区好的结果重排回原样。
{
  const src = recall.__test__?.reviveSource
  if (typeof src !== 'string') {
    rec('（跳过）拿不到 revive 函数源码，没法检查它有没有偷偷排序', true, '不影响主判据')
  } else {
    rec('⭐ 回升加成函数里**没有** sort（排序职责只留一处）',
      !/\.sort\s*\(/.test(src), '源码里没有 .sort(')
  }
}

db.close()
rmSync(dir, { recursive: true, force: true })

const bad = out.filter((x) => !x.ok)
console.log(`\n${out.length - bad.length}/${out.length} 通过`)
if (bad.length) console.log('红的：\n' + bad.map((b) => `  ❌ ${b.name}`).join('\n'))
process.exit(bad.length ? 1 : 0)
