import { useEffect } from 'react';
import { LogOut, Minus, PanelTopOpen } from 'lucide-react';
import { applyThemeToDom, loadSavedTheme } from '../styles/theme';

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
    const invoke = (window as any).__TAURI__?.core?.invoke;
    return Promise.resolve(invoke?.(cmd, args)).catch?.(() => undefined) ?? Promise.resolve(undefined);
  } catch {
    return Promise.resolve(undefined);
  }
}

function hideMenuWindow() {
  return invokeTauri('win_hide_tray_menu');
}

export function TrayMenuSurface() {
  // ⚠️ 不能用 `blur` 来自动收起菜单。
  //    实测：窗口 `show()` 后焦点还没落稳（或被托盘弹层抢走）就会立刻触发 blur，
  //    表现是"菜单一闪而过" —— 这正是老大看到的现象。
  //    ⇒ 改为：只认 Esc；点菜单外面由 Rust 侧在窗口失焦时**延迟**判断（见 lib.rs）。
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (e.key === 'Escape') void hideMenuWindow();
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
    background: 'transparent',
    border: 'none',
    textAlign: 'left',
  };

  const hoverOn = (e: React.MouseEvent<HTMLButtonElement>) => {
    e.currentTarget.style.background = 'var(--bg-hover)';
  };
  const hoverOff = (e: React.MouseEvent<HTMLButtonElement>) => {
    e.currentTarget.style.background = 'transparent';
  };

  return (
    <div
      className="glass-island-strong"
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
        style={itemStyle}
        onMouseEnter={hoverOn}
        onMouseLeave={hoverOff}
        onClick={async () => {
          await invokeTauri('win_show');
          await hideMenuWindow();
        }}
      >
        <PanelTopOpen size={13} />
        显示窗口
      </button>

      <button
        style={itemStyle}
        onMouseEnter={hoverOn}
        onMouseLeave={hoverOff}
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
        style={itemStyle}
        onMouseEnter={hoverOn}
        onMouseLeave={hoverOff}
        onClick={async () => {
          await invokeTauri('win_quit');
        }}
      >
        <LogOut size={13} />
        退出 UC
      </button>
    </div>
  );
}
