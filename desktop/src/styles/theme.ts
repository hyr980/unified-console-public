export type ThemePreference = 'dark' | 'light' | 'system';

const THEME_STORAGE_KEY = 'uc-desktop-theme';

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

export function applyThemeToDom(pref: ThemePreference): 'dark' | 'light' {
  const resolved = resolveTheme(pref);
  if (resolved === 'light') {
    document.documentElement.dataset.theme = 'light';
  } else {
    delete document.documentElement.dataset.theme;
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
    const invoke = (window as any).__TAURI__?.core?.invoke;
    if (typeof invoke === 'function') {
      // 不 await：换图标失败不该影响主题应用本身
      invoke('win_set_tray_theme', { theme }).catch?.(() => {});
    }
  } catch {
    // ignore
  }
}

export function saveAndApplyTheme(pref: ThemePreference): 'dark' | 'light' {
  try {
    window.localStorage.setItem(THEME_STORAGE_KEY, pref);
  } catch {
    // ignore storage errors
  }
  return applyThemeToDom(pref);
}
