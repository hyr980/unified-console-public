// 把后端 console-*.exe 放进 desktop/src-tauri/bin/，供 Tauri 安装包按
// `bundle.resources` 的映射打进去。
//
// 为什么要这一步：`bundle.resources` 只挂了 bin/git/ 和 bin/gh.exe，
// 七个 console-*.exe 一个都没进资源表。装完以后桌面壳
// （desktop/src-tauri/src/lib.rs 的 resolve_local_service_bin）会在
// exe 同级 → bin/ → resources/bin/ 里找 console-supervisor，
// 全都没有就停在「找不到控制面程序 console-supervisor」。
//
// 源目录默认取 $UC_BACKEND_BIN，其次 D:\DSH-data\uc-installer-build\target\release，
// 最后退回仓库内的 rust/target/release（⚠️ 那份正被生产实例锁着，读取可以、覆盖不行，
// 所以这里只读源、只写 src-tauri/bin，不去动 rust/target）。

import { copyFileSync, existsSync, mkdirSync, readdirSync, statSync } from 'node:fs'
import { dirname, join, resolve } from 'node:path'
import { fileURLToPath } from 'node:url'

const root = resolve(dirname(fileURLToPath(import.meta.url)), '..', '..')

const REQUIRED = [
  'console-supervisor.exe',
  'console-mcp.exe',
  'console-office.exe',
  'console-memory.exe',
  'console-git.exe',
  'console-bili.exe',
  'console-douyin.exe',
]

const CANDIDATE_DIRS = [
  process.env.UC_BACKEND_BIN,
  join(root, '..', 'uc-installer-build', 'target', 'release'),
  'D:\\DSH-data\\uc-installer-build\\target\\release',
  join(root, 'rust', 'target', 'release'),
].filter(Boolean)

function pickSourceDir() {
  for (const dir of CANDIDATE_DIRS) {
    if (!existsSync(dir)) continue
    const found = REQUIRED.filter((n) => existsSync(join(dir, n)))
    if (found.length === REQUIRED.length) return dir
  }
  return null
}

const srcDir = pickSourceDir()
if (!srcDir) {
  console.error('[stage-installer-bin] 找不到完整的后端产物目录。依次找过：')
  for (const d of CANDIDATE_DIRS) {
    const hit = existsSync(d) ? REQUIRED.filter((n) => existsSync(join(d, n))).length : 0
    console.error(`  ${d}  ->  ${hit}/${REQUIRED.length}`)
  }
  console.error('先构建：cargo build --locked --release --workspace --manifest-path rust/Cargo.toml')
  process.exit(1)
}

const destDir = join(root, 'desktop', 'src-tauri', 'bin')
mkdirSync(destDir, { recursive: true })

console.log(`[stage-installer-bin] 源目录 ${srcDir}`)
let total = 0
for (const name of REQUIRED) {
  const src = join(srcDir, name)
  const dest = join(destDir, name)
  try {
    copyFileSync(src, dest)
  } catch (e) {
    if (e.code === 'EBUSY' || e.code === 'EPERM') {
      console.error(`[stage-installer-bin] 复制失败：${dest} 正被占用（可能正在运行）。`)
      process.exit(1)
    }
    throw e
  }
  const mb = (statSync(dest).size / 1024 / 1024).toFixed(1)
  total += statSync(dest).size
  console.log(`  ${name}  ${mb} MB`)
}
console.log(`[stage-installer-bin] 已就位 ${REQUIRED.length} 个，合计 ${(total / 1024 / 1024).toFixed(1)} MB`)
