import { StrictMode } from 'react';
import { createRoot } from 'react-dom/client';
import './styles/tokens.css';
import './styles/global.css';
import { applyThemeToDom, loadSavedTheme } from './styles/theme';
import { App } from './App';
import { TrayMenuSurface } from './components/TrayMenuSurface';

// Text controls can match :focus-visible even after a pointer click.
const setPointerFocus = () => document.documentElement.setAttribute('data-pointer-focus', '');
const setKeyboardFocus = (event: KeyboardEvent) => {
  if (event.key === 'Tab' || event.key.startsWith('Arrow') || ['Home', 'End', 'Escape', 'Enter', 'PageUp', 'PageDown'].includes(event.key) || event.altKey || event.ctrlKey || event.metaKey) {
    document.documentElement.removeAttribute('data-pointer-focus');
  }
};
window.addEventListener('pointerdown', setPointerFocus, true);
window.addEventListener('keydown', setKeyboardFocus, true);

applyThemeToDom(loadSavedTheme());

// 托盘菜单是一个**独立的小窗口**（`?view=tray-menu`），只画菜单本体。
// 这样它既不抢主窗口的焦点、也不会被 Windows 的托盘弹出层盖住，
// 尺寸由 Rust 侧 `TRAY_MENU_W/H` 控制，两边要一起改。
const isTrayMenu = new URLSearchParams(window.location.search).get('view') === 'tray-menu';
if (isTrayMenu) {
  document.documentElement.dataset.view = 'tray-menu';
}

createRoot(document.getElementById('root')!).render(
  <StrictMode>{isTrayMenu ? <TrayMenuSurface /> : <App />}</StrictMode>,
);
