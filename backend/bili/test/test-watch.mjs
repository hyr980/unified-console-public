// 「看懂一条视频」整条链路的验收：真打 B 站，不 mock。
//
// ⚠️ 这一套里最重要的一条是 ③：**字幕不许是别人视频的**。
//    2026-11-20 实撞过：未签名的 `x/player/v2` 会随机返回别的视频的字幕，
//    而外面一点异常都看不出来（code=0、有 subtitle_url、能解出正文）。
//    我用"连打 N 次，每次内容必须一致"来钉住它 —— 缓存污染的特征就是**每次不一样**。
//
// 跑法：node backend/bili/test/test-watch.mjs
//   前提：后端在 19394 上跑着（或自己传 BILI_PORT），并且已扫码登录。

const BASE = `http://127.0.0.1:${process.env.BILI_PORT || 19394}`

const out = []
const rec = (name, ok, detail) => {
  out.push({ name, ok })
  console.log(`${ok ? '✅' : '❌'} ${name}${detail ? '  ' + detail : ''}`)
}

async function post(p, body, timeoutMs = 60000) {
  const r = await fetch(BASE + p, {
    method: 'POST',
    headers: { 'content-type': 'application/json' },
    body: JSON.stringify(body || {}),
    signal: AbortSignal.timeout(timeoutMs),
  })
  return r.json()
}
const sleep = (ms) => new Promise((r) => setTimeout(r, ms))

try {
  // ─────────── ① 前置：后端在跑 ───────────
  let health = null
  try {
    health = await fetch(`${BASE}/health`, { signal: AbortSignal.timeout(5000) }).then((r) => r.json())
  } catch { /* 下面报 */ }
  rec('①-a 后端在跑', Boolean(health && health.ok), health ? `pid=${health.pid}` : '探不到')
  if (!health) throw new Error('后端没起，后面的都没法测')
  rec('①-b 已登录（字幕/搜索要用）', Boolean(health.credential && health.credential.loggedIn),
    health.credential && (health.credential.uname || '(没有昵称)'))

  // ─────────── ② 视频信息（免登录） ───────────
  const v = await post('/api/video', { bvid: 'BV1GJ411x7h7' })
  rec('②-a 视频信息拿得到', v.ok === true && Boolean(v.title), v.title)
  rec('②-b 带封面与分P（分P 里有 cid，取字幕要用）',
    typeof v.cover === 'string' && Array.isArray(v.pages) && v.pages.length > 0,
    `分P=${v.pages && v.pages.length} cid=${v.pages && v.pages[0] && v.pages[0].cid}`)

  // ─────────── ③ ⭐ 字幕：内容必须稳定且属于本视频 ───────────
  {
    const runs = []
    for (let i = 0; i < 3; i += 1) {
      const s = await post('/api/subtitle', { bvid: 'BV1GJ411x7h7' })
      runs.push(s)
      await sleep(1400)
    }
    const goods = runs.filter((s) => s.ok && s.count > 0)
    rec('③-a 三次里都拿得到字幕（wbi 签名版是稳的）', goods.length === 3,
      `拿到 ${goods.length}/3`)

    if (goods.length) {
      // ⭐ 核心判据：三次的首行必须一样
      const firsts = goods.map((s) => (s.text || '').split('\n')[0])
      const uniq = new Set(firsts)
      rec('③-b ★ 三次的首行完全相同（内容没被随机换掉）', uniq.size === 1,
        uniq.size === 1 ? firsts[0].slice(0, 40) : `出现 ${uniq.size} 种：${[...uniq].map((x) => x.slice(0, 20)).join(' / ')}`)

      // 内容得跟这个视频有关（Rick Astley 那支）
      const t = goods[0].text || ''
      rec('③-c 字幕内容确实是这个视频的（含歌名/歌手）',
        /永不放弃|瑞克|Rick|Never Gonna/i.test(t), t.split('\n')[0].slice(0, 40))

      // 时间轴不许超过片长（第二道保险）
      const dur = Number(goods[0].duration) || 0
      const last = (t.match(/\[(\d+):(\d+)\]/g) || []).pop() || ''
      const m = /\[(\d+):(\d+)\]/.exec(last)
      const lastSec = m ? Number(m[1]) * 60 + Number(m[2]) : 0
      rec('③-d 字幕时间轴没超出片长', dur === 0 || lastSec <= dur + 30,
        `最后一条 ${lastSec}s / 片长 ${dur}s`)
    }
  }

  // ─────────── ④ 弹幕（免登录） ───────────
  {
    const d = await post('/api/danmaku', { bvid: 'BV1uv411q7Mv', limit: 10 })
    rec('④-a 弹幕拿得到', d.ok === true && d.count > 0, `${d.count} 条 / 共 ${d.total}`)
    rec('④-b 弹幕带时间戳（能定位到画面）',
      Array.isArray(d.danmaku) && /^\[\d\d:\d\d\]/.test(d.danmaku[0] || ''),
      d.danmaku && d.danmaku[0])

    // ⭐ 边界：limit=0 必须真给 0 条（2026-11-20 修掉的真 bug：
    //    原来 `Number(limit) || 200` 让 0 变成"没传"，回了 95 条）
    const d0 = await post('/api/danmaku', { bvid: 'BV1uv411q7Mv', limit: 0 })
    rec('④-c ★ limit=0 就真给 0 条（不许回退成默认值）',
      d0.count === 0, `count=${d0.count} total=${d0.total}`)
    rec('④-d limit=0 时总数照报（不是整条都空）',
      Number.isFinite(d0.total) && d0.total > 0, `total=${d0.total}`)
    // 反例：limit=1 必须只给 1 条（证明不是"永远给全部"）
    const d1 = await post('/api/danmaku', { bvid: 'BV1uv411q7Mv', limit: 1 })
    rec('④-e limit=1 就只给 1 条（判据没写宽）', d1.count === 1, `count=${d1.count}`)
  }

  // ─────────── ⑤ 抽帧（免登录，靠本机 ffmpeg） ───────────
  {
    const t0 = Date.now()
    const f = await post('/api/frames', { bvid: 'BV1uv411q7Mv', at: [30, 120], width: 480, prefix: 'test' }, 180000)
    const took = ((Date.now() - t0) / 1000).toFixed(1)
    rec('⑤-a 抽帧成功', f.ok === true && f.okCount > 0, `成 ${f.okCount} / 败 ${f.failCount}，耗时 ${took}s`)
    rec('⑤-b 返回了本地路径（前端 Agent 能直接 read_file 看）',
      Array.isArray(f.frames) && f.frames.some((x) => typeof x.path === 'string' && x.path.length > 0),
      (f.frames || []).filter((x) => x.path).map((x) => x.path.split('\\').pop()).join(', '))
    rec('⑤-c 失败的帧也如实列出来（不藏）',
      Array.isArray(f.frames) && f.frames.every((x) => x.path || x.error),
      `共 ${(f.frames || []).length} 项`)

    // ⭐ 边界：时间点超片长不许静默丢掉（2026-11-20 修掉的真 bug：
    //    原来回 ok:true + frames:[]，看起来"成功了只是没帧"，其实全被过滤了）
    const fBad = await post('/api/frames', { bvid: 'BV1uv411q7Mv', at: [99999] }, 180000)
    rec('⑤-d ★ 时间点全超片长 ⇒ 必须报错，不许回 ok:true',
      fBad.ok === false, fBad.ok === false ? String(fBad.error || '').slice(0, 60) : '居然回了 ok:true！')
    rec('⑤-e ★ 被跳过的点要列出来（让人知道为什么）',
      Array.isArray(fBad.skipped) && fBad.skipped.length > 0,
      JSON.stringify(fBad.skipped || []).slice(0, 80))

    // 部分超、部分正常：照抽正常的，但把跳过的报出来
    const fMix = await post('/api/frames', { bvid: 'BV1uv411q7Mv', at: [20, 99999] }, 180000)
    rec('⑤-f 部分超片长 ⇒ 照抽正常的，同时报跳过的',
      fMix.ok === true && fMix.okCount > 0 && fMix.skippedCount === 1,
      `成 ${fMix.okCount} / 跳过 ${fMix.skippedCount}`)
  }

  // ─────────── ⑦ "有没有字幕"要用硬判据，不靠猜 ───────────
  //    ⚠️ 2026-11-20 用户要求：用无头浏览器对照两个视频，找出真正的判据。
  //       找到的是 `x/v2/subtitle/web/view?oid=<cid>&pid=<aid>`：
  //         有字幕 ⇒ 几 KB protobuf；没字幕 ⇒ **恰好 2 字节**（空消息）。
  //       而且三档 cookie（匿名/只cookie/+buvid3）结果一致 ⇒ 不需要登录。
  {
    const yes = await post('/api/subtitle/has', { bvid: 'BV1GJ411x7h7' })
    rec('⑦-a 有字幕的视频：判据说 has=true', yes.has === true, `bytes=${yes.bytes}`)
    rec('⑦-b 有字幕 ⇒ 响应体明显大于 2 字节', yes.bytes > 2, `bytes=${yes.bytes}`)

    const no = await post('/api/subtitle/has', { bvid: 'BV1uv411q7Mv' })
    rec('⑦-c ★ 没字幕的视频：判据说 has=false', no.has === false, `bytes=${no.bytes}`)
    rec('⑦-d ★ 没字幕 ⇒ 响应体恰好 2 字节（空消息）', no.bytes === 2, `bytes=${no.bytes}`)

    // ⭐ 这一条是"判据能不能区分正反"的关键：两个视频必须给出不同答案
    rec('⑦-e ★ 两个视频结论不同（判据有区分能力）', yes.has !== no.has,
      `${yes.has} vs ${no.has}`)

    // 字幕接口的措辞：没字幕就直说，不许暗示"再试"
    const s = await post('/api/subtitle', { bvid: 'BV1uv411q7Mv' })
    rec('⑦-f 没字幕时 noSubtitle=true', s.noSubtitle === true)
    rec('⑦-g ★ 措辞不许写"再试/过一会儿"（会让人白等）',
      typeof s.note === 'string' && !/再试|过一会儿|稍后重试/.test(s.note),
      String(s.note || '').slice(0, 60))
    rec('⑦-h 附上判据证据（bytes）', s.subtitleProbe && s.subtitleProbe.bytes === 2,
      JSON.stringify(s.subtitleProbe || null))
  }

  // ─────────── ⑧ 搜索（要 buvid3，不一定要登录） ───────────
  {
    const s = await post('/api/search', { keyword: '产品设计', limit: 3 })
    rec('⑥-a 搜索有结果', s.ok === true && s.count > 0, `${s.count} 条`)
    rec('⑥-b 标题里的高亮标签被清掉（<em> 不该出现）',
      (s.videos || []).every((x) => !/[<>]/.test(x.title || '')),
      (s.videos && s.videos[0] && s.videos[0].title || '').slice(0, 30))
  }

  // ─────────── ⑨ 评论 ───────────
  {
    const c = await post('/api/comments', { bvid: 'BV1uv411q7Mv', limit: 3 })
    rec('⑨-a 评论拿得到', c.ok === true && c.count > 0, `${c.count} 条`)
    rec('⑨-b 评论带用户名与正文',
      (c.comments || []).every((x) => typeof x.user === 'string' && typeof x.text === 'string'),
      (c.comments && c.comments[0] && c.comments[0].user) || '')
  }
} catch (e) {
  rec('执行没抛异常', false, String((e && e.message) || e))
}

const pass = out.filter((x) => x.ok).length
console.log(`\n===== ${pass} 通过 / ${out.length - pass} 失败 / 共 ${out.length} =====`)
process.exit(pass === out.length ? 0 : 1)
