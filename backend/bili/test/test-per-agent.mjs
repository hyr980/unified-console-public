// 「各自刷」那一层的验收：纯逻辑为主，不依赖网络（搜那一步单独一套）。
//
// ⚠️ 这一套最要命的判据是 ③：**三个人的记录必须真的分开**。
//    写错成共享一份时，症状是"看起来都正常" —— 各自的日报都能生成、
//    评分都能写进去，但 A 的评分会出现在 B 的日报里。
//    这里用"两个 agent 写同一个 bvid、评分不同"来钉住它。
//
// 跑法：node backend/bili/test/test-per-agent.mjs

import { mkdtempSync, rmSync, readFileSync, existsSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import {
  markSeen, loadSeen, hasSeen, listSeen, loadProfile, updateProfile,
  scoreByProfile, writeDigest, listDigests, agentDir,
} from '../lib/per-agent.mjs'

const out = []
const rec = (name, ok, detail) => {
  out.push({ name, ok })
  console.log(`${ok ? '✅' : '❌'} ${name}${detail ? '  ' + detail : ''}`)
}
const throws = (fn) => { try { fn(); return null } catch (e) { return e } }

const ROOT = mkdtempSync(join(tmpdir(), 'bili-agent-'))
try {
  // ─────────── ① 记录必须分开：两个人写同一个视频，互不覆盖 ───────────
  {
    markSeen(ROOT, 'fish', { bvid: 'BV1xx411c7mD', title: '同一个视频', score: 5, note: '肥鱼说好' })
    markSeen(ROOT, 'codex', { bvid: 'BV1xx411c7mD', title: '同一个视频', score: 1, note: 'codex 说不行' })

    const f = listSeen(ROOT, 'fish', { limit: 10 })
    const c = listSeen(ROOT, 'codex', { limit: 10 })
    rec('①-a fish 看到的是自己那条', f.items[0] && f.items[0].score === 5, `score=${f.items[0] && f.items[0].score}`)
    rec('①-b codex 看到的是自己那条', c.items[0] && c.items[0].score === 1, `score=${c.items[0] && c.items[0].score}`)
    // ⭐ 这条就是"共享一份"会让它变红的判据
    rec('①-c ★ 同一个 bvid 两个人的评分没有互相覆盖', f.items[0].score !== c.items[0].score)

    // 落盘位置也得分开（判据落在磁盘，不看回执）
    const pf = join(agentDir(ROOT, 'fish'), 'seen.json')
    const pc = join(agentDir(ROOT, 'codex'), 'seen.json')
    rec('①-d 两个人的 seen.json 是两个文件', existsSync(pf) && existsSync(pc) && pf !== pc)
    const bf = readFileSync(pf, 'utf8')
    const bc = readFileSync(pc, 'utf8')
    rec('①-e fish 的文件里没有 codex 那句话', !bf.includes('codex 说不行'))
    rec('①-f codex 的文件里没有肥鱼那句话', !bc.includes('肥鱼说好'))
  }

  // ─────────── ② 同一个 bvid 再看一次：不新增，原地更新 ───────────
  {
    const before = loadSeen(ROOT, 'fish').items.length
    markSeen(ROOT, 'fish', { bvid: 'BV1xx411c7mD', title: '同一个视频', score: 3, note: '改主意了' })
    const after = loadSeen(ROOT, 'fish').items.length
    rec('②-a 看第二遍不新增记录（同一 bvid 原地替换）', after === before, `${before} → ${after}`)
    const it = loadSeen(ROOT, 'fish').items.find((x) => x.bvid === 'BV1xx411c7mD')
    rec('②-b 评分被更新了', it && it.score === 3, `score=${it && it.score}`)

    // 反例：换一个 bvid 必须新增（否则"不新增"就变成了"永远只留一条"）
    markSeen(ROOT, 'fish', { bvid: 'BV1GJ411x7h7', title: '另一个视频' })
    const after2 = loadSeen(ROOT, 'fish').items.length
    rec('②-c 换成新 bvid 照样新增（判据没写宽）', after2 === after + 1, `${after} → ${after2}`)
  }

  // ─────────── ③ hasSeen 必须只认自己的 ───────────
  {
    rec('③-a fish 认得出自己看过', hasSeen(ROOT, 'fish', 'BV1GJ411x7h7') === true)
    // ⚠️ codex 没看过这条 ⇒ 必须 false（写错成全局一份的话这里会 true）
    rec('③-b ★ codex 没看过的就是没看过（不是共享一份）',
      hasSeen(ROOT, 'codex', 'BV1GJ411x7h7') === false)
  }

  // ─────────── ④ 画像：加分、减分、归零就删 ───────────
  {
    updateProfile(ROOT, 'fish', { keywords: { 设计: 2, 建模: 1.5 } })
    let p = loadProfile(ROOT, 'fish')
    rec('④-a 画像写进去了', p.keywords['设计'] === 2, JSON.stringify(p.keywords))

    // 再加分是累加，不是覆盖
    updateProfile(ROOT, 'fish', { keywords: { 设计: 1 } })
    p = loadProfile(ROOT, 'fish')
    rec('④-b 再加分是累加（2 + 1 = 3）', p.keywords['设计'] === 3, String(p.keywords['设计']))

    // 减分（明确说"不想看这个"要能压下去）
    updateProfile(ROOT, 'fish', { keywords: { 建模: -1.5 } })
    p = loadProfile(ROOT, 'fish')
    rec('④-c 减分生效，权重归零的键被删掉',
      p.keywords['建模'] === undefined, JSON.stringify(p.keywords))

    // 画像用不上时不许凭空造兴趣
    const empty = loadProfile(ROOT, 'antigravity')
    rec('④-d 没教过的 agent 画像是空的（不编造）',
      Object.keys(empty.keywords).length === 0, JSON.stringify(empty.keywords))
  }

  // ─────────── ⑤ 打分：命中关键词才加分 ───────────
  {
    const prof = { keywords: { 设计: 3, 建模: 2 } }
    const a = scoreByProfile(prof, '产品设计思维', [])
    const b = scoreByProfile(prof, '建模全过程', [])
    const c = scoreByProfile(prof, '完全无关的内容', [])
    rec('⑤-a 命中"设计"得 3 分', a.score === 3, `score=${a.score} hit=${a.hit}`)
    rec('⑤-b 命中"建模"得 2 分', b.score === 2, `score=${b.score}`)
    rec('⑤-c 一个都没命中得 0 分（不许默认给分）', c.score === 0, `score=${c.score}`)
    // 两个都命中就都加
    const d = scoreByProfile(prof, '设计与建模的关系', [])
    rec('⑤-d 命中多个就累加（3+2=5）', d.score === 5, `score=${d.score}`)
  }

  // ─────────── ⑥ 日报：标题行固定成 ### BV号（数条数靠它） ───────────
  {
    const r = writeDigest(ROOT, 'fish', {
      date: '2026-11-20',
      items: [
        { bvid: 'BV1xx411c7mD', title: '测试一', score: 4, why: '因为好看', note: '一句话' },
        { bvid: 'BV1GJ411x7h7', title: '测试二' },
      ],
    })
    rec('⑥-a 日报落盘了', r.ok && existsSync(r.path), r.path)
    const txt = readFileSync(r.path, 'utf8')
    const cnt = (txt.match(/^### BV/gm) || []).length
    rec('⑥-b 数 ### BV 行就是条数（2 条）', cnt === 2, `数到 ${cnt}`)
    rec('⑥-c 正文里带"为什么值得"', txt.includes('因为好看'))

    const days = listDigests(ROOT, 'fish')
    rec('⑥-d 日报能列出来', days.days.includes('2026-11-20'), days.days.join(','))

    // ⚠️ 日报也必须一人一份
    const other = listDigests(ROOT, 'codex')
    rec('⑥-e ★ codex 那边看不到 fish 的日报', !other.days.includes('2026-11-20'), other.days.join(',') || '(空)')
  }

  // ─────────── ⑦ agentId 校验：空的不许写、穿越的不许写 ───────────
  {
    const e1 = throws(() => agentDir(ROOT, ''))
    rec('⑦-a agentId 为空要报错（不许落进公共目录）', e1 !== null, e1 && e1.message.slice(0, 30))
    const e2 = throws(() => agentDir(ROOT, '../evil'))
    rec('⑦-b 带 ../ 的要被拒（防目录穿越）', e2 !== null, e2 && e2.message.slice(0, 40))
    const e3 = throws(() => agentDir(ROOT, 'a/b'))
    rec('⑦-c 带斜杠的要被拒', e3 !== null)
  }
} finally {
  rmSync(ROOT, { recursive: true, force: true })
}

const pass = out.filter((x) => x.ok).length
console.log(`\n===== ${pass} 通过 / ${out.length - pass} 失败 / 共 ${out.length} =====`)
process.exit(pass === out.length ? 0 : 1)
