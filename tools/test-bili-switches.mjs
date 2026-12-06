// B 站功能开关（2026-11-20）
//
// 用户要的原话：「限制是开关这个功能」—— 不是限额，是**能不能用**。
//
// 原来 B 站模块**一个开关都没有**：配上就能用，谁都能刷。
// 本套钉的是「开关真拦得住」，以及三条容易漏的边：
//   A. 关掉之后业务口真被拦（403 + switch-off），不是只在界面上变灰
//   B. ⭐ 关掉了**仍能读/改开关**（否则一关就再也开不回来）
//   C. ⭐ 每个接口都在映射表里（新增接口忘了登记 = 静默绕过开关）
//   D. 非法输入被拒（非布尔值、不存在的开关名）
//   E. 默认全开（加开关不该悄悄把已有能力关掉）
//
// ⚠️ 本套**自己起一个临时后端**（独立端口 + 临时数据根），不碰生产。
// ⚠️ 反向验证：把 server.mjs 里那段 `checkOpAllowed` 拦掉 ⇒ A 组全红。

import { spawn } from 'node:child_process'
import { mkdtempSync, rmSync, readFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join, resolve, dirname } from 'node:path'
import { fileURLToPath } from 'node:url'

const REPO = resolve(dirname(fileURLToPath(import.meta.url)), '..')
const PORT = 19411
const DATA = mkdtempSync(join(tmpdir(), 'bili-sw-'))
const sleep = (ms) => new Promise((r) => setTimeout(r, ms))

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

const api = (p, body) => fetch(`http://127.0.0.1:${PORT}${p}`, body === undefined
  ? { signal: AbortSignal.timeout(10000) }
  : {
      method: 'POST',
      headers: { 'content-type': 'application/json' },
      body: JSON.stringify(body),
      signal: AbortSignal.timeout(10000),
    }).then(async (r) => ({ status: r.status, body: await r.json() }))

try {
  rec('前置：临时后端起来了', up, `port=${PORT}`)

  if (up) {
    // ── E. 默认全开 ──
    {
      const c = await api('/api/config')
      const cfg = c.body.config || {}
      rec('⭐ E-a 默认全部开着（加开关不该悄悄关掉已有能力）',
        cfg.enabled === true && cfg.recommend === true && cfg.search === true
        && cfg.watch === true && cfg.login === true,
        JSON.stringify(cfg))
      rec('E-b 读开关时把「每个开关叫什么」也带出来（前端直接渲染）',
        c.body.switches && typeof c.body.switches.enabled?.label === 'string',
        Object.keys(c.body.switches || {}).join(', '))
    }

    // ── A/B. 关总开关 ──
    {
      await api('/api/config', { enabled: false })

      // ⭐ 最要紧的一条：关了之后还能读、还能改回来
      const stillReadable = await api('/api/config')
      rec('⭐⭐ B-a 关掉之后**仍然能读开关**（否则一关就开不回来）',
        stillReadable.status === 200 && stillReadable.body.config?.enabled === false,
        `status=${stillReadable.status}`)

      const stillWritable = await api('/api/config', { enabled: true })
      rec('⭐⭐ B-b 关掉之后**仍然能改开关**', stillWritable.status === 200,
        `status=${stillWritable.status}`)

      await api('/api/config', { enabled: false })

      // 业务口必须被拦
      const rec1 = await api('/api/recommend', { limit: 1 })
      rec('⭐ A-a 总开关关掉 ⇒ 推荐口被拦（403 + switch-off）',
        rec1.status === 403 && rec1.body.code === 'switch-off',
        `status=${rec1.status} code=${rec1.body.code}`)

      const vid = await api('/api/video', { bvid: 'BV1GJ411x7h7' })
      rec('A-b 总开关关掉 ⇒ 看视频也被拦', vid.status === 403, `status=${vid.status}`)

      const st = await api('/api/status')
      rec('⭐ A-c 总开关关掉 ⇒ **status 仍可用**（要能查"为什么不能用"）',
        st.status === 200 && st.body.ok === true, `status=${st.status}`)
      rec('A-d status 里带着开关状态（前端一眼看出是关着的）',
        st.body.config && st.body.config.enabled === false, JSON.stringify(st.body.config))

      await api('/api/config', { enabled: true })
    }

    // ── A(2). 只关一个功能 ──
    {
      await api('/api/config', { recommend: false })
      const r = await api('/api/recommend', { limit: 1 })
      rec('⭐ A-e 只关推荐 ⇒ 推荐被拦、且报出是哪个开关',
        r.status === 403 && r.body.switch === 'recommend',
        `switch=${r.body.switch}`)

      const v = await api('/api/video', { bvid: 'BV1GJ411x7h7' })
      rec('⭐ A-f 只关推荐 ⇒ **看视频仍放行**（开关要能分开，不能一刀切）',
        v.status !== 403, `status=${v.status}`)

      await api('/api/config', { recommend: true })
    }

    // ── D. 非法输入 ──
    {
      const bad = await api('/api/config', { recommend: 'yes' })
      rec('D-a 非布尔值 ⇒ 400 拒掉', bad.status === 400, bad.body.error || '')

      const unk = await api('/api/config', { nonexistent: true })
      rec('D-b 不存在的开关名 ⇒ 400 拒掉', unk.status === 400, bad.body.error ? '' : (unk.body.error || ''))
    }

    // ── C. 每个接口都在映射表里（防"新接口静默绕过开关"）──
    {
      const src = readFileSync(join(REPO, 'backend', 'bili', 'server.mjs'), 'utf8')
      // 源码里出现的所有业务接口
      const routes = [...src.matchAll(/pathname === '\/api\/([a-z0-9/_-]+)'/g)].map((m) => m[1])
      // 映射表里的键
      const tableBlock = (src.match(/const PATH_TO_OP = \{([\s\S]*?)\n\}/) || ['', ''])[1]
      const mapped = [...tableBlock.matchAll(/^\s*'?([a-z0-9/_-]+)'?:\s*'/gm)].map((m) => m[1])
      // ⚠️ config / status 是**有意**不登记的（它们必须免疫开关，否则关了打不开）。
      //    image 同理：封面是已经拿到的列表的一部分，拦了只会让界面一片空白。
      const immune = ['config', 'status', 'image']
      const missing = [...new Set(routes)].filter((r) => !immune.includes(r) && !mapped.includes(r))
      rec('⭐⭐ C-a 源码里每个业务接口都在开关映射表里（漏一个 = 静默绕过）',
        missing.length === 0,
        missing.length ? `没登记：${missing.join(', ')}` : `${mapped.length} 个接口全登记`)
      rec('C-b config/status 是**故意**免疫的（关掉了也要能读、能查）',
        immune.every((x) => !mapped.includes(x)), '')
    }
  }
} catch (e) {
  rec('本套跑完', false, String(e?.message || e))
} finally {
  try { srv.kill() } catch { /* ignore */ }
  await sleep(400)
  try { rmSync(DATA, { recursive: true, force: true }) } catch { /* ignore */ }
}

const pass = out.filter((x) => x.ok).length
console.log(`\n===== ${pass} 通过 / ${out.length - pass} 失败 / 共 ${out.length} =====`)
process.exit(pass === out.length ? 0 : 1)
