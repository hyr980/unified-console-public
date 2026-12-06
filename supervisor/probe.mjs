// 进程探测：判断「这个端口上跑的是不是我们要的那个服务」。
//
// ⚠️ 为什么要判身份，不能只看端口通不通：
//   3.0 的老事故是 pidfile 里记的 pid 不是后端的 pid（netstat 把 19391 报在
//   「the coding assistant」名下，实际是插件 spawn 的 node 子进程）。
//   4.0 起同一台机器上会同时有生产实例和开发实例、还有旧版残留，
//   端口号对得上**不等于**对面是我们要的那份 —— 必须让对面自报家门。
//
// 判据只有一条：GET /health 能回 JSON、且 service 字段等于预期值。
// 回 404 / 405 / 别的 service ⇒ 打错靶，不是"服务坏了"。

/** 连一个端口（判服务在不在别用 Get-NetTCPConnection，直接连） */
export async function probePort(port, timeoutMs = 800) {
  try {
    const r = await fetch(`http://127.0.0.1:${port}/health`, {
      signal: AbortSignal.timeout(timeoutMs),
    })
    if (!r.ok) return { up: true, ok: false, httpStatus: r.status, error: `HTTP ${r.status}` }
    const body = await r.json().catch(() => null)
    return { up: true, ok: true, body }
  } catch (e) {
    const msg = String((e && e.message) || e)
    // 连不上 ⇒ 端口没人听；超时也归这一档（本机回环，800ms 够）
    return { up: false, ok: false, error: msg }
  }
}

/**
 * 认领一个服务。
 *
 * ⚠️⚠️ **光比 `service` 字段不够**（2026-11-17 真实宿主联调前发现的真缺口）：
 *    3.0 的运行版（`<MEM3_HOME>/service/index.mjs`）和 4.0 后端
 *    在 `/health` 里**都自报 `service: "memory3"`** —— 那是同一个后端代码，
 *    3.0 是它的老版本、4.0 是这一份。
 *    ⇒ 开工前实测：生产配置（19391）`identify()` 直接回 `ready`，
 *      托管会**把 3.0 的真库当成自己的记忆库认领** —— 一启动就在真库上跑。
 *    这跟"打错靶子"是同一类错，只是靶子长得一样。
 *
 * ⇒ 判据补第二条：**`root` 字段（自报的数据根）必须落在我们这套实例的数据根下**。
 *   · 4.0 后端 `/health` 已经回 `root`（`PATHS.root` = 后端包根）；
 *   · 认它是否等于/位于 `DATA_ROOT` 的同一条下 —— 只要求"同一个 DSH-data 家族"太松，
 *     要的是**这台机器的这一套**：比 `root` 与 `expectedRoot` 的前缀。
 *   · 老后端没有 `root`（3.0 有 `root`、指向 `记忆库3.0\`）⇒ 对不上 ⇒ `foreign`。
 *
 * ⚠️ 为什么不直接比 `db` 路径：`db` 在 4.0 里是 `DATA_ROOT/memory/mem.db`、
 *    在 3.0 里是 `<MEM3_HOME>/data/mem.db` —— 比 `db` 也行，
 *    但 `root` 更稳（`db` 可能被 `MEM3_DB` 单独指走，而 `root` 是部署根）。
 *    两个都比，任一个能证明"不是我们这套"就判 foreign。
 *
 * @param {number} port
 * @param {string} expectService `/health` 自报的 service
 * @param {number} [timeoutMs]
 * @param {{expectedRoot?:string}} [opts] 这套实例的数据根；给了就要求对面自报的 root 落在它下面
 * @returns {{state:'ready'|'foreign'|'down', detail:string, body?:object}}
 *   ready   对面是我们要的那个服务（且属于这套实例）
 *   foreign 端口有人听，但自报家门不对（旧实例／别的程序／3.0 运行版）
 *   down    没人听
 */
export async function identify(port, expectService, timeoutMs = 800, opts = {}) {
  const p = await probePort(port, timeoutMs)
  if (!p.up) return { state: 'down', detail: p.error || '连接失败' }
  if (!p.ok) return { state: 'foreign', detail: `有响应但不是健康接口（${p.error}）` }
  const svc = p.body && p.body.service
  if (svc !== expectService) {
    return { state: 'foreign', detail: `自报 ${String(svc)}，预期 ${expectService}`, body: p.body }
  }
  // ⭐ 第二条判据：是不是**我们这套**（见上面那段注释）
  const want = opts && opts.expectedRoot
  if (want) {
    // ⚠️ 优先看 `dataRoot`（4.0 新加的、明确指"这套实例的数据根"），
    //    再看 `root`／`db` 兜底。3.0 运行版只有 `root`（指向 `DSH-data\记忆库3.0\`），
    //    对不上 ⇒ foreign —— 那正是要挡的那一档。
    const got = String((p.body && (p.body.dataRoot || p.body.root || p.body.db)) || '')
    if (!got) {
      return { state: 'foreign', detail: `自报 service 对，但没报数据根（分不出是不是我们这套）`, body: p.body }
    }
    if (!isUnder(got, want) && !isUnder(want, got)) {
      return { state: 'foreign', detail: `数据根不是这套：对面 ${got}，我们 ${want}`, body: p.body }
    }
  }
  return { state: 'ready', detail: 'ok', body: p.body }
}

/** `child` 是否落在 `parent` 目录下（大小写不敏感，容忍尾部分隔符） */
function isUnder(child, parent) {
  const norm = (s) => String(s || '').replace(/[\\/]+$/, '').toLowerCase()
  const c = norm(child)
  const p = norm(parent)
  if (!c || !p) return false
  if (c === p) return true
  // ⚠️ 必须带分隔符再比：`<a>/b` 不该算在 `<a>/bc` 下面
  return c.startsWith(p + '\\') || c.startsWith(p + '/')
}

/** 等某个条件成立，返回是否成立（自己不睡整轮，短轮询） */
export async function waitFor(fn, { timeoutMs = 20000, intervalMs = 250 } = {}) {
  const deadline = Date.now() + timeoutMs
  for (;;) {
    const r = await fn()
    if (r) return r
    if (Date.now() > deadline) return null
    await new Promise((res) => setTimeout(res, intervalMs))
  }
}
