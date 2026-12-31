import { useEffect, useRef, useState } from 'react';
import { LogOut, Minus, PanelTopOpen } from 'lucide-react';
import { applyThemeToDom, loadSavedTheme } from '../styles/theme';
import { getTauriInvoke } from '../utils/tauriGlobal';

/**
 * 托盘右键菜单 —— **独立小窗口**里渲染的内容。
 *
 * 为什么不画在主窗口里（第一版的做法，实测不行）：
 *   ① 右键会先 show 主窗口，整个 UC 界面被拽出来；
 *   ② Windows 的托盘弹出层（点 ^ 展开那块）是系统置顶窗口，
 *      画在主窗口 DOM 里的菜单必然被它盖住，只露一条边。
 * ⇒ Rust 侧改用独立无边框置顶窗口承载这个页面，尺寸 `TRAY_MENU_W/H` 两侧对齐。
 *
 * 样式沿用主窗口那套：`glass-island-strong` + 语义变量，和右键菜单/浮岛一致。
 */

function invokeTauri(cmd: string, args?: Record<string, unknown>) {
  try {
    const invoke = getTauriInvoke();
    if (!invoke) return Promise.resolve(undefined);
    return Promise.resolve(invoke(cmd, args)).catch(() => undefined);
  } catch {
    return Promise.resolve(undefined);
  }
}

function hideMenuWindow() {
  return invokeTauri('win_hide_tray_menu');
}

export function TrayMenuSurface() {
  const menuRef = useRef<HTMLDivElement | null>(null);
  const [quitting, setQuitting] = useState(false);

  // ⚠️ 不能用 `blur` 来自动收起菜单。
  //    实测：窗口 `show()` 后焦点还没落稳（或被托盘弹层抢走）就会立刻触发 blur，
  //    表现是"菜单一闪而过" —— 这正是老大看到的现象。
  //    ⇒ 改为：只认 Esc；点菜单外面由 Rust 侧在窗口失焦时**延迟**判断（见 lib.rs）。
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (e.key === 'Escape') {
        void hideMenuWindow();
        return;
      }
      if (e.key === 'ArrowDown' || e.key === 'ArrowUp' || e.key === 'Home' || e.key === 'End') {
        const items = Array.from(
          menuRef.current?.querySelectorAll<HTMLButtonElement>('button[role="menuitem"]:not(:disabled)') ?? [],
        );
        if (items.length === 0) return;
        e.preventDefault();
        const cur = items.indexOf(document.activeElement as HTMLButtonElement);
        let next = 0;
        if (e.key === 'ArrowDown') next = cur < 0 ? 0 : (cur + 1) % items.length;
        else if (e.key === 'ArrowUp') next = cur < 0 ? items.length - 1 : (cur - 1 + items.length) % items.length;
        else if (e.key === 'End') next = items.length - 1;
        items[next]?.focus();
      }
    };
    const onStorage = () => applyThemeToDom(loadSavedTheme());
    window.addEventListener('keydown', onKey);
    window.addEventListener('storage', onStorage);
    return () => {
      window.removeEventListener('keydown', onKey);
      window.removeEventListener('storage', onStorage);
    };
  }, []);

  const itemStyle: React.CSSProperties = {
    display: 'flex',
    alignItems: 'center',
    gap: 8,
    width: '100%',
    padding: '8px 11px',
    borderRadius: 'var(--radius-sm)',
    fontSize: 12.5,
    color: 'var(--text-primary)',
    cursor: 'pointer',
    border: 'none',
    textAlign: 'left',
  };

  return (
    <div
      ref={menuRef}
      role="menu"
      aria-label="UC 托盘菜单"
      className="glass-island-strong uc-menu-pop"
      style={{
        // 窗口本身是透明的，菜单铺满整个窗口，圆角由这里控制。
        position: 'fixed',
        inset: 4,
        padding: 5,
        borderRadius: 'var(--radius-control)',
        display: 'flex',
        flexDirection: 'column',
        gap: 2,
        overflow: 'hidden',
      }}
    >
      <button
        type="button"
        role="menuitem"
        className="uc-menu-item"
        style={itemStyle}
        onClick={async () => {
          await invokeTauri('win_show');
          await hideMenuWindow();
        }}
      >
        <PanelTopOpen size={13} />
        显示窗口
      </button>

      <button
        type="button"
        role="menuitem"
        className="uc-menu-item"
        style={itemStyle}
        onClick={async () => {
          await invokeTauri('win_minimize_main');
          await hideMenuWindow();
        }}
      >
        <Minus size={13} />
        最小化
      </button>

      <div className="hairline" style={{ margin: '2px 0' }} />

      <button
        type="button"
        role="menuitem"
        className="uc-menu-item"
        disabled={quitting}
        style={{ ...itemStyle, opacity: quitting ? 0.55 : 1, cursor: quitting ? 'default' : 'pointer' }}
        onClick={async () => {
          if (quitting) return;
          setQuitting(true);
          try {
            await invokeTauri('win_quit');
          } finally {
            setQuitting(false);
          }
        }}
      >
        <LogOut size={13} />
        {quitting ? '正在退出…' : '退出 UC'}
      </button>
    </div>
  );
}
