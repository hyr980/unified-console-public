/**
 * 永久层记忆注入段（`console-memory`）。
 *
 * 从 `host/plugin/lib/index.js` 拆出，保持行为与注释逐字一致：
 * - 按会话冻结（防止前缀缓存失效）
 * - 单飞去重（`injectInflight`）
 * - 落盘快照（跨宿主重启沿用同一份）
 * - 首轮未就绪时在 `system-prompt/assemble` 短等待并兜底 `OPENING_FALLBACK`
 */

import fs from 'node:fs'
import path from 'node:path'
import crypto from 'node:crypto'
import { OPENING_FALLBACK } from '../../../shared/opening.mjs'
import { withSessionHint } from '../../../shared/session-hint.mjs'
import { makeSubagentPromptFilter } from './prompt-scope.mjs'

export function createInjectSection({
  ctx,
  cfg,
  base,
  isRealHost,
  memoryBase,
  sectionName = 'console-memory',
  sessionIdOf,
  warn,
}) {
  /** 注入段的缓存：会话 → 文本。**会话内绝不重算**，否则前缀缓存当场归零。 */
  const injectFrozen = new Map()
  /**
   * 注入快照的落盘目录（跨宿主重启沿用同一份）。
   *
   * ⚠️⚠️ 2026-11-18 修（实测）：原条件是 `cfg.agentId === derivedId`，
   *    意思是"只有身份从宿主推导出来时才落盘"。生产 profile 里 `agentId` 是显式写的
   *    `fish`，而宿主 exe 名推导出来是 `the-coding-assistant` ⇒ 两者不等
   *    ⇒ **fish 这边一个快照文件都没写过**（`<DSH_DATA_HOME>/dsh/data/console-host` 根本不存在），
   *    而 antigravity（exe 名和 id 一致）那边是有的。同一份代码，两边行为相反。
   *    ⇒ 判据改成「是不是真的跑在宿主里」：判据用 `derivedId` 且排除 `node`
   *      （验收脚本把插件跑在 node 进程里，那种场合不该往 DSH_HOME 写东西）。
   *    ⚠️ 显式给了 `injectSnapshotDir` 就一律听它的（测试就是这么做的）。
   */
  const snapshotRoot = cfg.injectSnapshotDir ?? (isRealHost && process.env.DSH_HOME
    ? path.join(process.env.DSH_HOME, 'console-host', 'inject-snapshots') : null)
  const snapshotFile = (sid) => snapshotRoot && path.join(snapshotRoot,
    crypto.createHash('sha256').update(JSON.stringify([base, cfg.agentId, sid])).digest('hex') + '.json')
  /** 还没有会话身份时用的那一份（宿主一开始组装就没有 id，不能因此完全没有记忆段） */
  let injectBoot = ''
  /** 开机那份是哪一版（跟 `since` 配对用，见 fetchInjectText 注释） */
  let injectBootVersion = ''
  /**
   * 在途请求：`null` → 开机那份；`<sessionId>` → 该会话那份。
   *
   * ⚠️ 为什么需要它（2026-11-18 GPT 评审第 2 条，原文判定见交接）：
   *    原来只有"已缓存就返回"，**没有"正在请求就等着"**。
   *    两个预热并发时（开机预热的尾巴 与 首次工具调用的预热 撞上），
   *    两边都判"还没缓存"⇒ 各发一次请求 ⇒ 回来两次
   *    ⇒ 后回来的那份把先写入的**覆盖**掉，前一份白算，而且下游看到的是"晚一点才出现的内容"。
   *
   * ⚠️ 坑不是 `injectBoot` 和 `injectFrozen` 互相覆盖（那是我一开始的误判）：
   *    它们是两个**不同的 key**（null vs sessionId），各写各的，撞不上。
   *    真冲突是**同一个 key 被并发请求两次**。
   *
   * ⇒ 单飞：同一个 key 的并发调用共享同一次请求，谁都不多发。
   */
  const injectInflight = new Map()   // key -> Promise<void>

  function freezeInjection(sid, text, version = '') {
    if (injectFrozen.has(sid)) return
    injectFrozen.set(sid, { text, version })
    const file = snapshotFile(sid)
    if (!file) return
    // A write-once file keeps the exact admitted snapshot across a host restart.
    const temp = file + '.' + crypto.randomUUID() + '.tmp'
    fs.promises.mkdir(snapshotRoot, { recursive: true }).then(async () => {
      try {
        // ⚠️ 版本号要跟着快照一起存：重载后如果再问后端「这份还新不新」，
        //    手里得有当初那份的版本，否则只能当首次注入白问一遍。
        await fs.promises.writeFile(temp, JSON.stringify({ text, version }), { flag: 'wx', mode: 0o600 })
        await fs.promises.link(temp, file)
      } catch (e) {
        if (e?.code !== 'EEXIST') warn('保存会话注入快照失败：', String(e?.message || e))
      } finally {
        await fs.promises.unlink(temp).catch(() => {})
      }
    }).catch((e) => warn('创建会话注入快照目录失败：', String(e?.message || e)))
  }

  /**
   * 取一次注入文本。
   *
   * ⚠️⚠️ 三个都不能省：
   *   ① **身份走请求头 `x-mem3-agent`**（2026-11-18 修的那个事故：不带头的请求一律被拒）；
   *      插件的 agentId 是**从宿主 exe 推导**的，AI 改不了，所以这个头不会撒谎。
   *   ② **失败返回空串、绝不抛** —— `section.text` 抛错会让整个提示词组装失败，
   *      用户连话都发不出去。宁可这次没有记忆段，也不能让人开不了口。
   *   ③ **按会话冻结** —— section 是每一步都被调用的；不冻的话每一轮的文本都得重算，
   *      只要有任何一个字不同，前缀缓存就从那个 token 起全废（3.0 实测过 2.56% 命中率）。
   *
   * ⚠️ 这是个**异步**函数，只能被「预热」调用，不能被 `text()` 直接调
   *    （宿主调 text 是同步的）。text() 只读缓存。
   *
   * ⭐ 4.0（2026-11-18，生产串注修复第 3 条）：**带上 `since`**。
   *    `/inject` 有一套「版本指纹 ＋ 该不该重注」的协议（`injectDecide`），
   *    但插件原来只传 `?budget=`，一个 `since` 都不带 ⇒ 后端每次都判 `first` ⇒
   *    那套协议在生产链路上是**死代码**，只有测试脚本（smoke-bucket-auth 等）在传。
   *    ⚠️ 这里传的是**本会话已经冻结的那份的版本**：
   *      冻结过 ⇒ 版本对得上 ⇒ 后端回 `needInject:false`、`chars:0`，不发文本（省一次序列化）；
   *      没冻结过 ⇒ 空串 ⇒ 后端按首次注入处理。语义与"每会话一次"完全一致。
   */
  async function fetchInjectText(sessionId) {
    const key = sessionId || null
    if (key && injectFrozen.get(key)) return
    if (!key && injectBoot) return
    // ⭐ 单飞：同一份已经在路上，就别再发第二个请求（见 injectInflight 注释）
    const running = injectInflight.get(key)
    if (running) return running
    const job = (async () => {
      try {
        if (key) {
          const file = snapshotFile(key)
          if (file) {
            try {
              const saved = JSON.parse(await fs.promises.readFile(file, 'utf8'))
              if (typeof saved.text === 'string') {
                if (!injectFrozen.has(key)) injectFrozen.set(key, { text: saved.text, version: String(saved.version || '') })
                return
              }
            } catch (e) {
              if (e?.code !== 'ENOENT') warn('读取会话注入快照失败：', String(e?.message || e))
            }
          }
        }
        const mb = await memoryBase()
        if (!mb) return
        // ⚠️ `since` 只在同一份已经冻过的时候才有意义；没冻过就传空串（＝首次）。
        //    不要传"上一次请求用的版本"之类的东西 —— 那个值插件这边没有正本。
        const since = key ? (injectFrozen.get(key)?.version || '') : (injectBootVersion || '')
        const qs = new URLSearchParams({ budget: String(Number(cfg.injectBudget) || 8000) })
        if (since) qs.set('since', since)
        const r = await fetch(`${mb}/inject?${qs}`, {
          headers: { 'x-mem3-agent': cfg.agentId },
          signal: AbortSignal.timeout(8000),
        })
        const j = await r.json()
        // 后端说"不用重注"时 `chars:0`、没有 text —— 那不是失败，
        // 但也不能拿它覆盖已有快照（会变成用空串把好的冻掉）。
        if (j && j.ok && j.needInject === false) return
        const text = (j && j.ok && j.text) ? String(j.text) : ''
        const version = (j && j.ok && j.version) ? String(j.version) : ''
        if (!text) return
        // 带着当前会话 ID 追加一行提示：MCP 拿不到会话，只能靠模型在
        // memory_search / memory_get 调用里把 session 填上。
        const hinted = withSessionHint(key, text)
        if (key) {
          freezeInjection(key, hinted, version)
        } else {
          injectBoot = hinted
          injectBootVersion = version
        }
      } catch (e) {
        // 拿不到就空着 —— 这条链路任何一环坏掉都只记日志，不挡对话
        warn('取注入段失败（不影响对话）：', String((e && e.message) || e))
      } finally {
        injectInflight.delete(key)
      }
    })()
    injectInflight.set(key, job)
    return job
  }

  const registerInjectSection = () => {
    if (cfg.injectSection === false) return null
    // ⚠️ 用 ctx.get 取（拿不到就 undefined），别用 ctx.systemPrompt 直接点 ——
    //    服务缺失时后者会抛，把「注入做不到」升级成「插件整个加载不了」。
    const sp = ctx.get('systemPrompt')
    if (!sp || typeof sp.section !== 'function') return null
    // 子代理不属于「主人」这个顶层身份：不给它塞永久层记忆（`console-memory`）。
    // 单独开关默认开启；关闭它可恢复旧行为（子代理也拿记忆）。
    const skipSubagent = makeSubagentPromptFilter(cfg)
    const offSection = sp.section({
      name: sectionName,
      // 负数＝排在系统提示词最前面。3.0 用 -100，保持一致，别让两套注入的顺序打架。
      order: Number(cfg.injectOrder) || -100,
      /**
       * ⚠️ 必须同步。这里只读缓存，绝不发请求：
       *    宿主在组装提示词的每一步都会调用它，await 不了；真去等网络的话
       *    这一步的提示词就没法组装了。内容由 `fetchInjectText` 提前预热。
       */
      text: (context) => {
        if (cfg.injectSection === false) return ''
        if (skipSubagent(context)) return ''
        const sid = sessionIdOf({ agent: context && (context.agent || context.scope) })
        return sid ? injectFrozen.get(sid)?.text ?? '' : injectBoot
      },
      interpolate: false,
    })
    // The host evaluates section providers synchronously, then awaits this presentation hook.
    const offAssembly = ctx.on('system-prompt/assemble', async (_assembly, context, next) => {
      const presentation = await next()
      // 子代理：不仅在 section.text 里返回空，连预热/兜底快照都不做，避免给它们写快照文件。
      if (skipSubagent(context)) return presentation
      const section = presentation?.sections?.find((entry) => entry.name === sectionName)
      if (!section || context?.signal?.aborted) return presentation
      const sid = sessionIdOf({ agent: context?.agent || context?.scope })
      if (!sid) return presentation
      if (!injectFrozen.has(sid)) {
        const signal = context?.signal
        let timer
        let release
        const deadline = new Promise((resolve) => {
          release = resolve
          timer = setTimeout(resolve, Math.min(5000, Math.max(0, Number(cfg.injectWaitMs) || 0)))
          signal?.addEventListener('abort', release, { once: true })
        })
        try {
          await Promise.race([fetchInjectText(sid), deadline])
        } finally {
          clearTimeout(timer)
          signal?.removeEventListener('abort', release)
        }
        if (signal?.aborted) return presentation
        if (!injectFrozen.has(sid)) {
          freezeInjection(sid, withSessionHint(sid, OPENING_FALLBACK), 'fallback-manual')
          warn('首轮记忆注入未就绪，本会话用固定手册入口继续：', sid)
        }
      }
      return {
        ...presentation,
        sections: presentation.sections.map((entry) => entry === section
          ? { ...entry, text: injectFrozen.get(sid)?.text ?? '', interpolate: false }
          : entry),
      }
    })
    return () => {
      if (typeof offAssembly === 'function') offAssembly()
      if (typeof offSection === 'function') offSection()
    }
  }

  return { fetchInjectText, registerInjectSection }
}
