'use strict';

/**
 * 称呼 —— 界面上"对面那个人"怎么叫的唯一正本
 *
 * 为什么有这个文件：
 *   4.0 开源发布前做过一次脱敏，把源码里的「老大」统一替换成「用户」。
 *   但「用户」是发布用的通用称呼，本机自用时想叫什么都行，不该是编译期写死的常量。
 *   所以把称呼挪成运行数据：<数据>\address.json，默认「用户」，改文件即可改称呼。
 *
 * 分工（跨块约定接口，别改名）：
 *   label()                → 当前称呼（字符串，必有值）
 *   config()               → { term, source, path }（source: file | default | env）
 *   setTerm(term)          → 写盘并热更新；传空串/非字符串 ⇒ 报错并保持原值
 *   template(str)          → 把 `{user}` 占位换成当前称呼（文案里用这个，别自己拼）
 *   reload()               → 丢弃缓存，重读文件（外部改完文件不用重启进程）
 *
 * 用法约定：
 *   - 运行时要显示称呼，一律 `t('...')` 或 `` `${A.label()}...` ``，**不要再写死「用户」**；
 *   - 源码注释里的历史记录（如 `2026-10-04 用户：「...」`）是日志，不是文案，**保持原样别改**；
 *   - 普通名词（「用户搜索」「V3 用户」「用户目录」）不是称呼，**也不要改**。
 *
 * 存在哪：默认 <数据目录>\address.json，可用 OFFICE_ADDRESS_CONFIG 覆盖。
 *   { "term": "老大" }
 * 读不到/坏档/空值 ⇒ 回落到默认「用户」，不抛错（称呼坏掉不该让整个办公室起不来）。
 *
 * 约束：零第三方依赖；不改 M1~M8 的代码与接口。
 */

const fs = require('fs');
const path = require('path');

const DEFAULT_TERM = '用户';
// 称呼是给人看的短词，限死长度，防止配置里塞一整句话把界面撑坏
const MAX_TERM_LEN = 16;

let cache = null; // { term, source, path, mtimeMs }

function configPath() {
  // ⚠️ 顺序必须与 shared/address.mjs 一致，否则「后端写一处、别的进程读另一处」：
  //    1. OFFICE_ADDRESS_CONFIG —— 显式覆盖（测试/特殊部署）
  //    2. CONSOLE_DATA_ROOT\office\address.json —— 唯一正本位置，四个后端进程都推得到
  //    3. OFFICE_DATA_DIR\address.json —— office 进程自己的等价路径
  //    4. <仓库>\运行\数据\address.json —— 老布局兜底
  if (process.env.OFFICE_ADDRESS_CONFIG) return path.resolve(process.env.OFFICE_ADDRESS_CONFIG);
  const repoRoot = path.join(__dirname, '..', '..');
  if (process.env.CONSOLE_DATA_ROOT) {
    return path.join(path.resolve(process.env.CONSOLE_DATA_ROOT), 'office', 'address.json');
  }
  if (process.env.OFFICE_DATA_DIR) {
    return path.join(path.resolve(process.env.OFFICE_DATA_DIR), 'address.json');
  }
  // ⚠️ 2026-12-05 实撞：原来这里直接落到 运行\数据\，而 4.0 的生产数据在 data\office\。
  //    没设环境变量时（比如手工 require 一下模块自测）就会读到别处、静默回默认「用户」。
  //    现在按"谁存在用谁"兜底：4.0 的 data\office 优先，老布局 运行\数据 还在的机器也认。
  const modern = path.join(repoRoot, 'data', 'office', 'address.json');
  if (fs.existsSync(modern)) return modern;
  return path.join(repoRoot, '运行', '数据', 'address.json');
}

/** 去掉首尾空白；换成一句话/超长的直接判无效 */
function normalize(term) {
  if (typeof term !== 'string') return '';
  const t = term.trim();
  if (!t) return '';
  if (t.length > MAX_TERM_LEN) return '';
  // 换行/制表会把一行文案撑成两行，界面会乱
  if (/[\r\n\t]/.test(t)) return '';
  return t;
}

function readFileConfig(file) {
  try {
    if (!fs.existsSync(file)) return null;
    const raw = fs.readFileSync(file, 'utf8');
    if (!raw.trim()) return null;
    const obj = JSON.parse(raw);
    const term = normalize(obj && obj.term);
    if (!term) return null;
    return { term, mtimeMs: fs.statSync(file).mtimeMs };
  } catch (_) {
    // 坏档按"没有"处理 —— 称呼不该因为一个写错的文件把办公室拖垮
    return null;
  }
}

/** 进程内的环境变量优先于文件？不。文件是正本，环境变量只作一次性覆盖（测试用） */
function envTerm() {
  return normalize(process.env.OFFICE_ADDRESS_TERM || '');
}

function ensureCache() {
  const file = configPath();
  const env = envTerm();
  if (env) {
    cache = { term: env, source: 'env', path: file, mtimeMs: 0 };
    return cache;
  }
  const fromFile = readFileConfig(file);
  if (fromFile) {
    cache = { term: fromFile.term, source: 'file', path: file, mtimeMs: fromFile.mtimeMs };
    return cache;
  }
  cache = { term: DEFAULT_TERM, source: 'default', path: file, mtimeMs: 0 };
  return cache;
}

function label() {
  // 每次都 cheap 地比一下 mtime：外部改了文件，下一次取称呼就是新的，不用重启
  const file = configPath();
  if (!cache || cache.path !== file) {
    ensureCache();
  } else if (cache.source === 'file') {
    try {
      const m = fs.statSync(file).mtimeMs;
      if (m !== cache.mtimeMs) ensureCache();
    } catch (_) {
      // 文件被删了 ⇒ 回落到默认
      ensureCache();
    }
  } else if (cache.source === 'default') {
    // 之前没有文件，现在可能有了
    if (fs.existsSync(file)) ensureCache();
  }
  return cache.term;
}

function config() {
  label(); // 顺带刷新
  return { term: cache.term, source: cache.source, path: cache.path };
}

function setTerm(term) {
  const t = normalize(term);
  if (!t) {
    const err = new Error(`称呼无效：${JSON.stringify(term)}（要求 1~${MAX_TERM_LEN} 个字符、不含换行）`);
    err.code = 'invalid-term';
    throw err;
  }
  const file = configPath();
  fs.mkdirSync(path.dirname(file), { recursive: true });
  const tmp = `${file}.tmp-${process.pid}-${Date.now()}`;
  fs.writeFileSync(tmp, JSON.stringify({ term: t }, null, 2), 'utf8');
  fs.renameSync(tmp, file); // 原子替换：写一半断电不会留下半个 JSON
  cache = null;
  ensureCache();
  return config();
}

function reload() {
  cache = null;
  return config();
}

/** 文案里用 {user} 占位；不用占位的老代码直接拼 label() 也认 */
function template(str) {
  if (typeof str !== 'string') return str;
  return str.replace(/\{user\}/g, label());
}

module.exports = {
  DEFAULT_TERM,
  MAX_TERM_LEN,
  label,
  config,
  setTerm,
  reload,
  template,
  // 给测试用：不改文件、只在本进程内临时换一个称呼
  _setForTest(term) {
    const t = normalize(term) || DEFAULT_TERM;
    cache = { term: t, source: 'env', path: configPath(), mtimeMs: 0 };
    return t;
  },
};
