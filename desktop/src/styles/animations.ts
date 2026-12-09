/**
 * 界面动效开关（软件内部行为）。
 *
 * ⚠️ 2026-12-09 老大明确要求：**做成软件自己的开关，不要去读注册表 / 系统偏好**。
 *
 * 为什么不用系统的 `prefers-reduced-motion`：
 * - 那个偏好因机器而异（有的 Windows 默认就开着），跟着它走会让同一份代码
 *   在不同电脑上表现不一致 —— 老大反馈过「在别人电脑上是不是同样表现」的顾虑。
 * - 用户没法在软件里改它，只能去系统设置里翻。
 *
 * 所以这里自己存一份：默认开启，跨机器一致，用户在设置页可控。
 * 存 localStorage 而不是后端配置：这是纯前端表现偏好，不该污染实例配置。
 *
 * ⚠️ localStorage 可能不可用（隐私模式、沙箱），所以读写都包 try/catch，
 * 失败时退回「默认开启」，不阻断渲染。
 */

const STORAGE_KEY = 'uc-desktop-animations';

/** 读动效开关。默认 true（开启）。 */
export function loadAnimationsEnabled(): boolean {
  try {
    const raw = window.localStorage.getItem(STORAGE_KEY);
    // 只有明确存了 '0' 才算关闭；其他情况（含没存过）都默认开启
    return raw !== '0';
  } catch {
    return true;
  }
}

/** 写动效开关。存不了就只在本次会话内生效，不报错打断用户。 */
export function saveAnimationsEnabled(enabled: boolean): void {
  try {
    window.localStorage.setItem(STORAGE_KEY, enabled ? '1' : '0');
  } catch {
    // ignore storage errors
  }
}
