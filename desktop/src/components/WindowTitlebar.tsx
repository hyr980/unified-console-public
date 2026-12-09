import { Minus, Moon, Square, Sun, X } from 'lucide-react';

function invokeWindow(cmd: string) {
  const tauri = (
    window as unknown as {
      __TAURI__?: { core?: { invoke: (c: string) => Promise<void> } };
    }
  ).__TAURI__;
  tauri?.core?.invoke(cmd).catch(() => {});
}

interface WindowTitlebarProps {
  resolvedTheme?: 'dark' | 'light';
  onToggleTheme?: () => void;
}

export function WindowTitlebar({ resolvedTheme = 'dark', onToggleTheme }: WindowTitlebarProps) {
  return (
    <>
      {/* Invisible Top Drag Strip — hold empty top edge to drag, double-click to maximize */}
      <div
        onMouseDown={(e) => {
          if (e.button === 0) invokeWindow('win_start_drag');
        }}
        onDoubleClick={() => invokeWindow('win_toggle_maximize')}
        style={{
          position: 'fixed',
          top: 0,
          left: 0,
          right: 156,
          height: 22,
          zIndex: 'var(--z-chrome)',
          WebkitAppRegion: 'drag',
        } as React.CSSProperties}
      />

      {/* Ultra-minimal Frameless Window Controls (top-right) */}
      <div
        style={{
          position: 'fixed',
          top: 10,
          right: 16,
          zIndex: 'var(--z-chrome-controls)',
          display: 'inline-flex',
          alignItems: 'center',
          gap: 2,
          padding: '2px 4px',
          borderRadius: 'var(--radius-pill)',
          background: 'var(--titlebar-bg)',
          backdropFilter: 'blur(16px)',
          border: '1px solid var(--titlebar-border)',
        }}
      >
        {onToggleTheme && (
          <>
            <button
              className="icon-btn"
              style={{ width: 24, height: 24, borderRadius: 'var(--radius-pill)' }}
              title={resolvedTheme === 'light' ? '切换深色主题' : '切换浅色主题'}
              onClick={onToggleTheme}
            >
              {resolvedTheme === 'light' ? <Moon size={12} /> : <Sun size={12} />}
            </button>
            <div style={{ width: 1, height: 12, background: 'var(--hairline)', margin: '0 2px' }} />
          </>
        )}
        <button
          className="icon-btn"
          style={{ width: 24, height: 24, borderRadius: 'var(--radius-pill)' }}
          title="最小化"
          onClick={() => invokeWindow('win_minimize')}
        >
          <Minus size={12} />
        </button>
        <button
          className="icon-btn"
          style={{ width: 24, height: 24, borderRadius: 'var(--radius-pill)' }}
          title="最大化 / 还原"
          onClick={() => invokeWindow('win_toggle_maximize')}
        >
          <Square size={10} />
        </button>
        <button
          className="icon-btn"
          style={{ width: 24, height: 24, borderRadius: 'var(--radius-pill)' }}
          title="关闭"
          onMouseEnter={(e) => {
            e.currentTarget.style.background = 'rgba(248, 113, 113, 0.22)';
            e.currentTarget.style.color = '#F87171';
          }}
          onMouseLeave={(e) => {
            e.currentTarget.style.background = 'transparent';
            e.currentTarget.style.color = 'var(--text-secondary)';
          }}
          onClick={() => invokeWindow('win_close')}
        >
          <X size={12} />
        </button>
      </div>
    </>
  );
}
