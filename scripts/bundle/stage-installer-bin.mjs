// 把后端 console-*.exe 放进 desktop/src-tauri/bin/，供 Tauri 安装包按
// `bundle.resources` 的映射打进去。
//
// 为什么要这一步：`bundle.resources` 只挂了 bin/git/ 和 bin/gh.exe，
// 六个默认后端 console-*.exe 需经此脚本暂存进资源表（console-douyin 仅保留源码，不随默认包分发）。装完以后桌面壳
// （desktop/src-tauri/src/lib.rs 的 resolve_local_service_bin）会在
// exe 同级 → bin/ → resources/bin/ 里找 console-supervisor，
// 全都没有就停在「找不到控制面程序 console-supervisor」。
//
// 先从当前工作树构建到独立目标目录，避免捡到开发版或旧打包目录里的二进制。
import { spawnSync } from 'node:child_process'
import { copyFileSync, existsSync, mkdirSync, statSync } from 'node:fs'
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
]

const targetDir = resolve(root, process.env.UC_BACKEND_TARGET_DIR || 'rust/target/installer-build')
const build = spawnSync('cargo', [
  'build', '--locked', '--release', '--workspace', '--features', 'console-memory/onnx',
  '--manifest-path', join(root, 'rust', 'Cargo.toml'),
  '--target-dir', targetDir,
], { cwd: root, stdio: 'inherit' })
if (build.error) throw build.error
if (build.status !== 0) process.exit(build.status ?? 1)
const srcDir = join(targetDir, 'release')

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

// 可选：暂存 uc-tsnet.exe（若已预编译则直接复制；否则尝试调用 go build；均不可用时仅告警不中断既有流程）。
const tsnetDir = join(root, 'tools', 'uc-tsnet')
const tsnetSrc = join(tsnetDir, 'uc-tsnet.exe')
const tsnetDest = join(destDir, 'uc-tsnet.exe')
if (!existsSync(tsnetSrc) && existsSync(join(tsnetDir, 'go.mod'))) {
  const goBuild = spawnSync('go', ['build', '-trimpath', '-ldflags=-s -w', '-o', 'uc-tsnet.exe', '.'], {
    cwd: tsnetDir,
    stdio: 'inherit',
  })
  if (goBuild.error) {
    console.warn(`[stage-installer-bin] 跳过构建 uc-tsnet.exe（未检测到 Go）：${goBuild.error.message}`)
  } else if (goBuild.status !== 0) {
    console.warn(`[stage-installer-bin] 构建 uc-tsnet.exe 失败（退出码 ${goBuild.status}），跳过暂存`)
  }
}
if (existsSync(tsnetSrc)) {
  try {
    copyFileSync(tsnetSrc, tsnetDest)
    const mb = (statSync(tsnetDest).size / 1024 / 1024).toFixed(1)
    console.log(`  uc-tsnet.exe  ${mb} MB`)
  } catch (e) {
    if (e.code === 'EBUSY' || e.code === 'EPERM') {
      console.error(`[stage-installer-bin] 复制失败：${tsnetDest} 正被占用（可能正在运行）。`)
      process.exit(1)
    }
    throw e
  }
} else {
  console.warn('[stage-installer-bin] 未找到 tools/uc-tsnet/uc-tsnet.exe，跳过暂存（需在安装包中携带隧道功能时请先编译）。')
}
