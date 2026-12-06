// 记忆库 3.0 常驻服务：HTTP 入口
// 只绑 127.0.0.1；不对外。插件、GUI、以后 Unity 都接这几条接口。
import http from 'node:http'
import { statSync, existsSync, writeFileSync, mkdirSync, readFileSync, unlinkSync } from 'node:fs'
import { open, stats, logEvent, logEventAs, setWho, close } from './lib/db.mjs'
import { openHandover, closeHandover } from './lib/handoverdb.mjs'
import { init, status } from './lib/embed.mjs'
import { searchHybrid, searchVector, invalidateCache } from './lib/recall.mjs'
import { parseDateIntent } from './lib/dateintent.mjs'
import { invalidateBM25 } from './lib/hybrid.mjs'
import { renderMemoryBlock } from './lib/render.mjs'
import { dbPath as defaultDbPath, handoverDbPath, PATHS, dataDir, exportsDir, resolveAuthor } from './lib/paths.mjs'
import { saveItem, getItem, listCategories, listByCategory, findByTitle, editItem, listStale, cardItem, STALE_DAYS, removeItem, consolidateItems } from './lib/items.mjs'
import { buildCatalog, buildHandoverCatalog, exportAll, describeCategory, clearDir } from './lib/exports.mjs'
import { syncDomain, DOMAINS } from './lib/domain.mjs'
import { removeAttachment, listAttachments, gcAttachments } from './lib/attachments.mjs'
import { backfillVectors, vectorCoverage } from './lib/backfill.mjs'
import { ensureAudit, auditFor, auditRecent, auditStats } from './lib/audit.mjs'
import { remember, classifyDomain } from './lib/remember.mjs'
import { ls as treeLs, resolvePath } from './lib/tree.mjs'
import { writeTo, writeSpec } from './lib/write.mjs'
import { dbForDomain, findByIdEitherDb, findByTitleEitherDb, ensureHandoverIdFloor } from './lib/whichdb.mjs'
import { searchMulti } from './lib/multi.mjs'
// 竞争档专用读写搜（2026-11-02 用户定，设计正本在 lib/pool.mjs 文件头）
import { poolWrite, poolSearch, poolStats } from './lib/pool.mjs'
// Marvis 任务队列（2026-11-03 用户定：后端写 inbox、注入里出纸条、我定期验收）
import { packQueued, queueStatus, readResult, MARVIS_ROOT } from './lib/marvis.mjs'
import { heatRanking, heatStats, forgettingCurve } from './lib/heat.mjs'
// ⚠️ 已废弃（2026-11-19 标记）：这四个函数只服务下面 `/emotion`、`/emotion/appraise`、
//    `/emotion/goals` 三个 v1 路由，而 4.0 里**没有任何调用方**（插件／MCP／宿主全走 `/emotion2/*`）。
//    **没删**：用户 2026-11-19 定「代码太多了别乱删，万一有别处用到」。别按它新增功能，要新写走 v2。
import { appraise, emotionState, setGoal, listGoals } from './lib/emotion.mjs'
import { recordToolCall, listToolCalls, toolCallStats, pruneToolCalls } from './lib/toolcalls.mjs'
import { analyzeLessons, listLessons, reviewLesson, linkLessonItem } from './lib/lessons.mjs'
import { runCheckup } from './lib/checkup.mjs'
import { remindText, dueList, touch, RULES } from './lib/remind.mjs'
import { renderSnapshot, snapshotUsage } from './lib/protocol/snapshot.mjs'
import { selectInjections, DEFAULT_INJECT_CHARS } from './lib/protocol/inject.mjs'
import * as uptime from './lib/protocol/uptime.mjs'
import * as lifecycle from './lib/protocol/lifecycle.mjs'
import { injectVersion, decide as injectDecide } from './lib/injectmeta.mjs'
import * as buckets from './lib/buckets.mjs'
import { DEFAULT_AGENT, listAgents, resolveAgent, agentDbPath, agentDbExists } from './lib/agents.mjs'
// 身份正本（2026-11-17 gpt 第四轮第 3 条）：开户是**写**入口，必须自己判一次
// "这个头算不算得出来一个合法 id"。⚠️ 不能用 `lib/agents.mjs` 那个同名函数 ——
// 它对空值回落到 `DEFAULT_AGENT`（`unclaimed`），那是给"读"兜底用的语义；
// 写入口要的恰恰是"空就是空，不许替我编一个"。
import { normalizeAgentId, isValidAgentId } from '../../../shared/identity.mjs'
import { ensureLinks, expandOneHop, neighborMeta, linkStats, addLink } from './lib/links.mjs'
import * as nightly from './lib/nightly.mjs'
// ⭐ 4.0：后台维护任务表（消化／做梦）。静态导入而不是按需 import ——
//    调度那个 tick 里要用它，而 tick 是个普通函数，塞 await import 进去会让它变 async。
import * as tasks from './lib/protocol/tasks.mjs'
// ⭐ 2026-11-19：做梦的落地出口（B2）＋ 回升窗口。
//    在此之前做梦任务"结果没有任何消费者"——submit 只存 result，库里条目一个字节没变。
import * as revive from './lib/protocol/revive.mjs'
import { applyDreamResult, VERDICTS as DREAM_VERDICTS } from './lib/protocol/dream.mjs'
// 2026-11-04：记忆库 → GitHub 私库自动同步（后端自己推，不靠人管）
import { startCloudSync, pushOnce as cloudsyncPush, cloudsyncStatus, CLOUDSYNC_DEFAULT_H, syncHoursFromEnv } from './lib/cloudsync.mjs'
import { limitsFromEnv, estimateRecallChars, packByBudget } from './lib/protocol/budget.mjs'
import { createRegistry } from './lib/protocol/retrieval.mjs'
import { visibilitySql, isVisible } from './lib/protocol/visibility.mjs'
import { join, resolve } from 'node:path'

const HOST = process.env.MEM3_HOST || '127.0.0.1'
// ⚠️ 19390 被 DSH 主进程（DeepSeek Harness.exe）自己占着，别用。19391 实测空闲。
const PORT = Number(process.env.MEM3_PORT || 19391)
const DB_PATH = process.env.MEM3_DB || defaultDbPath()   // 默认由包内 paths.mjs 决定

let db = null
// ⭐ 2026-11-02：交接库（handover.db）—— 与主库物理分开的第二个连接。
//    只用它写/读交接，绝不拿它做记忆检索（那是主库的事）。
let handoverDb = null
const startedAt = Date.now()

/**
 * 允许的跨源来源。
 *
 * ⚠️⚠️ 2026-12-05 改（修复方案第 5 块）：
 *    原来这里无条件回 `Access-Control-Allow-Origin: *` —— 那是"默认宽放"：
 *    任意网页都能从浏览器里读到本机记忆库的响应体（读全部记忆、交接、偏好）。
 *
 *    现在跟办公室那侧（`backend/office/http-api.js:132-141`）一个口径：
 *      · 不带 Origin（`undefined`）—— 非浏览器客户端（桌面端、统一 MCP、宿主插件
 *        都用 node/HttpClient，本来就不发 Origin）。这是绝大多数调用方。
 *      · `'null'` —— `file://` 页面。⚠️ 注意 `'null'` 这个串**网页伪造不了**：
 *        它只在"来源是 file:// 或沙箱 iframe"时由浏览器自己设置。
 *      · 本服务自己发出的页面（`selfOrigin`）。
 *    其它来源一律 403，且**不回** CORS 头 ⇒ 浏览器拿不到响应体。
 *
 *    ⚠️ 这不是身份认证。真正的分口身份校验是另一件事（`x-mem3-agent` 只认自己、
 *       跨 agent 要 `x-console-internal`）。来源判断只负责"哪些网页能读到"。
 */
function originAllowed(origin, req) {
  if (origin === undefined) return true            // 非浏览器客户端：不发 Origin
  if (origin === 'null') return true               // file:// 页面
  // 本服务自己发的页面（浏览器从 127.0.0.1:<port> 打开的）
  try {
    const host = String(req.headers.host || '')
    if (host && origin === `http://${host}`) return true
    if (host && origin === `https://${host}`) return true
  } catch { /* 头读不到就当不允许 */ }
  return false
}

function send(res, code, obj, extra = {}) {
  const body = Buffer.from(JSON.stringify(obj), 'utf8')
  const headers = {
    'Content-Type': 'application/json; charset=utf-8',
    'Content-Length': body.length,
    // ⚠️ 只在来源合法时回 CORS 头。`res.__cors` 由请求入口设置（见 originAllowed 调用处）。
    ...(res.__cors ? {
      'Access-Control-Allow-Origin': res.__cors,
      'Access-Control-Allow-Headers': 'Content-Type, x-mem3-agent, x-mem3-who, x-console-internal',
      'Access-Control-Allow-Methods': 'GET,POST,OPTIONS',
    } : {}),
    ...extra,
  }
  res.writeHead(code, headers)
  res.end(body)
}

function readBody(req, limit = 1024 * 512) {
  return new Promise((resolve, reject) => {
    let n = 0
    const chunks = []
    req.on('data', c => {
      n += c.length
      if (n > limit) { reject(new Error('body too large')); req.destroy(); return }
      chunks.push(c)
    })
    req.on('end', () => {
      if (!chunks.length) return resolve({})
      try { resolve(JSON.parse(Buffer.concat(chunks).toString('utf8'))) }
      catch { reject(new Error('invalid JSON')) }
    })
    req.on('error', reject)
  })
}

const server = http.createServer(async (req, res) => {
  const url = new URL(req.url || '/', `http://${req.headers.host || 'localhost'}`)
  const path = url.pathname

  // ⚠️⚠️ 2026-12-05 加（修复方案第 5 块）：**来源收口放在最前面**，先于任何业务处理。
  //    原来这里没有 origin 判断、响应头无条件 `*` ⇒ 任意网页都能从浏览器读到本机记忆库。
  //    现在：来源不合法就 403 且**不回** CORS 头（浏览器拿不到响应体）；
  //    合法的（本机客户端不带 Origin / file:// 的 'null' / 本服务自己的页面）
  //    记到 `res.__cors`，由 send() 决定要不要回 CORS 头。
  //    ⚠️ 这不是身份认证，只是"哪些网页能读到"。身份仍看 x-mem3-agent / x-console-internal。
  const origin = req.headers.origin
  if (!originAllowed(origin, req)) {
    return send(res, 403, {
      ok: false,
      error: '跨源请求被拒：只接受本机接入端（不带 Origin）、file:// 页面与本服务自己发的页面',
    })
  }
  // 来源合法 ⇒ 记下该回哪个 CORS 值（不带 Origin 的请求不回 CORS 头，所以只看有 Origin 的两档）
  if (origin === 'null') res.__cors = 'null'
  else if (origin !== undefined) res.__cors = origin

  // ⭐ 2026-11-02：谁在调（默认 agent；只有 CLI 会主动带 x-mem3-who: user）
  setWho(String(req.headers['x-mem3-who'] || '').toLowerCase() === 'user' ? 'user' : 'agent')

  if (req.method === 'OPTIONS') return send(res, 204, {})

  try {
    // ---- 健康检查 ----
    if (path === '/health') {
      return send(res, 200, {
        ok: true, service: 'memory3', version: '0.1.0',
        model: status(), uptimeMs: Date.now() - startedAt,
        db: DB_PATH, root: PATHS.root,
        // ⭐⭐ 4.0（2026-11-17）：自报**这套实例的数据根**。
        //
        // ⚠️ 为什么非要它（真实宿主联调前发现的真缺口）：
        //    3.0 运行版（`<MEM3_HOME>\`）和 4.0 后端是**同一份后端代码**，
        //    `/health` 里都自报 `service: "memory3"` ⇒ 托管光比 service 就把
        //    **3.0 的真库当成自己的记忆库认领**（生产配置一启动就落在真库上跑）。
        //    物理上分得开的只有"数据根在哪"，所以让它自己报出来。
        dataRoot: dataDir(),
        // ⭐ 4.0：自报进程号。托管进程手上拿到的 pid 是**监护壳**的 pid，
        //    跟后端自己的 pid 不是一回事 —— 前端要显示"哪个进程在服务"、
        //    或运维要杀真后端时，拿壳的 pid 会打错靶（2026-11-17 实测确认过）。
        //    让后端自己说，比谁去猜都准。
        pid: process.pid,
      })
    }

    // ---- 统计 ----
    if (path === '/stats') {
      const s = stats(db)
      let dbSizeMB = 0
      try { if (existsSync(DB_PATH)) dbSizeMB = +(statSync(DB_PATH).size / 1048576).toFixed(1) } catch {}
      return send(res, 200, { ...s, dbSizeMB, model: status() })
    }

    // ---- 双轨双层：快照 / 预算 / 检索器 ----
    // ⭐ 这一段是从 dsh-memento 与 dsh-codemode 的源码里吸收的做法，做成独立模块
    //    · /snapshot  冻结快照（会话启动时注入一次，之后不重渲染 ⇒ 前缀缓存稳定）
    //    · /budget    每轨每层的字符预算（写满报错，绝不静默截断）
    //    · /retrievers 检索器清单（可插拔 + 优雅降级）
    // ---- 会话注入：给定工作区+agentPreset，算出这一次该注入什么 ----
    // ⭐ 用户 2026-10-31 定：「这种比较固定的东西就是会话开始的时候注入给你」
    //    ⇒ 按会话算一次、之后冻结（不按轮变，保前缀缓存）。
    //    这个接口就是插件唯一要调的那个：传会话键 -> 拿回一段文本 -> 缓存住。
    if (path === '/inject') {
      const body = req.method === 'POST' ? await readBody(req) : {}
      const ws = body.ws || url.searchParams.get('ws') || ''
      const ag = body.agent || url.searchParams.get('agent') || ''
      // ⭐⭐ 4.0（2026-11-18 实撞后补）：**注入读谁的永久层**——这里原来根本没定义身份。
      //
      // ⚠️ 修的什么：`extraSections` 里两处 `renderInject` 都没传 agentId，
      //    于是**不管谁在注入，读到的都是默认 agent（unclaimed）那份空人设卡**。
      //    agent 分库做了三周，注入这条路一直没接上，而且不报错（空文本是合法结果）。
      //    ⇒ 身份从请求头 `x-mem3-agent` 取（插件代报的宿主身份，AI 改不了）；
      //      `?agentId=` 是管理端给界面看别人的，要内部凭条（跟 /bucket 那条同源）。
      //
      // ⚠️ 为什么不用上面的 `ag`：`ag` 是宿主 agentPreset 名，可能为空、也可能是
      //    `looper` 那种别名，跟永久层库文件名不是一回事（`/bucket` 那段注释里写过）。
      const qsInject = String(url.searchParams.get('agentId') || '').trim()
      const hdrRaw = String(req.headers['x-mem3-agent'] || '').trim()
      const hdrId = (() => {
        const me = normalizeAgentId(hdrRaw)
        return (hdrRaw && isValidAgentId(me)) ? me : ''
      })()
      let injectAgentId = ''
      if (qsInject) {
        const tok = String(req.headers['x-console-internal'] || '')
        const expectTok = String(process.env.CONSOLE_INTERNAL_TOKEN || '')
        if (!expectTok || tok !== expectTok) {
          return send(res, 403, {
            ok: false, code: 'internal-token-required',
            error: '点名注入别人的永久层需要内部凭条（x-console-internal）',
          })
        }
        injectAgentId = normalizeAgentId(qsInject)
        if (!isValidAgentId(injectAgentId)) {
          return send(res, 400, { ok: false, code: 'invalid-agent-id', error: `?agentId= 算不出合法 id：${JSON.stringify(qsInject)}` })
        }
      } else {
        injectAgentId = hdrId || DEFAULT_AGENT
      }
      // ⭐ 4.0（2026-11-18）：预算**按 agent 取**，默认 8000、可自定义。
      //
      // ⚠️ 优先级：显式传上来的 `budget` ＞ 这个 agent 自己设的 ＞ 默认 8000。
      //    显式传仍然放最前 —— 它是"这一次算，别记下来"的一次性覆盖（测试/试算就靠它）。
      //
      // ⚠️ 预算的主人跟人设卡的主人必须**是同一个**（injectAgentId）。
      //    原来预算用 `ag`（宿主 agentPreset 名）、人设卡走默认 agent —— 一套接口里两个"我"，
      //    结果就是"限额算在一个不存在的人头上、人设卡读到另一个人的空文件"。
      //
      // ⚠️ `?agent=` 仍然认，但**只当预算的显式指定**（`GET /inject?agent=x&budget=…` 是试算口），
      //    它不参与身份判定 —— 否则又是一个"参数无条件赢"的越权口。
      //    `?agentId=` 才是身份那条（要凭条，见上）。
      const budgetOwner = hdrId || ag || DEFAULT_AGENT
      const explicitBudget = Number(body.budget || url.searchParams.get('budget') || 0) || 0
      let budgetInfo = null
      let budgetChars
      if (explicitBudget > 0) {
        budgetChars = explicitBudget
        budgetInfo = { chars: explicitBudget, source: 'request', defaultChars: buckets.DEFAULT_AGENT_BUDGET, agentId: budgetOwner }
      } else {
        const b = buckets.getInjectBudget(budgetOwner)
        budgetChars = b.chars
        budgetInfo = { ...b, agentId: budgetOwner }
      }
      // ⭐ 2026-11-01：带回执的注入。插件每轮把「上次拿到的版本」和「上下文大小」带上来，
      //    后端只回答两件事：要不要重注、为什么。判断全在后端，插件不做决定。
      //
      // ⚠️⚠️ 4.0（2026-11-18 生产串注修复）：**版本指纹必须按身份算**。
      //    原来 `injectVersion(db)` 只哈希主库常驻项 ⇒
      //      ① 我改了私有永久层（red line），别人的 `since` 对得上 ⇒ 不重注 ⇒ 别人继续用旧内容；
      //      ② 反过来，我改一条，所有人的版本号一起变 ⇒ 别人的会话被无谓地重注、前缀缓存白废。
      //    两种都不报错，只是"看起来偶尔不对"。
      //    ⇒ 指纹要把「这次身份能看见的东西」都算进去：主库可见常驻项 ＋ 私有桶 ＋ 共享 user 条目。
      const since = body.since || url.searchParams.get('since') || ''
      const ctxTokens = Number(body.ctxTokens || url.searchParams.get('ctxTokens') || 0)
      const prevCtxTokens = Number(body.prevCtxTokens || url.searchParams.get('prevCtxTokens') || 0)
      const version = injectVersion(db, { agentId: injectAgentId })
      const verdict = injectDecide({ since, version, ctxTokens, prevCtxTokens })
      if (!verdict.needInject) {
        return send(res, 200, { ok: true, ...verdict, chars: 0, tip: '内容没变、上下文也没缩水 —— 不要重注，保持前缀缓存' })
      }
      // 2026-11-01 第 2 步：补三档需要的字段（pinned / inject_kind / importance / heat.stability）
      //
      // ⚠️ 4.0（2026-11-18）：多选一列 `author_id AS authorKey` —— 空 agent_key 的语义
      //    要靠它才判得出来（见 `protocol/inject.mjs` 的 `visibleToAgent`）。
      const rows = db.prepare(`
        SELECT i.id, i.title, i.summary, i.track, i.scope, i.workspace_key AS workspaceKey,
               i.agent_key AS agentKey, COALESCE(i.author_id,'') AS authorKey,
               i.verified_at AS verifiedAt, i.indexed_at AS indexedAt,
               i.read_count AS readCount, i.category, i.pinned,
               i.inject_kind AS injectKind, i.importance,
               COALESCE(h.stability, 0) AS stability, h.last_review AS lastReview
        FROM items i LEFT JOIN heat h ON h.item_id = i.id
        WHERE i.status != 'archived' AND COALESCE(i.domain,'memory') = 'memory'
      `).all()
      const r = selectInjections(rows, { workspaceKey: ws, agentKey: ag, agentId: injectAgentId }, {
        budgetChars,
        // 永久层 = 主库人设卡 ＋ agent 库（关于我）＋ user 库（关于用户）
        //
        // ⚠️⚠️ 4.0（2026-11-18 实撞后补）：**这里原来一个 agentId 都没传** ——
        //    两处 `renderInject` 都走默认 agent，于是不管谁在注入，读到的都是
        //    `unclaimed` 那份空人设卡。agent 分库（3.1）做了三周，**注入这条路一直没接上**：
        //    表现是"人设卡明明写着红线，注入里却没有"，而且不报错（空文本是合法结果）。
        //    ⇒ 这里的 `ag` 是宿主 agentPreset 名，不是一个可靠的身份（可能为空、也可能是 looper 那种别名），
        //      所以身份另外从请求头取：x-mem3-agent（插件代报）；`?agentId=` 走管理端那条（下面判）。
        //
        // ⚠️ 4.0（2026-11-18 第二次修，生产串注）：`user` 桶也要带身份 ——
        //    「关于用户」不是一个对所有 agent 都成立的常量集合。逐条核过才知道哪些该共享，
        //    在那之前存量一律只给桶主人，新身份只读到**显式标了 shared** 的那些。
        extraSections: [
          { key: 'agent', text: buckets.renderInject('agent', { agentId: injectAgentId }).text },
          { key: 'user', text: buckets.renderInject('user', { agentId: injectAgentId }).text },
        ],
      })
      if (process.env.MEM3_DEBUG_INJECT === '1') {
        console.log(`[memory3] /inject：agentId=${injectAgentId}（头 ${JSON.stringify(hdrRaw)}，?agentId=${JSON.stringify(qsInject)}) 永久层 ${buckets.renderInject('agent', { agentId: injectAgentId }).chars} 字符`)
      }
      // 2026-11-01：每轮注入的条目 ＝ 真正「经常出现」的东西，记一次「看一眼」(depth=1，
      // 只补八成缺口、不补满)。这样常驻条目靠注入自然续命，用不上的才会自己淡出。
      recordSightings(r.chose, 1)
      return send(res, 200, {
        ok: true,
        needInject: true,
        ...verdict,
        workspaceKey: ws, agentKey: ag,
        chars: r.chars, budget: r.budget,
        // ⭐ 4.0：这个预算**是谁的、从哪来的**（前端要显示"已用/预算"，得知道分母是哪来的）
        budgetInfo,
        // 2026-11-01 第 2 步验收要的三个数（永久档已用／竞争档已用／剩余额度）
        permanentChars: r.permanentChars,
        competingChars: r.competingChars,
        remaining: r.remaining,
        over: r.over,
        text: r.text,
        groups: r.groups,
        chose: r.chose,
        omitted: r.omitted,
        note: r.note,
        tip: '这是"会话开头"的注入内容；会话内不要重算（会破坏前缀缓存）',
      })
    }

    // ---- 冻结快照（旧接口：全量渲染，仅调试用）----
    if (path === '/snapshot') {
      const ws = url.searchParams.get('ws') || (process.env.DSH_DATA_HOME || 'dsh-data').replace(/\\/g, '/')
      const ag = url.searchParams.get('agent') || ''
      const rows = db.prepare(`
        SELECT id, title, summary, track, scope, workspace_key AS workspaceKey, agent_key AS agentKey,
               verified_at AS verifiedAt, indexed_at AS indexedAt
        FROM items WHERE status != 'archived'
      `).all()
      const text = renderSnapshot(rows, { workspaceKey: ws, agentKey: ag })
      return send(res, 200, {
        ok: true, workspaceKey: ws, agentKey: ag,
        chars: text.length,
        text,
        usage: snapshotUsage(rows, { workspaceKey: ws, agentKey: ag }),
        note: '这是"会话启动时"的快照；会话内变更不刷新（保前缀缓存稳定）',
      })
    }

    // ---- 2026-11-04：云同步状态 / 手动触发 ----
    // 自动推由 startCloudSync() 的定时器干；这两个口只是给「想看一眼」和「现在就想推」用的。
    if (path === '/cloudsync/status') {
      return send(res, 200, { ok: true, ...cloudsyncStatus(), everyH: CLOUDSYNC_DEFAULT_H })
    }
    if (path === '/cloudsync/push') {
      const r = cloudsyncPush({ force: url.searchParams.get('force') === '1' })
      return send(res, r.ok ? 200 : 500, r)
    }

    // ---- 2026-11-01 第 6 步补：时间查询 /timeline（6.2 辅助三路之一）----
    // 「十月做过什么」「上周那批改动」——按**时间**取，不靠关键词也不靠语义。
    // from/to 接受 YYYY-MM-DD 或毫秒时间戳；不给就默认最近 30 天。
    if (path === '/timeline') {
      const parse = (s, fallback, endOfDay = false) => {
        if (!s) return fallback
        if (/^\d+$/.test(s)) return Number(s)
        const d = new Date(s + (endOfDay ? 'T23:59:59.999' : 'T00:00:00.000'))
        return Number.isFinite(d.getTime()) ? d.getTime() : fallback
      }
      const now = Date.now()
      const from = parse(url.searchParams.get('from'), now - 30 * 86400000, false)
      const to = parse(url.searchParams.get('to'), now, true)
      const limit = Math.min(Number(url.searchParams.get('limit') || 50), 500)
      const domain = url.searchParams.get('domain') || 'memory'
      const cat = url.searchParams.get('category') || ''
      // ⚠️ 2026-11-02 分库：时间线也要按域选库，否则 domain=handover 永远空
      const tdb = dbForDomain({ db, handoverDb }, domain).db

      // ⚠️ 用 indexed_at（毫秒数字）。**不能用 mtime** —— 实测 mtime 存的是 "2026-10-26" 这种字符串日期，
      //    拿它跟毫秒数比永远为假，会静默返回 0 条（2026-11-01 踩到）。
      const rows = tdb.prepare(`
        SELECT i.id, i.title, i.category, COALESCE(i.summary_head,'') AS head,
               i.indexed_at AS ts, i.importance, i.tier, c.seq AS categorySeq
        FROM items i LEFT JOIN categories c ON c.name = i.category
        WHERE i.status != 'archived'
          AND COALESCE(i.domain,'memory') = ?
          ${cat ? 'AND i.category = ?' : ''}
          AND i.indexed_at >= ?
          AND i.indexed_at <= ?
        ORDER BY i.indexed_at DESC
        LIMIT ?
      `).all(...(cat ? [domain, cat, from, to, limit] : [domain, from, to, limit]))

      const fmt = (ts) => {
        const d = new Date(Number(ts))
        const p = (x) => String(x).padStart(2, '0')
        return `${d.getFullYear()}-${p(d.getMonth() + 1)}-${p(d.getDate())} ${p(d.getHours())}:${p(d.getMinutes())}`
      }
      // 按天聚合，方便一眼看"哪天做了什么"
      const byDay = {}
      for (const r of rows) {
        const day = fmt(r.ts).slice(0, 10)
        byDay[day] = (byDay[day] || 0) + 1
      }
      return send(res, 200, {
        ok: true,
        range: { from: fmt(from), to: fmt(to), fromMs: from, toMs: to },
        domain, category: cat || '(全部)',
        count: rows.length, byDay,
        items: rows.map(r => ({ ...r, time: fmt(r.ts) })),
        note: '按 indexed_at 取（入库时刻，毫秒）；mtime 字段是字符串日期、精度只到天，不参与筛选',
      })
    }

    // ---- 2026-11-01 第 7 步：夜间整理（手动触发 / 查看该不该跑）----
    if (path === '/nightly') {
      const u = uptime.uptime(db)
      const gate = nightly.shouldRun(db, { uptimeMs: u })
      if (url.searchParams.get('run') === '1') {
        const dry = url.searchParams.get('dry') === '1'
        const force = url.searchParams.get('force') === '1'
        const r = nightly.runOnce(db, { uptimeMs: u, dry, force })
        return send(res, 200, { ok: true, gate, ...r })
      }
      const snap = nightly.healthSnapshot(db, { uptimeMs: u })
      let lastJobs = []
      try { lastJobs = db.prepare("SELECT id, status, started_at, finished_at, note FROM jobs WHERE name='nightly' ORDER BY id DESC LIMIT 5").all() } catch {}
      return send(res, 200, {
        ok: true, gate, snapshot: snap, recentJobs: lastJobs, linkStats: linkStats(db),
        howto: '加 ?run=1 手动跑一次；?run=1&dry=1 只算不改',
        note: '触发是「事件＋下限」：≥20 条新条目或距上次 ≥7 天；首次只设边界、不处理存量',
      })
    }

    // ---- 2026-11-01 第 5 步：提炼流程的「挑料」环节 ----
    // 提炼 = 从多条具象里抽出抽象规律（7.5）。这是第一步：**挑出该提炼的簇**。
    // 判据：同一类目下、非永久档、非归档的条目 ≥3 条才算一簇（少于 3 条没什么可抽的）。
    // 出口：裸数据给人看；?brief=1 给会话首轮条子用的一行字。
    if (path === '/pending') {
      const minCluster = Number(url.searchParams.get('min') || 3)
      const maxClusters = Number(url.searchParams.get('limit') || 10)
      const onlyCat = url.searchParams.get('category') || ''
      const rows = db.prepare(`
        SELECT i.id, i.category, i.title, COALESCE(i.summary_head,'') AS head,
               i.importance, i.tier, i.inject_kind AS kind
        FROM items i
        WHERE i.status != 'archived'
          AND i.inject_kind != 'always'
          AND COALESCE(i.domain,'memory') = 'memory'
          ${onlyCat ? "AND i.category = ?" : ""}
        ORDER BY i.category, i.id
      `).all(...(onlyCat ? [onlyCat] : []))

      // ⚠️ 类目 ≠ 簇：实测「项目流水」926 条会被当成一个"簇"，但它们讲的是互不相干的事。
      //    所以类目内再做一层按**标题 bigram Jaccard** 的贪心聚类（单链接，代表比成员）。
      const bg = (s) => {
        const t = String(s || '').replace(/[^\u4e00-\u9fa5a-z0-9]/gi, '').toLowerCase()
        const out = new Set()
        for (let i = 0; i < t.length - 1; i++) out.add(t.slice(i, i + 2))
        return out
      }
      const jac = (a, b) => {
        if (!a.size || !b.size) return 0
        let inter = 0
        for (const x of a) if (b.has(x)) inter++
        return inter / (a.size + b.size - inter)
      }
      const SIM = Number(url.searchParams.get('sim') || 0.4)

      const byCat = new Map()
      for (const r of rows) {
        if (!byCat.has(r.category)) byCat.set(r.category, [])
        byCat.get(r.category).push(r)
      }
      const clusters = []
      for (const [cat, list] of byCat) {
        const local = []
        for (const r of list) {
          const g = bg(r.title)
          let hit = null
          for (const c of local) if (jac(g, c._g) >= SIM) { hit = c; break }
          if (hit) hit.items.push(r)
          else local.push({ _g: g, items: [r] })
        }
        for (const c of local) {
          if (c.items.length < minCluster) continue
          clusters.push({
            category: cat, count: c.items.length,
            ids: c.items.map(x => x.id),
            sample: c.items.slice(0, 6).map(x => `#${x.id} ${String(x.title).slice(0, 38)}`),
          })
        }
      }
      clusters.sort((a, b) => b.count - a.count)
      clusters.length = Math.min(clusters.length, maxClusters)

      const totalPending = clusters.reduce((s, c) => s + c.count, 0)
      // 导出某簇的完整内容（喂给 Marvis 出压缩稿用；只给必要字段，不带文件路径）
      const idsParam = url.searchParams.get('ids')
      if (idsParam) {
        const want = idsParam.split(',').map(Number).filter(Number.isFinite)
        if (!want.length) return send(res, 400, { ok: false, error: 'ids 解析为空' })
        const detail = db.prepare(`
          SELECT id, title, category, COALESCE(summary,'') AS summary, COALESCE(body,'') AS body,
                 COALESCE(summary_head,'') AS head, importance
          FROM items WHERE id IN (${want.map(() => '?').join(',')})
        `).all(...want).map(r => ({ ...r, body: String(r.body).slice(0, 4000) }))
        return send(res, 200, {
          ok: true, count: detail.length, items: detail,
          ask: '请把这几条压成一条（或判定它们不该合），输出 JSON：{title, summary, body, merges:[ids], drop:[ids]}；保留所有日期与关键数字，不许丢。',
        })
      }

      if (url.searchParams.get('brief') === '1') {
        return send(res, 200, {
          ok: true,
          brief: clusters.length
            ? `待提炼：${clusters.length} 个簇、共 ${totalPending} 条（最大簇「${clusters[0].category}」${clusters[0].count} 条）`
            : '待提炼：无',
          clusters: clusters.length, totalPending,
        })
      }
      return send(res, 200, {
        ok: true, minCluster, clusters, totalPending,
        howto: '① 挑一个簇 → POST /export 或直接把 ids 喂给 Marvis 出压缩稿 → ② 人工审 → ③ POST /consolidate {ids, category, title, body, dryRun:false}',
        note: '这一步不调模型；挑料是纯 SQL，抽规律才需要模型（7.5 / 7.0）',
      })
    }

    // ---- 2026-11-01 第 4 步：融合检索 /find ----
    // ⭐ 判据（说明书 6.1）：一次调用内部跑完 BM25 全表（含 cold）＋ 向量全库 → RRF k=60 融合
    //    → **分层只影响排序加权，不决定能不能被搜到**（cold 排在后面，但仍在候选里）。
    //    两路都命中的条目加权（池子搜索标 ★ 的同一思路）。
    if (path === '/find') {
      const q = (req.method === 'POST' ? (await readBody(req)).query : null) || url.searchParams.get('q') || ''
      const topK = Number(url.searchParams.get('k') || 5)
      const recallN = Number(url.searchParams.get('n') || 20)
      if (!q.trim()) return send(res, 400, { ok: false, error: '缺少 q（查询词）' })
      const t0 = Date.now()
      const hits = await searchHybrid(db, q, recallN, { domains: ['memory'] })

      // 取 tier：分层只做排序加权
      const ids = hits.map(h => h.id)
      const tiers = new Map()
      if (ids.length) {
        const rows = db.prepare(`SELECT id, tier FROM items WHERE id IN (${ids.map(() => '?').join(',')})`).all(...ids)
        for (const r of rows) tiers.set(r.id, r.tier || 'dynamic')
      }
      const BOOST = { dynamic: 1.0, buffer: 0.95, hot: 0.9, cold: 0.8 }
      for (const h of hits) {
        h.tier = tiers.get(h.id) || 'dynamic'
        h.roads = Array.isArray(h.sources) ? h.sources.length : 1   // 命中几路
        h.both = h.roads >= 2                                        // 两路都命中 = ★
        h.baseScore = h.score
        h.score = h.score * (BOOST[h.tier] ?? 0.8) * (h.both ? 1.15 : 1)
      }
      hits.sort((a, b) => b.score - a.score)

      const tierCount = {}
      for (const h of hits) tierCount[h.tier] = (tierCount[h.tier] || 0) + 1

      // ---- 第 6 步：一跳扩展（6.4）----
      // 只扩**直接邻居**、上限 5 条、**绝不递归**；扩展进来的带来源标记。
      let linked = []
      try {
        const seedIds = hits.slice(0, 10).map(h => h.id)
        const nb = expandOneHop(db, seedIds, { limit: 5 })
        if (nb.size) {
          linked = neighborMeta(db, nb).map(x => ({
            id: x.id, title: x.title, category: x.category, categorySeq: x.categorySeq,
            head: x.head, tier: x.tier, via: x.linkedVia.via, kind: x.linkedVia.kind,
          }))
        }
      } catch (e) { /* 没有 links 表就跳过，不影响主检索 */ }
      // D4：把「这次看见了什么」记下来（2026-11-01 接上；之前 touch 没有任何调用点，
      //     导致条目只会往下沉、永远不回升）
      recordSightings(hits)
      // ⭐ 2026-11-02：/find 原来不记流水 ⇒「用户用 CLI 搜了什么」完全查不到。
      //    补上，与 /recall 同一口径（都带 who：默认 agent，CLI 会带 x-mem3-who: user）。
      //     自召回闭环（2026-11-02 21:5x）：**必须把命中 id 也记下来** ——
      //     只记「q 命中几条」永远答不了「搜到的东西到底被用上了没有」。
      //     ids 只留前 10 个，够对账、不会把 payload 撑大。
      logEventAs(db, 'find', {
        q: q.slice(0, 60), topK, took: Date.now() - t0, n: hits.length,
        ids: hits.slice(0, 10).map((i) => i.id),
        session: url.searchParams.get('session') || null,
      })
      // ⭐ 2026-11-02 19:08：说明书 6.3 的「应急入口」——**两路都空**时，把「沉底嫌疑」一起给出来。
      //    为什么只在空结果时给：查询命中的时候，「最久没被看见的条目」跟这次要找的东西没关系，
      //    硬塞只会干扰。空结果才说明「要么真没有，要么被冤沉了」。
      //    ⚠️ 第二种触发（top-1 分过低）没做：RRF 分数没有可靠的绝对阈值，
      //    拍一个数出来只会天天误报。真要做，得先量一批空/低分的分布再定。
      let suspectSunk = []
      let sunkNote = null
      if (hits.length === 0) {
        try {
          suspectSunk = nightly.sampleCold(db, { uptimeMs: uptime.uptime(db), top: 5 })
            .map(r => ({ id: r.id, title: r.title, importance: r.importance }))
          if (suspectSunk.length) sunkNote = '两路都空。下面是沉在静态层（静态热/冷）、最久没被看见的几条 —— 可能被冤沉，也可能是你记的措辞不同，值得翻一眼（说明书 6.3 应急回访）'
        } catch { /* 抽查失败不影响检索本身 */ }
      }
      return send(res, 200, {
        suspectSunk, sunkNote,
        ok: true, query: q, tookMs: Date.now() - t0,
        recalled: hits.length, returned: Math.min(topK, hits.length),
        bothRoads: hits.filter(h => h.both).length,
        byTier: tierCount,
        linked,
        hits: hits.slice(0, topK).map(h => ({
          id: h.id, title: h.title, category: h.category, categorySeq: h.categorySeq,
          head: h.head, tier: h.tier, roads: h.roads, star: h.both,
          score: +h.score.toFixed(5), baseScore: +h.baseScore.toFixed(5),
        })),
        note: 'BM25 全表 ＋ 向量全库 → RRF k=60；分层只加权不排除；star=两路都命中；linked=一跳扩展（不递归）',
      })
    }

    // ---- 2026-11-01 第 3 步：里程与沉降 ----
    if (path === '/uptime') {
      const u = uptime.uptime(db)
      const r = db.prepare('SELECT * FROM service WHERE id = 1').get() || {}
      return send(res, 200, {
        ok: true, uptimeMs: u, uptimeHours: +(u / 3600000).toFixed(2),
        epoch: uptime.EPOCH_START_MS, startedAt: r.started_at, lastBeatAt: r.last_beat_at,
        note: '里程＝后端真在跑的时间；关了就停、再开接着涨。墙钟不参与沉降',
      })
    }

    if (path === '/lifecycle') {
      const u = uptime.uptime(db)
      const now = Date.now()
      const doApply = url.searchParams.get('apply') === '1'
      const doReseed = url.searchParams.get('reseed') === '1'
      // reseed=1：把所有条目重置成「刚学过一遍」（S=S0(Good)、D=D0、last_review=入库时间）
      const seeded = doReseed
        ? lifecycle.reseed(db, { now })
        : lifecycle.initSeen(db, { now })
      const plan = lifecycle.scan(db, { now })
      let applied = null
      if (doApply) applied = lifecycle.apply(db, plan)
      return send(res, 200, {
        ok: true, uptimeHours: +(u / 3600000).toFixed(2), seeded,
        plan: {
          activeHours: plan.activeHours,                 // events 里有记录的小时数＝有效小时
          oldestHours: plan.stats.maxHours,              // 最久没被看见的那条过了几个有效小时
          minPct: Math.round(plan.stats.minPct * 10) / 10,
          // ⭐ 2026-11-03：加 toDynamic —— scan() 现在是双向的（竞争档回血要回 dynamic），
          //    这个口不报它，就看不出来"旧 buffer 标签正在被纠正"。
          toDynamic: plan.toDynamic.slice(0, 10), toDynamicCount: plan.toDynamic.length,
          toBuffer: plan.toBuffer.slice(0, 10), toBufferCount: plan.toBuffer.length, pendingBuffer: plan.pending.buffer,
          toHot: plan.toHot.slice(0, 10), toHotCount: plan.toHot.length, pendingHot: plan.pending.hot,
          toCold: plan.toCold.slice(0, 10), toColdCount: plan.toCold.length, pendingCold: plan.pending.cold,
          // 提炼纸条的判据（2026-11-03）：实时热度掉到 sinkPct 以下的活跃条目数 / 阈值 / 该不该提醒。
          // ⚠️ 这三个数**不在 tier 上**（tier 是上一小时贴的标签，且旧口径留下的 373 条
          //    heat_pct 还是 100），要看「现在到底有多少条沉下去了」只能读这里。
          belowSink: plan.stats.belowSink, sinkPct: lifecycle.DEFAULTS.sinkPct,
          refineNeed: lifecycle.DEFAULTS.refineNoteCount,
          refineDue: plan.stats.belowSink >= lifecycle.DEFAULTS.refineNoteCount,
        },
        applied,
        note: '热度按指数衰减（半衰期 90 有效小时）；t 只算 events 有记录的小时；加 ?apply=1 才改库',
      })
    }

    if (path === '/budget') {
      // ⭐ 3.0 的预算按**实际进上下文的量**算（不照搬 memento 的桶配额 —— 那套前提是
      //    全量注入，3.0 是按需检索，照算会得出 68 万字符这种没意义的数字）
      const limits = limitsFromEnv()
      // 拿一条真实检索结果试算，让数字可核对（⚠️ 与 /recall 同口径：默认只在 memory 域里取）
      const sample = await searchHybrid(db, url.searchParams.get('q') || '测试', limits.defaultTopK, { domains: ['memory'] })
      const hits = sample.map(i => ({ id: i.id, title: i.title, head: i.head || '', category: i.category, categorySeq: i.categorySeq }))
      const est = estimateRecallChars(hits)
      const packed = packByBudget(hits, limits.maxInlineChars)
      return send(res, 200, {
        ok: true,
        limits,
        sample: {
          query: url.searchParams.get('q') || '测试',
          hits: hits.length,
          estimateChars: est,
          packedKept: packed.kept.length,
          packedOmitted: packed.omitted,
          chars: packed.chars,
        },
        verdict: est > limits.maxInlineChars
          ? `超了 ${est - limits.maxInlineChars} 字符，会少给 ${packed.omitted} 条`
          : `装得下（用 ${est}/${limits.maxInlineChars}）`,
        note: '3.0 的预算是「这一轮进多少字」，不是「库里有几个字」',
      })
    }

    if (path === '/retrievers') {
      const reg = createRegistry({ vectorSearch: async (q, k) => await searchVector(db, q, k, { domains: ['memory'] }) })
      return send(res, 200, { ok: true, retrievers: reg.list() })
    }

    // ---- 常驻层沉底分析：哪些该从 memento 沉进池子省额度 ----
    // ⭐ 用户 2026-10-31 要求：「memento 的条目也得加遗忘曲线，到了差不多的时候提醒我放进库里」
    if (path === '/resident') {
      process.emitWarning = () => {}
      const { DatabaseSync } = await import('node:sqlite')
      const mementoDb = process.env.MEMENTO_DB
        || join(process.env.DSH_HOME || join(process.env.USERPROFILE || process.env.HOME || '.', 'dsh-data', 'dsh', 'data'),
          'dsh-memento', 'memory.db')
      const mdb = new DatabaseSync(mementoDb, { readOnly: true })
      const { analyzeResident, residentReminders } = await import('./lib/protocol/resident.mjs')
      const threshold = Number(url.searchParams.get('threshold') || 50)
      const result = residentReminders(mdb, db, { threshold })
      const all = analyzeResident(mdb, db, {})
      mdb.close()
      return send(res, 200, {
        ok: true, threshold,
        count: result.count,
        canDemoteNow: result.canDemoteNow,
        needSubmitFirst: result.needSubmitFirst,
        ranking: all,
        note: result.note,
        warning: '⚠️ recall_count 是「注入次数」不是「真实使用次数」——每条每轮都涨，不能当使用热度看',
      })
    }

    // ---- 检索：可按轨道/分层筛选 ----
    if (path === '/recall') {
      const body = req.method === 'POST' ? await readBody(req) : {}
      const q = String(body.query || url.searchParams.get('q') || '').trim()
      if (!q) return send(res, 400, { error: 'query 必填' })
      // ⚠️ 2026-11-02：mode 原来只认 body，命令行 `call /recall --q=mode=vector` 传不进来
      //    （GET 请求没有 body ⇒ 永远是 related，看起来像"换了方式没区别"，实测三次结果完全一样）。
      //    补上 query string 来源，这样命令行能直接用，不必为此另造一套工具。
      const modeRaw = String(body.mode || url.searchParams.get('mode') || 'related')
      // ⚠️ 2026-11-03：原来不校验 —— mode=bogus 静默退回默认检索，还把 bogus 原样回显成「方式：bogus」。
      if (!['related', 'diverse', 'vector'].includes(modeRaw)) {
        return send(res, 400, { ok: false, error: `mode 只能是 related / diverse / vector，收到的是「${modeRaw}」` })
      }
      const mode = modeRaw
      // ⚠️ 2026-11-03：CLI 的 recall 走 GET，topK 在 query string 里；原来只读 body ⇒
      //    `recall --k=30` 永远退回 5 条（和 mode 当年同一个坑，那次只补了 mode）。
      const topK = Math.min(Number(body.topK || url.searchParams.get('topK') || 5), 20)
      const maxChars = Number(body.maxChars || 1200)
      // ⭐ 双轨双层筛选（照 memento 的语义）：不传就全见，传了就按轨道/分层过滤
      const wantTrack = body.track || url.searchParams.get('track') || null
      const wantScope = body.scope || url.searchParams.get('scope') || null
      const wsParam = body.ws || url.searchParams.get('ws') || null
      const agentParam = body.agent || url.searchParams.get('agent') || null

      // ⭐ 域筛选：默认只查记忆（交接是流水账，不该混进日常检索）
      //    要查交接就传 domain=handover；传 domain=all 两边都查
      const wantDomain = body.domain || url.searchParams.get('domain') || 'memory'
      // ⭐ 域过滤**下推进召回层**（用户 2026-10-31 定）：原先是 `topK*3` 召回完再 filter 砍，
      //    而实测 handover 域有 102 条带着向量 ⇒ 它们白占候选名额、把 memory 的真答案挤到 60 名开外，
      //    砍完就出现"该召回的没回来"。所以向量路与 BM25 路都在取候选时就跳过非目标域；
      //    下面那次 filter 只留作兜底（某条路没带 domain 元信息时还能挡一道）。
      const domains = wantDomain === 'all' ? null : [wantDomain]

      // ⭐ 2026-11-15：日期意图**只在竞争档**（见 /pool 的 date 参数），静态层不加 —— 用户 14:25 定。
      //    理由：静态层 mtime 大面积不可信（207 条都是导入日 2026-10-07 那一批），
      //    拿它当日期口径等于把检索范围砍到错的那些天上。

      const t0 = Date.now()
      // ⚠️ 2026-11-02 分库（实撞的真 bug）：这里原来**只查了 `db`（mem.db）**，没按域换库。
      //    交接搬到 handover.db 之后，`recall 交接 --domain=handover` 恒回「没找到」——
      //    因为 mem.db 里已经没有 domain=handover 的条目了（CLI 侧参数是通的，坑在后端）。
      //    /timeline 当天已经改过按域选库，/recall 漏了。规矩：**域=哪，就在哪个库里搜**。
      // ⭐ 2026-11-19：`latest_only` 开关（架构说明书 7.6.4 第 2 条要求的那一个）。
      //    默认**不过滤**（已被取代的仍能命中，只是排到后面）；
      //    传 `latest_only=1`（或 body.latest_only:true）⇒ **直接剔掉 superseded**。
      //    ⚠️ 两种写法都认：URL 参数给 CLI 用，body 给程序用。
      //    ⚠️ 这个开关在三个检索入口都要下推（向量／BM25／融合），漏一个就静默失效。
      const latestOnly = String(url.searchParams.get('latest_only') || body.latest_only || '').toLowerCase()
      const rankOpts = latestOnly === '1' || latestOnly === 'true'
        ? { domains, latestOnly: true }
        : { domains }
      const searchOn = (target) => {
        if (mode === 'diverse') return searchHybrid(target, q, topK * 3, { useMMR: true, lambda: 0.7, ...rankOpts })
        if (mode === 'vector') return searchVector(target, q, topK * 3, rankOpts)
        return searchHybrid(target, q, topK * 3, rankOpts)
      }
      let items
      if (wantDomain === 'all') {
        // all＝两边都查，按分数合并。两库 id 不冲突（交接库从 100 万起）
        const a = await searchOn(db)
        const b = handoverDb ? await searchOn(handoverDb) : []
        items = [...a, ...b].sort((x, y) => (y.score ?? 0) - (x.score ?? 0))
      } else {
        const sdb = dbForDomain({ db, handoverDb }, wantDomain)
        if (sdb.missing) return send(res, 503, { ok: false, error: '交接库没打开，查不了交接' })
        items = await searchOn(sdb.db)
      }

      // 域过滤（在可见性与轨道筛选之前，先砍掉不该出现的那一半）
      if (wantDomain !== 'all') {
        items = items.filter(i => (i.domain || 'memory') === wantDomain)
      }

      // 可见性过滤：有 workspaceKey/agentKey 就按规则过滤（workspace 条目只对那个工作区可见）
      if (wsParam || agentParam) {
        items = items.filter(i => isVisible(
          { agentKey: i.agentKey || '', scope: i.scope || 'user-global', workspaceKey: i.workspaceKey || '' },
          { workspaceKey: wsParam || '', agentKey: agentParam || '' }
        ))
      }
      // 轨道/分层筛选
      if (wantTrack) items = items.filter(i => (i.track || 'agent') === wantTrack)
      if (wantScope) items = items.filter(i => (i.scope || 'user-global') === wantScope)

      // ⭐ 2026-11-19：交接**各自看各自的**（用户原话「别所有人的放一起」）。
      //
      // ⚠️ 为什么必须在后端筛，不能靠调用方自己挑：
      //    交接的正文全是"这一轮干了什么"，几家的措辞高度相似（都带 HEAD、验收数、
      //    文件名），检索分数咬得很紧。谁要是按标题/摘要挑，很容易把**别人的**交接
      //    当成自己上一场的，然后接着别人的进度干 —— 而且看起来一切正常。
      //    实测：搜同一个工作区前 8 条里 5 条是别人的。
      //
      // ⚠️ 只筛 handover 那一半：domain=all 时记忆部分照旧全见（那是共享知识，
      //    按作者切就变成"谁都看不见别人的经验"了，正好反过来）。
      // ⚠️ 默认**不筛**（`mine` 不传＝老行为），因为 CLI/脚本里有按域全量导出的用法；
      //    MCP 那层才默认给 `mine=1`。改后端默认值会让导出悄悄少一半，那更糟。
      const mineParam = String(url.searchParams.get('mine') || body.mine || '')
      const mineOnly = mineParam === '1' || mineParam === 'true'
      const caller = resolveAuthor(req.headers)
      if (mineOnly && caller.id) {
        const hids = items.filter(i => (i.domain || 'memory') === 'handover').map(i => i.id)
        const authors = new Map()
        if (hids.length && handoverDb) {
          const ph = hids.map(() => '?').join(',')
          for (const r of handoverDb.prepare(
            `SELECT id, author_id FROM items WHERE id IN (${ph})`
          ).all(...hids)) authors.set(r.id, r.author_id || '')
        }
        items = items.filter(i => {
          if ((i.domain || 'memory') !== 'handover') return true
          // ⚠️ 没有作者的老交接（3.0 存量）不隐藏：藏了就"我上一场写的东西不见了"，
          //    那种困惑比看到别人的更糟。它们会在外面标 author=null，调用方自己看得出。
          const a = authors.get(i.id)
          return !a || a === caller.id
        })
      }

      items = items.slice(0, topK)
      const tookMs = Date.now() - t0

      logEventAs(db, 'recall', {
        q: q.slice(0, 60), mode, topK, took: tookMs, n: items.length,
        ids: items.slice(0, 10).map((i) => i.id),
        session: url.searchParams.get('session') || body.session || null,
      })
      // D4：检索命中 ⇒ 救回来（与 /find 同一套记录，避免两边口径不一致）
      recordSightings(items)
      // ⭐ 4.0：署名要随检索结果一起出来（架构 §3「列表、详情和导出都提供署名」）。
      //    ⚠️ 不改 recall.mjs 的缓存结构：那里已经缓存了 2000+ 条的向量与元数据，
      //    为了两列作者字段去扩它，会让每次检索多拷一遍两个字符串数组，
      //    而结果只有 topK（≤20）条 ⇒ 按 id 批量补一次更划算，也不动那套缓存逻辑。
      //    ⚠️ 两个库（mem/handover）id 不冲突（交接库从 100 万起），可以一次查完再按 id 归位。
      const authorOf = new Map()
      if (items.length) {
        const ids = items.map((i) => i.id)
        const ph = ids.map(() => '?').join(',')
        for (const sdb of [db, handoverDb]) {
          if (!sdb) continue
          try {
            const rows = sdb.prepare(
              `SELECT id, author_id, author_name FROM items WHERE id IN (${ph})`
            ).all(...ids)
            for (const r of rows) {
              if (r.author_id) authorOf.set(r.id, { id: r.author_id, name: r.author_name || r.author_id })
            }
          } catch { /* 交接库没开、或老库没这两列：署名缺就是缺，不影响检索本身 */ }
        }
      }

      // ⭐ 维护提醒挂在这儿（用户 2026-10-07 定的思路）：我在检索 ⇒ 说明我在干活 ⇒ 这时提醒才有意义。
      //    `?remind=0` 可以关掉。到期才会出现，没到期是 null。
      const reminder = url.searchParams.get('remind') === '0' ? null : remindText('recall')
      return send(res, 200, {
        // ⭐ 第一层：id + 标题 + 类目 + **摘要头**（不给完整摘要、不给正文）
        //    要完整摘要和附件清单 → /card；要正文 → /get
        items: items.map(i => {
          const days = i.verifiedAt == null ? null : Math.floor((Date.now() - Number(i.verifiedAt)) / 86400000)
          const a = authorOf.get(i.id) || null
          return {
            id: i.id, title: i.title, category: i.category, categorySeq: i.categorySeq ?? null,
            rel: i.rel, head: i.head || '', score: +(i.score ?? 0).toFixed(5),
            // 署名：id 是判据，name 是当时那一刻的显示名；没有记录就是 null（3.0 时代的存量）
            author: a ? a.id : null,
            authorName: a ? a.name : null,
            // ⭐ 老条目提示（用户 2026-10-31 定）：超过 STALE_DAYS 天没核过就标出来，别盲信
            stale: i.verifiedAt == null || days >= STALE_DAYS,
            staleAgeDays: days,
            // ⭐ 2026-11-19：回升窗口里的条目要看得出来（否则"排前面了"没法解释，
            //    也分不清是回升加成还是分数本来就高）。没标就是不在窗口里。
            ...(i.revived ? { revived: true } : {}),
            // ⭐ 2026-11-19：**已被合并取代的也要标出来**。
            //    架构说明书 7.6.4 第 2 条要求「superseded 影响排序但不过滤」，
            //    而在这之前连 status 都不回，调用方看不出手上这条是"旧的"。
            //    实测代价：把 227+229 合并成 4048 后，搜「git 绝对路径」第一条仍是 227，
            //    而回执里没有任何标记说明它已经被取代 ⇒ 拿到的是一份过时内容还以为是最新的。
            ...(String(i.status || 'active') === 'superseded' ? { status: 'superseded', superseded: true } : {}),
          }
        }),
        ...(reminder ? { reminder } : {}),
        block: renderMemoryBlock(items, { maxChars }),
        mode, tookMs,
      })
    }

    // ---- 工具经验候选（功能清单第 16 条，2026-11-01 加）----
    // 只产出「候选」，**不自动写记忆** —— 记不记要 Lead 审（设计文档 8.3）。
    if (path === '/tool_lessons/analyze' && req.method === 'POST') {
      const body = await readBody(req)
      return send(res, 200, { ok: true, ...analyzeLessons(db, {
        days: Number(body.days || 7),
        minFails: Number(body.minFails || 3),
      }) })
    }
    if (path === '/tool_lessons') {
      const status = url.searchParams.get('status')
      return send(res, 200, {
        ok: true,
        lessons: listLessons(db, {
          status: status === 'all' ? null : (status || 'candidate'),
          limit: Number(url.searchParams.get('limit') || 50),
        }),
      })
    }
    if (path === '/tool_lessons/review' && req.method === 'POST') {
      const body = await readBody(req)
      try {
        return send(res, 200, { ok: true, ...reviewLesson(db, body) })
      } catch (e) {
        return send(res, 400, { ok: false, error: e && e.message ? e.message : String(e) })
      }
    }
    if (path === '/tool_lessons/link' && req.method === 'POST') {
      const body = await readBody(req)
      try {
        return send(res, 200, { ok: true, ...linkLessonItem(db, { id: body.id, itemId: body.itemId }) })
      } catch (e) {
        return send(res, 400, { ok: false, error: e && e.message ? e.message : String(e) })
      }
    }

    // ---- 流水（用户 2026-11-02：我在 CLI 上要能看到 agent 干了什么）----
    // 读 events 表，可按 who / type / 时间过滤。只读，不改任何东西。
    if (path === '/logs') {
      const limit = Math.min(Number(url.searchParams.get('limit') || 30), 500)
      const wantWho = url.searchParams.get('who')          // agent / user / 不传＝全要
      const wantType = url.searchParams.get('type')
      const sinceMs = url.searchParams.get('since')
        ? Date.now() - Number(url.searchParams.get('since')) * 3600000 : null
      const where = []
      const args = []
      if (wantType) { where.push('type = ?'); args.push(wantType) }
      if (sinceMs) { where.push('ts >= ?'); args.push(Math.round(sinceMs)) }
      // who 存在 payload JSON 里，用 LIKE 粗筛（events 表没有独立列，不为此改表结构）
      if (wantWho === 'agent' || wantWho === 'user') {
        where.push("payload LIKE ?"); args.push(`%"who":"${wantWho}"%`)
      }
      const sql = `SELECT id, ts, type, payload FROM events ${where.length ? 'WHERE ' + where.join(' AND ') : ''} ORDER BY id DESC LIMIT ?`
      const rows = db.prepare(sql).all(...args, limit)
      const logs = rows.map(r => {
        let p = null
        try { p = JSON.parse(r.payload) } catch { p = { raw: r.payload } }
        return { id: r.id, ts: r.ts, time: new Date(Number(r.ts)).toISOString().replace('T', ' ').slice(0, 19), type: r.type, who: p?.who || '-', payload: p }
      })
      return send(res, 200, { ok: true, count: logs.length, logs })
    }

    // ---- 工具调用留痕（功能清单第 15 条，2026-11-01 加）----
    // 只记事实：哪个工具、成没成、多久、参数和结果的头 200 字。
    // 不做「这条算不算经验」的判断 —— 那是 Lead 审的事。
    if (path === '/tool_calls' && req.method === 'POST') {
      const body = await readBody(req)
      try {
        const r = recordToolCall(db, body)
        return send(res, 200, { ok: true, ...r })
      } catch (e) {
        return send(res, 400, { ok: false, error: e && e.message ? e.message : String(e) })
      }
    }
    // ---- 自召回账（2026-11-02 加）：本场搜了几次、读了几条、会不会「一次没搜」 ----
    // 由来：用户的短板判断「自召回没做好」。以前只能靠自觉，现在把事实摆出来：
    //   工具调用次数（tool_calls 表，插件逐条写）、其中搜库几次（认 args_head 里的 mem3 find/recall）、
    //   get 几次（读正文）、检索命中过的 id vs 真被读过的 id（＝采用率）。
    // ⚠️ 只是**账**，不是闸门：它不改我行为，只让「本场零检索」这件事从沉默变成看得见。
    if (path === '/selfrecall') {
      const sessionParam = url.searchParams.get('session') || null
      const minSteps = Math.max(1, Number(url.searchParams.get('minSteps') || 8))
      // `latest=1`：不看指定会话，取**最近有过工具调用的那一场** —— 插件在开场注入时用这个
      // （开场时本场还没动作，能拿到的只有「上一场」的账，那也比没有强）。
      let session = sessionParam
      if (!session && url.searchParams.get('latest') === '1') {
        try {
          const r = db.prepare('SELECT session FROM tool_calls WHERE session IS NOT NULL ORDER BY ts DESC LIMIT 1').get()
          session = r ? r.session : null
        } catch { session = null }
      }
      let rows = []
      try {
        rows = session
          ? db.prepare('SELECT ts, tool, args_head FROM tool_calls WHERE session = ? ORDER BY ts ASC').all(session)
          : db.prepare('SELECT ts, tool, args_head FROM tool_calls ORDER BY ts DESC LIMIT 300').all().reverse()
      } catch { rows = [] }   // 表还没建（从没记过工具调用）就当本场 0 次
      const isSearch = (a) => /mem3\.mjs\s+(find|recall)|mem3\s+(find|recall)/.test(String(a || ''))
      const isRead = (a) => /mem3\.mjs\s+get\b|mem3\s+get\b/.test(String(a || ''))
      const searches = rows.filter((r) => isSearch(r.args_head))
      const reads = rows.filter((r) => isRead(r.args_head))
      const lastSearchTs = searches.length ? searches[searches.length - 1].ts : null
      const stepsSinceSearch = lastSearchTs == null
        ? rows.length
        : rows.filter((r) => r.ts > lastSearchTs).length
      const from = rows.length ? rows[0].ts : Date.now() - 2 * 3600_000
      const to = rows.length ? rows[rows.length - 1].ts : Date.now()
      const hitSet = new Set()
      const readSet = new Set()
      try {
        for (const e of db.prepare("SELECT ts, type, payload FROM events WHERE ts BETWEEN ? AND ? AND type IN ('find','recall','read') ORDER BY ts ASC").all(from, to)) {
          let p = null
          try { p = JSON.parse(e.payload || '{}') } catch { p = null }
          if (!p) continue
          if (e.type === 'read' && p.id != null) readSet.add(Number(p.id))
          if ((e.type === 'find' || e.type === 'recall') && Array.isArray(p.ids)) p.ids.forEach((x) => hitSet.add(Number(x)))
        }
      } catch { /* 流水表缺列也不影响主账 */ }
      const adopted = [...hitSet].filter((x) => readSet.has(x))
      return send(res, 200, {
        ok: true, session, minSteps,
        calls: rows.length,
        searches: searches.length,
        reads: reads.length,
        stepsSinceSearch,
        hitIds: hitSet.size,
        readIds: readSet.size,
        adopted: adopted.length,
        adoptedIds: adopted.slice(0, 20),
        zeroRecall: rows.length >= minSteps && searches.length === 0,
        window: { from, to, fromText: new Date(from).toISOString(), toText: new Date(to).toISOString() },
      })
    }

    if (path === '/tool_calls') {
      const okRaw = url.searchParams.get('ok')
      return send(res, 200, {
        ok: true,
        calls: listToolCalls(db, {
          limit: Number(url.searchParams.get('limit') || 50),
          tool: url.searchParams.get('tool') || null,
          ok: okRaw === null ? null : (okRaw === '1' || okRaw === 'true'),
          days: url.searchParams.get('days') === null ? null : Number(url.searchParams.get('days')),
        }),
      })
    }
    if (path === '/tool_calls/stats') {
      return send(res, 200, { ok: true, ...toolCallStats(db, { days: Number(url.searchParams.get('days') || 7) }) })
    }
    if (path === '/tool_calls/prune' && req.method === 'POST') {
      const body = await readBody(req)
      return send(res, 200, { ok: true, ...pruneToolCalls(db, { keepDays: Number(body.keepDays || 30) }) })
    }

    // ---- 情绪 2.0：新架构（2026-11-02 重写，与上面 /emotion 并存、互不影响）----
    // ⭐ 设计要点（完整说明见 lib/emotion2/ 各文件头注释）：
    //   · 插件只填客观事实（步数/工具数/失败数/思考字数/结算句），不参与任何计算
    //   · 后端算：费劲度（算术）→ 成果度（模型读英文结算句）→ 连续 VA → 心境/落差 → 贴词
    //   · 与 v1 的区别：v1 是离散情绪名 + 硬上限累加；v2 是连续向量 + 衰减 + 心境分层
    if (path === '/emotion2/round' && req.method === 'POST') {
      try {
        const body = await readBody(req)
        // ⭐ 4.0（2026-11-18）：情绪**按 agent 隔离**，每人一个库文件（见 lib/emotion2/store.mjs 文件头）。
        //    ⚠️ 身份只认请求头 `x-mem3-agent`（插件代报的宿主身份），**不收 body 里自报的 agentId**
        //    —— 否则任一 agent 都能把情绪写进别人的账上。显式覆盖只留给管理端：
        //    `?agent=` 必须带内部凭条（跟 /agent/budget 同一条规矩）。
        const who = resolveEmotionAgent(req, url, body)
        if (!who.ok) return send(res, who.status, { ok: false, code: who.code, error: who.error })
        const { processRound } = await import('./lib/emotion2/engine.mjs')
        const { openEmotion } = await import('./lib/emotion2/store.mjs')
        const edb = openEmotion(who.agentId)
        const r = await processRound(edb, body)
        return send(res, 200, { ok: true, agentId: who.agentId, ...r })
      } catch (e) {
        // 情绪算错绝不影响主流程
        return send(res, 200, { ok: false, error: String(e && e.message || e) })
      }
    }
    if (path === '/emotion2/state') {
      try {
        // ⚠️ 这里**不建库**：读一个还没有情绪记录的 agent，如实回空状态。
        //    用 openEmotion 的话，前端下拉框翻一圈就会凭空造出一堆空库文件。
        const who = resolveEmotionAgent(req, url, null, { forWrite: false })
        if (!who.ok) return send(res, who.status, { ok: false, code: who.code, error: who.error })
        const { currentState } = await import('./lib/emotion2/engine.mjs')
        const { openEmotionIfExists } = await import('./lib/emotion2/store.mjs')
        const edb = openEmotionIfExists(who.agentId)
        if (!edb) {
          return send(res, 200, {
            ok: true, agentId: who.agentId,
            empty: true, mood: null, relation: null,
            episodes: { items: [], empty: true }, userEpisodes: { items: [], empty: true },
            labels: [], intensity: 0,
            note: '这个 agent 还没有任何情绪记录（没有库文件，不是读不到）',
          })
        }
        return send(res, 200, {
          ok: true, agentId: who.agentId,
          ...currentState(edb, { halfLifeMin: Number(url.searchParams.get('halfLifeMin') || 15) }),
        })
      } catch (e) {
        return send(res, 200, { ok: false, error: String(e && e.message || e) })
      }
    }
    // 哪些 agent 有情绪记录（前端 Agent 下拉框 + 空状态判据）
    if (path === '/emotion2/agents') {
      try {
        const { listEmotionAgents } = await import('./lib/emotion2/store.mjs')
        return send(res, 200, { ok: true, default: DEFAULT_AGENT, agents: listEmotionAgents() })
      } catch (e) {
        return send(res, 200, { ok: false, error: String(e && e.message || e) })
      }
    }

    // ⭐ 2026-11-19 加：**手动上报一个情绪事件**（对应 3.0 的 `feel` 工具）。
    //
    // ⚠️ 为什么需要它（用户 2026-11-19 03:50 定「能做到上报跟自动注入就行了」）：
    //    `/emotion2/round` 那条路只认**工具成败**——机器看得见的事。
    //    但「用户自己搞错了」「队友搞砸了」「我明确做错了一件不需要工具的事」
    //    这些机器看不见，只能自己报。3.0 有 `feel` 工具走 `/emotion/appraise`，
    //    而那条路写的是 **v1 全局表**（`emo_goals`/`emo_state`），4.0 起情绪按人分库，
    //    再走老路等于把事件写进一个没人读的账本。
    //    ⇒ 这里直接落到 `emo2_episodes`（片段队列），跟自动那条路同一个池子。
    //
    // ⚠️ 与自动那条路的区别**只有来源**：自动的是"这一轮干了什么"，手动的是"发生了什么"。
    //    两者都进片段队列、都按 τ 衰减、都不直接改 mood 标量（mood 由片段反推）。
    //
    // 入参（都可以从「谁造成/对谁好坏事」推，但推不准的部分要显式给）：
    //   en          情绪标签（GoEmotions 名，如 gratitude/annoyance/remorse）
    //   zh          中文名（给人看；不给就用 en）
    //   importance  重要度 0~1；< 0.15 会被丢（那是噪声，不是事件）
    //   valence     效价 -1~1
    //   arousal     唤醒 0~1
    //   owner       'self'（我的情绪）| 'user'（我替用户感到的，共情那一路）
    //   scope       'task'（只进当下情绪）| 'relation'（会动底子/关系）
    //   cause       一句话原因（进 cause_zh，60 字）
    //   sourceText  原话/证据（进 source_text，300 字）
    if (path === '/emotion2/event' && req.method === 'POST') {
      try {
        const body = await readBody(req)
        const who = resolveEmotionAgent(req, url, body)
        if (!who.ok) return send(res, who.status, { ok: false, code: who.code, error: who.error })

        const en = String(body.en || '').trim()
        if (!en) {
          return send(res, 400, {
            ok: false, code: 'en-required',
            error: 'en 必填：这是**情绪标签**（GoEmotions 名，如 gratitude/annoyance/remorse/pride），不是情绪描述。',
          })
        }
        const importance = Number(body.importance)
        if (!Number.isFinite(importance) || importance < 0 || importance > 1) {
          return send(res, 400, {
            ok: false, code: 'bad-importance',
            error: `importance 要在 0~1 之间（收到 ${JSON.stringify(body.importance)}）。太小的事别报——机器看得见的工具成败已经自动记了。`,
          })
        }

        const { openEmotion } = await import('./lib/emotion2/store.mjs')
        const { pushEpisode } = await import('./lib/emotion2/episodes.mjs')
        const { currentState } = await import('./lib/emotion2/engine.mjs')
        const edb = openEmotion(who.agentId)

        const ep = pushEpisode(edb, {
          en,
          zh: body.zh ? String(body.zh) : null,
          importance,
          valence: Number(body.valence) || 0,
          arousal: Number(body.arousal) || 0,
          owner: body.owner === 'user' ? 'user' : 'self',
          scope: body.scope === 'relation' ? 'relation' : 'task',
          cause: body.cause || null,
          sourceText: body.sourceText || null,
          // ⚠️ roundKey 用随机串而不是轮号：手动事件不属于任何一轮，
          //    给个轮号会让"同一轮重算先删旧片段"那条逻辑误删掉自动那条。
          roundKey: `manual:${Date.now().toString(36)}:${Math.random().toString(36).slice(2, 8)}`,
        })

        if (!ep) {
          // importance 太低会被 pushEpisode 丢掉 —— 那是一个**合法结果**，不是错误。
          // ⚠️ 但必须如实说清楚，否则调用方以为记上了。
          return send(res, 200, {
            ok: false, code: 'too-trivial',
            error: `importance=${importance} 低于下限（${0.15}），这条没记：那么小的事不该算情绪事件。要记就调高 importance。`,
          })
        }

        const st = currentState(edb, { maxItems: 3 })
        return send(res, 200, {
          ok: true, agentId: who.agentId,
          episode: { id: ep.id, en: ep.en, zh: ep.zh, importance: ep.importance, tauH: ep.tau_h, amp0: ep.amp0, scope: ep.scope },
          // ⭐ 顺手回当前的活跃情绪：调用方刚报完就能看见"它变成了什么"，
          //    不用再单独调一次 /emotion2/state。
          state: {
            va: st.va, mood: st.mood ? st.mood.label : null,
            episodes: (st.episodes?.items || []).map((e) => `${e.zh || e.en}(${e.intensity})`),
          },
        })
      } catch (e) {
        // 情绪算错绝不影响主流程（跟 /emotion2/round 同一条规矩）
        return send(res, 200, { ok: false, error: String(e && e.message || e) })
      }
    }
    if (path === '/emotion2/model') {
      try {
        const { initOutcomeModel, MODEL_DIR } = await import('./lib/emotion2/outcome.mjs')
        const ready = await initOutcomeModel()
        return send(res, 200, { ok: true, ready, dir: MODEL_DIR() })
      } catch (e) {
        return send(res, 200, { ok: false, error: String(e && e.message || e) })
      }
    }

    // ---- 后台维护任务：消化／做梦（2026-11-18，架构 §5）----
    //
    // ⚠️ 这几条口只做**任务表的事**：建、看、领、交、认、失效。
    //    真正"把任务告诉插件"是另一件事（插件在对面，走它自己的投递），
    //    这里只保证 pending 通知记录在库里 —— 推失败不会让任务消失。
    //
    // 状态机与判据正本在 `lib/protocol/tasks.mjs`，这里只做参数解析与身份校验。
    if (path.startsWith('/tasks')) {
      const t = tasks
      t.ensureTasks(db)

      // GET /tasks?state=&kind=&limit=     列表
      if (path === '/tasks' && req.method === 'GET') {
        return send(res, 200, {
          ok: true,
          stats: t.taskStats(db),
          tasks: t.listTasks(db, {
            state: url.searchParams.get('state') || null,
            kind: url.searchParams.get('kind') || null,
            limit: Number(url.searchParams.get('limit') || 50),
          }),
        })
      }

      // GET /tasks/<id>                    看一件
      const one = path.match(/^\/tasks\/([^/]+)$/)
      if (one && req.method === 'GET') {
        const task = t.getTask(db, one[1])
        if (!task) return send(res, 404, { ok: false, code: 'no-task', error: `没有这件任务：${one[1]}` })
        return send(res, 200, { ok: true, task })
      }

      // POST /tasks/create {kind, limit?}  按当前库里的料建一件（人不用自己编候选）
      if (path === '/tasks/create' && req.method === 'POST') {
        const body = await readBody(req) || {}
        const kind = String(body.kind || '')
        try {
          const cands = kind === 'digest'
            ? t.digestCandidates(db, { now: Date.now(), lifecycle, limit: Number(body.limit || lifecycle.DEFAULTS.refineNoteCount) })
            : kind === 'dream'
              ? t.dreamCandidates(db, { nightly, uptimeMs: uptime.uptime(db), limit: Number(body.limit || 20) })
              : null
          if (!cands) return send(res, 400, { ok: false, code: 'bad-kind', error: `不认识的任务类型：${kind}（只允许 ${t.KINDS.join(' / ')}）` })
          if (!cands.length) {
            return send(res, 200, { ok: true, created: false, count: 0, note: '按当前判据没有该整理的料（不是出错）' })
          }
          const r = t.createTask(db, { kind, candidates: cands, now: Date.now() })
          return send(res, 200, { ok: true, created: r.created, count: cands.length, task: r.task })
        } catch (e) {
          return send(res, 400, { ok: false, code: 'create-failed', error: String(e?.message || e) })
        }
      }

      // POST /tasks/<id>/claim  {owner, ttlMs?}   领（原子；过期可重派）
      //
      // ⚠️⚠️ 这条正则**必须排除 `notify`**（2026-11-18 实撞）：
      //    它写的是 `/tasks/([^/]+)/claim$`，而通知领取那条路是 `/tasks/notify/claim`
      //    ⇒ 两者形状一模一样，这条先匹配上，把 `notify` 当成任务 id 去领，
      //    于是真正的通知领取永远走不到，报的还是"情绪要有主人"（下一段身份检查）。
      //    症状极隐蔽：插件调用拿 400、通知一条都投不出去，而错误信息跟通知毫无关系。
      //    判据：**具体路由必须排在通配路由前面**；这里再加一道显式排除兜底。
      const claim = path.match(/^\/tasks\/([^/]+)\/claim$/)
      if (claim && claim[1] !== 'notify' && req.method === 'POST') {
        const body = await readBody(req) || {}
        // 身份：只认头（谁能领谁自己说了算不算数，得由它所在的宿主决定）
        const who = resolveEmotionAgent(req, new URL(req.url, 'http://x'), body)
        if (!who.ok) return send(res, who.status, { ok: false, code: who.code, error: who.error })
        const r = t.claimTask(db, { taskId: claim[1], owner: body.owner || who.agentId, ttlMs: body.ttlMs, now: Date.now() })
        if (!r.ok) return send(res, 409, { ok: false, ...r })
        return send(res, 200, { ok: true, task: r.task, token: r.token, leaseUntil: r.task.leaseUntil })
      }

      // POST /tasks/<id>/submit  {token, result}  交结果（凭据不对 ⇒ 409，绝不覆盖别人）
      const submit = path.match(/^\/tasks\/([^/]+)\/submit$/)
      if (submit && req.method === 'POST') {
        const body = await readBody(req) || {}
        const r = t.submitTask(db, { taskId: submit[1], token: body.token, result: body.result, now: Date.now() })
        if (!r.ok) return send(res, r.status || 409, { ok: false, ...r })
        // ⭐ 2026-11-19：做梦交上来就顺手校验形状（P2）——**只报不拦**。
        //    为什么不拦：形状不合规说明"这份判断落不了地"，让人看见比当场 400 有用；
        //    真落地那一步（/apply）才严格校验，那一步不合规会拒。
        let shape = null
        if (r.task && r.task.kind === 'dream' && r.task.result) {
          const { validateDreamResult } = await import('./lib/protocol/dream.mjs')
          const v = validateDreamResult(r.task.result)
          shape = { ok: v.ok, errors: v.errors, warnings: v.warnings }
        }
        return send(res, 200, { ok: true, task: r.task, ...(shape ? { resultShape: shape } : {}) })
      }

      // POST /tasks/<id>/apply  {result?, reviewer?, allowArchive?, reviveDays?}
      //
      // ⭐ 2026-11-19 新增（B2 的落地出口）。做梦结果在这之前**没有任何消费者**：
      //    submit 只存 result、complete 只改状态 ⇒ 任务"完成"了而库里一个字节没变。
      //
      // 这条做两件**非破坏性**的事（架构 §5 原话：「其余仅更新时间，不提高实际使用热度」）：
      //    ① 刷新 `verified_at`（复核是元数据，不动正文、不动热度、不动版本号）
      //    ② 判 revive 的开回升窗口（不改 tier、不进竞争档）
      // `rewrite`/`merge` 要改正文 ⇒ 报 deferred 让人手动；`archive` 默认也不动（要人点头）。
      const apply = path.match(/^\/tasks\/([^/]+)\/apply$/)
      if (apply && req.method === 'POST') {
        const body = await readBody(req) || {}
        const task = t.getTask(db, apply[1])
        if (!task) return send(res, 404, { ok: false, code: 'no-task', error: `没有这件任务：${apply[1]}` })
        const payload = body.result ?? task.result
        if (payload == null) {
          return send(res, 400, { ok: false, code: 'no-result', error: '这件还没有结果：先 submit，或把 result 一起传进来' })
        }
        const who = resolveEmotionAgent(req, new URL(req.url, 'http://x'), body)
        let out
        try {
          out = applyDreamResult(db, {
            taskId: String(apply[1]), result: payload,
            reviewer: (who.ok && who.agentId) || task.leaseOwner || null,
            allowArchive: body.allowArchive === true,
            reviveDays: body.reviveDays != null ? Number(body.reviveDays) : undefined,
            now: Date.now(),
          })
        } catch (e) {
          // 形状不合规走 400（是调用方给的料不对，不是服务坏了）
          if (e && (e.httpStatus === 400 || e.code === 'bad-result')) {
            return send(res, 400, { ok: false, code: e.code || 'bad-result', error: String(e?.message || e), errors: e.errors || [] })
          }
          throw e
        }
        revive.invalidateRevive()   // 刚开完窗口，下一次搜索就要看得到
        return send(res, 200, { ok: true, ...out })      }

      // POST /tasks/<id>/renew  {token, ttlMs?}   续租（别干到一半超时白干）
      const renew = path.match(/^\/tasks\/([^/]+)\/renew$/)
      if (renew && req.method === 'POST') {
        const body = await readBody(req) || {}
        const r = t.renewLease(db, { taskId: renew[1], token: body.token, ttlMs: body.ttlMs, now: Date.now() })
        return send(res, r.ok ? 200 : (r.status || 409), { ok: r.ok, ...r })
      }

      // POST /tasks/expire   手工跑一次"领取过期"自愈（tick 一小时才跑一次，测试和排障等不起）
      //
      // ⚠️ 这条跟 tick 里调的是**同一个函数**（`tasks.expireLeases`），不是另写一份判据。
      //    写第二份就必然漂移 —— 而这里漂移的症状极隐蔽：tick 收不掉的卡件，手工能收。
      if (path === '/tasks/expire' && req.method === 'POST') {
        const r = t.expireLeases(db, { now: Date.now() })
        return send(res, 200, { ok: true, ...r })
      }

      // POST /tasks/<id>/complete  {notify?:[agentId...], reason?}  认了（真写完库之后调）
      //
      // ⭐ 4.0（2026-11-18 用户定）：「你弄完了直接给系统说你弄完了，让系统去叫」。
      //    ⇒ `notify` 是 complete 的**参数**，不是另一个动作：调用方不该记得先 complete 再 notify，
      //      漏一步就没人被叫。通知只递话「你的永久层里可能有该加的东西，来自己看看」，
      //      **不代写**（永久层是谁的就该谁写）。
      //    ⚠️ 她不在就留着：通知不设过期，等她过来时一次性看到。
      const complete = path.match(/^\/tasks\/([^/]+)\/complete$/)
      if (complete && req.method === 'POST') {
        const body = await readBody(req) || {}
        const r = t.completeTask(db, {
          taskId: complete[1], now: Date.now(), note: body.note || '',
          notify: body.notify || [], reason: body.reason || null,
        })
        if (!r.ok) return send(res, 409, { ok: false, ...r })
        return send(res, 200, { ok: true, task: r.task, notices: r.notices })
      }

      // POST /tasks/<id>/fail  {token?, error, requeue?}
      const fail = path.match(/^\/tasks\/([^/]+)\/fail$/)
      if (fail && req.method === 'POST') {
        const body = await readBody(req) || {}
        const r = t.failTask(db, { taskId: fail[1], token: body.token ?? null, error: body.error || '', requeue: body.requeue === true, now: Date.now() })
        if (!r.ok) return send(res, r.status || 409, { ok: false, ...r })
        return send(res, 200, { ok: true, task: r.task, state: r.state })
      }

      // POST /tasks/<id>/cancel  {reason}
      const cancel = path.match(/^\/tasks\/([^/]+)\/cancel$/)
      if (cancel && req.method === 'POST') {
        const body = await readBody(req) || {}
        const r = t.cancelTask(db, { taskId: cancel[1], reason: body.reason || '', now: Date.now() })
        if (!r.ok) return send(res, 409, { ok: false, ...r })
        return send(res, 200, { ok: true, task: r.task })
      }

      // GET /tasks/notify/pending  看一眼有哪些待投的（**纯读，不领取、不改状态**）
      // ⚠️ 2026-11-18 拆成两条：看一眼不能算领取，否则查询动作本身会把通知锁走，
      //    把真正该投的插件挡在外面（验收脚本正是靠这条读状态的）。
      if (path === '/tasks/notify/pending') {
        return send(res, 200, {
          ok: true,
          pending: t.pendingNotifications(db, { limit: Number(url.searchParams.get('limit') || 20) }),
        })
      }
      // POST /tasks/notify/claim  {owner, limit}   **领取**（原子，返回带 notify_token 的记录）
      if (path === '/tasks/notify/claim' && req.method === 'POST') {
        const body = await readBody(req) || {}
        const owner = body.owner || req.headers['x-mem3-agent'] || null
        const got = t.claimNotifications(db, {
          limit: Number(body.limit || 20),
          owner: owner ? String(owner) : null,
        })
        return send(res, 200, { ok: true, claimed: got })
      }
      // POST /tasks/notify/<id>  {ok, error, errorCode, notifyToken}   报一次投递结果
      const notify = path.match(/^\/tasks\/notify\/(\d+)$/)
      if (notify && req.method === 'POST') {
        const body = await readBody(req) || {}
        const r = t.markNotified(db, Number(notify[1]), {
          ok: body.ok === true,
          error: body.error || null,
          errorCode: body.errorCode || null,
          notifyToken: body.notifyToken || null,
          now: Date.now(),
        })
        // 凭据对不上是**冲突**（409），不是成功：那一条已经被别人接手了。
        return send(res, r.ok ? 200 : 409, r)
      }
      // POST /tasks/notify/<id>/pause  {paused}   人工叫停／恢复（宿主坏了先别捶它）
      const notifyPause = path.match(/^\/tasks\/notify\/(\d+)\/pause$/)
      if (notifyPause && req.method === 'POST') {
        const body = await readBody(req) || {}
        const r = t.pauseNotification(db, Number(notifyPause[1]), body.paused !== false)
        return send(res, r.ok ? 200 : 404, r)
      }

      return send(res, 404, { ok: false, error: `没有这个任务接口：${req.method} ${path}` })
    }

    // ---- 做梦的「等人处理」清单（只读）----
    //
    // ⭐ 2026-11-26 加。这张表（`dream_pending`）原来**只有写、没有读的口**：
    //    `markPending` 往里记、`pendingIds` 在抽样时拿它过滤，可要"看看有哪些等着人办"
    //    只能直接开 mem.db 手写 SQL。后果很具体 —— 人看不见，就永远没人处理，
    //    而这张表存在的理由恰恰是"别让判定白耗复核额度"。
    //
    // ⚠️ 路径**不能写成 `/tasks/...`**：那一段的条件是 `path.startsWith('/tasks')`，
    //    写进去会被块尾那条 404 先吃掉（`/notices/*` 当年就这么栽过一次，见下面那段注释）。
    //    ⇒ 独立成 `/dream/pending`，跟 `/tasks` 平级。
    //
    // ⚠️ **只读**：清账（版本变了/已归档的待办）仍然只在 `applyDreamResult` 里做。
    //    一个 GET 不该改库 —— 否则"看一眼前缀"这个动作本身就会产生写入。
    if (path === '/dream/pending' && req.method === 'GET') {
      tasks.ensureTasks(db)
      const items = tasks.listDreamPending(db, { limit: Number(url.searchParams.get('limit') || 100) })
      return send(res, 200, {
        ok: true,
        count: items.length,
        items,
        howto: '这些是做梦判了 rewrite / merge / archive、但还没人处理的条目。'
          + '改正文走 POST /edit；归档确认后走 POST /tasks/<id>/apply 带 allowArchive:true。'
          + '处理后条目版本一变，这条待办会自动失效（清账在 apply 里做，本接口不改库）。',
      })
    }

    // ---- 系统通知：「你的永久层可能要加东西，来自己看看」----
    //
    // ⚠️ 这一段**必须独立于上面 `/tasks` 那个 if**（2026-11-18 实撞）：
    //    第一版写进了 `/tasks` 块里面，而块的条件是 `path.startsWith('/tasks')`
    //    ⇒ `/notices/*` 根本进不去，全都落到块尾那个 404。
    //    症状很迷惑：complete 回执里明明白白"留下 2 条通知"，查的时候永远是 0 条
    //    —— 因为写走了 complete（在 /tasks 里），读走的是另一条路（被 404 了）。
    //
    // ⚠️ 这几条口是给**收消息的那一方**和自己用的，不是给别人代写永久层的入口。
    //    她们怎么看到：`GET /notices/pending`（她进会话时系统喂给她的就是这份）。
    //    她看完调 `POST /notices/ack`。**她不在就留着**，不设过期。
    if (path === '/notices/pending') {
      const who = resolveEmotionAgent(req, new URL(req.url, 'http://x'), null)
      if (!who.ok) return send(res, who.status, { ok: false, code: who.code, error: who.error })
      tasks.ensureTasks(db)
      const items = tasks.pendingNotices(db, { agentId: who.agentId, limit: Number(url.searchParams.get('limit') || 20) })
      return send(res, 200, { ok: true, agentId: who.agentId, count: items.length, notices: items })
    }
    if (path === '/notices/ack' && req.method === 'POST') {
      const body = await readBody(req) || {}
      const who = resolveEmotionAgent(req, new URL(req.url, 'http://x'), body)
      if (!who.ok) return send(res, who.status, { ok: false, code: who.code, error: who.error })
      const r = tasks.ackNotices(db, { agentId: who.agentId, noticeId: body.id ?? null, now: Date.now() })
      return send(res, 200, { ok: true, agentId: who.agentId, ...r })
    }
    // 后台取「该叫但还没叫」的那批（系统去叫，叫完 mark）
    if (path === '/notices/undelivered') {
      tasks.ensureTasks(db)
      return send(res, 200, { ok: true, notices: tasks.undeliveredNotices(db, { limit: Number(url.searchParams.get('limit') || 20) }) })
    }
    {
      const noticeMark = path.match(/^\/notices\/(\d+)\/delivered$/)
      if (noticeMark && req.method === 'POST') {
        const body = await readBody(req) || {}
        tasks.markNoticed(db, Number(noticeMark[1]), { ok: body.ok !== false, now: Date.now() })
        return send(res, 200, { ok: true })
      }
    }

    // ---- 回升窗口（做梦「捞回来」那一层状态）----
    //
    // ⚠️ 这几条**必须独立于上面 `/tasks` 那个 if**（跟 `/notices` 同一个坑，别重犯）：
    //    那个块的条件是 `path.startsWith('/tasks')`，写进去就永远走不到，全落到块尾 404。
    if (path === '/revive' && req.method === 'GET') {
      const all = url.searchParams.get('all') === '1'
      return send(res, 200, {
        ok: true,
        activeOnly: !all,
        windows: revive.listRevive(db, {
          activeOnly: !all,
          limit: Number(url.searchParams.get('limit') || 100),
        }),
      })
    }
    if (path === '/revive/clear' && req.method === 'POST') {
      const body = await readBody(req) || {}
      if (body.id == null) return send(res, 400, { ok: false, code: 'no-id', error: '要给 id' })
      return send(res, 200, { ok: true, ...revive.clearRevive(db, { itemId: Number(body.id) }) })
    }
    if (path === '/revive/set' && req.method === 'POST') {
      const body = await readBody(req) || {}
      if (body.id == null) return send(res, 400, { ok: false, code: 'no-id', error: '要给 id' })
      const whoR = resolveEmotionAgent(req, new URL(req.url, 'http://x'), body)
      const r = revive.setRevive(db, {
        itemId: Number(body.id),
        days: body.days != null ? Number(body.days) : undefined,
        reason: body.reason || '',
        reviewer: (whoR.ok && whoR.agentId) || null,
      })
      return send(res, 200, { ok: true, ...r })
    }

    // ---- 情绪 v1（GAMYGDALA 评估模型）：⚠️ 已废弃，三个路由都没人调 ----
    //
    // ⚠️⚠️ 已废弃（2026-11-19 标记，**代码保留、不加新功能**）：本段以下三条路由
    //    `/emotion`、`/emotion/appraise`、`/emotion/goals` 在 4.0 里**没有任何调用方**：
    //      · 插件（host/plugin）、antigravity、codex 三条宿主 → 全走 `/emotion2/round`、`/emotion2/state`
    //      · 统一 MCP 的 `feel` 工具 → 走 `/emotion2/event`
    //      · 桌面端情绪页 → 还是 Mock 数据，没调过任何真接口
    //    实测（2026-11-19）：`data/日志/20261119.jsonl` 里这三个端点出现 **0 次**；
    //    但端点本身是活的（`GET /emotion` 回 200）。
    //
    // ⚠️ **为什么留着不删**：用户 2026-11-19 原话「加个已废弃就好了，现在我们这个代码太多了
    //    还是别乱删，万一有那个代码有用到这个接口就完了」。所以只加标记。
    //
    // ⚠️ **别被它骗了**（我 2026-11-19 就被骗过一回）：端点存在、回 200、注释里还写着
    //    「用的是 GAMYGDALA」—— 很容易被当成现役那条路。**现役的是下面 `/emotion2/*` 那一段**，
    //    情绪落点是每人一个 `<数据根>/emotion/<agentId>.db`。
    //
    // ⚠️ 这一套写的是 **v1 全局表**（`emo_state` / `emo_goals`，都在主库 `mem.db` 里），
    //    而显示层和注入层读的是 v2（`emo2_episodes` / `emo2_mood`，按 agent 分库）。
    //    所以**真调它 = 写进一个没人读的账本**（`index.mjs` 里 `/emotion2/event` 那段注释也这么写过）。
    //    现状：`emo_state` 0 行；`emo_goals` 5 行全是 `DEFAULT_GOALS`（`ensureEmotionTables` 会重建）。
    if (path === '/emotion') {
      const st = emotionState(db)
      // ⭐ 2026-11-01 加：最近的情绪轨迹（给做梦任务归纳「情感」用）
      //    情感是持久的、从反复出现的情绪里抽出来的；这里是它的原始素材。
      const since = Date.now() - Number(url.searchParams.get('days') || 7) * 86400000
      let trail = []
      try {
        trail = db.prepare(`
          SELECT ts, payload FROM events
          WHERE type = 'emotion' AND ts >= ?
          ORDER BY ts DESC LIMIT 200
        `).all(since).map((r) => {
          let p = {}
          try { p = JSON.parse(r.payload || '{}') } catch {}
          return { ts: r.ts, produced: p.produced || [], pad: p.pad || null }
        })
      } catch { /* events 表不在也不致命 */ }
      return send(res, 200, { ok: true, ...st, trail })
    }
    // ⚠️ 已废弃（2026-11-19）：手动报情绪事件的现役入口是 `POST /emotion2/event`（`feel` 工具走那条）。
    //    这条写的是 v1 全局表，真调了没人读。保留原因见本段开头。
    if (path === '/emotion/appraise' && req.method === 'POST') {
      const body = await readBody(req)
      // 例：{affectedGoals:[{name:"把活干成",congruence:-1}], likelihood:0.6, oldLikelihood:0.9, isIncremental:true}
      const r = appraise(db, body)
      const st = emotionState(db)
      // ⭐ 2026-11-01 改：原来只记「评估了几个目标」，等于没记。
      //    要记全：什么事、评出什么情绪、多强、评完之后 PAD 变成什么样 ——
      //    这是将来做梦任务归纳「持久情感」的唯一素材。
      logEventAs(db, 'emotion', {
        belief: {
          affectedGoals: (body?.affectedGoals || []).slice(0, 8).map((g) => ({ name: g.name, congruence: g.congruence })),
          likelihood: body?.likelihood,
          oldLikelihood: body?.oldLikelihood,
          note: typeof body?.note === 'string' ? body.note.slice(0, 120) : undefined,
        },
        produced: r.produced.slice(0, 8),
        pad: st.pad,
      })
      return send(res, 200, { ok: true, ...r, state: st })
    }
    // ⚠️ 已废弃（2026-11-19）：目标清单现在不存在 v2 对应物（v2 的情绪是片段队列，没有"目标"这个概念），
    //    所以这条**连替代入口都没有**。谁真要管目标，得先设计，别直接复活这条。
    if (path === '/emotion/goals') {
      if (req.method === 'POST') {
        const body = await readBody(req)
        if (!body.name) return send(res, 400, { error: 'name 必填' })
        const r = setGoal(db, body.name, body.utility, body.note)
        return send(res, 200, { ok: true, ...r, goals: listGoals(db) })
      }
      return send(res, 200, { ok: true, goals: listGoals(db) })
    }

    // ---- 三桶里的「永久层」：user（关于用户）／agent（关于我自己）----
    // 2026-11-01 用户定：物理独立库、不进主索引、不进遗忘曲线、不建向量、纯关键词检索。
    // 路由：/bucket/<user|agent>/<action>，action 省略时 POST=save、GET=list
    //
    // ⚠️ 3.1 起 agent 桶按 agent 分文件（见 lib/agents.mjs 文件头）：
    //    身份从 `?agentId=` 或请求头 `x-mem3-agent` 来，都不给就是默认 agent（lead，用存量 agent.db）。
    //    ⚠️ 别把这个 agentId 跟 /inject 的 `agent`（宿主 agentPreset 名）搞混，两个不是一回事。
    {
      const bm = path.match(/^\/bucket\/(user|agent)(?:\/(list|save|edit|versions|restore|budget|find|inject|supersede|stats))?$/)
      if (bm) {
        const which = bm[1]
        const action = bm[2] || (req.method === 'POST' ? 'save' : 'list')
        try {
          // ⭐⭐ 4.0（2026-11-18 实撞后补）：**谁能读写谁的永久层**。
          //
          // ⚠️ 修的什么（这是个真实事故，不是洁癖）：
          //    原来这一整段只有一句 `resolveAgent(req.headers, body.agentId || ?agentId)`，
          //    也就是「头里说是谁」和「参数里点名要看谁」，**后者无条件赢**。
          //    实测（改动前）：用 fish 的身份 `POST /bucket/agent/save?agentId=codex`
          //    ⇒ `{"ok":true,"agentId":"codex"}`，真的写进了 codex 的永久层。
          //    用户 2026-11-18 定的规矩是「别人的永久层得问她们自己」，
          //    后端那样等于谁都不用问。
          //
          // 现在的判据（跟 `/account/open`、`/agent/budget`、`/emotion2/*` 同一条）：
          //    · 只带头 ⇒ 只能是自己；
          //    · 用 `?agentId=` 点名别人 ⇒ 必须带内部凭条 `x-console-internal`（界面/管理端用）；
          //    · 什么都不带 ⇒ 拒（读也不许：那等于能读所有人的红线）。
          //
          // ⚠️ 为什么不复用 `resolveAgent` 的兜底：它"没有头就退回默认 agent"是给**读**用的兜底，
          //    在这个口上就变成"谁都能读写 unclaimed 的账"。写的方向宁严勿松，读同理 ——
          //    永久层里就是红线和人设，不该有匿名读。
          const qsAgent = String(url.searchParams.get('agentId') || url.searchParams.get('agent') || '').trim()
          const hdrRaw = String(req.headers['x-mem3-agent'] || '').trim()
          const tok = String(req.headers['x-console-internal'] || '')
          const expectTok = String(process.env.CONSOLE_INTERNAL_TOKEN || '')
          let agentId = ''
          if (qsAgent) {
            if (!expectTok || tok !== expectTok) {
              return send(res, 403, {
                ok: false, code: 'internal-token-required',
                error: '点名读写别人的永久层需要内部凭条（x-console-internal）；读写自己的只需 x-mem3-agent',
              })
            }
            agentId = normalizeAgentId(qsAgent)
            if (!isValidAgentId(agentId)) {
              return send(res, 400, { ok: false, code: 'invalid-agent-id', error: `?agentId= 算不出合法 id：${JSON.stringify(qsAgent)}` })
            }
          } else {
            const me = normalizeAgentId(hdrRaw)
            if (!hdrRaw || !isValidAgentId(me)) {
              return send(res, 400, {
                ok: false, code: 'no-identity',
                error: '永久层要有主人：要么带 x-mem3-agent（自己的），要么用 ?agentId= 加内部凭条（读写别人的）',
              })
            }
            agentId = me
          }

          // ⚠️ body 里的 agentId 一律不看（原来 `body.agentId || ?agentId` 那版就是这么漏的）
          if (action === 'save' && req.method === 'POST') {
            const body = await readBody(req)
            const r = buckets.save(which, body, agentId)
            return send(res, 200, { ok: true, bucket: which, agentId, ...r, stats: buckets.stats(which, agentId) })
          }

          // ---- 改一条 / 看版本史 / 恢复某一版（2026-11-18，架构 §5 三版规则）----
          //
          // ⚠️ 这三个口只改**自己**那一层的这一条（身份已在上面判过）。
          //    改会留旧版（最多两版），恢复也是"再改一次"（版本号继续 +1，不往回减）。
          if (action === 'edit' && req.method === 'POST') {
            const body = await readBody(req)
            if (body.id == null) return send(res, 400, { ok: false, code: 'id-required', error: 'edit 要带 id' })
            const r = buckets.update(which, body, agentId)
            if (!r.ok) return send(res, r.code === 'no-memo' ? 404 : 400, { ok: false, bucket: which, agentId, ...r })
            return send(res, 200, { ok: true, bucket: which, agentId, ...r, stats: buckets.stats(which, agentId) })
          }
          if (action === 'versions') {
            const id = Number(url.searchParams.get('id') || 0)
            if (!id) return send(res, 400, { ok: false, code: 'id-required', error: 'versions 要带 ?id=' })
            const r = buckets.versions(which, id, agentId)
            if (!r.ok) return send(res, 404, { ok: false, bucket: which, agentId, ...r })
            return send(res, 200, { ok: true, bucket: which, agentId, ...r })
          }
          if (action === 'restore' && req.method === 'POST') {
            const body = await readBody(req)
            const r = buckets.restore(which, { id: body.id, version: body.version }, agentId)
            if (!r.ok) {
              const code = r.code === 'no-memo' || r.code === 'no-such-version' ? 404 : 400
              return send(res, code, { ok: false, bucket: which, agentId, ...r })
            }
            return send(res, 200, { ok: true, bucket: which, agentId, ...r, stats: buckets.stats(which, agentId) })
          }
          if (action === 'find') {
            const q = url.searchParams.get('q') || ''
            const limit = Math.min(Number(url.searchParams.get('limit') || 20), 200)
            const items = buckets.find(which, q, { limit, agentId })
            return send(res, 200, { ok: true, bucket: which, agentId, q, count: items.length, items })
          }
          if (action === 'inject') {
            const maxChars = Number(url.searchParams.get('maxChars') || 0) || undefined
            return send(res, 200, { ok: true, bucket: which, agentId, ...buckets.renderInject(which, { maxChars, agentId }) })
          }
          // 这一层离预算还有多少、有没有条目被静默挤掉（用户 2026-11-18「超了别静默」）
          if (action === 'budget') {
            const id = url.searchParams.get('id')
            return send(res, 200, {
              ok: true, bucket: which, agentId,
              ...buckets.budgetReport(which, agentId, { id: id == null ? null : Number(id) }),
            })
          }
          if (action === 'supersede' && req.method === 'POST') {
            const body = await readBody(req)
            if (!body.id) return send(res, 400, { error: 'id 必填' })
            return send(res, 200, { ok: true, bucket: which, agentId, ...buckets.supersede(which, body.id, body.byId, agentId) })
          }
          if (action === 'stats') {
            return send(res, 200, { ok: true, bucket: which, agentId, ...buckets.stats(which, agentId) })
          }
          const items = buckets.list(which, { limit: Math.min(Number(url.searchParams.get('limit') || 500), 2000), agentId })
          return send(res, 200, { ok: true, bucket: which, agentId, count: items.length, items })
        } catch (e) {
          return send(res, 400, { ok: false, error: String(e.message || e) })
        }
      }
    }

    // ---- agent 清单（3.1）：谁在这台机器上有人设卡 ----
    if (path === '/agents') {
      // ⭐ 4.0：顺带把每个 agent 的注入预算报出来（前端"已用/预算"要靠它）
      const list = listAgents().map((a) => {
        const b = buckets.getInjectBudget(a.id)
        return { ...a, injectBudget: b.chars, injectBudgetSource: b.source }
      })
      return send(res, 200, { ok: true, default: DEFAULT_AGENT, agents: list })
    }

    // ---- 每个 agent 的注入预算（2026-11-18）----
    //
    // GET  /agent/budget?agent=<id>           读
    // POST /agent/budget  {agent?, chars}     设
    // POST /agent/budget  {agent?, reset:true} 恢复默认 8000
    //
    // ⭐ 用户定：「预算跟现在的 8000 统一，能自定义」。
    //
    // ⚠️ 谁能改：**只能改自己的**（`x-mem3-agent` 头认身份），
    //    或者管理端带内部凭条用 `?agent=` 指定别人 —— 跟开户那条路同一套规矩。
    //    ⚠️ 不能"不带身份就落到默认 agent"：那等于谁都能改 lead 的预算。
    if (path === '/agent/budget') {
      const qsAgent = url.searchParams.get('agent') || ''
      const hdr = String(req.headers['x-mem3-agent'] || '').trim()
      const tok = String(req.headers['x-console-internal'] || '')
      const expectTok = String(process.env.CONSOLE_INTERNAL_TOKEN || '')

      // ── 先定"改谁" ──
      let who = ''
      if (qsAgent) {
        // 管理端指定别人：必须带凭条
        if (!expectTok || tok !== expectTok) {
          return send(res, 403, {
            ok: false, code: 'internal-token-required',
            error: '用 ?agent= 读写别人的预算需要内部凭条（x-console-internal）',
          })
        }
        who = normalizeAgentId(qsAgent)
        if (!isValidAgentId(who)) {
          return send(res, 400, { ok: false, code: 'invalid-agent-id', error: `?agent= 算不出合法 id：${JSON.stringify(qsAgent)}` })
        }
      } else {
        // 没指定 ⇒ 只能是自己
        const me = normalizeAgentId(hdr)
        if (!hdr || !isValidAgentId(me)) {
          return send(res, 400, {
            ok: false, code: 'no-identity',
            error: '预算必须指定是谁的：要么带 x-mem3-agent（自己的），要么用 ?agent= 加内部凭条（管别人的）',
          })
        }
        who = me
      }

      if (req.method === 'GET') {
        return send(res, 200, { ok: true, agentId: who, ...buckets.getInjectBudget(who) })
      }
      if (req.method !== 'POST') return send(res, 405, { ok: false, error: '只支持 GET / POST' })

      const body = await readBody(req) || {}
      try {
        if (body.reset === true) {
          return send(res, 200, { ok: true, agentId: who, reset: true, ...buckets.clearInjectBudget(who), ...buckets.getInjectBudget(who) })
        }
        const r = buckets.setInjectBudget(who, body.chars)
        return send(res, 200, { ok: true, agentId: who, ...r, ...buckets.getInjectBudget(who) })
      } catch (e) {
        // ⚠️ 参数不合法要回 400 并说清范围 —— 别让调用方自己猜边界
        return send(res, 400, {
          ok: false, code: 'bad-budget', error: String(e?.message || e),
          range: { min: buckets.BUDGET_MIN, max: buckets.BUDGET_MAX, default: buckets.DEFAULT_AGENT_BUDGET },
        })
      }
    }

    // ---- 开户：给一个新 agent 建永久层（2026-11-17 用户定）----
    //
    // ⭐ 为什么要有这个口（不是"顺手自动建"）：
    //    用户定的是「领卡的时候一起给永久层」，而且**必须显式领**
    //    （选项：「必须显式调一次 open_account」）。自动建的后果是
    //    "谁把名字拼错一个字就多出一份永久层"，而且没人知道自己开过。
    //
    // ⚠️ 幂等：同一个 agent 反复调只回 `created:false`，不会清空已有内容。
    //    ⚠️ 绝不清空：这是"建库"，不是"重置"。真要重置是另一个动作、要人点头。
    // ⚠️ 身份：从 `x-mem3-agent` 取（插件代报的宿主身份），
    //    不接受 body 里自己填一个 —— 那等于谁都能给自己或别人开户。
    //    例外：`?agent=` 显式给（仅供界面/管理端用，且要在文档里标出来）。
    if (path === '/account/open' && req.method === 'POST') {
      // ⚠️⚠️ 身份**只认 `x-mem3-agent` 头**（2026-11-17 实撞：第一版还吃了 body.agentId，
      //    于是谁都能给别人开户/建库 —— 验收里 `{"agentId":"stolen"}` 真建出了 stolen.db）。
      //    那个头由**宿主插件**代报（AI 改不了），是这条链上唯一可信的身份来源。
      //    显式 `?agent=` 只给界面/管理端用，且必须同时带管理凭条（下面判）。
      const body = await readBody(req) || {}
      const qsAgent = url.searchParams.get('agent')
      const rawHeader = String(req.headers['x-mem3-agent'] || '').trim()
      let who = ''
      if (qsAgent) {
        // 管理端显式指定：必须带内部凭条（与控制面同一条），否则等于任何人可代开
        const tok = String(req.headers['x-console-internal'] || '')
        const expect = String(process.env.CONSOLE_INTERNAL_TOKEN || '')
        if (!expect || tok !== expect) {
          return send(res, 403, {
            ok: false, code: 'internal-token-required',
            error: '用 ?agent= 指定别人开户需要内部凭条（x-console-internal）；agent 自己开户只带 x-mem3-agent 即可',
          })
        }
        // ⚠️⚠️ 凭条对了就只认 `?agent=`，**不再要求管理者自己也带身份头**
        //    （2026-11-17 gpt 第四轮第 4 条：带了有效凭条仍回 400 no-identity）。
        //    理由：管理者是个操作者，不是"某个 agent" —— 要求它自己也带身份头，
        //    等于规定"只有 agent 才能当管理者"，而界面/脚本型管理端根本没有身份头。
        //    凭条才是这条路的凭据（见 `docs\接口示例-第一批.md` 第 7 节：凭条证明"经控制面进来"）。
        who = normalizeAgentId(qsAgent)
        if (!who || !isValidAgentId(who)) {
          return send(res, 400, {
            ok: false, code: 'invalid-agent-id',
            error: `?agent= 算不出合法的 agent id：${JSON.stringify(qsAgent)}（要求小写字母开头，含小写字母/数字/短横/下划线，≤ 48 位）`,
          })
        }
      } else if (!rawHeader) {
        // ⚠️⚠️ 没有身份头 ⇒ **拒绝**，不许落到 `unclaimed` 里建库。
        //    第一版让 `resolveAgent` 兜到默认值，结果"什么都没带"也能建出一个 `agent.db`
        //    —— 那个库从此没有任何 agent 认领，而且没人知道自己建过。
        //    `resolveAgent` 的兜底是给"读"用的（读不到就当默认），**开户是写**，
        //    写的方向必须宁严勿松。
        return send(res, 400, {
          ok: false, code: 'no-identity',
          error: '开户必须有身份：请带 x-mem3-agent 头（由宿主插件代报，不是自己填的）',
        })
      }
      // ⚠️⚠️ 有头不等于有身份（2026-11-17 gpt 第四轮第 3 条）：
      //    `x-mem3-agent: !!!` 非空但**归一化之后是空串** ⇒ 原来 `resolveAgent`
      //    一路兜到默认值 `unclaimed`，真的建出一个 `unclaimed.db`。
      //    "非空"这条判据只挡得住"什么都没带"，挡不住"带了个垃圾"。
      //    ⇒ 写入口要判的是**算出来的 id 合不合法**，不是"原始串非空"。
      if (!who) {
        if (!normalizeAgentId(rawHeader)) {
          return send(res, 400, {
            ok: false, code: 'invalid-agent-id',
            error: `x-mem3-agent 算不出合法的 agent id：${JSON.stringify(rawHeader)}（要求小写字母开头，含小写字母/数字/短横/下划线）`,
          })
        }
        who = resolveAgent(req.headers, null)
      }
      // ⚠️ body 里的 agentId **一律不看**（它有 `??` 之前那版就是这么漏的）
      const existedBefore = agentDbExists(who)
      // 真正建库：open('agent', who) 会建目录 ＋ 建表
      const adb = buckets.open('agent', who)
      // 建完立刻确认表在（"打开了但没表"是 node:sqlite 的静默失败模式之一）
      // ⚠️ 表名叫 `memos`，不叫 `buckets` —— `buckets.mjs` 是模块名，库里的表是 memos。
      let topics = 0
      try {
        const r = adb.prepare('SELECT COUNT(*) AS n FROM memos').get()
        topics = Number(r && r.n) || 0
      } catch (e) {
        return send(res, 500, { ok: false, error: `永久层建好了但读不到表：${String(e.message || e)}` })
      }
      return send(res, 200, {
        ok: true,
        agentId: who,
        created: !existedBefore,
        db: agentDbPath(who),
        buckets: topics,
        note: existedBefore ? '这个 agent 本来就有永久层，原样保留（没有清空）' : '新建空白永久层',
      })
    }

    // ---- 体检：对应 2.0 的 状态.mjs ----
    // ⭐ 检查常驻层水位（core+topics 硬限 8000 字符）、memento 桶、备份落后、以及库自身健康
    if (path === '/checkup') {
      const r = runCheckup(db)
      if (req.method === 'POST' || url.searchParams.get('touch') === '1') touch('最后体检')
      return send(res, 200, r)
    }
    // ---- 维护提醒：对应 2.0 的 提醒.mjs ----
    if (path === '/remind') {
      const reset = url.searchParams.get('reset') !== '0'
      // ⚠️ 先取 due，再生成文本 —— remindText 会重置倒计时，顺序反了 due 就变空（我踩过）
      const due = dueList()
      const text = remindText('API', { reset })
      return send(res, 200, {
        ok: true, due, text,
        rules: RULES.map(r => ({ key: r.key, label: r.label, hours: r.hours, how: r.how })),
        note: text ? null : '没有到期的维护项',
      })
    }

    // ---- 热度 / 强度：**两个维度分开显示**（用户 2026-10-31 定）----
    //   ① 读过几次（简单计数，等价 2.0 的 recall_count）
    //   ② 记忆强度（FSRS 稳定性：读得越勤越难忘，含遗忘曲线）
    //   ⚠️ 这俩是两回事，别混成一个"热度"
    if (path === '/heat') {
      const limit = Math.min(Number(url.searchParams.get('limit') || 20), 200)
      return send(res, 200, {
        ok: true,
        stats: heatStats(db),
        ranking: heatRanking(db, limit),
        explanation: {
          读过几次: 'readTimes / readCount：纯计数，对应 2.0 的 recall_count。读得多＝我用得多。',
          记忆强度: 'stability / strength：FSRS 稳定性，读得越勤越难忘（单位=天）。和"读了几次"不是一回事。',
          还记得概率: 'recallNow：按遗忘曲线算的当前可提取性（0~1）。',
        },
      })
    }

    // ---- 遗忘曲线：单条 / 全库概览 ----
    if (path === '/forgetting') {
      const id = url.searchParams.get('id')
      if (id) {
        // ⚠️ 2026-11-02 分库：按 id 查遗忘曲线也要跨库挑连接，
        //    否则交接条目永远是 404（跟 /card 之前一样的病）
        const found = findByIdEitherDb({ db, handoverDb }, id)
        if (!found.row) return send(res, 404, { error: '没有这条' })
        const fdb = found.name === 'handover.db' ? handoverDb : db
        const row = fdb.prepare('SELECT * FROM heat WHERE item_id = ?').get(Number(id))
        const item = fdb.prepare('SELECT id,title,category,read_count,read_at FROM items WHERE id = ?').get(Number(id))
        const days = (url.searchParams.get('days') || '1,7,30,90,180').split(',').map(Number).filter(n => n > 0)
        return send(res, 200, {
          ok: true, item,
          readCount: item.read_count || 0,
          curve: forgettingCurve(row, { days }),
        })
      }
      // 全库：有稳定性数据的那些，按"快忘记"排序
      const rows = db.prepare(`
        SELECT h.*, i.title, i.category, i.read_count FROM heat h JOIN items i ON i.id = h.item_id
        WHERE h.stability > 0 AND i.status != 'archived'
        ORDER BY h.last_review ASC LIMIT 50
      `).all()
      const list = rows.map(r => ({
        id: r.item_id, title: r.title, category: r.category,
        readCount: r.read_count || 0,
        ...forgettingCurve(r, { days: [] }),
      }))
      return send(res, 200, {
        ok: true, count: list.length,
        note: '按「最快忘记」排序（last_review 最早的在前）。没被读过的条目没有稳定性数据，不在列表里。',
        items: list,
      })
    }

    // ---- 多维度检索：一次返回 related / diverse / recent / 同类 四组 ----
    // 用法：POST {query, perGroup?, category?}  或 GET ?q=&perGroup=
    if (path === '/multi') {
      const body = req.method === 'POST' ? await readBody(req) : {}
      const q = String(body.query || url.searchParams.get('q') || '').trim()
      if (!q) return send(res, 400, { error: 'query 必填' })
      const perGroup = Math.min(Number(body.perGroup || url.searchParams.get('perGroup') || 5), 20)
      const categoryHint = body.category || url.searchParams.get('category') || null
      // ⭐ 分域：默认只查记忆
      const domain = body.domain || url.searchParams.get('domain') || 'memory'
      const r = await searchMulti(db, q, { perGroup, categoryHint, domain })
      logEventAs(db, 'multi', { q: q.slice(0, 60), perGroup, took: r.tookMs, domain })
      return send(res, 200, { ...r, domain })
    }

    // ---- 第二层：卡片（完整摘要 + 附件清单 + 时间表，**不给正文**）----
    if (path === '/card') {
      // ⚠️ 2026-11-02 分库：按 id 查卡片要**先主后交接**，否则交接条目一律 404
      //    （实测：/get 1963 能读，/card 1963 返回「没有这条」——同一件事两个答案）
      const cid = url.searchParams.get('id')
      const found = cid != null ? findByIdEitherDb({ db, handoverDb }, cid) : null
      const cdb = found?.name === 'handover.db' ? handoverDb : db
      const r = cardItem(cdb, {
        // 给了 id 就用刚定位到的那条，别让 cardItem 再用主库连接重新找一遍
        id: cid != null ? found?.row?.id : undefined,
        rel: url.searchParams.get('rel'),
        title: cid == null ? url.searchParams.get('title') : undefined,
        category: url.searchParams.get('category'),
      })
      if (!r) return send(res, 404, { error: '没有这条' })
      return send(res, 200, { ...r, db: found?.name || 'mem.db' })
    }

    // ---- 老条目：主动发现过期的记忆 ----
    // 用法：/stale?limit=20&days=180&category=xxx   —— 按 mtime 升序，最老的在前
    if (path === '/stale') {
      const limit = Math.min(Number(url.searchParams.get('limit') || 20), 500)
      const days = url.searchParams.get('days')
      const category = url.searchParams.get('category')
      // ⭐ 分域：默认只查记忆
      const domain = url.searchParams.get('domain') || 'memory'
      // ⚠️ 2026-11-02 分库：过期条目也要按域选库
      const sdb = dbForDomain({ db, handoverDb }, domain).db
      const items = listStale(sdb, {
        limit, category: category || null,
        days: days != null ? Number(days) : null,
        includeArchived: url.searchParams.get('archived') === '1',
        domain,
      })
      return send(res, 200, {
        ok: true, count: items.length, domain,
        note: '按日期升序（最老在前）。ageDays＝距今天数；这些是"可能已经过期、值得去核一遍"的条目。',
        items,
      })
    }

    // ---- 写：新增/更新一条（等价 2.0 的 记.mjs）----
    if (path === '/save' && req.method === 'POST') {
      const body = await readBody(req)
      // ⚠️ 2026-11-02 分库：/save 也是写入口，domain=handover 必须落交接库
      //    （跟 /remember、目录树的「写」走同一条规矩：域决定库，不是调用方记得就说）
      let sdb = db
      if (String(body.domain || '') === 'handover') {
        if (!handoverDb) return send(res, 503, { ok: false, error: '交接库没打开，暂时写不了交接' })
        sdb = handoverDb
      }
      const r = await saveItem(sdb, body)
      // ⚠️ 必须显式失效：两个缓存都只按「条数变化」判断重建，
      // 更新一条时条数不变 ⇒ 不失效就会一直用旧向量/旧 BM25（2026-10-31 实测踩到）
      // dryRun 时什么都没写，不必失效（省一次全量重建）
      if (r.dryRun !== true) { invalidateCache(); invalidateBM25() }
      // ---- 第 6 步：写入时建链（6.4）----
      // same_incident 由 **Lead 判**（写的那一刻就知道它跟哪些条目是同一次事故/同一个坑），
      // 不额外调模型；调用方传 links:[{id, kind}] 即可。建链失败不该让保存失败。
      let linked = 0
      try {
        const newId = r.id ?? r.item?.id
        if (newId != null && Array.isArray(body.links)) {
          for (const l of body.links) {
            // ⚠️ 建链落在**条目所在的那个库**（写交接时链在交接库，写主库时在主库）
            if (l && l.id != null) linked += addLink(sdb, newId, l.id, String(l.kind || 'same_incident'))
          }
        }
      } catch (e) { /* ignore */ }
      return send(res, 200, { ok: true, ...r, linked })
    }

    // ---- 真删（2026-10-31 加）：默认 dryRun，必须带 confirm:true 才动手 ----
    if (path === '/remove' && req.method === 'POST') {
      const body = await readBody(req)
      // ⚠️ 2026-11-02 分库：删交接条目要用交接库连接
      const rdb = body.id != null && findByIdEitherDb({ db, handoverDb }, body.id).name === 'handover.db' ? handoverDb : db
      const r = removeItem(rdb, body)
      if (r.dryRun !== true) { invalidateCache(); invalidateBM25() }
      return send(res, 200, r)
    }

    // ---- 多条合一（2026-10-31 加）：默认 dryRun，必须带 dryRun:false 才动手 ----
    if (path === '/consolidate' && req.method === 'POST') {
      const body = await readBody(req)
      const r = await consolidateItems(db, body)
      if (r.dryRun !== true) { invalidateCache(); invalidateBM25() }
      return send(res, 200, r)
    }

    // ---- 填表式写入：只给 text，域／类目／标题／判重全由后端定 ----
    if (path === '/remember' && req.method === 'POST') {
      const body = await readBody(req)
      // ⚠️ 2026-11-02 修（分库后实测到的真漏洞）：
      //    交接已经搬到**独立的 handover.db**，但这条路还在往 mem.db 写 ——
      //    于是 `mem3 remember --domain=handover` 出来的条目躺在主库里、域却是 handover，
      //    分库等于被绕过去了（目录树说交接 115 条，主库里还藏着别的）。
      //    规矩：**域是 handover 就走交接库**，跟目录树写交接用同一条路。
      //
      // ⭐ 4.0（2026-11-17）：作者由**请求头**决定，不从 body 认。
      //    body.authorId 谁都能填，等于允许给他人署名（架构 §3 明令避免）。
      const author = resolveAuthor(req.headers)
      const withAuthor = (payload) => ({
        ...payload,
        authorId: author.id || undefined,
        authorName: author.name || undefined,
      })
      const dom = body && (body.domain || body['域'])
      // ⭐ 2026-11-19：交接**必须带工作区**——类目就是工作区归属（`交接\<工作区>`）。
      //    用户原话：「交接要分开别所有人的放一起」「交接要按照工作区分开」。
      //    ⚠️ 工作区**只从请求头／body 的 workspace 拿**，不从类目反推：
      //      反推只能拿到旧数据里的错值（裸「交接」一个工作区都没说）。
      const workspace = String(body.workspace || body.ws || body['工作区']
        || req.headers['x-console-workspace'] || '').trim()
      if (dom === 'handover') {
        if (!handoverDb) {
          return send(res, 503, { ok: false, error: '交接库没打开，暂时写不了交接（主库不受影响）' })
        }
        const r = await remember(handoverDb, { ...withAuthor(body), workspace })
        invalidateCache()
        invalidateBM25()
        return send(res, 200, { ...r, table: 'items@handover.db(handover)', author: author.id || null })
      }
      const r = await remember(db, withAuthor(body))
      invalidateCache()
      invalidateBM25()
      return send(res, 200, { ...r, author: author.id || null })
    }

    // ══════════════════════════════════════════════════════════════
    // 竞争档：专门用来写 / 搜那一片短期记忆（2026-11-02 用户定）
    //   设计正本见 lib/pool.mjs 文件头：走「工作区＋事件类别」过滤，
    //   不用语义向量；无标题只有正文；事件类别是六种受控枚举。
    // ══════════════════════════════════════════════════════════════

    // 搜：GET /pool?workspace=<workspace>&kind=rule&q=…&limit=5&legacy=1&date=0
    //   不带 kind ⇒ 该工作区的全部六类（按热度、再按进入时间排）
    //   ⭐ 2026-11-15：q 里带「昨天/11月9日/最近3天」会自动按 event_at 过滤（date=0 关掉）
    if (path === '/pool' && req.method !== 'POST') {
      try {
        const r = poolSearch(db, {
          workspace: url.searchParams.get('workspace') || '',
          kind: url.searchParams.get('kind') || '',
          q: url.searchParams.get('q') || '',
          limit: url.searchParams.get('limit') || 5,
          legacy: url.searchParams.get('legacy') === '1',
          date: url.searchParams.get('date') ?? undefined,
        })
        if (r.ok !== false && r.items && r.items.length) {
          logEventAs(db, 'pool_hit', {
            q: r.q || null, workspace: r.workspace, kind: r.kind,
            ids: r.items.slice(0, 10).map(x => x.id),
            session: url.searchParams.get('session') || null,
          })
        }
        return send(res, r.ok === false ? 400 : 200, r)
      } catch (e) {
        return send(res, 400, { ok: false, error: String(e && e.message) })
      }
    }

    // 写：POST /pool { workspace, kind, body, by?, dryRun? }
    //   ⚠️ 只收这三格＋正文：没有标题（title 传了也忽略）、进入时间后端填。
    if (path === '/pool' && req.method === 'POST') {
      try {
        const body = await readBody(req)
        // ⭐ 4.0 署名（2026-11-19 补）：作者**只认请求头**，跟 `/remember` 同一条规矩。
        //    ⚠️ 这条路原来压根没取过头 ⇒ `author_id`/`author_name` 恒为 null，
        //      三家共用一个池子却分不出谁写的（实测：写 1199 条里 1198 条旧条目有作者，
        //      新写的这条没有）。回执里也带上，免得"写成功"看不出署名落没落。
        const author = resolveAuthor(req.headers)
        const r = poolWrite(db, {
          ...body,
          by: body.by || 'agent',
          authorId: author.id || null,
          authorName: author.name || null,
        })
        if (r.ok === false) return send(res, 400, r)
        if (body.dryRun !== true) {
          invalidateCache()
          invalidateBM25()
          logEventAs(db, 'pool_write', { id: r.id, kind: r.kind, workspace: r.workspace, session: body.session || null, author: author.id || null })
        }
        return send(res, 200, { ...r, author: author.id || null })
      } catch (e) {
        return send(res, 500, { ok: false, error: String(e && e.message) })
      }
    }

    // 体检：GET /pool/stats —— 每个「工作区 × 事件类别」多少条，存量还有多少没归格
    if (path === '/pool/stats') {
      try { return send(res, 200, poolStats(db)) } catch (e) { return send(res, 500, { ok: false, error: String(e && e.message) }) }
    }

    // ⭐⭐ 2026-11-03 新加：GET /buffer —— 缓冲区（实时热度 < sinkPct 的待消化条目）
    //    为什么需要这个口：/pool 的 where 写死了 `tier='dynamic'`，而缓冲区条目标签是 `buffer`
    //    ⇒ 子代理拿作业单去 /pool 拉料，**一条都拉不到**。这是"该消化了但拿不到素材"的死结。
    //
    //    ⚠️⚠️ 2026-11-09 修：这个口原来自己也犯了同一个错，**恒回 0 条**。
    //       它筛的是 `COALESCE(h.heat_pct,0) < sinkPct` —— heat_pct 是**上次结算存的静态值**，
    //       不会自己掉；而"在不在缓冲区"看的是 decayedPct 算出来的**实时值**。
    //       实测：全库 heat_pct 最小 40（一条 <30 都没有），同一刻实时值 <30 的有 291 条。
    //       ⇒ 纸条说"该消化了"，取料口一条都拉不到。现在改走 lifecycle.realtimeSunk()，
    //         跟 scan() 的判据逐字同源，不再各写一套 SQL。
    //
    //    用法（就是子代理消化时的取料口）：
    //      GET /buffer                  → 按「工作区 × 事件类别」分组的总览（先看有多少、分成几桶）
    //      GET /buffer?ws=<workspace>&kind=pitfall → 取某一桶的全部条目正文
    //      GET /buffer?limit=50         → 限制条数（默认全给，按桶内进入时间正序＝事情发生的顺序）
    if (path === '/buffer') {
      try {
        const ws = String(url.searchParams.get('ws') || url.searchParams.get('workspace') || '')
        const kind = String(url.searchParams.get('kind') || '')
        const limit = Math.max(1, Math.min(500, Number(url.searchParams.get('limit') || 0)) || 500)
        const sinkPct = lifecycle.DEFAULTS.sinkPct

        // 缓冲区全集（只含竞争档＝还没消化的；静态层永远不进）
        const sunk = lifecycle.realtimeSunk(db, { sinkPct })

        // 总览：分组计数（子代理先看这个，决定一次消化哪一桶）
        if (!ws && !kind && url.searchParams.get('all') !== '1') {
          const map = new Map()
          for (const it of sunk) {
            const k = it.workspace + '\u0000' + it.kind
            let g = map.get(k)
            if (!g) { g = { workspace: it.workspace || '(空)', kind: it.kind || '(空)', n: 0, first_at: null, last_at: null }; map.set(k, g) }
            g.n++
            if (it.event_at != null) {
              if (g.first_at == null || it.event_at < g.first_at) g.first_at = it.event_at
              if (g.last_at == null || it.event_at > g.last_at) g.last_at = it.event_at
            }
          }
          const groups = [...map.values()].sort((a, b) => b.n - a.n)
          const total = groups.reduce((s, g) => s + g.n, 0)
          return send(res, 200, {
            ok: true, total, sinkPct, full: total >= lifecycle.DEFAULTS.refineNoteCount,
            need: lifecycle.DEFAULTS.refineNoteCount,
            groups,
            howto: '先挑一组（n 最大的那组）→ 带 ?ws=&kind= 再请求一次拿正文 → 交给子代理消化。',
          })
        }

        // 明细：某一桶的全部正文。
        // ⚠️ 按 event_at **正序**（早的在前）—— 消化要看"事情怎么一步步发生的"，
        //    倒序是"最近在干什么"用的，这里不能照抄 poolSearch 的排法。
        const list = sunk
          .filter(it => (!ws || it.workspace === ws) && (!kind || it.kind === kind))
          .sort((a, b) => (a.event_at || 0) - (b.event_at || 0) || a.id - b.id)
          .slice(0, limit)
          .map(it => ({
            id: it.id, workspace: it.workspace, kind: it.kind, body: it.body,
            event_at: it.event_at, heat: it.heat,
          }))
        return send(res, 200, {
          ok: true, count: list.length, workspace: ws || null, kind: kind || null, sinkPct,
          items: list,
          ask: '这一桶是同一件事的一串记录。请判断：能抽出规律 → 给一条≤40字祈使句；只是具体事件 → 合并成一段按时间叙述。输出 JSON：{kind:"rule"|"event", title, body, covers:[ids], drop:[ids], why}',
        })
      } catch (e) {
        return send(res, 500, { ok: false, error: String(e && e.message) })
      }
    }

    // ⭐ 2026-11-03 新加：POST /buffer/digested —— 子代理交回来的消化结果落库
    //    ⚠️ 这是**唯一**让缓冲区条目离开缓冲区的口。三种处置：
    //      keep=rule  → 抽规律：新条目进永久层（inject_kind='always'），原料按 superseded 归档
    //      keep=event → 拼事件：新条目进静态层（tier='hot'），原料按 superseded 归档
    //      keep=garbage → 垃圾：原料直接 archived（用户原话「消化不了就当拉屎拉掉」）
    //    ⚠️ 源条目**都不真删**（status=superseded/archived），audit 留痕，随时可回。
    if (path === '/buffer/digested' && req.method === 'POST') {
      try {
        const body = await readBody(req)
        const ids = Array.isArray(body.ids) ? body.ids.map(Number).filter(Number.isFinite) : []
        const keep = String(body.keep || 'event')
        const dry = body.dryRun !== false
        if (!ids.length) return send(res, 400, { ok: false, error: 'ids 不能为空' })
        if (!['rule', 'event', 'garbage'].includes(keep)) {
          return send(res, 400, { ok: false, error: "keep 只能是 rule / event / garbage" })
        }
        const rows = db.prepare(`SELECT id, workspace_key, event_kind, category, body FROM items WHERE id IN (${ids.map(() => '?').join(',')})`).all(...ids)
        if (rows.length !== ids.length) {
          return send(res, 400, { ok: false, error: `按 id 只找到 ${rows.length} 条（给了 ${ids.length} 个）` })
        }
        if (dry) {
          return send(res, 200, {
            dryRun: true, keep, ids,
            wouldWrite: keep === 'garbage' ? null : { title: body.title || '', category: body.category || '(缺，真做会 400)', bodyChars: [...String(body.body || '')].length },
            wouldMark: { source: keep === 'garbage' ? 'archived' : 'superseded', ids },
            note: '预览。要真做请再发一次并带 dryRun:false',
          })
        }
        // 真做
        // ⚠️ 类目必须落在**已存在的类目**里（saveItem 不会替你建）。
        //    "放进哪个类目"由 Lead 显式给 —— 见下面那段注释，不许任何默认值蒙混。
        let newId = null
        if (keep !== 'garbage') {
          // ⚠️ 2026-11-03 用户纠正：**"放哪"是我（Lead）的决定，不是子代理的**。
          //    子代理只负责把料嚼碎、给出草稿；落哪一层 / 哪个类目 / 什么标题，由我验收时拍板。
          //    ⇒ 这个口**必须显式给 category**，不给就 400 —— 不许它自己猜、也不许我给个默认蒙混过去。
          //    （之前默认 `rows[0].event_kind` 会 400，改成默认 '方法论' 又变成"系统替我决定"，两样都不对。）
          const cat = String(body.category || '').trim()
          if (!cat) {
            return send(res, 400, {
              ok: false,
              error: '缺 category —— 「放进哪个类目」必须由 Lead 显式决定，不许子代理自己定。',
              hint: '先跑 mem3.mjs list categories 看现有类目；类目不存在要显式传 createCategory:true 并说明为什么新建。',
              existingCategories: db.prepare('SELECT name FROM categories ORDER BY name').all().map(x => x.name),
            })
          }
          const catExists = db.prepare('SELECT 1 FROM categories WHERE name=?').get(cat)
          if (!catExists && body.createCategory !== true) {
            return send(res, 400, {
              ok: false,
              error: `类目「${cat}」不存在。要新建请显式传 createCategory: true。`,
            })
          }
          // ⭐ 2026-11-16 修：以前 `createCategory: true` 只过了上面那道门禁、**从不真建类目** ——
          //    两处都不管：① index 不把它传给 saveItem（saveItem 的类目检查查的是 **items 表**，不是 categories 表
          //    ⇒ 只有 items 里有人用过才算"存在"，新类目一律被它抛错）；
          //    ② 全后端只有 pool.mjs 的 ensurePoolCategory 会往 categories 表插行，那是竞争档专用。
          //    ⇒ 结果：条目写进去了、items.category 有值，但 categories 表查不到 ⇒ categorySeq 返 null
          //    ⇒ 导出目录显示「第 ? 类」。（2026-11-16 消化时实撞：7 簇落进两个未登记类目，事后手工补的。）
          //    现在：显式 createCategory:true ⇒ 传给 saveItem，并且**写成功之后**补一行 categories，
          //    seq 取 MAX+1（编号一旦定了不许重排）。先写条目再补行 ⇒ 条目写失败时不会留下空类目。
          const needCreateCat = !catExists && body.createCategory === true
          const created = await saveItem(db, {
            title: String(body.title || '').slice(0, 120),
            body: String(body.body || ''),
            category: cat,
            createCategory: body.createCategory === true,
            domain: 'memory',
            // rule → 永久层（每轮注入）；event → 静态层（hot）
            inject_kind: keep === 'rule' ? 'always' : 'none',
            tier: keep === 'rule' ? 'dynamic' : 'hot',
            source: 'digest',
            by: body.by || 'lead',
            note: `消化 ${rows.length} 条：` + rows.map(r => '#' + r.id).join(', '),
          })
          newId = created.id
          if (needCreateCat) {
            const nextSeq = (db.prepare('SELECT COALESCE(MAX(seq),0) m FROM categories').get().m || 0) + 1
            db.prepare('INSERT INTO categories (seq, name, description, created_at) VALUES (?,?,?,?)')
              .run(nextSeq, cat, String(body.categoryNote || `（${new Date().toLocaleDateString('zh-CN')} 消化落库时新建）`), Date.now())
            logEventAs(db, 'category', { name: cat, seq: nextSeq, why: 'buffer/digested createCategory' })
          }
        }
        const mark = db.prepare("UPDATE items SET status = 'superseded' WHERE id = ?")
        const arch = db.prepare("UPDATE items SET status = 'archived' WHERE id = ?")
        const done = []
        for (const r of rows) {
          try {
            const st = keep === 'garbage' ? arch : mark
            st.run(r.id)
            done.push(r.id)
          } catch { /* 单条失败不影响其它 */ }
        }
        if (newId) {
          // 链：新条目 ↔ 各源条目（kind=abstract_of 或 same_incident）
          try {
            for (const r of rows) addLink(db, newId, r.id, keep === 'rule' ? 'abstract_of' : 'same_incident')
          } catch { /* 链失败不致命 */ }
        }
        invalidateCache(); invalidateBM25()
        logEventAs(db, 'digest', { keep, ids: done, target: newId })
        return send(res, 200, {
          ok: true, dryRun: false, keep, newId, marked: done,
          note: keep === 'garbage'
            ? `已把 ${done.length} 条当垃圾归档（没删，audit 留痕）`
            : `已写成 #${newId}；源条目 ${done.length} 条置 superseded（没删，可回）`,
        })
      } catch (e) {
        return send(res, 500, { ok: false, error: String(e && e.message) })
      }
    }

    // ══ Marvis 任务队列（2026-11-03 用户定）══════════════════════════
    // 派活：POST /marvis/pack { limit?, category?, dryRun? } —— 从待提炼（buffer/hot）打一个任务包写进 inbox
    if (path === '/marvis/pack' && req.method === 'POST') {
      try {
        const body = await readBody(req)
        const r = packQueued(db, { limit: body.limit, category: body.category, dryRun: body.dryRun })
        return send(res, r.ok ? 200 : 400, r)
      } catch (e) { return send(res, 500, { ok: false, error: String(e && e.message) }) }
    }
    // 队列状态：GET /marvis/status —— inbox 几批待处理、outbox/done 几批待验收
    if (path === '/marvis/status') {
      try { return send(res, 200, queueStatus(MARVIS_ROOT)) } catch (e) { return send(res, 500, { ok: false, error: String(e && e.message) }) }
    }
    // 读回一批结果：GET /marvis/result?batch=YYYY-MM-DD-NNN
    if (path === '/marvis/result') {
      const batch = url.searchParams.get('batch')
      if (!batch) return send(res, 400, { ok: false, error: 'batch 必填' })
      return send(res, 200, readResult(batch, MARVIS_ROOT))
    }

    // ══════════════════════════════════════════════════════════════
    // 目录树（2026-11-02 用户定）：像资源管理器一样进出目录、填表
    //   设计要点见 lib/tree.mjs 文件头：**无状态**（每次带全路径）、
    //   路径决定表、parent 就是「返回上一级」。
    // ══════════════════════════════════════════════════════════════

    // 看目录：GET /tree?path=dynamic/compete&limit=20&offset=0
    // 不给 path ⇒ 根目录
    if (path === '/tree') {
      try {
        const p = url.searchParams.get('path') || ''
        const r = treeLs(p, {
          limit: Number(url.searchParams.get('limit') || 30),
          offset: Number(url.searchParams.get('offset') || 0),
          // ⚠️ 3.1：浏览 agent 桶时看谁的人设卡。不给就默认 agent。
          agentId: url.searchParams.get('agentId') || undefined,
        })
        return send(res, r.ok ? 200 : 404, r)
      } catch (e) {
        return send(res, 500, { ok: false, error: String(e && e.message) })
      }
    }

    // 这个路径是什么、能干什么（不列内容，快）：GET /where?path=...
    if (path === '/where') {
      const r = resolvePath(url.searchParams.get('path') || '')
      return send(res, r.ok ? 200 : 404, r)
    }

    // 这个目录接受哪些参数（写之前的自查）：GET /write-spec?path=...
    if (path === '/write-spec') {
      const r = writeSpec(url.searchParams.get('path') || '')
      return send(res, r.ok ? 200 : 400, r)
    }

    // 填表：POST /write  { path, text, title?, topic?, category?, force?, dryRun? }
    // ⚠️ 路径决定落哪张表，调用方不用再传 domain —— 这是这套设计的核心。
    if (path === '/write' && req.method === 'POST') {
      try {
        const body = await readBody(req)
        if (!body || !body.path) return send(res, 400, { ok: false, error: 'path 必填：你要往哪个目录填' })
        // ⭐ handoverDb 一起传进去：写交接要落到**另一个库**（见 lib/write.mjs 注释）
        const r = await writeTo(db, body, { remember, handoverDb })
        if (body.dryRun !== true) { invalidateCache(); invalidateBM25() }
        return send(res, r.ok === false ? 400 : 200, r)
      } catch (e) {
        // 目录不存在／不可写／topic 不合法都走这里，**不算服务端故障**
        return send(res, 400, { ok: false, error: String(e && e.message) })
      }
    }

    // ---- 分类试算（只读）：看后端会把这段话判成知识还是流水 ----
    if (path === '/remember/classify') {
      const t = String(url.searchParams.get('text') || '')
      return send(res, 200, { ok: true, text: t.slice(0, 60), ...classifyDomain(t) })
    }

    // ---- 审计：某条的变更史（给 id）／全局最近（可带 actor·action）----
    if (path === '/audit') {
      const id = url.searchParams.get('id')
      const limit = Number(url.searchParams.get('limit') || 30)
      // ⚠️ 2026-11-02 分库：按 id 查审计时先主后交接（跟 /get 同一套判据）；
      //    不指定 id 的「最近审计」只汇总主库 —— 交接的流水不该混进记忆的审计视图。
      if (id) {
        const found = findByIdEitherDb({ db, handoverDb }, id)
        const adb = found.name === 'handover.db' ? handoverDb : db
        return send(res, 200, { ok: true, id: Number(id), db: found.name, history: auditFor(adb, id, limit) })
      }
      return send(res, 200, {
        ok: true,
        recent: auditRecent(db, { limit, actor: url.searchParams.get('actor') || null, action: url.searchParams.get('action') || null }),
        stats: auditStats(db),
      })
    }

    // ---- 读：取单条完整内容（等价 2.0 的 看.mjs 唯一命中直接显示）----
    if (path === '/get') {
      const id = url.searchParams.get('id')
      const title = url.searchParams.get('title')
      if (!id && !title) return send(res, 400, { error: 'id 或 title 至少给一个' })
      // ⚠️ 2026-11-02 分库后：调用方只给 id/标题，不知道在哪个库 ——
      //    这里先主库再交接库（两库 id 不冲突，见 lib/whichdb.mjs 的说明）。
      //
      // ⚠️⚠️ 2026-11-18 修（实撞）：
      //    原来**完全不看 `domain`**，"先主后交接"在 id 撞号时就会串 ——
      //    交接库第一条 id=1（下限那次没设上，已同时修），
      //    `GET /get?id=1&domain=handover` 拿回来的是主库那条 `spawn EPERM`，
      //    而两个域各自的 `/list`、写入都正常 ⇒ **只有"按 id 取"会错，且不报错**。
      //    判据：`domain=handover` 只查交接库，`domain=memory` 只查主库，
      //    只有 `all`／不传才走"先主后交接"（那才是原来那个猜法该用的场合）。
      const domain = String(url.searchParams.get('domain') || '').trim()
      let found
      if (domain === 'handover' || domain === 'memory') {
        const want = dbForDomain({ db, handoverDb }, domain)
        if (want.missing) return send(res, 503, { ok: false, error: '交接库没打开，暂时读不了' })
        const row = id
          ? want.db.prepare('SELECT * FROM items WHERE id = ?').get(Number(id))
          : want.db.prepare('SELECT * FROM items WHERE title = ?').get(String(title))
        found = { row: row || null, db: want.db, name: want.name }
      } else {
        found = id
          ? findByIdEitherDb({ db, handoverDb }, id)
          : findByTitleEitherDb({ db, handoverDb }, title)
      }
      if (!found.row) return send(res, 404, { error: '没有这条', domain: domain || 'all' })
      // ⚠️ 2026-11-19 加 `noheat`（B4）：**只看不记**。
      //
      //    为什么要它：做梦必须读原文才能判断，而读正文这条路原来固定 depth=3
      //    ⇒ `review_cnt+1`、`hits+1`、`last_review` 刷新（走 lifecycle.reinforce 与 heat.touchHeat）。
      //    而架构 §5 明确写着做梦「其余仅更新时间，**不提高实际使用热度**」。
      //    实测：条目 11 读一次后 review_cnt 4→5、hits 4→5；本批 20 条批量 /get 后 last_review 全刷新。
      //    ⇒ 复核（verified_at）和使用（heat）是两本账，这条开关把它们分开。
      //
      //    ⚠️ 具体污染哪几个字段（别说过头）：
      //      · review_cnt ⇒ `/heat` 的 readTimes、`/memory` 页面「读得最多」的排序 —— 真被污染
      //      · stability / last_review ⇒ heatScore 的记忆强度与遗忘曲线 —— 真被污染
      //      · hits ⇒ 只被 `/pool` 原样回显，**不参与任何排序** —— 不算污染，只是被顺手加了一笔
      //
      //    ⚠️ 也不写 `read_at/read_count`，也不写 events 的 read 流水：那些同样是"用过"的账。
      //    真读（默认）照旧走原来那条路，一个字都不改。
      const noheat = url.searchParams.get('noheat') === '1' || url.searchParams.get('noheat') === 'true'
      const it = getItem(found.db, { id: found.row.id, title: found.row.title, track: !noheat })
      if (!it) return send(res, 404, { error: '没有这条' })
      if (!noheat) {
        // 读了正文 = 深度 3（FSRS 的 Easy），这是「看见」里最重的一档
        recordSightings([{ id: it.id }], 3)
        // ⭐ 自召回闭环（2026-11-02）：读正文＝「搜出来的东西真被用上了」最硬的信号。
        //    只记 id 和来自哪个库，**不记正文**（正文几千字，会把流水表撑爆）。
        logEventAs(db, 'read', {
          id: it.id, db: found.name,
          session: url.searchParams.get('session') || null,
        })
      }
      // 告诉调用方这条来自哪个库（分库后这件事必须显式，不能靠猜）
      return send(res, 200, { ...it, db: found.name, ...(noheat ? { noheat: true } : {}) })
    }

    // ---- 列：类目 / 某类目下的条目 / 按标题找 ----
    if (path === '/list') {
      const categories = url.searchParams.get('categories')
      const category = url.searchParams.get('category')
      const q = url.searchParams.get('q')
      const limit = Math.min(Number(url.searchParams.get('limit') || 200), 500)
      // ⭐ 分域：默认只列记忆；交接要显式 domain=handover / all
      const domain = url.searchParams.get('domain') || 'memory'
      // ⚠️ 2026-11-02 分库：domain=handover 要查**交接库**，不能还查主库
      //    （分库那天实测：`mem3 list 交接\DSH-data` 返回空，因为交接已经不在这了）
      if (domain === 'all') {
        const h = dbForDomain({ db, handoverDb }, 'handover')
        const memCats = listCategories(db, 'memory')
        const hoCats = h.missing ? [] : listCategories(h.db, 'handover')
        if (categories) {
          // ⚠️ 两库各自 GROUP BY，同一个类目名会出现两次（实测：交接\DSH-data 3 与 25）——
          //    要按类目名**合并求和**，否则前端会看到两行同名不同数。
          const merged = new Map()
          for (const c of [...memCats, ...hoCats]) {
            const k = c.category
            const prev = merged.get(k)
            if (prev) prev.n += c.n
            else merged.set(k, { ...c })
          }
          const list = [...merged.values()].sort((a, b) => b.n - a.n)
          return send(res, 200, { domain, categories: list })
        }
        if (category) {
          const items = [
            ...listByCategory(db, category, limit, 'memory'),
            ...(h.missing ? [] : listByCategory(h.db, category, limit, 'handover')),
          ]
          return send(res, 200, { category, domain, items: items.slice(0, limit) })
        }
        if (q) {
          const items = [
            ...findByTitle(db, q, limit),
            ...(h.missing ? [] : findByTitle(h.db, q, limit)),
          ]
          return send(res, 200, { q, domain, items: items.slice(0, limit) })
        }
        return send(res, 400, { error: '给 categories=1 / category=名字 / q=关键词 之一' })
      }
      const sel = dbForDomain({ db, handoverDb }, domain)
      if (categories) return send(res, 200, { domain, categories: listCategories(sel.db, domain) })
      if (category) return send(res, 200, { category, domain, items: listByCategory(sel.db, category, limit, domain) })
      if (q) return send(res, 200, { q, items: findByTitle(sel.db, q, limit) })
      return send(res, 400, { error: '给 categories=1 / category=名字 / q=关键词 之一' })
    }

    // ---- 总索引：生成 _总索引.md（等价 2.0 的 索引.mjs）----
    if (path === '/catalog') {
      const body = req.method === 'POST' ? await readBody(req) : {}
      const write = body.write !== false           // 默认写文件；传 write:false 只返回文本
      const outDir = exportsDir()
      if (write && !existsSync(outDir)) mkdirSync(outDir, { recursive: true })

      // ⭐ 两份索引，各写各的（用户：「所有交接单独建索引，不要跟记忆的混一起」）
      const r = buildCatalog(db, { domain: 'memory' })
      // ⚠️ 2026-11-02 分库：交接索引要读**交接库**，不是主库
      //    （否则生成出来的 _交接索引.md 是空的 —— 主库里交接早就搬走了）
      const h = handoverDb ? buildHandoverCatalog(handoverDb) : { text: "", count: 0, workspaces: 0 }
      const memFile = join(outDir, '_总索引.md')
      const hoFile = join(outDir, '交接', '_交接索引.md')
      if (write) {
        writeFileSync(memFile, r.text, 'utf8')
        mkdirSync(join(outDir, '交接'), { recursive: true })
        writeFileSync(hoFile, h.text, 'utf8')
      }
      const preview = url.searchParams.get('full') === '1' ? r.text : r.text.slice(0, 600)
      return send(res, 200, {
        ok: true,
        memory: { count: r.count, categories: r.categories, file: write ? memFile : null },
        handover: { count: h.count, workspaces: h.workspaces, file: write ? hoFile : null },
        written: write,
        preview,
      })
    }

    // ---- 导出：整库 → md 文件夹（给人看 / 给图谱显示）----
    // ⭐ domain 参数：memory（默认，只导记忆）／handover（只导交接）／all（都要）
    //    交接走独立目录 `exports/交接/<工作区>/`，不跟记忆的类目编号挤在一起
    if (path === '/export' && req.method === 'POST') {
      const body = await readBody(req)
      const outDir = body.dir || exportsDir()
      const domain = body.domain || 'memory'
      if (!DOMAINS.includes(domain) && domain !== 'all') {
        return send(res, 400, { error: `domain 只能是 ${DOMAINS.join('/')}/all` })
      }
      if (body.clean === true || body.clean === domain) clearDir(outDir)
      // ⚠️ 2026-11-02 分库：交接在另一个库里，导出时必须分两次跑、合成一个结果。
      //    domain=handover ⇒ 只导交接库；all ⇒ 两个库都导，written 相加。
      let r
      if (domain === 'handover') {
        if (!handoverDb) return send(res, 503, { ok: false, error: '交接库没打开，导不了交接' })
        r = exportAll(handoverDb, outDir, { domain: 'handover' })
      } else if (domain === 'all') {
        const a = exportAll(db, outDir, { domain: 'memory' })
        const b = handoverDb ? exportAll(handoverDb, outDir, { domain: 'handover' }) : { written: 0, copied: 0, withAttach: 0 }
        r = {
          written: (a.written || 0) + (b.written || 0),
          copied: (a.copied || 0) + (b.copied || 0),
          withAttach: (a.withAttach || 0) + (b.withAttach || 0),
          split: { mem: a.written || 0, handover: b.written || 0 },
        }
      } else {
        r = exportAll(db, outDir, { domain })
      }
      logEventAs(db, 'export', { written: r.written, dir: outDir, domain })
      return send(res, 200, { ok: true, domain, ...r })
    }

    // ---- 域同步：按类目重算 memory/handover（幂等）----
    if (path === '/domain/sync') {
      const write = url.searchParams.get('dry') !== '1' && req.method !== 'GET'
      const r = syncDomain(db, { write })
      return send(res, 200, { ok: true, ...r, note: '交接＝类目以「交接」开头的；其余都是记忆' })
    }

    // ---- 类目说明：生成 _说明.md（等价 2.0 的 修说明.mjs）----
    if (path === '/describe') {
      const body = req.method === 'POST' ? await readBody(req) : {}
      const category = String(body.category || url.searchParams.get('category') || '').trim()
      if (!category) return send(res, 400, { error: 'category 必填' })
      const outDir = join(exportsDir(), '_说明')
      if (!existsSync(outDir)) mkdirSync(outDir, { recursive: true })
      // ⭐ 文件名带类目编号（`32_桌面端_判据.md`）—— 跟类目文件夹 `32_桌面端_判据` 对齐
      let seq = null
      try { const q = db.prepare('SELECT seq FROM categories WHERE name = ?').get(category); seq = q ? q.seq : null } catch {}
      const prefix = seq != null ? String(seq).padStart(2, '0') + '_' : ''
      const file = join(outDir, prefix + String(category).replace(/[\\/]/g, '_') + '.md')
      // ⭐ 手写正文优先用调用方给的 existingText；没给才读现成文件。
      //    （从旧文件读会因文件名不同而读空 ⇒ 手写正文丢失，我踩过）
      let existing = typeof body.existingText === 'string' ? body.existingText : ''
      if (!existing) {
        try { if (existsSync(file)) existing = readFileSync(file, 'utf8') } catch {}
      }
      const r = describeCategory(db, category, existing)
      if (!r.count) return send(res, 404, { error: '该类目下没有条目' })
      if (body.write !== false) writeFileSync(file, r.text, 'utf8')
      return send(res, 200, { ok: true, category, count: r.count, file: body.write !== false ? file : null, hasExisting: !!existing, text: r.text.slice(0, 800) })
    }

    // ---- 改：就地编辑一条（不用重传整篇正文）----
    // ⭐ 用户 2026-10-31 定：翻到过期记忆要能当场改掉/标掉，所以这必须是后端能力，不是手改文件。
    // 用法：{id|rel|title+category, append?, replace?[{find,with}], body?, summary?, status?, aliases?, note?}
    if (path === '/edit' && req.method === 'POST') {
      const body = await readBody(req)
      // ⚠️ 2026-11-02 分库：改交接条目要用交接库连接，否则 editItem 在主库找不到、
      //    报「没有这条」—— 用户看到的是「这条存在却改不了」，最难查的那种错。
      const edb = body.id != null && findByIdEitherDb({ db, handoverDb }, body.id).name === 'handover.db' ? handoverDb : db
      // ⭐ 4.0（2026-11-18）：乐观锁的冲突要**单独回 409**，不能落进下面那个通用 catch 的 500。
      //
      // ⚠️ 为什么状态码必须是 409 而不是 500：500 的意思是"服务坏了"，调用方会去重试、
      //    运维会去看日志；而这里服务好好的，是**它手上的版本过期了**。
      //    回 500 会让"改过了，重新读一遍再改"这件事看起来像故障，重试还会一直撞同一堵墙。
      //    409 是标准语义，调用方一看就知道该重新读。
      let r
      try {
        r = await editItem(edb, body)
      } catch (e) {
        const st = Number(e && e.httpStatus)
        if (st === 409 || st === 400) {
          // ⚠️ 冲突时**不动缓存**（一个字节都没写，缓存也没脏），并且要把当前版本回给对方，
          //    否则它只能靠再发一次 /get 才知道该拿哪一版 —— 多一次往返，中间还可能又被人改。
          return send(res, st, {
            ok: false, code: (e && e.code) || 'edit-rejected',
            error: String(e?.message || e),
            ...(e && e.current ? { current: e.current } : {}),
          })
        }
        throw e
      }
      invalidateCache()
      invalidateBM25()
      // ---- 第 6 步：改的时候自动建链 ----
      // supersedes：这条把别人推翻了（显式给 supersedes: [ids] 时自动写）
      // links：同 save，由 Lead 判的"同一次事故/同一个坑"
      let linked = 0
      try {
        const target = body.id ?? body.rel
        if (target != null) {
          // ⚠️ 建链要用**条目所在的那个库**（否则交接条目的链会写进主库，指向不存在的 id）
          if (Array.isArray(body.supersedes)) for (const x of body.supersedes) linked += addLink(edb, target, x, 'supersedes')
          if (Array.isArray(body.links)) for (const l of body.links) if (l && l.id != null) linked += addLink(edb, target, l.id, String(l.kind || 'same_incident'))
        }
      } catch (e) { /* ignore */ }
      return send(res, 200, { ok: true, ...r, linked })
    }

    // ---- 附件：删 ----
    if (path === '/attach/remove' && req.method === 'POST') {
      const body = await readBody(req)
      const itemId = Number(body.id)
      const filename = String(body.filename || '')
      if (!itemId || !filename) return send(res, 400, { error: 'id 和 filename 必填' })
      const ok = removeAttachment(db, itemId, filename)
      if (ok) { invalidateCache(); invalidateBM25() }
      return send(res, ok ? 200 : 404, ok ? { ok: true, id: itemId, filename } : { error: '没有这个附件' })
    }

    // ---- 附件：清理没用的（默认只报告，dryRun:false 才真删）----
    if (path === '/attach/gc' && req.method === 'POST') {
      const body = req.method === 'POST' ? await readBody(req) : {}
      const dryRun = body.dryRun !== false
      const r = gcAttachments(db, { dryRun })
      if (!dryRun) { invalidateCache(); invalidateBM25() }
      return send(res, 200, { ok: true, ...r })
    }

    // ---- 附件：列 ----
    if (path === '/attach/list') {
      const itemId = Number(url.searchParams.get('id'))
      if (!itemId) return send(res, 400, { error: 'id 必填' })
      return send(res, 200, { id: itemId, attachments: listAttachments(db, itemId) })
    }

    // ---- 向量覆盖体检（只读）----
    if (path === '/vectors') {
      return send(res, 200, { ok: true, coverage: vectorCoverage(db) })
    }

    // ---- 批量补向量：把 active 的算出来落库（默认只 memory 域、只补缺失）----
    // ⚠️ 默认只 memory 域：给 handover 算向量＝往检索池里灌交接流水（2026-10-31 实测灌了 102 条）。
    //    现在召回层已按域下推过滤，但**不该进的别进**才是省事的做法。
    // ⭐ 改了 indexText 口径后要 `force:true` 全量重算，否则库里还是旧口径的向量。
    if (path === '/embed/backfill' && req.method === 'POST') {
      const body = await readBody(req)
      // ⚠️ 2026-11-19 修（实撞）：这里原来**一律传 `db`（主库）**。
      //    而 `backfillVectors` 是按 `WHERE domain = ?` 在同一条连接里筛的 ——
      //    交接搬到 handover.db 之后，传 `domain=handover` 就是在**主库里找交接**，
      //    恒为 0 条且不报错（回执 `{ok:true, candidates:0}`，看着像"都已经算过了"）。
      //    这次给 3.0 迁进来的 226 条交接重算向量时就是这么被骗的。
      //    ⇒ 与 /recall、/list、/get 同一条规矩：**域=哪，就用哪个库的连接**。
      const wantDomain = String(body.domain || 'memory')
      const targetDb = wantDomain === 'memory' ? db : dbForDomain({ db, handoverDb }, wantDomain).db
      const r = await backfillVectors(targetDb, {
        domain: wantDomain,
        limit: Number(body.limit || 0),
        dryRun: body.dryRun === true,
        includeAlways: body.includeAlways === true,
        includePool: body.includePool === true,   // ⚠️ 默认 false：竞争档不建向量（经常变动）
        force: body.force === true,
      })
      invalidateCache()
      invalidateBM25()
      return send(res, 200, { ok: true, ...r })
    }

    // ---- 重建索引缓存（外部改了库以后调） ----
    if (path === '/reload' && req.method === 'POST') {
      invalidateCache()
      invalidateBM25()
      return send(res, 200, { ok: true, msg: '缓存已清，下次检索重建' })
    }

    return send(res, 404, { error: 'not found', path })
  } catch (e) {
    try { logEventAs(db, 'error', { path, msg: String(e?.message || e).slice(0, 200) }) } catch {}
    return send(res, 500, { error: String(e?.message || e) })
  }
})

server.on('error', (e) => {
  if (e.code === 'EADDRINUSE') {
    console.error(`[memory3] 端口 ${PORT} 已被占用 —— 换一个：设环境变量 MEM3_PORT，或改 index.mjs 里的默认值`)
    console.error(`[memory3] 查占用：netstat -ano | findstr :${PORT}`)
  } else {
    console.error('[memory3] 服务错误:', e?.message || e)
  }
  process.exit(1)
})

/**
 * 情绪接口的「这是谁的情绪」—— 情绪按 agent 隔离后，**每个读写都要先定人**。
 *
 * 判据（与 `/agent/budget` 同一条规矩，别处不许再写第二份）：
 *   ① 默认 = 请求头 `x-mem3-agent`（插件代报的宿主身份，AI 改不了）；
 *   ② `?agent=` 显式指定**别人** ⇒ 必须带内部凭条 `x-console-internal`（界面/管理端用）；
 *   ③ 什么都不带 ⇒ 400。**不许**默默落到默认 agent —— 那等于谁都能读或写 `unclaimed` 的账，
 *      而且事后分不出来（这条是 `/agent/budget` 那次定的，理由一样）。
 *
 * ⚠️ 为什么不收 body 里的 `agentId`：情绪上报是插件发的，身份在头里就够了；
 *    允许 body 自报等于「谁能写进别人的情绪」由调用方自己说了算。
 *
 * @param {object} req
 * @param {URL} url
 * @param {object|null} body 只在 POST 时有；**刻意不读其中的 agentId**
 * @param {object} opts {forWrite:boolean}
 * @returns {{ok:true, agentId:string} | {ok:false, status:number, code:string, error:string}}
 */
function resolveEmotionAgent(req, url, body, opts = {}) {
  const qsAgent = String(url.searchParams.get('agent') || '').trim()
  const hdr = String(req.headers['x-mem3-agent'] || '').trim()
  const tok = String(req.headers['x-console-internal'] || '')
  const expectTok = String(process.env.CONSOLE_INTERNAL_TOKEN || '')

  if (qsAgent) {
    if (!expectTok || tok !== expectTok) {
      return {
        ok: false, status: 403, code: 'internal-token-required',
        error: '用 ?agent= 读写别人的情绪需要内部凭条（x-console-internal）',
      }
    }
    const id = normalizeAgentId(qsAgent)
    if (!isValidAgentId(id)) {
      return { ok: false, status: 400, code: 'invalid-agent-id', error: `?agent= 算不出合法 id：${JSON.stringify(qsAgent)}` }
    }
    return { ok: true, agentId: id }
  }

  const me = normalizeAgentId(hdr)
  if (!hdr || !isValidAgentId(me)) {
    return {
      ok: false, status: 400, code: 'no-identity',
      error: '情绪要有主人：要么带 x-mem3-agent（自己的），要么用 ?agent= 加内部凭条（看/管别人的）',
    }
  }
  return { ok: true, agentId: me }
}

/**
 * D4：把这次「看见了什么」按 FSRS 记一次复习（2026-11-01 接上）。
 * depth 由**调用接口**决定，不是按名次：
 *   1 = 只是扫到标题（一眼）／2 = 看了摘要（/find、/recall）／3 = 读了正文（/get）
 * 同一场会话内（默认 30 分钟）重复看只算一次，不重复涨稳定性。
 * 失败不影响检索本身。
 */
function recordSightings(list, depth = 2) {
  try {
    const now = Date.now()
    const top = (list || []).filter((h) => h && h.id != null).slice(0, 10)
    for (const h of top) lifecycle.reinforce(db, Number(h.id), depth, { now })
  } catch (e) {
    console.error('[memory3] 记录被看见失败（不影响检索）:', e.message)
  }
}

async function main() {
  db = open(DB_PATH)
  // ⭐ 2026-11-02：交接库（独立文件）。打不开不致命 —— 主库照跑，
  //    只是交接那一层暂时不可用（目录树会显示库不存在）。
  try {
    handoverDb = openHandover()
    console.log(`[memory3] 交接库已打开：${handoverDbPath()}`)
    // ⚠️ 止损：交接库新 id 从 100 万起，防止跟主库撞号（详见 lib/whichdb.mjs）
    //    实测：分库那天交接库下一个 id 是 1964，而主库已有 1964 —— 再写一条就撞。
    const floor = ensureHandoverIdFloor(handoverDb)
    if (floor) console.log(`[memory3] 交接库自增起点 = ${floor}（防与主库撞号）`)
  } catch (e) {
    console.error('[memory3] 交接库打开失败（交接目录暂不可用）:', e.message)
    handoverDb = null
  }
  ensureAudit(db)   // 审计表（幂等；与 events 分工见 lib/audit.mjs 头注）
  try { ensureLinks(db) } catch (e) { console.error('[memory3] links 表建失败（不致命）:', e.message) }   // 第 6 步：记忆相关性
  // 第 7 步：夜间整理。用**内置 setInterval 每小时问一次「该不该跑」**（事件＋下限），
  // 不装 node-cron（本机装依赖要走 pnpm 垫片、还要评风险）。unref 不阻止进程退出。
  try {
    nightly.ensureJobs(db)
    // ⭐ 提炼纸条（2026-11-03 用户定）：沉降每小时跑一次，顺手把「实时热度掉到 sinkPct(30%)
    //    以下的活跃条目数」写进 data/refine-note.json。攒够 100 条 ⇒ due:true，
    //    插件把它当**追加的 context**（跟自动收尾同一条路）递到我眼前，让我开子代理去提炼；
    //    掉回 100 以下 ⇒ due:false，纸条自动不出现（不需要谁去清理，也不需要时间冷却）。
    //    为什么数实时热度而不是数 tier='buffer'/'hot'：tier 是上一小时贴的标签，而且
    //    10-31/11-01 按旧口径进去的 373 条 heat_pct 仍是 100（实测）——拿 tier 当判据
    //    等于盯着一批根本不该动的老账，第一次提醒就会喊错。
    //    ⚠️ 写失败绝不影响沉降主流程。
    const REFINE_NOTE = join(dataDir(), 'refine-note.json')
    const writeRefineNote = (plan) => {
      try {
        writeFileSync(REFINE_NOTE, JSON.stringify({
          due: plan.refineDue === true,
          belowSink: plan.belowSink, sinkPct: plan.sinkPct, need: plan.refineNoteCount,
          at: Date.now(),
        }), 'utf8')
      } catch (e) { console.error('[memory3] 提炼纸条写失败（不影响沉降）:', e.message) }
    }
    const tick = () => {
      // 2026-11-01：沉降接上计时器 —— 每小时一次，**不受**夜间整理闸门约束
      // （沉降按里程判，等「新条目攒够 20 条」才转等于永远不转）
      try {
        const s = lifecycle.tick(db, { now: Date.now() })
        // 每小时一行，便于事后证伪「沉降到底有没有在转」
        const mv = s.moved
        const dd = s.dist ? ` | 热度 p90=${s.dist.p90} p50=${s.dist.p50} p10=${s.dist.p10} 散度=${s.dist.spread}` : ''
        const tag = s.paused ? '［暂停·只算不落］' : ''
        console.log(`[memory3] 沉降${tag}：有效小时 ${s.plan.activeHours} | 最低热度 ${s.plan.minPct}% | 本该 →dynamic ${s.plan.toDynamic} →buffer ${s.plan.toBuffer} →hot ${s.plan.toHot} →cold ${s.plan.toCold} | 实动 ${mv.toDynamic}/${mv.toBuffer}/${mv.toHot}/${mv.toCold}${dd}`)
        writeRefineNote(s.plan)
        if (s.plan.refineDue) {
          console.log(`[memory3] 提炼纸条：热度<${s.plan.sinkPct}% 的活跃条目 ${s.plan.belowSink} 条 ≥ ${s.plan.refineNoteCount} ⇒ 该开子代理提炼了`)
        }
      } catch (e) { console.error('[memory3] 沉降失败（不影响服务）:', e.message) }
      // ⭐ 4.0（2026-11-18）：顺手建维护任务（架构 §5「整理提炼和做梦随记忆库的调度常规运行」）。
      //
      // ⚠️ 为什么挂在同一个 tick 里、而不是各自的定时器：
      //    两件事共用同一批判据（实时热度、采样池），分开成两个定时器就会出现
      //    "这批料刚被消化、另一个定时器还在拿旧名单"那种自相矛盾。
      // ⚠️ 自愈：顺手把过期的领取放回可领（架构 §5「到期可重派」），
      //    不靠有人来领才触发 —— 否则一件任务卡住就再也没人动它。
      try {
        tasks.ensureTasks(db)
        const exp = tasks.expireLeases(db, { now: Date.now() })
        if (exp.expired) console.log(`[memory3] 维护任务：${exp.expired} 件领取过期，已放回可领`)
        // 消化：只有真攒够线才建（阈值读 lifecycle.DEFAULTS.refineNoteCount，别在这里再写一遍数字）
        try {
          const sunk = tasks.digestCandidates(db, { now: Date.now(), lifecycle, limit: lifecycle.DEFAULTS.refineNoteCount })
          if (sunk.length >= lifecycle.DEFAULTS.refineNoteCount) {
            const r = tasks.createTask(db, { kind: 'digest', candidates: sunk, now: Date.now() })
            if (r.created) console.log(`[memory3] 维护任务：建了一件消化任务 ${r.task.id}（${sunk.length} 条料）`)
          }
        } catch (e) { console.error('[memory3] 建消化任务失败（不影响沉降）:', e.message) }
        // 做梦：**必须跟 nightly 同一道闸**（料攒够 20 条 or 距上次 ≥7 天），不另定节奏。
        //
        // ⚠️⚠️ 2026-11-19 21:30 修一个我自己上一场（`e6cb9dc` 17:22）引入的真缺陷：
        //    那次为了让 dream 复用 nightly 抽到的名单（`preSampled`，避免两边各抽一次），
        //    把 `dreamCandidates` + `createTask` **从 `if (gate.run)` 里挪到了外面**。
        //    后果：闸门明说"没到线"，建任务那段照样执行 —— 而 `dreamCandidates` 在
        //    `preSampled === undefined` 时会**自己调 `sampleCold` 抽一批**，抽到就建任务。
        //    ⇒ 做梦从"料满了才做"退化成"每小时（tick 周期）必做一件"。
        //
        //    实测证据（生产库，2026-11-19）：
        //      · `shouldRun` 当时明确回 `{run:false, why:'新增 5 条、距上次 0.1 天，都没到线'}`
        //      · 而 09:23→13:02 之间建了 9 件，间隔多为 60.0 分钟（正好是 tick 周期）
        //      · 每件都被立刻领走跑到 done ⇒ **每小时一次模型调用，全是白烧**
        //    用户原话：「做梦本来就是料满了才做的」「一小时就来一下，模型调用不要钱的啊」。
        //    3.0 的对照组（`记忆库3.0/service/index.mjs`）就是一句 `if (gate.run) { runOnce }`，
        //    没有"建任务"这回事，做梦是会话里的提示、由人自己做。
        //
        //    ⇒ 建任务必须**整段**挪回闸门内。闸门没开就一件都不建（连抽都不抽）。
        let nightlySample = null
        let nightlyRan = false
        try {
          const gate = nightly.shouldRun(db, { uptimeMs: uptime.uptime(db) })
          if (gate.run) {
            nightlyRan = true
            const nr = nightly.runOnce(db, { uptimeMs: uptime.uptime(db) })
            console.log(`[memory3] 夜间整理：${nr.why} → 产出 ${nr.produced || 0}`)
            nightlySample = Array.isArray(nr.sampleColdIds) ? nr.sampleColdIds : []
          } else {
            // 闸门没开：明确打一行，事后能证伪"到底有没有偷偷建"。
            // ⚠️ 只在真的没开时打，别把它变成每小时一条的噪声 —— 这是每小时一次的 tick，
            //    一行日志成本可以忽略，而且正是排查这条缺陷最需要的那行。
            console.log(`[memory3] 夜间整理跳过（闸门没开：${gate.why}）⇒ 本轮不建做梦任务`)
          }
        } catch (e) { console.error('[memory3] 夜间整理失败（不影响服务）:', e.message) }
        // ⚠️ 只有 nightly 真跑过这一轮，才建做梦任务（复用它的名单，不另抽）。
        if (nightlyRan) {
          try {
            const dream = tasks.dreamCandidates(db, {
              nightly, uptimeMs: uptime.uptime(db), limit: 20,
              preSampled: nightlySample === null ? undefined : nightlySample,
            })
            if (dream.length) {
              const r = tasks.createTask(db, { kind: 'dream', candidates: dream, now: Date.now() })
              if (r.created) console.log(`[memory3] 维护任务：建了一件做梦任务 ${r.task.id}（${dream.length} 条候选）`)
            }
          } catch (e) { console.error('[memory3] 建做梦任务失败（不致命）:', e.message) }
        }
      } catch (e) { console.error('[memory3] 维护任务调度失败（不影响沉降）:', e.message) }
      // ⚠️ 2026-11-19 21:30 删掉了一段**重复调用**：
      //    原来这里还有一份 `nightly.shouldRun` + `runOnce`（B5 改造前的旧代码没删）。
      //    后果是同一个 tick 里 nightly 被跑两遍：第二遍时 `seen_uptime_ms` 已被第一遍推过，
      //    `shouldRun` 的"新增条数"也已被第一遍的 boundary 吃掉 ⇒ 那一遍基本白跑，
      //    而且日志里会出现两行「夜间整理」，看起来像跑了两次。
    }
    setTimeout(tick, 30000)              // 启动 30 秒后先问一次
    const t = setInterval(tick, 3600000) // 之后每小时问一次
    if (typeof t.unref === 'function') t.unref()
  } catch (e) { console.error('[memory3] 夜间整理挂载失败（不致命）:', e.message) }
  // 2026-11-01 第 3 步：行驶里程。后端在跑才涨，60 秒一次心跳；不阻止进程退出。
  try { const u = uptime.start(db); console.log(`[memory3] 里程起点 ${new Date(u.epoch).toISOString()} | 当前里程 ${(u.uptimeMs / 3600000).toFixed(2)} 小时`) }
  catch (e) { console.error('[memory3] 里程启动失败（不致命）:', e.message) }
  console.log(`[memory3] 库 ${DB_PATH} | ${JSON.stringify(stats(db))}`)
  // 向量模型是**可选**的：缺模型时降级为纯 BM25 检索，不能让整个后端起不来。
  // （发行版不随包分发 ONNX 权重，首次部署时这里必然缺文件，抛出去就等于装不上。）
  try {
    await init()
    console.log(`[memory3] 模型已加载 | ${JSON.stringify(status())}`)
  } catch (e) {
    console.warn(`[memory3] 向量模型未加载，降级为纯 BM25 检索：${e.message}`)
    console.warn('[memory3] 放模型到 backend/memory/models/ 后重启即可启用向量检索')
  }
  // 2026-11-04：云同步定时器。失败只记状态、不抛（抛出去会把后端带崩）。
  // ⚠️ 2026-11-17 修：解析统一走 syncHoursFromEnv —— `MEM3_CLOUDSYNC_H=0` 必须表示「关掉」。
  //    原来在这里写 `Number(env || 默认值)`，`'0'` 是非空字符串 ⇒ 取到 0 ⇒ 定时器按
  //    0.1 小时（6 分钟）跑，开发实例设了关却一直在推。口径只留一处，见 cloudsync.mjs。
  try {
    const hours = syncHoursFromEnv(process.env.MEM3_CLOUDSYNC_H, CLOUDSYNC_DEFAULT_H)
    if (hours === null) {
      console.log('[memory3] 云同步已关闭（MEM3_CLOUDSYNC_H 非正数）')
    } else {
      startCloudSync({ everyH: hours, log: (m) => console.log(m) })
      console.log(`[memory3] 云同步已挂：每 ${hours} 小时推一次（内容不变则跳过）`)
    }
  } catch (e) { console.error('[memory3] 云同步启动失败（不致命）:', e.message) }
  server.listen(PORT, HOST, () => {
    console.log(`[memory3] 监听 http://${HOST}:${PORT}`)
    console.log(`[memory3]   POST /recall  {query, mode: related|diverse|vector, topK}`)
    console.log(`[memory3]   GET  /stats | GET /health | POST /reload`)
    // ⭐ 2026-11-01：写 pidfile，让插件能一次性判断「后端是不是已经在跑」。
    //    规范见说明书 8.4.1：pidfile 里**必须带 port** —— 插件探活失败时不能直接 spawn
    //    （用户自己开的实例可能换了端口，直接 spawn 会变成两个后端写同一个库）。
    //
    // ⚠️⚠️ 2026-11-09 修：**只给「生产实例」写 pidfile**。
    //    真事故：我起了个跑测试库的临时后端（MEM3_PORT=19499 + MEM3_DB=副本），
    //    它把生产那份 .backend.pid 覆盖成 {port:19499}，杀进程后留下残留。
    //    而插件的判据是「pidfile 端口 ≠ 配置端口 ⇒ 不自动拉起（防止两个后端写同一个库）」
    //    ⇒ 下次 DSH 重启会把后端判定成 port-mismatch、**后端起不来**。
    //    判据只看一件事：**库被 MEM3_DB 指到别处** ⇒ 实验实例，不碰生产 pidfile。
    //    ⚠️ 不能拿端口判：用户在设置页配了别的端口也是正经实例，pidfile 里就该写那个端口
    //       （插件正是拿 pf.port 跟配置端口比对的；不写会让它判成 'none' 再 spawn 一个）。
    //    另给显式开关 MEM3_NO_PIDFILE=1，测试脚本可以自己声明「别碰」。
    try {
      const customDb = !!process.env.MEM3_DB && resolve(process.env.MEM3_DB) !== resolve(PATHS.db)
      if (customDb || process.env.MEM3_NO_PIDFILE === '1') {
        console.log(`[memory3] 实验实例（db=${process.env.MEM3_DB || '默认'} port=${PORT}）⇒ 不写 pidfile，不污染生产`)
      } else {
        const pidPath = join(dataDir(), '.backend.pid')
        writeFileSync(pidPath, JSON.stringify({ pid: process.pid, port: PORT, host: HOST, startedAt: Date.now() }, null, 2), 'utf8')
        console.log(`[memory3] pidfile 已写 ${pidPath}（pid=${process.pid} port=${PORT}）`)
      }
    } catch (e) { console.error('[memory3] pidfile 写失败（不致命）:', e.message) }
  })
}

/** 删 pidfile；只删自己的那一份（防止误删别人刚写的） */
function removePidfile() {
  try {
    const pidPath = join(dataDir(), '.backend.pid')
    if (!existsSync(pidPath)) return
    const o = JSON.parse(readFileSync(pidPath, 'utf8'))
    if (Number(o.pid) === process.pid) unlinkSync(pidPath)
  } catch { /* 删不掉就算了，插件侧有 kill(pid,0) 探活兜底 */ }
}

function shutdown(sig) {
  console.log(`[memory3] 收到 ${sig}，关闭中`)
  removePidfile()
  try { server.close() } catch {}
  try { close() } catch {}
  try { closeHandover() } catch {}
  process.exit(0)
}

/**
 * 「父死子亡」：像 Linux 那样，DSH 一没，后端自己退。
 *
 * 为什么不用 process.on('disconnect')：那是 cluster 子进程专用（IPC 通道），
 * 这里的父子是普通 spawn，没有 IPC。
 * 为什么不用 PPID 轮询：Windows 上 PPID 不会因为父进程死而变成 0/1
 * （不像 Linux 会 reparent 到 init），而且轮询本身违背「零轮询」。
 * ⇒ 用**管道 EOF**：父进程 spawn 时给了我们一根 stdin 管道（stdio[0]='pipe'）。
 *   父进程无论是正常退出、被任务管理器强杀、还是崩溃，
 *   OS 都会关掉那根管道的写端 ⇒ 我们这边立刻收到 'end'/'close' ⇒ 自己退出。
 *   Linux 的 PR_SET_PDEATHSIG 也是这个语义（父死发信号），这条是等价物。
 *
 * ⚠️ 只有在**真的是被管道父进程拉起**时才启用：手动双击启动时 stdin 是控制台，
 *   不接任何监听，免得绑成「终端一关就死」。
 */
// ⚠️⚠️ 2026-11-02 已删除 watchParent（管道 EOF 方案）。
//    原因不是"不可靠"那么简单 —— 它是**会主动杀人**的：
//    插件侧把 stdio 改回 'ignore' 之后，子进程 stdin 是 /dev/null
//    （不是 TTY、也没 destroyed），watchParent 误判成可用管道、挂上监听，
//    然后**立刻收到 EOF** ⇒ 后端每次启动就自杀。
//    实测证据：直接跑 `node service/index.mjs`，日志是
//      「已挂上「父进程存活」监听」→「父进程的管道关闭了」→「收到 parent-gone，关闭中」
//    整条管道方案（spawn 给 pipe + 这边听 EOF）已经作废，留着只会误杀。
//    ⇒ 父死子亡现在**只靠下面这个心跳**。

/**
 * 心跳看门狗：【2026-11-02 用户选定】真正让后端跟着 DSH 一起死的手段。
 *
 * ⚠️ 管道 EOF 方案 2026-11-02 已整个删除（它反而会误杀后端，见上面注释）。
 *    现在父死子亡**只靠这个心跳**。
 *
 * 协议：插件每 15 秒把 {pid, at} 写进 data\.backend.alive；这边每 30 秒读一次，
 *       超过 90 秒没更新 ⇒ 认为父进程已死 ⇒ 自己退出。
 *
 * ⚠️ 三条边界，每一条都对应一个真实风险：
 *   ① **只在「有心跳文件」时才启用** —— 用户手动双击启动时没人写心跳，
 *      若强行检查，90 秒后它会莫名其妙自杀。所以启动时先看文件在不在。
 *   ② **只认比自己新的心跳** —— 防止读到上一轮遗留的旧文件而误判。
 *   ③ **启动后给 2 分钟宽限** —— DSH 刚起来时插件可能还没写第一笔心跳，
 *      不能一启动就判死。
 *
 * 代价：DSH 关掉后，后端最多还要 ~40 秒才退（不是立刻）。
 */
// ⚠️⚠️ 2026-11-02 第四次改法（用户拍板三条）：**主进程号、放内存、不入磁盘**。
//
// 前三次都失败，原因记清楚免得再走回头路：
//   ① 管道 EOF —— DSH 有 18 个进程，管道写端句柄被兄弟子进程各继承一份，
//      父进程死了写端也没真正关，子进程**永远收不到 EOF**（实测不生效）。
//   ② 心跳文件 —— 插件确实在写（mtime 每 10 秒跳），但关 DSH 时**插件进程还在写心跳**，
//      后端就不会死。心跳只能证明「插件活着」，证明不了「用户关了 DSH」。
//   ③ pid 写进磁盘文件 —— 文件名固定，后端重启可能读到上一轮遗留的旧 pid ⇒ 误判。
//
// ⇒ 现在：**插件把 DSH 主进程 pid 通过环境变量 MEM3_OWNER_PID 传进来**（内存，不落盘）。
//   后端每 10 秒 process.kill(pid, 0) 探一次，ESRCH ⇒ 宿主没了 ⇒ 自杀。
//   process.kill(pid,0) 本机实测可靠：不存在报 ESRCH，存在报成功或 EPERM（无权限）。
//
// ⚠️ 四点边界：
//   · 没有 MEM3_OWNER_PID ⇒ 不是插件拉起的（手动双击）⇒ 不启用判死，正确放行。
//   · 必须是**主进程** pid（插件侧用 process.type 判断），不是插件自己的 pid。
//   · 启动后给 30 秒宽限，防启动瞬间抖动。
//   · 环境变量随进程走，后端每次重启都是新 spawn、拿当下值，**不存在读到旧 pid**。
const OWNER_PID = Number(process.env.MEM3_OWNER_PID) || 0
const OWNER_WATCH_MS = 10000        // 每 10 秒查一次
const OWNER_GRACE_MS = 30000        // 启动后宽限
function watchOwner() {
  if (!OWNER_PID) {
    console.log('[memory3] 没有 MEM3_OWNER_PID（手动启动），不启用宿主存活检查')
    return
  }
  console.log(`[memory3] 宿主存活检查已启用：主进程 pid=${OWNER_PID}，每 10 秒探一次`)
  const startedAt = Date.now()
  setInterval(() => {
    try {
      if (Date.now() - startedAt < OWNER_GRACE_MS) return  // 宽限期
      let alive = true
      try { process.kill(OWNER_PID, 0) } catch (e) {
        if (e && e.code === 'ESRCH') alive = false
        // EPERM 说明进程存在但没权限发信号 ⇒ 照样算活着
      }
      if (!alive) {
        console.log(`[memory3] 宿主主进程 ${OWNER_PID} 已不存在，后端跟着退出`)
        shutdown('owner-gone')
      }
    } catch { /* 探测本身出错不算死亡证据 */ }
  }, OWNER_WATCH_MS).unref?.()
}

process.on('SIGINT', () => shutdown('SIGINT'))
process.on('SIGTERM', () => shutdown('SIGTERM'))
process.on('exit', () => removePidfile())
// ⭐ 父死子亡（2026-11-02）：后端自己查宿主 pid。
//   管道 EOF 和心跳文件两条都实测失败，已删。详见 watchOwner 上面的注释。
watchOwner()

main().catch(e => { console.error('[memory3] 启动失败:', e); process.exit(1) })

