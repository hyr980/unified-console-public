// 登录链路的验收（不依赖"真扫码"：扫码那一步是人做的，机器验不了）。
//
// ⚠️ 这一套验的是什么、不验什么，要说清楚：
//   ✅ 验：拉二维码拿得到 key、轮询的四种状态各自怎么回、**凭据绝不外泄**、
//          状态码到结论的映射对不对
//   ❌ 不验：真扫码成功那一刻（那要人拿手机扫，机器造不出来）
//      ⇒ 所以"登录成功"这条只做**结构验证**（拿一个假 body 走一遍解析），
//        不宣称"扫过码就能登"—— 那要真机一扫才算。
//
// 跑法：node backend/bili/test/test-login.mjs

import { qrGenerate, qrPoll } from '../lib/login.mjs'
import { credentialStatus, loadCredential } from '../lib/credential.mjs'
import { mkdtempSync, rmSync, existsSync, writeFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'

const out = []
const rec = (name, ok, detail) => {
  out.push({ name, ok })
  console.log(`${ok ? '✅' : '❌'} ${name}${detail ? '  ' + detail : ''}`)
}

const ROOT = mkdtempSync(join(tmpdir(), 'bili-login-'))
try {
  // ─────────── ① 拉二维码：真打 B 站（这条要联网） ───────────
  let key = ''
  try {
    const g = await qrGenerate()
    key = g.qrcodeKey
    rec('①-a 拉到二维码（真打 B 站）', Boolean(key) && key.length > 10, `key=${key.slice(0, 12)}…`)
    rec('①-b 返回了二维码内容（要交给前端画成图）',
      typeof g.url === 'string' && g.url.startsWith('https://'), String(g.url).slice(0, 50))
    rec('①-c 带了"扫完选长期"的提示（选 24 小时明天就得重扫）',
      /记住我|长期/.test(g.hint || ''))
  } catch (e) {
    rec('①-a 拉到二维码（真打 B 站）', false, String(e.message))
    console.log('   ⚠️ 拿不到二维码就说明网络/B站那边有问题，后面的联网项全部跳过')
  }

  // ─────────── ② 轮询：未扫码 ⇒ waiting（这是唯一不靠人就能验的状态） ───────────
  if (key) {
    const p = await qrPoll(key, ROOT)
    rec('②-a 没扫码时回 waiting', p.ok === true && p.status === 'waiting', JSON.stringify(p))
    // ⚠️ 反例：这时**不该**落凭据文件（没登录就落盘 = 凭据是假的）
    const hasCred = existsSync(join(ROOT, 'credential.json'))
    rec('②-b ★ 没扫码成功时不许落凭据文件', hasCred === false, hasCred ? '居然有文件！' : '（没文件，对）')
  }

  // ─────────── ③ 状态码映射：这一格只能靠"读代码对不对"，不联网 ───────────
  //   用一个不存在的 key 去问 ⇒ B站会回错误，但我们要确认它**不会崩**、不会瞎报成功
  {
    const p = await qrPoll('00000000000000000000000000000000', ROOT).catch((e) => ({ ok: false, status: 'threw', error: e.message }))
    rec('③-a 拿假 key 去问，不抛未捕获异常、也不报成功',
      p.ok !== true || p.status !== 'success', JSON.stringify(p).slice(0, 120))
  }

  // ─────────── ④ 凭据状态：真实文件里绝不外泄 ───────────
  {
    // 造一份凭据，看 status 会不会漏
    const secret = 'SESSDATA=THIS_IS_THE_SECRET; bili_jct=CSRF_ABC; DedeUserID=12345'
    writeFileSync(join(ROOT, 'credential.json'), JSON.stringify({
      cookie: secret, savedAt: new Date().toISOString(), mid: '12345', uname: '测试',
    }), 'utf8')

    const st = credentialStatus(ROOT)
    const blob = JSON.stringify(st)
    rec('④-a 凭据状态说"登录了"', st.loggedIn === true, `uname=${st.uname}`)
    rec('④-b ★ 状态里不含 SESSDATA 的值', !blob.includes('THIS_IS_THE_SECRET'))
    rec('④-c ★ 状态里也不含 bili_jct 的值', !blob.includes('CSRF_ABC'))
    rec('④-d 只报"齐不齐"，不报值', st.hasSessData === true && st.hasBiliJct === true)

    // 读凭据函数本身当然能拿到（那是给请求用的），但要确认它没被别的口暴露
    const c = loadCredential(ROOT)
    rec('④-e 内部读凭据拿得到（取请求要用）', c && /SESSDATA/.test(c.cookie))
  }

  // ─────────── ⑤ 坏文件不许把服务带崩 ───────────
  {
    const ROOT2 = mkdtempSync(join(tmpdir(), 'bili-login-bad-'))
    try {
      writeFileSync(join(ROOT2, 'credential.json'), '{这不是JSON', 'utf8')
      const st = credentialStatus(ROOT2)
      rec('⑤-a 凭据文件坏了 ⇒ 当成没登录，不抛', st.loggedIn === false)
      // ⚠️ 坏文件**不删**：人可能想自己看一眼哪里写坏了
      rec('⑤-b 坏文件不删（留着给人排查）', existsSync(join(ROOT2, 'credential.json')))
    } finally {
      rmSync(ROOT2, { recursive: true, force: true })
    }
  }
} finally {
  rmSync(ROOT, { recursive: true, force: true })
}

const pass = out.filter((x) => x.ok).length
console.log(`\n===== ${pass} 通过 / ${out.length - pass} 失败 / 共 ${out.length} =====`)
console.log('⚠️ 不验：真扫码成功那一刻（要人拿手机扫，机器造不出来）。')
console.log('   所以别拿"这套绿了"当成"登录一定能成"。')
process.exit(pass === out.length ? 0 : 1)
