import { useEffect, useRef } from 'react';
import { X } from 'lucide-react';
export function MemoryMaintenancePane({
  maintPresence,
  setMaintOpen,
  children,
}: {
  maintPresence: { closing: boolean };
  setMaintOpen: (b: boolean) => void;
  children: React.ReactNode;
}) {
  const panelRef = useRef<HTMLDivElement | null>(null);
  useEffect(() => {
    const onPointerDown = (e: PointerEvent) => {
      const target = e.target as HTMLElement | null;
      if (!target) return;
      if (panelRef.current?.contains(target)) return;
      if (target.closest('[aria-controls="uc-maint-panel"]')) return;
      if (target.closest('[role="listbox"]')) return;
      setMaintOpen(false);
    };
    window.addEventListener('pointerdown', onPointerDown, true);
    return () => window.removeEventListener('pointerdown', onPointerDown, true);
  }, [setMaintOpen]);

  return (
    <div
      id="uc-maint-panel"
      ref={panelRef}
      className="glass-island-strong enter-top-center"
      data-closing={maintPresence.closing || undefined}
      style={{
        position: 'fixed',
        top: 96,
        left: '50%',
        transform: 'translateX(-50%)',
        width: 'min(540px, calc(100vw - 32px))',
        maxHeight: 'calc(100vh - 116px)',
        overflow: 'auto',
        padding: 16,
        zIndex: 'var(--z-panel)',
        pointerEvents: 'auto',
        display: 'flex',
        flexDirection: 'column',
        gap: 10,
      }}
    >
      <div
        style={{
          display: 'flex',
          alignItems: 'center',
          justifyContent: 'space-between',
          fontSize: 13,
          fontWeight: 600,
          flexShrink: 0,
        }}
      >
        <span>记忆维护任务（提取 / 整合 / 复核）</span>
        <button
          type="button"
          className="icon-btn"
          aria-label="关闭维护面板"
          style={{ width: 24, height: 24 }}
          onClick={() => setMaintOpen(false)}
        >
          <X size={14} />
        </button>
      </div>
      {children}
    </div>
  );
}
