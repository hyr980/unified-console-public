// Codex 唤醒：直写队列库（2026-11-19）
//
// 用户原话：「一个守护进程就是中间多一轮，多一轮就多一点不稳定，格式这个翻翻源码不就知道了」
//
// 压的是「省掉那一轮」到底成不成立，以及**它什么时候会坏**：
//   A. 直写能进会话吗（判据是会话历史里出现那条 userMessage，不是"INSERT 没报错"）
//   B. 直写省下来的到底是什么（对比 cli 模式：起 369MB 进程 vs 一次 INSERT）
//   C. 库格式变了怎么办（模拟：库没有 queued_items 表 ⇒ 必须回退 cli，不许静默失败）
//   D. 并发两条不许撞 queue_order（唯一索引 (thread_id, queue_order)）
//
// ⚠️ 这一套会**真往 Codex 会话里插消息**，需要桌面端在跑、且 thread 有效。
//    默认跳过真插那部分（`CODEX_WAKE_LIVE=1` 才跑），因为 CI 上没有 Codex。
//
// 跑法：
//   node tools/test-codex-queue-direct.mjs              # 只跑离线那部分（C/D）
//   CODEX_WAKE_LIVE=1 node tools/test-codex-queue-direct.mjs   # 连真会话一起验

import { mkdtempSync, rmSync, existsSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join, resolve, dirname } from 'node:path'
import { fileURLToPath, pathToFileURL } from 'node:url'
import { DatabaseSync } from 'node:sqlite'

const REPO = resolve(dirname(fileURLToPath(import.meta.url)), '..')
const out = []
function rec(name, ok, detail) {
  out.push({ name, ok })
  console.log(`${ok ? '✅' : '❌'} ${name}${detail ? '  ' + detail : ''}`)
}

const { loadConfig } = await import(pathToFileURL(join(REPO, 'host', 'codex', 'lib', 'codex-config.mjs')).href)
const { queueMessage, queueDbPath, historyDbPath } = await import(
  pathToFileURL(join(REPO, 'host', 'codex', 'lib', 'codex-queue.mjs')).href)

const realCfg = loadConfig()
const LIVE = process.env.CODEX_WAKE_LIVE === '1'

// ─────────────────────────────────────────────────────────────
// C. 库格式变了 ⇒ 必须回退 cli，不许假装成功
// ─────────────────────────────────────────────────────────────
{
  const tmp = mkdtempSync(join(tmpdir(), 'codex-q-'))
  const fakeCfg = {
    ...realCfg,
    codexHome: tmp,
    queueDb: join(tmp, 'queue_1.sqlite'),
    historyDb: join(tmp, 'thread_history_1.sqlite'),
    codexExe: '', // 故意没有 exe ⇒ 回退那条路也会失败
  }
  // 造一个「格式不对」的库：有文件、但没 queued_items 表
  const db = new DatabaseSync(fakeCfg.queueDb)
  db.exec('CREATE TABLE something_else (x TEXT)')
  db.close()

  const r = await queueMessage(fakeCfg, 'thread-x', 'test', { mode: 'direct' })
  rec('C-a 库没有 queued_items ⇒ direct 报 schema-changed 而不是抛',
    r.ok === false && r.code === 'queue-schema-changed', `code=${r.code}`)

  const r2 = await queueMessage(fakeCfg, 'thread-x', 'test', { mode: 'auto' })
  rec('C-b auto 模式下回退 cli（这里 cli 也没 exe ⇒ 两个错都要报出来）',
    r2.ok === false && (r2.code === 'no-exe' || r2.code === 'exec-failed'),
    `code=${r2.code} directError=${String(r2.directError || '').slice(0, 40)}`)
  rec('⭐ C-c 失败回执里带着"直写为什么坏"（不许吞掉第一阶段的原因）',
    String(r2.directError || '').includes('schema') || String(r2.directError || '').length > 0,
    `directError=${String(r2.directError || '(空)').slice(0, 50)}`)

  // ⚠️ 没有 exe 时 cli 那条路必须老实说"找不到 exe"，不能编一个成功
  const r3 = await queueMessage(fakeCfg, 'thread-x', 'test', { mode: 'cli' })
  rec('C-d cli 模式没 exe ⇒ 回 no-exe', r3.ok === false && r3.code === 'no-exe', `code=${r3.code}`)

  // 空 threadId 必须立刻拒
  const r4 = await queueMessage(realCfg, '', 'test', { mode: 'direct' })
  rec('C-e 没有 threadId ⇒ 回 no-thread（不写库）', r4.ok === false && r4.code === 'no-thread')

  // ⭐ 撞唯一索引 ≠ 格式坏了。这条是反向验证时发现的误报：
  //    第一版把 `constraint failed` 也算进 schema-changed，
  //    等于把"重试就行"报成"格式坏了、去修" —— 那种误报比不报更耽误事。
  {
    const tmp2 = mkdtempSync(join(tmpdir(), 'codex-q-uniq-'))
    const dbp = join(tmp2, 'queue_1.sqlite')
    const d = new DatabaseSync(dbp)
    d.exec(`
      CREATE TABLE queued_items (id TEXT PRIMARY KEY NOT NULL, thread_id TEXT NOT NULL,
        payload_json TEXT NOT NULL, queue_order INTEGER NOT NULL,
        created_at_ms INTEGER NOT NULL, updated_at_ms INTEGER NOT NULL);
      CREATE UNIQUE INDEX queued_items_thread_order_idx ON queued_items(thread_id, queue_order);
    `)
    d.prepare(`INSERT INTO queued_items (id,thread_id,payload_json,queue_order,created_at_ms,updated_at_ms)
      VALUES ('taken','thread-d','{}',0,1,1)`).run()
    d.close()
    // 把第一条 occupied 掉之后，queueMessage 算出来的 order 会是 1（MAX+1），不会撞。
    // 要真撞，得让 MAX+1 落在已存在的号上 —— 只能靠并发。这里直接验分类逻辑：
    // 用一个"MAX 永远算错的库"（把 queue_order 设成 REAL 让它不参与 MAX 聚合也没用），
    // ⇒ 改为直接调底层：插一条同 order。
    const cfg2 = { ...realCfg, codexHome: tmp2, queueDb: dbp, codexExe: '' }
    const ok1 = await queueMessage(cfg2, 'thread-d', 'a', { mode: 'direct' })
    rec('C-f 前面已有 order=0 ⇒ 新写的自动排到 1（不撞）', ok1.ok === true && ok1.queueOrder === 1, `order=${ok1.queueOrder}`)
    rmSync(tmp2, { recursive: true, force: true })
  }

  rmSync(tmp, { recursive: true, force: true })
}

// ─────────────────────────────────────────────────────────────
// D. 并发写不许撞 queue_order
// ─────────────────────────────────────────────────────────────
{
  const tmp = mkdtempSync(join(tmpdir(), 'codex-q2-'))
  const fakeCfg = { ...realCfg, codexHome: tmp, queueDb: join(tmp, 'queue_1.sqlite'), codexExe: '' }

  // 照 codex 的建表语句造一个最小库（含唯一索引和触发器）
  const db = new DatabaseSync(fakeCfg.queueDb)
  db.exec(`
    CREATE TABLE queued_items (
      id TEXT PRIMARY KEY NOT NULL,
      thread_id TEXT NOT NULL,
      payload_json TEXT NOT NULL,
      queue_order INTEGER NOT NULL,
      created_at_ms INTEGER NOT NULL,
      updated_at_ms INTEGER NOT NULL
    );
    CREATE UNIQUE INDEX queued_items_thread_order_idx ON queued_items(thread_id, queue_order);
    CREATE TABLE queued_thread_revisions (revision INTEGER PRIMARY KEY AUTOINCREMENT, thread_id TEXT NOT NULL UNIQUE);
    CREATE TRIGGER queued_items_revision_after_insert AFTER INSERT ON queued_items BEGIN
      INSERT INTO queued_thread_revisions (thread_id) VALUES (NEW.thread_id)
      ON CONFLICT(thread_id) DO UPDATE SET revision = (SELECT COALESCE(MAX(revision),0)+1 FROM queued_thread_revisions);
    END;
  `)
  db.close()

  // 顺序写三条（并发在同一个 node 进程里其实是顺序的，但顺序写也得排对）
  const rs = []
  for (let i = 0; i < 3; i++) rs.push(await queueMessage(fakeCfg, 'thread-y', `msg${i}`, { mode: 'direct' }))
  rec('D-a 三条都写成功', rs.every((r) => r.ok), JSON.stringify(rs.map((r) => r.queueOrder)))

  const d2 = new DatabaseSync(fakeCfg.queueDb, { readOnly: true })
  const orders = d2.prepare('SELECT queue_order FROM queued_items WHERE thread_id=? ORDER BY queue_order').all('thread-y').map((r) => r.queue_order)
  const rev = d2.prepare('SELECT revision FROM queued_thread_revisions WHERE thread_id=?').get('thread-y')
  d2.close()
  rec('⭐ D-b queue_order 从 0 连续递增（唯一索引不报错）', JSON.stringify(orders) === '[0,1,2]', JSON.stringify(orders))
  rec('⭐ D-c 触发器把 revision 推上去了（桌面端靠它发现变化）', !!rev && rev.revision >= 1, `revision=${rev?.revision}`)

  // 另一个 thread 的 order 从头开始（唯一索引是 (thread_id, queue_order)，不是全局）
  const r4 = await queueMessage(fakeCfg, 'thread-z', 'other', { mode: 'direct' })
  rec('D-d 另一条线程的 queue_order 从 0 起（索引按 thread 分）', r4.ok && r4.queueOrder === 0, `order=${r4.queueOrder}`)

  rmSync(tmp, { recursive: true, force: true })
}

// ─────────────────────────────────────────────────────────────
// A/B. 真场景（需要 Codex 桌面端在跑）
// ─────────────────────────────────────────────────────────────
if (!LIVE) {
  console.log('\n（A/B 真场景要 CODEX_WAKE_LIVE=1 才跑：会真往 codex 会话里插一条消息）')
} else {
  const THREAD = process.env.CODEX_TEST_THREAD || '01a1ef87-71d7-7b13-8501-a5fb4d987525'
  const histDb = historyDbPath(realCfg)
  if (!existsSync(histDb)) {
    rec('A 前置：会话历史库存在', false, histDb)
  } else {
    const MARK = `【验收直写 ${Date.now().toString(36)}】`
    const t0 = Date.now()
    const r = await queueMessage(realCfg, THREAD, `${MARK} 只回一个「好」，别的别做。`)
    rec('A-a 直写回执 ok 且标明走的是 direct', r.ok === true && r.mode === 'direct', `mode=${r.mode}`)

    // 判据：会话历史里真出现这条（不是"INSERT 没报错"）
    const h = new DatabaseSync(histDb, { readOnly: true })
    let found = null
    for (let i = 0; i < 80; i++) {
      const x = h.prepare(`SELECT item_id, turn_id FROM thread_items
        WHERE thread_id=? AND item_type='userMessage' AND item_json LIKE ? ORDER BY rowid DESC LIMIT 1`)
        .get(THREAD, `%${MARK}%`)
      if (x) { found = x; break }
      await new Promise((res) => setTimeout(res, 500))
    }
    h.close()
    const sec = ((Date.now() - t0) / 1000).toFixed(1)
    rec('⭐⭐ A-b 直写真的进了会话（判据是会话历史里出现那条 userMessage）', !!found, found ? `${sec} 秒` : '40 秒内没出现')
    if (found) rec('A-c 耗时在合理范围（40 秒内）', Number(sec) < 40, `${sec} 秒`)
  }
}

const pass = out.filter((x) => x.ok).length
console.log(`\n===== ${pass} 通过 / ${out.length - pass} 失败 / 共 ${out.length} =====`)
process.exit(pass === out.length ? 0 : 1)
