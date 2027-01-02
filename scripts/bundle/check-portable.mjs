#!/usr/bin/env node
/**
 * 便携测试包的离线核对（#4769）—— 不联网、不启动进程、不改文件。
 *
 * 用法：node scripts/bundle/check-portable.mjs <包目录>
 *
 * 查七件事（每条都能打红）：
 *   1. 必需的 exe 都在（缺一个就是「整包」不成立）
 *   2. UC.exe 与 bin/console-*.exe 的架构都像 PE（不是空文件/文本）
 *   3. 全部文件里没有作者机器的绝对路径（换台机器就废）
 *   4. local/data 与 .uc-portable 标记都在（数据落在包内，不写 %LOCALAPPDATA%）
 *   5. 启动.cmd 里的端口与数据目录都指向包内相对路径
 *   6. 启动.cmd 设了隔离用的几个开关（禁用抖音、Dot 唤醒、本机代理例外）
 *   7. 如果声称带了内置 git/gh，就得真的有 git/cmd/git.exe 与 gh.exe
 */

import { readFileSync, readdirSync, statSync, existsSync } from 'node:fs';
import { join, resolve, extname, sep } from 'node:path';

const target = process.argv[2];
if (!target) {
  console.error('用法：node scripts/bundle/check-portable.mjs <包目录>');
  process.exit(2);
}
const root = resolve(target);
let failures = 0;
let notes = 0;
const problems = [];

function fail(m) {
  failures += 1;
  problems.push(m);
  console.log(`  FAIL ${m}`);
}
function note(m) {
  notes += 1;
  console.log(`  note ${m}`);
}
function ok(m) {
  console.log(`  ok   ${m}`);
}

console.log(`检查包：${root}`);
if (!existsSync(root)) {
  console.error('包目录不存在');
  process.exit(2);
}

// ── 1. 必需的 exe ──────────────────────────────────────────────────────────

console.log('== 组成');
const required = [
  'UC.exe',
  'bin/console-supervisor.exe',
  'bin/console-mcp.exe',
  'bin/console-office.exe',
  'bin/console-memory-v2-http.exe',
  'bin/console-memory-v2-onnx.exe',
  'bin/console-memory-v2-vector-index.exe',
  'bin/console-git.exe',
];
for (const rel of required) {
  const abs = join(root, rel.split('/').join(sep));
  if (!existsSync(abs)) fail(`缺 ${rel}`);
  else if (statSync(abs).size < 100 * 1024) fail(`${rel} 太小（${statSync(abs).size} 字节），不像真 exe`);
  else ok(`${rel}（${(statSync(abs).size / 1024 / 1024).toFixed(1)} MB）`);
}

// PE 头：两字节 MZ
for (const rel of required) {
  const abs = join(root, rel.split('/').join(sep));
  if (!existsSync(abs)) continue;
  const b = readFileSync(abs, { length: 2 });
  if (b[0] !== 0x4d || b[1] !== 0x5a) fail(`${rel} 不是 PE 可执行文件（没有 MZ 头）`);
}
if (!problems.some((p) => p.includes('MZ'))) ok('exe 们都有 PE 头');

if (!existsSync(join(root, 'bin', 'console-media.exe'))) {
  note('没有 bin/console-media.exe：媒体能力不可用（可选组件）');
} else {
  ok('bin/console-media.exe 在');
}
if (!existsSync(join(root, 'bin', 'uc-tsnet.exe'))) {
  note('没有 bin/uc-tsnet.exe：远程隧道能力不可用（可选组件）');
} else {
  ok('bin/uc-tsnet.exe 在');
}

// ── 2. 数据落在包内 ────────────────────────────────────────────────────────

console.log('== 数据目录');
for (const rel of ['local/data', 'local/models']) {
  const abs = join(root, rel.split('/').join(sep));
  if (!existsSync(abs)) fail(`缺目录 ${rel}`);
  else ok(`${rel} 在`);
}
if (!existsSync(join(root, '.uc-portable'))) fail('缺 .uc-portable 标记（没它桌面端会写 %LOCALAPPDATA%，就不算便携）');
else ok('.uc-portable 标记在');

// ── 3. 启动脚本 ────────────────────────────────────────────────────────────

console.log('== 启动.cmd');
const startPath = join(root, '启动.cmd');
if (!existsSync(startPath)) {
  fail('缺 启动.cmd');
} else {
  const text = readFileSync(startPath, 'latin1'); // cmd 是 ASCII/GBK，按字节看关键串即可
  const checks = [
    ['CONSOLE_PORT=', '显式设控制面端口'],
    ['OFFICE_PORT=', '显式设 office 端口'],
    ['UC_MEMORY_V2_PORT=', '显式设 memory 端口'],
    ['MEDIA_PORT=', '显式设 media 端口'],
    ['GIT_PORT=', '显式设 git 端口'],
    ['CONSOLE_ENABLE_DOUYIN=0', '禁用抖音（最小后端）'],
    ['OFFICE_DOT_WAKE_ENABLED=0', '禁用 Dot 唤醒'],
    ['NO_PROXY=127.0.0.1,localhost', '本机代理例外'],
    ['console-supervisor.exe', '拉起控制面'],
  ];
  for (const [needle, label] of checks) {
    if (!text.includes(needle)) fail(`启动.cmd 里没有「${label}」（${needle}）`);
    else ok(label);
  }

  // 数据目录要真的落在包内：把 %~dp0 / %UC_HOME% 展开后再比对
  const ucHome = /set\s+"UC_HOME=%~dp0"/i.test(text) ? root + sep : '';
  const expand = (v) =>
    v
      .replace(/%~dp0/gi, root + sep)
      .replace(/%UC_HOME%/gi, ucHome)
      .replace(/[\\/]+$/, '');
  for (const [key, want] of [
    ['CONSOLE_DATA_ROOT', join(root, 'local', 'data')],
    ['CONSOLE_MODELS_ROOT', join(root, 'local', 'models')],
  ]) {
    const m = text.match(new RegExp(`set\\s+"${key}=([^"]+)"`, 'i'));
    if (!m) {
      fail(`启动.cmd 里没有设 ${key}`);
      continue;
    }
    const raw = m[1];
    if (!/%~dp0|%UC_HOME%/i.test(raw)) {
      fail(`${key} 不是包内相对路径（写的是 ${raw}）`);
      continue;
    }
    const resolved = expand(raw).toLowerCase();
    if (resolved !== want.toLowerCase()) fail(`${key} 展开后是 ${resolved}，期望 ${want}`);
    else ok(`${key} 落在包内`);
  }

  if (/[A-Za-z]:\\(Users|DSH-data|unified-console)/i.test(text)) fail('启动.cmd 里出现了作者机器绝对路径');
  if (!/GH_CONFIG_DIR=%UC_HOME%/i.test(text)) fail('启动.cmd 没把 gh 配置目录指到包内（验收会借作者机器的登录态）');
  else ok('gh 配置目录在包内');
  if (!/GH_TOKEN=/i.test(text)) fail('启动.cmd 没清掉可能继承的 GH_TOKEN');
  else ok('清掉了继承的 gh 令牌');
}

// ── 3b. 打开界面.cmd：端口 + 包内 WebView2 数据目录 ────────────────────────

console.log('== 打开界面.cmd');
const openPath = join(root, '打开界面.cmd');
if (!existsSync(openPath)) {
  fail('缺 打开界面.cmd（双击 UC.exe 会连默认 19395，并跟别的 UC 抢 WebView2 数据目录）');
} else {
  const t = readFileSync(openPath, 'latin1');
  for (const key of ['CONSOLE_PORT=', 'OFFICE_PORT=', 'UC_MEMORY_V2_PORT=', 'MEDIA_PORT=', 'GIT_PORT=']) {
    if (!t.includes(key)) fail(`打开界面.cmd 没设 ${key.replace('=', '')}（桌面壳也是按这组端口找服务的）`);
  }
  if (t.includes('CONSOLE_PORT=')) ok('打开界面.cmd 设了整套服务端口');
  if (!/WEBVIEW2_USER_DATA_FOLDER=%UC_HOME%/i.test(t)) fail('打开界面.cmd 没把 WebView2 数据目录指到包内');
  else ok('WebView2 数据目录在包内');
  if (!t.includes('UC.exe')) fail('打开界面.cmd 没启动 UC.exe');
  else ok('会启动 UC.exe');
}

// ── 4. 一份文件里都不许有作者机器路径 ──────────────────────────────────────

console.log('== 绝对路径扫描（文本类文件）');
const textExt = new Set(['.cmd', '.bat', '.txt', '.json', '.md', '.ps1', '.mjs', '.yml', '.yaml', '.toml']);
const bad = [];
(function walk(dir) {
  for (const e of readdirSync(dir, { withFileTypes: true })) {
    const p = join(dir, e.name);
    if (e.isDirectory()) {
      if (p.includes(`${sep}local${sep}data`) || p.includes(`${sep}local${sep}models`)) continue;
      walk(p);
      continue;
    }
    if (!textExt.has(extname(e.name).toLowerCase())) continue;
    const text = readFileSync(p, 'latin1');
    if (/[A-Za-z]:\\+(Users|DSH-data|unified-console)/i.test(text)) bad.push(p.slice(root.length + 1));
  }
})(root);
if (bad.length > 0) fail(`这些文件里有作者机器路径：${bad.join(', ')}`);
else ok('没有作者机器路径');

// ── 5. 内置 git/gh（可选） ─────────────────────────────────────────────────

console.log('== 内置 git/gh');
const ucbin = join(root, 'bin', 'ucbin');
if (!existsSync(ucbin)) {
  note('没有 bin/ucbin：这次验收会用到系统 PATH 的 git，干净机结论不成立（要记「待验」）');
} else {
  if (!existsSync(join(ucbin, 'git', 'cmd', 'git.exe'))) fail('缺 bin/ucbin/git/cmd/git.exe');
  else ok('内置 git 在');
  if (!existsSync(join(ucbin, 'gh.exe'))) fail('缺 bin/ucbin/gh.exe');
  else ok('内置 gh 在');
}

// ── 汇总 ──────────────────────────────────────────────────────────────────

console.log('');
if (failures > 0) {
  console.log(`结果：${failures} 条不过，${notes} 条提示`);
  throw new Error(`check-portable 有 ${failures} 条不过`);
}
console.log(`结果：0 条不过，${notes} 条提示`);
