// 把后端 console-*.exe 放进 desktop/src-tauri/bin/，供 Tauri 安装包按
// `bundle.resources` 的映射打进去。
//
// 为什么要这一步：`bundle.resources` 只挂了 bin/git/ 和 bin/gh.exe，
// 六个默认后端 console-*.exe 需经此脚本暂存进资源表（P1 起 bili/douyin 合并为 console-media.exe，旧的 console-douyin 不再存在）。装完以后桌面壳
// （desktop/src-tauri/src/lib.rs 的 resolve_local_service_bin）会在
// exe 同级 → bin/ → resources/bin/ 里找 console-supervisor，
// 全都没有就停在「找不到控制面程序 console-supervisor」。
//
// 先从当前工作树构建到独立目标目录，避免捡到开发版或旧打包目录里的二进制。
// 支持 `--tsnet-only` 仅重编并暂存最新 `uc-tsnet.exe`（绝不覆盖正在运行的 tools/uc-tsnet/uc-tsnet.exe）。
import { createHash } from 'node:crypto'
import { spawnSync } from 'node:child_process'
import { copyFileSync, existsSync, mkdirSync, readdirSync, readFileSync, renameSync, rmSync, statSync, writeFileSync } from 'node:fs'
import { dirname, join, resolve } from 'node:path'
import { fileURLToPath } from 'node:url'

const root = resolve(dirname(fileURLToPath(import.meta.url)), '..', '..')
const tsnetOnly = process.argv.includes('--tsnet-only')

const REQUIRED = [
  'console-supervisor.exe',
  'console-mcp.exe',
  'console-office.exe',
  'console-memory-v2-http.exe',
  'console-memory-v2-onnx.exe',
  'console-memory-v2-vector-index.exe',
  'console-git.exe',
  'console-media.exe',
]

const destDir = join(root, 'desktop', 'src-tauri', 'bin')
mkdirSync(destDir, { recursive: true })

if (!tsnetOnly) {
  const targetDir = resolve(root, process.env.UC_BACKEND_TARGET_DIR || 'rust/target/installer-build')
  const build = spawnSync('cargo', [
    'build', '--locked', '--release', '--workspace', '--features', 'console-memory-v2/onnx',
    '--manifest-path', join(root, 'rust', 'Cargo.toml'),
    '--target-dir', targetDir,
  ], { cwd: root, stdio: 'inherit' })
  if (build.error) throw build.error
  if (build.status !== 0) process.exit(build.status ?? 1)
  const srcDir = join(targetDir, 'release')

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
}

function resolveGoBinary() {
  const candidates = [
    process.env.UC_GO_BIN,
    'go',
    process.platform === 'win32' ? 'C:\\Program Files\\Go\\bin\\go.exe' : '/usr/local/go/bin/go',
  ].filter(Boolean)
  for (const bin of candidates) {
    const probe = spawnSync(bin, ['version'], { encoding: 'utf8' })
    if (!probe.error && probe.status === 0) {
      return { bin, version: (probe.stdout || '').trim() }
    }
  }
  return null
}

function computeTsnetSourceFingerprint(tsnetDir) {
  const files = readdirSync(tsnetDir)
    .filter((f) => f === 'go.mod' || f === 'go.sum' || (f.endsWith('.go') && !f.endsWith('_test.go')))
    .sort()
  const hash = createHash('sha256')
  let latestMtimeMs = 0
  for (const f of files) {
    const abs = join(tsnetDir, f)
    const st = statSync(abs)
    if (st.mtimeMs > latestMtimeMs) latestMtimeMs = st.mtimeMs
    hash.update(f)
    hash.update('\0')
    hash.update(readFileSync(abs))
    hash.update('\0')
  }
  return { files, sourceSha256: hash.digest('hex'), latestMtimeMs }
}

// 必需：每次打包直接从当前 tools/uc-tsnet 源码编译到暂存目录（绝不捡旧二进制，也绝不覆盖可能正在运行的 tools/uc-tsnet/uc-tsnet.exe）。
const tsnetDir = join(root, 'tools', 'uc-tsnet')
const tsnetDest = join(destDir, 'uc-tsnet.exe')
const tsnetMetaDest = join(destDir, 'uc-tsnet-build.json')
if (!existsSync(join(tsnetDir, 'go.mod'))) {
  console.error('[stage-installer-bin] 缺少 tools/uc-tsnet/go.mod，无法构建 uc-tsnet.exe。')
  process.exit(1)
}
const goInfo = resolveGoBinary()
if (!goInfo) {
  console.error('[stage-installer-bin] 未检测到 Go 工具链（请安装 Go 或设置 UC_GO_BIN），拒绝复用可能过期的旧 uc-tsnet.exe。')
  process.exit(1)
}

const srcFp = computeTsnetSourceFingerprint(tsnetDir)
const tmpOut = join(destDir, `uc-tsnet.exe.stage.${process.pid}`)
const goBuild = spawnSync(goInfo.bin, ['build', '-trimpath', '-ldflags=-s -w', '-o', tmpOut, '.'], {
  cwd: tsnetDir,
  stdio: 'inherit',
})
if (goBuild.error) {
  try { rmSync(tmpOut, { force: true }) } catch { /* ignore */ }
  console.error(`[stage-installer-bin] 构建 uc-tsnet.exe 失败：${goBuild.error.message}`)
  process.exit(1)
}
if (goBuild.status !== 0 || !existsSync(tmpOut)) {
  try { rmSync(tmpOut, { force: true }) } catch { /* ignore */ }
  console.error(`[stage-installer-bin] 构建 uc-tsnet.exe 失败（退出码 ${goBuild.status}）。`)
  process.exit(1)
}

try {
  renameSync(tmpOut, tsnetDest)
} catch (e) {
  try { rmSync(tmpOut, { force: true }) } catch { /* ignore */ }
  if (e.code === 'EBUSY' || e.code === 'EPERM') {
    console.error(`[stage-installer-bin] 替换失败：${tsnetDest} 正被占用（可能正在运行）。`)
    process.exit(1)
  }
  throw e
}

const tsnetBytes = readFileSync(tsnetDest)
const tsnetSha256 = createHash('sha256').update(tsnetBytes).digest('hex')
const buildMeta = {
  binary: 'uc-tsnet.exe',
  sha256: tsnetSha256,
  size: tsnetBytes.length,
  sourceSha256: srcFp.sourceSha256,
  sourceFiles: srcFp.files,
  goVersion: goInfo.version,
  builtAt: new Date().toISOString(),
}
writeFileSync(tsnetMetaDest, JSON.stringify(buildMeta, null, 2) + '\n', 'utf8')
console.log(`  uc-tsnet.exe  ${(tsnetBytes.length / 1024 / 1024).toFixed(2)} MB  sha256=${tsnetSha256.slice(0, 16)}… (${goInfo.version})`)
