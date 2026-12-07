// 把编译好的桌面端 exe 放到仓库根目录，起名 `UC.exe`。
//
// 原因：`desktop/src-tauri/target/release/uc-desktop.exe` 藏得太深，
// 老大每次都要翻半天才找得到。根目录放一份就直观了。
//
// ⚠️ 这个 exe 是自包含的（Tauri 把 lib 静态链进去了），旁边那个
//    `uc_desktop_lib.dll` 只是 `crate-type` 带出来的副产物，运行不需要。
//    实测把 exe 单独复制到根目录能正常启动、界面和数据都对。

import { copyFileSync, existsSync, statSync } from 'node:fs'
import { dirname, join, resolve } from 'node:path'
import { fileURLToPath } from 'node:url'

const root = resolve(dirname(fileURLToPath(import.meta.url)), '..')
const src = join(root, 'desktop', 'src-tauri', 'target', 'release', 'uc-desktop.exe')
const dest = join(root, 'UC.exe')

if (!existsSync(src)) {
  console.error(`[copy-desktop-exe] 找不到编译产物：${src}`)
  console.error('先跑 `npm run build:tauri`（或在 desktop/ 下 cargo build --release）。')
  process.exit(1)
}

try {
  copyFileSync(src, dest)
} catch (e) {
  if (e.code === 'EBUSY' || e.code === 'EPERM') {
    console.error(`[copy-desktop-exe] 复制失败：${dest} 正在被占用。`)
    console.error('先关掉正在运行的 UC.exe 再重新编译。')
    process.exit(1)
  }
  throw e
}

const mb = (statSync(dest).size / 1024 / 1024).toFixed(1)
console.log(`[copy-desktop-exe] 已更新 ${dest}（${mb} MB）`)
