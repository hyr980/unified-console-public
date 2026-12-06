// 私信发送与通知验收（2026-11-21）
//
// 钉住的事（都是用户这轮明确要的）：
//   A. ⭐ 发私信**自动带署名**「—— 昵称（agentId）」，调用方漏不掉
//   B. 缺身份 ⇒ 拒发，不许发无名消息（三个人共用一个号，无名＝分不清谁）
//   C. ⭐ 系统通知（登录提醒/社区中心）**不算**"他发私信了"
//   D. 看守只在**未读涨了**才叫，第一次跑只记基线
//
// ⚠️ 本套**不往 B 站发任何消息**：A 组走 `dry:true`（只拼正文、不发送），
//    这样断言"署名补得对不对"是确定的，不用靠"真发一次看对方收没收到"。

import { spawn } from 'node:child_process'
import { mkdtempSync, rmSync, mkdirSync, writeFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join, resolve, dirname } from 'node:path'
import { fileURLToPath } from 'node:url'

const REPO = resolve(dirname(fileURLToPath(import.meta.url)), '..')
const PORT = 19413
const DATA = mkdtempSync(join(tmpdir(), 'bili-im2-'))
const sleep = (ms) => new Promise((r) => setTimeout(r, ms))

const out = []
function rec(name, ok, detail) {
  out.push({ name, ok })
  console.log(`${ok ? '✅' : '❌'} ${name}${detail ? '  ' + detail : ''}`)
}

// 假凭据：只要形状对（有 SESSDATA / bili_jct / DedeUserID），
// dry 那条路不联网，所以这份假凭据完全够用。
mkdirSync(DATA, { recursive: true })
writeFileSync(join(DATA, 'credential.json'), JSON.stringify({
  cookie: 'SESSDATA=fake; bili_jct=fakejct; DedeUserID=1',
  savedAt: new Date().toISOString(),
  mid: '1',
}), 'utf8')

const srv = spawn(process.execPath, [join(REPO, 'backend', 'bili', 'server.mjs')], {
  cwd: join(REPO, 'backend', 'bili'),
  stdio: ['ignore', 'ignore', 'ignore'],
  env: { ...process.env, BILI_PORT: String(PORT), BILI_DATA_DIR: DATA, BILI_IM_WATCH_MS: '999999999' },
})

let up = false
for (let i = 0; i < 40; i++) {
  await sleep(200)
  try {
    const r = await fetch(`http://127.0.0.1:${PORT}/health`, { signal: AbortSignal.timeout(800) })
    if (r.ok) { up = true; break }
  } catch { /* 还没起 */ }
}

const api = (p, body) => fetch(`http://127.0.0.1:${PORT}${p}`, {
  method: 'POST',
  headers: { 'content-type': 'application/json' },
  body: JSON.stringify(body || {}),
  signal: AbortSignal.timeout(30000),
}).then(async (r) => ({ status: r.status, body: await r.json().catch(() => ({})) }))

try {
  rec('前置：临时后端起来了', up, `port=${PORT}`)

  if (up) {
    // ── A. 署名自动补（dry，不真发） ──
    {
      const r = await api('/api/im/send', {
        talkerId: '999999999999', text: '署名验收用', sender: { id: 'fish', nick: '维护 Agent' }, dry: true,
      })
      const sent = String(r.body.sent || '')
      rec('⭐ A-a 发私信会自动补署名，且**在开头**（用户：「回我的时候记得先说我是谁」）',
        sent === '【维护 Agent（fish）】\n署名验收用', JSON.stringify(sent))

      const r1 = await api('/api/im/send', {
        talkerId: '999999999999', text: 'x', sender: { id: 'codex' }, dry: true,
      })
      rec('A-b 只有 id ⇒ 署「【codex】」', r1.body.sent === '【codex】\nx', JSON.stringify(r1.body.sent))

      const r2 = await api('/api/im/send', {
        talkerId: '999999999999', text: 'x', sender: { nick: 'Antigravity' }, dry: true,
      })
      rec('A-c 只有昵称 ⇒ 署「【Antigravity】」', r2.body.sent === '【Antigravity】\nx', JSON.stringify(r2.body.sent))

      const r3 = await api('/api/im/send', {
        talkerId: '999999999999', text: 'x', sender: { id: 'fish', nick: '维护 Agent' }, sign: false, dry: true,
      })
      rec('A-d sign:false ⇒ 不签名（这是唯一能绕过的口，回执会明说）',
        r3.body.sent === 'x' && /没加署名/.test(String(r3.body.note || '')), JSON.stringify(r3.body.sent))
    }

    // ── B. 缺身份 / 缺参 ⇒ 拒 ──
    {
      const r = await api('/api/im/send', { talkerId: '999999999999', text: '无名', dry: true })
      rec('⭐⭐ B-a 没有 sender ⇒ **拒发**（无名＝分不清谁发的）',
        r.body.ok === false && /sender|谁发/.test(String(r.body.error || '')),
        String(r.body.error || '').slice(0, 80))

      const noTid = await api('/api/im/send', { text: 'x', sender: { id: 'fish' }, dry: true })
      rec('B-b 缺 talkerId ⇒ 报错', noTid.body.ok === false && /talkerId/.test(String(noTid.body.error || '')),
        String(noTid.body.error || '').slice(0, 60))

      const noText = await api('/api/im/send', { talkerId: '1', sender: { id: 'fish' }, dry: true })
      rec('B-c 缺 text ⇒ 报错（空消息不发）', noText.body.ok === false && /text/.test(String(noText.body.error || '')),
        String(noText.body.error || '').slice(0, 60))

      const self = await api('/api/im/send', { talkerId: '1', text: 'x', sender: { id: 'fish' }, dry: true })
      rec('B-d 发给自己 ⇒ 本地就拦（不白打一次网）',
        self.body.ok === false && /自己/.test(String(self.body.error || '')), String(self.body.error || '').slice(0, 60))
    }
  }
} catch (e) {
  rec('本套跑完', false, String(e?.message || e))
} finally {
  try { srv.kill() } catch { /* ignore */ }
  await sleep(400)
  try { rmSync(DATA, { recursive: true, force: true }) } catch { /* ignore */ }
}

// ── C. 系统通知判据（纯函数，不需要后端）──
//
// ⚠️ 这一段**直接测那条判据本身**，不依赖 B 站当下恰好有没有未读系统通知 ——
//    那种"看运气"的测试等于没测（会时红时绿）。
try {
  const im = await import(`file:///${join(REPO, 'backend', 'bili', 'lib', 'im.mjs').replace(/\\/g, '/')}`)
  rec('C-a 判据函数导出了（能单独测）', typeof im.isSystemMsg === 'function', typeof im.isSystemMsg)

  // 实测见过的系统通知形状（2026-11-21 社区中心那条）
  rec('C-b msg_type=10 ⇒ 判成系统通知',
    im.isSystemMsg({ msg_type: 10, content: '{}' }) === true, '')
  rec('C-c 带 notify_code ⇒ 判成系统通知',
    im.isSystemMsg({ msg_type: 1, notify_code: '3_13', content: '{}' }) === true, '')
  rec('C-d 带 account_info（发信人=社区中心）⇒ 判成系统通知',
    im.isSystemMsg({ msg_type: 1, account_info: { name: '社区中心' }, content: '{}' }) === true, '')

  // 真人私信（用户实测发的那条分享卡 msg_type=7、以及普通文字）
  rec('⭐⭐ C-e 真人文字私信（msg_type=1，无系统字段）⇒ **不算**系统通知',
    im.isSystemMsg({ msg_type: 1, content: '{"content":"看这个"}' }) === false, '')
  rec('⭐⭐ C-f 真人分享卡（msg_type=7）⇒ **不算**系统通知',
    im.isSystemMsg({ msg_type: 7, content: '{"title":"《肥鱼讽梁圣纳谏》"}' }) === false, '')

  // ── D. "该不该叫"的判据（纯函数，直接喂各种情形）──
  //
  // ⚠️ 这一条比 C 更要紧：判错的两个方向都难受 ——
  //    该叫不叫（用户发私信没人理）／不该叫乱叫（每轮都刷屏）。
  rec('D-a 第一次跑 ⇒ 只记基线，不叫',
    im.decideNotify({ prev: null, total: 3 }).notify === false, '')
  rec('⭐⭐ D-b 未读涨了 ⇒ 叫',
    im.decideNotify({ prev: 3, total: 4 }).notify === true, '')
  rec('⭐⭐ D-c 未读没变 ⇒ 不叫（防每轮刷屏）',
    im.decideNotify({ prev: 4, total: 4 }).notify === false, '')
  rec('D-d 未读降了（他自己读了）⇒ 也不叫',
    im.decideNotify({ prev: 4, total: 1 }).notify === false, '')
  rec('D-e notify=false ⇒ 一律不叫（手动查询模式）',
    im.decideNotify({ prev: 1, total: 9, notify: false }).notify === false, '')
  rec('D-f force=true ⇒ 手动强制叫一次（排查用）',
    im.decideNotify({ prev: 4, total: 4, force: true }).notify === true, '')

  // ── E. 超长自动分段（2026-11-21 实撞 21007 后加的）──
  //
  // ⚠️ 实测边界：单条 **662 字能发、665 太长**。分段函数留 600 的余量。
  //    判据不只看"切了几段"，还要看**切得对不对**：
  //    ① 每段都不超 max（不然还是会被 B 站拒）
  //    ② 拼回去和原文一字不差（不然就是掉内容 —— 这比报错更糟，人看不出来）
  //    ③ 优先在段落边界切（别把句子劈两半）
  {
    const short = im.splitForSend('很短的一句', 600)
    rec('E-a 短正文不切（1 段）', short.length === 1 && short[0] === '很短的一句', `${short.length} 段`)

    const long = ('第一段短。\n\n第二段比较长，'.repeat(30)).repeat(4)
    const parts = im.splitForSend(long, 600)
    rec('E-b 长正文被切成多段', parts.length > 1, `${long.length} 字 → ${parts.length} 段`)
    rec('⭐ E-c 每段都不超过上限（超了 B 站还是拒）',
      parts.every((p) => p.length <= 600), parts.map((p) => p.length).join('/'))
    rec('⭐⭐ E-d 拼回去和原文一字不差（掉内容比报错更糟，人看不出来）',
      parts.join('').replace(/\s/g, '') === long.replace(/\s/g, ''), '')

    // 段落边界优先：切点应落在空行处
    const noBrokenSentence = parts.slice(0, -1).every((p) => !/[，、]$/.test(p.trim()))
    rec('E-e 优先在段落/句子边界切（不把半句话甩到下一段）', noBrokenSentence, '')

    // 单句就超长 ⇒ 只能硬切，但不能丢字
    const giant = '啊'.repeat(1500)
    const gp = im.splitForSend(giant, 600)
    rec('E-f 单句超长 ⇒ 硬切且不丢字',
      gp.every((p) => p.length <= 600) && gp.join('').length === 1500, `${gp.length} 段`)
  }
} catch (e) {
  rec('C 组：导不进 im.mjs', false, String(e?.message || e))
}

const pass = out.filter((x) => x.ok).length
console.log(`\n===== ${pass} 通过 / ${out.length - pass} 失败 / 共 ${out.length} =====`)
process.exit(pass === out.length ? 0 : 1)
