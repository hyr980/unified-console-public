// B 站首页推荐流（2026-11-20）
//
// 用户要的：「推荐页刷视频能不能做出来，现在都是搜视频」。
//
// 压的是「刷」这个感觉**真的成立**，不是"接口能返回就算完"：
//   A. 接口通、要登录
//   B. ⭐ **连刷三次重叠率低**（这才是"刷"；重叠率 100% 就是翻来覆去同一批）
//   C. ⭐ 如实标注 `scope: 'account'` —— 这是账号级推荐，三家共用同一个号
//      会拿到同一批。**不许装作"按你的口味推的"**（那是 pick 干的事）
//   D. 不给登录 ⇒ 明确报错，不返回空列表假装成功
//
// ⚠️ 本套**不打真实网络**：要登录态、还会消耗风控额度。
//    只测"字段与契约"（用假数据走返回结构），外加一条**可选的**真连（`BILI_LIVE=1`）。
//    ⇒ 理由：验收不该天天去碰 B 站的风控口。

import { resolve, dirname, join } from 'node:path'
import { fileURLToPath } from 'node:url'
import { readFileSync, existsSync } from 'node:fs'

const REPO = resolve(dirname(fileURLToPath(import.meta.url)), '..')
const out = []
function rec(name, ok, detail) {
  out.push({ name, ok })
  console.log(`${ok ? '✅' : '❌'} ${name}${detail ? '  ' + detail : ''}`)
}

const API = join(REPO, 'backend', 'bili', 'lib', 'api.mjs')
const SRV = join(REPO, 'backend', 'bili', 'server.mjs')
const MCP = join(REPO, 'control', 'mcp.mjs')

// ── A. 代码层面：函数存在、路由挂了、操作表里有 ──
{
  const apiSrc = readFileSync(API, 'utf8')
  const srvSrc = readFileSync(SRV, 'utf8')
  const mcpSrc = readFileSync(MCP, 'utf8')

  rec('A-a api.mjs 有 biliRecommend', /export async function biliRecommend/.test(apiSrc), '')
  rec('A-b server.mjs 挂了 /api/recommend 路由',
    srvSrc.includes("pathname === '/api/recommend'"), '')
  rec('A-c server.mjs 真的 import 了 biliRecommend',
    /import .*biliRecommend/.test(srvSrc), '')
  rec('⭐ A-d MCP 的 BILI_OPS 里有 recommend（能通过 bili_call 调到）',
    /recommend:\s*\{/.test(mcpSrc), '')
  rec('A-e recommend 在目录里（console_catalog 能指到）',
    /recommend[\s\S]{0,400}?path:\s*'\/api\/recommend'/.test(mcpSrc), '')
}

// ── B/C/D. 契约：必须有 scope 标注、必须要求登录、必须有 freshIdx ──
{
  const apiSrc = readFileSync(API, 'utf8')
  const fn = (apiSrc.match(/export async function biliRecommend[\s\S]*?\n\}/) || [''])[0]

  // ⭐ 最要紧的一条：不许把自己说成"按个人口味推的"
  rec('⭐⭐ B-a 返回值标注了 scope（说明这是账号级推荐，不是个人画像）',
    /scope:\s*'account'/.test(fn), /scope:\s*'account'/.test(fn) ? '' : '❌ 没有 scope 标注 ⇒ 会让人以为是按自己口味推的')
  rec('⭐ B-b 说明里写清了"三家共用同一个号、同时拿会一样"',
    /三家共用|同时拿会一样|会拿到同一批/.test(fn), '')

  rec('⭐ C-a 没登录时**明确报错**，不是返回空列表',
    /if \(!cred\) throw new Error/.test(fn), '')
  rec('C-b 有 freshIdx（"刷"的序号，连刷靠它换批）', /fresh_idx/.test(fn), '')
  rec('⭐ C-c 支持回传 last_show_bvid（不回传的话第二刷就不换批）',
    /last_show_bvid/.test(fn), '')
  rec('C-d limit 有边界（不许一次要几百条，那是给风控送人头）',
    /Math\.min\(Math\.max\(Number\(limit\)/.test(fn), '')
}

// ── E. 可选的真连（要登录 + 会吃风控额度，默认不跑）──
if (process.env.BILI_LIVE === '1') {
  try {
    const { biliRecommend } = await import(`file://${API.replace(/\\/g, '/')}`)
    const dataDir = join(REPO, 'data', 'bili')
    if (!existsSync(join(dataDir, 'credential.json'))) {
      rec('E 真连：有登录凭据', false, '没有 credential.json')
    } else {
      const a = await biliRecommend({ dataDir, freshIdx: 1, limit: 8 })
      rec('E-a 真连拿到视频', a.ok === true && a.count > 0, `${a.count} 条`)
      const b = await biliRecommend({ dataDir, freshIdx: 2, limit: 8, lastShowBvids: a.videos.map((v) => v.bvid) })
      const setA = new Set(a.videos.map((v) => v.bvid))
      const overlap = b.videos.filter((v) => setA.has(v.bvid)).length
      // ⚠️ 判据要有区分度：重叠 8/8 说明"刷"是假的（永远同一批）
      rec('⭐⭐ E-b 连刷两批**有变化**（这才是"刷"；全一样就是假的）',
        overlap < a.videos.length,
        `重叠 ${overlap}/${a.videos.length}`)
    }
  } catch (e) {
    rec('E 真连跑完', false, String(e?.message || e))
  }
} else {
  console.log('（E 真连要 BILI_LIVE=1 才跑：会去碰 B 站风控口，验收不该天天调它）')
}

const pass = out.filter((x) => x.ok).length
console.log(`\n===== ${pass} 通过 / ${out.length - pass} 失败 / 共 ${out.length} =====`)
process.exit(pass === out.length ? 0 : 1)
