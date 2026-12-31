import { notifyThemeTransition } from './themeMix';
import { getTauriInvoke } from '../utils/tauriGlobal';

export type ThemePreference = 'dark' | 'light' | 'system';

const THEME_STORAGE_KEY = 'uc-desktop-theme';
/** 主题过渡时长（毫秒），跟 global.css 里 .theme-switching 的 0.42s 对齐 */
const THEME_TRANSITION_MS = 440;

export function loadSavedTheme(): ThemePreference {
  try {
    const raw = window.localStorage.getItem(THEME_STORAGE_KEY);
    if (raw === 'light' || raw === 'dark' || raw === 'system') {
      return raw;
    }
  } catch {
    // ignore storage errors
  }
  return 'dark';
}

export function resolveTheme(pref: ThemePreference): 'dark' | 'light' {
  if (pref === 'light') return 'light';
  if (pref === 'system') {
    try {
      if (window.matchMedia?.('(prefers-color-scheme: light)').matches) {
        return 'light';
      }
    } catch {
      // ignore matchMedia errors
    }
  }
  return 'dark';
}

/**
 * 给 <html> 临时挂上「允许主题过渡」的类名，播完立刻移除。
 *
 * ⚠️ 2026-12-09：必须只在用户主动切换时挂，不能常驻。
 * 常驻 transition 会让首屏加载、路由切换时所有元素都播一遍淡入，
 * 还会拖慢 hover 反馈。类名一移除就回到零过渡。
 */
let themeSwitchTimer: number | null = null;

function beginThemeTransition(from: 'dark' | 'light', to: 'dark' | 'light') {
  const root = document.documentElement;
  if (themeSwitchTimer !== null) window.clearTimeout(themeSwitchTimer);
  root.classList.add('theme-switching');
  // 通知 canvas / WebGL 那套：方向和起点（它们读不到 CSS 插值中间态，只能按时间推算）
  notifyThemeTransition(from, to);
  themeSwitchTimer = window.setTimeout(() => {
    root.classList.remove('theme-switching');
    themeSwitchTimer = null;
  }, THEME_TRANSITION_MS);
}

export function applyThemeToDom(pref: ThemePreference, animate = false): 'dark' | 'light' {
  const resolved = resolveTheme(pref);
  const root = document.documentElement;
  const current = root.dataset.theme === 'light' ? 'light' : 'dark';
  // 只有真的换了才播过渡：同一个主题重复应用不该闪一下
  if (animate && current !== resolved) beginThemeTransition(current, resolved);
  if (resolved === 'light') {
    root.dataset.theme = 'light';
  } else {
    delete root.dataset.theme;
  }
  syncTrayIcon(resolved);
  return resolved;
}

/**
 * 托盘图标跟着主题走。
 *
 * 原 `icon.ico` 是白色 UC，深色托盘栏上很清楚；切浅色后托盘栏变浅，白字就看不见了。
 * Rust 侧为此备了一份 `icon-light.ico`（深墨 UC），这里在每次主题落地后通知它换图。
 *
 * 拿不到 Tauri 运行时（浏览器里跑前端、或单测）就静默跳过，不抛错。
 */
function syncTrayIcon(theme: 'dark' | 'light') {
  try {
    const invoke = getTauriInvoke();
    if (invoke) {
      // 不 await：换图标失败不该影响主题应用本身
      invoke('win_set_tray_theme', { theme }).catch(() => {});
    }
  } catch {
    // ignore
  }
}

export function saveAndApplyTheme(pref: ThemePreference, animate = false): 'dark' | 'light' {
  try {
    window.localStorage.setItem(THEME_STORAGE_KEY, pref);
  } catch {
    // ignore storage errors
  }
  return applyThemeToDom(pref, animate);
}
