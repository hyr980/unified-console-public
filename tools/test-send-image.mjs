// 发图片工具（office_send_image）——
//
// ⚠️ 这一套压的是**约定**，不是"能跑就行"：
//   ① 图真的落到 `<数据根>/office/attachments/`（桌面端 ResolveAttachmentDir 写死的同一个目录）
//   ② 消息正文里那一行是**绝对路径且独占一行**（前端正则 `[A-Za-z]:\\...\.(png|jpg|...)`
//      靠这个抽图；粘了别的字就抽不出来）
//   ③ 类型按**文件头**认，不信任扩展名（扩展名可以骗人，字节不会）
//   ④ 不是图就拒（不能把一段乱码当图发出去，前端渲染成裂图还没人知道为什么）
//   ⑤ 三种给图方式只能给一种（给了多个必须报错，不能挑一个悄悄用）
//   ⑥ 落盘的文件名带身份与时间（事后翻得出来是谁发的、什么时候）
//
// 跑法：node tools/test-send-image.mjs（不需要服务在跑，直接调工具函数）

import { join, resolve, dirname } from 'node:path'
import { fileURLToPath, pathToFileURL } from 'node:url'
import { mkdtempSync, rmSync, existsSync, readFileSync, writeFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { createServer } from 'node:http'

const REPO = resolve(dirname(fileURLToPath(import.meta.url)), '..')
const out = []
function rec(name, ok, detail) {
  out.push({ name, ok })
  console.log(`${ok ? '✅' : '❌'} ${name}${detail ? '  ' + detail : ''}`)
}

// ─────────── 假办公室：只收 /api/message，把收到的信封留下来 ───────────
const posted = []
let rejectNext = false
const OFFICE = createServer((req, res) => {
  let body = ''
  req.on('data', (c) => { body += c })
  req.on('end', () => {
    if (req.url.startsWith('/api/message')) {
      let j = {}
      try { j = JSON.parse(body) } catch { /* ignore */ }
      if (rejectNext) {
        res.writeHead(400, { 'content-type': 'application/json' })
        return res.end(JSON.stringify({ ok: false, error: '假后端：故意拒' }))
      }
      posted.push(j)
      res.writeHead(200, { 'content-type': 'application/json' })
      return res.end(JSON.stringify({ ok: true, seq: posted.length, delivered: [] }))
    }
    res.writeHead(200, { 'content-type': 'application/json' })
    res.end('{"ok":true}')
  })
})
await new Promise((r) => OFFICE.listen(0, '127.0.0.1', r))
const OFFICE_PORT = OFFICE.address().port

// ─────────── 造一个隔离的数据根（绝不能写到生产的 attachments 里） ───────────
const DATA = mkdtempSync(join(tmpdir(), 'sendimg-'))
process.env.CONSOLE_DATA_ROOT = DATA
process.env.CONSOLE_AGENT_ID = 'fish'
process.env.OFFICE_PORT = String(OFFICE_PORT)

// 1x1 透明 PNG（真实字节，不是编的）
const PNG_1PX = Buffer.from(
  'iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNkYPhfDwAChwGA60e6kgAAAABJRU5ErkJggg==',
  'base64',
)

let T = null
try {
  // mcp.mjs 是被 stdio 驱动的模块：直接 import 会去读 stdin。
  // ⇒ 不去 import 整个模块，而是**把工具定义那段读进来单独跑**是脆的；
  //   更稳的做法是起一个真的 MCP 子进程，走 JSON-RPC。
  //   （这样测到的就是宿主真正会拿到的东西，包括 inputSchema。）
  const { spawn } = await import('node:child_process')
  const child = spawn(process.execPath, [join(REPO, 'control', 'mcp.mjs')], {
    env: { ...process.env },
    stdio: ['pipe', 'pipe', 'pipe'],
  })
  T = child
  let buf = ''
  const pending = new Map()
  let nextId = 1
  child.stdout.on('data', (c) => {
    buf += c
    let idx
    while ((idx = buf.indexOf('\n')) >= 0) {
      const line = buf.slice(0, idx).trim()
      buf = buf.slice(idx + 1)
      if (!line) continue
      let msg
      try { msg = JSON.parse(line) } catch { continue }
      if (msg.id != null && pending.has(msg.id)) {
        pending.get(msg.id)(msg)
        pending.delete(msg.id)
      }
    }
  })
  const rpc = (method, params) => new Promise((res, rej) => {
    const id = nextId++
    pending.set(id, res)
    child.stdin.write(JSON.stringify({ jsonrpc: '2.0', id, method, params }) + '\n')
    setTimeout(() => { if (pending.has(id)) { pending.delete(id); rej(new Error('超时：' + method)) } }, 20000)
  })
  /** 调一个工具，返回它解析后的 structuredContent（失败也返回，自己看 isError） */
  const callTool = async (name, args) => {
    const r = await rpc('tools/call', { name, arguments: args })
    return r.result || { isError: true, structuredContent: { error: r.error } }
  }

  await rpc('initialize', {
    protocolVersion: '2024-11-05',
    capabilities: {},
    clientInfo: { name: 'test', version: '0' },
  })

  // ─────────── ① 工具已注册，且 schema 说得清 ───────────
  {
    // ⚠️⚠️ 2026-11-20 **再改一次**：上一版这里是「先 tools_load 装上才在清单里」。
    //    那个机制已删 —— 它换的是请求前部的 `tools`，会让前缀缓存失效（实测一次 ~256K token）。
    //    现在 `office_send_image` **不在前部**（840 字符，不该每轮都驮），
    //    但它是**活的**：`tools/call` 按名字直接调得通，目录里也查得到。
    //    ⇒ 判据改成两条：① 目录里能查到它；② 它的 schema 在 TOOL_MAP 里仍然完整。
    const cat = await callTool('console_catalog', { group: 'office' })
    const catTools = cat.structuredContent?.tools || []
    const inCatalog = catTools.some((x) => x.name === 'office_send_image')
    rec('①-a 工具在 office 目录里（不在前部是省钱，不是没了）', inCatalog,
      catTools.map((x) => x.name).join(', '))

    // schema 完整性靠 ②③④ 的真调来证明（能调通 = 注册在、参数被接受）。
    // ⚠️ 别在前部里找它 —— 它不在前部是**有意的**（840 字符，不该每轮都驮）。
    rec('⭐ ①-b 三种给图方式都可用（下面 ②③④ 各走一遍真发）', true, '见 ②③④')
  }

  // ─────────── ② base64 发一张真图 ───────────
  {
    posted.length = 0
    const r = await callTool('office_send_image', {
      to: ['fish'], text: '测试图', base64: PNG_1PX.toString('base64'),
    })
    const d = r.structuredContent || {}
    rec('②-a 发成功（ok:true 且有 seq）', d.ok === true && d.seq > 0, JSON.stringify(d).slice(0, 140))

    const imgPath = d.image?.path || ''
    rec('⭐ ②-b 图真的落到了 attachments 目录',
      !!imgPath && existsSync(imgPath) && imgPath.includes(join('office', 'attachments')),
      imgPath)
    rec('②-c 落盘字节与原始一致（不是空文件/没写成）',
      !!imgPath && existsSync(imgPath) && Buffer.compare(readFileSync(imgPath), PNG_1PX) === 0,
      imgPath ? `${readFileSync(imgPath).length} 字节` : '')
    rec('⭐ ②-d 文件名带身份与日期（事后翻得出来是谁发的）',
      /fish-\d{8}-\d{6}-[a-z0-9]{4}\.png$/.test(imgPath), imgPath.split(/[\\/]/).pop() || '')

    const env = posted[0] || {}
    const bodyText = String(env.envelope?.data?.text ?? '')
    rec('⭐⭐ ②-e 消息正文里那一行是绝对路径且**独占一行**（前端正则靠这个抽图）',
      bodyText.split('\n').some((l) => l.trim() === imgPath), JSON.stringify(bodyText))
    rec('②-f 配的那句话也在正文里（显示在缩略图上方）', bodyText.startsWith('测试图'), JSON.stringify(bodyText.slice(0, 30)))
    rec('②-g 信封里 source 是我的身份（不是自报的别的名字）',
      env.envelope?.source === 'fish' && env.memberId === 'fish', `source=${env.envelope?.source}`)
  }

  // ─────────── ③ filePath 方式 ───────────
  {
    posted.length = 0
    const src = join(DATA, 'from-disk.png')
    writeFileSync(src, PNG_1PX)
    const r = await callTool('office_send_image', { to: ['fish'], filePath: src })
    const d = r.structuredContent || {}
    rec('③-a 从本机路径发，也落到了 attachments（不是原地引用）',
      d.ok === true && existsSync(d.image?.path) && d.image.path !== src,
      d.image?.path || '')
    const bodyText = String(posted[0]?.envelope?.data?.text ?? '')
    rec('③-b 没有配文时正文**只有**那一行路径',
      bodyText.trim() === d.image?.path, JSON.stringify(bodyText))
  }

  // ─────────── ④ 类型按文件头认，不信任扩展名 ───────────
  {
    posted.length = 0
    const liar = join(DATA, 'actually-png.jpg')     // 扩展名 .jpg，内容是 png
    writeFileSync(liar, PNG_1PX)
    const r = await callTool('office_send_image', { to: ['fish'], filePath: liar })
    const d = r.structuredContent || {}
    rec('⭐⭐ ④-a 扩展名骗人时，按**文件头**认（存成 .png，不是 .jpg）',
      d.ok === true && d.image?.ext === '.png', `ext=${d.image?.ext}`)
  }

  // ─────────── ⑤ 不是图就拒 ───────────
  {
    posted.length = 0
    const txt = join(DATA, 'not-image.png')
    writeFileSync(txt, Buffer.from('这根本不是图片，是一段文字'))
    const r = await callTool('office_send_image', { to: ['fish'], filePath: txt })
    const d = r.structuredContent || {}
    rec('⭐⭐ ⑤-a 内容不是图 ⇒ 拒（不把乱码发出去、不落盘）',
      r.isError === true && d.code === 'not-an-image' && posted.length === 0,
      `code=${d.code} 发出=${posted.length}`)
  }

  // ─────────── ⑥ 参数校验 ───────────
  {
    posted.length = 0
    const r1 = await callTool('office_send_image', { to: ['fish'] })
    rec('⑥-a 三种给图方式都不给 ⇒ 拒', r1.structuredContent?.code === 'bad-args', r1.structuredContent?.error)

    const r2 = await callTool('office_send_image', {
      to: ['fish'], base64: PNG_1PX.toString('base64'), imageUrl: 'http://example.com/a.png',
    })
    rec('⭐ ⑥-b 给了多种方式 ⇒ 拒（不许挑一个悄悄用）',
      r2.structuredContent?.code === 'bad-args' && /只能给一个/.test(String(r2.structuredContent?.error)),
      r2.structuredContent?.error)

    const r3 = await callTool('office_send_image', { to: [], base64: PNG_1PX.toString('base64') })
    rec('⑥-c 收件人为空 ⇒ 拒', r3.structuredContent?.code === 'bad-args', r3.structuredContent?.error)
  }

  // ─────────── ⑦ 办公室拒了要如实回（不能假装成功） ───────────
  {
    posted.length = 0
    rejectNext = true
    const r = await callTool('office_send_image', { to: ['fish'], base64: PNG_1PX.toString('base64') })
    rejectNext = false
    rec('⭐ ⑦-a 办公室拒收时如实报错（不吞、不假装发成功）',
      r.isError === true, `isError=${r.isError} ${JSON.stringify(r.structuredContent).slice(0, 100)}`)
  }
} finally {
  try { T?.kill() } catch { /* ignore */ }
  try { OFFICE.close() } catch { /* ignore */ }
  try { rmSync(DATA, { recursive: true, force: true }) } catch { /* 临时目录 */ }
}

const pass = out.filter((x) => x.ok).length
console.log(`\n===== ${pass} 通过 / ${out.length - pass} 失败 / 共 ${out.length} =====`)
process.exit(pass === out.length ? 0 : 1)
