import { useEffect, useRef, useState } from 'react';
import {
  BrainCircuit,
  FolderGit2,
  MessageSquare,
  PanelLeftClose,
  PanelLeftOpen,
  Radio,
  RotateCw,
  Settings,
  Terminal,
} from 'lucide-react';
import type { NavPage, ServiceId, ServiceStatusItem } from '../api/types';
import { UcLogoMark } from './UcSplashAndDots';

interface LeftNavIslandProps {
  activePage: NavPage;
  onSelectPage: (p: NavPage) => void;
  collapsed: boolean;
  onToggleCollapse: () => void;
  logoVisible: boolean;
  onReplaySplash: () => void;
  services: ServiceStatusItem[];
  instanceId?: string;
  dataRoot?: string;
  onRestartService: (id: ServiceId) => void;
  onEnsureAllServices: () => void;
  onStopAllServices: () => void;
}

const NAV_ITEMS: Array<{ id: NavPage; label: string; icon: typeof MessageSquare }> = [
  { id: 'office', label: '办公室', icon: MessageSquare },
  { id: 'memory', label: '记忆库', icon: BrainCircuit },
  { id: 'git', label: 'Git', icon: FolderGit2 },
  { id: 'media', label: '媒体账号', icon: Radio },
  { id: 'logs', label: '日志与终端', icon: Terminal },
];

export function LeftNavIsland({
  activePage,
  onSelectPage,
  collapsed,
  onToggleCollapse,
  logoVisible,
  onReplaySplash,
  services,
  instanceId,
  dataRoot,
  onRestartService,
  onEnsureAllServices,
  onStopAllServices,
}: LeftNavIslandProps) {
  const [statusOpen, setStatusOpen] = useState(false);
  // ⚠️ 2026-12-09：「全部停止」的二次确认态（见按钮处说明）
  const [confirmStopAll, setConfirmStopAll] = useState(false);
  const popoverRef = useRef<HTMLDivElement | null>(null);

  useEffect(() => {
    if (!statusOpen) return;
    const onDown = (e: MouseEvent) => {
      if (popoverRef.current && !popoverRef.current.contains(e.target as Node)) {
        setStatusOpen(false);
      }
    };
    const onKey = (e: KeyboardEvent) => {
      if (e.key === 'Escape') setStatusOpen(false);
    };
    window.addEventListener('mousedown', onDown);
    window.addEventListener('keydown', onKey);
    return () => {
      window.removeEventListener('mousedown', onDown);
      window.removeEventListener('keydown', onKey);
    };
  }, [statusOpen]);

  // ⚠️ 2026-12-09：改名（原先叫 fourServices）+ 排除 git。
  // 控制面自己不算托管服务；git 板块默认启但起不来只标 failed，
  // 塞进这个胶囊会让「四个圆点」变成五个，跟下面的重启/停止按钮语义也对不上。
  // Git 的状态在 Git 页顶部显示，不进这个胶囊。
  const managedServices = services.filter((s) => s.id !== 'control' && s.id !== 'git');

  return (
    <aside
      className="glass-island edge-left"
      style={{
        position: 'fixed',
        top: 48,
        bottom: 16,
        left: 16,
        width: collapsed ? 64 : 212,
        padding: collapsed ? '16px 10px' : '16px 12px',
        zIndex: 'var(--z-island)',
        display: 'flex',
        flexDirection: 'column',
        justifyContent: 'space-between',
      }}
    >
      <div>
        {/* Header: UC Monogram Slot + Collapse Toggle */}
        <div
          style={{
            display: 'flex',
            alignItems: 'center',
            justifyContent: collapsed ? 'center' : 'space-between',
            padding: collapsed ? '4px 0 14px' : '4px 10px 14px',
            minHeight: 42,
          }}
        >
          {!collapsed && (
            <button
              onClick={onReplaySplash}
              title="点击重播 UC 开屏动画"
              style={{
                display: 'inline-flex',
                alignItems: 'center',
                height: 24,
                opacity: logoVisible ? 1 : 0,
                transition: 'opacity 0.16s ease, transform 0.2s ease',
              }}
            >
              <UcLogoMark width={42} height={24} />
            </button>
          )}
          <button
            className="icon-btn"
            onClick={onToggleCollapse}
            title={collapsed ? '展开侧栏' : '收起侧栏'}
          >
            {collapsed ? <PanelLeftOpen size={16} /> : <PanelLeftClose size={16} />}
          </button>
        </div>

        {/* Main 4 Nav Items */}
        <nav style={{ display: 'flex', flexDirection: 'column', gap: 4 }}>
          {NAV_ITEMS.map(({ id, label, icon: Icon }) => {
            const active = activePage === id;
            return (
              <button
                key={id}
                className={`nav-item-btn ${active ? 'active' : ''}`}
                onClick={() => onSelectPage(id)}
                title={collapsed ? label : undefined}
                style={{
                  display: 'flex',
                  alignItems: 'center',
                  justifyContent: collapsed ? 'center' : 'flex-start',
                  gap: 10,
                  padding: collapsed ? '10px 0' : '10px 12px',
                  borderRadius: 'var(--radius-control)',
                  whiteSpace: 'nowrap',
                }}
              >
                <Icon size={16} strokeWidth={1.8} />
                {!collapsed && <span>{label}</span>}
              </button>
            );
          })}
        </nav>
      </div>

      {/* Bottom Pinned: Settings + 4-Dot Service Status Capsule */}
      <div
        ref={popoverRef}
        style={{
          position: 'relative',
          display: 'flex',
          flexDirection: 'column',
          gap: 10,
          paddingTop: 10,
          borderTop: '1px solid var(--hairline)',
        }}
      >
        <button
          className={`nav-item-btn ${activePage === 'settings' ? 'active' : ''}`}
          onClick={() => onSelectPage('settings')}
          title={collapsed ? '设置' : undefined}
          style={{
            display: 'flex',
            alignItems: 'center',
            justifyContent: collapsed ? 'center' : 'flex-start',
            gap: 10,
            padding: collapsed ? '10px 0' : '10px 12px',
            borderRadius: 'var(--radius-control)',
          }}
        >
          <Settings size={16} strokeWidth={1.8} />
          {!collapsed && <span>设置</span>}
        </button>

        <button
          className={`service-capsule-btn ${statusOpen ? 'active' : ''}`}
          onClick={() => setStatusOpen((v) => !v)}
          title="服务状态与单路控制"
          style={{
            display: 'flex',
            alignItems: 'center',
            justifyContent: 'center',
            gap: collapsed ? 5 : 10,
            padding: collapsed ? '9px 6px' : '9px 12px',
            borderRadius: 'var(--radius-pill)',
          }}
        >
          {managedServices.map((svc) => (
            <span
              key={svc.id}
              className={`status-dot ${
                svc.phase === 'ready' ? 'online' : svc.phase === 'error' ? 'error' : svc.phase === 'starting' ? 'warn' : ''
              }`}
            />
          ))}
        </button>

        {/* Anchored Frosted Popover Above 4-Dot Capsule */}
        {statusOpen && (
          <div
            className="glass-island-strong popover-up"
            style={{
              position: 'absolute',
              left: 0,
              bottom: 'calc(100% + 12px)',
              width: 244,
              padding: 12,
              zIndex: 'var(--z-popover)',
              display: 'flex',
              flexDirection: 'column',
              gap: 6,
            }}
          >
            <div style={{ fontSize: 12, color: 'var(--text-secondary)', padding: '2px 4px 4px', display: 'flex', flexDirection: 'column', gap: 3 }}>
              <div style={{ display: 'flex', justifyContent: 'space-between', alignItems: 'center' }}>
                <span>本地服务</span>
                <span className="mono" style={{ fontSize: 11 }}>
                  :{services.find((s) => s.id === 'control')?.port ?? 19395}
                </span>
              </div>
              {instanceId && (
                <div className="mono" style={{ fontSize: 10.5, color: 'var(--text-muted)', overflow: 'hidden', textOverflow: 'ellipsis', whiteSpace: 'nowrap' }} title={dataRoot || instanceId}>
                  {instanceId}
                </div>
              )}
              {dataRoot && (
                <div className="mono" style={{ fontSize: 10, color: 'var(--text-muted)', overflow: 'hidden', textOverflow: 'ellipsis', whiteSpace: 'nowrap' }} title={dataRoot}>
                  {dataRoot}
                </div>
              )}
            </div>
            <div className="hairline" />
            {services.map((svc) => (
              <div
                key={svc.id}
                style={{
                  display: 'flex',
                  alignItems: 'center',
                  justifyContent: 'space-between',
                  padding: '6px 6px',
                  borderRadius: 'var(--radius-sm)',
                }}
              >
                <div style={{ display: 'flex', alignItems: 'center', gap: 8 }}>
                  <span
                    className={`status-dot ${
                      svc.phase === 'ready' ? 'online' : svc.phase === 'error' ? 'error' : svc.phase === 'starting' ? 'warn' : ''
                    }`}
                  />
                  <span style={{ fontSize: 13 }}>{svc.label}</span>
                  <span className="mono" style={{ fontSize: 11, color: 'var(--text-muted)' }}>
                    :{svc.port}
                  </span>
                </div>
                <button
                  className="icon-btn"
                  title={`重启 ${svc.label}`}
                  onClick={() => onRestartService(svc.id)}
                >
                  <RotateCw size={13} />
                </button>
              </div>
            ))}
            <div className="hairline" />
            <div style={{ display: 'grid', gridTemplateColumns: '1fr 1fr', gap: 6, paddingTop: 2 }}>
              <button
                type="button"
                className="ghost-btn"
                style={{ padding: '5px 0', fontSize: 12, minHeight: 30 }}
                onClick={onEnsureAllServices}
              >
                全部拉起
              </button>
              {/* ⚠️ 2026-12-09 修：「全部停止」加二次确认。
                  原先单击就停掉全部托管服务（办公室/记忆库/B站/抖音），没有确认也没有撤销，
                  误点一下整个控制台的后端全没了。现在要点两次。 */}
              <button
                type="button"
                className="ghost-btn danger"
                style={{ padding: '5px 0', fontSize: 12, minHeight: 30 }}
                aria-label={confirmStopAll ? '再点一次确认停止全部服务' : '全部停止'}
                onClick={() => {
                  if (!confirmStopAll) {
                    setConfirmStopAll(true);
                    // 3 秒内没点第二次就自动取消，避免「确认态」一直挂着
                    window.setTimeout(() => setConfirmStopAll(false), 3000);
                    return;
                  }
                  setConfirmStopAll(false);
                  onStopAllServices();
                }}
              >
                {confirmStopAll ? '再点一次确认' : '全部停止'}
              </button>
            </div>
          </div>
        )}
      </div>
    </aside>
  );
}
