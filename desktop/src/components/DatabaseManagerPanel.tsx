export function DatabaseManagerPanel({
  navCollapsed,
  permOpen,
  children,
}: {
  navCollapsed: boolean;
  permOpen: boolean;
  children: React.ReactNode;
  refresh: () => void;
}) {
  return (
    <main
      className="enter-swap r2-database-frame"
      style={{
        position: 'fixed',
        top: 104,
        bottom: 16,
        left: navCollapsed ? 96 : 244,
        right: permOpen ? 320 : 24,
        display: 'flex',
        minWidth: 0,
        minHeight: 0,
        pointerEvents: 'none',
        transition: 'left 0.26s var(--spring), right 0.26s var(--spring)',
      }}
    >
      <div className="glass-island r2 r2-db">{children}</div>
    </main>
  );
}
