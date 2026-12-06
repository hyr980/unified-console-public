// 统一路径：所有路径都从「包根」算，**绝不写死盘符**
// 这样整个 dsh-memory 文件夹拷到 U 盘 / 另一台电脑 / 任意目录，一行代码都不用改。
import { fileURLToPath } from 'node:url'
import { dirname, join, resolve } from 'node:path'

const HERE = dirname(fileURLToPath(import.meta.url))   // …/service/lib
const ROOT = resolve(HERE, '..', '..')                 // 包根

export const ROOT_DIR = ROOT

export const PATHS = {
  root: ROOT,
  data: join(ROOT, 'data'),
  db: join(ROOT, 'data', 'mem.db'),
  // ⭐ 2026-11-01 三桶分开：这两个是「永久层」的独立库，跟主库（events）物理隔开。
  //    user = 关于用户；agent = 关于我自己。
  //    为什么不塞主库：它们不进融合检索、不进遗忘曲线、不建向量，混进去必然被污染。
  userDb: join(ROOT, 'data', 'user.db'),
  agentDb: join(ROOT, 'data', 'agent.db'),
  // 交接库（2026-11-02 分家）：和 mem.db 物理分开，各自一套 items 表与索引
  handoverDb: join(ROOT, 'data', 'handover.db'),
  exports: join(ROOT, 'data', 'exports'),
  aliases: join(ROOT, 'data', 'aliases'),
  attachments: join(ROOT, 'data', 'attachments'),   // 附件真身（一条一个 <itemId> 目录）
  models: join(ROOT, 'models'),
  model: join(ROOT, 'models', 'bge-small-zh-v1.5'),
  service: join(ROOT, 'service'),
  plugin: join(ROOT, 'plugin'),
}

/** 允许用环境变量覆盖（跑实验、跑多份副本时有用），不设就用包内默认 */
export function dbPath() {
  return process.env.MEM3_DB || PATHS.db
}

/**
 * 数据目录 —— **3.1 新增，凡是要拼库文件名的地方都必须走它**。
 *
 * ⚠️ 为什么非加不可（2026-11-17 写 3.1 的测试时撞到的）：
 *   插件侧早就支持 `MEM3_DATA_DIR`（跑测试、起第二份实例都用它），
 *   而 service 侧一直只认包内的 `PATHS.data` —— 两边口径不一致。
 *   后果很具体：拿 `MEM3_DATA_DIR` 指向临时目录跑测试，
 *   主库（有 MEM3_DB）落在临时目录，**人设卡库却仍然去写真的 data/**，
 *   测试把真库改了都不知道。这类事故不报错，只会悄悄写错地方。
 *
 * ⇒ 判据只有一条：**拼 data 下的路径，一律先问 dataDir()**，别再直接用 PATHS.data。
 */
export function dataDir() {
  return process.env.MEM3_DATA_DIR ? resolve(process.env.MEM3_DATA_DIR) : PATHS.data
}

/** data 下的某个文件（data/agents/x.db、data/user.db …） */
export function dataFile(...parts) {
  return join(dataDir(), ...parts)
}
export function exportsDir() {
  return dataFile('exports')
}
export function attachmentsDir() {
  return process.env.MEM3_ATTACH ? resolve(process.env.MEM3_ATTACH) : dataFile('attachments')
}
/**
 * 交接库（2026-11-02 用户定：**必须物理分开**）。
 *
 * 为什么非分不可（用户原话）：「你不分库的话在同一个库你索引有可能会搜到交接文件的」。
 * 实测确实如此：115 条交接全都带着向量，同一个向量池里，搜知识时它们会占候选名额，
 * 甚至被当成"已有记忆"把新知识并吞掉（`remember` 的判重就是靠这个池子）。
 * 靠 `domain` 字段过滤是**约定**，靠分库才是**保证** —— 约定会被漏掉的调用点破掉
 * （2026-11-02 就漏过一处：remember 判重没传 domains）。
 */
export function handoverDbPath() {
  // ⚠️ 2026-11-17 修：原来 fallback 是 PATHS.handoverDb（包根 data/），
  //    ⇒ 设了 MEM3_DATA_DIR 跑测试实例时，主库落在临时目录、**交接库仍写进真 data/**，
  //    跑一次测试就把生产交接库改了，而且不报错（同一类事故 dataDir() 那条注释里也记过）。
  //    一律走 dataFile()：拼 data 下的路径只认一个入口。
  return process.env.MEM3_DB_HANDOVER || dataFile('handover.db')
}
/** 关于用户的库（3.1：跟 agent 无关，全机唯一一份） */
export function userDbPath() {
  return process.env.MEM3_DB_USER || dataFile('user.db')
}
export function modelDir() {
  return process.env.MEM3_MODEL || PATHS.model
}

/**
 * ⭐ 4.0：调用的**作者身份**（不是"这条属于谁"，那个是 agent_key）。
 *
 * ⚠️ 为什么不能复用 resolveAgent()：那个函数**没有头就退回默认 agent 'lead'** ——
 *    那对"读写哪个人设卡"是对的（默认当然是我），但对**署名**是灾难：
 *    任何没带身份的调用都会把条目记到我名下，而且事后分不出来。
 *    ⇒ 署名这条路必须返回空，空＝"没记录作者"，不是"作者是 维护 Agent"。
 *
 * ⚠️ 显示名走 `x-mem3-agent-name-b64`（base64(UTF-8)）：
 *    HTTP 头只能是 ASCII，中文昵称直接塞头会让**整个请求发不出去**
 *    （fetch 在发请求前就抛 "Cannot convert argument to a ByteString"），
 *    而报错完全看不出是昵称的问题（2026-11-17 实撞）。
 *    仍然接受旧的 `x-mem3-agent-name`（纯 ASCII 时能用），优先级 b64 高。
 *
 * @param {object} headers 请求头
 * @returns {{id:string, name:string}} id 为空串表示没有身份
 */
export function resolveAuthor(headers) {
  const h = headers || {}
  const rawId = String(h['x-mem3-agent'] || h['X-Mem3-Agent'] || '').trim().toLowerCase()
  let name = ''
  const b64 = h['x-mem3-agent-name-b64'] || h['X-Mem3-Agent-Name-B64']
  if (b64) {
    try { name = Buffer.from(String(b64), 'base64').toString('utf8').trim() } catch { name = '' }
  }
  if (!name) name = String(h['x-mem3-agent-name'] || h['X-Mem3-Agent-Name'] || '').trim()
  if (!rawId) return { id: '', name: '' }
  // 只收安全字符：它会进库、进列表、将来可能进导出文件名
  const safe = rawId.replace(/[^a-z0-9_-]/g, '-').replace(/-{2,}/g, '-').replace(/^-|-$/g, '')
  if (!safe) return { id: '', name: '' }
  return { id: safe, name: name || safe }
}
