// B 站图片代理（2026-11-20）
//
// 为什么需要它（用户跟 前端 Agent 定的方案 A）：
//   B 站图床有**防盗链** —— 不带 `Referer: https://www.bilibili.com/` 会被挡。
//   WPF 的 `Image` 绑 http 地址时**没法加减请求头** ⇒ 封面直接白屏。
//
// 本套钉三件事：
//   A. 真能取回图片字节（不是 JSON、不是空）
//   B. ⭐ 白名单挡得住：非 B 站域名、伪装域名（evil-hdslb.com）一律拒
//   C. 失败回 JSON（前端 Image 加载失败看不到正文，回 JSON 才好排查）
//
// ⚠️ A 组要打外网（真去 B 站图床取一张）。默认跳过，`BILI_LIVE=1` 才跑 ——
//    验收不该天天去碰外部服务。B/C 是纯本地判据，照跑。

import { spawn } from 'node:child_process'
import { mkdtempSync, rmSync, readFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join, resolve, dirname } from 'node:path'
import { fileURLToPath } from 'node:url'

const REPO = resolve(dirname(fileURLToPath(import.meta.url)), '..')
const PORT = 19412
const DATA = mkdtempSync(join(tmpdir(), 'bili-img-'))
const sleep = (ms) => new Promise((r) => setTimeout(r, ms))
const LIVE = process.env.BILI_LIVE === '1'

const out = []
function rec(name, ok, detail) {
  out.push({ name, ok })
  console.log(`${ok ? '✅' : '❌'} ${name}${detail ? '  ' + detail : ''}`)
}

const srv = spawn(process.execPath, [join(REPO, 'backend', 'bili', 'server.mjs')], {
  cwd: join(REPO, 'backend', 'bili'),
  stdio: ['ignore', 'ignore', 'ignore'],
  env: { ...process.env, BILI_PORT: String(PORT), BILI_DATA_DIR: DATA },
})

let up = false
for (let i = 0; i < 40; i++) {
  await sleep(200)
  try {
    const r = await fetch(`http://127.0.0.1:${PORT}/health`, { signal: AbortSignal.timeout(800) })
    if (r.ok) { up = true; break }
  } catch { /* 还没起 */ }
}

const imgUrl = (u) => `http://127.0.0.1:${PORT}/api/image?url=${encodeURIComponent(u)}`

try {
  rec('前置：临时后端起来了', up, `port=${PORT}`)

  if (up) {
    // ── B. 白名单（本地判据，必跑）──
    {
      const r1 = await fetch(imgUrl('https://example.com/a.jpg'), { signal: AbortSignal.timeout(8000) })
      const b1 = await r1.json()
      rec('⭐ B-a 非白名单域名被拒（400 host-not-allowed）',
        r1.status === 400 && b1.code === 'host-not-allowed', `${r1.status} ${b1.code}`)

      // ⚠️ 这条专压"后缀模糊匹配"那个坑：endsWith('hdslb.com') 会让它过
      const r2 = await fetch(imgUrl('http://evil-hdslb.com/x.jpg'), { signal: AbortSignal.timeout(8000) })
      const b2 = await r2.json()
      rec('⭐⭐ B-b 伪装域名 evil-hdslb.com 被拒（后缀模糊匹配会让它混进来）',
        r2.status === 400 && b2.code === 'host-not-allowed', `${r2.status} ${b2.code}`)

      // ⚠️ 子域名也不算：hdslb.com 的子域未必都安全
      const r3 = await fetch(imgUrl('http://evil.hdslb.com/x.jpg'), { signal: AbortSignal.timeout(8000) })
      const b3 = await r3.json()
      rec('⭐ B-c 未列出的子域名也被拒（白名单是精确匹配，不是整域放行）',
        r3.status === 400 && b3.code === 'host-not-allowed', `${r3.status} ${b3.code}`)

      const r4 = await fetch(imgUrl('file:///C:/Windows/win.ini'), { signal: AbortSignal.timeout(8000) })
      const b4 = await r4.json()
      rec('⭐ B-d 非 http(s) 协议被拒（不许拿它读本地文件）',
        r4.status === 400 && (b4.code === 'bad-protocol' || b4.code === 'bad-url'), `${r4.status} ${b4.code}`)

      const r5 = await fetch(`http://127.0.0.1:${PORT}/api/image`, { signal: AbortSignal.timeout(8000) })
      const b5 = await r5.json()
      rec('B-e 不给地址 ⇒ 400 no-url', r5.status === 400 && b5.code === 'no-url', `${r5.status} ${b5.code}`)
    }

    // ── C. 失败回 JSON（不是空 body）──
    {
      const r = await fetch(imgUrl('https://example.com/a.jpg'), { signal: AbortSignal.timeout(8000) })
      const ct = r.headers.get('content-type') || ''
      rec('⭐ C-a 失败时回 JSON（前端 Image 加载失败看不到正文，JSON 才好排查）',
        ct.includes('application/json'), ct)
    }

    // ── A. 真取一张（要外网）──
    if (LIVE) {
      const real = 'http://i0.hdslb.com/bfs/archive/e6035b394988d35646b61338e0c06fa8d1a4e59d.jpg'
      const r = await fetch(imgUrl(real), { signal: AbortSignal.timeout(25000) })
      const ct = r.headers.get('content-type') || ''
      const buf = Buffer.from(await r.arrayBuffer())
      const isJpg = buf[0] === 0xff && buf[1] === 0xd8
      const isPng = buf[0] === 0x89 && buf[1] === 0x50
      rec('⭐ A-a 真取回一张 B 站封面（是图片字节，不是 JSON）',
        r.status === 200 && /^image\//.test(ct) && buf.length > 1000,
        `${r.status} ${ct} ${buf.length} 字节`)
      rec('A-b 字节确实是 JPEG/PNG（不是一段错误页伪装成图片）',
        isJpg || isPng, isJpg ? 'JPEG' : isPng ? 'PNG' : '既不是 JPEG 也不是 PNG')
      rec('A-c 带缓存头（图床图片不变，别每次刷新都回来要）',
        /max-age=\d+/.test(r.headers.get('cache-control') || ''), r.headers.get('cache-control'))
    } else {
      console.log('（A 组要 BILI_LIVE=1 才跑：会打外网去 B 站图床取图）')
    }
  }
} catch (e) {
  rec('本套跑完', false, String(e?.message || e))
} finally {
  try { srv.kill() } catch { /* ignore */ }
  await sleep(300)
  try { rmSync(DATA, { recursive: true, force: true }) } catch { /* ignore */ }
}

const pass = out.filter((x) => x.ok).length
console.log(`\n===== ${pass} 通过 / ${out.length - pass} 失败 / 共 ${out.length} =====`)
process.exit(pass === out.length ? 0 : 1)
