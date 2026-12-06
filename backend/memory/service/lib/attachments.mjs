// 附件：一个条目可以挂文件（截图 / 脚本 / 代码 / 模型 / 文档…）
// 定位：附件本身是**内容的一部分**，但**不写进 body** —— body 保持纯净，
//       附件表在 /get 与 /export 时动态渲染。这样改附件不用重算向量，手改正文也不会跟自动区打架。
import { mkdirSync, existsSync, statSync, copyFileSync, unlinkSync, readdirSync, readFileSync, rmSync } from 'node:fs'
import { createHash } from 'node:crypto'
import { basename, extname, join, resolve } from 'node:path'
import { attachmentsDir } from './paths.mjs'

/** 单个附件大小上限（字节）——记忆库不是网盘，大视频请放别处 */
export const MAX_ATTACHMENT_BYTES = 30 * 1024 * 1024

// 按后缀判类型。交接里的判定：**后缀本身就是标记**，不需要类型映射表之外的魔法。
const TYPE_BY_EXT = {
  '.jpg': '图片', '.jpeg': '图片', '.png': '图片', '.gif': '图片', '.webp': '图片', '.bmp': '图片',
  '.svg': '图片', '.ico': '图片', '.heic': '图片', '.tif': '图片', '.tiff': '图片',
  '.mp4': '视频', '.mov': '视频', '.webm': '视频', '.avi': '视频', '.mkv': '视频', '.gifv': '视频',
  '.mp3': '音频', '.wav': '音频', '.flac': '音频', '.ogg': '音频', '.m4a': '音频', '.aac': '音频',
  '.pdf': '文档', '.md': '文档', '.txt': '文档', '.rtf': '文档', '.epub': '文档',
  '.doc': '文档', '.docx': '文档', '.odt': '文档',
  '.xls': '表格', '.xlsx': '表格', '.csv': '表格', '.ods': '表格',
  '.ppt': '幻灯片', '.pptx': '幻灯片', '.odp': '幻灯片',
  '.json': '数据', '.yaml': '数据', '.yml': '数据', '.toml': '数据', '.xml': '数据',
  '.db': '数据', '.sqlite': '数据', '.sqlite3': '数据', '.parquet': '数据',
  '.js': '代码', '.mjs': '代码', '.cjs': '代码', '.ts': '代码', '.jsx': '代码', '.tsx': '代码',
  '.py': '代码', '.ps1': '代码', '.cmd': '代码', '.bat': '代码', '.sh': '代码',
  '.c': '代码', '.h': '代码', '.cpp': '代码', '.hpp': '代码', '.cs': '代码', '.java': '代码',
  '.hlsl': '代码', '.glsl': '代码', '.shader': '代码', '.rs': '代码', '.go': '代码',
  '.css': '网页', '.scss': '网页', '.html': '网页', '.htm': '网页',
  '.zip': '压缩包', '.7z': '压缩包', '.rar': '压缩包', '.tar': '压缩包', '.gz': '压缩包',
  '.blend': '模型', '.blend1': '模型', '.fbx': '模型', '.obj': '模型', '.glb': '模型',
  '.gltf': '模型', '.vrm': '模型', '.unitypackage': '模型', '.stl': '模型', '.usd': '模型',
  '.prefab': '资源', '.mat': '资源', '.asset': '资源', '.anim': '资源',
  '.dll': '二进制', '.exe': '二进制', '.so': '二进制', '.bin': '二进制', '.asar': '二进制',
  '.patched': '二进制', '.log': '日志', '.diff': '日志', '.patch': '日志',
}

export function classify(file) {
  return TYPE_BY_EXT[extname(String(file)).toLowerCase()] || '文件'
}

/** Windows 文件名安全化：去掉 \ / : * ? " < > | 和控制字符，压缩空格，限量长 */
export function safeFileName(name) {
  const base = basename(String(name).replace(/\\/g, '/'))
  const cleaned = base
    .replace(/[\x00-\x1f<>:"/\\|?*]/g, '_')
    .replace(/\s+/g, ' ')
    .trim()
  if (!cleaned) return 'file'
  // 保留后缀，中间截断
  const ext = extname(cleaned)
  const stem = cleaned.slice(0, cleaned.length - ext.length)
  return (stem.slice(0, 80) + ext.slice(0, 12)) || 'file'
}

/** 条目的附件目录：data/attachments/<itemId>/ —— 用 id 不用标题，条目改名/换类目都不丢 */
export function itemDir(itemId) {
  return join(attachmentsDir(), String(itemId))
}

export function sha256OfFile(p) {
  const h = createHash('sha256')
  h.update(readFileSync(p))
  return h.digest('hex')
}

/** 登记进库（表在 db.mjs 建） */
function insertRow(db, { itemId, filename, origName, caption, size, sha256 }) {
  const now = Date.now()
  const row = db.prepare('SELECT id FROM attachments WHERE item_id=? AND filename=?').get(itemId, filename)
  const mime = extname(filename).toLowerCase().replace('.', '')
  if (row) {
    db.prepare(`UPDATE attachments SET orig_name=COALESCE(?,orig_name), caption=COALESCE(?,caption),
                size=?, sha256=?, mime=?, added_at=? WHERE id=?`)
      .run(origName ?? null, caption ?? null, size, sha256, mime, now, row.id)
    return row.id
  }
  const info = db.prepare(`INSERT INTO attachments (item_id,filename,orig_name,caption,size,sha256,mime,added_at)
                           VALUES (?,?,?,?,?,?,?,?)`)
    .run(itemId, filename, origName ?? null, caption ?? null, size, sha256, mime, now)
  return Number(info.lastInsertRowid)
}

/**
 * 把一批文件挂到一个条目上。
 * @param list [{path, caption}]  path=本机源文件路径
 * @param replace true=先清掉该条目已有附件（默认 false，只追加）
 */
export function attachMany(db, itemId, list, { replace = false } = {}) {
  const dir = itemDir(itemId)
  if (!existsSync(dir)) mkdirSync(dir, { recursive: true })

  if (replace) {
    for (const f of readdirSync(dir)) { try { unlinkSync(join(dir, f)) } catch {} }
    db.prepare('DELETE FROM attachments WHERE item_id=?').run(itemId)
  }

  const done = [], skipped = []
  for (const a of list) {
    const src = resolve(String(a?.path || ''))
    if (!src || !existsSync(src)) { skipped.push({ path: a?.path, why: '源文件不存在' }); continue }
    let st
    try { st = statSync(src) } catch (e) { skipped.push({ path: src, why: '读不了：' + e.message }); continue }
    if (!st.isFile()) { skipped.push({ path: src, why: '不是文件' }); continue }
    if (st.size > MAX_ATTACHMENT_BYTES) {
      skipped.push({ path: src, why: `超过 ${MAX_ATTACHMENT_BYTES / 1048576}MB 上限（${(st.size / 1048576).toFixed(1)}MB）` })
      continue
    }
    if (resolve(dir) === resolve(src)) { skipped.push({ path: src, why: '源文件已经在附件目录里' }); continue }

    // 同名冲突：算 sha256，一样就当同一份跳过，不一样就加序号
    let name = safeFileName(src)
    const target0 = join(dir, name)
    if (existsSync(target0)) {
      const sameSize = statSync(target0).size === st.size
      if (sameSize) { skipped.push({ path: src, why: '同名同大小，视为已有' }); continue }
      const ext = extname(name)
      const stem = name.slice(0, name.length - ext.length)
      let n = 2
      while (existsSync(join(dir, `${stem}_${n}${ext}`))) n++
      name = `${stem}_${n}${ext}`
    }
    const target = join(dir, name)
    copyFileSync(src, target)
    const sha = sha256OfFile(target)
    const id = insertRow(db, {
      itemId, filename: name, origName: basename(src), caption: a?.caption || '',
      size: st.size, sha256: sha,
    })
    done.push({ id, filename: name, type: classify(name), size: st.size, caption: a?.caption || '' })
  }
  return { dir, done, skipped }
}

export function listAttachments(db, itemId) {
  const rows = db.prepare('SELECT * FROM attachments WHERE item_id=? ORDER BY id').all(itemId)
  return rows.map(r => ({
    filename: r.filename, orig_name: r.orig_name, caption: r.caption || '',
    type: classify(r.filename), size: r.size, sha256: r.sha256, mime: r.mime, added_at: r.added_at,
    path: join(itemDir(itemId), r.filename),   // 调用方要取文件时直接用，不用自己拼
  }))
}

export function removeAttachment(db, itemId, filename) {
  const row = db.prepare('SELECT id FROM attachments WHERE item_id=? AND filename=?').get(itemId, filename)
  if (!row) return false
  const p = join(itemDir(itemId), filename)
  try { if (existsSync(p)) unlinkSync(p) } catch {}
  db.prepare('DELETE FROM attachments WHERE id=?').run(row.id)
  return true
}

/** 附件表 → Markdown（导出时拼在正文后面；db 里的 body 保持干净） */
export function renderAttachmentsMd(list) {
  if (!list.length) return ''
  const lines = ['', '## 附件', '', '| 文件 | 类型 | 大小 | 说明 |', '|---|---|---|---|']
  for (const a of list) {
    const kb = a.size >= 1048576 ? (a.size / 1048576).toFixed(1) + ' MB' : Math.max(1, Math.round(a.size / 1024)) + ' KB'
    const cap = String(a.caption || '').replace(/\|/g, '／').replace(/\n/g, ' ')
    lines.push(`| \`${a.filename}\` | ${a.type} | ${kb} | ${cap || '—'} |`)
  }
  lines.push('')
  return lines.join('\n')
}

/** 附件里所有 caption 拼成一段，喂给索引文本（让「截图/报错截图」这类词能搜到） */
export function attachmentsIndexText(list) {
  return list.map(a => a.caption).filter(Boolean).join(' ')
}

/**
 * 清理附件：找出「没用的」三样东西。
 *   ① orphanFiles   目录里有文件，但库里没登记（多半是以前手工丢进去的、或登记被删了）
 *   ② deadRecords   库里登记了，但文件已经不在了
 *   ③ orphanDirs    条目已经不在了（或不是合法 id），目录还留着
 * ⭐ 默认 dryRun=true 只报告不动手；要真删必须显式传 dryRun:false。
 */
export function gcAttachments(db, { dryRun = true } = {}) {
  const base = attachmentsDir()
  const report = {
    base, dryRun,
    orphanFiles: [], deadRecords: [], orphanDirs: [],
    totalFiles: 0, totalBytes: 0,
    removedFiles: 0, removedDirs: 0, removedRecords: 0,
  }
  if (!existsSync(base)) return report

  const rows = db.prepare('SELECT id, item_id, filename, size FROM attachments').all()
  const byItem = new Map()
  for (const r of rows) {
    if (!byItem.has(r.item_id)) byItem.set(r.item_id, new Set())
    byItem.get(r.item_id).add(r.filename)
  }
  const liveItems = new Set(db.prepare('SELECT id FROM items').all().map(r => r.id))

  for (const e of readdirSync(base, { withFileTypes: true })) {
    if (!e.isDirectory()) continue
    const dir = join(base, e.name)
    const itemId = Number(e.name)
    if (!Number.isInteger(itemId) || !liveItems.has(itemId)) {
      const files = readdirSync(dir).length
      report.orphanDirs.push({ dir, files, reason: Number.isInteger(itemId) ? '条目已不存在' : '目录名不是条目 id' })
      continue
    }
    const registered = byItem.get(itemId) || new Set()
    for (const f of readdirSync(dir)) {
      const p = join(dir, f)
      let size = 0
      try { const st = statSync(p); if (st.isFile()) size = st.size } catch {}
      report.totalFiles++
      report.totalBytes += size
      if (!registered.has(f)) report.orphanFiles.push({ itemId, filename: f, size, path: p })
    }
  }

  // 登记了但文件没了
  for (const r of rows) {
    if (!existsSync(join(base, String(r.item_id), r.filename))) {
      report.deadRecords.push({ id: r.id, itemId: r.item_id, filename: r.filename })
    }
  }

  if (!dryRun) {
    for (const o of report.orphanFiles) {
      try { unlinkSync(o.path); report.removedFiles++ } catch {}
    }
    for (const d of report.orphanDirs) {
      try { rmSync(d.dir, { recursive: true, force: true }); report.removedDirs++ } catch {}
    }
    for (const r of report.deadRecords) {
      try { db.prepare('DELETE FROM attachments WHERE id=?').run(r.id); report.removedRecords++ } catch {}
    }
  }
  report.totalMB = +(report.totalBytes / 1048576).toFixed(2)
  return report
}
