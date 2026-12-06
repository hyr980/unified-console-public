// 壳的孤儿回收：管道断开后壳要活着、后端要继续服务、失联够久才收。
//
// ⚠️ 这个脚本验的是**壳自己的逻辑**（child.mjs 那 10 次实例号判定）。
//    它不能验"托管崩了整个服务会怎样" —— 那由运行环境的 Job Object 管，
//    实测托管一死连同壳和后端 1 秒内全没，根本轮不到壳的判定
//    （详见 child.mjs 文件头那段）。两者分开，别把前者当成后者。
//
// 跑法：node tools/smoke-orphan.mjs

import { spawn } from 'node:child_process'
import { join, dirname, resolve } from 'node:path'
import { fileURLToPath } from 'node:url'
import { existsSync, readFileSync } from 'node:fs'

const REPO = resolve(dirname(fileURLToPath(import.meta.url)), '..')
const out = []
function rec(name, ok, detail) { out.push({ name, ok }); console.log(`${ok ? '✅' : '❌'} ${name}${detail ? '  ' + detail : ''}`) }
const sleep = (ms) => new Promise((r) => setTimeout(r, ms))

const PORT = 27997
const DATA = join(REPO, '.dev', 'orphan-test')
const INSTANCE = `orphan-test-${Date.now()}`

// 起一个壳，把它的控制面端口指到一个没人听的地方 —— 这样每次 checkSupervisor 都失败
const shell = spawn(process.execPath, [join(REPO, 'supervisor', 'child.mjs'), 'office'], {
  cwd: REPO,
  env: {
    ...process.env,
    CONSOLE_INSTANCE_ID: INSTANCE,
    CONSOLE_DATA_ROOT: DATA,
    CONSOLE_PORT: '27996',
    OFFICE_DATA_DIR: join(DATA, 'office'),
    OFFICE_PORT: String(PORT),
    MEM3_PORT: '27995',
  },
  stdio: ['ignore', 'pipe', 'pipe'],
  windowsHide: true,
})

shell.stdout.on('data', () => {})
shell.stderr.on('data', () => {})

async function portUp() {
  try {
    const r = await fetch(`http://127.0.0.1:${PORT}/health`, { signal: AbortSignal.timeout(500) })
    return r.ok
  } catch { return false }
}

let up = false
for (let i = 0; i < 40; i += 1) {
  await sleep(300)
  if (await portUp()) { up = true; break }
}
rec('壳把后端带起来了', up, up ? `端口 ${PORT}` : '15 秒内没起')

// 断开壳的输出管道（模拟托管被强杀时它的 pipe 断掉）
shell.stdout.destroy()
shell.stderr.destroy()
await sleep(1500)
rec('管道断开后壳还活着', shell.exitCode === null, shell.exitCode === null ? '' : `死了 code=${shell.exitCode}`)
rec('管道断开后后端仍在服务', await portUp(), '端口还通')

// 失联够久（3 秒一次 × 10 次 ≈ 33 秒）必须收掉 —— 不能永远活着
console.log('   （等它自己收后端，最多 45 秒）')
let gone = false
for (let i = 0; i < 90; i += 1) {
  await sleep(500)
  if (!(await portUp())) { gone = true; break }
}
rec('失联够久后后端被收掉', gone, gone ? '端口已释放（孤儿被回收）' : '45 秒后还活着 —— 回收没生效')

// 日志里要能看出是那 10 次检查干的
{
  const f = join(DATA, 'control', 'logs', 'child-office.log')
  const txt = existsSync(f) ? readFileSync(f, 'utf8') : ''
  const hit = /联系不上托管|实例号不符|失联/.test(txt)
  rec('壳日志记下了失联过程', hit, hit ? '' : `日志尾部：${txt.trim().slice(-160)}`)
}

if (shell.exitCode === null) shell.kill()

const bad = out.filter((x) => !x.ok)
console.log(`\n${out.length - bad.length}/${out.length} 通过`)
process.exit(bad.length ? 1 : 0)
