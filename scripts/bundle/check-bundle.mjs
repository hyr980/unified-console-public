#!/usr/bin/env node
/**
 * 内置 Git/gh 的离线核对（#4768③）—— 不联网、不下载、不改任何文件。
 *
 * 用法：
 *   node scripts/bundle/check-bundle.mjs            # 现状体检（未固定/未打包只是提示）
 *   node scripts/bundle/check-bundle.mjs --strict   # 出包前卡口：未固定或校验不过就非 0 退出
 *
 * 查四件事：
 *   1. pins.json 是否已固定（版本 / 官方 URL / SHA256 都齐全）
 *   2. 暂存目录里的文件是否和 manifest.json 记的哈希一一对上（多了少了都算）
 *   3. 打包相关文件里有没有**作者机器的绝对路径**（换台机器就废）
 *   4. .gitignore 是否排掉了暂存目录（100MB+ 二进制不能进提交）
 */

import { createHash } from 'node:crypto';
import { readFileSync, readdirSync, statSync, existsSync } from 'node:fs';
import { join, relative, resolve, sep } from 'node:path';

const strict = process.argv.includes('--strict');
const root = resolve(new URL('../..', import.meta.url).pathname.replace(/^\/([A-Za-z]:)/, '$1'));

let failures = 0;
let notes = 0;
const problems = [];

function fail(msg) {
  failures += 1;
  problems.push(msg);
  console.log(`  FAIL ${msg}`);
}
function note(msg) {
  notes += 1;
  console.log(`  note ${msg}`);
}
function ok(msg) {
  console.log(`  ok   ${msg}`);
}

// ── 1. pins ────────────────────────────────────────────────────────────────

const pinsPath = join(root, 'scripts', 'bundle', 'git-gh-pins.json');
let pins = null;
console.log('== pins.json');
if (!existsSync(pinsPath)) {
  fail('找不到 scripts/bundle/git-gh-pins.json');
} else {
  pins = JSON.parse(readFileSync(pinsPath, 'utf8'));
  for (const key of ['gitForWindows', 'githubCli']) {
    const p = pins[key];
    const missing = ['version', 'asset', 'url', 'sha256'].filter((f) => !p || !p[f]);
    if (missing.length > 0) {
      const msg = `${key} 未固定：缺 ${missing.join(', ')}`;
      if (strict) fail(msg);
      else note(`${msg}（出包脚本会自己拒绝，这里只提示）`);
    } else {
      if (!/^https:\/\/github\.com\//.test(p.url)) fail(`${key}.url 不是官方 GitHub releases 地址：${p.url}`);
      if (!/^[0-9a-f]{64}$/.test(String(p.sha256).toLowerCase())) fail(`${key}.sha256 不是 64 位十六进制`);
      ok(`${key} ${p.version} · ${p.asset}`);
    }
  }
}

// ── 2. 暂存目录 vs manifest ────────────────────────────────────────────────

const stage = join(root, 'desktop', 'src-tauri', 'bin');
const manifestPath = join(stage, 'manifest.json');
console.log('== 暂存目录 desktop/src-tauri/bin');
if (!existsSync(manifestPath)) {
  const msg = '没有 manifest.json（还没打过包）';
  if (strict) fail(msg);
  else note(`${msg}，跳过哈希核对`);
} else {
  const manifest = JSON.parse(readFileSync(manifestPath, 'utf8'));
  if (pins) {
    for (const key of ['gitForWindows', 'githubCli']) {
      const a = manifest[key]?.sha256;
      const b = pins[key]?.sha256;
      if (a && b && a !== b) fail(`${key} 的 manifest 哈希与 pins 不一致（混用了不同版本）`);
    }
  }
  const recorded = new Map((manifest.files ?? []).map((f) => [f.path, f.sha256]));
  for (const [rel, want] of recorded) {
    const abs = join(stage, rel.split('/').join(sep));
    if (!existsSync(abs)) {
      fail(`manifest 里记着但文件没了：${rel}`);
      continue;
    }
    const got = createHash('sha256').update(readFileSync(abs)).digest('hex');
    if (got !== want) fail(`哈希不符：${rel}`);
  }
  // 反向：文件多了（换了版本没重出 manifest）
  const actual = [];
  (function walk(dir) {
    for (const e of readdirSync(dir, { withFileTypes: true })) {
      const p = join(dir, e.name);
      if (e.isDirectory()) walk(p);
      else actual.push(relative(stage, p).split(sep).join('/'));
    }
  })(stage);
  // 这份 manifest 只校验第三方 Git/gh；本项目的默认后端与 uc-tsnet 守护进程由安装打包脚本从当前源码编出（不含 console-douyin）。
  const backends = new Set([
    ...['supervisor', 'mcp', 'office', 'memory', 'git', 'bili'].map((name) => 'console-' + name + '.exe'),
    'uc-tsnet.exe',
  ]);
  const extra = actual.filter((p) => p !== 'manifest.json' && !recorded.has(p) && !backends.has(p));
  if (extra.length > 0) fail(`暂存目录里有 manifest 没记的文件：${extra.slice(0, 5).join(', ')}${extra.length > 5 ? ' …' : ''}`);
  ok(`manifest 记了 ${recorded.size} 个文件，逐个核对完毕`);
  if (actual.includes('uc-tsnet.exe')) ok('uc-tsnet.exe 已在暂存目录里');
  else note('暂存目录里没有 uc-tsnet.exe（隧道守护进程未暂存）');

  const hasGit = actual.some((p) => p === 'git/cmd/git.exe');
  const hasGh = actual.some((p) => p === 'gh.exe');
  if (!hasGit) fail('缺 git/cmd/git.exe（Git for Windows 必须整包解压，不能只放一个 git.exe）');
  if (!hasGh) fail('缺 gh.exe');
  if (hasGit && hasGh) ok('git 与 gh 都在暂存目录里');

  // 许可证文本
  const licDir = join(root, 'third-party-licenses');
  const licFiles = existsSync(licDir) ? readdirSync(licDir) : [];
  if (!licFiles.some((f) => f.startsWith('git-for-windows-'))) fail('third-party-licenses/ 里没有 git-for-windows-<版本>.txt');
  if (!licFiles.some((f) => f.startsWith('github-cli-'))) fail('third-party-licenses/ 里没有 github-cli-<版本>.txt');
}

// ── 3. 不许出现作者机器路径 ────────────────────────────────────────────────

console.log('== 打包相关文件里不许有作者机器的绝对路径');
const scanFiles = [
  'scripts/bundle/git-gh-pins.json',
  'scripts/bundle/bundle-git-gh.ps1',
  'scripts/bundle/check-bundle.mjs',
  'docs/内置Git与gh.md',
  'desktop/src-tauri/tauri.conf.json',
  '.gitignore',
];
const authorPaths = [/[A-Za-z]:\\\\?DSH-data/i, /C:\\\\?Users\\\\?/i, /D:\\\\?unified-console/i];
for (const rel of scanFiles) {
  const abs = join(root, rel.split('/').join(sep));
  if (!existsSync(abs)) {
    note(`跳过不存在的 ${rel}`);
    continue;
  }
  const text = readFileSync(abs, 'utf8');
  const hit = authorPaths.find((re) => re.test(text));
  if (hit) fail(`${rel} 里出现了作者机器路径（${hit}），换台机器就废`);
  else ok(`${rel} 干净`);
}

// ── 4. .gitignore 排掉暂存目录 ─────────────────────────────────────────────

console.log('== .gitignore');
const gi = existsSync(join(root, '.gitignore')) ? readFileSync(join(root, '.gitignore'), 'utf8') : '';
const ignoresStage = /desktop\/src-tauri\/bin/.test(gi);
if (!ignoresStage) fail('.gitignore 没排掉 desktop/src-tauri/bin（二进制不能进提交）');
else ok('desktop/src-tauri/bin 已忽略');

// ── 汇总 ──────────────────────────────────────────────────────────────────

console.log('');
if (failures > 0) {
  console.log(`结果：${failures} 条不过，${notes} 条提示`);
  throw new Error(`check-bundle 有 ${failures} 条不过`);
}
console.log(`结果：0 条不过，${notes} 条提示（${strict ? 'strict' : '普通'}模式）`);
