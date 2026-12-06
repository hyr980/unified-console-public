// 扫码登录：拿二维码 → 给人扫 → 轮询 → 落凭据。
//
// ⚠️ 为什么走扫码而不是短信（2026-11-20 实测，别改回去）：
//    `POST passport.bilibili.com/x/passport-login/web/sms/send` 需要 `seckode`（极验滑块结论），
//    匿名直打回 `{"code":-400,"message":"请求错误"}`。
//    而 **二维码接口是通的**（实测 generate 回 code=0 带 qrcode_key，poll 回 86101「未扫码」）。
//    ⇒ 扫码：不需要手机号、不需要过滑块、不惊动风控。
//
// ⚠️ 二维码只有 180 秒左右有效，且**轮询太勤会被限**：实测 2 秒一次没问题，
//    别写成 200ms。这里默认 2 秒。
//
// ⚠️ 凭据要落到 `<数据根>/bili/credential.json`（不进仓库，见 credential.mjs）。

import { request as httpsRequest } from 'node:https'
import { saveCredential } from './credential.mjs'

const UA = 'Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 '
  + '(KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36'

/** 极简 GET，只要 JSON 与 set-cookie */
function getJson(url) {
  return new Promise((resolve, reject) => {
    const u = new URL(url)
    const req = httpsRequest({
      hostname: u.hostname,
      path: u.pathname + u.search,
      method: 'GET',
      headers: {
        'User-Agent': UA,
        Referer: 'https://www.bilibili.com/',
        Accept: 'application/json, text/plain, */*',
      },
      timeout: 10000,
    }, (res) => {
      const chunks = []
      const cookies = []
      // ⚠️ 登录成功的 Set-Cookie **就在这一层**（不是 body 里的 url 参数）
      for (const c of (res.headers['set-cookie'] || [])) cookies.push(String(c).split(';')[0])
      res.on('data', (c) => chunks.push(c))
      res.on('end', () => {
        const text = Buffer.concat(chunks).toString('utf8')
        let data = null
        try { data = JSON.parse(text) } catch { data = null }
        resolve({ status: res.statusCode, data, text, cookies })
      })
    })
    req.on('timeout', () => req.destroy(new Error('请求超时')))
    req.on('error', reject)
    req.end()
  })
}

/** 拉一张新二维码 */
export async function qrGenerate() {
  const r = await getJson('https://passport.bilibili.com/x/passport-login/web/qrcode/generate')
  const d = r.data
  if (!d || d.code !== 0 || !d.data || !d.data.qrcode_key) {
    throw new Error(`拉二维码失败：code=${d && d.code} ${(d && d.message) || ''}`)
  }
  return {
    ok: true,
    qrcodeKey: d.data.qrcode_key,
    // 这个 url 就是二维码的内容，交给调用方去渲染成图
    url: d.data.url,
    hint: '用 B 站 App 扫码；确认时选「记住我/长期」，否则明天得重扫。二维码约 3 分钟有效。',
  }
}

/**
 * 问一次"扫了没"。
 *
 * B 站这个接口的 `data.code` 含义（实测值）：
 *   0     = 成功（这一轮会带 Set-Cookie）
 *   86101 = 未扫码
 *   86090 = 已扫码、等你确认
 *   86038 = 二维码已失效
 *
 * @returns {{ok:boolean, status:string, savedAt?:string, uname?:string, error?:string}}
 */
export async function qrPoll(qrcodeKey, dataDir) {
  if (!qrcodeKey) throw new Error('缺 qrcodeKey')
  const r = await getJson(
    `https://passport.bilibili.com/x/passport-login/web/qrcode/poll?qrcode_key=${encodeURIComponent(qrcodeKey)}`,
  )
  const d = r.data
  if (!d || d.code !== 0) {
    return { ok: false, status: 'error', error: `轮询失败：code=${d && d.code} ${(d && d.message) || ''}` }
  }
  const inner = d.data || {}
  const code = Number(inner.code)

  if (code === 86101) return { ok: true, status: 'waiting', message: '还没扫码' }
  if (code === 86090) return { ok: true, status: 'scanned', message: '已扫码，等你在手机上点确认' }
  if (code === 86038) return { ok: false, status: 'expired', error: '二维码已失效，重新拉一张' }

  if (code === 0) {
    // ⭐ 两条路都收：Set-Cookie（实测在这里）与 body 里的 url 参数
    const fromCookie = r.cookies.join('; ')
    let cookie = fromCookie
    if (!/SESSDATA=/.test(cookie) && inner.url) {
      // 后备：url 里带 ?SESSDATA=...&bili_jct=...
      try {
        const q = new URL(inner.url).searchParams
        const parts = []
        for (const k of ['SESSDATA', 'bili_jct', 'DedeUserID', 'DedeUserID__ckMd5', 'sid']) {
          const v = q.get(k)
          if (v) parts.push(`${k}=${v}`)
        }
        if (parts.length) cookie = parts.join('; ')
      } catch { /* url 解析不了就用 cookie */ }
    }
    if (!/SESSDATA=/.test(cookie)) {
      return {
        ok: false,
        status: 'error',
        error: '登录成功了，但没拿到 SESSDATA（Set-Cookie 和 url 里都没有）—— 这不该发生，请把这条回报给我',
      }
    }
    const saved = saveCredential(dataDir, {
      cookie,
      // ⚠️ 只记这两个"能给人看"的字段，不记 cookie 本身
      mid: inner.mid || undefined,
      uname: inner.uname || undefined,
    })
    return {
      ok: true,
      status: 'success',
      savedAt: saved.savedAt,
      uname: saved.uname,
      mid: saved.mid,
    }
  }

  return { ok: false, status: 'unknown', error: `没见过的状态码 ${code}` }
}
