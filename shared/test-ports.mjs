/**
 * 测试脚本「连哪套环境」的**唯一正本**：默认隔离，真实日用环境必须显式选择。
 *
 * ⚠️ 为什么要有这个文件（2026-12-05，hajimi 经 dot 定）：
 *   验收脚本原来把生产端口**写死**在各自 spawn 的 env 里 ——
 *   `CONSOLE_PORT: '19395' / OFFICE_PORT: '8787' / MEM3_PORT: '19391' / BILI_PORT: '19394'`。
 *   于是"跑一次测试"＝"对日用环境跑一次"，而且这件事**看不出是故意的**：
 *   · 这些脚本会读写真的记忆库、交接库、办公室账本、控制面的 agents.json；
 *   · 其中 `test-codex-mcp-entry.mjs` 还会 POST 把 codex 那张卡的 model 清空再补回，
 *     `test-bili-console.mjs` 会自己 spawn/杀 B 站后端（写死 19394 ⇒ 可能顶掉真的那个）。
 *   ⇒ 用户定的话（原文）：「那 7 个脚本默认只连隔离环境，真实日用环境只能显式选择，
 *     不要往日用环境跑测试。」
 *
 * ⭐ 机制只有一条：**看 `CONSOLE_TEST_TARGET`**。
 *   · 不设 / 设成 `isolated` ⇒ 连本文件里的隔离端口（`TEST_PORTS`）；
 *   · 设成 `live`        ⇒ 才连生产端口，并且**在 stderr 打醒目警告**；
 *   · 设成别的值          ⇒ 直接抛错，不猜（猜错就是把测试放到生产上）。
 *
 * ⚠️ 为什么**不**复用 `shared/hostproof-ports.mjs`（两组端口各留一份正本）：
 *   ① 语义不同：hostproof 是「跟生产同构、给人**手动开着**联调」的一套实例，
 *      有自己长期存在的数据根（`.dev/hostproof/data`）；测试要的是「跑完即弃」。
 *      让测试默认连 hostproof 就会有两个坏后果 —— 要求那套实例必须先起着（否则测试全红），
 *      而测试造的数据（交接条目、竞争档）会**写进人正在用的联调数据根**。
 *   ② 两套可以同时存在：测试在 19375~19379 起实例时，hostproof 那套（19370~19374）照跑不误，
 *      互不抢口。如果把两件事挤到同一组号上，等于禁止"一边联调一边跑测试"。
 *   ⇒ 共用的是**判据**（`findClashes` / `findDuplicates` 直接 import 那份模块），不是端口号。
 *
 * ⚠️ 本文件是「纯数据 + 纯函数」：不读 process.env（由调用方传进来，测试才能注入），
 *    不起服务、不写文件。`resolveTestTarget()` 的默认参数才碰 process.env。
 */

import { join } from 'node:path'
import { PORTS, REPO_ROOT } from './env.mjs'
import { KNOWN_DEFAULTS, findClashes, findDuplicates } from './hostproof-ports.mjs'

/** 决定连哪套环境的那个环境变量 */
export const TARGET_ENV = 'CONSOLE_TEST_TARGET'
/** 隔离档（默认） */
export const MODE_ISOLATED = 'isolated'
/** 日用环境档（必须显式选） */
export const MODE_LIVE = 'live'

/**
 * ⭐ 测试专用的隔离端口（2026-12-05 选号时逐个核过）。
 *
 * 为什么是 19375~19379：
 *   · 紧接 hostproof 那组（19370~19374）之后，仍然整段「仓库里没有任何真实使用」——
 *     全仓 grep 这几个数字，命中的只有 `backend/memory/models/**\/tokenizer.json`
 *     里的词表条目（那是模型文件里的**数字串**，不是端口），以及本文档自己的声明。
 *   · 与 `KNOWN_DEFAULTS` 登记的每个默认值都不重合（含 19396 抖音、19397 门牌号、
 *     19390 DSH 自占、19388/19387 历史占用）—— 由 `assertTestTarget` 在启动前自检。
 *   · 与 `HOSTPROOF_PORTS`（19370~19374）零重合 ⇒ 两套隔离实例可同时起。
 *   · ⚠️ 别把它们挪回 1939x：那一片已被生产/开发/门牌号占满，挪回去迟早再撞一次
 *     （hostproof 2026-12-05 撞过两个号，见那份文件的头注释）。
 */
export const TEST_PORTS = {
  /** 控制面（托管进程自己） */
  CONSOLE_PORT: 19375,
  /** 办公室后端 */
  OFFICE_PORT: 19376,
  /** 记忆库后端 */
  MEM3_PORT: 19377,
  /** B 站后端 */
  BILI_PORT: 19378,
  /** 抖音后端（测试默认不拉起，端口照样留一个不撞的） */
  DOUYIN_PORT: 19379,
}

/**
 * ⭐ 日用环境那一档的端口。
 *
 * ⚠️ **这里不抄数字**：值直接取 `shared/env.mjs` 的 `PORTS`（生产端口的正本在那边）。
 *    也就是说"live 到底连哪"永远跟 `shared/env.mjs` 一致 —— 那边改默认值，这边跟着变，
 *    不会出现"测试以为在生产、其实连到别处"。
 *    ⚠️ 附带效果：如果调用方自己设了 `CONSOLE_PORT` 之类，live 档就跟着那个走（尊重显式配置）。
 */
export const LIVE_PORTS = {
  CONSOLE_PORT: PORTS.control,
  OFFICE_PORT: PORTS.office,
  MEM3_PORT: PORTS.memory,
  BILI_PORT: PORTS.bili,
  DOUYIN_PORT: PORTS.douyin,
}

/** 端口键 → 语义（报错时说人话用） */
export const PORT_SERVICE = {
  CONSOLE_PORT: '控制面',
  OFFICE_PORT: '办公室',
  MEM3_PORT: '记忆库',
  BILI_PORT: 'B 站',
  DOUYIN_PORT: '抖音',
}

/** 一份人能直接读懂的端口描述，如 `控制面 19375 / 办公室 19376 / …` */
export function describePorts(ports) {
  return Object.entries(ports)
    .filter(([k]) => k in PORT_SERVICE)
    .map(([k, v]) => `${PORT_SERVICE[k]} ${v}`)
    .join(' / ')
}

/**
 * 日用环境那一档的**醒目警告**（live 才打，打 stderr —— 别混进测试结果的 stdout）。
 *
 * ⚠️ 文案要说清三件事：正在对日用环境跑、具体哪些端口、写进去的数据会留下。
 *    只说"注意"不算警告：人得能据此判断"我现在是不是在做一件会留痕的事"。
 */
export function liveBanner(ports) {
  return [
    '',
    '⚠️⚠️⚠️  正在对【日用环境】跑测试  ⚠️⚠️⚠️',
    `  目标：${describePorts(ports)}`,
    '  这是真实数据（记忆、交接、办公室账本、控制面 agents.json、B 站登录态）。',
    '  写入会**留在那里**，不会因为测试结束而回滚。',
    `  能走到这里，只因为你显式设了 ${TARGET_ENV}=live —— 确认这是你要的。`,
    '',
  ].join('\n')
}

/**
 * ⭐ 解析「这次测试连哪套环境」。**不设环境变量 ⇒ 隔离**（这是整套设计的地基）。
 *
 * @param {object} [opts]
 * @param {Record<string,string|undefined>} [opts.env] 环境变量（测试可注入，不传才用 process.env）
 * @param {string} [opts.repoRoot] 仓库根（决定隔离数据根落在哪）
 * @returns {{mode:string, ports:Record<string,number>, dataRoot:string, spawnEnv:Record<string,string>, banner:string, label:string}}
 *   `spawnEnv` 是**给子进程的那一份**（端口 + 数据根，全是字符串），脚本直接 `{ ...process.env, ...spawnEnv }` 即可。
 * @throws {Error} 值既不是空/isolated 也不是 live —— 不猜，直接报错（猜错就是把测试放到生产上）
 */
export function resolveTestTarget({ env = process.env, repoRoot = REPO_ROOT } = {}) {
  const raw = String((env && env[TARGET_ENV]) || '').trim().toLowerCase()

  if (raw === '' || raw === MODE_ISOLATED) {
    const root = join(repoRoot, '.dev', 'test', 'data')
    return {
      mode: MODE_ISOLATED,
      ports: { ...TEST_PORTS },
      dataRoot: root,
      spawnEnv: {
        CONSOLE_PORT: String(TEST_PORTS.CONSOLE_PORT),
        OFFICE_PORT: String(TEST_PORTS.OFFICE_PORT),
        MEM3_PORT: String(TEST_PORTS.MEM3_PORT),
        BILI_PORT: String(TEST_PORTS.BILI_PORT),
        // ⚠️ 数据根必须一起给：只换端口不换根，就是 2026-11-17 那个事故
        //    （端口连隔离实例、数据却读写生产 `data/`）。
        CONSOLE_DATA_ROOT: root,
        MEM3_DATA_DIR: join(root, 'memory'),
        MEM3_DB: join(root, 'memory', 'mem.db'),
        BILI_DATA_DIR: join(root, 'bili'),
        // 实验实例别去写生产的 pidfile（记忆库后端自己的判据，见 index.mjs 那段注释）
        MEM3_NO_PIDFILE: '1',
        // ⚠️ 记忆库默认会挂 GitHub 云同步（后台推送）⇒ 测试实例开着它就是
        //    "把测试数据推到线上私库"。0 是关（见 cloudsync.mjs 的 syncHoursFromEnv）。
        MEM3_CLOUDSYNC_H: '0',
      },
      banner: '',
      label: '隔离',
    }
  }

  if (raw === MODE_LIVE) {
    return {
      mode: MODE_LIVE,
      ports: { ...LIVE_PORTS },
      dataRoot: join(repoRoot, 'data'),
      spawnEnv: {
        CONSOLE_PORT: String(LIVE_PORTS.CONSOLE_PORT),
        OFFICE_PORT: String(LIVE_PORTS.OFFICE_PORT),
        MEM3_PORT: String(LIVE_PORTS.MEM3_PORT),
        BILI_PORT: String(LIVE_PORTS.BILI_PORT),
        CONSOLE_DATA_ROOT: join(repoRoot, 'data'),
      },
      banner: liveBanner(LIVE_PORTS),
      label: '日用环境',
    }
  }

  throw new Error(
    `${TARGET_ENV}=${JSON.stringify(raw)} 不认识。`
    + `只接受两种：不设（＝隔离）或 ${MODE_LIVE}（＝日用环境）。`
    + '⚠️ 这里故意不猜：猜错就是把测试放到真实数据上。',
  )
}

/**
 * ⭐ 守卫：启动前自检，配置错了就**报错退出**，不静默跑。
 *
 * 查三件事（每条都能变红）：
 *   ① **隔离档却拿到了生产端口** ⇒ 报错。这是"有人把 `TEST_PORTS` 改成生产号"或
 *      "resolveTestTarget 被绕过"的唯一当场信号 —— 没有这条，改坏一次就要等数据被写脏才发现。
 *   ② 端口组**组内重复**（两个服务抢一个号）⇒ 报错（起了也起不来）。
 *   ③ **live 档必须打警告**（打 stderr），但不退出 —— 它是显式选的，拦住反而是另一种不听话。
 *
 * ⚠️ 退出码用 1（配置错误），跟 `shared/hostproof-ports.mjs` 的 `assertNoClash` 同一口径。
 *
 * @param {{mode:string, ports:Record<string,number>, banner?:string}} target resolveTestTarget 的结果
 * @param {object} [opts]
 * @param {(s:string)=>void} [opts.onError] 报错出口（默认 stderr，测试可注入）
 * @param {(s:string)=>void} [opts.onWarn] 警告出口（默认 stderr）
 * @param {(code:number)=>void} [opts.onExit] 退出动作（默认 process.exit(1)，测试可注入）
 * @param {Array} [opts.known] 已知默认值清单（默认 KNOWN_DEFAULTS）
 * @returns {{ok:boolean, mode:string, errors:string[], warnings:string[]}}
 */
export function assertTestTarget(target, { onError, onWarn, onExit, known = KNOWN_DEFAULTS } = {}) {
  const errors = []
  const warnings = []
  const mode = String((target && target.mode) || '')
  const ports = (target && target.ports) || {}

  if (mode !== MODE_ISOLATED && mode !== MODE_LIVE) {
    errors.push(`内部错误：未知的测试目标档 ${JSON.stringify(mode)}（应为 isolated / live）`)
  }

  if (mode === MODE_ISOLATED) {
    // ① 隔离档的端口一个都不许落在生产默认值上
    const clashes = findClashes(ports, known)
    if (clashes.length > 0) {
      errors.push('隔离档里出现了**生产端口**，拒绝运行（这些号是真实服务在用的）:')
      for (const c of clashes) {
        const who = c.clashesWith.map((k) => `${k.name}（${k.src}）`).join('、')
        errors.push(`  · ${c.key}=${c.port} 撞上 ${who}`)
      }
      errors.push(`  改法：改 shared/test-ports.mjs 的 TEST_PORTS，选 KNOWN_DEFAULTS 里没登记的号。`)
    }
  }

  // ② 组内不许自己人抢一个号
  const dups = findDuplicates(ports)
  if (dups.length > 0) {
    errors.push('端口组内自己人撞自己人（起了也必然失败）:')
    for (const d of dups) errors.push(`  · ${d.port} 同时被 ${d.keys.join(' / ')} 使用`)
  }

  if (errors.length > 0) {
    const lines = ['', '❌ 测试连接目标配置错误，没开始跑：', ...errors.map((e) => `  ${e}`), '']
    const emit = onError || ((s) => process.stderr.write(s))
    emit(lines.join('\n'))
    const exit = onExit || ((code) => process.exit(code))
    exit(1)
    return { ok: false, mode, errors, warnings }
  }

  // ③ live 档：显式选的，放行但必须留痕
  if (mode === MODE_LIVE) {
    const banner = String((target && target.banner) || liveBanner(ports))
    warnings.push(banner)
    const emit = onWarn || ((s) => process.stderr.write(s))
    emit(banner.endsWith('\n') ? banner : `${banner}\n`)
  }

  return { ok: true, mode, errors, warnings }
}
