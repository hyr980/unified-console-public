// B 站日报的**路径穿越**验收（2026-12-05 代码审查指出）。
//
// 缺陷原样：
//   writeDigest(dataDir, agentId, { date }) 里
//     const day = date || new Date().toISOString().slice(0,10)
//     join(dir, `${day}.md`)          // ← date 直接拼接，没校验
//   而 server.mjs 的 /api/digest/write 把 body.date **原样**透传进来
//   ⇒ 调 `date: "../../evil"` 就能把 .md 写到日报目录之外。
//
// 本套四类判据（都能真的变红，见文件末的"反向验证"）：
//   ① 合法日期能写，且落点真在 digest 目录里
//   ② `../../evil` 被拒（ok:false，且磁盘上**哪里都没多出文件**）
//   ③ `2026-13-45` 这种"形状合法但日期不存在"的也被拒
//   ④ 不传 date 时能写当天
//   ⑤ 反向验证：用 path.resolve 把"旧写法的落点"算出来，证明它真跳出目录
//
// 跑法：node tools/test-bili-digest-path.mjs

import { mkdtempSync, rmSync, existsSync, readFileSync, readdirSync, writeFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join, resolve, dirname, sep } from 'node:path'
import { fileURLToPath } from 'node:url'

const REPO = resolve(dirname(fileURLToPath(import.meta.url)), '..')
const LIB = join(REPO, 'backend', 'bili', 'lib', 'per-agent.mjs')

// ⚠️ 先确认要测的模块在，别在它没动过的情况下给出一堆绿色
if (!existsSync(LIB)) {
  console.error(`找不到被测模块：${LIB}`)
  process.exit(1)
}
const { writeDigest, listDigests, normalizeDigestDate } = await import(
  new URL('../backend/bili/lib/per-agent.mjs', import.meta.url).href
)

const out = []
const rec = (name, ok, detail) => {
  out.push({ name, ok })
  console.log(`${ok ? '✅' : '❌'} ${name}${detail ? '  ' + detail : ''}`)
}
// 坏输入**不该抛**：包一层，抛了也算这条红
const safe = (fn) => {
  try { return { value: fn(), threw: null } } catch (e) { return { value: null, threw: e } }
}

/** 递归找某个文件名（用来证明"文件没被写到别处去"） */
function findFiles(root, name, acc = []) {
  let entries = []
  try { entries = readdirSync(root, { withFileTypes: true }) } catch { return acc }
  for (const e of entries) {
    const p = join(root, e.name)
    if (e.isDirectory()) findFiles(p, name, acc)
    else if (e.name === name) acc.push(p)
  }
  return acc
}

// 沙箱：ROOT 是"数据根"，ROOT 外面还留一圈，专门用来抓"跳出目录"的文件
const ROOT = mkdtempSync(join(tmpdir(), 'bili-digest-path-'))
const DIGEST_DIR = join(ROOT, 'agents', 'fish', 'digest')

try {
  const ENTRIES = [
    { bvid: 'BV1xx411c7mD', title: '合法日期那条', score: 4, why: '测试' },
    { bvid: 'BV1GJ411x7h7', title: '第二条' },
  ]

  // ─────────── ① 合法日期能写 ───────────
  {
    const r = safe(() => writeDigest(ROOT, 'fish', { date: '2026-12-05', items: ENTRIES }))
    rec('①-a 合法日期 2026-12-05 不抛异常', r.threw === null, r.threw && String(r.threw.message))
    const v = r.value || {}
    rec('①-b 回执 ok:true', v.ok === true, JSON.stringify(v).slice(0, 120))
    rec('①-c 文件真的落盘了', !!v.path && existsSync(v.path), v.path)
    rec('①-d 落点就在 <agent>/digest 里', !!v.path && dirname(resolve(v.path)) === resolve(DIGEST_DIR), v.path)
    rec('①-e 文件名是 2026-12-05.md', v.path ? v.path.endsWith(`${sep}2026-12-05.md`) : false, v.path)
    const txt = v.path && existsSync(v.path) ? readFileSync(v.path, 'utf8') : ''
    rec('①-f 正文内容对（标题带日期、条数 2）',
      txt.includes('2026-12-05') && (txt.match(/^### BV/gm) || []).length === 2,
      `BV 行 ${(txt.match(/^### BV/gm) || []).length}`)
    // 临时文件不许剩（原子写的残留就是垃圾）
    const leftovers = readdirSync(DIGEST_DIR).filter((f) => f.includes('.tmp'))
    rec('①-g 没留下临时文件', leftovers.length === 0, leftovers.join(',') || '(无)')
  }

  // ─────────── ② 穿越被拒 ───────────
  {
    const cases = [
      '../../evil',
      '../../../evil',
      '..\\..\\evil',
      'x/../../evil',
      '/etc/passwd',
      '2026-12-05/../../evil',
    ]
    for (const bad of cases) {
      const r = safe(() => writeDigest(ROOT, 'fish', { date: bad, items: ENTRIES }))
      const v = r.value || {}
      rec(`② 拒掉 ${JSON.stringify(bad)}`, r.threw === null && v.ok === false,
        r.threw ? `抛了：${r.threw.message}` : `error=${String(v.error || '').slice(0, 40)}`)
    }
    // ⭐ 关键：不只看回执，磁盘上真的一个 evil*.md 都没有
    const leaked = findFiles(ROOT, 'evil.md')
    rec('②-g ★ 磁盘上没出现任何 evil.md（回执说拒了，就得真没写）',
      leaked.length === 0, leaked.join(',') || '(无)')
    // 日报目录里也不许多出可疑文件
    const inDir = existsSync(DIGEST_DIR) ? readdirSync(DIGEST_DIR) : []
    const weird = inDir.filter((f) => !/^\d{4}-\d{2}-\d{2}\.md$/.test(f))
    rec('②-h 日报目录里只有 YYYY-MM-DD.md 这一种文件', weird.length === 0, weird.join(',') || '(干净)')
  }

  // ─────────── ③ 假日期被拒（形状合法、日历上不存在）───────────
  {
    const fakes = ['2026-13-45', '2026-02-30', '2025-02-29', '2026-00-10', '2026-04-31']
    for (const bad of fakes) {
      const r = safe(() => writeDigest(ROOT, 'fish', { date: bad, items: ENTRIES }))
      const v = r.value || {}
      rec(`③ 拒掉假日期 ${bad}`, r.threw === null && v.ok === false,
        r.threw ? `抛了：${r.threw.message}` : `error=${String(v.error || '').slice(0, 50)}`)
    }
    // 闰年 2-29 是真的，别把它当假的误杀
    const leap = safe(() => writeDigest(ROOT, 'fish', { date: '2024-02-29', items: ENTRIES }))
    rec('③-f 闰年 2024-02-29 是真实日期，要放行', leap.threw === null && leap.value && leap.value.ok === true,
      leap.threw ? String(leap.threw.message) : JSON.stringify(leap.value).slice(0, 80))
    // 形状不对的也拒
    const shapes = ['2026-1-5', '20261205', '2026/12/05', '2026-12-05T00:00:00Z', ' 2026-12-05 ', 20261205]
    for (const bad of shapes) {
      const v = normalizeDigestDate(bad)
      // ' 2026-12-05 ' 会被 trim 后接受，这是有意的宽松；其余都必须 null
      const shouldPass = String(bad).trim() === '2026-12-05'
      rec(`③ ${JSON.stringify(bad)} ${shouldPass ? '（两边空格可接受）' : '必须拒'}`,
        shouldPass ? v === '2026-12-05' : v === null, `normalizeDigestDate → ${JSON.stringify(v)}`)
    }
  }

  // ─────────── ④ 不传 date → 当天 ───────────
  {
    const today = new Date().toISOString().slice(0, 10)
    for (const [label, arg] of [['不传 date', {}], ['date 是 undefined', { date: undefined }], ['date 是空串', { date: '' }]]) {
      const r = safe(() => writeDigest(ROOT, 'fish', { ...arg, items: ENTRIES }))
      const v = r.value || {}
      rec(`④ ${label} 走当天（${today}）`,
        r.threw === null && v.ok === true && v.date === today && existsSync(v.path || ''),
        r.threw ? String(r.threw.message) : `${v.date} → ${v.path}`)
    }
  }

  // ─────────── ⑤ listDigests：读回来也只认真日期 ───────────
  {
    // 手动塞一个"不像日报"的文件，列表里不该出现它
    const junk = join(DIGEST_DIR, 'evil.md')
    writeFileSync(junk, '# 手工塞的', 'utf8')
    const r = safe(() => listDigests(ROOT, 'fish'))
    const v = r.value || {}
    rec('⑤-a listDigests 正常返回', r.threw === null && v.ok === true, r.threw && String(r.threw.message))
    rec('⑤-b 列表里有 2026-12-05', Array.isArray(v.days) && v.days.includes('2026-12-05'), (v.days || []).join(','))
    rec('⑤-c ★ 手工塞的 evil.md 不进列表（不是日期形状）',
      Array.isArray(v.days) && !v.days.includes('evil'), (v.days || []).join(','))
    // 收尾清掉这个手工文件，免得 ②-h 之后的断言被它误导
    rmSync(junk, { force: true })
  }

  // ─────────── ⑥ ★ 反向验证：旧的直接拼接确实会跳出目录 ───────────
  {
    // 把审查里的两行原样复现（不调用被测函数，纯算术）
    const oldJoin = (dataDir, agentId, date) => {
      const agentDirectory = join(dataDir, 'agents', agentId)
      const digestDir = join(agentDirectory, 'digest')
      return join(digestDir, `${date}.md`)
    }
    const evilDay = '../../../evil'
    const oldPath = resolve(oldJoin(ROOT, 'fish', evilDay))
    const digestRoot = resolve(DIGEST_DIR)
    const outside = !oldPath.startsWith(digestRoot + sep)
    rec('⑥-a 旧写法（直接拼接）确实会跳出 digest 目录', outside,
      `${oldPath} ${outside ? '不在' : '仍在'} ${digestRoot} 下`)
    // 再算一次"跳出数据根"：digest 在 <ROOT>/agents/<id>/digest，
    // 三級 `..` 正好退回 ROOT 本身（还在数据根里），四级才真跑出去
    const evil4 = '../../../../evil'
    const oldPath4 = resolve(oldJoin(ROOT, 'fish', evil4))
    const outsideRoot = !oldPath4.startsWith(resolve(ROOT) + sep)
    rec('⑥-b ../../../../evil 连数据根都跳出去了', outsideRoot,
      `${oldPath4} 不在 ${resolve(ROOT)} 下`)
    // 新写法对同一个坏输入回 ok:false（对照组：同一输入，一红一绿）
    const r = safe(() => writeDigest(ROOT, 'fish', { date: evilDay, items: ENTRIES }))
    rec('⑥-c ★ 同一输入，新写法回 ok:false 且没有写出去',
      r.threw === null && r.value && r.value.ok === false && !existsSync(oldPath),
      r.threw ? `抛了：${r.threw.message}` : `ok=${r.value && r.value.ok} 文件存在=${existsSync(oldPath)}`)
  }

  // ─────────── ⑦ 原子写：临时名唯一、并发不互相覆盖 ───────────
  {
    // 同一个日期连写两次，第二次的内容必须完整覆盖，且不留 .tmp
    writeDigest(ROOT, 'fish', { date: '2026-12-06', items: [{ bvid: 'BV1aa411c7mD', title: '第一次' }] })
    writeDigest(ROOT, 'fish', { date: '2026-12-06', items: [{ bvid: 'BV1bb411c7mD', title: '第二次' }] })
    const p = join(DIGEST_DIR, '2026-12-06.md')
    const txt = existsSync(p) ? readFileSync(p, 'utf8') : ''
    rec('⑦-a 连写两次，最后是第二次的内容（没有半截文件）',
      txt.includes('第二次') && !txt.includes('第一次'), txt.split('\n')[0] || '(空)')
    const tmpLeft = existsSync(DIGEST_DIR) ? readdirSync(DIGEST_DIR).filter((f) => f.includes('.tmp')) : []
    rec('⑦-b 没有残留 .tmp 文件', tmpLeft.length === 0, tmpLeft.join(',') || '(无)')
  }
} finally {
  rmSync(ROOT, { recursive: true, force: true })
}

const pass = out.filter((x) => x.ok).length
console.log(`\n===== ${pass} 通过 / ${out.length - pass} 失败 / 共 ${out.length} =====`)
process.exit(pass === out.length ? 0 : 1)
