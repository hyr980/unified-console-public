import { useEffect, useRef, useState } from 'react';
import {
  ArrowUpCircle,
  BarChart3,
  Box,
  BrainCircuit,
  ExternalLink,
  FolderGit2,
  Github,
  Globe,
  LogOut,
  MessageSquare,
  Network,
  PanelLeftClose,
  PanelLeftOpen,
  Play,
  Radio,
  RotateCw,
  Settings,
  Square,
  Terminal,
} from 'lucide-react';
import { openExternalUrl } from '../api/client';
import type { GitHubStatus, NavPage, ServiceId, ServiceStatusItem } from '../api/types';
import { usePresence } from '../hooks/usePresence';
import { UcLogoMark } from './UcSplashAndDots';

interface LeftNavIslandProps {
  activePage: NavPage;
  onSelectPage: (p: NavPage) => void;
  collapsed: boolean;
  onToggleCollapse: () => void;
  logoVisible: boolean;
  onReplaySplash: () => void;
  services: ServiceStatusItem[];
  hasVrGarden?: boolean;
  instanceId?: string;
  dataRoot?: string;
  bossName: string;
  ghStatus: GitHubStatus | null;
  onOpenGitHubLogin: () => void;
  onLogoutGitHub: () => Promise<void>;
  onRestartService: (id: ServiceId) => void;
  onStopService?: (id: ServiceId) => void;
  onEnsureAllServices: () => void;
  onStopAllServices: () => void;
  updateAvailable?: boolean;
  updateVersion?: string;
  onOpenUpdate?: () => void;
  onOverlayOpenChange?: (open: boolean) => void;
}

const STATUS_CLASSES: Record<ServiceStatusItem['phase'], string> = {
  ready: 'status-dot online',
  starting: 'status-dot warn',
  error: 'status-dot error',
  stopped: 'status-dot',
};
const STATUS_LABELS: Record<ServiceStatusItem['phase'], string> = {
  ready: '已就绪',
  starting: '启动中',
  error: '异常',
  stopped: '已停止',
};

const BASE_NAV_ITEMS: Array<{ id: NavPage; label: string; icon: typeof MessageSquare }> = [
  { id: 'office', label: '办公室', icon: MessageSquare },
  { id: 'memory', label: '记忆库', icon: BrainCircuit },
  { id: 'git', label: 'Git', icon: FolderGit2 },
  { id: 'media', label: '媒体账号', icon: Radio },
  { id: 'browser', label: '浏览器', icon: Globe },
  { id: 'tunnel', label: '公网隧道', icon: Network },
  { id: 'usage', label: '用量', icon: BarChart3 },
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
  hasVrGarden = false,
  instanceId,
  dataRoot,
  bossName,
  ghStatus,
  onOpenGitHubLogin,
  onLogoutGitHub,
  onRestartService,
  onStopService,
  onEnsureAllServices,
  onStopAllServices,
  updateAvailable = false,
  updateVersion,
  onOpenUpdate,
  onOverlayOpenChange,
}: LeftNavIslandProps) {
  const [statusOpen, setStatusOpen] = useState(false);
  const [accountOpen, setAccountOpen] = useState(false);
  const [loggingOut, setLoggingOut] = useState(false);
  const [avatarFailed, setAvatarFailed] = useState(false);
  // ⚠️ 2026-12-09：「全部停止」的二次确认态（见按钮处说明）
  const [confirmStopAll, setConfirmStopAll] = useState(false);
  const stopConfirmTimerRef = useRef<number | null>(null);
  const popoverRef = useRef<HTMLDivElement | null>(null);

  const ghLoggedIn = ghStatus?.loggedIn === true && Boolean(ghStatus.login);
  const ghLogin = ghLoggedIn ? ghStatus!.login : '';
  const ghAvatarUrl = ghLogin ? `https://github.com/${encodeURIComponent(ghLogin)}.png?size=96` : '';

  useEffect(() => {
    setAvatarFailed(false);
  }, [ghLogin]);

  useEffect(() => {
    if (!ghLoggedIn && accountOpen) setAccountOpen(false);
  }, [ghLoggedIn, accountOpen]);

  const statusPresence = usePresence(statusOpen, 145);
  const accountPresence = usePresence(
    accountOpen && ghLoggedIn ? { login: ghLogin, avatarUrl: ghAvatarUrl } : null,
    145,
  );

  useEffect(() => {
    onOverlayOpenChange?.(statusOpen || accountOpen);
  }, [statusOpen, accountOpen, onOverlayOpenChange]);

  useEffect(() => {
    if (!statusOpen && !accountOpen) {
      setConfirmStopAll(false);
      if (stopConfirmTimerRef.current !== null) {
        window.clearTimeout(stopConfirmTimerRef.current);
        stopConfirmTimerRef.current = null;
      }
      return;
    }
    const onDown = (e: MouseEvent) => {
      if (popoverRef.current && !popoverRef.current.contains(e.target as Node)) {
        setStatusOpen(false);
        setAccountOpen(false);
      }
    };
    const onKey = (e: KeyboardEvent) => {
      if (e.key === 'Escape') {
        setStatusOpen(false);
        setAccountOpen(false);
      }
    };
    window.addEventListener('mousedown', onDown);
    window.addEventListener('keydown', onKey);
    return () => {
      window.removeEventListener('mousedown', onDown);
      window.removeEventListener('keydown', onKey);
    };
  }, [statusOpen, accountOpen]);

  useEffect(() => {
    return () => {
      if (stopConfirmTimerRef.current !== null) {
        window.clearTimeout(stopConfirmTimerRef.current);
      }
    };
  }, []);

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

        {/* Main Nav Items (VR 花园仅在检测到扩展时动态插入) */}
        <nav style={{ display: 'flex', flexDirection: 'column', gap: 4 }}>
          {(hasVrGarden
            ? [
                ...BASE_NAV_ITEMS.slice(0, 3),
                { id: 'vr-garden' as NavPage, label: 'VR 花园', icon: Box },
                ...BASE_NAV_ITEMS.slice(3),
              ]
            : BASE_NAV_ITEMS
          ).map(({ id, label, icon: Icon }) => {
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

      {/* Bottom Pinned: GitHub Account + Settings + Service Status Capsule */}
      <div
        ref={popoverRef}
        style={{
          position: 'relative',
          display: 'flex',
          flexDirection: 'column',
          gap: 8,
          paddingTop: 10,
          borderTop: '1px solid var(--hairline)',
        }}
      >
        <button
          type="button"
          className={`sidebar-account-btn ${accountOpen ? 'active' : ''}`}
          data-collapsed={collapsed || undefined}
          aria-expanded={ghLoggedIn ? accountOpen : undefined}
          title={
            ghLoggedIn
              ? `${ghLogin} · ${bossName}`
              : `登录 GitHub · ${bossName}`
          }
          onClick={() => {
            setStatusOpen(false);
            if (!ghLoggedIn) {
              onOpenGitHubLogin();
              return;
            }
            setAccountOpen((v) => !v);
          }}
        >
          <span className="sidebar-account-avatar">
            {ghLoggedIn && ghAvatarUrl && !avatarFailed ? (
              <img
                src={ghAvatarUrl}
                alt={ghLogin}
                onError={() => setAvatarFailed(true)}
              />
            ) : ghLoggedIn ? (
              ghLogin.slice(0, 1).toUpperCase()
            ) : (
              <Github size={15} strokeWidth={1.8} />
            )}
          </span>
          {!collapsed && (
            <span className="sidebar-account-text">
              <span className="sidebar-account-login">
                {ghLoggedIn ? ghLogin : '登录 GitHub'}
              </span>
              <span className="sidebar-account-sub">{bossName}</span>
            </span>
          )}
        </button>

        <div className={`sidebar-settings-row${collapsed ? ' collapsed' : ''}`}>
          <button
            className={`nav-item-btn ${activePage === 'settings' ? 'active' : ''}`}
            onClick={() => onSelectPage('settings')}
            title={collapsed ? '设置' : undefined}
            style={{
              flex: collapsed ? undefined : 1,
              minWidth: 0,
              width: collapsed ? '100%' : undefined,
              display: 'flex',
              alignItems: 'center',
              justifyContent: collapsed ? 'center' : 'flex-start',
              gap: 10,
              padding: collapsed ? '10px 0' : '10px 12px',
              borderRadius: 'var(--radius-control)',
            }}
          >
            <Settings size={16} strokeWidth={1.8} style={{ flexShrink: 0 }} />
            {!collapsed && <span>设置</span>}
          </button>

          {updateAvailable && onOpenUpdate && (
            <button
              type="button"
              className={`sidebar-update-pill${collapsed ? ' collapsed' : ''}`}
              onClick={onOpenUpdate}
              title={updateVersion ? `发现新版本 v${updateVersion}，点击查看更新` : '发现新版本，点击查看更新'}
              aria-label={updateVersion ? `发现新版本 v${updateVersion}` : '发现新版本'}
            >
              <ArrowUpCircle size={13} strokeWidth={2.2} />
              {!collapsed && <span>更新</span>}
            </button>
          )}
        </div>

        <button
          type="button"
          className={`service-capsule-btn ${statusOpen ? 'active' : ''}`}
          onClick={() => {
            setAccountOpen(false);
            setStatusOpen((v) => !v);
          }}
          aria-expanded={statusOpen}
          aria-label={services.map((svc) => svc.label + ' ' + (svc.statusLabel ?? STATUS_LABELS[svc.phase])).join('、')}
          style={{
            display: 'flex',
            flexWrap: collapsed ? 'wrap' : 'nowrap',
            alignItems: 'center',
            justifyContent: 'center',
            gap: collapsed ? 4 : services.length > 6 ? 8 : 10,
            padding: collapsed ? '7px 6px' : '9px 12px',
            borderRadius: 'var(--radius-pill)',
          }}
        >
          {services.map((svc) => (
            <span key={svc.id} className={STATUS_CLASSES[svc.phase]}
              title={svc.label + ' · ' + (svc.statusLabel ?? STATUS_LABELS[svc.phase])} aria-hidden="true" />
          ))}
        </button>

        {accountPresence.present && accountPresence.value && (
          <div
            className="glass-island-strong popover-up sidebar-account-card"
            data-closing={accountPresence.closing || undefined}
            role="dialog"
            aria-label="GitHub 账号"
          >
            <div className="sidebar-account-card-head">
              <span className="sidebar-account-card-avatar">
                {accountPresence.value.avatarUrl && !avatarFailed ? (
                  <img
                    src={accountPresence.value.avatarUrl}
                    alt={accountPresence.value.login}
                    onError={() => setAvatarFailed(true)}
                  />
                ) : (
                  (accountPresence.value.login || 'G').slice(0, 1).toUpperCase()
                )}
              </span>
              <div className="sidebar-account-text">
                <div className="sidebar-account-login" style={{ fontSize: 13.5 }}>
                  {accountPresence.value.login}
                </div>
                <div className="sidebar-account-sub">{bossName}</div>
              </div>
            </div>
            <div className="hairline" />
            <div style={{ display: 'grid', gridTemplateColumns: '1fr 1fr', gap: 8 }}>
              <button
                type="button"
                className="ghost-btn"
                style={{ padding: '6px 8px', fontSize: 12, display: 'inline-flex', alignItems: 'center', justifyContent: 'center', gap: 5 }}
                onClick={() => {
                  const targetLogin = accountPresence.value?.login;
                  if (targetLogin) void openExternalUrl(`https://github.com/${encodeURIComponent(targetLogin)}`);
                  setAccountOpen(false);
                }}
              >
                <ExternalLink size={12.5} />
                打开主页
              </button>
              <button
                type="button"
                className="ghost-btn danger"
                disabled={loggingOut}
                aria-busy={loggingOut}
                style={{ padding: '6px 8px', fontSize: 12, display: 'inline-flex', alignItems: 'center', justifyContent: 'center', gap: 5 }}
                onClick={() => {
                  if (loggingOut) return;
                  setLoggingOut(true);
                  void onLogoutGitHub().finally(() => {
                    setLoggingOut(false);
                    setAccountOpen(false);
                  });
                }}
              >
                <LogOut size={12.5} />
                {loggingOut ? '退出中…' : '退出登录'}
              </button>
            </div>
          </div>
        )}

        {statusPresence.present && (
          <div
            className="glass-island-strong popover-up"
            data-closing={statusPresence.closing || undefined}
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
                <div style={{ display: 'flex', alignItems: 'center', gap: 8, minWidth: 0 }}>
                  <span className={STATUS_CLASSES[svc.phase]}
                    role="img"
                    aria-label={svc.statusLabel ?? STATUS_LABELS[svc.phase]}
                    title={svc.statusLabel ?? STATUS_LABELS[svc.phase]} />
                  <span style={{ fontSize: 13 }}>{svc.label}</span>
                  <span
                    className="mono"
                    title={svc.statusLabel ?? STATUS_LABELS[svc.phase]}
                    style={{
                      fontSize: 11,
                      color: 'var(--text-muted)',
                      overflow: 'hidden',
                      textOverflow: 'ellipsis',
                      whiteSpace: 'nowrap',
                    }}
                  >
                    {svc.portText ?? `:${svc.port}`}
                  </span>
                </div>
                <div style={{ display: 'flex', alignItems: 'center', gap: 2 }}>
                  {svc.id !== 'control' && (
                    svc.phase === 'stopped' ? (
                      <button
                        type="button"
                        className="icon-btn"
                        title={`启动 ${svc.label}`}
                        aria-label={`启动 ${svc.label}`}
                        onClick={() => onRestartService(svc.id)}
                      >
                        <Play size={12.5} />
                      </button>
                    ) : (
                      <>
                        <button
                          type="button"
                          className="icon-btn"
                          title={`重启 ${svc.label}`}
                          aria-label={`重启 ${svc.label}`}
                          onClick={() => onRestartService(svc.id)}
                        >
                          <RotateCw size={13} />
                        </button>
                        {onStopService && (
                          <button
                            type="button"
                            className="icon-btn"
                            title={`停止 ${svc.label}`}
                            aria-label={`停止 ${svc.label}`}
                            style={{ color: 'var(--accent-red)' }}
                            onClick={() => onStopService(svc.id)}
                          >
                            <Square size={11} fill="currentColor" strokeWidth={1.6} />
                          </button>
                        )}
                      </>
                    )
                  )}
                </div>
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
                    if (stopConfirmTimerRef.current !== null) {
                      window.clearTimeout(stopConfirmTimerRef.current);
                    }
                    // 3 秒内没点第二次就自动取消，避免「确认态」一直挂着
                    stopConfirmTimerRef.current = window.setTimeout(() => {
                      setConfirmStopAll(false);
                      stopConfirmTimerRef.current = null;
                    }, 3000);
                    return;
                  }
                  if (stopConfirmTimerRef.current !== null) {
                    window.clearTimeout(stopConfirmTimerRef.current);
                    stopConfirmTimerRef.current = null;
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
