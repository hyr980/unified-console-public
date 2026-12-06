/**
 * hostproof（真实宿主联调）这一套实例的端口与「已知默认端口清单」—— **正本只在这里写一次**。
 *
 * ⚠️ 为什么单独拆出来（2026-12-05）：
 *   原来这几个端口写死在 `tools/hostproof.mjs` 的 ENV 里，而"这一套到底占了哪些号"
 *   这件事**没有任何地方能自证**。结果撞了两处硬碰（审查报告指出的就是这两条）：
 *     ① `CONSOLE_PORT: 19396` 正是抖音后端的默认值（`shared/env.mjs:42`、
 *        `backend/douyin/server.mjs:14`），而 hostproof **没设 DOUYIN_PORT**
 *        ⇒ supervisor 起抖音时拿到的还是 19396 ⇒ 必然 EADDRINUSE、两路有一路起不来。
 *     ② `BILI_PORT: 19397` 正是宿主插件反向端点的默认值（`host/plugin/lib/index.js:65`）
 *        ⇒ 插件报门牌号时撞上 B 站后端，门牌号没有、唤不醒。
 *   根子不是"选错了号"，而是**选号的时候没有一份可核对的清单**。所以这里把
 *   「已知全部默认端口」也一并列出来，让 hostproof 自己能在启动前自检（见 assertNoClash）。
 *
 * ⚠️ 放在 `shared/` 而不是 `tools/`：消费方既有 `tools/*`（hostproof 与三套联调脚本），
 *    也有 `host/antigravity/*`（宿主侧的 hostproof profile）。放 tools/ 会让 host 反过来依赖 tools。
 *
 * ⚠️ 纯数据 + 纯函数，**不读环境、不起服务、不写文件**：
 *    测试（`tools/test-port-clash.mjs`）要能在不启动任何进程的前提下验它。
 */

/**
 * ⭐ 已知的全部默认端口（2026-12-05 按源码逐个核过，出处写在 `src` 里）。
 *
 * ⚠️ 加新服务时**先把默认值登记到这里**，再选端口 —— 不登记就等于没被兜住。
 *    每条的 `src` 是正本位置；那边改了端口这里也得跟着改，否则清单会撒谎
 *    （所以 `tools/test-port-clash.mjs` 还会直接从源码里抠一遍来交叉验证，不只信这份清单）。
 */
export const KNOWN_DEFAULTS = [
  // ── 生产实例 ──
  { port: 19395, name: '控制面（生产）', src: 'shared/env.mjs PORTS.control' },
  { port: 8787, name: '办公室后端（生产）', src: 'shared/env.mjs PORTS.office / backend/office/http-api.js DEFAULT_PORT' },
  { port: 19391, name: '记忆库后端（生产）', src: 'shared/env.mjs PORTS.memory / backend/memory/service/index.mjs' },
  { port: 19394, name: 'B 站后端（生产）', src: 'shared/env.mjs PORTS.bili / backend/bili/server.mjs' },
  { port: 19396, name: '抖音后端（生产）', src: 'shared/env.mjs PORTS.douyin / backend/douyin/server.mjs:14' },
  // ── 开发实例（tools/dev.mjs 那套）──
  { port: 29395, name: '控制面（开发）', src: 'tools/dev.mjs ENV.CONSOLE_PORT' },
  { port: 27887, name: '办公室后端（开发）', src: 'tools/dev.mjs ENV.OFFICE_PORT' },
  { port: 29391, name: '记忆库后端（开发）', src: 'tools/dev.mjs ENV.MEM3_PORT' },
  { port: 29394, name: 'B 站后端（开发）', src: 'tools/dev.mjs ENV.BILI_PORT' },
  { port: 29396, name: '抖音后端（开发）', src: 'tools/dev.mjs ENV.DOUYIN_PORT' },
  // ── 宿主插件／各 Agent 回调（门牌号）──
  { port: 19397, name: '宿主插件反向端点（门牌号）', src: 'host/plugin/lib/index.js:65 DEFAULTS.port' },
  { port: 19392, name: 'Antigravity 回调端口', src: 'host/antigravity/lib/config.mjs DEFAULTS.callbackPort' },
  { port: 19393, name: 'Codex 回调端口（原唤醒守护）', src: 'host/codex/lib/codex-config.mjs DEFAULTS.callbackPort' },
  // ── 被别的东西占掉、同样不能选的号 ──
  { port: 19390, name: 'DSH 主进程自占', src: 'backend/memory/service/index.mjs:66 注释（实测被占）' },
  { port: 19388, name: '历史占用（门牌号旧址）', src: 'host/plugin/lib/index.js:62 注释（实撞过）' },
]

/**
 * ⭐ hostproof 这一套的端口分配（2026-12-05 重排）。
 *
 * 为什么要**离开 19396~19399**：那一段里 19396 是抖音生产默认、19397 是 DSH 门牌号，
 * 四个号里两个已经被真实默认值占着，"想用一组连续的号"这个初衷跟"不许撞默认值"
 * 直接冲突。与其在里面挑两个空档，不如整段挪到一段**至今没被任何默认值用过**的区间：
 * `19370~19374`。仍然是连续一组（风格不变），但每个号在 KNOWN_DEFAULTS 里都查无此号。
 *
 * 为什么下界取 19370：这一段（19370~19389）在整仓 grep 里只有注释提过 19388/19387
 * 两个历史地址、没有一处真实使用；而 1939x 那一片已经被生产/开发/门牌号占满，
 * 往上排（19374 起步）迟早重新蹭回 1938x/1939x 的历史号。
 */
export const HOSTPROOF_PORTS = {
  /** 控制面（托管进程自己） */
  CONSOLE_PORT: 19370,
  /** 办公室后端 */
  OFFICE_PORT: 19371,
  /** 记忆库后端 */
  MEM3_PORT: 19372,
  /** B 站后端 */
  BILI_PORT: 19373,
  /**
   * 抖音后端 —— ⚠️ 这一条是本次修的**要害**：
   *   原来 hostproof 根本没设它，于是 `shared/env.mjs` 的 `PORTS.douyin` 拿默认 19396，
   *   而 19396 同时是 hostproof 的控制面 ⇒ supervisor 一拉抖音就 EADDRINUSE。
   *   显式给一个自己的号，别再靠 fallback 兜 —— 只靠默认值兜的脚本，
   *   等默认值一改就会**静默**改行为。
   */
  DOUYIN_PORT: 19374,
}

/** 端口键 → 语义（守卫报错时说人话用） */
export const PORT_SERVICE = {
  CONSOLE_PORT: 'control',
  OFFICE_PORT: 'office',
  MEM3_PORT: 'memory',
  BILI_PORT: 'bili',
  DOUYIN_PORT: 'douyin',
}

/**
 * 找出这组端口里**与已知默认值重合**的那些。
 *
 * @param {Record<string, number|string>} ports 要检查的端口组（形如 HOSTPROOF_PORTS）
 * @param {Array<{port:number,name:string,src:string}>} [known] 已知默认值清单
 * @returns {Array<{key:string, port:number, clashesWith:{port:number,name:string,src:string}[]}>}
 *   空数组 = 干净（不撞）。每项列出撞上的那条默认值，供报错时直呼其名。
 */
export function findClashes(ports, known = KNOWN_DEFAULTS) {
  const out = []
  for (const [key, raw] of Object.entries(ports)) {
    const port = Number(raw)
    if (!Number.isInteger(port)) continue
    const hits = known.filter((k) => k.port === port)
    if (hits.length > 0) out.push({ key, port, clashesWith: hits })
  }
  return out
}

/**
 * 组内自查：同一组里有没有两个键抢同一个号。
 *
 * ⚠️ 这条和 findClashes 是两件事：那个查"跟外面的默认值撞"，
 *    这个查"自己人跟自己人撞"（改端口时手滑写重了，一样起不来，但报错会很难读）。
 *
 * @returns {Array<{port:number, keys:string[]}>} 空数组 = 组内无重复
 */
export function findDuplicates(ports) {
  const byPort = new Map()
  for (const [key, raw] of Object.entries(ports)) {
    const port = Number(raw)
    if (!Number.isInteger(port)) continue
    if (!byPort.has(port)) byPort.set(port, [])
    byPort.get(port).push(key)
  }
  return [...byPort.entries()]
    .filter(([, keys]) => keys.length > 1)
    .map(([port, keys]) => ({ port, keys }))
}

/** 把撞车结果排成一段人能直接读懂的话（空数组回空串） */
export function describeClashes(clashes) {
  return clashes
    .map(({ key, port, clashesWith }) => {
      const who = clashesWith.map((k) => `${k.name}（${k.src}）`).join('、')
      return `  · ${key}=${port} 撞上 ${who}`
    })
    .join('\n')
}

/**
 * 守卫：撞了就把话说清并退出，不撞就静默放行。
 *
 * ⚠️ 退出码用 1（不是 2）：2 在这套脚本里已经表示"起了但没就绪"，
 *    端口撞车是**启动前的配置错误**，两者不该混。
 *
 * @param {object} [opts]
 * @param {Record<string, number|string>} [opts.ports] 要检查的端口组（默认 HOSTPROOF_PORTS）
 * @param {(s:string)=>void} [opts.onError] 报错出口（默认 stderr，测试可注入）
 * @param {(code:number)=>void} [opts.onExit] 退出动作（默认 process.exit(1)，测试可注入）
 * @returns {{ok:boolean, clashes:Array, duplicates:Array}}
 */
export function assertNoClash({ ports = HOSTPROOF_PORTS, onError, onExit } = {}) {
  const clashes = findClashes(ports)
  const duplicates = findDuplicates(ports)
  if (clashes.length === 0 && duplicates.length === 0) return { ok: true, clashes, duplicates }

  const lines = ['', '❌ hostproof 端口撞车，没启动（撞上就必然 EADDRINUSE，起了也是白起）']
  if (clashes.length > 0) {
    lines.push('  与已知默认端口重合：')
    lines.push(describeClashes(clashes))
  }
  if (duplicates.length > 0) {
    lines.push('  组内自己人撞自己人：')
    for (const d of duplicates) lines.push(`  · ${d.port} 同时被 ${d.keys.join(' / ')} 使用`)
  }
  lines.push('')
  lines.push('  改法：改 shared/hostproof-ports.mjs 的 HOSTPROOF_PORTS，')
  lines.push('        选一个 KNOWN_DEFAULTS 里没登记的号（那些号已经被默认值占着）。')
  lines.push('')
  const emit = onError || ((s) => process.stderr.write(s))
  emit(lines.join('\n'))
  const exit = onExit || ((code) => process.exit(code))
  exit(1)
  return { ok: false, clashes, duplicates }
}
