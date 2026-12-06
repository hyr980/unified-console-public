// 「各自刷」的核心：给一个人挑一批**他没看过的**视频。
//
// ⭐ 这不是"拿推荐流"那么简单，判据有三层（缺一层就不叫"各自刷"）：
//   ① **按这个人的画像排序** —— 三个人口味不同，同一条列表给三个人应该排出不同顺序
//   ② **排除他看过的** —— 这里读的是他**自己**的 seen.json，不是别人的
//   ③ **不许直接返回推荐流原样** —— 推荐流是全账号共享的"你这个号最近在看什么"，
//      三个人一模一样；要靠关键词搜索 + 画像打分才有区别
//
// ⚠️ 为什么用"关键词搜索"而不是"首页推荐流"：
//    首页推荐（`x/web-interface/wbi/index/top/feed/rcmd`）拿到的列表对三个人**完全相同**
//    （同一个号），那就不叫"各自刷"了。
//    ⇒ 用他自己画像里的关键词去搜，再用他人的记录去重 —— 三个人搜的词不同、看到的就不同。
//
// ⚠️ 没有画像时怎么办：**不硬编造兴趣**。回 `needProfile: true` 让调用方先教会它，
//    或者显式传 keywords。宁可报"我还不知道你喜欢什么"，也不要随便塞一批给他。

import { bilisearch } from './api.mjs'
import { loadProfile, scoreByProfile, hasSeen } from './per-agent.mjs'

/**
 * @param {{agentId:string, dataDir:string, keywords?:string[], limit?:number, excludeBvids?:string[]}} p
 */
export async function pickForAgent({ agentId, dataDir, keywords, limit = 10, excludeBvids = [] }) {
  const profile = loadProfile(dataDir, agentId)
  const hasProfile = Object.keys(profile.keywords || {}).length > 0

  // ① 定搜什么词
  let kws = Array.isArray(keywords) ? keywords.filter(Boolean) : []
  if (!kws.length && hasProfile) {
    // 画像里权重最高的前 3 个词
    kws = Object.entries(profile.keywords)
      .sort((a, b) => b[1] - a[1])
      .slice(0, 3)
      .map(([k]) => k)
  }
  if (!kws.length) {
    return {
      ok: false,
      agentId,
      needProfile: true,
      error: `还不知道 ${agentId} 喜欢什么。先给几个关键词（keywords），或先把画像教出来。`,
      hint: '别随便塞一批视频 —— 那不是"他刷出来的"，是系统塞的。',
    }
  }

  // ② 每个词搜一批，汇总去重
  const bucket = new Map()
  const failed = []
  for (const k of kws) {
    try {
      const r = await bilisearch(k, { dataDir, limit: 20 })
      if (!r.ok) { failed.push({ keyword: k, error: r.error || '搜索没成功' }); continue }
      for (const v of r.videos || []) {
        if (!v.bvid || bucket.has(v.bvid)) continue
        bucket.set(v.bvid, v)
      }
    } catch (e) {
      failed.push({ keyword: k, error: String((e && e.message) || e) })
    }
  }

  if (!bucket.size) {
    return {
      ok: false,
      agentId,
      keywords: kws,
      error: '一个视频都没搜到（可能是没登录，或者这些词在 B 站确实没什么结果）',
      failed,
    }
  }

  // ③ 去重：别人给的排除名单 + 他自己看过的
  const excl = new Set((excludeBvids || []).map(String))
  const fresh = []
  let skippedSeen = 0
  for (const v of bucket.values()) {
    if (excl.has(v.bvid)) continue
    if (hasSeen(dataDir, agentId, v.bvid)) { skippedSeen += 1; continue }
    fresh.push(v)
  }

  // ④ 按他自己的画像打分排序
  const scored = fresh.map((v) => {
    const s = scoreByProfile(profile, v.title, [v.author])
    return { ...v, _score: s.score, _hit: s.hit }
  })
  scored.sort((a, b) => {
    if (b._score !== a._score) return b._score - a._score
    // 同分按播放量（热度兜底，别把默默无闻的排前面）
    return (b.play || 0) - (a.play || 0)
  })

  const picked = scored.slice(0, Number(limit) || 10)
  return {
    ok: true,
    agentId,
    keywords: kws,
    // ⚠️ 把"为什么是这几条"说清楚：画像命中词、看过所以跳过了几条
    basis: {
      profileKeywords: hasProfile ? Object.keys(profile.keywords).length : 0,
      candidates: bucket.size,
      skippedSeen,
      skippedExcluded: (excludeBvids || []).length,
    },
    ...(failed.length ? { failed } : {}),
    count: picked.length,
    videos: picked.map((v) => ({
      bvid: v.bvid,
      title: v.title,
      author: v.author,
      play: v.play,
      duration: v.duration,
      // 画像命中：给调用方看"为什么挑它"
      score: v._score,
      hitKeywords: v._hit,
    })),
  }
}
