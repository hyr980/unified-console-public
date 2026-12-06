// /api/recommend 的参数名契约（2026-12-05）
//
// 修的是这个真 bug：
//   桌面端 `desktop/Services/BiliApiClient.cs:60-64` 发的是 `{ freshIdx, count, lastShowBvids }`，
//   而 `backend/bili/server.mjs` 的 recommend 路由只读 `limit` ⇒ `count` 被**静默忽略**。
//   传 `count:20` 实际永远拿默认 12 条，界面上看不出任何报错。
//   （旧名兼容 `fresh_idx`/`last_show_bvid` 都做了，唯独 `count` 没接上。）
//
// 本套怎么做到"真的验到条数"而不是只 grep 源码：
//   ① 用 `--import` 起一个 ESM loader，把 `node:https` 换成假上游（只认 api.bilibili.com）；
//   ② 假上游按请求里**真实的 `ps` 参数**回那么多条 `item` —— 也就是 B 站按 `ps` 给几条第几条；
//   ③ 起**真后端**（独立端口 + 临时数据根 + 假凭据），走真路由、真 WBI 签名、真解析；
//   ④ 断言"回来的 videos.length 等于传的数量"。
//   ⇒ 参数被忽略时 `ps` 落回默认 12，条数立刻对不上，测试就红。这是端到端，不是碰运气。
//
// 钉住的判据：
//   A. 只传 `count` ⇒ 生效（不是默认 12）
//   B. 只传 `limit` ⇒ 生效
//   C. 两个都传 ⇒ 有明确优先级（`limit` 赢），不报错
//   D. 都不传 ⇒ 走默认 12
//   E. ⭐ 反向验证：把服务端换回"只认 limit"的旧写法 ⇒ A 组必须红（证明本套有区分度）
//
// ⚠️ 本套**不打真实网络**：假上游兜住所有出站请求，不消耗 B 站风控额度。
// ⚠️ 凭据用一份**假 cookie**（只为过 loadCredential 的存在性检查），不读真凭据。
// ⚠️ 反向验证靠 loader 在内存里改写源码，**不往仓库里落任何临时文件**。

import { spawn } from 'node:child_process'
import { mkdtempSync, rmSync, mkdirSync, writeFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join, resolve, dirname } from 'node:path'
import { fileURLToPath } from 'node:url'

const REPO = resolve(dirname(fileURLToPath(import.meta.url)), '..')
const SRV = join(REPO, 'backend', 'bili', 'server.mjs')
const HERE = dirname(fileURLToPath(import.meta.url))
const SHIM = join(HERE, '.tmp-bili-recommend-param')
const DEFAULT_COUNT = 12 // 与 api.mjs 里 `limit = 12` 一致；"没生效"就该落在这个数上
const PORT = Number(process.env.BILI_PARAM_TEST_PORT || 19417)
const OLD_SNIPPET = 'limit: body.limit,'
const NEW_SNIPPET = "limit: readLimit(body, 'limit', 'count'),"
const sleep = (ms) => new Promise((r) => setTimeout(r, ms))

const out = []
function rec(name, ok, detail) {
  out.push({ name, ok })
  console.log(`${ok ? '✅' : '❌'} ${name}${detail ? '  ' + detail : ''}`)
}

// ── 假上游 ──
//
// ⚠️ 判据全在 `ps`：B 站这个口就是按 `ps` 决定给几条。
//    假上游严格照 `ps` 回，于是"服务端有没有把 count 变成 ps"被条数直接暴露出来。
//
// ⚠️ `api.mjs` 的 `rawGet` 调 `httpsRequest({hostname, path, ...}, cb)` —— 传的是
//    **options 对象**不是 URL 字符串，所以这里两种形状都要认。
const SHIM_SRC = `
import { EventEmitter } from 'node:events'

function toUrl(input) {
  if (typeof input === 'string') return new URL(input)
  const o = input || {}
  const host = o.hostname || o.host || 'unknown'
  const p = o.path || '/'
  return new URL(/^https?:\\/\\//.test(p) ? p : 'https://' + host + p)
}

function mockFor(u) {
  const host = u.hostname
  const path = u.pathname
  if (host === 'api.bilibili.com' && path === '/x/web-interface/nav') {
    // WBI key 的两个来源；内容随意，签名链路只要求它们存在且格式像 URL
    return {
      code: 0,
      data: {
        wbi_img: {
          img_url: 'https://i0.hdslb.com/bfs/wbi/7cd084941338484aae1ad9425b84077c.png',
          sub_url: 'https://i0.hdslb.com/bfs/wbi/4932caff0ff746eab6f01bf08b70ac45.png',
        },
      },
    }
  }
  if (host === 'api.bilibili.com' && path === '/x/frontend/finger/spi') {
    return { code: 0, data: { b_3: 'MOCKBUVID3', b_4: 'MOCKBUVID4' } }
  }
  if (host === 'api.bilibili.com' && path === '/x/web-interface/wbi/index/top/feed/rcmd') {
    // ⭐ 就这一句是判据：按请求里真实的 ps 回那么多条
    const ps = Number(u.searchParams.get('ps')) || 0
    const item = Array.from({ length: ps }, (_, i) => ({
      bvid: 'BV0000000' + String(i).padStart(3, '0'),
      title: 'mock-' + i,
      owner: { name: 'mock-up' },
      stat: { view: 1, danmaku: 1 },
      duration: 60,
      pubdate: 1700000000,
      pic: 'https://i0.hdslb.com/mock.jpg',
    }))
    return { code: 0, data: { item } }
  }
  return null
}

function fakeRequest(input, opts, cb) {
  const cb2 = typeof opts === 'function' ? opts : cb
  const req = new EventEmitter()
  let u
  try { u = toUrl(input) } catch { u = null }
  const m = u ? mockFor(u) : null
  req.end = () => {
    process.nextTick(() => {
      if (!m) {
        // 未预期的出站请求：直接拒，别让它真打网络（避免任何风控消耗）
        req.emit('error', new Error('意外出站请求：' + String(input)))
        return
      }
      const res = new EventEmitter()
      res.statusCode = 200
      res.headers = {}
      res.resume = () => {}
      cb2(res)
      res.emit('data', Buffer.from(JSON.stringify(m), 'utf8'))
      res.emit('end')
    })
  }
  req.destroy = () => {}
  req.setTimeout = () => req
  return req
}

export const request = fakeRequest
export const get = (a, b, c) => fakeRequest(a, b, c)
export default { request: fakeRequest, get: fakeRequest }
`

// 反向验证：在 loader 的 load 钩子里把入口的源码换回旧写法（只在内存里，不落盘）
const LOADER_SRC = `
const SHIM = new URL('./fake-https.mjs', import.meta.url).href
const OLD = ${JSON.stringify(OLD_SNIPPET)}
const NEW = ${JSON.stringify(NEW_SNIPPET)}

export async function resolve(specifier, context, nextResolve) {
  if (specifier === 'node:https') {
    return { url: SHIM, shortCircuit: true, format: 'module' }
  }
  return nextResolve(specifier, context)
}

export async function load(url, context, nextLoad) {
  const r = await nextLoad(url, context)
  // ⚠️ 只在显式要求时改，而且只改 server.mjs 这一处 —— 别顺手"修"别的东西
  if (process.env.BILI_PARAM_TEST_OLD === '1' && url.endsWith('/backend/bili/server.mjs')) {
    let text = typeof r.source === 'string' ? r.source : Buffer.from(r.source).toString('utf8')
    if (!text.includes(NEW)) {
      throw new Error('反向验证的前缀对不上（服务端源码变了？）')
    }
    text = text.replace(NEW, OLD)
    return { format: 'module', shortCircuit: true, source: text }
  }
  return r
}
`

mkdirSync(SHIM, { recursive: true })
writeFileSync(join(SHIM, 'fake-https.mjs'), SHIM_SRC, 'utf8')
writeFileSync(join(SHIM, 'loader.mjs'), LOADER_SRC, 'utf8')
writeFileSync(join(SHIM, 'register.mjs'), `
import { register } from 'node:module'
register('./loader.mjs', import.meta.url)
`, 'utf8')

/**
 * 起一个真后端。`old=true` 时在 loader 里把 recommend 的参数读法换回旧版（反向验证）。
 * @returns {Promise<{up:boolean, stderr:()=>string, stop:()=>Promise<void>, api:Function}>}
 */
async function boot({ tag, old = false } = {}) {
  const dir = mkdtempSync(join(tmpdir(), `bili-param-${tag}-`))
  const dataDir = join(dir, 'data')
  mkdirSync(dataDir, { recursive: true })
  // 假凭据：只为过 loadCredential 的存在性检查（推荐流要求登录）。
  // ⚠️ 不读、不复制真凭据 —— 假上游也不需要真 cookie。
  writeFileSync(join(dataDir, 'credential.json'), JSON.stringify({
    cookie: 'SESSDATA=mock; bili_jct=mock; DedeUserID=1',
    savedAt: new Date().toISOString(),
  }), 'utf8')
  // 关掉私信看守：它跟后端同生共死，但本套只测推荐口，别让它跑定时器
  writeFileSync(join(dataDir, 'config.json'),
    JSON.stringify({ enabled: true, rec: undefined, im: false, updatedAt: null }), 'utf8')

  const port = PORT + (old ? 1 : 0)
  const srv = spawn(process.execPath, [
    '--import', `file:///${join(SHIM, 'register.mjs').replace(/\\/g, '/')}`,
    SRV,
  ], {
    cwd: join(REPO, 'backend', 'bili'),
    stdio: ['ignore', 'ignore', 'pipe'],
    env: {
      ...process.env,
      BILI_PORT: String(port),
      BILI_DATA_DIR: dataDir,
      ...(old ? { BILI_PARAM_TEST_OLD: '1' } : {}),
    },
  })
  let stderr = ''
  srv.stderr?.on('data', (c) => { stderr += String(c) })

  let up = false
  for (let i = 0; i < 40; i++) {
    await sleep(200)
    try {
      const r = await fetch(`http://127.0.0.1:${port}/health`, { signal: AbortSignal.timeout(800) })
      if (r.ok) { up = true; break }
    } catch { /* 还没起 */ }
  }

  const api = (p, body) => fetch(`http://127.0.0.1:${port}${p}`, body === undefined
    ? { signal: AbortSignal.timeout(15000) }
    : {
        method: 'POST',
        headers: { 'content-type': 'application/json' },
        body: JSON.stringify(body),
        signal: AbortSignal.timeout(15000),
      }).then(async (r) => ({ status: r.status, body: await r.json() }))

  return {
    up,
    stderr: () => stderr,
    api,
    stop: async () => {
      try { srv.kill() } catch { /* ignore */ }
      await sleep(400)
      try { rmSync(dir, { recursive: true, force: true }) } catch { /* ignore */ }
    },
  }
}

const n = (r) => (Array.isArray(r?.body?.videos) ? r.body.videos.length : -1)

const main = async () => {
  const h = await boot({ tag: 'main' })
  try {
    rec('前置：临时后端起来了（假上游 + 真后端）', h.up,
      h.up ? `port=${PORT}` : h.stderr().slice(0, 300))
    if (h.up) {
      // ── D. 都不传 ⇒ 默认 ──
      {
        const r = await h.api('/api/recommend', {})
        rec('D-a 都不传 ⇒ 走默认 12（不是 0 条、不是报错）',
          r.status === 200 && r.body.ok === true && n(r) === DEFAULT_COUNT,
          `条数=${n(r)} 默认=${DEFAULT_COUNT}`)
      }

      // ── A. 只传 count ⇒ 生效 ⭐ 本 bug 的正面判据 ──
      {
        const r = await h.api('/api/recommend', { count: 20 })
        rec('⭐⭐ A-a 只传 count:20 ⇒ 真的拿到 20 条（不是默认 12）',
          r.status === 200 && n(r) === 20, `条数=${n(r)}（期望 20）`)
        rec('A-b 返回体里的 count 字段也对得上',
          r.body?.count === 20, `count=${r.body?.count}`)

        const r3 = await h.api('/api/recommend', { count: 3 })
        rec('A-c 只传 count:3 ⇒ 3 条（小数量也照做，不是"只有大数才生效"）',
          r3.status === 200 && n(r3) === 3, `条数=${n(r3)}`)
      }

      // ── B. 只传 limit ⇒ 生效（老写法不能被改坏）──
      {
        const r = await h.api('/api/recommend', { limit: 7 })
        rec('⭐ B-a 只传 limit:7 ⇒ 7 条（正式名照旧生效）',
          r.status === 200 && n(r) === 7, `条数=${n(r)}`)
      }

      // ── C. 两个都传 ⇒ 明确优先级，不报错 ──
      {
        const r = await h.api('/api/recommend', { limit: 5, count: 9 })
        rec('⭐⭐ C-a 同时传 limit:5 + count:9 ⇒ limit 赢（5 条），且不报错',
          r.status === 200 && r.body.ok === true && n(r) === 5,
          `条数=${n(r)}（期望 5 = limit；9 = count 赢；12 = 两个都被忽略）`)
        rec('C-b 判据有区分度：5 ≠ 9 ≠ 12',
          n(r) === 5 && n(r) !== 9 && n(r) !== DEFAULT_COUNT, `实得 ${n(r)}`)

        const r2 = await h.api('/api/recommend', { count: 9, limit: 5 })
        rec('C-c 调换 key 顺序（count 在前）⇒ 仍然 limit 赢（不按 key 顺序碰运气）',
          r2.status === 200 && n(r2) === 5, `条数=${n(r2)}`)
      }

      // ── 边界：count 空/非法时不炸 ──
      {
        const r = await h.api('/api/recommend', { count: '' })
        rec('F-a count 空串 ⇒ 当作没给，走默认（不是 0 条、不报错）',
          r.status === 200 && n(r) === DEFAULT_COUNT, `条数=${n(r)}`)
        const r2 = await h.api('/api/recommend', { count: null })
        rec('F-b count 为 null ⇒ 当作没给，走默认', r2.status === 200 && n(r2) === DEFAULT_COUNT,
          `条数=${n(r2)}`)
      }

      // ── G. 其他参数没被改坏 ──
      {
        const r = await h.api('/api/recommend', { freshIdx: 3, count: 2 })
        rec('G-a freshIdx 与 count 能同时生效',
          r.status === 200 && n(r) === 2 && r.body.freshIdx === 3,
          `条数=${n(r)} freshIdx=${r.body?.freshIdx}`)
      }
    }
  } finally {
    await h.stop()
  }

  // ── E. ⭐ 反向验证：换回"只认 limit"的旧写法 ⇒ A 组必须红 ──
  //
  // 没有这一段，A 组测的可能是空气（谁知道旧代码是不是本来就能过）。
  {
    const old = await boot({ tag: 'old', old: true })
    try {
      if (!old.up) {
        rec('E 反向验证的后端起得来', false, old.stderr().slice(0, 300))
      } else {
        const r = await old.api('/api/recommend', { count: 20 })
        rec('⭐⭐ E-a 旧代码（只认 limit）+ 只传 count:20 ⇒ **仍是默认 12**（复现原 bug）',
          n(r) === DEFAULT_COUNT,
          `条数=${n(r)}（期望 12 = 默认；若 20 说明反向验证没复现出 bug）`)
        const r2 = await old.api('/api/recommend', { limit: 7 })
        rec('E-b 旧代码 + 只传 limit:7 ⇒ 7 条（说明旧版只在 count 这一处坏）',
          n(r2) === 7, `条数=${n(r2)}`)
        const r3 = await old.api('/api/recommend', { limit: 5, count: 9 })
        rec('E-c 旧代码 + 两个都传 ⇒ 5 条（limit 从来都生效，bug 只在 count 被吞）',
          n(r3) === 5, `条数=${n(r3)}`)
      }
    } finally {
      await old.stop()
    }
  }

  // ── H. 同类问题：桌面端**每个**请求体的字段，服务端都得认 ──
  //
  // 这一段是防复发的静态检查：把 `desktop/Services/*ApiClient.cs` 里 PostAsync 的匿名对象字段
  // 抽出来，逐个看服务端源码里读不读这个名字（直接读、或者登记在别名表里）。
  // ⚠️ 别名表是**唯一正本**：新增"服务端认两个名字"的地方，必须也在表里登记，
  //    否则这里会报"服务端不认 xxx" —— 那正是我们想被抓到的状态。
  {
    const { readFileSync, readdirSync } = await import('node:fs')
    const SERVERS = {
      bili: join(REPO, 'backend', 'bili', 'server.mjs'),
      douyin: join(REPO, 'backend', 'douyin', 'server.mjs'),
    }
    // 服务端认的别名：`{接口路径: {客户端字段: 服务端字段}}`（两边不同名但有意的）
    const ALIASES = {
      '/api/recommend': { count: 'limit' }, // 2026-12-05 修的就是这一条
    }
    // 服务端按"对象整体"接收的接口（不按字段读，比如 patch 型/原样转发型）
    const WHOLE_OBJECT = new Set(['/api/config'])

    const svcDir = join(REPO, 'desktop', 'Services')
    const files = readdirSync(svcDir).filter((f) => /ApiClient\.cs$/.test(f))
    const problems = []
    let checkedFields = 0

    /**
     * 取某个接口在服务端源码里的"读取块"。
     *
     * ⚠️ 两套路由写法都要认：
     *   · bili：`pathname === '/api/xxx'` 逐条 if（读块 = 路由那一段）
     *   · douyin：`PATH_TO_OP` 表 + 一个 dispatch（读块 = 对应 `case 'op':` 那一段）
     *   只认第一种会把抖音整套误报成"没有这个路由"—— 那种红是自己查得笨，不是代码坏。
     * @returns {string|null} null = 服务端真没这个接口
     */
    function routeBlock(srvSrc, path) {
      const direct = srvSrc.indexOf(`pathname === '${path}'`)
      if (direct >= 0) {
        // ⚠️ 块要在**下一个路由之前**收尾。原来按固定 2000 字切，会切进下一个路由，
        //    于是那边 `imSessions({..., count: body.count, ...})` 的 `count:` 会冒充成本路由读过
        //    count —— 假通过。实测过：拿 HEAD 那份旧 server.mjs 跑，这条不该过的却能过。
        const next = srvSrc.indexOf('pathname === ', direct + 20)
        return srvSrc.slice(direct, next > 0 ? next : direct + 2000)
      }
      // PATH_TO_OP 式：'/api/search/video' → 表键 'search/video' → op 'search_video' → case
      const rel = path.replace(/^\/api\//, '')
      const mapM = srvSrc.match(/export const PATH_TO_OP = \{([\s\S]*?)\n\}/)
      if (!mapM) return null
      const entry = new RegExp(`'${rel.replace(/[/\\-]/g, (c) => `\\${c}`)}'\\s*:\\s*'([a-z0-9_]+)'`).exec(mapM[1])
      if (!entry) return null
      const op = entry[1]
      const label = `case '${op}'`
      const at = srvSrc.indexOf(label)
      if (at < 0) return null
      // ⚠️ 多个 case 常共用一段块（`case 'search_all': case 'search_video': ... {`）——
      //    只切到"下一个 case"会把头部几个标签切出去，于是它看着"什么都没读"（假红）。
      //    判据：两个 case 标签之间只剩空白 ⇒ 它们是同一组，继续往后吞。
      //    ⚠️ 起点要跳过**整个标签**（含结尾的引号和冒号），不然会把自己的名字也算进去。
      let scan = at + label.length + 1
      let end = srvSrc.length
      for (;;) {
        const next = srvSrc.indexOf('case ', scan)
        if (next < 0) break
        if (srvSrc.slice(scan, next).trim() === '') {
          const m2 = /^case '([a-z0-9_]+)'/.exec(srvSrc.slice(next, next + 60))
          if (!m2) break
          scan = next + `case '${m2[1]}'`.length + 1
          continue
        }
        end = next
        break
      }
      return srvSrc.slice(at, Math.min(end, at + 2500))
    }

    for (const f of files) {
      const src = readFileSync(join(svcDir, f), 'utf8')
      // 配对：`PostAsync<T>("/api/x", new { a, b = c }, ct)`
      const re = /PostAsync<[^>]+>\(\s*"(\/api\/[a-zA-Z0-9/_-]+)"\s*,\s*new\s*\{([^}]*)\}/g
      for (const m of src.matchAll(re)) {
        const path = m[1]
        const isBili = /Bili/.test(f)
        const srvFile = SERVERS[isBili ? 'bili' : 'douyin']
        if (!srvFile) continue
        const srvSrc = readFileSync(srvFile, 'utf8')
        if (WHOLE_OBJECT.has(path)) continue
        const block = routeBlock(srvSrc, path)
        if (!block) {
          problems.push(`${f}: ${path} 服务端没有这个路由`)
          continue
        }
        // ⚠️ 抖音那套是"按声明表透传"：`appendFlags(args, body, { count: '--count', ... })`
        //    ⇒ 表里登记过这个名字就等于服务端认了，别硬按 `body.x` 去查（那种红是检查器的错）。
        //    但**前提是表里真有这个键**：漏登记时该字段同样会被静默丢掉，所以还是要逐个查。
        const passthroughTable = /appendFlags\(/.test(block)
        // 字段名：`a` 或 `a = expr` ⇒ 取左边的标识符
        const fields = m[2].split(',').map((s) => s.trim()).filter(Boolean)
          .map((s) => (s.split('=')[0] || '').trim()).filter((s) => /^[A-Za-z_][A-Za-z0-9_]*$/.test(s))
        for (const field of fields) {
          checkedFields += 1
          const alias = ALIASES[path]?.[field]
          const serverName = alias || field
          // 服务端读这个名字的三种写法都算认：`body.x` / `'x'`（别名登记）/ `x:`（转发式）
          const reads = block.includes(`body.${serverName}`)
            || block.includes(`'${serverName}'`)
            || new RegExp(`\\b${serverName}\\s*:`).test(block)
            // 透传表式：`{ count: '--count' }` —— `'count'` 不带引号写，上面两条都匹配不到
            || (passthroughTable && new RegExp(`\\b${serverName}\\s*:`).test(block))
            || (passthroughTable && new RegExp(`[{,]\\s*${serverName}\\s*:`).test(block))
          if (!reads) problems.push(`${f}: ${path} 发 ${field}，服务端不认（只读 ${serverName}）`)
        }
      }
    }

    rec('⭐⭐ H-a 桌面端每个请求体字段服务端都认（没有第二处静默吞参数）',
      problems.length === 0,
      problems.length ? problems.join('；') : `扫了 ${files.length} 个 ApiClient、${checkedFields} 个字段`)
    rec('H-b 别名表里登记了 recommend 的 count→limit',
      ALIASES['/api/recommend']?.count === 'limit', '')
  }
}

try {
  await main()
} catch (e) {
  rec('本套跑完', false, String(e?.message || e))
} finally {
  try { rmSync(SHIM, { recursive: true, force: true }) } catch { /* ignore */ }
}

const pass = out.filter((x) => x.ok).length
console.log(`\n===== ${pass} 通过 / ${out.length - pass} 失败 / 共 ${out.length} =====`)
process.exit(pass === out.length ? 0 : 1)
