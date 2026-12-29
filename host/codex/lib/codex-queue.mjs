/**
 * Codex 桌面端「叫醒空闲会话」的通道。
 *
 * ⚠️ 这条通道是怎么找出来的（2026-11-18 实测，不是读文档得来的）：
 *   1. 桌面版 ChatGPT.exe 里的 `codex app-server` 走的是 **stdio**，不监听任何端口
 *      （`netstat` 里找不到它，`--listen` 默认就是 `stdio://`）⇒ 外部进程没有 HTTP 口子可推。
 *   2. `codex queue --resume` 依赖本地 daemon，而本机 daemon 控制套接字不可用
 *      （`app-server daemon version` → `os error 10050`，套接字已死）⇒ **不能靠 --resume**。
 *   3. 但**不带 `--resume`** 的 `codex queue --thread <会话id> --message <文本>` **是通的**：
 *      实测 22:52:59 排入、22:53:01 桌面端就自己跑完了一轮（thread_turns 里
 *      `duration_ms: 2951`、`status: completed`，thread_items 里能看到那条 userMessage）。
 *      ⇒ 桌面端自己会消费队列，不需要 daemon 也不需要外部唤醒端口。
 *
 * 所以本模块只做三件事：跑 `codex queue`、确认它真进了会话、把结论如实回给办公室。
 */
import { execFile } from 'node:child_process'
import { existsSync } from 'node:fs'
import { createRequire } from 'node:module'
import { join } from 'node:path'
import { randomUUID } from 'node:crypto'

const require = createRequire(import.meta.url)

/** 只读打开 codex 的会话历史库；打不开就返回 null（不抛，叫醒链不能因为查证失败而中断） */
function openHistory(dbPath) {
  if (!dbPath || !existsSync(dbPath)) return null
  try {
    const { DatabaseSync } = require('node:sqlite')
    return new DatabaseSync(dbPath, { readOnly: true })
  } catch {
    return null
  }
}

/**
 * 在会话历史里找"某个 eventId 已经作为用户消息落进这个 thread"的证据。
 *
 * ⭐ 为什么拿 eventId 当抓手：我们把 eventId 原样写进了排队消息的正文，
 *    而 eventId 是办公室生成的一次性标识（`source:msgId`），不会跟历史撞车。
 *    ⇒ 在 `thread_items.item_json` 里搜到它，就等于"这条通知真的到会话里了"。
 *
 * @returns {{found:boolean, atMs:number, turnId:string, itemId:string}|null} null＝库打不开、查不了
 */
export function findDeliveredEvent(dbPath, threadId, eventId) {
  const db = openHistory(dbPath)
  if (!db) return null
  try {
    const like = `%${String(eventId).replace(/[%_]/g, (m) => '\\' + m)}%`
    const row = db.prepare(
      `SELECT item_id, turn_id, created_at_ms FROM thread_items
        WHERE thread_id = ? AND item_type = 'userMessage' AND item_json LIKE ? ESCAPE '\\'
        ORDER BY rowid DESC LIMIT 1`,
    ).get(threadId, like)
    if (!row) return { found: false, atMs: 0, turnId: '', itemId: '' }
    return { found: true, atMs: Number(row.created_at_ms) || 0, turnId: row.turn_id || '', itemId: row.item_id || '' }
  } catch {
    return null
  } finally {
    try { db.close() } catch { /* ignore */ }
  }
}

/**
 * 把一条通知排进指定 Codex 会话 —— **默认走官方 `codex queue` CLI**。
 *
 * 2026-12-30：彻底切换为官方原生 CLI（`codex queue --thread <threadId> --message <text>`），
 * 由 Codex 桌面端自动消费队列并在前端实时同步，不再依赖侵入式 `CODEX_CLI_PATH` 代理，
 * 也不再默认直写内部 `queue_1.sqlite` 表结构。
 *
 * @param {object} cfg 配置（见 codex-config.mjs）
 * @param {string} threadId 目标会话（＝控制面/房间绑定的 Codex thread id）
 * @param {string} text 正文。**调用方负责保证不含办公室消息正文**，只放寻址与读取指令。
 * @param {object} opts
 *   - `mode`: 'cli'（默认，官方 `codex queue` CLI）／'direct'（仅保留给历史单测）
 *   - `timeoutMs`: CLI 超时时间（默认 20000ms）
 * @returns {Promise<{ok:boolean, code?:string, error?:string, queueId?:string, stdout?:string, mode?:string}>}
 */
export function queueMessage(cfg, threadId, text, { timeoutMs = 20000, mode = 'cli' } = {}) {
  const tid = typeof threadId === 'string' ? threadId.trim() : ''
  if (!tid) return Promise.resolve({ ok: false, code: 'no-thread', error: '没有目标会话 id' })

  if (mode === 'direct') return Promise.resolve(queueDirect(cfg, tid, text))
  return queueViaCli(cfg, tid, text, { timeoutMs })
}

/**
 * 直写 Codex 的队列库。
 *
 * ⚠️ 三个必须照抄的细节（都是实测撞出来的，不是猜的）：
 *  ① `queue_order` 按**同一个 thread** 取 max+1，不是全局 —— 唯一索引是 `(thread_id, queue_order)`
 *  ② `payload_json` 的壳是 `{"UserInput":{content:[{type:"text",text,text_elements:[]}],client_id}}`
 *  ③ revision **不用手动碰** —— 库里有三个 AFTER INSERT/UPDATE/DELETE 触发器会自动推
 */
function queueDirect(cfg, threadId, text) {
  const dbPath = queueDbPath(cfg)
  if (!dbPath || !existsSync(dbPath)) {
    return { ok: false, code: 'no-queue-db', error: `找不到 Codex 队列库：${dbPath}` }
  }
  let db = null
  try {
    const { DatabaseSync } = require('node:sqlite')
    db = new DatabaseSync(dbPath)
    // ⚠️⚠️ **必须设 busy_timeout**（2026-11-19 跨进程并发测试撞出来的真 bug）。
    //
    //    SQLite 的默认 busy_timeout 是 **0** —— 意思是"别人占着写锁就立刻失败"，
    //    报 `database is locked`，不重试。而 Codex 桌面端自己也在写这个库
    //    （消费队列时会 DELETE 掉已读的条目）⇒ 我们和它在同一个库上抢锁是常态。
    //
    //    实测（tools/test-codex-queue-concurrent.mjs，四个进程各写 12 条）：
    //    不设时 **29/48 条直接失败**，全是 `database is locked`；
    //    设了 5 秒之后一条不少（且 order 仍是 0..47 无空洞）。
    //
    //    5 秒是个折中：写一条只要毫秒级，等 5 秒还没轮到说明对面卡住了，
    //    那时候报失败是对的（唤醒链路不该无限等）。
    db.exec('PRAGMA busy_timeout = 5000')
    const now = Date.now()
    const id = randomUUID()
    const payload = JSON.stringify({
      UserInput: {
        content: [{ type: 'text', text: String(text || ''), text_elements: [] }],
        client_id: randomUUID(),
      },
    })
    // ⚠️ 读 max(order) 和 INSERT 必须在**同一个事务**里，
    //    否则两个并发的唤醒会拿到同一个 queue_order ⇒ 唯一索引直接抛（那是"偶发失败"，最难查）。
    db.exec('BEGIN IMMEDIATE')
    try {
      const order = db.prepare(
        'SELECT COALESCE(MAX(queue_order), -1) + 1 AS o FROM queued_items WHERE thread_id = ?',
      ).get(threadId).o
      db.prepare(`INSERT INTO queued_items (id, thread_id, payload_json, queue_order, created_at_ms, updated_at_ms)
        VALUES (?,?,?,?,?,?)`).run(id, threadId, payload, order, now, now)
      db.exec('COMMIT')
      return { ok: true, queueId: id, mode: 'direct', queueOrder: order }
    } catch (e) {
      try { db.exec('ROLLBACK') } catch { /* ignore */ }
      throw e
    }
  } catch (e) {
    const msg = String((e && e.message) || e)
    // ⚠️ 三种错必须分开报，因为**该做什么完全不同**：
    //    · no such table/column  ⇒ 库格式变了（Codex 升级了），要人去看，重试没有
    //    · UNIQUE constraint      ⇒ 并发撞了 queue_order，**重试可能就好了**
    //    · database is locked     ⇒ 对面占着写锁超时了，重试也好
    //    第一版把 `constraint failed` 也塞进 schema-changed，等于把"重试就行"
    //    报成了"格式坏了、去修"—— 那种误报比不报更耽误事（2026-11-19 反向验证时发现）。
    const shapeBroken = /no such table|no such column/i.test(msg)
    const busy = /database is locked|database table is locked/i.test(msg)
    return {
      ok: false,
      code: shapeBroken ? 'queue-schema-changed' : (busy ? 'queue-busy' : 'queue-write-failed'),
      error: msg.slice(0, 400),
      // ⭐ 告诉调用方"要不要重试"：只有格式变了是重试也没用的
      retryable: !shapeBroken,
    }
  } finally {
    try { db?.close() } catch { /* ignore */ }
  }
}

/** 官方 CLI：调用 `codex queue --thread <tid> --message <text>`（绝不继承旧代理 CODEX_CLI_PATH） */
function queueViaCli(cfg, threadId, text, { timeoutMs = 20000 } = {}) {
  const tid = threadId
  const exe = cfg.codexExe
  if (!exe || !existsSync(exe)) {
    return Promise.resolve({ ok: false, code: 'no-exe', error: `找不到 codex CLI 可执行文件：${exe}` })
  }

  const cliArgs = Array.isArray(cfg.codexCliPrefixArgs)
    ? [...cfg.codexCliPrefixArgs, 'queue', '--thread', tid, '--message', String(text || '')]
    : ['queue', '--thread', tid, '--message', String(text || '')]
  const childEnv = { ...process.env, ...(cfg.codexHome ? { CODEX_HOME: cfg.codexHome } : {}) }
  delete childEnv.CODEX_CLI_PATH

  // ⚠️ execFile 而不是拼命令行：正文里有中文、引号、方括号，走 shell 会被解析坏
  return new Promise((resolve) => {
    execFile(exe, cliArgs, {
      env: childEnv,
      cwd: cfg.codexHome || process.cwd(),
      timeout: timeoutMs,
      windowsHide: true,
      maxBuffer: 1024 * 1024,
    }, (err, stdout, stderr) => {
      const out = String(stdout || '')
      const errOut = String(stderr || '')
      if (err) {
        resolve({ ok: false, code: 'exec-failed', stdout: out.slice(0, 800), error: (errOut || err.message || String(err)).slice(0, 800) })
        return
      }
      // 成功时回一行：`Queued message <queueId> for thread <threadId>.`
      const m = /Queued message\s+([A-Za-z0-9_-]+)\s+for thread\s+([A-Za-z0-9_-]+)/i.exec(out)
      if (!m) {
        resolve({ ok: false, code: 'unexpected-output', stdout: out.slice(0, 800), error: `codex queue 的输出认不出来：${out.slice(0, 200)}` })
        return
      }
      if (m[2] !== tid) {
        resolve({ ok: false, code: 'thread-mismatch', stdout: out.slice(0, 800), error: `排队回执的会话与目标不一致（${m[2]} !== ${tid}）` })
        return
      }
      resolve({ ok: true, queueId: m[1], stdout: out.slice(0, 400), mode: 'cli' })
    })
  })
}

/** 造排队消息的正文：**只有寻址信息**，正文让会话自己去统一 MCP 读 */
export function buildNudgeMessage(threadId, item) {
  const eventId = (item && (item.eventId || item.id)) || '-'
  return [
    '[Unified Console 4.0 办公室] 有定向到你的消息，请立刻处理：',
    '调用 office_call(tool="read_messages") 读取正文。',
    `eventId=${eventId}`,
    `msgId=${(item && item.msgId) || '-'}`,
    `seq=${(item && item.seq != null) ? item.seq : '-'}`,
    `threadId=${threadId}`,
  ].join(' ')
}

/** 历史库路径（默认 CODEX_HOME 下的 thread_history_1.sqlite） */
export function historyDbPath(cfg) {
  if (cfg.historyDb) return cfg.historyDb
  if (!cfg.codexHome) return ''
  return join(cfg.codexHome, 'thread_history_1.sqlite')
}

/**
 * 队列库路径（默认 CODEX_HOME 下的 queue_1.sqlite）。
 *
 * ⚠️ 是 `queue_1.sqlite` 不是 `thread_history_1.sqlite` —— 两个库。
 *    队列（待消费的消息）在 queue_1，会话内容（已发生的事）在 thread_history_1。
 */
export function queueDbPath(cfg) {
  if (cfg.queueDb) return cfg.queueDb
  if (!cfg.codexHome) return ''
  return join(cfg.codexHome, 'queue_1.sqlite')
}
