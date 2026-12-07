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
  return resolved;
}

export function saveAndApplyTheme(pref: ThemePreference): 'dark' | 'light' {
  try {
    window.localStorage.setItem(THEME_STORAGE_KEY, pref);
  } catch {
    // ignore storage errors
  }
  return applyThemeToDom(pref);
}
