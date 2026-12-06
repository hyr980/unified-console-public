import { Minus, Square, X } from 'lucide-react';

function invokeWindow(cmd: string) {
  const tauri = (
    window as unknown as {
      __TAURI__?: { core?: { invoke: (c: string) => Promise<void> } };
    }
  ).__TAURI__;
  tauri?.core?.invoke(cmd).catch(() => {});
}

export function WindowTitlebar() {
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
          right: 116,
          height: 22,
          zIndex: 80,
          WebkitAppRegion: 'drag',
        } as React.CSSProperties}
      />

      {/* Ultra-minimal Frameless Window Controls (top-right) */}
      <div
        style={{
          position: 'fixed',
          top: 10,
          right: 14,
          zIndex: 85,
          display: 'inline-flex',
          alignItems: 'center',
          gap: 2,
          padding: '2px 4px',
          borderRadius: 999,
          background: 'rgba(20, 23, 30, 0.56)',
          backdropFilter: 'blur(16px)',
          border: '1px solid rgba(255, 255, 255, 0.07)',
        }}
      >
        <button
          className="icon-btn"
          style={{ width: 24, height: 24, borderRadius: 999 }}
          title="最小化"
          onClick={() => invokeWindow('win_minimize')}
        >
          <Minus size={12} />
        </button>
        <button
          className="icon-btn"
          style={{ width: 24, height: 24, borderRadius: 999 }}
          title="最大化 / 还原"
          onClick={() => invokeWindow('win_toggle_maximize')}
        >
          <Square size={10} />
        </button>
        <button
          className="icon-btn"
          style={{ width: 24, height: 24, borderRadius: 999 }}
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
