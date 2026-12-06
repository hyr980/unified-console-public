// B 站后端的纯逻辑自检：不依赖网络，只验本地那几处判据能不能区分正反。
//
// ⚠️ 为什么要有这个（而不是只依赖 test-watch 那套真打 B 站的验收）：
//    打网络的验收一红，你分不清是"代码错了"还是"今天 B 站风控紧"。
//    把纯逻辑（输入归一化、凭据不外泄）先钉死，网络那部分单独一套。
//
// ⚠️ 2026-11-20：原来这里还测"该不该叫醒 / 唤醒话术"那一套（events.mjs），
//    那套自唤醒逻辑已被删除（用户：「一旦加这个就是你们三个人一块起来刷」），
//    对应的用例一并去掉 —— 别留一个 import 指着一个不存在的文件。
//
// 跑法：node backend/bili/test/selftest.mjs

import { parseBvid } from '../lib/api.mjs'
import { credentialStatus, saveCredential } from '../lib/credential.mjs'
import { mkdtempSync, rmSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'

const out = []
const rec = (name, ok, detail) => {
  out.push({ name, ok })
  console.log(`${ok ? '✅' : '❌'} ${name}${detail ? '  ' + detail : ''}`)
}
const throws = (fn) => { try { fn(); return null } catch (e) { return e } }

// ─────────── ① BV 号识别：四种输入都要认，认不出的要报错（不能静默当成有效） ───────────
{
  const cases = [
    ['纯 BV 号', 'BV1GJ411x7h7', 'BV1GJ411x7h7'],
    ['完整链接', 'https://www.bilibili.com/video/BV1GJ411x7h7', 'BV1GJ411x7h7'],
    ['带分P', 'https://www.bilibili.com/video/BV1GJ411x7h7?p=3', 'BV1GJ411x7h7'],
    ['带多余空格', '  BV1GJ411x7h7  ', 'BV1GJ411x7h7'],
  ]
  for (const [label, input, want] of cases) {
    const r = parseBvid(input)
    rec(`① 认得出${label}`, r.bvid === want, `${input} → ${r.bvid}`)
  }
  // ⚠️ 反例：认不出必须抛，不许返回空 bvid 让人以为成功
  const err = throws(() => parseBvid('这不是一个视频'))
  rec('①-c 认不出就报错（不许静默返回空）', err !== null && /认不出/.test(err.message), err ? err.message.slice(0, 40) : '没抛！')

  // 分P 必须带出来 —— 取字幕要用它定位 cid
  const withPage = parseBvid('https://www.bilibili.com/video/BV1GJ411x7h7?p=3')
  rec('①-d 分P 跟出来（取字幕要用）', withPage.page === 3, `page=${withPage.page}`)

  // av 号也要认
  const av = parseBvid('av80433022')
  rec('①-e 认得出 av 号', av.aid === 80433022, `aid=${av.aid}`)

  // b23 短链要识别成"需要解析"，不能被当成纯 BV
  const short = parseBvid('https://b23.tv/abc123')
  rec('①-f b23 短链被认出来（交给后面去跳转解析）', Boolean(short.shortUrl), short.shortUrl || '没认出来')
}

// ─────────── ② 凭据状态：绝不许把 Cookie 本身露出来 ───────────
{
  const dir = mkdtempSync(join(tmpdir(), 'bili-cred-'))
  try {
    const s1 = credentialStatus(dir)
    rec('②-a 没登录时如实说没登录', s1.loggedIn === false)
    rec('②-b 没登录时给得出提示', typeof s1.hint === 'string' && s1.hint.length > 0)

    // 写一份假凭据
    saveCredential(dir, { cookie: 'SESSDATA=SECRET_VALUE_123; bili_jct=CSRF_TOKEN_456', mid: '42', uname: '测试号' })
    const s2 = credentialStatus(dir)
    rec('②-c 登录后如实说登录了', s2.loggedIn === true, `uname=${s2.uname}`)
    rec('②-d 报出关键字段齐不齐', s2.hasSessData === true && s2.hasBiliJct === true)

    // ⭐ 最重要的一条：状态里**不许**出现凭据值
    const blob = JSON.stringify(s2)
    rec('②-e ★ 状态里绝不带 Cookie 值', !/SECRET_VALUE_123/.test(blob) && !/CSRF_TOKEN_456/.test(blob), blob.slice(0, 60))
    rec('②-e2 ★ 也不许带 SESSDATA 的赋值形态', !/SESSDATA=/.test(blob))
  } finally {
    rmSync(dir, { recursive: true, force: true })
  }
}

// ─────────── 汇总 ───────────
const pass = out.filter((x) => x.ok).length
console.log(`\n===== ${pass} 通过 / ${out.length - pass} 失败 / 共 ${out.length} =====`)
process.exit(pass === out.length ? 0 : 1)
